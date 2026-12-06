//! Shared sessions, the hub side (D160, `docs/design/SESSION-SYNC.md`): this web UI host keeps
//! the sessions that devices (the desktop app) upload over their link, per user, and relays
//! answers to their pending questions and tool approvals back to the device that runs the agent.
//!
//! * `GET /api/synced/link` (websocket, a device or user API key): the device's link. It says
//!   [`DeviceMsg::Hello`], gets [`HubMsg::Welcome`], then uploads [`DeviceMsg::Upsert`] (a
//!   session's snapshot) and [`DeviceMsg::Event`] (its live events); the hub sends
//!   [`HubMsg::Request`]s and the device answers each with [`DeviceMsg::Reply`].
//! * `GET /api/synced`: the caller's synced sessions ([`SyncedSummary`]).
//! * `GET /api/synced/pending`: their pending questions and approvals ([`PendingItem`]).
//! * `GET /api/synced/{key}`: one session (`{session, snapshot, events}`).
//! * `GET /api/synced/{key}/stream`: server-sent events: `snapshot`, `event`, `presence`, `removed`.
//! * `POST /api/synced/{key}/relay` ([`Relay`]): answer, approve, prompt or cancel; waits for the
//!   device's reply (15 s).
//! * `DELETE /api/synced/{key}`: forget a session (an offline device's leftovers).
//!
//! Only the same user ever sees or answers a session (admins included: these are people's own
//! sessions). The login middleware's rules apply (cookie: CSRF and Origin; API keys). Sessions
//! are kept on disk (`<state>/synced/<user>/`) so a restart keeps the last state. Everything a
//! relay does is in the audit log, never an answer's or a prompt's text.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::{SinkExt, StreamExt};
use orca_core::live::{LiveEvent, types};
use orca_core::sync::{
    DeviceMsg, HubMsg, LINK_PATH, MachineItem, PendingItem, Relay, SESSIONS_PATH, SyncedSummary,
    clean_device_name,
};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::login::endpoints::no_store;
use crate::login::{Principal, Via, error, principal_of};
use crate::server::AppState;

/// Sessions one user may have synced at once.
pub const MAX_SESSIONS_PER_USER: usize = 200;
/// Live events kept per session after its snapshot (a device re-uploads at every turn end).
const MAX_EVENTS: usize = 5000;
/// Largest link message (a long session's snapshot carries its whole history).
pub const MAX_LINK_MESSAGE: usize = 16 * 1024 * 1024;
/// How long a relay waits for the device.
const RELAY_TIMEOUT: Duration = Duration::from_secs(15);
/// How often a link checks its key is still valid (revoked: the link closes).
const KEY_CHECK: Duration = Duration::from_secs(20);

/// A session id or device id as it may appear in a key: short, URL-safe.
fn id_ok(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// (id, question or tool).
type IdText = (String, String);

struct Entry {
    device_id: String,
    device_name: String,
    platform: String,
    sid: String,
    title: String,
    snapshot: Value,
    events: VecDeque<LiveEvent>,
    updated: i64,
    tx: broadcast::Sender<String>,
}

impl Entry {
    fn key(&self) -> String {
        format!("{}:{}", self.device_id, self.sid)
    }

    fn pending(&self) -> (Vec<IdText>, Vec<IdText>) {
        let mut questions: Vec<(String, String)> = self.snapshot["pendingQuestions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|q| {
                Some((
                    q["id"].as_str()?.to_string(),
                    q["question"].as_str().unwrap_or("").to_string(),
                ))
            })
            .collect();
        let mut perms: Vec<(String, String)> = self.snapshot["pendingPermissions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| {
                Some((
                    p["id"].as_str()?.to_string(),
                    p["tool"].as_str().unwrap_or("").to_string(),
                ))
            })
            .collect();
        // Events after the snapshot add and resolve them.
        for e in &self.events {
            let id = e.data["id"].as_str().unwrap_or("").to_string();
            match e.kind.as_str() {
                types::QUESTION => {
                    questions.push((id, e.data["question"].as_str().unwrap_or("").to_string()))
                }
                types::QUESTION_RESOLVED => questions.retain(|(q, _)| *q != id),
                types::PERMISSION => {
                    perms.push((id, e.data["tool"].as_str().unwrap_or("").to_string()))
                }
                types::PERMISSION_RESOLVED => perms.retain(|(p, _)| *p != id),
                _ => {}
            }
        }
        (questions, perms)
    }

    fn busy(&self) -> bool {
        let mut busy = self.snapshot["busy"].as_bool().unwrap_or(false);
        for e in &self.events {
            match e.kind.as_str() {
                types::TURN_START => busy = true,
                types::TURN_END => busy = false,
                types::BUSY => busy = e.data["busy"].as_bool().unwrap_or(busy),
                _ => {}
            }
        }
        busy
    }

    fn summary(&self, online: bool) -> SyncedSummary {
        let (q, p) = self.pending();
        SyncedSummary {
            key: self.key(),
            device_id: self.device_id.clone(),
            device_name: self.device_name.clone(),
            platform: self.platform.clone(),
            title: self.title.clone(),
            model: self.snapshot["model"].as_str().map(str::to_string),
            busy: self.busy(),
            online,
            pending_questions: q.len(),
            pending_permissions: p.len(),
            updated: self.updated,
        }
    }

    fn saved(&self) -> Value {
        json!({
            "deviceId": self.device_id,
            "deviceName": self.device_name,
            "platform": self.platform,
            "sid": self.sid,
            "title": self.title,
            "snapshot": self.snapshot,
            "updated": self.updated,
        })
    }
}

