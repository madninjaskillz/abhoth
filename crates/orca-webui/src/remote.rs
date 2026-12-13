//! Remote tabs (D161, `docs/design/SESSION-SYNC.md` section 7): a tab in this app (the desktop)
//! that is a live view of a project session on the session hub (the web UI host). The session
//! runs on the hub, in the hub's project folder; this app only shows it and drives it, like one
//! more browser on the hub. Everyone attached (this tab, browsers on the hub, other desktops)
//! sees the same conversation: the history on attach, then every event as it happens.
//!
//! * **Credentials:** the shared-sessions link's (`sync_client.rs`): its hub and its key (the
//!   device key from Sign in with Abhoth, else the router key when it is a user's own `abk_`
//!   key). The key stays in this process: it goes to the hub as `Authorization: Bearer`, never
//!   to the page, never in a URL. The hub applies its own rules (the user sees only their own
//!   projects; an admin's include the server's).
//! * **Tabs:** `<state>/remote-tabs.json` (0600): `{id, hub, remoteId, name, path}`. A tab's
//!   local id is `remote-<hub hash>-<remote id>`, so it can never be a local project's (those are
//!   12 hex digits or `bench-…`). `GET /api/projects` lists them after the local projects, with
//!   `remote: {hub, host}`.
//! * **The hub link** (one per hub, while it has tabs): a client of the hub's own websocket
//!   (`/hub/ws`, `hub.rs`) with the key. A hub call for a remote tab (`SendPrompt`, `GetSnapshot`,
//!   `Cancel`, approvals, answers, agents) is passed on with the remote id; prompts carry the
//!   source `desktop`, which the hub puts on the prompt's `user` event so every viewer can tell
//!   who asked. The hub's `events`, `markers` and `files` for those projects are passed to this
//!   app's browsers under the local id.
//! * **HTTP:** `/api/projects/<local id>/…` (files, git, attachments, overrides, settings) goes
//!   to the hub's `/api/projects/<remote id>/…` with the key (no cookies, no Origin, no launch
//!   token). Closing the tab (`DELETE /api/projects/<id>`) only forgets it here: the project
//!   stays open on the hub. `…/opened` is answered here. The terminal (`…/pty`) and the HTML
//!   preview are not offered for a remote tab.
//! * **Restarts:** the link reconnects (1 s doubling to 10 s) and resumes within the hub's grace
//!   period, so nothing is lost. After a hub restart it starts afresh: the page is told to reload
//!   the tab's snapshot (`reload`), and calls made meanwhile fail with a message. A call while
//!   the link is down waits for it for up to 90 s, as clients wait for a restarting router
//!   (`docs/GRACEFUL-RESTART.md`). The page hears the link's state as `remote [id, state, text]`.
//! * **Concurrency:** the hub's session queues prompts in arrival order (from any client) and
//!   runs them one at a time; viewers see the queue count and each prompt when it starts.
//!
//! Endpoints (admins; the desktop's own user): `GET /api/remote` (the hub, signed in or not),
//! `GET /api/remote/projects` (the hub's projects, with the tab each is attached as),
//! `POST /api/remote/attach {id}` (→ `{id}`, the local tab id).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use orca_core::net_error::{describe, describe_http_error};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::Message;

use crate::hub::{EVENTS_METHOD, FILES_METHOD, Hub, MARKERS_METHOD, PROJECTS_METHOD};
use crate::login::endpoints::{body_json, no_store};
use crate::login::{error, principal_of};
use crate::server::AppState;
use crate::sync_client::SyncClient;

/// The local id of every remote tab starts with this.
pub const PREFIX: &str = "remote-";
/// The source a prompt from here carries at the hub.
pub const SOURCE: &str = "desktop";
/// Hub event: reload this tab's snapshot (the hub restarted; what was missed is gone).
pub const RELOAD_METHOD: &str = "reload";
/// Hub event: the link's state for a tab, `[id, "connected"|"connecting"|"error", text]`.
pub const REMOTE_METHOD: &str = "remote";
/// How long a call waits for a link that is down (a hub restarting).
pub const WAIT: Duration = Duration::from_secs(90);
/// How long a call waits for its answer once sent.
const CALL_TIMEOUT: Duration = Duration::from_secs(300);
/// Largest request body passed on (attachments).
const MAX_BODY: usize = 64 * 1024 * 1024;
/// Acknowledge the hub's messages after this many (it may then forget them).
const ACK_EVERY: u64 = 50;
/// Reconnect when nothing (not even the hub's ping, every 15 s) arrives for this long.
const SILENCE: Duration = Duration::from_secs(45);
/// Largest hub message (a long session's snapshot).
const MAX_MESSAGE: usize = 64 * 1024 * 1024;

