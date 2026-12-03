//! Shared sessions, the device side (D160, `docs/design/SESSION-SYNC.md`): the desktop app's
//! server keeps a link to the session hub (the web UI host) and uploads its project sessions
//! there; answers given on another client (the web UI, the phone) come back over the link and
//! are delivered to the session here, as if they were answered in this window.
//!
//! * **Settings** (`<state>/sync.json`, 0600): on or off ("Sync sessions to <hub>"; on by default
//!   in router mode when the hub is known), the hub URL (default: the router's `keyUrl`, the web
//!   UI that issues its keys), this installation's device id, and the device key.
//! * **Sign-in**: "Sign in with Abhoth" at the hub as the public device client (PKCE, the loopback
//!   redirect `http://127.0.0.1:<port>/sso/device-callback` of this server). The key never reaches
//!   the page. Without a device key the router key is tried (a user's own `abk_` key works at the
//!   hub; a service key does not, and the panel then asks to sign in).
//! * **The link**: [`DeviceMsg`] up, [`HubMsg`] down; every created project session (not bench
//!   runs) is uploaded at connect and again at each turn end, question or approval, and its live
//!   events stream in between. Reconnects with backoff (2 s to 60 s).
//!
//! Endpoints (admin, under `/api/settings`): `GET|PUT /api/settings/sync`,
//! `POST /api/settings/sync/sign-in` (→ the URL to open), `POST /api/settings/sync/sign-out`;
//! and `GET /sso/device-callback` (the loopback redirect; its state is the proof).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Query, Request, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::{SinkExt, StreamExt};
use orca_core::live::{LiveEvent, Subscription, types};
use orca_core::sso::{pkce_challenge, random, with_query};
use orca_core::sync::{
    DEVICE_CALLBACK_PATH, DEVICE_CLIENT_ID, DEVICE_TOKEN_PATH, DeviceMsg, DeviceTokenRequest,
    DeviceTokenResponse, HubMsg, LINK_PATH, MachineItem, Relay,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::tungstenite::Message;

use crate::login::endpoints::{body_json, no_store};
use crate::login::error;
use crate::projects::manager::{ProjectEvent, ProjectRuntime};
use crate::server::AppState;

/// The callback page's path on this server (the loopback redirect).
pub const CALLBACK_PATH: &str = DEVICE_CALLBACK_PATH;
/// How long a sign-in started here may take.
const SIGN_IN_TTL: i64 = 10 * 60;
/// Events that make the device upload the session's whole state again.
const RESNAP: &[&str] = &[
    types::TURN_END,
    types::QUESTION,
    types::QUESTION_RESOLVED,
    types::PERMISSION,
    types::PERMISSION_RESOLVED,
    types::SESSION,
    types::ENGINE,
];

/// What finds the hub when none is set: the router's `keyUrl` (an async probe).
pub type HubFinder = Arc<
    dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = HubGuess> + Send>> + Send + Sync,
>;

/// What the finder learnt: the hub's URL, whether the app is in router mode (sync is on by
/// default there), and the router key to try when no device key is saved.
#[derive(Debug, Clone, Default)]
pub struct HubGuess {
    pub hub: Option<String>,
    pub router_mode: bool,
    pub router_key: Option<String>,
}

/// How this app syncs (set by the desktop app).
#[derive(Clone)]
pub struct SyncOptions {
    pub device_name: String,
    pub platform: String,
    pub version: String,
    /// `None`: the hub must be set by hand.
    pub find_hub: Option<HubFinder>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    /// `None`: the default (on in router mode when the hub is known).
    enabled: Option<bool>,
    hub_url: Option<String>,
    device_id: String,
    key: Option<String>,
    key_id: Option<i64>,
    username: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    /// "off", "no-hub", "signed-out", "connecting", "linked", "error".
    state: String,
    hub: Option<String>,
    error: Option<String>,
    sessions: usize,
}

struct SignIn {
    verifier: String,
    hub: String,
    redirect: String,
    expires: i64,
}

enum Cmd {
    Created(Arc<ProjectRuntime>),
    ListChanged,
}

/// The device side of shared sessions.
pub struct SyncClient {
    opts: SyncOptions,
    file: PathBuf,
    saved: Mutex<Saved>,
    status: Mutex<Status>,
    guess: Mutex<HubGuess>,
    sign_ins: Mutex<HashMap<String, SignIn>>,
    wake: Notify,
    cmds: Mutex<Option<mpsc::UnboundedSender<Cmd>>>,
    http: reqwest::Client,
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// `https://host:8093/some/path` → `https://host:8093` (only http(s)).
pub fn origin(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url.trim()).ok()?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() {
        return None;
    }
    Some(u.origin().ascii_serialization())
}

impl SyncClient {
    pub fn new(opts: SyncOptions, state_dir: &std::path::Path) -> Arc<Self> {
        let file = state_dir.join("sync.json");
        let mut saved: Saved = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let fresh = saved.device_id.is_empty();
        if fresh {
            saved.device_id = crate::util::short_id(16);
        }
        let c = Arc::new(Self {
            opts,
            file,
            saved: Mutex::new(saved),
            status: Mutex::new(Status {
                state: "off".into(),
                ..Default::default()
            }),
            guess: Mutex::new(HubGuess::default()),
            sign_ins: Mutex::new(HashMap::new()),
            wake: Notify::new(),
            cmds: Mutex::new(None),
            http: orca_core::net_error::with_bundled_roots(
                reqwest::Client::builder().timeout(Duration::from_secs(20)),
            )
            .build()
            .unwrap_or_default(),
        });
        if fresh {
            c.save();
        }
        c
    }

    fn save(&self) {
        let s = self.saved.lock().unwrap().clone();
        let Ok(text) = serde_json::to_vec_pretty(&s) else {
            return;
        };
        if let Some(dir) = self.file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.file.with_extension("tmp");
        if std::fs::write(&tmp, text).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            }
            let _ = std::fs::rename(&tmp, &self.file);
        }
    }

    pub fn device_id(&self) -> String {
        self.saved.lock().unwrap().device_id.clone()
    }

    /// The hub in use: the one set here, else the router's.
    fn hub(&self) -> Option<String> {
        self.saved
            .lock()
            .unwrap()
            .hub_url
            .clone()
            .or_else(|| self.guess.lock().unwrap().hub.clone())
    }

    /// The hub in use, for remote tabs (`remote.rs`).
    pub fn hub_url(&self) -> Option<String> {
        self.hub()
    }

    /// The hub and the key to use there (remote tabs, `remote.rs`): the device key, else the
    /// router key when it is a user's own key. Never sent to the page.
    pub fn credentials(&self) -> Option<(String, String)> {
        Some((self.hub()?, self.key()?.0))
    }

    fn enabled(&self) -> bool {
        let explicit = self.saved.lock().unwrap().enabled;
        explicit.unwrap_or_else(|| {
            let g = self.guess.lock().unwrap();
            g.router_mode && g.hub.is_some()
        })
    }

    /// The key to link with: the device key, else the router key.
    fn key(&self) -> Option<(String, bool)> {
        if let Some(k) = self.saved.lock().unwrap().key.clone() {
            return Some((k, true));
        }
        self.guess
            .lock()
            .unwrap()
            .router_key
            .clone()
            .filter(|k| k.starts_with(crate::login::API_KEY_PREFIX))
            .map(|k| (k, false))
    }

    fn set_status(&self, state: &str, error: Option<String>) {
        let mut s = self.status.lock().unwrap();
        s.state = state.into();
        s.error = error;
        s.hub = self.hub();
    }

    fn view(&self) -> Value {
        let saved = self.saved.lock().unwrap().clone();
        let status = self.status.lock().unwrap().clone();
        let guess = self.guess.lock().unwrap().clone();
        json!({
            "enabled": self.enabled(),
            "enabledSet": saved.enabled,
            "hubUrl": saved.hub_url,
            "defaultHub": guess.hub,
            "hub": self.hub(),
            "routerMode": guess.router_mode,
            "signedIn": saved.key.is_some(),
            "username": saved.username,
            "deviceName": self.opts.device_name,
            "status": status,
        })
    }

    /// Start: follow the projects and keep the link up (for as long as the server runs).
    pub fn start(self: &Arc<Self>, state: &Arc<AppState>) {
        let weak = Arc::downgrade(self);
        state.projects.subscribe(Arc::new(move |e| {
            let Some(c) = weak.upgrade() else { return };
            let cmd = match e {
                ProjectEvent::RuntimeCreated(rt) => Cmd::Created(rt),
                ProjectEvent::ListChanged => Cmd::ListChanged,
                _ => return,
            };
            if let Some(tx) = c.cmds.lock().unwrap().as_ref() {
                let _ = tx.send(cmd);
            }
        }));
        let me = self.clone();
        let st = Arc::downgrade(state);
        tokio::spawn(async move { me.run(st).await });
    }

    async fn refresh_guess(&self) {
        if let Some(f) = &self.opts.find_hub {
            let g = f().await;
            *self.guess.lock().unwrap() = g;
        }
    }

    async fn run(self: Arc<Self>, state: Weak<AppState>) {
        let mut backoff = Duration::from_secs(2);
        loop {
            if state.strong_count() == 0 {
                return;
            }
            self.refresh_guess().await;
            let wait = if !self.enabled() {
                self.set_status("off", None);
                Duration::from_secs(60)
            } else if self.hub().is_none() {
                self.set_status("no-hub", None);
                Duration::from_secs(60)
            } else if let Some((key, device_key)) = self.key() {
                self.set_status("connecting", None);
                match self.link(&state, &key).await {
                    Ok(()) => {
                        backoff = Duration::from_secs(2);
                        self.set_status("connecting", Some("The link dropped.".into()));
                        backoff
                    }
                    Err(LinkError::Refused) => {
                        if device_key {
                            // Revoked: forget it; the panel asks to sign in again.
                            let mut s = self.saved.lock().unwrap();
                            s.key = None;
                            s.key_id = None;
                            drop(s);
                            self.save();
                        }
                        self.set_status(
                            "signed-out",
                            Some(if device_key {
                                "The hub refused this device's key (revoked?). Sign in again.".into()
                            } else {
                                "Sign in with Abhoth to sync (the router key is not accepted there).".into()
                            }),
                        );
                        Duration::from_secs(300)
                    }
                    Err(LinkError::Other(e)) => {
                        self.set_status("error", Some(e));
                        backoff = (backoff * 2).min(Duration::from_secs(60));
                        backoff
                    }
                }
            } else {
                self.set_status("signed-out", None);
                Duration::from_secs(60)
            };
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.wake.notified() => {}
            }
        }
    }

    /// One link, until it drops.
    async fn link(&self, state: &Weak<AppState>, key: &str) -> Result<(), LinkError> {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let hub = self.hub().ok_or(LinkError::Other("No hub.".into()))?;
        let ws_url = format!(
            "{}{LINK_PATH}",
            hub.replacen("https://", "wss://", 1)
                .replacen("http://", "ws://", 1)
        );
        let tls = ws_url.starts_with("wss://");
        let mut req = ws_url
            .into_client_request()
            .map_err(|e| LinkError::Other(e.to_string()))?;
        req.headers_mut().insert(
            "authorization",
            format!("Bearer {key}")
                .parse()
                .map_err(|_| LinkError::Other("bad key".into()))?,
        );
        let config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
            .max_message_size(Some(crate::synced::MAX_LINK_MESSAGE));
        let connector = if tls {
            Some(tokio_tungstenite::Connector::Rustls(
                tls_config().map_err(LinkError::Other)?,
            ))
        } else {
            None
        };
        let (socket, _) = match tokio::time::timeout(
            Duration::from_secs(15),
            tokio_tungstenite::connect_async_tls_with_config(req, Some(config), false, connector),
        )
        .await
        {
            Err(_) => return Err(LinkError::Other("The hub did not answer.".into())),
            Ok(Err(tokio_tungstenite::tungstenite::Error::Http(r)))
                if matches!(r.status().as_u16(), 401 | 403) =>
            {
                return Err(LinkError::Refused);
            }
            Ok(Err(e)) => {
                return Err(LinkError::Other(format!(
                    "Could not reach the hub: {}",
                    orca_core::net_error::describe(&e, false, true)
                )));
            }
            Ok(Ok(s)) => s,
        };
        let (mut sink, mut stream) = socket.split();
        let hello = DeviceMsg::Hello {
            device_id: self.device_id(),
            device_name: self.opts.device_name.clone(),
            platform: self.opts.platform.clone(),
            version: self.opts.version.clone(),
        };
        let text =
            |m: &DeviceMsg| Message::Text(serde_json::to_string(m).unwrap_or_default().into());
        sink.send(text(&hello))
            .await
            .map_err(|e| LinkError::Other(e.to_string()))?;
        // Welcome first.
        match tokio::time::timeout(Duration::from_secs(10), stream.next()).await {
            Ok(Some(Ok(Message::Text(t))))
                if matches!(
                    serde_json::from_str::<HubMsg>(&t),
                    Ok(HubMsg::Welcome { .. })
                ) => {}
            _ => {
                return Err(LinkError::Other(
                    "The hub did not welcome this device.".into(),
                ));
            }
        }
        self.set_status("linked", None);

        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<DeviceMsg>();
        let (snap_tx, mut snap_rx) = mpsc::unbounded_channel::<String>();
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<Cmd>();
        *self.cmds.lock().unwrap() = Some(cmd_tx);
        let mut subs: HashMap<String, Subscription> = HashMap::new();
        let follow = |rt: &Arc<ProjectRuntime>, subs: &mut HashMap<String, Subscription>| {
            if rt.read_only || subs.contains_key(rt.id()) {
                return;
            }
            let (sid, out, snap) = (rt.id().to_string(), out_tx.clone(), snap_tx.clone());
            let sub = rt.session.bus().subscribe(move |ev: &LiveEvent| {
                let _ = out.send(DeviceMsg::Event {
                    sid: sid.clone(),
                    event: ev.clone(),
                });
                if RESNAP.contains(&ev.kind.as_str()) {
                    let _ = snap.send(sid.clone());
                }
            });
            subs.insert(rt.id().to_string(), sub);
            let _ = snap_tx.send(rt.id().to_string());
        };
        if let Some(st) = state.upgrade() {
            for rt in st.projects.created() {
                follow(&rt, &mut subs);
            }
        }
        let mut ping = tokio::time::interval(Duration::from_secs(30));
        ping.tick().await;
        // This machine's remote changes waiting for approval (Migo Bridge config), when it has
        // a machine: sent when they change.
        let mut machine_tick = tokio::time::interval(MACHINE_POLL);
        let mut machine_last: Option<Vec<MachineItem>> = None;
        let result = loop {
            tokio::select! {
                _ = machine_tick.tick() => {
                    let Some(st) = state.upgrade() else { break Ok(()) };
                    if let Some(now) = machine_pending(&st).await
                        && machine_last.as_ref() != Some(&now)
                    {
                        let m = DeviceMsg::Machine { pending: now.clone() };
                        if sink.send(text(&m)).await.is_err() { break Ok(()); }
                        machine_last = Some(now);
                    }
                }
                Some(m) = out_rx.recv() => {
                    if sink.send(text(&m)).await.is_err() { break Ok(()); }
                }
                Some(sid) = snap_rx.recv() => {
                    let Some(st) = state.upgrade() else { break Ok(()) };
                    let Some(rt) = st.projects.created().into_iter().find(|r| r.id() == sid) else { continue };
                    if let Ok(snap) = rt.session.get_snapshot().await {
                        let m = DeviceMsg::Upsert {
                            sid: sid.clone(),
                            title: rt.info.name.clone(),
                            snapshot: crate::live::snapshot_json(&snap),
                        };
                        if sink.send(text(&m)).await.is_err() { break Ok(()); }
                    }
                }
                Some(cmd) = cmd_rx.recv() => {
                    let Some(st) = state.upgrade() else { break Ok(()) };
                    match cmd {
                        Cmd::Created(rt) => follow(&rt, &mut subs),
                        Cmd::ListChanged => {
                            let live: Vec<String> = st.projects.created().iter().map(|r| r.id().to_string()).collect();
                            let gone: Vec<String> = subs.keys().filter(|k| !live.contains(k)).cloned().collect();
                            for sid in gone {
                                subs.remove(&sid);
                                if sink.send(text(&DeviceMsg::Remove { sid })).await.is_err() { break; }
                            }
                        }
                    }
                }
                m = stream.next() => {
                    let Some(Ok(m)) = m else { break Ok(()) };
                    match m {
                        Message::Text(t) => {
                            if let Ok(HubMsg::Request { req, sid, relay }) = serde_json::from_str::<HubMsg>(&t) {
                                let (ok, error) = deliver(state, &sid, relay).await;
                                if sink.send(text(&DeviceMsg::Reply { req, ok, error })).await.is_err() { break Ok(()); }
                            }
                        }
                        Message::Close(_) => break Ok(()),
                        _ => {}
                    }
                }
                _ = ping.tick() => {
                    if sink.send(Message::Ping(Vec::new().into())).await.is_err() { break Ok(()); }
                }
                _ = self.wake.notified() => {
                    // Settings changed: start over with them.
                    let _ = sink.send(Message::Close(None)).await;
                    break Ok(());
                }
            }
            self.status.lock().unwrap().sessions = subs.len();
        };
        *self.cmds.lock().unwrap() = None;
        result
    }

    /// A sign-in at the hub: the URL to open. Remembers the verifier for the callback.
    fn begin_sign_in(&self, port: u16) -> Result<String, String> {
        let hub = self.hub().ok_or("Set the hub (the web UI host) first.")?;
        let state = random(24);
        let verifier = random(48);
        let redirect = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
        let url = with_query(
            &format!("{hub}{}", orca_core::sso::AUTHORIZE_PAGE),
            &[
                ("response_type", "code"),
                ("client_id", DEVICE_CLIENT_ID),
                ("redirect_uri", &redirect),
                ("state", &state),
                ("code_challenge", &pkce_challenge(&verifier)),
                ("code_challenge_method", "S256"),
                ("device_name", &self.opts.device_name),
            ],
        );
        let mut s = self.sign_ins.lock().unwrap();
        let t = now();
        s.retain(|_, v| v.expires > t);
        if s.len() >= 10 {
            return Err("Too many sign-ins are waiting; finish one first.".into());
        }
        s.insert(
            state,
            SignIn {
                verifier,
                hub,
                redirect,
                expires: t + SIGN_IN_TTL,
            },
        );
        Ok(url)
    }

    /// The callback: exchange the code for the device key and save it.
    async fn finish_sign_in(&self, code: &str, state: &str) -> Result<String, String> {
        let pending = self
            .sign_ins
            .lock()
            .unwrap()
            .remove(state)
            .filter(|s| s.expires > now())
            .ok_or("This sign-in is unknown or expired; start it again in the app.")?;
        let body = DeviceTokenRequest {
            code: code.into(),
            redirect_uri: pending.redirect.clone(),
            code_verifier: pending.verifier.clone(),
            device_name: self.opts.device_name.clone(),
            platform: self.opts.platform.clone(),
        };
        let r = self
            .http
            .post(format!("{}{DEVICE_TOKEN_PATH}", pending.hub))
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                format!(
                    "Could not reach the hub: {}",
                    orca_core::net_error::describe_http_error(&e)
                )
            })?;
        let status = r.status();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(v["error_description"]
                .as_str()
                .or(v["error"].as_str())
                .unwrap_or("The hub refused the sign-in.")
                .to_string());
        }
        let t: DeviceTokenResponse =
            serde_json::from_value(v).map_err(|_| "The hub's answer made no sense.")?;
        {
            let mut s = self.saved.lock().unwrap();
            s.key = Some(t.key);
            s.key_id = Some(t.key_id);
            s.username = Some(t.username.clone());
            if s.hub_url.is_none()
                && self.guess.lock().unwrap().hub.as_deref() != Some(&pending.hub)
            {
                s.hub_url = Some(pending.hub.clone());
            }
        }
        self.save();
        self.wake.notify_waiters();
        Ok(t.username)
    }

    /// Forget the device key (and revoke it at the hub, best effort).
    async fn sign_out(&self) {
        let (key, id) = {
            let mut s = self.saved.lock().unwrap();
            let k = (s.key.take(), s.key_id.take());
            s.username = None;
            k
        };
        self.save();
        if let (Some(key), Some(id), Some(hub)) = (key, id, self.hub()) {
            let _ = self
                .http
                .delete(format!("{hub}/api/account/keys/{id}"))
                .bearer_auth(key)
                .send()
                .await;
        }
        self.wake.notify_waiters();
    }

    fn update(&self, body: &Value) -> Result<(), String> {
        let mut s = self.saved.lock().unwrap();
        if let Some(e) = body.get("enabled") {
            s.enabled = e.as_bool();
        }
        if let Some(h) = body.get("hubUrl") {
            match h.as_str().map(str::trim).filter(|h| !h.is_empty()) {
                None => s.hub_url = None,
                Some(h) => {
                    let o = origin(h).ok_or("The hub must be an http(s) address.")?;
                    if s.hub_url.as_deref() != Some(&o) {
                        // Another hub: this device's key is not valid there.
                        s.key = None;
                        s.key_id = None;
                        s.username = None;
                    }
                    s.hub_url = Some(o);
                }
            }
        }
        drop(s);
        self.save();
        self.wake.notify_waiters();
        Ok(())
    }
}

