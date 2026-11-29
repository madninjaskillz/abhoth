//! Push notifications to phones (D160, `docs/design/SESSION-SYNC.md` 6): Firebase Cloud
//! Messaging, HTTP v1. Off unless the service account's JSON exists at
//! `$ABHOTH_FCM_CREDENTIALS` (looked at again every minute, so it lights up when the file
//! appears; no restart).
//!
//! What a phone is told is an id and a short title, never a session's content: `{kind, id,
//! session, title, device}` as FCM *data* (the app builds the notification, with its Allow /
//! Deny / Answer actions, and fetches nothing else). Kinds: `question`, `permission` (a synced
//! session's, to its owner), `config` (a Migo Bridge change waiting on the owner's desktop) and
//! `keyRequest` (a client asks the router for a key: every admin).
//!
//! - `POST /api/push/register {token, platform}` (an API key: the phone's device key) and
//!   `DELETE` it; `GET /api/push/status` says whether notifications are on.
//! - A registration belongs to its key: a revoked key's phone is skipped and forgotten.
//! - Each pending item is announced once (per user, until it is resolved).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use base64::Engine;
use orca_core::sync::{PUSH_REGISTER_PATH, PUSH_STATUS_PATH, PendingItem, PushRegister};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::login::endpoints::no_store;
use crate::login::{LoginAuth, Via, error, principal_of};
use crate::server::AppState;

/// Where the service account's JSON is (the switch: unset or missing file, no notifications).
pub const CREDENTIALS_ENV: &str = "ABHOTH_FCM_CREDENTIALS";
const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
const RELOAD: Duration = Duration::from_secs(60);
const MAX_TOKEN: usize = 4096;
const MAX_REGS_PER_USER: usize = 20;

/// What the tests see instead of FCM: `(token, data)` per message.
pub type Recorded = Arc<Mutex<Vec<(String, Value)>>>;

/// How notifications go out.
#[derive(Clone, Default)]
pub struct PushOptions {
    /// The service account's JSON; `None`: `$ABHOTH_FCM_CREDENTIALS`.
    pub credentials: Option<PathBuf>,
    /// Tests: record `(token, data)` here instead of calling FCM (and count as on).
    pub record: Option<Recorded>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reg {
    user_id: i64,
    token: String,
    platform: String,
    updated: i64,
}

/// The parts of a Google service account's JSON that sending needs.
#[derive(Deserialize)]
struct ServiceAccount {
    project_id: String,
    client_email: String,
    private_key: String,
    #[serde(default = "default_token_uri")]
    token_uri: String,
}

fn default_token_uri() -> String {
    "https://oauth2.googleapis.com/token".into()
}

struct Account {
    project_id: String,
    client_email: String,
    token_uri: String,
    key: Arc<dyn rustls::sign::SigningKey>,
}

impl Account {
    fn load(path: &std::path::Path) -> Result<Self, String> {
        let text = std::fs::read(path).map_err(|e| format!("cannot read it: {e}"))?;
        let sa: ServiceAccount = serde_json::from_slice(&text)
            .map_err(|_| "not a service account's JSON".to_string())?;
        use rustls::pki_types::{PrivateKeyDer, pem::PemObject};
        let der = PrivateKeyDer::from_pem_slice(sa.private_key.as_bytes())
            .map_err(|_| "its private_key is not a PEM key".to_string())?;
        let key = rustls::crypto::aws_lc_rs::sign::any_supported_type(&der)
            .map_err(|_| "its private_key is not a usable RSA key".to_string())?;
        Ok(Self {
            project_id: sa.project_id,
            client_email: sa.client_email,
            token_uri: sa.token_uri,
            key,
        })
    }

    /// The signed JWT that buys an access token (RFC 7523).
    fn assertion(&self, now: i64) -> Result<String, String> {
        let b64 = |v: &Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string().as_bytes())
        };
        let head = b64(&json!({"alg": "RS256", "typ": "JWT"}));
        let claims = b64(&json!({
            "iss": self.client_email, "scope": SCOPE, "aud": self.token_uri,
            "iat": now, "exp": now + 3600,
        }));
        let msg = format!("{head}.{claims}");
        let signer = self
            .key
            .choose_scheme(&[rustls::SignatureScheme::RSA_PKCS1_SHA256])
            .ok_or("the key cannot sign RS256")?;
        let sig = signer.sign(msg.as_bytes()).map_err(|e| e.to_string())?;
        Ok(format!(
            "{msg}.{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig)
        ))
    }
}

#[derive(Default)]
struct Loaded {
    account: Option<Arc<Account>>,
    tried: Option<Instant>,
    problem: Option<String>,
}