/// Is this the local id of a remote tab?
pub fn is_remote_id(pid: &str) -> bool {
    pid.starts_with(PREFIX)
}

/// A project id as the hub may give it: short, URL-safe.
fn id_ok(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// The local id of the hub's project `remote_id`.
pub fn local_id(hub: &str, remote_id: &str) -> String {
    let h = Sha256::digest(hub.trim_end_matches('/').as_bytes());
    format!("{PREFIX}{}-{remote_id}", &crate::util::hex_lower(&h)[..6])
}

/// `https://deepthought:8093` → `deepthought:8093`.
fn host_of(hub: &str) -> String {
    reqwest::Url::parse(hub)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| u.port().map_or(h.to_string(), |p| format!("{h}:{p}")))
        })
        .unwrap_or_else(|| hub.to_string())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteTab {
    pub id: String,
    pub hub: String,
    pub remote_id: String,
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub read_only: bool,
    /// The hub no longer lists it (closed there).
    #[serde(default)]
    pub missing: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum LinkState {
    Connecting,
    Up,
    Down(String),
    /// The hub refused the key, or there is none: no point retrying until it changes.
    Refused(String),
}

impl LinkState {
    fn wire(&self) -> (&'static str, String) {
        match self {
            LinkState::Up => ("connected", String::new()),
            LinkState::Connecting => ("connecting", String::new()),
            LinkState::Down(t) => ("connecting", t.clone()),
            LinkState::Refused(t) => ("error", t.clone()),
        }
    }
}

type Reply = oneshot::Sender<Result<Value, String>>;

/// One hub's link: a client of its `/hub/ws`.
struct Link {
    hub: String,
    state: watch::Sender<LinkState>,
    out: Mutex<Option<mpsc::UnboundedSender<String>>>,
    pending: Mutex<HashMap<String, Reply>>,
    next_id: AtomicU64,
    stopped: AtomicBool,
    wake: Notify,
}

impl Link {
    fn fail_pending(&self, why: &str) {
        let all: Vec<Reply> = self
            .pending
            .lock()
            .unwrap()
            .drain()
            .map(|(_, r)| r)
            .collect();
        for r in all {
            let _ = r.send(Err(why.to_string()));
        }
    }

    /// Wait until the link is up (or refused, or `WAIT` passes).
    async fn ready(&self) -> Result<(), String> {
        let mut rx = self.state.subscribe();
        let wait = rx.wait_for(|s| matches!(s, LinkState::Up | LinkState::Refused(_)));
        match tokio::time::timeout(WAIT, wait).await {
            Ok(Ok(s)) => match &*s {
                LinkState::Refused(t) => Err(t.clone()),
                _ => Ok(()),
            },
            _ => Err(format!(
                "{} has not answered for {} s: it is restarting or down. Try again once it is back.",
                host_of(&self.hub),
                WAIT.as_secs()
            )),
        }
    }

    async fn invoke(&self, method: &str, args: Vec<Value>) -> Result<Value, String> {
        self.ready().await?;
        let id = format!("r{}", self.next_id.fetch_add(1, Ordering::SeqCst));
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id.clone(), tx);
        let msg = json!({"type": "invoke", "id": id, "method": method, "args": args}).to_string();
        let sent = self
            .out
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|o| o.send(msg).is_ok());
        if !sent {
            self.pending.lock().unwrap().remove(&id);
            return Err(format!(
                "Lost the connection to {}; try again.",
                host_of(&self.hub)
            ));
        }
        match tokio::time::timeout(CALL_TIMEOUT, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err("The connection to the server closed.".into()),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                Err(format!("{} did not answer in time.", host_of(&self.hub)))
            }
        }
    }
}

/// The remote tabs of this app, and their hub links.
pub struct RemoteTabs {
    sync: Arc<SyncClient>,
    file: PathBuf,
    tabs: Mutex<Vec<RemoteTab>>,
    links: Mutex<HashMap<String, Arc<Link>>>,
    hub: Mutex<Weak<Hub>>,
    http: reqwest::Client,
    /// Coalesces name refreshes after the hub's project list changes.
    refreshing: AtomicBool,
}

impl RemoteTabs {
    pub fn new(sync: Arc<SyncClient>, state_dir: &std::path::Path) -> Arc<Self> {
        let file = state_dir.join("remote-tabs.json");
        let tabs: Vec<RemoteTab> = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Arc::new(Self {
            sync,
            file,
            tabs: Mutex::new(tabs),
            links: Mutex::new(HashMap::new()),
            hub: Mutex::new(Weak::new()),
            http: orca_core::net_error::with_bundled_roots(
                reqwest::Client::builder()
                    .connect_timeout(Duration::from_secs(10))
                    // The key goes to the hub only: never follow a redirect elsewhere.
                    .redirect(reqwest::redirect::Policy::none()),
            )
            .build()
            .unwrap_or_default(),
            refreshing: AtomicBool::new(false),
        })
    }