/// TLS for a `wss://` hub: rustls with its own provider (the process may have more than one, so
/// none is installed globally) and the webpki roots.
pub(crate) fn tls_config() -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| e.to_string())?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(Arc::new(config))
}

enum LinkError {
    /// The hub refused the key (401/403).
    Refused,
    Other(String),
}

/// Do what the hub relayed to session `sid` here.
/// How often the machine's waiting changes are looked at.
const MACHINE_POLL: Duration = Duration::from_secs(5);

/// Calls this app's machine handler (`/api/machine/...`) directly, as the app itself.
async fn machine_call(
    st: &AppState,
    method: axum::http::Method,
    path: &str,
    body: Value,
) -> Option<(u16, Value)> {
    let f = crate::server::machine_fn(&st.options)?;
    let req = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .ok()?;
    let r = f(req).await;
    let status = r.status().as_u16();
    let bytes = axum::body::to_bytes(r.into_body(), 4 << 20).await.ok()?;
    Some((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

/// The machine's remote changes waiting for approval: ids and short titles (no change content).
async fn machine_pending(st: &AppState) -> Option<Vec<MachineItem>> {
    let (s, v) = machine_call(
        st,
        axum::http::Method::GET,
        "/api/machine/status",
        Value::Null,
    )
    .await?;
    if s != 200 {
        return None;
    }
    Some(
        v["pending"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| {
                let who = p["who"].as_str().unwrap_or("A router admin");
                Some(MachineItem {
                    id: p["id"].as_str()?.to_string(),
                    title: format!("{who} wants to change this machine's config"),
                })
            })
            .collect(),
    )
}

async fn deliver(state: &Weak<AppState>, sid: &str, relay: Relay) -> (bool, Option<String>) {
    let Some(st) = state.upgrade() else {
        return (false, Some("The app is closing.".into()));
    };
    if let Relay::Config { id, approve } = &relay {
        let path = format!("/api/machine/pending/{id}");
        let r = machine_call(
            &st,
            axum::http::Method::POST,
            &path,
            json!({"approve": approve}),
        )
        .await;
        let ok = matches!(r, Some((s, _)) if s < 300);
        st.audit.write(
            None,
            "sync.relayed",
            json!({"kind": "config", "id": id, "approve": approve, "ok": ok}),
        );
        return match r {
            Some((s, _)) if s < 300 => (true, None),
            Some((_, v)) => (
                false,
                Some(
                    v["error"]
                        .as_str()
                        .unwrap_or("The machine refused it.")
                        .to_string(),
                ),
            ),
            None => (false, Some("This app has no machine.".into())),
        };
    }
    let Some(rt) = st
        .projects
        .created()
        .into_iter()
        .find(|r| r.id() == sid && !r.read_only)
    else {
        return (
            false,
            Some("That session is no longer open on this device.".into()),
        );
    };
    let (kind, result) = match relay {
        Relay::Answer { id, answer } => (
            "answer",
            rt.session
                .answer_question(&id, &answer)
                .await
                .then_some(())
                .ok_or("That question was already answered.".to_string()),
        ),
        Relay::Permission { id, decision } => (
            "permission",
            rt.session
                .resolve_permission(&id, &decision)
                .await
                .then_some(())
                .ok_or("That approval was already resolved.".to_string()),
        ),
        Relay::Prompt { text } => (
            "prompt",
            match rt.session.submit_prompt(&text, "sync").await {
                None => Ok(()),
                Some(e) => Err(e),
            },
        ),
        Relay::Config { .. } => ("config", Err("Not a session request.".to_string())),
        Relay::Cancel => (
            "cancel",
            rt.session
                .cancel()
                .await
                .then_some(())
                .ok_or("Nothing was running.".to_string()),
        ),
    };
    st.audit.write(
        None,
        "sync.relayed",
        json!({"project": sid, "kind": kind, "ok": result.is_ok()}),
    );
    match result {
        Ok(()) => (true, None),
        Err(e) => (false, Some(e)),
    }
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/settings/sync", get(get_settings).put(put_settings))
        .route("/api/settings/sync/sign-in", post(sign_in))
        .route("/api/settings/sync/sign-out", post(sign_out))
        .route(CALLBACK_PATH, get(callback))
}

#[allow(clippy::result_large_err)]
fn client(state: &AppState) -> Result<Arc<SyncClient>, Response> {
    state
        .sync_client
        .clone()
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "Session sync is not available here."))
}

async fn get_settings(State(state): State<Arc<AppState>>) -> Response {
    match client(&state) {
        Ok(c) => {
            c.refresh_guess().await;
            no_store(c.view())
        }
        Err(r) => r,
    }
}

async fn put_settings(State(state): State<Arc<AppState>>, req: Request<Body>) -> Response {
    let c = match client(&state) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let body = body_json(req).await;
    if let Err(e) = c.update(&body) {
        return error(StatusCode::BAD_REQUEST, &e);
    }
    state.audit.write(
        None,
        "sync.settings",
        json!({"enabled": body.get("enabled"), "hub": c.hub()}),
    );
    no_store(c.view())
}

async fn sign_in(State(state): State<Arc<AppState>>) -> Response {
    let c = match client(&state) {
        Ok(c) => c,
        Err(r) => return r,
    };
    c.refresh_guess().await;
    match c.begin_sign_in(state.port) {
        Ok(url) => no_store(json!({"url": url})),
        Err(e) => error(StatusCode::BAD_REQUEST, &e),
    }
}

async fn sign_out(State(state): State<Arc<AppState>>) -> Response {
    let c = match client(&state) {
        Ok(c) => c,
        Err(r) => return r,
    };
    c.sign_out().await;
    state.audit.write(None, "sync.sign-out", json!({}));
    no_store(c.view())
}

#[derive(Deserialize)]
struct CallbackQuery {
    #[serde(default)]
    code: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    error: String,
}

fn page(title: &str, text: &str) -> Response {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let mut r = Html(format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><title>{t}</title>\
         <body style=\"font-family:system-ui,sans-serif;max-width:32rem;margin:4rem auto;padding:0 1rem\">\
         <h1 style=\"font-size:1.25rem\">{t}</h1><p>{x}</p></body>",
        t = esc(title),
        x = esc(text)
    ))
    .into_response();
    r.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    r
}