struct DeviceLink {
    conn: u64,
    name: String,
    tx: mpsc::UnboundedSender<String>,
    /// The machine's remote changes waiting for approval (D160: Migo Bridge config).
    machine: Vec<MachineItem>,
}

/// Told about every pending item of a user (each time something may have changed; it keeps
/// track of what it already announced). The push notifications hang off this.
pub type PendingHook = Arc<dyn Fn(i64, Vec<PendingItem>) + Send + Sync>;

type Waiting = HashMap<String, (u64, oneshot::Sender<(bool, Option<String>)>)>;

#[derive(Default)]
struct Inner {
    /// (user, key) → session.
    sessions: HashMap<(i64, String), Entry>,
    /// (user, device id) → its link, while up.
    links: HashMap<(i64, String), DeviceLink>,
    /// Relays waiting for a device's reply: request id → (link, answer).
    waiting: Waiting,
}

/// The synced sessions of every user, and the links of their devices.
pub struct Synced {
    inner: Mutex<Inner>,
    dir: Option<PathBuf>,
    next: AtomicU64,
    hook: Mutex<Option<PendingHook>>,
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

fn file_name(key: &str) -> String {
    // Keys are URL-safe ids with one ':'; on disk the ':' becomes '~' (Windows forbids ':').
    format!("{}.json", key.replace(':', "~"))
}

impl Synced {
    /// Kept under `dir` (`None`: memory only), loaded from there now.
    pub fn new(dir: Option<PathBuf>) -> Self {
        let s = Self {
            inner: Mutex::new(Inner::default()),
            dir,
            next: AtomicU64::new(1),
            hook: Mutex::new(None),
        };
        s.load();
        s
    }

    fn load(&self) {
        let Some(dir) = &self.dir else { return };
        let Ok(users) = std::fs::read_dir(dir) else {
            return;
        };
        let mut inner = self.inner.lock().unwrap();
        for u in users.flatten() {
            let Ok(uid) = u.file_name().to_string_lossy().parse::<i64>() else {
                continue;
            };
            let Ok(files) = std::fs::read_dir(u.path()) else {
                continue;
            };
            for f in files.flatten() {
                let Some(v) = std::fs::read(f.path())
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                else {
                    continue;
                };
                let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
                let (device_id, sid) = (s("deviceId"), s("sid"));
                if !id_ok(&device_id) || !id_ok(&sid) {
                    continue;
                }
                let e = Entry {
                    device_id,
                    device_name: s("deviceName"),
                    platform: s("platform"),
                    sid,
                    title: s("title"),
                    snapshot: v["snapshot"].clone(),
                    events: VecDeque::new(),
                    updated: v["updated"].as_i64().unwrap_or(0),
                    tx: broadcast::channel(256).0,
                };
                inner.sessions.insert((uid, e.key()), e);
            }
        }
    }

    fn persist(&self, uid: i64, key: &str, v: Option<Value>) {
        let Some(dir) = &self.dir else { return };
        let dir = dir.join(uid.to_string());
        let path = dir.join(file_name(key));
        // Off the async threads; a failed write only loses the copy a restart would load.
        let job = move || match v {
            Some(v) => {
                let _ = std::fs::create_dir_all(&dir);
                let tmp = path.with_extension("tmp");
                if std::fs::write(&tmp, v.to_string()).is_ok() {
                    let _ = std::fs::rename(&tmp, &path);
                }
            }
            None => {
                let _ = std::fs::remove_file(&path);
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                h.spawn_blocking(job);
            }
            Err(_) => job(),
        }
    }

    fn online(inner: &Inner, uid: i64, device: &str) -> bool {
        inner.links.contains_key(&(uid, device.to_string()))
    }