/// The phones' registrations and the sender.
pub struct Push {
    path: Option<PathBuf>,
    record: Option<Recorded>,
    file: Option<PathBuf>,
    login: Arc<LoginAuth>,
    http: reqwest::Client,
    regs: Mutex<HashMap<i64, Reg>>,
    loaded: Mutex<Loaded>,
    access: tokio::sync::Mutex<Option<(String, Instant)>>,
    seen: Mutex<HashMap<i64, HashSet<String>>>,
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// What a notification says: generic, never the session's content.
pub fn note(item: &PendingItem) -> Value {
    let title = match item.kind.as_str() {
        "question" => "A question is waiting",
        "permission" => "An approval is waiting",
        "config" => "A config change is waiting",
        "keyRequest" => "A client asks for a key",
        _ => "Something is waiting",
    };
    json!({
        "kind": item.kind,
        "id": item.id,
        "session": item.session,
        "title": title,
        "device": item.device_name.chars().take(60).collect::<String>(),
    })
}

impl Push {
    /// Registrations kept in `file` (`None`: memory only).
    pub fn new(
        options: &PushOptions,
        file: Option<PathBuf>,
        login: Arc<LoginAuth>,
        http: reqwest::Client,
    ) -> Self {
        let path = options
            .credentials
            .clone()
            .or_else(|| std::env::var_os(CREDENTIALS_ENV).map(PathBuf::from))
            .filter(|p| !p.as_os_str().is_empty());
        let regs = file
            .as_ref()
            .and_then(|f| std::fs::read(f).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path,
            record: options.record.clone(),
            file,
            login,
            http,
            regs: Mutex::new(regs),
            loaded: Mutex::new(Loaded::default()),
            access: tokio::sync::Mutex::new(None),
            seen: Mutex::new(HashMap::new()),
        }
    }

    /// The service account, (re)loaded at most once a minute while missing.
    fn account(&self) -> Option<Arc<Account>> {
        let path = self.path.as_ref()?;
        let mut l = self.loaded.lock().unwrap();
        if l.account.is_none() && l.tried.is_none_or(|t| t.elapsed() >= RELOAD) {
            l.tried = Some(Instant::now());
            if path.exists() {
                match Account::load(path) {
                    Ok(a) => {
                        tracing::info!("push: notifications on (project {})", a.project_id);
                        l.account = Some(Arc::new(a));
                        l.problem = None;
                    }
                    Err(e) => {
                        tracing::warn!("push: the FCM credentials file: {e}");
                        l.problem = Some(e);
                    }
                }
            }
        }
        l.account.clone()
    }

    /// Whether notifications go out.
    pub fn enabled(&self) -> bool {
        self.record.is_some() || self.account().is_some()
    }