/// `GET /sso/device-callback?code&state`: the hub sent the browser back here.
async fn callback(State(state): State<Arc<AppState>>, Query(q): Query<CallbackQuery>) -> Response {
    let Some(c) = state.sync_client.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !q.error.is_empty() {
        c.sign_ins.lock().unwrap().remove(&q.state);
        return page(
            "Not signed in",
            "The sign-in was cancelled. You can close this tab.",
        );
    }
    match c.finish_sign_in(&q.code, &q.state).await {
        Ok(user) => {
            state
                .audit
                .write(None, "sync.signed-in", json!({"user": user}));
            page(
                "Signed in",
                &format!(
                    "This device now syncs its sessions as {user}. You can close this tab and go back to the app."
                ),
            )
        }
        Err(e) => page("Not signed in", &e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_are_scheme_host_and_port() {
        assert_eq!(
            origin("https://Host.example:8093/x/y?z").as_deref(),
            Some("https://host.example:8093")
        );
        assert_eq!(origin("http://h/").as_deref(), Some("http://h"));
        assert_eq!(origin("ftp://h/"), None);
        assert_eq!(origin("not a url"), None);
    }

    #[test]
    fn settings_keep_a_device_id_and_drop_the_key_for_another_hub() {
        let dir = tempfile::tempdir().unwrap();
        let opts = SyncOptions {
            device_name: "PC".into(),
            platform: "windows".into(),
            version: "0".into(),
            find_hub: None,
        };
        let c = SyncClient::new(opts.clone(), dir.path());
        let id = c.device_id();
        assert_eq!(id.len(), 16);
        assert!(!c.enabled(), "off without router mode");
        c.update(&json!({"hubUrl": "http://hub:8093/whatever", "enabled": true}))
            .unwrap();
        c.saved.lock().unwrap().key = Some("abk_x".into());
        c.save();
        let c = SyncClient::new(opts.clone(), dir.path());
        assert_eq!(c.device_id(), id);
        assert_eq!(c.hub().as_deref(), Some("http://hub:8093"));
        assert!(c.enabled() && c.key().is_some());
        c.update(&json!({"hubUrl": "http://other:8093"})).unwrap();
        assert!(c.key().is_none());
        assert!(c.update(&json!({"hubUrl": "file:///x"})).is_err());
        let url = c.begin_sign_in(4242).unwrap();
        assert!(url.starts_with(
            "http://other:8093/oauth/authorize?response_type=code&client_id=abhoth-device"
        ));
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A4242%2Fsso%2Fdevice-callback"));
        assert!(url.contains("code_challenge_method=S256"));
    }

    #[test]
    fn wss_hubs_get_a_tls_config_of_their_own() {
        assert!(tls_config().is_ok());
    }
}