    /// Start the links of the saved tabs; events go to `hub`'s browsers.
    pub fn start(self: &Arc<Self>, hub: &Arc<Hub>) {
        *self.hub.lock().unwrap() = Arc::downgrade(hub);
        let hubs: Vec<String> = self
            .tabs
            .lock()
            .unwrap()
            .iter()
            .map(|t| t.hub.clone())
            .collect();
        for h in hubs {
            self.link(&h);
        }
    }

    /// Stop every link (the server stops).
    pub fn stop(&self) {
        for (_, l) in self.links.lock().unwrap().drain() {
            l.stopped.store(true, Ordering::SeqCst);
            l.wake.notify_one();
            l.fail_pending("This app is stopping.");
        }
    }

    fn save(&self) {
        let tabs = self.tabs.lock().unwrap().clone();
        let Ok(text) = serde_json::to_vec_pretty(&tabs) else {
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

    pub fn tab(&self, id: &str) -> Option<RemoteTab> {
        self.tabs
            .lock()
            .unwrap()
            .iter()
            .find(|t| t.id == id)
            .cloned()
    }

    pub fn tabs(&self) -> Vec<RemoteTab> {
        self.tabs.lock().unwrap().clone()
    }

    /// The tabs as `GET /api/projects` lists them.
    pub fn describe(&self) -> Vec<Value> {
        self.tabs()
            .into_iter()
            .map(|t| {
                json!({
                    "id": t.id,
                    "name": t.name,
                    "path": t.path,
                    "primary": false,
                    "mode": "headless",
                    "exists": !t.missing,
                    "readOnly": t.read_only,
                    "remote": {"hub": t.hub, "host": host_of(&t.hub)},
                })
            })
            .collect()
    }

    /// The hub and key to use for `hub` (`None` for the hub in the settings), or why not.
    fn credentials(&self, hub: Option<&str>) -> Result<(String, String), String> {
        let Some((current, key)) = self.sync.credentials() else {
            return Err(match self.sync.hub_url() {
                None => "No server is set: set it in Settings > Shared sessions.".into(),
                Some(h) => format!(
                    "Sign in to {} first (Settings > Shared sessions > Sign in with Abhoth).",
                    host_of(&h)
                ),
            });
        };
        match hub {
            Some(h) if h.trim_end_matches('/') != current.trim_end_matches('/') => Err(format!(
                "This tab is on {}, but this app is signed in to {}.",
                host_of(h),
                host_of(&current)
            )),
            Some(h) => Ok((h.trim_end_matches('/').to_string(), key)),
            None => Ok((current.trim_end_matches('/').to_string(), key)),
        }
    }

    /// `GET /api/remote`: the hub and whether this app can attach to it.
    pub fn view(&self) -> Value {
        let hub = self.sync.hub_url();
        let creds = self.credentials(None);
        json!({
            "hub": hub,
            "host": hub.as_deref().map(host_of),
            "ready": creds.is_ok(),
            "problem": creds.err(),
            "tabs": self.tabs().len(),
        })
    }

    /// The hub's projects for the attach dialog.
    pub async fn hub_projects(&self) -> Result<Value, String> {
        let (hub, key) = self.credentials(None)?;
        let list = self.fetch_projects(&hub, &key).await?;
        let tabs = self.tabs();
        let projects: Vec<Value> = list
            .into_iter()
            .map(|mut p| {
                let rid = p["id"].as_str().unwrap_or_default().to_string();
                p["attached"] = tabs
                    .iter()
                    .find(|t| t.hub == hub && t.remote_id == rid)
                    .map_or(Value::Null, |t| json!(t.id));
                p
            })
            .collect();
        Ok(json!({"hub": hub, "host": host_of(&hub), "projects": projects}))
    }

    async fn fetch_projects(&self, hub: &str, key: &str) -> Result<Vec<Value>, String> {
        let r = self
            .http
            .get(format!("{hub}/api/projects"))
            .bearer_auth(key)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|e| {
                format!(
                    "Could not reach {}: {}",
                    host_of(hub),
                    describe_http_error(&e)
                )
            })?;
        match r.status().as_u16() {
            200 => {}
            401 | 403 => {
                return Err(format!(
                    "{} refused this app's key; sign in again in Settings > Shared sessions.",
                    host_of(hub)
                ));
            }
            s => return Err(format!("{} answered {s}.", host_of(hub))),
        }
        let v: Value = r
            .json()
            .await
            .map_err(|e| format!("{} sent something unexpected: {e}", host_of(hub)))?;
        Ok(v["projects"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|p| p["id"].as_str().is_some_and(id_ok))
            .collect())
    }

    /// Attach to the hub's project `remote_id`: the tab's local id (an existing tab is reused).
    pub async fn attach(self: &Arc<Self>, remote_id: &str) -> Result<String, String> {
        if !id_ok(remote_id) {
            return Err("No such project on the server.".into());
        }
        let (hub, key) = self.credentials(None)?;
        let list = self.fetch_projects(&hub, &key).await?;
        let Some(p) = list.iter().find(|p| p["id"] == remote_id) else {
            return Err("No such project on the server.".into());
        };
        let id = local_id(&hub, remote_id);
        {
            let mut tabs = self.tabs.lock().unwrap();
            let tab = RemoteTab {
                id: id.clone(),
                hub: hub.clone(),
                remote_id: remote_id.to_string(),
                name: p["name"].as_str().unwrap_or(remote_id).to_string(),
                path: p["path"].as_str().unwrap_or_default().to_string(),
                read_only: p["readOnly"].as_bool().unwrap_or(false),
                missing: false,
            };
            match tabs.iter_mut().find(|t| t.id == id) {
                Some(t) => *t = tab,
                None => tabs.push(tab),
            }
        }
        self.save();
        self.link(&hub);
        self.local_broadcast(PROJECTS_METHOD, vec![]);
        Ok(id)
    }

    /// Forget a tab here (the project stays open on the hub). False: no such tab.
    pub fn detach(&self, id: &str) -> bool {
        let (gone, hub_left) = {
            let mut tabs = self.tabs.lock().unwrap();
            let Some(i) = tabs.iter().position(|t| t.id == id) else {
                return false;
            };
            let t = tabs.remove(i);
            let left = tabs.iter().any(|x| x.hub == t.hub);
            (t, left)
        };
        self.save();
        if !hub_left && let Some(l) = self.links.lock().unwrap().remove(&gone.hub) {
            l.stopped.store(true, Ordering::SeqCst);
            l.wake.notify_one();
            l.fail_pending("The tab was closed.");
        }
        self.local_broadcast(PROJECTS_METHOD, vec![]);
        true
    }

    fn local_broadcast(&self, method: &str, args: Vec<Value>) {
        if let Some(h) = self.hub.lock().unwrap().upgrade() {
            h.broadcast(method, args);
        }
    }

    fn local_project(&self, pid: &str, method: &str, args: Vec<Value>) {
        if let Some(h) = self.hub.lock().unwrap().upgrade() {
            h.broadcast_project(pid, method, args);
        }
    }

    /// The link to `hub`, started if it isn't running.
    fn link(self: &Arc<Self>, hub: &str) -> Arc<Link> {
        let mut links = self.links.lock().unwrap();
        if let Some(l) = links.get(hub) {
            return l.clone();
        }
        let (state, _) = watch::channel(LinkState::Connecting);
        let l = Arc::new(Link {
            hub: hub.to_string(),
            state,
            out: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            stopped: AtomicBool::new(false),
            wake: Notify::new(),
        });
        links.insert(hub.to_string(), l.clone());
        let (me, link) = (Arc::downgrade(self), l.clone());
        tokio::spawn(async move { run(me, link).await });
        l
    }

    /// A hub call for a remote tab (`hub.rs` `dispatch`): passed on with the remote id.
    pub async fn invoke(
        self: &Arc<Self>,
        pid: &str,
        method: &str,
        args: &[Value],
    ) -> Result<Value, String> {
        let Some(tab) = self.tab(pid) else {
            return Err("No such project.".into());
        };
        let mut args = args.to_vec();
        if let Some(a) = args.first_mut() {
            *a = json!(tab.remote_id);
        }
        // Prompts say where they came from (the hub shows it on the prompt).
        let with_source = match method {
            "SendPrompt" => Some(2),
            "SendPromptWithAttachments" => Some(3),
            _ => None,
        };
        if let Some(n) = with_source {
            args.resize(n, Value::Null);
            if method == "SendPrompt" && args[1].is_null() {
                args[1] = json!("");
            }
            if method == "SendPromptWithAttachments" && args[2].is_null() {
                args[2] = json!([]);
            }
            args.push(json!(SOURCE));
        }
        let link = self.link(&tab.hub);
        // Calls wait for a hub that is restarting.
        let r = link.invoke(method, args).await;
        if method == "GetSnapshot" && r.is_ok() {
            // The page shows the link's state with the snapshot it just loaded.
            let (st, text) = link.state.borrow().wire();
            self.local_project(pid, REMOTE_METHOD, vec![json!(pid), json!(st), json!(text)]);
        }
        r
    }

    /// An event from `hub`: passed to this app's browsers under the tabs' local ids.
    fn forward(self: &Arc<Self>, hub: &str, method: &str, args: Vec<Value>) {
        match method {
            EVENTS_METHOD | MARKERS_METHOD | FILES_METHOD => {
                let Some(rid) = args.first().and_then(Value::as_str) else {
                    return;
                };
                let ids: Vec<String> = self
                    .tabs
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|t| t.hub == hub && t.remote_id == rid)
                    .map(|t| t.id.clone())
                    .collect();
                for id in ids {
                    let mut a = args.clone();
                    a[0] = json!(id);
                    self.local_project(&id, method, a);
                }
            }
            PROJECTS_METHOD => self.refresh_names(hub),
            _ => {}
        }
    }