    /// The user's sessions, newest first.
    pub fn list(&self, uid: i64) -> Vec<SyncedSummary> {
        let inner = self.inner.lock().unwrap();
        let mut v: Vec<SyncedSummary> = inner
            .sessions
            .iter()
            .filter(|((u, _), _)| *u == uid)
            .map(|(_, e)| e.summary(Self::online(&inner, uid, &e.device_id)))
            .collect();
        v.sort_by(|a, b| b.updated.cmp(&a.updated).then(a.key.cmp(&b.key)));
        v
    }

    /// Who hears about pending items (the push notifications).
    pub fn set_hook(&self, hook: PendingHook) {
        *self.hook.lock().unwrap() = Some(hook);
    }

    fn announce(&self, uid: i64) {
        let hook = self.hook.lock().unwrap().clone();
        if let Some(h) = hook {
            h(uid, self.pending(uid));
        }
    }

    /// The user's pending questions, approvals and machine changes, across their devices.
    pub fn pending(&self, uid: i64) -> Vec<PendingItem> {
        let inner = self.inner.lock().unwrap();
        let mut out = Vec::new();
        for ((u, device), l) in &inner.links {
            if *u != uid {
                continue;
            }
            for m in &l.machine {
                out.push(PendingItem {
                    kind: "config".into(),
                    session: device.clone(),
                    id: m.id.clone(),
                    title: m.title.clone(),
                    device_name: l.name.clone(),
                });
            }
        }
        for ((u, key), e) in &inner.sessions {
            if *u != uid {
                continue;
            }
            let (q, p) = e.pending();
            for (id, _) in q {
                out.push(PendingItem {
                    kind: "question".into(),
                    session: key.clone(),
                    id,
                    title: format!("{} asks a question", e.title),
                    device_name: e.device_name.clone(),
                });
            }
            for (id, tool) in p {
                out.push(PendingItem {
                    kind: "permission".into(),
                    session: key.clone(),
                    id,
                    title: format!("{} wants to run {tool}", e.title),
                    device_name: e.device_name.clone(),
                });
            }
        }
        out.sort_by(|a, b| a.session.cmp(&b.session).then(a.id.cmp(&b.id)));
        out
    }

    /// One session: its summary, snapshot and the events since.
    pub fn get(&self, uid: i64, key: &str) -> Option<Value> {
        let inner = self.inner.lock().unwrap();
        let e = inner.sessions.get(&(uid, key.to_string()))?;
        Some(json!({
            "session": e.summary(Self::online(&inner, uid, &e.device_id)),
            "snapshot": e.snapshot,
            "events": e.events,
        }))
    }

    fn subscribe(&self, uid: i64, key: &str) -> Option<(Value, broadcast::Receiver<String>)> {
        let inner = self.inner.lock().unwrap();
        let e = inner.sessions.get(&(uid, key.to_string()))?;
        let rx = e.tx.subscribe();
        Some((
            json!({
                "session": e.summary(Self::online(&inner, uid, &e.device_id)),
                "snapshot": e.snapshot,
                "events": e.events,
            }),
            rx,
        ))
    }

    /// Forget a session; true when there was one.
    pub fn forget(&self, uid: i64, key: &str) -> bool {
        let gone = self
            .inner
            .lock()
            .unwrap()
            .sessions
            .remove(&(uid, key.to_string()));
        if let Some(e) = &gone {
            let _ = e.tx.send(json!({"type": "removed"}).to_string());
            self.persist(uid, key, None);
        }
        gone.is_some()
    }

    // ---- the device side ----

    fn attach(&self, uid: i64, device: &str, name: &str, tx: mpsc::UnboundedSender<String>) -> u64 {
        let conn = self.next.fetch_add(1, Ordering::SeqCst);
        let mut inner = self.inner.lock().unwrap();
        // A second link of the same device replaces the first (its sender drops: it closes).
        inner.links.insert(
            (uid, device.to_string()),
            DeviceLink {
                conn,
                name: name.to_string(),
                tx,
                machine: Vec::new(),
            },
        );
        Self::presence(&inner, uid, device, true);
        conn
    }

    fn detach(&self, uid: i64, device: &str, conn: u64) {
        let mut inner = self.inner.lock().unwrap();
        if inner
            .links
            .get(&(uid, device.to_string()))
            .is_some_and(|l| l.conn == conn)
        {
            inner.links.remove(&(uid, device.to_string()));
            Self::presence(&inner, uid, device, false);
        }
        // Relays waiting on this link fail now rather than at their timeout.
        let gone: Vec<String> = inner
            .waiting
            .iter()
            .filter(|(_, (c, _))| *c == conn)
            .map(|(k, _)| k.clone())
            .collect();
        for k in gone {
            if let Some((_, tx)) = inner.waiting.remove(&k) {
                let _ = tx.send((false, Some("The device went offline.".into())));
            }
        }
    }