    fn save(&self, regs: &HashMap<i64, Reg>) {
        let Some(f) = &self.file else { return };
        if let Some(d) = f.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let tmp = f.with_extension("tmp");
        if std::fs::write(&tmp, serde_json::to_vec_pretty(regs).unwrap_or_default()).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            }
            let _ = std::fs::rename(&tmp, f);
        }
    }

    fn register(&self, key_id: i64, user_id: i64, r: PushRegister) -> Result<(), &'static str> {
        let token = r.token.trim().to_string();
        if token.is_empty() || token.len() > MAX_TOKEN || token.chars().any(char::is_whitespace) {
            return Err("Not a registration token.");
        }
        let mut regs = self.regs.lock().unwrap();
        let mine = regs
            .iter()
            .filter(|(k, g)| g.user_id == user_id && **k != key_id)
            .count();
        if mine >= MAX_REGS_PER_USER {
            return Err("Too many phones registered for this account.");
        }
        // One phone, one registration: the same token under another key moves here.
        regs.retain(|k, g| *k == key_id || g.token != token);
        regs.insert(
            key_id,
            Reg {
                user_id,
                token,
                platform: r.platform.chars().take(20).collect(),
                updated: now(),
            },
        );
        self.save(&regs);
        Ok(())
    }

    fn unregister(&self, key_id: i64) -> bool {
        let mut regs = self.regs.lock().unwrap();
        let had = regs.remove(&key_id).is_some();
        if had {
            self.save(&regs);
        }
        had
    }

    fn registered(&self, key_id: i64) -> bool {
        self.regs.lock().unwrap().contains_key(&key_id)
    }

    /// The registrations to tell, dropping those whose key is gone or whose user is disabled.
    fn targets(&self, wants: impl Fn(&Reg, bool) -> bool) -> Vec<(i64, String)> {
        let db = &self.login.db;
        let mut regs = self.regs.lock().unwrap();
        let before = regs.len();
        regs.retain(|k, _| db.api_key_exists(*k));
        if regs.len() != before {
            self.save(&regs);
        }
        regs.iter()
            .filter_map(|(k, g)| {
                let u = db.user(g.user_id)?;
                (!u.disabled && wants(g, u.admin)).then(|| (*k, g.token.clone()))
            })
            .collect()
    }

    /// A user's pending items now: the new ones go to their phones.
    pub fn pending_changed(self: &Arc<Self>, uid: i64, items: Vec<PendingItem>) {
        let keys: HashSet<String> = items
            .iter()
            .map(|i| format!("{}:{}:{}", i.kind, i.session, i.id))
            .collect();
        let fresh: Vec<PendingItem> = {
            let mut seen = self.seen.lock().unwrap();
            let old = seen.entry(uid).or_default();
            let fresh = items
                .into_iter()
                .filter(|i| !old.contains(&format!("{}:{}:{}", i.kind, i.session, i.id)))
                .collect();
            *old = keys;
            fresh
        };
        if fresh.is_empty() || !self.enabled() {
            return;
        }
        let to = self.targets(|g, _| g.user_id == uid);
        for item in fresh {
            self.send_all(&to, note(&item));
        }
    }

    /// A client asked the router for a key: every admin's phones.
    pub fn key_request(self: &Arc<Self>, id: &str) {
        if !self.enabled() {
            return;
        }
        let to = self.targets(|_, admin| admin);
        let item = PendingItem {
            kind: "keyRequest".into(),
            session: String::new(),
            id: id.to_string(),
            title: String::new(),
            device_name: String::new(),
        };
        self.send_all(&to, note(&item));
    }

    fn send_all(self: &Arc<Self>, to: &[(i64, String)], data: Value) {
        for (key_id, token) in to {
            if let Some(rec) = &self.record {
                rec.lock().unwrap().push((token.clone(), data.clone()));
                continue;
            }
            let (me, key_id, token, data) = (self.clone(), *key_id, token.clone(), data.clone());
            tokio::spawn(async move {
                match me.send(&token, &data).await {
                    Ok(()) => {}
                    Err(Gone) => {
                        tracing::info!("push: a phone's registration is gone; forgetting it");
                        me.unregister(key_id);
                    }
                }
            });
        }
    }

    async fn access_token(&self, a: &Account) -> Result<String, String> {
        let mut cached = self.access.lock().await;
        if let Some((t, until)) = cached.as_ref()
            && Instant::now() < *until
        {
            return Ok(t.clone());
        }
        let jwt = a.assertion(now())?;
        let body = format!(
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={jwt}"
        );
        let r = self
            .http
            .post(&a.token_uri)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = r.status();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        let Some(t) = v["access_token"].as_str() else {
            return Err(format!("the token endpoint answered HTTP {status}"));
        };
        let life = v["expires_in"].as_u64().unwrap_or(3600).saturating_sub(120);
        *cached = Some((t.to_string(), Instant::now() + Duration::from_secs(life)));
        Ok(t.to_string())
    }

    /// One message. `Err(Gone)`: the token is no longer valid (forget it); other failures are
    /// logged and dropped (a notification is a hint; the phone sees the item when it looks).
    async fn send(&self, token: &str, data: &Value) -> Result<(), Gone> {
        let Some(a) = self.account() else {
            return Ok(());
        };
        let access = match self.access_token(&a).await {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!("push: no access token: {e}");
                return Ok(());
            }
        };
        let url = format!(
            "https://fcm.googleapis.com/v1/projects/{}/messages:send",
            a.project_id
        );
        let body = json!({"message": {
            "token": token,
            "data": data,
            "android": {"priority": "HIGH", "ttl": "3600s"},
        }});
        let r = self
            .http
            .post(url)
            .bearer_auth(access)
            .json(&body)
            .timeout(Duration::from_secs(15))
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => Ok(()),
            Ok(r) => {
                let status = r.status().as_u16();
                let v: Value = r.json().await.unwrap_or(Value::Null);
                let why = v["error"]["status"].as_str().unwrap_or("");
                tracing::warn!("push: FCM answered HTTP {status} {why}");
                if status == 404 || why == "UNREGISTERED" {
                    Err(Gone)
                } else {
                    Ok(())
                }
            }
            Err(e) => {
                tracing::warn!("push: FCM unreachable: {e}");
                Ok(())
            }
        }
    }

    fn status(&self) -> Value {
        let on = self.enabled();
        let problem = self.loaded.lock().unwrap().problem.clone();
        json!({"enabled": on, "problem": problem})
    }
}

