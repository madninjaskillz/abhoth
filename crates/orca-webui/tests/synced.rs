//! Shared sessions (D160), end to end over HTTP and websockets: a fake desktop app (a second web
//! UI server with the sync client on) signs in at the hub with "Sign in with Abhoth" (the device
//! client, PKCE, its loopback callback), links, and uploads its session; its agent asks a
//! question and wants a tool approved; a second client answers both at the hub, and the answers
//! reach the agent on the desktop. Another user sees nothing; a revoked device key stops working.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use common::{ADMIN, ADMIN_PASSWORD, Host, TOKEN};
use orca_core::live::{LiveEventBus, LivePermission, LiveQuestion, LiveSnapshot, types};
use orca_core::sso::{pkce_challenge, random};
use orca_core::sync::{DEVICE_CLIENT_ID, DEVICE_TOKEN_PATH};
use orca_webui::live::LiveSession;
use orca_webui::login::CSRF_HEADER;
use orca_webui::sync_client::SyncOptions;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

/// A session with a pending question and approval the test raises.
struct AgentSession {
    bus: Arc<LiveEventBus>,
    cwd: String,
    questions: Mutex<Vec<LiveQuestion>>,
    permissions: Mutex<Vec<LivePermission>>,
    answers: Mutex<Vec<String>>,
    prompts: Mutex<Vec<String>>,
}

impl AgentSession {
    fn new(cwd: &std::path::Path) -> Arc<Self> {
        Arc::new(Self {
            bus: Arc::new(LiveEventBus::new()),
            cwd: cwd.to_string_lossy().into(),
            questions: Mutex::new(vec![]),
            permissions: Mutex::new(vec![]),
            answers: Mutex::new(vec![]),
            prompts: Mutex::new(vec![]),
        })
    }

