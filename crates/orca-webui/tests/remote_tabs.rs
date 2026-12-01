//! Remote tabs (D161), end to end: a desktop app (a second web UI server, signed in to the hub)
//! attaches a tab to a project session on the hub (the web UI host). The desktop's browser and a
//! browser on the hub see the same conversation (the history on attach, then each prompt and its
//! reply, whoever sent it); files go through to the hub's project; closing the tab leaves the
//! session on the hub; the tab rides out a hub restart.

mod common;

use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use common::{ADMIN, ADMIN_PASSWORD, Host, TOKEN, Ws};
use orca_core::live::{LiveEventBus, LiveSnapshot, LiveTranscriptItem, types};
use orca_webui::live::LiveSession;
use orca_webui::sync_client::{HubGuess, SyncOptions};
use orca_webui::{WebUiOptions, WebUiServer};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

/// A session that answers each prompt ("echo: …") and keeps the prompts and answers as
/// history: at once, or (`slow`, for screenshots) streamed over a few seconds with a tool call.
struct EchoSession {
    bus: Arc<LiveEventBus>,
    cwd: String,
    prompts: Mutex<Vec<String>>,
    slow: bool,
}

impl EchoSession {
    fn new(cwd: &std::path::Path, earlier: &[&str]) -> Arc<Self> {
        Self::with(cwd, earlier, false)
    }

    fn with(cwd: &std::path::Path, earlier: &[&str], slow: bool) -> Arc<Self> {
        Arc::new(Self {
            bus: Arc::new(LiveEventBus::new()),
            cwd: cwd.to_string_lossy().into(),
            prompts: Mutex::new(earlier.iter().map(|p| format!("web: {p}")).collect()),
            slow,
        })
    }

    fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }
}