    fn presence(inner: &Inner, uid: i64, device: &str, online: bool) {
        let msg = json!({"type": "presence", "online": online}).to_string();
        for ((u, _), e) in &inner.sessions {
            if *u == uid && e.device_id == device {
                let _ = e.tx.send(msg.clone());
            }
        }
    }

    /// A device uploaded a session's state. False: over the per-user limit.
    fn upsert(
        &self,
        uid: i64,
        device: (&str, &str, &str),
        sid: &str,
        title: &str,
        snapshot: Value,
    ) -> bool {
        let (device_id, device_name, platform) = device;
        let key = format!("{device_id}:{sid}");
        let mut inner = self.inner.lock().unwrap();
        let count = inner.sessions.keys().filter(|(u, _)| *u == uid).count();
        let k = (uid, key.clone());
        if !inner.sessions.contains_key(&k) && count >= MAX_SESSIONS_PER_USER {
            return false;
        }
        let last_seq = snapshot["lastSeq"].as_i64().unwrap_or(0);
        let online = Self::online(&inner, uid, device_id);
        let e = inner.sessions.entry(k).or_insert_with(|| Entry {
            device_id: device_id.to_string(),
            device_name: device_name.to_string(),
            platform: platform.to_string(),
            sid: sid.to_string(),
            title: String::new(),
            snapshot: Value::Null,
            events: VecDeque::new(),
            updated: 0,
            tx: broadcast::channel(256).0,
        });
        e.device_name = device_name.to_string();
        e.platform = platform.to_string();
        e.title = title.chars().take(120).collect();
        e.snapshot = snapshot;
        e.events.retain(|ev| ev.seq > last_seq);
        e.updated = now();
        let _ = e.tx.send(
            json!({"type": "snapshot", "session": e.summary(online), "snapshot": e.snapshot, "events": e.events})
                .to_string(),
        );
        let saved = e.saved();
        drop(inner);
        self.persist(uid, &key, Some(saved));
        self.announce(uid);
        true
    }

    /// The device's machine changes waiting for approval.
    fn set_machine(&self, uid: i64, device: &str, conn: u64, mut items: Vec<MachineItem>) {
        items.truncate(50);
        for m in &mut items {
            m.title = m.title.chars().take(120).collect();
        }
        {
            let mut inner = self.inner.lock().unwrap();
            match inner.links.get_mut(&(uid, device.to_string())) {
                Some(l) if l.conn == conn => l.machine = items,
                _ => return,
            }
        }
        self.announce(uid);
    }

    fn event(&self, uid: i64, device_id: &str, sid: &str, ev: LiveEvent) {
        let key = format!("{device_id}:{sid}");
        let mut inner = self.inner.lock().unwrap();
        let Some(e) = inner.sessions.get_mut(&(uid, key)) else {
            return;
        };
        // Already in the snapshot: the device sends an event and the snapshot it triggers
        // (RESNAP) in either order, so a snapshot taken after the event can arrive first. Kept,
        // the event would count its question or approval a second time (CI flake: 4 pending
        // items for 2), until the next snapshot.
        if ev.seq <= e.snapshot["lastSeq"].as_i64().unwrap_or(0) {
            return;
        }
        if e.events.len() >= MAX_EVENTS {
            e.events.pop_front();
        }
        let _ = e.tx.send(json!({"type": "event", "event": ev}).to_string());
        let asks = matches!(ev.kind.as_str(), types::QUESTION | types::PERMISSION);
        e.events.push_back(ev);
        e.updated = now();
        drop(inner);
        if asks {
            self.announce(uid);
        }
    }

    fn reply(&self, conn: u64, req: &str, ok: bool, err: Option<String>) {
        let mut inner = self.inner.lock().unwrap();
        if inner.waiting.get(req).is_some_and(|(c, _)| *c == conn)
            && let Some((_, tx)) = inner.waiting.remove(req)
        {
            let _ = tx.send((ok, err));
        }
    }

    /// Send `relay` to the device that runs session `key` and wait for its reply.
    pub async fn relay(&self, uid: i64, key: &str, relay: Relay) -> Result<(), String> {
        let (device, sid) = {
            let inner = self.inner.lock().unwrap();
            let Some(e) = inner.sessions.get(&(uid, key.to_string())) else {
                return Err("No such session.".into());
            };
            (e.device_id.clone(), e.sid.clone())
        };
        self.request(uid, &device, sid, relay).await
    }

    /// Approve or reject a machine change waiting on one of the user's devices.
    pub async fn decide_config(
        &self,
        uid: i64,
        device: &str,
        id: &str,
        approve: bool,
    ) -> Result<(), String> {
        {
            let inner = self.inner.lock().unwrap();
            let known = inner
                .links
                .get(&(uid, device.to_string()))
                .is_some_and(|l| l.machine.iter().any(|m| m.id == id));
            if !known {
                return Err("No such change waiting.".into());
            }
        }
        let relay = Relay::Config {
            id: id.to_string(),
            approve,
        };
        self.request(uid, device, String::new(), relay).await
    }