    fn ask(&self, id: &str, question: &str, options: &[&str]) {
        let q = LiveQuestion {
            id: id.into(),
            question: question.into(),
            options: options.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        self.questions.lock().unwrap().push(q.clone());
        self.bus.publish(
            types::QUESTION,
            json!({"id": q.id, "question": q.question, "options": q.options}),
        );
    }

    fn want(&self, id: &str, tool: &str) {
        self.permissions.lock().unwrap().push(LivePermission {
            id: id.into(),
            tool: tool.into(),
            risk: "high".into(),
        });
        self.bus.publish(
            types::PERMISSION,
            json!({"id": id, "tool": tool, "risk": "high"}),
        );
    }
}

#[async_trait]
impl LiveSession for AgentSession {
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
        let questions = self.questions.lock().unwrap().clone();
        Ok(LiveSnapshot {
            session_id: Some("s1".into()),
            title: None,
            working_directory: self.cwd.clone(),
            mode: "headless".into(),
            model: Some("fake-model".into()),
            busy: in_turn,
            queued: 0,
            last_seq: seq,
            history: vec![],
            current_turn: turn,
            agents: vec![],
            slots: None,
            pending_permissions: self.permissions.lock().unwrap().clone(),
            engine: Some("native".into()),
            pending_questions: (!questions.is_empty()).then_some(questions),
            status: None,
        })
    }
    async fn submit_prompt(&self, text: &str, source: &str) -> Option<String> {
        self.prompts
            .lock()
            .unwrap()
            .push(format!("{source}: {text}"));
        None
    }
    async fn cancel(&self) -> bool {
        false
    }
    async fn resolve_permission(&self, id: &str, decision: &str) -> bool {
        let mut p = self.permissions.lock().unwrap();
        let before = p.len();
        p.retain(|x| x.id != id);
        if p.len() == before {
            return false;
        }
        drop(p);
        self.answers
            .lock()
            .unwrap()
            .push(format!("permission {id}: {decision}"));
        self.bus.publish(
            types::PERMISSION_RESOLVED,
            json!({"id": id, "decision": decision}),
        );
        true
    }
    async fn answer_question(&self, id: &str, answer: &str) -> bool {
        let mut q = self.questions.lock().unwrap();
        let before = q.len();
        q.retain(|x| x.id != id);
        if q.len() == before {
            return false;
        }
        drop(q);
        self.answers
            .lock()
            .unwrap()
            .push(format!("question {id}: {answer}"));
        self.bus
            .publish(types::QUESTION_RESOLVED, json!({"id": id}));
        true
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

fn keyed(host: &Host, key: &str, method: Method, path: &str) -> reqwest::RequestBuilder {
    http()
        .request(method, host.url(path))
        .header("Authorization", format!("Bearer {key}"))
}

/// The query parameters of a URL.
fn params(url: &str) -> Vec<(String, String)> {
    reqwest::Url::parse(url)
        .unwrap()
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn param(url: &str, k: &str) -> String {
    params(url)
        .into_iter()
        .find(|(a, _)| a == k)
        .map(|(_, v)| v)
        .unwrap_or_default()
}

/// The user consents on the hub's page (launch token: the bootstrap admin) → the redirect.
async fn consent(hub: &Host, authorize_url: &str) -> String {
    let mut body = serde_json::Map::new();
    for (k, v) in params(authorize_url) {
        body.insert(k, json!(v));
    }
    let query = reqwest::Url::parse(authorize_url).unwrap();
    let (st, ask) = json_of(hub.api(
        Method::GET,
        &format!("/api/oauth/authorize?{}", query.query().unwrap()),
    ))
    .await;
    assert_eq!(st, StatusCode::OK, "{ask}");
    assert_eq!(ask["client"]["id"], DEVICE_CLIENT_ID);
    assert_eq!(ask["consented"], false, "a device always asks");
    body.insert("allow".into(), json!(true));
    let (st, v) = json_of(hub.api(Method::POST, "/api/oauth/authorize").json(&body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v["redirect"].as_str().unwrap().to_string()
}

async fn eventually<T>(what: &str, f: impl AsyncFnMut() -> Option<T>) -> T {
    eventually_for(what, 200, f).await
}

/// [`eventually`] for up to `tries` tenths of a second.
async fn eventually_for<T>(what: &str, tries: u32, mut f: impl AsyncFnMut() -> Option<T>) -> T {
    for _ in 0..tries {
        if let Some(v) = f().await {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_asked_on_the_desktop_is_answered_from_another_client() {
    let hub_work = tempfile::tempdir().unwrap();
    let hub = Host::start(common::FakeSession::new(hub_work.path())).await;
    let hub_url = hub.url("");

    // The desktop app: its own server, the sync client on, pointed at the hub by hand.
    let desk_work = tempfile::tempdir().unwrap();
    let agent = AgentSession::new(desk_work.path());
    let desk = Host::start_with(agent.clone(), |o| {
        o.sync = Some(SyncOptions {
            device_name: "Desktop on TESTPC".into(),
            platform: "windows".into(),
            version: "test".into(),
            find_hub: None,
        });
    })
    .await;
    let (st, v) = json_of(
        desk.api(Method::PUT, "/api/settings/sync")
            .json(&json!({"hubUrl": hub_url, "enabled": true})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["signedIn"], false);

    // Sign in with Abhoth: the desktop hands out the hub's authorize URL, the user consents at
    // the hub, the browser comes back to the desktop's loopback callback.
    let (st, v) = json_of(desk.api(Method::POST, "/api/settings/sync/sign-in")).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let url = v["url"].as_str().unwrap().to_string();
    assert!(
        url.starts_with(&format!("{hub_url}/oauth/authorize?")),
        "{url}"
    );
    let back = consent(&hub, &url).await;
    assert!(
        back.starts_with(&desk.url("/sso/device-callback?code=")),
        "{back}"
    );
    // No cookie, no token: the callback's state is the proof.
    let r = http().get(&back).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert!(r.text().await.unwrap().contains("Signed in"));
    // The same callback again does nothing.
    let again = http()
        .get(&back)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(again.contains("Not signed in"), "{again}");
    let (_, v) = json_of(desk.api(Method::GET, "/api/settings/sync")).await;
    assert_eq!(v["signedIn"], true, "{v}");
    assert_eq!(v["username"], ADMIN);
    assert!(
        v.to_string().find("abk_").is_none(),
        "the key never reaches the page"
    );

    // The device key is listed with the admin's keys (kind "device").
    let (_, keys) = json_of(hub.api(Method::GET, "/api/account/keys")).await;
    let device_key = keys
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["kind"] == "device")
        .cloned()
        .expect("a device key");
    assert_eq!(device_key["name"], "Desktop on TESTPC");
    assert_eq!(device_key["note"], "windows");

    // The link comes up and the session is uploaded.
    let sessions = eventually("the session at the hub", async || {
        let (_, v) = json_of(hub.api(Method::GET, "/api/synced")).await;
        let list = v["sessions"].as_array().cloned().unwrap_or_default();
        (!list.is_empty() && list[0]["online"] == true).then_some(list)
    })
    .await;
    assert_eq!(sessions.len(), 1);
    let key = sessions[0]["key"].as_str().unwrap().to_string();
    assert_eq!(sessions[0]["deviceName"], "Desktop on TESTPC");
    assert_eq!(sessions[0]["model"], "fake-model");

    // The agent asks; the hub hears about it (a notification would say only this much).
    agent.ask("q1", "Which colour?", &["Red", "Blue"]);
    agent.want("p1", "bash");
    let pending = eventually("the pending items", async || {
        let (_, v) = json_of(hub.api(Method::GET, "/api/synced/pending")).await;
        let p = v["pending"].as_array().cloned().unwrap_or_default();
        (p.len() == 2).then_some(p)
    })
    .await;
    assert!(pending.iter().all(|p| p["session"] == key.as_str()));
    assert!(
        !Value::Array(pending.clone()).to_string().contains("colour"),
        "no session content in the pending list"
    );

    // A second client (a browser session of the same user) reads it and answers both.
    let mut cookie = String::new();
    let mut csrf = String::new();
    {
        let r = http()
            .post(hub.url("/api/auth/login"))
            .header("Origin", hub.url(""))
            .json(&json!({"username": ADMIN, "password": ADMIN_PASSWORD}))
            .send()
            .await
            .unwrap();
        for v in r.headers().get_all("set-cookie") {
            let first = v.to_str().unwrap().split(';').next().unwrap();
            if first.contains("abhoth_session") {
                cookie = first.to_string();
            }
        }
        let v: Value = r.json().await.unwrap();
        csrf = v["csrf"].as_str().unwrap_or(&csrf).to_string();
    }
    assert!(!cookie.is_empty() && !csrf.is_empty());
    let browser = |m: Method, path: &str| {
        http()
            .request(m, hub.url(path))
            .header("Cookie", &cookie)
            .header("Origin", hub.url(""))
            .header(CSRF_HEADER, &csrf)
    };
    let (st, one) = json_of(browser(Method::GET, &format!("/api/synced/{key}"))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(one["session"]["pendingQuestions"], 1);

    // The live stream opens with the snapshot.
    let mut stream = browser(Method::GET, &format!("/api/synced/{key}/stream"))
        .send()
        .await
        .unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    let first = stream.chunk().await.unwrap().unwrap();
    let first = String::from_utf8_lossy(&first);
    assert!(first.starts_with("data: {"), "{first}");
    assert!(first.contains("\"type\":\"snapshot\""), "{first}");

    // Without the CSRF header a cookie request is refused.
    let st = http()
        .post(hub.url(&format!("/api/synced/{key}/relay")))
        .header("Cookie", &cookie)
        .header("Origin", hub.url(""))
        .json(&json!({"kind": "answer", "id": "q1", "answer": "Blue"}))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(st, StatusCode::FORBIDDEN);
    // From another site, too.
    let st = http()
        .post(hub.url(&format!("/api/synced/{key}/relay")))
        .header("Cookie", &cookie)
        .header("Origin", "http://evil.example")
        .header(CSRF_HEADER, &csrf)
        .json(&json!({"kind": "answer", "id": "q1", "answer": "Blue"}))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, v) = json_of(
        browser(Method::POST, &format!("/api/synced/{key}/relay"))
            .json(&json!({"kind": "answer", "id": "q1", "answer": "Blue"})),
    )
    .await;
    assert_eq!((st, &v["ok"]), (StatusCode::OK, &json!(true)), "{v}");
    let (st, v) = json_of(
        browser(Method::POST, &format!("/api/synced/{key}/relay"))
            .json(&json!({"kind": "permission", "id": "p1", "decision": "yes"})),
    )
    .await;
    assert_eq!((st, &v["ok"]), (StatusCode::OK, &json!(true)), "{v}");
    assert_eq!(
        *agent.answers.lock().unwrap(),
        vec!["question q1: Blue", "permission p1: yes"],
        "the answers reached the agent on the desktop"
    );
    // Answered twice: the device says so.
    let (_, v) = json_of(
        browser(Method::POST, &format!("/api/synced/{key}/relay"))
            .json(&json!({"kind": "answer", "id": "q1", "answer": "Red"})),
    )
    .await;
    assert_eq!(v["ok"], false);
    assert!(v["error"].as_str().unwrap().contains("already"), "{v}");
    // A prompt from the phone queues on the desktop.
    let (_, v) = json_of(
        browser(Method::POST, &format!("/api/synced/{key}/relay"))
            .json(&json!({"kind": "prompt", "text": "carry on"})),
    )
    .await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(*agent.prompts.lock().unwrap(), vec!["sync: carry on"]);
    eventually("nothing pending", async || {
        let (_, v) = json_of(hub.api(Method::GET, "/api/synced/pending")).await;
        v["pending"].as_array().unwrap().is_empty().then_some(())
    })
    .await;

    // Another user sees none of it and can't answer.
    let (st, v) = json_of(
        hub.api(Method::POST, "/api/admin/users")
            .json(&json!({"username": "bob", "password": "bob password 123", "admin": false})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let r = http()
        .post(hub.url("/api/auth/login"))
        .header("Origin", hub.url(""))
        .json(&json!({"username": "bob", "password": "bob password 123"}))
        .send()
        .await
        .unwrap();
    let bob_cookie = r
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string())
        .find(|c| c.contains("abhoth_session"))
        .unwrap();
    let bob_csrf = r.json::<Value>().await.unwrap()["csrf"]
        .as_str()
        .unwrap()
        .to_string();
    let bob = |m: Method, path: &str| {
        http()
            .request(m, hub.url(path))
            .header("Cookie", &bob_cookie)
            .header("Origin", hub.url(""))
            .header(CSRF_HEADER, &bob_csrf)
    };
    let (_, v) = json_of(bob(Method::GET, "/api/synced")).await;
    assert_eq!(v["sessions"], json!([]));
    let (st, _) = json_of(bob(Method::GET, &format!("/api/synced/{key}"))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = json_of(
        bob(Method::POST, &format!("/api/synced/{key}/relay")).json(&json!({"kind": "cancel"})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    // A browser session can't pretend to be a device.
    let (st, _) = json_of(bob(Method::GET, "/api/synced/link")).await;
    assert!(st.is_client_error(), "{st}");

    // The audit trail has the link and the relays, never the answers.
    let audit = std::fs::read_to_string(hub.state_dir.path().join("webui").join("audit.log"))
        .unwrap_or_default();
    assert!(audit.contains("\"synced.link\""), "{audit}");
    assert!(audit.contains("\"synced.relay\""));
    assert!(!audit.contains("Blue") && !audit.contains("carry on"));

    // Revoking the device key ends the link and the key.
    let id = device_key["id"].as_i64().unwrap();
    let (st, _) = json_of(hub.api(Method::DELETE, &format!("/api/account/keys/{id}"))).await;
    assert_eq!(st, StatusCode::OK);
    // The link rechecks its key every 20 s.
    eventually_for("the device offline", 400, async || {
        let (_, v) = json_of(hub.api(Method::GET, "/api/synced")).await;
        (v["sessions"][0]["online"] == false).then_some(())
    })
    .await;
    drop(desk);
    let _ = TOKEN;
}

#[tokio::test(flavor = "multi_thread")]
async fn device_sign_in_needs_a_loopback_redirect_the_verifier_and_a_name() {
    let work = tempfile::tempdir().unwrap();
    let hub = Host::start(common::FakeSession::new(work.path())).await;
    let verifier = random(48);
    let redirect = "http://127.0.0.1:5555/sso/device-callback";
    let mut q = json!({
        "response_type": "code",
        "client_id": DEVICE_CLIENT_ID,
        "redirect_uri": redirect,
        "state": "st",
        "code_challenge": pkce_challenge(&verifier),
        "code_challenge_method": "S256",
        "device_name": "Pixel 8",
        "allow": true,
    });
    // Elsewhere than loopback: refused on the page, no redirect.
    let mut bad = q.clone();
    bad["redirect_uri"] = json!("http://evil.example:80/sso/device-callback");
    let (st, _) = json_of(hub.api(Method::POST, "/api/oauth/authorize").json(&bad)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let mut bad = q.clone();
    bad["device_name"] = json!("  ");
    let (st, _) = json_of(hub.api(Method::POST, "/api/oauth/authorize").json(&bad)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let code = |v: &Value| param(v["redirect"].as_str().unwrap(), "code");
    let (st, v) = json_of(hub.api(Method::POST, "/api/oauth/authorize").json(&q)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let c = code(&v);
    // The wrong verifier burns the code.
    let (st, _) = json_of(http().post(hub.url(DEVICE_TOKEN_PATH)).json(&json!({
        "code": c, "redirectUri": redirect, "codeVerifier": random(48), "deviceName": "Pixel 8", "platform": "android"
    })))
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = json_of(http().post(hub.url(DEVICE_TOKEN_PATH)).json(&json!({
        "code": c, "redirectUri": redirect, "codeVerifier": verifier, "deviceName": "Pixel 8", "platform": "android"
    })))
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "a code works once");

    q["state"] = json!("st2");
    let (_, v) = json_of(hub.api(Method::POST, "/api/oauth/authorize").json(&q)).await;
    let (st, t) = json_of(http().post(hub.url(DEVICE_TOKEN_PATH)).json(&json!({
        "code": code(&v), "redirectUri": redirect, "codeVerifier": verifier, "deviceName": "Pixel 8", "platform": "android"
    })))
    .await;
    assert_eq!(st, StatusCode::OK, "{t}");
    let key = t["key"].as_str().unwrap();
    assert!(key.starts_with("abk_"));
    assert_eq!(t["username"], ADMIN);
    // It works at the hub as its owner.
    let (st, _) = json_of(keyed(&hub, key, Method::GET, "/api/synced")).await;
    assert_eq!(st, StatusCode::OK);
    // The phone app's client asks who it is: its owner, signed in, no CSRF needed.
    let (_, who) = json_of(keyed(&hub, key, Method::GET, "/api/auth/state")).await;
    assert_eq!(
        (&who["stage"], &who["user"]),
        (&json!("ok"), &json!(ADMIN)),
        "{who}"
    );
    let (_, keys) = json_of(keyed(&hub, key, Method::GET, "/api/account/keys")).await;
    let id = keys
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["kind"] == "device")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    // Revoked: refused.
    let (st, _) = json_of(keyed(
        &hub,
        key,
        Method::DELETE,
        &format!("/api/account/keys/{id}"),
    ))
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = json_of(keyed(&hub, key, Method::GET, "/api/synced")).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

/// Not a test: a hub with a synced desktop session waiting for answers, for screenshots of the
/// Shared page (`cargo test --test synced -- --ignored screenshot_fixture --nocapture`; the hub
/// listens on all addresses and prints its launch URL, then waits 15 minutes).
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn screenshot_fixture() {
    let hub_work = tempfile::tempdir().unwrap();
    let port: u16 = std::env::var("FIXTURE_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    let hub = Host::start_with(common::FakeSession::new(hub_work.path()), |o| {
        o.host = "0.0.0.0".into();
        o.port = port;
    })
    .await;
    let desk_work = tempfile::tempdir().unwrap();
    let agent = AgentSession::new(desk_work.path());
    let desk = Host::start_with(agent.clone(), |o| {
        o.sync = Some(SyncOptions {
            device_name: "Abhoth desktop on WORKSTATION".into(),
            platform: "windows".into(),
            version: "0.16.44".into(),
            find_hub: None,
        });
    })
    .await;
    json_of(
        desk.api(Method::PUT, "/api/settings/sync")
            .json(&json!({"hubUrl": hub.url(""), "enabled": true})),
    )
    .await;
    let (_, v) = json_of(desk.api(Method::POST, "/api/settings/sync/sign-in")).await;
    let back = consent(&hub, v["url"].as_str().unwrap()).await;
    http().get(&back).send().await.unwrap();
    agent.bus.publish_turn_start(0, "tui");
    agent.bus.publish(
        types::USER,
        json!({"text": "Add a dark mode toggle to the settings page"}),
    );
    agent.bus.publish_text(types::ASSISTANT_DELTA, "I'll add a **dark mode** toggle. First I'll look at how the settings page stores its preferences.");
    let id = agent.bus.publish_tool_call(
        "read_file",
        "{\"path\": \"client/src/features/settings/SettingsDialog.tsx\"}",
    );
    let _ = id;
    agent.bus.publish_tool_result(
        "read_file",
        "import { useState } from \"react\";\n…",
        false,
        Some(12),
    );
    agent.bus.publish_text(
        types::ASSISTANT_DELTA,
        "\n\nThe preferences live in `localStorage`. Before I change it:",
    );
    agent.want("p1", "bash");
    agent.ask(
        "q1",
        "Should the toggle follow the system theme by default?",
        &["Yes, follow the system", "No, default to light"],
    );
    let key = eventually("the session", async || {
        let (_, v) = json_of(hub.api(Method::GET, "/api/synced")).await;
        let s = v["sessions"][0].clone();
        (s["pendingQuestions"] == 1).then(|| s["key"].as_str().unwrap().to_string())
    })
    .await;
    println!("FIXTURE {}/?token={TOKEN}#shared/{key}", hub.url(""));
    tokio::time::sleep(Duration::from_secs(900)).await;
}

/// A phone's device key, as the app gets one (Sign in with Abhoth, the device client).
async fn phone_key(hub: &Host) -> String {
    let verifier = random(48);
    let redirect = "http://127.0.0.1:5556/sso/device-callback";
    let q = json!({
        "response_type": "code", "client_id": DEVICE_CLIENT_ID, "redirect_uri": redirect,
        "state": "ph", "code_challenge": pkce_challenge(&verifier),
        "code_challenge_method": "S256", "device_name": "Pixel 8", "allow": true,
    });
    let (st, v) = json_of(hub.api(Method::POST, "/api/oauth/authorize").json(&q)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let code = param(v["redirect"].as_str().unwrap(), "code");
    let (st, t) = json_of(http().post(hub.url(DEVICE_TOKEN_PATH)).json(&json!({
        "code": code, "redirectUri": redirect, "codeVerifier": verifier, "deviceName": "Pixel 8", "platform": "android"
    })))
    .await;
    assert_eq!(st, StatusCode::OK, "{t}");
    t["key"].as_str().unwrap().to_string()
}

/// Push notifications (D160): a phone registers with its device key; what waits on the desktop
/// (a question, a tool approval, a Migo Bridge config change) reaches it as an id and a generic
/// title only, once each; the config change is approved from the phone and reaches the desktop's
/// machine; a revoked key's phone hears nothing more.
#[tokio::test(flavor = "multi_thread")]
async fn a_phone_hears_what_waits_but_not_what_it_says() {
    let sent: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let hub_work = tempfile::tempdir().unwrap();
    let rec = sent.clone();
    let hub = Host::start_with(common::FakeSession::new(hub_work.path()), move |o| {
        o.push.record = Some(rec);
    })
    .await;

    // The desktop, with a machine that has one remote change waiting.
    let decided: Arc<Mutex<Vec<String>>> = Arc::default();
    let d2 = decided.clone();
    let machine: orca_webui::server::MachineFn = Arc::new(move |req| {
        let d2 = d2.clone();
        Box::pin(async move {
            use axum::response::IntoResponse;
            let path = req.uri().path().to_string();
            if path == "/api/machine/status" {
                return axum::Json(json!({"pending": [
                    {"id": "c1", "who": "bob", "op": "config.apply", "args": {"secret": "the new config"}}
                ]}))
                .into_response();
            }
            let b = axum::body::to_bytes(req.into_body(), 4096).await.unwrap();
            d2.lock()
                .unwrap()
                .push(format!("{path} {}", String::from_utf8_lossy(&b)));
            axum::Json(json!({"ok": true})).into_response()
        })
    });
    let desk_work = tempfile::tempdir().unwrap();
    let agent = AgentSession::new(desk_work.path());
    let desk = Host::start_with(agent.clone(), |o| {
        o.sync = Some(SyncOptions {
            device_name: "Desktop on TESTPC".into(),
            platform: "windows".into(),
            version: "test".into(),
            find_hub: None,
        });
        o.machine = Some(machine);
    })
    .await;
    json_of(
        desk.api(Method::PUT, "/api/settings/sync")
            .json(&json!({"hubUrl": hub.url(""), "enabled": true})),
    )
    .await;

    // The phone registers; a browser session or the launch token cannot.
    let phone = phone_key(&hub).await;
    let (st, v) = json_of(keyed(&hub, &phone, Method::GET, "/api/push/status")).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["enabled"], true);
    assert_eq!(v["registered"], false);
    let (st, _) = json_of(
        hub.api(Method::POST, "/api/push/register")
            .json(&json!({"token": "tok-admin", "platform": "android"})),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = json_of(
        keyed(&hub, &phone, Method::POST, "/api/push/register")
            .json(&json!({"token": "has spaces", "platform": "android"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, v) = json_of(
        keyed(&hub, &phone, Method::POST, "/api/push/register")
            .json(&json!({"token": "tok-phone", "platform": "android"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let (_, v) = json_of(keyed(&hub, &phone, Method::GET, "/api/push/status")).await;
    assert_eq!(v["registered"], true);

    // Now the desktop signs in and links.
    let (_, v) = json_of(desk.api(Method::POST, "/api/settings/sync/sign-in")).await;
    let back = consent(&hub, v["url"].as_str().unwrap()).await;
    http().get(&back).send().await.unwrap();

    // The machine's waiting change reaches the phone (from the link's first look).
    let config = eventually("the config notification", async || {
        let s = sent.lock().unwrap();
        s.iter().find(|(_, d)| d["kind"] == "config").cloned()
    })
    .await;
    assert_eq!(config.0, "tok-phone");
    assert_eq!(config.1["id"], "c1");
    assert_eq!(config.1["title"], "A config change is waiting");
    let device = config.1["session"].as_str().unwrap().to_string();

    // A question and an approval: one notification each, with nothing of what they say.
    eventually("the session", async || {
        let (_, v) = json_of(hub.api(Method::GET, "/api/synced")).await;
        (v["sessions"].as_array().is_some_and(|l| !l.is_empty())).then_some(())
    })
    .await;
    agent.ask("q9", "What is the launch code?", &["1234", "5678"]);
    agent.want("p9", "bash");
    eventually("two more notifications", async || {
        let s = sent.lock().unwrap();
        let q = s
            .iter()
            .any(|(_, d)| d["kind"] == "question" && d["id"] == "q9");
        let p = s
            .iter()
            .any(|(_, d)| d["kind"] == "permission" && d["id"] == "p9");
        (q && p).then_some(())
    })
    .await;
    let all = sent.lock().unwrap().clone();
    let text = serde_json::to_string(&all).unwrap();
    for secret in ["launch code", "1234", "bash", "the new config", "bob"] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
    // A later upload of the same session does not announce them again.
    agent
        .bus
        .publish(types::NOTICE, json!({"text": "still here"}));
    tokio::time::sleep(Duration::from_millis(500)).await;
    let count = |k: &str| {
        sent.lock()
            .unwrap()
            .iter()
            .filter(|(_, d)| d["kind"] == k)
            .count()
    };
    assert_eq!(
        (count("question"), count("permission"), count("config")),
        (1, 1, 1)
    );

    // The phone approves the config change: it reaches the desktop's machine.
    let (st, v) = json_of(
        keyed(
            &hub,
            &phone,
            Method::POST,
            &format!("/api/synced/devices/{device}/config/c1"),
        )
        .json(&json!({"approve": true})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(
        decided.lock().unwrap().clone(),
        vec![r#"/api/machine/pending/c1 {"approve":true}"#.to_string()]
    );
    let (st, _) = json_of(
        keyed(
            &hub,
            &phone,
            Method::POST,
            &format!("/api/synced/devices/{device}/config/nope"),
        )
        .json(&json!({"approve": true})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // The phone's key is revoked: it hears nothing more.
    let (_, keys) = json_of(hub.api(Method::GET, "/api/account/keys")).await;
    let id = keys
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["name"] == "Pixel 8")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let (st, _) = json_of(hub.api(Method::DELETE, &format!("/api/account/keys/{id}"))).await;
    assert!(st.is_success());
    let before = sent.lock().unwrap().len();
    agent.ask("q10", "Another?", &[]);
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(sent.lock().unwrap().len(), before);
}

/// The router's API for the phone (router_user.rs, D160): the phone's own key goes on to the
/// router with the request and the answer streams back; a browser session, a route not on the
/// list and a path that climbs out are refused before the router.
#[tokio::test(flavor = "multi_thread")]
async fn the_phone_reaches_the_routers_media_api_with_its_own_key() {
    use axum::http::HeaderMap;
    let seen: Arc<Mutex<Vec<(String, String, usize)>>> = Arc::default();
    let s2 = seen.clone();
    let fake = axum::Router::new().fallback(
        move |uri: axum::http::Uri, h: HeaderMap, body: axum::body::Bytes| {
            let s2 = s2.clone();
            async move {
                let auth = h
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                s2.lock().unwrap().push((uri.to_string(), auth, body.len()));
                (
                    [
                        ("content-type", "application/json"),
                        ("x-abhoth-model", "whisper-acft"),
                    ],
                    r#"{"text":"hello there"}"#,
                )
            }
        },
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let router = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, fake).await.unwrap() });
    let work = tempfile::tempdir().unwrap();
    let hub = Host::start_with(common::FakeSession::new(work.path()), move |o| {
        o.router = Some(
            orca_webui::router_admin::RouterLink::new(
                &router,
                "link-token-0123456789abcdef0123456789",
            )
            .unwrap(),
        );
    })
    .await;
    let key = phone_key(&hub).await;

    let audio = vec![7u8; 50_000];
    let r = keyed(
        &hub,
        &key,
        Method::POST,
        "/api/router/v1/audio/transcriptions",
    )
    .header("content-type", "multipart/form-data; boundary=x")
    .body(audio)
    .send()
    .await
    .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["x-abhoth-model"], "whisper-acft");
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["text"], "hello there");
    {
        let s = seen.lock().unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].0, "/v1/audio/transcriptions");
        assert_eq!(s[0].1, format!("Bearer {key}"));
        assert_eq!(s[0].2, 50_000);
    }
    let (st, _) = json_of(keyed(
        &hub,
        &key,
        Method::GET,
        "/api/router/v1/audio/music/j1.mp3",
    ))
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(seen.lock().unwrap()[1].0, "/v1/audio/music/j1.mp3");

    // Not on the list, climbing out, or a browser session: refused here.
    let (st, _) = json_of(keyed(
        &hub,
        &key,
        Method::POST,
        "/api/router/v1/images/edits",
    ))
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = json_of(keyed(
        &hub,
        &key,
        Method::GET,
        "/api/router/v1/audio/music/..%2F..%2Fadmin",
    ))
    .await;
    assert_ne!(st, StatusCode::OK);
    let (st, _) = json_of(hub.api(Method::GET, "/api/router/v1/models")).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = json_of(http().get(hub.url("/api/router/v1/models"))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(seen.lock().unwrap().len(), 2);
}

/// A tiny WAV (half a second of quiet), for the fixture's speech and music.
fn quiet_wav() -> Vec<u8> {
    let n: u32 = 8000;
    let mut w = Vec::new();
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + n * 2).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&16000u32.to_le_bytes());
    w.extend_from_slice(&32000u32.to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(n * 2).to_le_bytes());
    w.resize(w.len() + (n * 2) as usize, 0);
    w
}

/// The fixture router's `/v1` stand-in and, for everything else, the real router behind it.
async fn fixture_router(
    real: String,
    b64: String,
    m: axum::http::Method,
    uri: axum::http::Uri,
    h: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let js = |v: Value| {
        (
            [
                ("content-type", "application/json"),
                ("x-abhoth-model", "qwen3.6-27b"),
            ],
            v.to_string(),
        )
            .into_response()
    };
    match uri.path() {
        "/v1/models" => js(json!({"object": "list", "data": [
            {"id": "qwen3.6-27b", "object": "model"}, {"id": "gemma-4-31b", "object": "model"}]})),
        "/v1/chat/completions" => js(json!({"choices": [{"message": {"role": "assistant",
            "content": "It is 14 degrees and clear in London tonight, with a light westerly breeze. A good evening for a walk."}}]})),
        "/v1/audio/transcriptions" => js(json!({"text": "What is the weather like tonight?"})),
        "/v1/audio/speech" | "/v1/audio/music" => {
            ([("content-type", "audio/wav")], quiet_wav()).into_response()
        }
        "/v1/images/generations" => js(json!({"data": [{"b64_json": b64}]})),
        "/v1/video/generations" => (
            StatusCode::SERVICE_UNAVAILABLE,
            [("content-type", "application/json")],
            json!({"error": {"type": "no_video_engine", "message": "This router has no video engine."}})
                .to_string(),
        )
            .into_response(),
        _ => {
            let pq = uri.path_and_query().map(|x| x.as_str()).unwrap_or("/");
            let mut rb = reqwest::Client::new().request(
                reqwest::Method::from_bytes(m.as_str().as_bytes()).unwrap(),
                format!("{real}{pq}"),
            );
            for (k, v) in &h {
                if k != "host" && k != "content-length" {
                    rb = rb.header(k.as_str(), v.as_bytes());
                }
            }
            match rb.body(body).send().await {
                Ok(r) => {
                    let s = StatusCode::from_u16(r.status().as_u16()).unwrap();
                    let ct = r
                        .headers()
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("application/json")
                        .to_string();
                    // Streamed: the admin pages' live state is server-sent events.
                    let body = axum::body::Body::from_stream(r.bytes_stream());
                    (s, [("content-type", ct)], body).into_response()
                }
                Err(_) => StatusCode::BAD_GATEWAY.into_response(),
            }
        }
    }
}

/// Not a test: the phone app's screens against a hub (`cargo test --test synced -- --ignored
/// phone_fixture --nocapture`). The hub has a synced desktop session waiting for answers, and a
/// router link: the router's admin API is a real router with the demo control plane, its `/v1`
/// model and media API a stand-in (chat, speech, transcription, an image, music; no video
/// engine). Prints `PHONE_FIXTURE <hub> <key>` (an admin's device key) and waits 20 minutes.
/// `FIXTURE_PORT` fixes the hub's port; `FIXTURE_IMAGE` is the image the stand-in makes.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn phone_fixture() {
    use orca_router::access::{Access, AccessSettings};
    use orca_router::control_api::{ControlPlane, demo::DemoControl};
    use orca_router::server::{self, Mode};
    const LINK: &str = "link-token-0123456789abcdef0123456789";

    let rl = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let real = format!("http://{}", rl.local_addr().unwrap());
    let snap = orca_router::config::Snapshot::build(Default::default(), None).unwrap();
    let st = orca_router::state::AppState::new(snap, None);
    let st2 = st.clone();
    tokio::spawn(async move {
        server::serve(rl, st2, Mode::Gateway, std::future::pending())
            .await
            .unwrap();
    });
    let image = std::env::var("FIXTURE_IMAGE")
        .ok()
        .and_then(|p| std::fs::read(p).ok())
        .unwrap_or_else(|| {
            include_bytes!("../../../client/src/assets/brand/abhoth-apple-touch-icon.png").to_vec()
        });
    let b64 = {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(&image)
    };
    let front = axum::Router::new().fallback(
        move |m: axum::http::Method,
              uri: axum::http::Uri,
              h: axum::http::HeaderMap,
              body: axum::body::Bytes| {
            fixture_router(real.clone(), b64.clone(), m, uri, h, body)
        },
    );
    let fl = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let router = format!("http://{}", fl.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(fl, front).await.unwrap() });

    let port: u16 = std::env::var("FIXTURE_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    let hub_work = tempfile::tempdir().unwrap();
    let hub = Host::start_with(common::FakeSession::new(hub_work.path()), move |o| {
        o.host = "0.0.0.0".into();
        o.port = port;
        o.router = Some(orca_webui::router_admin::RouterLink::new(&router, LINK).unwrap());
    })
    .await;
    let _ = st.control.set(Arc::new(ControlPlane {
        access: Access::new(
            AccessSettings {
                accounts_url: Some(hub.url("")),
                accounts_token: Some("secret:accounts_token".into()),
                loopback_admin: false,
                ..Default::default()
            },
            Some(LINK.as_bytes().to_vec()),
        ),
        backend: DemoControl::new(),
    }));

    // A desktop whose session waits for an answer and an approval (the Shared screen).
    let desk_work = tempfile::tempdir().unwrap();
    let agent = AgentSession::new(desk_work.path());
    let desk = Host::start_with(agent.clone(), |o| {
        o.sync = Some(SyncOptions {
            device_name: "Abhoth desktop on WORKSTATION".into(),
            platform: "windows".into(),
            version: "0.16.50".into(),
            find_hub: None,
        });
    })
    .await;
    json_of(
        desk.api(Method::PUT, "/api/settings/sync")
            .json(&json!({"hubUrl": hub.url(""), "enabled": true})),
    )
    .await;
    let (_, v) = json_of(desk.api(Method::POST, "/api/settings/sync/sign-in")).await;
    let back = consent(&hub, v["url"].as_str().unwrap()).await;
    http().get(&back).send().await.unwrap();
    agent.bus.publish_turn_start(0, "tui");
    agent.bus.publish(
        types::USER,
        json!({"text": "Add a dark mode toggle to the settings page"}),
    );
    agent.bus.publish_text(
        types::ASSISTANT_DELTA,
        "I will add a **dark mode** toggle. The preferences live in `localStorage`. Before I change it:",
    );
    agent.want("p1", "bash");
    agent.ask(
        "q1",
        "Should the toggle follow the system theme by default?",
        &["Yes, follow the system", "No, default to light"],
    );
    eventually("the session", async || {
        let (_, v) = json_of(hub.api(Method::GET, "/api/synced")).await;
        (v["sessions"][0]["pendingQuestions"] == 1).then_some(())
    })
    .await;

    let key = phone_key(&hub).await;
    println!("PHONE_FIXTURE {} {key}", hub.url("").trim_end_matches('/'));
    tokio::time::sleep(Duration::from_secs(1200)).await;
}