    /// The hub's project list changed: update the tabs' names (and whether they still exist).
    fn refresh_names(self: &Arc<Self>, hub: &str) {
        if self.refreshing.swap(true, Ordering::SeqCst) {
            return;
        }
        let (me, hub) = (self.clone(), hub.to_string());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            me.refreshing.store(false, Ordering::SeqCst);
            let Ok((hub, key)) = me.credentials(Some(&hub)) else {
                return;
            };
            let Ok(list) = me.fetch_projects(&hub, &key).await else {
                return;
            };
            let changed = {
                let mut tabs = me.tabs.lock().unwrap();
                let mut changed = false;
                for t in tabs.iter_mut().filter(|t| t.hub == hub) {
                    let p = list.iter().find(|p| p["id"] == t.remote_id.as_str());
                    let (name, path, missing) = match p {
                        Some(p) => (
                            p["name"].as_str().unwrap_or(&t.name).to_string(),
                            p["path"].as_str().unwrap_or(&t.path).to_string(),
                            false,
                        ),
                        None => (t.name.clone(), t.path.clone(), true),
                    };
                    if (&name, &path, missing) != (&t.name, &t.path, t.missing) {
                        (t.name, t.path, t.missing) = (name, path, missing);
                        changed = true;
                    }
                }
                changed
            };
            if changed {
                me.save();
                me.local_broadcast(PROJECTS_METHOD, vec![]);
            }
        });
    }

    /// Tell the page the link's state, for every tab on `hub`.
    fn announce(&self, hub: &str, state: &LinkState) {
        let (st, text) = state.wire();
        for t in self.tabs().into_iter().filter(|t| t.hub == hub) {
            self.local_project(
                &t.id,
                REMOTE_METHOD,
                vec![json!(t.id), json!(st), json!(text)],
            );
        }
    }

    /// The hub started afresh: every tab on it reloads its snapshot.
    fn reload(&self, hub: &str) {
        for t in self.tabs().into_iter().filter(|t| t.hub == hub) {
            self.local_project(&t.id, RELOAD_METHOD, vec![json!(t.id)]);
        }
    }
}