    async fn request(
        &self,
        uid: i64,
        device: &str,
        sid: String,
        relay: Relay,
    ) -> Result<(), String> {
        let rx = {
            let mut inner = self.inner.lock().unwrap();
            let Some(link) = inner.links.get(&(uid, device.to_string())) else {
                return Err("The device that runs this session is offline.".into());
            };
            let req = crate::util::short_id(16);
            let msg = serde_json::to_string(&HubMsg::Request {
                req: req.clone(),
                sid,
                relay,
            })
            .unwrap_or_default();
            if link.tx.send(msg).is_err() {
                return Err("The device that runs this session is offline.".into());
            }
            let (tx, rx) = oneshot::channel();
            let conn = link.conn;
            inner.waiting.insert(req.clone(), (conn, tx));
            (req, rx)
        };
        let (req, rx) = rx;
        match tokio::time::timeout(RELAY_TIMEOUT, rx).await {
            Ok(Ok((true, _))) => Ok(()),
            Ok(Ok((false, e))) => Err(e.unwrap_or_else(|| "The device refused it.".into())),
            _ => {
                self.inner.lock().unwrap().waiting.remove(&req);
                Err("The device did not answer in time.".into())
            }
        }
    }

    /// The device names currently linked for a user (for the tests and the status line).
    pub fn linked_devices(&self, uid: i64) -> Vec<String> {
        let inner = self.inner.lock().unwrap();
        let mut v: Vec<String> = inner
            .links
            .iter()
            .filter(|((u, _), _)| *u == uid)
            .map(|(_, l)| l.name.clone())
            .collect();
        v.sort();
        v
    }
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(LINK_PATH, get(link))
        .route(SESSIONS_PATH, get(list))
        .route("/api/synced/pending", get(pending))
        .route("/api/synced/{key}", get(one).delete(forget))
        .route("/api/synced/{key}/stream", get(stream))
        .route("/api/synced/{key}/relay", post(relay))
        .route(
            "/api/synced/devices/{device}/config/{id}",
            post(decide_config),
        )
        .route("/api/admin/device-keys", get(device_keys))
        .route(
            "/api/admin/device-keys/{id}",
            axum::routing::delete(revoke_device_key),
        )
}

/// Every user's device keys (admins: Settings > Service keys > Devices), with their owner and
/// whether the device is linked now.
async fn device_keys(State(state): State<Arc<AppState>>) -> Response {
    let db = &state.login.db;
    let list: Vec<Value> = db
        .device_keys()
        .iter()
        .map(|k| {
            let mut v = json!(k);
            v["owner"] = json!(db.user(k.user_id).map(|u| u.username));
            v
        })
        .collect();
    no_store(json!({"keys": list}))
}

async fn revoke_device_key(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    req: Request<Body>,
) -> Response {
    let p = match who(&req) {
        Ok(p) => p,
        Err(r) => return r,
    };
    if !state.login.db.delete_device_key(id) {
        return error(StatusCode::NOT_FOUND, "No such device key.");
    }
    state.login.record(
        "apikey.revoked",
        Some(&p),
        None,
        ip_of(&req).as_deref(),
        json!({"key": id, "kind": "device"}),
    );
    no_store(json!({"ok": true}))
}

#[allow(clippy::result_large_err)]
fn who(req: &Request<Body>) -> Result<Principal, Response> {
    principal_of(req).ok_or_else(|| error(StatusCode::UNAUTHORIZED, "Sign in first."))
}

fn ip_of(req: &Request<Body>) -> Option<String> {
    req.extensions()
        .get::<crate::login::Current>()
        .and_then(|c| c.seen.ip_text())
}

async fn list(State(state): State<Arc<AppState>>, req: Request<Body>) -> Response {
    let p = match who(&req) {
        Ok(p) => p,
        Err(r) => return r,
    };
    no_store(json!({"sessions": state.synced.list(p.user_id)}))
}

async fn pending(State(state): State<Arc<AppState>>, req: Request<Body>) -> Response {
    let p = match who(&req) {
        Ok(p) => p,
        Err(r) => return r,
    };
    no_store(json!({"pending": state.synced.pending(p.user_id)}))
}

async fn one(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
    req: Request<Body>,
) -> Response {
    let p = match who(&req) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match state.synced.get(p.user_id, &key) {
        Some(v) => no_store(v),
        None => error(StatusCode::NOT_FOUND, "No such session."),
    }
}

async fn forget(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
    req: Request<Body>,
) -> Response {
    let p = match who(&req) {
        Ok(p) => p,
        Err(r) => return r,
    };
    if !state.synced.forget(p.user_id, &key) {
        return error(StatusCode::NOT_FOUND, "No such session.");
    }
    state.audit.write(
        Some(&p.caller(ip_of(&req))),
        "synced.forget",
        json!({"session": key}),
    );
    no_store(json!({"ok": true}))
}

async fn stream(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
    req: Request<Body>,
) -> Response {
    let p = match who(&req) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let Some((first, rx)) = state.synced.subscribe(p.user_id, &key) else {
        return error(StatusCode::NOT_FOUND, "No such session.");
    };
    let mut first = first;
    first["type"] = json!("snapshot");
    let head = futures_util::stream::once(async move {
        Ok::<_, std::convert::Infallible>(SseEvent::default().data(first.to_string()))
    });
    let rest = futures_util::stream::unfold(rx, |mut rx| async move {
        let data = match rx.recv().await {
            Ok(msg) => msg,
            // Fell behind: tell the viewer to reload.
            Err(broadcast::error::RecvError::Lagged(_)) => json!({"type": "reload"}).to_string(),
            Err(broadcast::error::RecvError::Closed) => return None,
        };
        Some((
            Ok::<_, std::convert::Infallible>(SseEvent::default().data(data)),
            rx,
        ))
    });
    let mut r = Sse::new(head.chain(rest))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response();
    r.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    // Proxies (nginx) must not buffer the stream.
    r.headers_mut().insert(
        "x-accel-buffering",
        axum::http::HeaderValue::from_static("no"),
    );
    r
}

async fn relay(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
    req: Request<Body>,
) -> Response {
    let p = match who(&req) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let ip = ip_of(&req);
    let bytes = axum::body::to_bytes(req.into_body(), 256 * 1024)
        .await
        .unwrap_or_default();
    let Ok(r) = serde_json::from_slice::<Relay>(&bytes) else {
        return error(
            StatusCode::BAD_REQUEST,
            "Expected {\"kind\": \"answer\"|\"permission\"|\"prompt\"|\"cancel\", …}.",
        );
    };
    if let Relay::Permission { decision, .. } = &r
        && !matches!(decision.as_str(), "yes" | "all" | "no")
    {
        return error(StatusCode::BAD_REQUEST, "decision: yes, all or no.");
    }
    if let Relay::Prompt { text } = &r
        && text.trim().is_empty()
    {
        return error(StatusCode::BAD_REQUEST, "Say something.");
    }
    let (kind, id) = match &r {
        Relay::Answer { id, .. } => ("answer", Some(id.clone())),
        Relay::Permission { id, decision } => ("permission", Some(format!("{id} ({decision})"))),
        Relay::Prompt { .. } => ("prompt", None),
        Relay::Cancel => ("cancel", None),
        Relay::Config { .. } => {
            return error(
                StatusCode::BAD_REQUEST,
                "Machine changes: POST /api/synced/devices/{device}/config/{id}.",
            );
        }
    };
    let result = state.synced.relay(p.user_id, &key, r).await;
    state.audit.write(
        Some(&p.caller(ip)),
        "synced.relay",
        json!({"session": key, "kind": kind, "id": id, "ok": result.is_ok(), "error": result.as_ref().err()}),
    );
    match result {
        Ok(()) => no_store(json!({"ok": true})),
        Err(e) if e == "No such session." => error(StatusCode::NOT_FOUND, &e),
        Err(e) => no_store(json!({"ok": false, "error": e})),
    }
}

/// `POST /api/synced/devices/{device}/config/{id}` `{approve}`: a machine change waiting on one
/// of the caller's devices.
async fn decide_config(
    State(state): State<Arc<AppState>>,
    Path((device, id)): Path<(String, String)>,
    req: Request<Body>,
) -> Response {
    let p = match who(&req) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let ip = ip_of(&req);
    let bytes = axum::body::to_bytes(req.into_body(), 4096)
        .await
        .unwrap_or_default();
    let Some(approve) = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| v["approve"].as_bool())
    else {
        return error(
            StatusCode::BAD_REQUEST,
            "Expected {\"approve\": true|false}.",
        );
    };
    let result = state
        .synced
        .decide_config(p.user_id, &device, &id, approve)
        .await;
    state.audit.write(
        Some(&p.caller(ip)),
        "synced.config",
        json!({"device": device, "id": id, "approve": approve, "ok": result.is_ok(), "error": result.as_ref().err()}),
    );
    match result {
        Ok(()) => no_store(json!({"ok": true})),
        Err(e) if e == "No such change waiting." => error(StatusCode::NOT_FOUND, &e),
        Err(e) => no_store(json!({"ok": false, "error": e})),
    }
}