#[async_trait]
impl LiveSession for EchoSession {
    fn bus(&self) -> Arc<LiveEventBus> {
        self.bus.clone()
    }
    fn working_directory(&self) -> String {
        self.cwd.clone()
    }
    fn mode(&self) -> String {
        "headless".into()
    }
    async fn get_snapshot(&self) -> Result<LiveSnapshot, String> {
        let (turn, seq, _, in_turn) = self.bus.capture_turn();
        let item = |kind: &str, text: String| LiveTranscriptItem {
            kind: kind.into(),
            text: Some(text),
            tool_id: None,
            tool_name: None,
            args: None,
            result: None,
            is_error: false,
        };
        // A turn still running is in `current_turn`, not the history.
        let mut done = self.prompts();
        if in_turn {
            done.pop();
        }
        let history = done
            .iter()
            .flat_map(|p| {
                let text = p.split_once(": ").map_or(p.as_str(), |x| x.1).to_string();
                [
                    item("user", text.clone()),
                    item("assistant", format!("echo: {text}")),
                ]
            })
            .collect();
        Ok(LiveSnapshot {
            session_id: Some("s1".into()),
            title: None,
            working_directory: self.cwd.clone(),
            mode: "headless".into(),
            model: Some("echo-model".into()),
            busy: in_turn,
            queued: 0,
            last_seq: seq,
            history,
            current_turn: turn,
            agents: vec![],
            slots: None,
            pending_permissions: vec![],
            engine: Some("native".into()),
            pending_questions: None,
            uncensored: false,
            status: Some(echo_status(41_200, Some("delegate"))),
        })
    }
    async fn submit_prompt(&self, text: &str, source: &str) -> Option<String> {
        self.prompts
            .lock()
            .unwrap()
            .push(format!("{source}: {text}"));
        if !self.slow {
            self.bus.publish_turn_start(0, source);
            self.bus
                .publish(types::USER, json!({"text": text, "source": source}));
            self.bus
                .publish_text(types::ASSISTANT_DELTA, &format!("echo: {text}"));
            self.bus.publish(
                types::STATUS,
                serde_json::to_value(echo_status(42_400, Some("hands-on"))).unwrap(),
            );
            self.bus.publish_turn_end(1, 1, "ok");
            return None;
        }
        let (bus, text, source) = (self.bus.clone(), text.to_string(), source.to_string());
        tokio::spawn(async move {
            let pause = |ms| tokio::time::sleep(Duration::from_millis(ms));
            bus.publish_turn_start(0, &source);
            bus.publish(types::USER, json!({"text": text, "source": source}));
            pause(600).await;
            bus.publish_text(
                types::ASSISTANT_DELTA,
                "Let me look at the project's notes first.",
            );
            bus.publish_tool_call("read_file", r#"{"path": "notes.txt"}"#);
            pause(900).await;
            bus.publish_tool_result("read_file", "Ship the release on Friday.", false, Some(1));
            bus.publish(
                types::STATUS,
                serde_json::to_value(echo_status(43_900, Some("hands-on"))).unwrap(),
            );
            for word in format!(
                "

echo: {text}"
            )
            .split_inclusive(' ')
            {
                pause(120).await;
                bus.publish_text(types::ASSISTANT_DELTA, word);
            }
            bus.publish_turn_end(4000, 42, "ok");
        });
        None
    }
    async fn cancel(&self) -> bool {
        false
    }
    async fn resolve_permission(&self, _id: &str, _decision: &str) -> bool {
        false
    }
}

/// The echo session's status line: the router chose the model, the Lead's mode is auto.
fn echo_status(tokens: i64, choice: Option<&str>) -> orca_core::live::LiveStatus {
    orca_core::live::LiveStatus {
        context_tokens: tokens,
        context_window: 131_072,
        exact: true,
        system_tokens: 3_100,
        tool_tokens: 5_400,
        history_tokens: tokens - 8_500,
        last_prompt_tokens: Some(tokens - 900),
        compact_at: 114_688,
        model: Some("auto".into()),
        served_model: Some("qwen3.8-27b".into()),
        engine: "native".into(),
        mode: Some("auto".into()),
        lead_choice: choice.map(str::to_string),
        ..Default::default()
    }
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

async fn json_of(r: reqwest::RequestBuilder) -> (StatusCode, Value) {
    let r = r.send().await.unwrap();
    let st = r.status();
    (st, r.json().await.unwrap_or(Value::Null))
}

async fn eventually<T>(what: &str, mut f: impl AsyncFnMut() -> Option<T>) -> T {
    for _ in 0..300 {
        if let Some(v) = f().await {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

/// A user key at the hub (as a desktop signed in with Abhoth would have).
async fn hub_key(hub_url: &str) -> String {
    let (st, v) = json_of(
        http()
            .post(format!("{hub_url}/api/account/keys"))
            .header("X-OpenOrca-Token", TOKEN)
            .json(&json!({"name": "desktop"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let key = v["key"].as_str().unwrap().to_string();
    assert!(key.starts_with("abk_"));
    key
}

/// The desktop app: its own server, signed in to `hub_url` with `key` (the router key path of
/// the shared-sessions link: a user's own `abk_` key), sync itself left off.
async fn desktop(work: &std::path::Path, hub_url: String, key: String) -> Host {
    let desk = Host::start_with(common::FakeSession::new(work), move |o| {
        o.sync = Some(SyncOptions {
            device_name: "Desktop on TESTPC".into(),
            platform: "windows".into(),
            version: "test".into(),
            find_hub: Some(Arc::new(move || {
                let (hub, key) = (hub_url.clone(), key.clone());
                Box::pin(async move {
                    HubGuess {
                        hub: Some(hub),
                        router_mode: false,
                        router_key: Some(key),
                    }
                })
            })),
        });
    })
    .await;
    eventually("the desktop signed in at the hub", async || {
        let (_, v) = json_of(desk.api(Method::GET, "/api/remote")).await;
        (v["ready"] == true).then_some(())
    })
    .await;
    desk
}

/// The `user` events of a project among `events`.
fn users(events: &[Value]) -> Vec<(String, String)> {
    events
        .iter()
        .filter(|e| e["type"] == "user")
        .map(|e| {
            (
                e["data"]["text"].as_str().unwrap_or_default().to_string(),
                e["data"]["source"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// Hub messages until project `pid`'s turn for the prompt `text` has ended (its `user` event,
/// then a `turnEnd`; other projects' events are skipped): every message seen, and the
/// project's events among them.
async fn until_user(ws: &mut Ws, pid: &str, text: &str) -> (Vec<Value>, Vec<Value>) {
    let mut seen = Vec::new();
    let mut events = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), async {
        let mut asked = false;
        loop {
            let v = ws.next().await;
            seen.push(v.clone());
            if v["type"] != "event" || v["method"] != "events" || v["args"][0] != pid {
                continue;
            }
            for e in v["args"][1].as_array().unwrap() {
                events.push(e.clone());
                if e["type"] == "user" && e["data"]["text"] == text {
                    asked = true;
                }
                if asked && e["type"] == "turnEnd" {
                    return;
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no turn for {text:?} on {pid}: {seen:?}"));
    (seen, events)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_desktop_tab_and_a_browser_share_one_session_on_the_hub() {
    let hub_work = tempfile::tempdir().unwrap();
    std::fs::write(hub_work.path().join("notes.txt"), "on the hub").unwrap();
    let png: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    std::fs::write(
        hub_work.path().join("pic.png"),
        [png, b"-not-really"].concat(),
    )
    .unwrap();
    std::fs::write(
        hub_work.path().join("logo.svg"),
        "<svg xmlns='http://www.w3.org/2000/svg'/>",
    )
    .unwrap();
    let session = EchoSession::new(hub_work.path(), &["set up on the web"]);
    let hub = Host::start(session.clone()).await;
    let hub_url = hub.url("");
    let key = hub_key(&hub_url).await;
    let desk_work = tempfile::tempdir().unwrap();
    let desk = desktop(desk_work.path(), hub_url.clone(), key.clone()).await;

    // The hub's projects, none attached yet; the key never reaches the page.
    let (st, v) = json_of(desk.api(Method::GET, "/api/remote")).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!v.to_string().contains("abk_"), "{v}");
    let (st, list) = json_of(desk.api(Method::GET, "/api/remote/projects")).await;
    assert_eq!(st, StatusCode::OK, "{list}");
    assert!(!list.to_string().contains("abk_"));
    let primary = hub.primary();
    let p = list["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == primary.as_str())
        .cloned()
        .expect("the hub's project");
    assert_eq!(p["attached"], Value::Null);

    // Attach: a tab on the desktop.
    let (st, v) = json_of(
        desk.api(Method::POST, "/api/remote/attach")
            .json(&json!({"id": primary})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let tab = v["id"].as_str().unwrap().to_string();
    assert!(tab.starts_with("remote-"), "{tab}");
    let (_, projects) = json_of(desk.api(Method::GET, "/api/projects")).await;
    let listed = projects["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == tab.as_str())
        .cloned()
        .expect("the remote tab in the desktop's list");
    // The hub's own path for it (the folder on the server, not on this machine).
    assert_eq!(listed["path"], p["path"]);
    assert!(
        listed["path"].as_str().unwrap().ends_with(
            hub_work
                .path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .as_ref()
        )
    );
    assert_eq!(listed["remote"]["hub"], hub_url.as_str());
    let (_, list) = json_of(desk.api(Method::GET, "/api/remote/projects")).await;
    assert!(
        list["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["attached"] == tab.as_str())
    );

    // The desktop's page joins: the history so far.
    let mut desk_ws = desk.connect().await;
    let snap = desk_ws.invoke("GetSnapshot", json!([tab])).await.unwrap();
    assert_eq!(snap["history"][0]["text"], "set up on the web", "{snap}");
    assert_eq!(snap["model"], "echo-model");
    // The status line (context use, model, mode) comes through too.
    assert_eq!(snap["status"]["contextWindow"], 131_072, "{snap}");
    assert_eq!(snap["status"]["servedModel"], "qwen3.8-27b");
    assert_eq!(snap["status"]["mode"], "auto");
    // A browser on the hub, on the same project.
    let mut web_ws = hub.connect().await;
    web_ws
        .invoke("GetSnapshot", json!([primary]))
        .await
        .unwrap();

    // A prompt from the desktop: both see it, marked as from the desktop, and the reply.
    let r = desk_ws
        .invoke("SendPrompt", json!([tab, "from the desk"]))
        .await;
    assert_eq!(r, Ok(Value::Null));
    let (_, all) = until_user(&mut web_ws, &primary, "from the desk").await;
    assert!(
        users(&all).contains(&("from the desk".into(), "desktop".into())),
        "{all:?}"
    );
    let (desk_seen, _) = until_user(&mut desk_ws, &tab, "from the desk").await;
    assert!(
        desk_seen
            .iter()
            .all(|v| v["type"] != "event" || v["args"][0] != primary.as_str()),
        "the hub's ids never reach the desktop's page"
    );

    // A prompt from the browser on the hub: the desktop sees it and the reply.
    web_ws
        .invoke("SendPrompt", json!([primary, "from the web"]))
        .await
        .unwrap();
    let (_, events) = until_user(&mut desk_ws, &tab, "from the web").await;
    assert!(users(&events).contains(&("from the web".into(), "web".into())));
    assert!(
        events
            .iter()
            .any(|e| e["type"] == "assistantDelta" && e["data"]["text"] == "echo: from the web"),
        "{events:?}"
    );
    assert!(
        events.iter().any(|e| e["type"] == "status"
            && e["data"]["contextTokens"] == 42_400
            && e["data"]["leadChoice"] == "hands-on"),
        "the status line reaches the desktop's tab: {events:?}"
    );
    assert_eq!(
        session.prompts(),
        vec![
            "web: set up on the web",
            "desktop: from the desk",
            "web: from the web"
        ]
    );
    // A second desktop page joining later gets the whole history.
    let mut second = desk.connect().await;
    let snap = second.invoke("GetSnapshot", json!([tab])).await.unwrap();
    let texts: Vec<&str> = snap["history"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|h| h["kind"] == "user")
        .map(|h| h["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        texts,
        vec!["set up on the web", "from the desk", "from the web"]
    );

    // Files are the hub's project's.
    let (st, f) = json_of(desk.api(
        Method::GET,
        &format!("/api/projects/{tab}/file?path=notes.txt"),
    ))
    .await;
    assert_eq!(st, StatusCode::OK, "{f}");
    assert!(f.to_string().contains("on the hub"), "{f}");
    // Raw files (the file viewer): type, length, ranges, download and protections pass through.
    let raw = |q: &str| desk.api(Method::GET, &format!("/api/projects/{tab}/raw?{q}"));
    let r = raw("path=pic.png").send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["content-type"], "image/png");
    assert_eq!(r.headers()["content-length"], "19");
    assert_eq!(r.headers()["x-content-type-options"], "nosniff");
    assert!(
        r.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .starts_with("sandbox")
    );
    let r = raw("path=pic.png&download=1")
        .header("Range", "bytes=0-3")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
    assert!(
        r.headers()["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment")
    );
    assert_eq!(r.bytes().await.unwrap().as_ref(), &png[..4]);
    // An SVG for an <img> on the desktop is an image at the hub too.
    let r = raw("path=logo.svg")
        .header("Sec-Fetch-Dest", "image")
        .send()
        .await
        .unwrap();
    assert_eq!(r.headers()["content-type"], "image/svg+xml");
    // No terminal on another server.
    let (st, _) = json_of(desk.api(Method::GET, &format!("/api/projects/{tab}/pty"))).await;
    assert_eq!(st, StatusCode::NOT_IMPLEMENTED);
    // Without the desktop's own sign-in: nothing.
    let (st, _) =
        json_of(http().get(desk.url(&format!("/api/projects/{tab}/file?path=notes.txt")))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Closing the tab forgets it here; the session stays on the hub.
    let (st, _) = json_of(desk.api(Method::DELETE, &format!("/api/projects/{tab}"))).await;
    assert_eq!(st, StatusCode::OK);
    let (_, projects) = json_of(desk.api(Method::GET, "/api/projects")).await;
    assert!(
        !projects["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == tab.as_str())
    );
    assert_eq!(
        desk_ws.invoke("GetSnapshot", json!([tab])).await,
        Err("No such project.".into())
    );
    let (_, hub_projects) = json_of(hub.api(Method::GET, "/api/projects")).await;
    assert!(
        hub_projects["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == primary.as_str())
    );
    drop(desk);
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_tabs_need_a_key_the_hub_accepts() {
    let hub_work = tempfile::tempdir().unwrap();
    let hub = Host::start(EchoSession::new(hub_work.path(), &[])).await;
    let desk_work = tempfile::tempdir().unwrap();
    let desk = Host::start_with(common::FakeSession::new(desk_work.path()), |o| {
        let hub_url = hub.url("");
        o.sync = Some(SyncOptions {
            device_name: "Desktop".into(),
            platform: "linux".into(),
            version: "test".into(),
            find_hub: Some(Arc::new(move || {
                let hub = hub_url.clone();
                Box::pin(async move {
                    HubGuess {
                        hub: Some(hub),
                        router_mode: false,
                        router_key: Some("abk_not_a_real_key_0000000000000000".into()),
                    }
                })
            })),
        });
    })
    .await;
    let v = eventually("the hub known", async || {
        let (_, v) = json_of(desk.api(Method::GET, "/api/remote")).await;
        (v["hub"].is_string()).then_some(v)
    })
    .await;
    assert_eq!(v["ready"], true, "a key is there: it is tried");
    let (st, v) = json_of(desk.api(Method::GET, "/api/remote/projects")).await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    assert!(v["error"].as_str().unwrap().contains("refused"), "{v}");
    assert!(!v.to_string().contains("abk_"));
    let (st, _) = json_of(
        desk.api(Method::POST, "/api/remote/attach")
            .json(&json!({"id": hub.primary()})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    // A server without the desktop's sync has no remote tabs at all.
    let (st, _) = json_of(hub.api(Method::GET, "/api/remote")).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    // An unknown remote id is no project.
    let (st, _) = json_of(desk.api(Method::GET, "/api/projects/remote-abcdef-123/tree")).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let _ = (ADMIN, ADMIN_PASSWORD);
}

// ---- restart ----

/// A TCP proxy in front of the hub, so the hub can restart behind a fixed address.
struct Proxy {
    port: u16,
    target: Arc<AtomicU16>,
    conns: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl Proxy {
    async fn start(target: u16) -> Self {
        Self::start_on(0, target).await
    }

    async fn start_on(port: u16, target: u16) -> Self {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let target = Arc::new(AtomicU16::new(target));
        let conns: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>> = Arc::default();
        let (t, c) = (target.clone(), conns.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut inbound, _)) = listener.accept().await else {
                    return;
                };
                let to = t.load(Ordering::SeqCst);
                let h = tokio::spawn(async move {
                    if to == 0 {
                        return; // down: the connection is dropped at once
                    }
                    if let Ok(mut out) = tokio::net::TcpStream::connect(("127.0.0.1", to)).await {
                        let _ = tokio::io::copy_bidirectional(&mut inbound, &mut out).await;
                    }
                });
                c.lock().unwrap().push(h);
            }
        });
        Self {
            port,
            target,
            conns,
        }
    }

    /// The hub goes away: every connection through it is cut, new ones are refused.
    fn down(&self) {
        self.target.store(0, Ordering::SeqCst);
        for h in self.conns.lock().unwrap().drain(..) {
            h.abort();
        }
    }

    fn up(&self, target: u16) {
        self.target.store(target, Ordering::SeqCst);
    }
}

/// A hub keeping its state in `dir` (so its keys and projects survive a restart).
async fn hub_in(dir: &std::path::Path, session: Arc<dyn LiveSession>) -> WebUiServer {
    let mut o = WebUiOptions::new(TOKEN);
    o.port = 0;
    o.projects_file = Some(dir.join("projects.json"));
    o.resume_grace = Duration::from_secs(10);
    o.login.bootstrap_user = Some(ADMIN.into());
    o.login.bootstrap_password = Some(ADMIN_PASSWORD.into());
    o.login.cost = orca_webui::login::password::Cost::FAST;
    WebUiServer::start(o, session).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_tab_rides_out_a_hub_restart() {
    let state = tempfile::tempdir().unwrap();
    let hub_work = tempfile::tempdir().unwrap();
    let first = EchoSession::new(hub_work.path(), &[]);
    let mut hub = hub_in(state.path(), first.clone()).await;
    let proxy = Proxy::start(hub.port()).await;
    let hub_url = format!("http://127.0.0.1:{}", proxy.port);
    let key = hub_key(&hub_url).await;
    let primary = hub.projects().primary.id.clone();
    let desk_work = tempfile::tempdir().unwrap();
    let desk = desktop(desk_work.path(), hub_url.clone(), key).await;
    let (st, v) = json_of(
        desk.api(Method::POST, "/api/remote/attach")
            .json(&json!({"id": primary})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let tab = v["id"].as_str().unwrap().to_string();
    let mut ws = desk.connect().await;
    ws.invoke("GetSnapshot", json!([tab])).await.unwrap();
    ws.invoke("SendPrompt", json!([tab, "before"]))
        .await
        .unwrap();
    until_user(&mut ws, &tab, "before").await;

    // The hub restarts: down for a few seconds, then a new process with the same state.
    proxy.down();
    hub.stop().await;
    drop(hub);
    // A prompt meanwhile waits for the hub (as clients wait for a restarting router).
    let port = desk.server.port();
    let tab2 = tab.clone();
    let waiting = tokio::spawn(async move {
        let mut ws = Ws::connect(port, None).await;
        ws.invoke("SendPrompt", json!([tab2, "during the restart"]))
            .await
    });
    tokio::time::sleep(Duration::from_secs(3)).await;
    let second = EchoSession::new(hub_work.path(), &[]);
    let hub = hub_in(state.path(), second.clone()).await;
    assert_eq!(hub.projects().primary.id, primary);
    proxy.up(hub.port());

    let r = tokio::time::timeout(Duration::from_secs(60), waiting)
        .await
        .expect("the prompt waited for the hub")
        .unwrap();
    assert_eq!(r, Ok(Value::Null));
    assert_eq!(second.prompts(), vec!["desktop: during the restart"]);

    // The page heard the link come back and was told to reload the tab (the hub started
    // afresh); events flow again.
    let (seen, _) = until_user(&mut ws, &tab, "during the restart").await;
    let says = |m: &str| {
        seen.iter()
            .any(|v| v["type"] == "event" && v["method"] == m && v["args"][0] == tab.as_str())
    };
    assert!(says("reload"), "{seen:?}");
    assert!(
        seen.iter().any(|v| v["method"] == "remote"
            && v["args"][0] == tab.as_str()
            && v["args"][1] == "connected"),
        "{seen:?}"
    );
    let snap = ws.invoke("GetSnapshot", json!([tab])).await.unwrap();
    assert_eq!(snap["history"][0]["text"], "during the restart");
    drop(desk);
}

/// Not a test: a hub (behind a proxy, so it can restart) with a project and some history, and a
/// desktop app signed in to it, for screenshots of the remote tab flow
/// (`cargo test --test remote_tabs -- --ignored screenshot_fixture --nocapture`). Ports from
/// `FIXTURE_HUB_PORT` (the proxy) and `FIXTURE_DESK_PORT`; it prints both launch URLs. Creating
/// the file `$FIXTURE_DIR/restart` restarts the hub (down for 8 s). Waits 15 minutes.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn screenshot_fixture() {
    let env_port = |k: &str| {
        std::env::var(k)
            .ok()
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(0)
    };
    let dir = std::path::PathBuf::from(std::env::var("FIXTURE_DIR").unwrap_or_else(|_| ".".into()));
    let state = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let hub_work = work.path().join("website");
    std::fs::create_dir_all(&hub_work).unwrap();
    std::fs::write(hub_work.join("notes.txt"), "Ship the release on Friday.\n").unwrap();
    let earlier = ["Add a contact form to the home page"];
    // Sample files for the file viewer's screenshots, in both projects.
    let media = std::env::var("FIXTURE_MEDIA")
        .ok()
        .map(std::path::PathBuf::from);
    if let Some(m) = &media {
        copy_tree(m, &hub_work);
    }
    let mut hub = hub_in(state.path(), EchoSession::with(&hub_work, &earlier, true)).await;
    // The proxy on a fixed port: the address the desktop and the browser use.
    let listener =
        std::net::TcpListener::bind(("127.0.0.1", env_port("FIXTURE_HUB_PORT"))).unwrap();
    let fixed = listener.local_addr().unwrap().port();
    drop(listener);
    let proxy = Proxy::start_on(fixed, hub.port()).await;
    let hub_url = format!("http://127.0.0.1:{}", proxy.port);
    let key = hub_key(&hub_url).await;
    let desk_tmp = tempfile::tempdir().unwrap();
    let desk_work = desk_tmp.path().join("notes-app");
    std::fs::create_dir_all(&desk_work).unwrap();
    if let Some(m) = &media {
        copy_tree(m, &desk_work);
    }
    let desk = Host::start_with(common::FakeSession::new(&desk_work), |o| {
        o.port = env_port("FIXTURE_DESK_PORT");
        o.session_factory = Some(Arc::new(|folder: &str| {
            common::FakeSession::new(std::path::Path::new(folder)) as Arc<dyn LiveSession>
        }));
        let (hub_url, key) = (hub_url.clone(), key.clone());
        o.sync = Some(SyncOptions {
            device_name: "Abhoth desktop on WORKSTATION".into(),
            platform: "windows".into(),
            version: "0.16.69".into(),
            find_hub: Some(Arc::new(move || {
                let (hub, key) = (hub_url.clone(), key.clone());
                Box::pin(async move {
                    HubGuess {
                        hub: Some(hub),
                        router_mode: false,
                        router_key: Some(key),
                    }
                })
            })),
        });
    })
    .await;
    println!("FIXTURE hub {hub_url}/?token={TOKEN}");
    println!("FIXTURE desk {}/?token={TOKEN}", desk.url(""));
    println!("FIXTURE hub-project {}", hub.projects().primary.id);
    let restart = dir.join("restart");
    let until = std::time::Instant::now() + Duration::from_secs(900);
    while std::time::Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(300)).await;
        if restart.exists() {
            let _ = std::fs::remove_file(&restart);
            println!("FIXTURE restarting the hub");
            proxy.down();
            hub.stop().await;
            drop(hub);
            tokio::time::sleep(Duration::from_secs(8)).await;
            hub = hub_in(state.path(), EchoSession::with(&hub_work, &earlier, true)).await;
            proxy.up(hub.port());
            println!("FIXTURE hub back");
        }
    }
    drop(desk);
}

fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let dest = to.join(e.file_name());
        if e.path().is_dir() {
            std::fs::create_dir_all(&dest).unwrap();
            copy_tree(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}