struct Gone;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            PUSH_REGISTER_PATH,
            axum::routing::post(register).delete(unregister),
        )
        .route(PUSH_STATUS_PATH, get(status))
}

/// The caller's API key (phones register with their device key; a browser session cannot).
#[allow(clippy::result_large_err)]
fn key_of(req: &Request<Body>) -> Result<(i64, i64), Response> {
    let p = principal_of(req).ok_or_else(|| error(StatusCode::UNAUTHORIZED, "Sign in first."))?;
    match p.via {
        Via::ApiKey(k) => Ok((k, p.user_id)),
        _ => Err(error(
            StatusCode::FORBIDDEN,
            "Notifications are for a phone's own key (Sign in with Abhoth in the app).",
        )),
    }
}

async fn register(State(state): State<Arc<AppState>>, req: Request<Body>) -> Response {
    let (key, uid) = match key_of(&req) {
        Ok(k) => k,
        Err(r) => return r,
    };
    let bytes = axum::body::to_bytes(req.into_body(), 16 * 1024)
        .await
        .unwrap_or_default();
    let Ok(r) = serde_json::from_slice::<PushRegister>(&bytes) else {
        return error(
            StatusCode::BAD_REQUEST,
            "Expected {\"token\", \"platform\"}.",
        );
    };
    let platform = r.platform.clone();
    match state.push.register(key, uid, r) {
        Ok(()) => {
            state.audit.write(
                None,
                "push.register",
                json!({"user": uid, "key": key, "platform": platform}),
            );
            no_store(json!({"ok": true, "enabled": state.push.enabled()}))
        }
        Err(e) => error(StatusCode::BAD_REQUEST, e),
    }
}

async fn unregister(State(state): State<Arc<AppState>>, req: Request<Body>) -> Response {
    let (key, _) = match key_of(&req) {
        Ok(k) => k,
        Err(r) => return r,
    };
    no_store(json!({"ok": true, "removed": state.push.unregister(key)}))
}

async fn status(State(state): State<Arc<AppState>>, req: Request<Body>) -> Response {
    let Some(p) = principal_of(&req) else {
        return error(StatusCode::UNAUTHORIZED, "Sign in first.");
    };
    let mut v = state.push.status();
    if let Via::ApiKey(k) = p.via {
        v["registered"] = json!(state.push.registered(k));
    }
    no_store(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_name_the_item_and_nothing_of_its_content() {
        let item = PendingItem {
            kind: "question".into(),
            session: "d1:p1".into(),
            id: "q1".into(),
            title: "openorca asks a question: what is the secret plan?".into(),
            device_name: "Desktop".into(),
        };
        let n = note(&item);
        assert_eq!(
            n,
            json!({"kind": "question", "id": "q1", "session": "d1:p1", "title": "A question is waiting", "device": "Desktop"})
        );
        assert!(!n.to_string().contains("secret"));
    }

    #[test]
    fn a_service_account_signs_its_assertion() {
        // A throwaway 2048-bit key, made here.
        use aws_lc_rs::encoding::AsDer;
        let kp = aws_lc_rs::rsa::KeyPair::generate(aws_lc_rs::rsa::KeySize::Rsa2048).unwrap();
        let der = AsDer::<aws_lc_rs::encoding::Pkcs8V1Der>::as_der(&kp).unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(der.as_ref());
        let lines: Vec<&str> = b64
            .as_bytes()
            .chunks(64)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect();
        let pem = format!(
            "-----BEGIN {k}-----
{}
-----END {k}-----
",
            lines.join(
                "
"
            ),
            k = "PRIVATE KEY"
        );
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("sa.json");
        std::fs::write(
            &f,
            json!({"type": "service_account", "project_id": "p", "client_email": "x@p.iam.gserviceaccount.com", "private_key": pem})
                .to_string(),
        )
        .unwrap();
        let a = Account::load(&f).unwrap();
        let jwt = a.assertion(1_700_000_000).unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let claims: Value = serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(parts[1])
                .unwrap(),
        )
        .unwrap();
        assert_eq!(claims["aud"], "https://oauth2.googleapis.com/token");
        assert_eq!(claims["scope"], SCOPE);
        assert_eq!(claims["exp"], 1_700_003_600);
        // 2048-bit RSA: a 256-byte signature.
        assert_eq!(
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(parts[2])
                .unwrap()
                .len(),
            256
        );
        std::fs::write(&f, "{}").unwrap();
        assert!(Account::load(&f).is_err());
    }
}