// ---- the link ----

async fn link(
    State(state): State<Arc<AppState>>,
    ws: WebSocketUpgrade,
    req: Request<Body>,
) -> Response {
    let p = match who(&req) {
        Ok(p) => p,
        Err(r) => return r,
    };
    // A device links with its key: the browser's cookie session never links.
    let Via::ApiKey(key_id) = p.via else {
        return error(
            StatusCode::FORBIDDEN,
            "Devices link with their device key (Sign in with Abhoth), not a browser session.",
        );
    };
    let ip = ip_of(&req);
    ws.max_message_size(MAX_LINK_MESSAGE)
        .on_upgrade(move |socket| serve_link(state, socket, p, key_id, ip))
}

async fn serve_link(
    state: Arc<AppState>,
    socket: WebSocket,
    p: Principal,
    key_id: i64,
    ip: Option<String>,
) {
    let (mut sink, mut stream) = socket.split();
    // First the device says who it is.
    let hello = tokio::time::timeout(Duration::from_secs(10), stream.next()).await;
    let Ok(Some(Ok(Message::Text(t)))) = hello else {
        return;
    };
    let Ok(DeviceMsg::Hello {
        device_id,
        device_name,
        platform,
        version,
    }) = serde_json::from_str::<DeviceMsg>(&t)
    else {
        let _ = sink
            .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                code: 1008,
                reason: "say hello first".into(),
            })))
            .await;
        return;
    };
    let name = clean_device_name(&device_name).unwrap_or_else(|| "Device".into());
    let platform: String = platform
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(16)
        .collect();
    if !id_ok(&device_id) {
        return;
    }
    let caller = p.caller(ip);
    let uid = p.user_id;
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let conn = state.synced.attach(uid, &device_id, &name, tx.clone());
    state.audit.write(
        Some(&caller),
        "synced.link",
        json!({"device": device_id, "name": name, "platform": platform, "version": version, "key": key_id}),
    );
    let welcome = serde_json::to_string(&HubMsg::Welcome {
        username: p.username.clone(),
    })
    .unwrap_or_default();
    let _ = tx.send(welcome);
    let writer = tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            if sink.send(Message::Text(m.into())).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });
    let mut check = tokio::time::interval(KEY_CHECK);
    check.tick().await;
    let why = loop {
        tokio::select! {
            m = stream.next() => {
                let Some(Ok(m)) = m else { break "closed" };
                let Message::Text(t) = m else { continue };
                match serde_json::from_str::<DeviceMsg>(&t) {
                    Ok(DeviceMsg::Upsert { sid, title, snapshot }) => {
                        if id_ok(&sid)
                            && !state.synced.upsert(uid, (&device_id, &name, &platform), &sid, &title, snapshot)
                        {
                            tracing::debug!("synced: session limit reached for user {uid}");
                        }
                    }
                    Ok(DeviceMsg::Event { sid, event }) => {
                        state.synced.event(uid, &device_id, &sid, event);
                    }
                    Ok(DeviceMsg::Remove { sid }) => {
                        state.synced.forget(uid, &format!("{device_id}:{sid}"));
                    }
                    Ok(DeviceMsg::Machine { pending }) => {
                        state.synced.set_machine(uid, &device_id, conn, pending);
                    }
                    Ok(DeviceMsg::Reply { req, ok, error }) => {
                        state.synced.reply(conn, &req, ok, error);
                    }
                    Ok(DeviceMsg::Hello { .. }) | Err(_) => {}
                }
            }
            _ = check.tick() => {
                // A revoked key or a disabled account ends the link.
                let db = &state.login.db;
                if !db.api_key_exists(key_id) || db.user(uid).is_none_or(|u| u.disabled) {
                    break "revoked";
                }
            }
        }
    };
    state.synced.detach(uid, &device_id, conn);
    writer.abort();
    state.audit.write(
        Some(&caller),
        "synced.unlink",
        json!({"device": device_id, "why": why}),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(seq: i64, kind: &str, data: Value) -> LiveEvent {
        LiveEvent {
            seq,
            kind: kind.into(),
            at: String::new(),
            data,
        }
    }

    #[tokio::test]
    async fn an_event_the_snapshot_already_has_is_not_counted_again() {
        let s = Synced::new(None);
        let (tx, _rx) = mpsc::unbounded_channel();
        s.attach(1, "dev1", "PC", tx);
        // The snapshot taken after events 6 and 7 arrives before them.
        s.upsert(
            1,
            ("dev1", "PC", "windows"),
            "p1",
            "openorca",
            json!({"lastSeq": 7,
                "pendingQuestions": [{"id": "q1", "question": "Which?", "options": []}],
                "pendingPermissions": [{"id": "perm1", "tool": "bash", "risk": "high"}]}),
        );
        s.event(
            1,
            "dev1",
            "p1",
            ev(
                6,
                types::QUESTION,
                json!({"id": "q1", "question": "Which?", "options": []}),
            ),
        );
        s.event(
            1,
            "dev1",
            "p1",
            ev(7, types::PERMISSION, json!({"id": "perm1", "tool": "bash"})),
        );
        assert_eq!(s.pending(1).len(), 2);
        // A later event still counts.
        s.event(
            1,
            "dev1",
            "p1",
            ev(8, types::QUESTION_RESOLVED, json!({"id": "q1"})),
        );
        assert_eq!(s.pending(1).len(), 1);
    }

    #[tokio::test]
    async fn pending_items_follow_the_snapshot_and_later_events() {
        let s = Synced::new(None);
        let (tx, _rx) = mpsc::unbounded_channel();
        s.attach(1, "dev1", "PC", tx);
        assert!(s.upsert(
            1,
            ("dev1", "PC", "windows"),
            "p1",
            "openorca",
            json!({"lastSeq": 5, "busy": false, "pendingPermissions": [{"id": "perm1", "tool": "bash", "risk": "high"}]}),
        ));
        s.event(1, "dev1", "p1", ev(6, types::TURN_START, json!({})));
        s.event(
            1,
            "dev1",
            "p1",
            ev(
                7,
                types::QUESTION,
                json!({"id": "q1", "question": "Which?", "options": []}),
            ),
        );
        let list = s.list(1);
        assert_eq!(list.len(), 1);
        assert!(list[0].busy && list[0].online);
        assert_eq!(
            (list[0].pending_questions, list[0].pending_permissions),
            (1, 1)
        );
        let p = s.pending(1);
        assert_eq!(p.len(), 2);
        assert!(
            p.iter()
                .any(|i| i.kind == "question" && i.title == "openorca asks a question")
        );
        assert!(
            p.iter()
                .any(|i| i.kind == "permission" && i.title == "openorca wants to run bash")
        );
        assert!(
            !p.iter().any(|i| i.title.contains("Which")),
            "no session content"
        );
        s.event(
            1,
            "dev1",
            "p1",
            ev(8, types::QUESTION_RESOLVED, json!({"id": "q1"})),
        );
        assert_eq!(s.list(1)[0].pending_questions, 0);
        // Another user sees nothing.
        assert!(s.list(2).is_empty() && s.get(2, "dev1:p1").is_none());
        // A new snapshot drops the events it covers.
        s.upsert(
            1,
            ("dev1", "PC", "windows"),
            "p1",
            "openorca",
            json!({"lastSeq": 7}),
        );
        assert_eq!(
            s.get(1, "dev1:p1").unwrap()["events"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn relays_reach_the_device_and_fail_when_it_is_offline() {
        let s = Arc::new(Synced::new(None));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let conn = s.attach(1, "dev1", "PC", tx);
        s.upsert(1, ("dev1", "PC", ""), "p1", "t", json!({"lastSeq": 0}));
        let s2 = s.clone();
        let device = tokio::spawn(async move {
            let m: HubMsg = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
            let HubMsg::Request { req, sid, relay } = m else {
                panic!()
            };
            assert_eq!(sid, "p1");
            assert_eq!(
                relay,
                Relay::Answer {
                    id: "q1".into(),
                    answer: "B".into()
                }
            );
            s2.reply(conn, &req, true, None);
        });
        s.relay(
            1,
            "dev1:p1",
            Relay::Answer {
                id: "q1".into(),
                answer: "B".into(),
            },
        )
        .await
        .unwrap();
        device.await.unwrap();
        assert!(s.relay(2, "dev1:p1", Relay::Cancel).await.is_err());
        s.detach(1, "dev1", conn);
        let e = s.relay(1, "dev1:p1", Relay::Cancel).await.unwrap_err();
        assert!(e.contains("offline"), "{e}");
        assert!(!s.list(1)[0].online);
    }

    #[test]
    fn sessions_survive_a_restart_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        {
            let s = Synced::new(Some(dir.path().to_path_buf()));
            s.upsert(
                3,
                ("d", "PC", ""),
                "p",
                "title",
                json!({"lastSeq": 1, "model": "m"}),
            );
        }
        let s = Synced::new(Some(dir.path().to_path_buf()));
        let l = s.list(3);
        assert_eq!(l.len(), 1);
        assert_eq!(
            (l[0].title.as_str(), l[0].model.as_deref()),
            ("title", Some("m"))
        );
        assert!(!l[0].online);
        assert!(s.forget(3, "d:p"));
        let s = Synced::new(Some(dir.path().to_path_buf()));
        assert!(s.list(3).is_empty());
    }
}