fn set_state(owner: &Weak<RemoteTabs>, link: &Link, s: LinkState) {
    if *link.state.borrow() == s {
        return;
    }
    link.state.send_replace(s.clone());
    if let Some(o) = owner.upgrade() {
        o.announce(&link.hub, &s);
    }
}

enum LinkEnd {
    Refused(String),
    /// Could not connect.
    Other(String),
    /// Was up, then dropped: try again soon (the backoff starts over).
    Dropped(String),
}

/// Keep `link` up while it is wanted.
async fn run(owner: Weak<RemoteTabs>, link: Arc<Link>) {
    let mut backoff = Duration::from_secs(1);
    // The hub's connection to resume, and the last message seen on it.
    let mut resume: Option<(String, u64)> = None;
    let mut first = true;
    while !link.stopped.load(Ordering::SeqCst) {
        let Some(me) = owner.upgrade() else { return };
        let creds = me.credentials(Some(&link.hub));
        drop(me);
        let wait = match creds {
            Err(e) => {
                set_state(&owner, &link, LinkState::Refused(e));
                link.fail_pending("Not signed in to the server.");
                Duration::from_secs(20)
            }
            Ok((hub, key)) => {
                if !first {
                    set_state(
                        &owner,
                        &link,
                        LinkState::Down(format!("Reconnecting to {}…", host_of(&hub))),
                    );
                }
                match connect_once(&owner, &link, &hub, &key, &mut resume).await {
                    Ok(()) => {
                        backoff = Duration::from_secs(1);
                        Duration::from_millis(500)
                    }
                    Err(LinkEnd::Refused(e)) => {
                        set_state(&owner, &link, LinkState::Refused(e));
                        link.fail_pending("The server refused this app's key.");
                        resume = None;
                        Duration::from_secs(30)
                    }
                    Err(LinkEnd::Other(e)) => {
                        set_state(&owner, &link, LinkState::Down(e));
                        let b = backoff;
                        backoff = (backoff * 2).min(Duration::from_secs(10));
                        b
                    }
                    Err(LinkEnd::Dropped(e)) => {
                        set_state(&owner, &link, LinkState::Down(e));
                        backoff = Duration::from_secs(2);
                        Duration::from_secs(1)
                    }
                }
            }
        };
        first = false;
        *link.out.lock().unwrap() = None;
        if link.stopped.load(Ordering::SeqCst) {
            break;
        }
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = link.wake.notified() => {}
        }
    }
}

