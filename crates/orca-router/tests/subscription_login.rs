//! Signing the subscription engines in and out from the admin pages (src/sublogin.rs), against
//! the fake CLIs: Codex's device-code sign-in (link and code, the states, one at a time, cancel,
//! timeout, failures), its sign-out, Claude's pasted token and sign-out, the status checks
//! (no secrets passed on), the audit, and that only admins may do any of it.
#![cfg(all(feature = "claude-engine", feature = "codex-engine"))]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use orca_router::config::Snapshot;
use orca_router::server::{self, Mode};
use orca_router::state::AppState;
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{Value, json};

const TOML: &str = r#"version = 1

[router]
listen = "127.0.0.1:0"
state_dir = "STATE"

[control]
enabled = false
"#;

struct Rig {
    url: String,
    dir: tempfile::TempDir,
}

impl Rig {
    fn codex_home(&self) -> PathBuf {
        self.dir.path().join("codex-home")
    }
    fn claude_home(&self) -> PathBuf {
        self.dir.path().join("claude-home")
    }
    fn claude_work(&self) -> PathBuf {
        self.dir.path().join("claude-work")
    }
    /// What `codex login` / `logout` should print (fake_codex.rs `login_mode`).
    fn login_script(&self, s: &str) {
        std::fs::create_dir_all(self.codex_home()).unwrap();
        std::fs::write(self.codex_home().join("fake-login.txt"), s).unwrap();
    }
    fn login_records(&self) -> Vec<Value> {
        records(&self.codex_home().join("fake-login-record.jsonl"))
    }
    async fn get(&self, p: &str) -> (u16, Value) {
        send(http().get(format!("{}/admin/api/subscriptions{p}", self.url))).await
    }
    async fn post(&self, p: &str, body: Value) -> (u16, Value) {
        send(
            http()
                .post(format!("{}/admin/api/subscriptions{p}", self.url))
                .json(&body),
        )
        .await
    }
    async fn delete(&self, p: &str) -> (u16, Value) {
        send(http().delete(format!("{}/admin/api/subscriptions{p}", self.url))).await
    }
    /// Poll the Codex sign-in until it is no longer starting or waiting.
    async fn login_ends(&self, within: Duration) -> Value {
        let t = Instant::now();
        loop {
            let (_, v) = self.get("/codex/login").await;
            if !matches!(v["state"].as_str(), Some("starting" | "waiting")) {
                return v;
            }
            assert!(t.elapsed() < within, "still {v}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    async fn audit(&self) -> Vec<Value> {
        let (_, v) = send(http().get(format!("{}/admin/api/audit", self.url))).await;
        v.as_array().cloned().unwrap_or_default()
    }
}

fn records(p: &Path) -> Vec<Value> {
    std::fs::read_to_string(p)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn http() -> reqwest::Client {
    reqwest::Client::new()
}

async fn send(r: reqwest::RequestBuilder) -> (u16, Value) {
    let resp = r.send().await.unwrap();
    let s = resp.status().as_u16();
    let text = resp.text().await.unwrap();
    (
        s,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

/// A router with both engines on the fake CLIs and the admin-only control plane; `codex` is
/// merged over the Codex block.
async fn rig(codex: Value) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let p = |s: &str| dir.path().join(s).display().to_string();
    let sc = dir.path().join("app-server.jsonl");
    std::fs::write(
        &sc,
        [
            json!({"fake": "expect", "method": "initialize",
                   "result": {"userAgent": "fake/1", "codexHome": "/h"}}),
            json!({"fake": "account"}),
            json!({"fake": "hang"}),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n"),
    )
    .unwrap();
    let mut cx = json!({
        "enabled": true,
        "command": env!("CARGO_BIN_EXE_abhoth-fake-codex"),
        "extraArgs": ["--fake-scenario", sc],
        "workDir": p("codex-work"),
        "codexHome": p("codex-home"),
        "loginTimeoutSeconds": 60,
    });
    for (k, v) in codex.as_object().unwrap() {
        cx[k] = v.clone();
    }
    let cfg = json!({
        "codex": cx,
        "claude": {
            "enabled": true,
            "command": env!("CARGO_BIN_EXE_abhoth-fake-claude"),
            "workDir": p("claude-work"),
            "home": p("claude-home"),
        },
    });
    let json_path = dir.path().join("router.json");
    std::fs::write(&json_path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
    let toml = dir.path().join("router.toml");
    std::fs::write(&toml, TOML.replace("STATE", &p("state").replace('\\', "/"))).unwrap();
    let st = AppState::new(Snapshot::load(&json_path).unwrap(), Some(json_path.clone()));
    orca_router::control::startup::start(&st, &toml)
        .await
        .unwrap();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(server::serve(l, st, Mode::Gateway, std::future::pending()));
    Rig { url, dir }
}

const DEVICE: &str = "\u{1b}[1mWelcome to Codex\u{1b}[0m\n\
1. Open this link in your browser and sign in to your account\n   \
\u{1b}[94mhttps://auth.openai.com/codex/device\u{1b}[0m\n\n\
2. Enter this one-time code (expires in 15 minutes)\n   \u{1b}[94mWXYZ-98765\u{1b}[0m\n";

#[tokio::test]
async fn codex_signs_in_with_a_device_code_and_out_again() {
    let r = rig(json!({"loginTimeoutSeconds": 60})).await;
    let (s, v) = r.get("").await;
    assert_eq!(s, 200, "{v}");
    let cx = &v["codex"];
    assert_eq!(cx["signedIn"], false, "{cx}");
    assert_eq!(cx["canSignIn"], true);
    assert!(cx["checkedAt"].as_u64().unwrap() > 0);
    assert_eq!(cx["login"], Value::Null);

    r.login_script(&format!(
        "{DEVICE}@sleep 400\n@auth\nSuccessfully logged in\n"
    ));
    let (s, v) = r.post("/codex/login", json!({})).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["state"], "waiting");
    assert_eq!(v["url"], "https://auth.openai.com/codex/device");
    assert_eq!(v["code"], "WXYZ-98765");
    assert_eq!(v["by"], "loopback");
    assert_eq!(
        v["expiresAt"].as_u64().unwrap(),
        v["startedAt"].as_u64().unwrap() + 60
    );

    let end = r.login_ends(Duration::from_secs(30)).await;
    assert_eq!(end["state"], "signedIn", "{end}");
    assert!(end.get("code").is_none() && end.get("url").is_none());
    let rec = r.login_records();
    assert_eq!(rec[0]["argv"], json!(["login", "--device-auth"]));
    assert_eq!(
        rec[0]["env"]["CODEX_HOME"],
        r.codex_home().display().to_string()
    );
    assert_eq!(rec[0]["env"]["NO_COLOR"], "1");

    // the finish re-checked the login: signed in, the account without secrets
    let (_, v) = r.get("").await;
    let cx = &v["codex"];
    assert_eq!(cx["signedIn"], true, "{cx}");
    assert_eq!(
        cx["account"],
        json!({"kind": "chatgpt", "email": "op@example.com", "plan": "pro"})
    );
    assert!(
        !v.to_string().contains("fake-secret"),
        "never auth.json: {v}"
    );

    let (s, v) = r.post("/codex/logout", json!({})).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["status"]["signedIn"], false);
    assert!(!r.codex_home().join("auth.json").exists());
    assert_eq!(r.login_records().last().unwrap()["argv"], json!(["logout"]));

    let audit = r.audit().await;
    for action in [
        "subscription.login.start",
        "subscription.login.finish",
        "subscription.logout",
    ] {
        let row = audit
            .iter()
            .find(|a| a["action"] == action)
            .unwrap_or_else(|| panic!("{action} audited: {audit:?}"));
        assert_eq!(row["who"], "loopback");
    }
    assert!(
        audit
            .iter()
            .any(|a| a["action"] == "subscription.login.finish"
                && a.to_string().contains("SignedIn"))
    );
    assert!(!json!(audit).to_string().contains("WXYZ-98765"));
}

#[tokio::test]
async fn one_codex_sign_in_at_a_time_cancel_and_timeout() {
    let r = rig(json!({"loginTimeoutSeconds": 5})).await;
    r.login_script(&format!("{DEVICE}@hang\n"));
    let (s, v) = r.post("/codex/login", json!({})).await;
    assert_eq!((s, v["state"].clone()), (200, json!("waiting")), "{v}");
    let (s, v) = r.post("/codex/login", json!({})).await;
    assert_eq!(s, 409, "only one at a time: {v}");
    let (s, v) = r.post("/codex/logout", json!({})).await;
    assert_eq!(s, 409, "no sign-out during a sign-in: {v}");

    let (s, v) = r.delete("/codex/login").await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["state"], "cancelled");
    assert!(v.get("code").is_none());
    let (s, _) = r.delete("/codex/login").await;
    assert_eq!(s, 409, "nothing left to cancel");
    assert!(
        r.audit()
            .await
            .iter()
            .any(|a| a["action"] == "subscription.login.cancel")
    );

    // loginTimeoutSeconds = 5: the waiting sign-in expires and its CLI is stopped
    let (s, v) = r.post("/codex/login", json!({})).await;
    assert_eq!((s, v["state"].clone()), (200, json!("waiting")), "{v}");
    let id = v["id"].clone();
    let end = r.login_ends(Duration::from_secs(30)).await;
    assert_eq!(
        (end["state"].clone(), end["id"].clone()),
        (json!("expired"), id)
    );
    assert!(
        end["message"]
            .as_str()
            .unwrap()
            .contains("not approved in time")
    );
}

#[tokio::test]
async fn codex_failures_say_why_without_secrets() {
    let r = rig(json!({"loginTimeoutSeconds": 60})).await;
    // the CLI says the code expired
    r.login_script(&format!(
        "{DEVICE}@sleep 100\n@stderr Error: device code expired\n@exit 1\n"
    ));
    let (s, _) = r.post("/codex/login", json!({})).await;
    assert_eq!(s, 200);
    let end = r.login_ends(Duration::from_secs(30)).await;
    assert_eq!(end["state"], "expired", "{end}");

    // it fails before any code: the start answers with the failure
    r.login_script(
        "@stderr Error: login refused for eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9abcdef\n@exit 3\n",
    );
    let (s, v) = r.post("/codex/login", json!({})).await;
    assert_eq!(s, 200);
    assert_eq!(v["state"], "failed", "{v}");
    assert_eq!(v["message"], "Error: login refused for [redacted]");
    assert!(!r.codex_home().join("auth.json").exists());
}

#[tokio::test]
async fn codex_needs_a_login_folder_of_its_own() {
    let r = rig(json!({"codexHome": null})).await;
    let (_, v) = r.get("").await;
    assert_eq!(v["codex"]["canSignIn"], false);
    let (s, v) = r.post("/codex/login", json!({})).await;
    assert_eq!(s, 409);
    assert!(v["error"].as_str().unwrap().contains("codexHome"));
    let (s, _) = r.post("/codex/logout", json!({})).await;
    assert_eq!(s, 409, "never the router's own ~/.codex");
}

#[tokio::test]
async fn claude_status_token_and_sign_out() {
    let r = rig(json!({})).await;
    let (_, v) = r.get("").await;
    let cl = &v["claude"];
    assert_eq!(cl["signedIn"], false, "{cl}");
    assert_eq!(cl["tokenFile"]["source"], "saved");
    assert_eq!(cl["tokenFile"]["present"], false);

    // the CLI's own login: only named fields come back
    std::fs::create_dir_all(r.claude_home()).unwrap();
    std::fs::write(r.claude_home().join(".fake-claude-login"), "").unwrap();
    let (s, v) = r.post("/claude/check", json!({})).await;
    assert_eq!(s, 200);
    assert_eq!(v["signedIn"], true, "{v}");
    assert_eq!(
        v["account"],
        json!({"method": "claude.ai", "email": "op@example.com", "org": "Op",
               "plan": "max", "provider": "firstParty"})
    );
    assert!(!v.to_string().contains("never-shown"));

    // a pasted token: checked, saved privately, never echoed
    let (s, v) = r
        .post(
            "/claude/token",
            json!({"token": "sk-ant-api03-abcdefghijklmnopqrstuvwxyz"}),
        )
        .await;
    assert_eq!(s, 400, "{v}");
    let token = format!("sk-ant-oat01-{}", "Q".repeat(60));
    let (s, v) = r.post("/claude/token", json!({"token": token})).await;
    assert_eq!(s, 200, "{v}");
    assert!(!v.to_string().contains(&token));
    let file = r.claude_work().join("oauth-token");
    assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), token);
    assert_eq!(v["status"]["account"]["method"], "oauth_token");
    let auth = records(&r.claude_home().join("fake-auth-record.jsonl"));
    assert_eq!(
        auth.last().unwrap()["token"],
        token.as_str(),
        "the CLI gets it"
    );
    assert!(auth.iter().all(|a| a["apiKey"].is_null()));

    let (s, v) = r.post("/claude/logout", json!({})).await;
    assert_eq!(s, 200, "{v}");
    assert!(!file.exists());
    assert!(!r.claude_home().join(".fake-claude-login").exists());
    assert_eq!(v["status"]["signedIn"], false);

    let audit = json!(r.audit().await).to_string();
    assert!(audit.contains("subscription.token.save") && audit.contains("subscription.logout"));
    assert!(!audit.contains(&token), "never the token");
}

#[tokio::test]
async fn only_admins() {
    let r = rig(json!({})).await;
    let mut proxied = HeaderMap::new();
    proxied.insert("x-forwarded-for", HeaderValue::from_static("10.0.0.5"));
    let (s, _) = send(
        http()
            .get(format!("{}/admin/api/subscriptions", r.url))
            .headers(proxied.clone()),
    )
    .await;
    assert_eq!(s, 401);

    // a service key that may read the control plane is still not an admin
    let (s, k) = send(
        http()
            .post(format!("{}/admin/api/service-keys", r.url))
            .json(&json!({"name": "ha", "scopes": ["read"]})),
    )
    .await;
    assert_eq!(s, 200, "{k}");
    let mut h = proxied.clone();
    h.insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {}", k["key"].as_str().unwrap())).unwrap(),
    );
    for (m, p) in [
        ("GET", ""),
        ("POST", "/codex/login"),
        ("DELETE", "/codex/login"),
        ("POST", "/codex/logout"),
        ("POST", "/claude/token"),
        ("POST", "/claude/logout"),
    ] {
        let req = http()
            .request(
                m.parse().unwrap(),
                format!("{}/admin/api/subscriptions{p}", r.url),
            )
            .headers(h.clone())
            .json(&json!({"token": "sk-ant-oat01-xxxxxxxxxxxxxxxxxxxx"}));
        let (s, v) = send(req).await;
        assert_eq!(s, 403, "{m} {p}: {v}");
    }
    assert!(r.login_records().is_empty(), "nothing was started");
    assert!(!r.claude_work().join("oauth-token").exists());
}