/// One connection to the hub's `/hub/ws`, until it drops.
async fn connect_once(
    owner: &Weak<RemoteTabs>,
    link: &Arc<Link>,
    hub: &str,
    key: &str,
    resume: &mut Option<(String, u64)>,
) -> Result<(), LinkEnd> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut url = format!(
        "{}/hub/ws",
        hub.replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1)
    );
    if let Some((cid, last)) = resume.as_ref() {
        url.push_str(&format!(
            "?resume={}&last={last}",
            crate::util::escape_data(cid)
        ));
    }
    let tls = url.starts_with("wss://");
    let mut req = url
        .into_client_request()
        .map_err(|e| LinkEnd::Other(e.to_string()))?;
    req.headers_mut().insert(
        "authorization",
        format!("Bearer {key}")
            .parse()
            .map_err(|_| LinkEnd::Refused("The saved key is not usable.".into()))?,
    );
    let config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let connector = if tls {
        Some(tokio_tungstenite::Connector::Rustls(
            crate::sync_client::tls_config().map_err(LinkEnd::Other)?,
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
        Err(_) => return Err(LinkEnd::Other(format!("{} did not answer.", host_of(hub)))),
        Ok(Err(tokio_tungstenite::tungstenite::Error::Http(r)))
            if matches!(r.status().as_u16(), 401 | 403) =>
        {
            return Err(LinkEnd::Refused(format!(
                "{} refused this app's key; sign in again in Settings > Shared sessions.",
                host_of(hub)
            )));
        }
        Ok(Err(e)) => {
            return Err(LinkEnd::Other(format!(
                "Could not reach {}: {}",
                host_of(hub),
                describe(&e, false, true)
            )));
        }
        Ok(Ok(s)) => s,
    };
    let (mut sink, mut stream) = socket.split();
    // The welcome: resumed (nothing missed) or a fresh connection.
    let welcome = match tokio::time::timeout(Duration::from_secs(10), stream.next()).await {
        Ok(Some(Ok(Message::Text(t)))) => serde_json::from_str::<Value>(&t).unwrap_or_default(),
        _ => {
            return Err(LinkEnd::Other(format!(
                "{} did not welcome this app.",
                host_of(hub)
            )));
        }
    };
    if welcome["type"] != "welcome" {
        return Err(LinkEnd::Other(format!(
            "{} did not welcome this app.",
            host_of(hub)
        )));
    }
    let cid = welcome["connectionId"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let resumed = welcome["resumed"].as_bool().unwrap_or(false);
    let mut last = if resumed {
        resume.as_ref().map_or(0, |r| r.1)
    } else {
        0
    };
    *resume = Some((cid.clone(), last));
    if !resumed {
        // Answers to calls made before are gone with the old connection.
        link.fail_pending(&format!(
            "The connection to {} was reset before it answered; try again.",
            host_of(hub)
        ));
    }
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    *link.out.lock().unwrap() = Some(out_tx);
    set_state(owner, link, LinkState::Up);
    if !resumed && let Some(o) = owner.upgrade() {
        o.reload(hub);
    }
    let mut acked = last;
    let result = loop {
        tokio::select! {
            m = tokio::time::timeout(SILENCE, stream.next()) => {
                let m = match m {
                    Err(_) => break Err(LinkEnd::Other(format!("{} went quiet.", host_of(hub)))),
                    Ok(None) | Ok(Some(Err(_))) => break Ok(()),
                    Ok(Some(Ok(m))) => m,
                };
                let text = match m {
                    Message::Text(t) => t.to_string(),
                    Message::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
                    Message::Close(_) => break Ok(()),
                    _ => continue,
                };
                let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
                if let Some(n) = v["n"].as_u64() {
                    if n <= last {
                        continue; // replayed twice: already handled
                    }
                    last = n;
                    if let Some(r) = resume.as_mut() {
                        r.1 = last;
                    }
                }
                match v["type"].as_str() {
                    Some("result") => {
                        let id = v["id"].as_str().unwrap_or_default().to_string();
                        if let Some(reply) = link.pending.lock().unwrap().remove(&id) {
                            let r = match v.get("error").filter(|e| !e.is_null()) {
                                Some(e) => Err(e.as_str().map_or_else(|| e.to_string(), str::to_string)),
                                None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                            };
                            let _ = reply.send(r);
                        }
                    }
                    Some("event") => {
                        let method = v["method"].as_str().unwrap_or_default();
                        let args = v["args"].as_array().cloned().unwrap_or_default();
                        if let Some(o) = owner.upgrade() {
                            o.forward(hub, method, args);
                        }
                    }
                    _ => {}
                }
                if last >= acked + ACK_EVERY {
                    acked = last;
                    let ack = json!({"type": "ack", "n": last}).to_string();
                    if sink.send(Message::Text(ack.into())).await.is_err() {
                        break Ok(());
                    }
                }
            }
            Some(msg) = out_rx.recv() => {
                if sink.send(Message::Text(msg.into())).await.is_err() {
                    break Ok(());
                }
            }
            _ = link.wake.notified() => {
                if link.stopped.load(Ordering::SeqCst) {
                    let _ = sink.send(Message::Text(r#"{"type":"close"}"#.into())).await;
                    let _ = sink.close().await;
                    break Ok(());
                }
            }
        }
    };
    *link.out.lock().unwrap() = None;
    if link.stopped.load(Ordering::SeqCst) {
        return Ok(());
    }
    Err(match result {
        Err(LinkEnd::Other(e)) => LinkEnd::Dropped(e),
        Err(e) => e,
        Ok(()) => LinkEnd::Dropped(format!("Reconnecting to {}…", host_of(hub))),
    })
}

// ---- HTTP ----

/// Middleware (inside the sign-in check): `/api/projects/<remote tab>/…` goes to the hub.
pub async fn proxy(State(state): State<Arc<AppState>>, req: Request<Body>, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let Some(pid) = crate::login::project_of(&path).filter(|p| is_remote_id(p)) else {
        return next.run(req).await;
    };
    let pid = pid.to_string();
    let not_found = || error(StatusCode::NOT_FOUND, "No such project.");
    let Some(remote) = state.remote_tabs.clone() else {
        return not_found();
    };
    if !principal_of(&req).is_some_and(|p| p.admin) {
        return not_found();
    }
    let Some(tab) = remote.tab(&pid) else {
        return not_found();
    };
    let rest = path[format!("/api/projects/{pid}").len()..].to_string();
    let method = req.method().clone();
    match (rest.as_str(), &method) {
        ("" | "/", &Method::DELETE) => {
            remote.detach(&pid);
            state
                .audit
                .write(None, "remote.detach", json!({"project": pid}));
            return no_store(json!({"ok": true}));
        }
        ("/opened", _) => return no_store(json!({"ok": true})),
        ("/pty", _) => {
            return error(
                StatusCode::NOT_IMPLEMENTED,
                "The terminal is not available in a tab connected to another server.",
            );
        }
        ("/preview", _) => {
            return error(
                StatusCode::NOT_IMPLEMENTED,
                "The HTML preview is not available in a tab connected to another server.",
            );
        }
        _ => {}
    }
    let (hub, key) = match remote.credentials(Some(&tab.hub)) {
        Ok(c) => c,
        Err(e) => return error(StatusCode::BAD_GATEWAY, &e),
    };
    // The query without a launch token.
    let query: Vec<(String, String)> = crate::auth::query_pairs(req.uri().query())
        .into_iter()
        .filter(|(k, _)| k != crate::auth::QUERY_NAME)
        .collect();
    let mut url = match reqwest::Url::parse(&format!("{hub}/api/projects/{}{rest}", tab.remote_id))
    {
        Ok(u) => u,
        Err(_) => return not_found(),
    };
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    let headers = req.headers().clone();
    let body = match axum::body::to_bytes(req.into_body(), MAX_BODY).await {
        Ok(b) => b,
        Err(_) => return error(StatusCode::PAYLOAD_TOO_LARGE, "Too large."),
    };
    let Ok(m) = reqwest::Method::from_bytes(method.as_str().as_bytes()) else {
        return error(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.");
    };
    let mut out = remote.http.request(m, url).bearer_auth(&key);
    for h in [
        header::CONTENT_TYPE,
        header::ACCEPT,
        header::IF_NONE_MATCH,
        header::IF_MODIFIED_SINCE,
        header::RANGE,
        // The hub serves an SVG as an image only to an <img>.
        header::HeaderName::from_static("sec-fetch-dest"),
    ] {
        if let Some(v) = headers.get(&h).and_then(|v| v.to_str().ok()) {
            out = out.header(h.as_str(), v);
        }
    }
    if !body.is_empty() {
        out = out.body(body);
    }
    let r = match out.send().await {
        Ok(r) => r,
        Err(e) => {
            return error(
                StatusCode::BAD_GATEWAY,
                &format!(
                    "Could not reach {}: {}",
                    host_of(&hub),
                    describe_http_error(&e)
                ),
            );
        }
    };
    let status = StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut resp = Response::builder().status(status);
    for h in [
        header::CONTENT_TYPE,
        header::CONTENT_DISPOSITION,
        header::CACHE_CONTROL,
        header::ETAG,
        header::LAST_MODIFIED,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
        header::CONTENT_LENGTH,
        // A raw file's protections (its sandbox, no sniffing, PDFs framed only by this app).
        header::CONTENT_SECURITY_POLICY,
        header::X_CONTENT_TYPE_OPTIONS,
        header::X_FRAME_OPTIONS,
    ] {
        if let Some(v) = r
            .headers()
            .get(h.as_str())
            .and_then(|v| HeaderValue::from_bytes(v.as_bytes()).ok())
        {
            resp = resp.header(h, v);
        }
    }
    resp.body(Body::from_stream(r.bytes_stream()))
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

#[allow(clippy::result_large_err)]
fn remote_of(state: &AppState) -> Result<Arc<RemoteTabs>, Response> {
    state.remote_tabs.clone().ok_or_else(|| {
        error(
            StatusCode::NOT_FOUND,
            "Connecting to another server's sessions is not available here.",
        )
    })
}

async fn status(State(state): State<Arc<AppState>>) -> Response {
    match remote_of(&state) {
        Ok(r) => no_store(r.view()),
        Err(e) => e,
    }
}

async fn projects(State(state): State<Arc<AppState>>) -> Response {
    let r = match remote_of(&state) {
        Ok(r) => r,
        Err(e) => return e,
    };
    match r.hub_projects().await {
        Ok(v) => no_store(v),
        Err(e) => error(StatusCode::BAD_GATEWAY, &e),
    }
}

async fn attach(State(state): State<Arc<AppState>>, req: Request<Body>) -> Response {
    let r = match remote_of(&state) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let body = body_json(req).await;
    let rid = body["id"].as_str().unwrap_or_default().to_string();
    match r.attach(&rid).await {
        Ok(id) => {
            state
                .audit
                .write(None, "remote.attach", json!({"project": id, "remote": rid}));
            no_store(json!({"id": id}))
        }
        Err(e) => error(StatusCode::BAD_REQUEST, &e),
    }
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/remote", get(status))
        .route("/api/remote/projects", get(projects))
        .route("/api/remote/attach", post(attach))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_ids_never_look_like_local_projects() {
        let id = local_id("http://hub:8093/", "abc123def456");
        assert!(is_remote_id(&id));
        assert_eq!(id, local_id("http://hub:8093", "abc123def456"));
        assert_ne!(id, local_id("http://other:8093", "abc123def456"));
        assert!(id.ends_with("-abc123def456"));
        assert!(crate::login::project_of(&format!("/api/projects/{id}/tree")) == Some(id.as_str()));
    }

    #[test]
    fn the_model_picker_goes_to_the_hub() {
        // A remote tab's model list and choice (the chat's picker, `/model`) are passed on to
        // the hub, where whoever may send the session prompts (its owner, an admin) may use them.
        let id = local_id("http://hub:8093", "abc123def456");
        for rest in ["models", "model"] {
            let path = format!("/api/projects/{id}/{rest}");
            assert!(crate::login::project_of(&path).is_some_and(is_remote_id));
            let hub_path = format!("/api/projects/abc123def456/{rest}");
            assert!(!crate::login::admin_only(&hub_path, &Method::GET));
            assert!(!crate::login::admin_only(&hub_path, &Method::POST));
        }
    }

    #[test]
    fn hub_ids_are_checked() {
        assert!(id_ok("abc123def456"));
        assert!(id_ok("bench-0123456789"));
        assert!(!id_ok(""));
        assert!(!id_ok("a/b"));
        assert!(!id_ok("a b"));
        assert!(!id_ok(&"x".repeat(65)));
    }

    #[test]
    fn hosts_are_short() {
        assert_eq!(host_of("https://deepthought:8093"), "deepthought:8093");
        assert_eq!(host_of("https://abhoth.example"), "abhoth.example");
        assert_eq!(host_of("not a url"), "not a url");
    }
}
