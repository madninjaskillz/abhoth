//! The Codex engine against a fake `codex app-server` (src/bin/fake_codex.rs) replaying a
//! JSON-RPC script: answers, streaming, usage, client tools as dynamic tools, declined
//! approvals, login and rate-limit errors, the timeout, a client that leaves, and access.
#![cfg(feature = "codex-engine")]

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::*;
use futures_util::StreamExt;
use orca_router::config::{RouterConfig, Snapshot};
use orca_router::server::Mode;
use orca_router::state::AppState;
use serde_json::{Value, json};

fn fake_bin() -> &'static str {
    env!("CARGO_BIN_EXE_abhoth-fake-codex")
}

struct Rig {
    r: Router_,
    dir: tempfile::TempDir,
}

impl Rig {
    fn records(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join("record.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
    /// What the engine wrote to the CLI.
    fn stdin(&self) -> Vec<Value> {
        self.records()
            .iter()
            .filter_map(|r| r.get("stdin").cloned())
            .collect()
    }
    fn sent(&self, method: &str) -> Option<Value> {
        self.stdin()
            .into_iter()
            .find(|m| m["method"] == method)
            .map(|m| m["params"].clone())
    }
    fn load(&self) -> (u32, u32) {
        self.r.st.ext.codex.load()
    }
    async fn wait_idle(&self, within: Duration) -> bool {
        let t = Instant::now();
        while t.elapsed() < within {
            if self.load() == (0, 0) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }
}

async fn rig_with(scenario: &str, codex: Value, rest: Value) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let sc = dir.path().join("scenario.jsonl");
    std::fs::write(&sc, scenario).unwrap();
    let rec = dir.path().join("record.jsonl");
    let mut c = json!({
        "enabled": true,
        "command": fake_bin(),
        "extraArgs": ["--fake-scenario", sc, "--fake-record", rec],
        "workDir": dir.path().join("eng"),
        "routes": {"codex-gpt": "gpt-6.3-astra"},
    });
    for (k, v) in codex.as_object().unwrap() {
        c[k] = v.clone();
    }
    let mut cfg = json!({"codex": c});
    for (k, v) in rest.as_object().unwrap() {
        cfg[k] = v.clone();
    }
    let cfg: RouterConfig = serde_json::from_value(cfg).unwrap();
    let r = start_router(cfg, None, Mode::Gateway).await;
    Rig { r, dir }
}

async fn make(scenario: &str, codex: Value) -> Rig {
    rig_with(scenario, codex, json!({})).await
}

fn lines(v: &[Value]) -> String {
    v.iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

fn expect(method: &str, result: Value) -> Value {
    json!({"fake": "expect", "method": method, "result": result})
}

/// The handshake up to a started turn (logged in).
fn prelude() -> Vec<Value> {
    vec![
        expect(
            "initialize",
            json!({"userAgent": "fake/1", "codexHome": "/h"}),
        ),
        expect(
            "account/read",
            json!({"account": {"type": "chatgpt", "email": "op@example.com", "planType": "pro"},
                   "requiresOpenaiAuth": true}),
        ),
        json!({"jsonrpc": "2.0", "method": "configWarning", "params": {"summary": "x"}}),
        expect(
            "thread/start",
            json!({"thread": {"id": "th-1"}, "model": "gpt-6.3-astra"}),
        ),
        expect(
            "turn/start",
            json!({"turn": {"id": "tu-1", "status": "inProgress"}}),
        ),
    ]
}

fn note(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

fn delta(item: &str, t: &str) -> Value {
    note(
        "item/agentMessage/delta",
        json!({"threadId": "th-1", "turnId": "tu-1", "itemId": item, "delta": t}),
    )
}

fn usage(input: u64, cached: u64, output: u64) -> Value {
    note(
        "thread/tokenUsage/updated",
        json!({"threadId": "th-1", "turnId": "tu-1", "tokenUsage": {
            "total": {"totalTokens": input + output, "inputTokens": input,
                      "cachedInputTokens": cached, "cacheWriteInputTokens": 0,
                      "outputTokens": output, "reasoningOutputTokens": 0},
            "last": {"totalTokens": 0, "inputTokens": 0, "cachedInputTokens": 0,
                     "cacheWriteInputTokens": 0, "outputTokens": 0, "reasoningOutputTokens": 0},
            "modelContextWindow": 272000}}),
    )
}

fn completed() -> Value {
    note(
        "turn/completed",
        json!({"threadId": "th-1", "turn": {"id": "tu-1", "status": "completed", "error": null}}),
    )
}

fn hello() -> String {
    let mut s = prelude();
    s.extend([
        delta("m1", "Hello! "),
        delta("m1", "How can I help?"),
        usage(700, 200, 11),
        completed(),
    ]);
    lines(&s)
}

fn hello_body(stream: bool) -> Value {
    json!({"model": "codex-gpt", "stream": stream,
           "stream_options": {"include_usage": true}, "reasoning_effort": "high",
           "messages": [{"role": "system", "content": "You are terse."},
                        {"role": "user", "content": "Say hello."}]})
}

async fn sse(resp: reqwest::Response) -> (Vec<Value>, bool) {
    let text = resp.text().await.unwrap();
    let mut out = Vec::new();
    let mut done = false;
    for l in text.lines() {
        let Some(d) = l.strip_prefix("data: ") else {
            continue;
        };
        if d == "[DONE]" {
            done = true;
        } else {
            out.push(serde_json::from_str(d).unwrap());
        }
    }
    (out, done)
}

#[tokio::test]
async fn answers_like_an_openai_model() {
    let tdir = tempfile::tempdir().unwrap();
    let home = tdir.path().join("codex-home");
    let rig = make(&hello(), json!({"codexHome": home})).await;
    let resp = chat(&rig.r.url, hello_body(false)).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-abhoth-card"], "codex");
    let v: Value = resp.json().await.unwrap();
    assert_eq!(v["object"], "chat.completion");
    assert_eq!(v["model"], "gpt-6.3-astra");
    assert_eq!(
        v["choices"][0]["message"]["content"],
        "Hello! How can I help?"
    );
    assert_eq!(v["choices"][0]["finish_reason"], "stop");
    assert_eq!(v["usage"]["prompt_tokens"], 700);
    assert_eq!(v["usage"]["prompt_tokens_details"]["cached_tokens"], 200);
    assert_eq!(v["usage"]["completion_tokens"], 11);

    // what the CLI was given
    let recs = rig.records();
    assert_eq!(recs[0]["argv"][0], "app-server");
    assert!(Path::new(recs[0]["cwd"].as_str().unwrap()).ends_with("work"));
    assert_eq!(recs[0]["env"]["CODEX_HOME"], home.display().to_string());
    assert!(home.is_dir(), "the engine creates its CODEX_HOME");
    assert!(recs[0]["env"]["OPENAI_API_KEY"].is_null());
    assert!(recs[0]["env"]["CODEX_API_KEY"].is_null());
    let init = rig.sent("initialize").unwrap();
    assert_eq!(init["capabilities"]["experimentalApi"], true);
    let t = rig.sent("thread/start").unwrap();
    assert_eq!(t["model"], "gpt-6.3-astra");
    assert_eq!(t["baseInstructions"], "You are terse.");
    assert_eq!(t["ephemeral"], true);
    assert_eq!(t["sandbox"], "read-only");
    assert_eq!(t["approvalPolicy"], "untrusted");
    assert_eq!(t["config"]["features.shell_tool"], false);
    assert_eq!(t["config"]["features.unified_exec"], false);
    assert_eq!(t["config"]["web_search"], "disabled");
    assert!(t.get("dynamicTools").is_none());
    let turn = rig.sent("turn/start").unwrap();
    assert_eq!(turn["threadId"], "th-1");
    assert_eq!(turn["effort"], "high");
    assert_eq!(turn["input"][0]["text"], "Say hello.");
    assert!(rig.wait_idle(Duration::from_secs(5)).await);

    let models: Value = http()
        .get(format!("{}/v1/models", rig.r.url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models["data"][0]["id"], "codex-gpt");
    assert_eq!(models["data"][0]["max_output_tokens"], 128000);
    let m = http()
        .get(format!("{}/metrics", rig.r.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(m.contains("abhoth_codex_sessions_started_total 1"), "{m}");
}

#[tokio::test]
async fn streams_with_usage() {
    let rig = make(&hello(), json!({})).await;
    let resp = chat(&rig.r.url, hello_body(true)).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["content-type"], "text/event-stream");
    let (chunks, done) = sse(resp).await;
    assert!(done);
    assert_eq!(chunks[0]["choices"][0]["delta"]["role"], "assistant");
    let text: String = chunks
        .iter()
        .filter_map(|c| c["choices"][0]["delta"]["content"].as_str())
        .collect();
    assert_eq!(text, "Hello! How can I help?");
    let fin = chunks
        .iter()
        .find(|c| c["choices"][0]["finish_reason"] == "stop")
        .unwrap();
    assert_eq!(fin["usage"]["completion_tokens"], 11);
    let last = chunks.last().unwrap();
    assert_eq!(last["choices"].as_array().unwrap().len(), 0);
    assert_eq!(last["usage"]["prompt_tokens"], 700);
    assert!(rig.wait_idle(Duration::from_secs(5)).await);
}

fn weather_tools() -> Value {
    json!([{"type": "function", "function": {"name": "get_weather",
        "description": "Current weather for a city",
        "parameters": {"type": "object", "properties": {"city": {"type": "string"}},
                       "required": ["city"]}}}])
}

fn tool_call(id: &str, call: &str, city: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "item/tool/call", "params": {
        "threadId": "th-1", "turnId": "tu-1", "callId": call, "namespace": null,
        "tool": "get_weather", "arguments": {"city": city}}})
}

fn tool_scenario() -> String {
    let mut s = prelude();
    s.extend([
        delta("m1", "Checking."),
        usage(1100, 0, 40),
        tool_call("srv-1", "call_a", "Paris"),
        tool_call("srv-2", "call_b", "Rome"),
        // the real CLI would now wait for the results: the engine stops it instead
        json!({"fake": "hang"}),
    ]);
    lines(&s)
}

#[tokio::test]
async fn client_tools_become_tool_calls() {
    let rig = make(&tool_scenario(), json!({})).await;
    let t = Instant::now();
    let resp = chat(
        &rig.r.url,
        json!({"model": "codex-gpt", "stream": true, "tools": weather_tools(),
               "messages": [{"role": "user", "content": "Weather in Paris and Rome?"}]}),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let (chunks, done) = sse(resp).await;
    assert!(done);
    let calls: Vec<&Value> = chunks
        .iter()
        .filter_map(|c| c["choices"][0]["delta"]["tool_calls"].get(0))
        .collect();
    assert_eq!(calls[0]["id"], "call_a");
    assert_eq!(calls[0]["function"]["name"], "get_weather");
    assert_eq!(calls[1]["function"]["arguments"], r#"{"city":"Paris"}"#);
    assert_eq!(calls[2]["id"], "call_b");
    assert_eq!(calls[2]["index"], 1);
    let fin = chunks
        .iter()
        .find(|c| !c["choices"][0]["finish_reason"].is_null())
        .unwrap();
    assert_eq!(fin["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(fin["usage"]["prompt_tokens"], 1100);
    assert!(rig.wait_idle(Duration::from_secs(15)).await);
    assert!(t.elapsed() < Duration::from_secs(30));

    // the tools went to Codex as dynamic tools; their calls were not answered
    let th = rig.sent("thread/start").unwrap();
    let tool = &th["dynamicTools"][0];
    assert_eq!(tool["type"], "function");
    assert_eq!(tool["name"], "get_weather");
    assert_eq!(tool["inputSchema"]["required"][0], "city");
    assert!(!rig.stdin().iter().any(|m| m["id"] == "srv-1"));

    // non-streaming: the same as message.tool_calls
    let rig = make(&tool_scenario(), json!({})).await;
    let v: Value = chat(
        &rig.r.url,
        json!({"model": "codex-gpt", "tools": weather_tools(),
               "messages": [{"role": "user", "content": "Weather?"}]}),
    )
    .await
    .json()
    .await
    .unwrap();
    let m = &v["choices"][0]["message"];
    assert_eq!(m["content"], "Checking.");
    assert_eq!(m["tool_calls"].as_array().unwrap().len(), 2);
    assert_eq!(
        m["tool_calls"][1]["function"]["arguments"],
        r#"{"city":"Rome"}"#
    );
    assert_eq!(v["choices"][0]["finish_reason"], "tool_calls");
}

#[tokio::test]
async fn codex_own_tools_are_declined() {
    let mut s = prelude();
    s.extend([
        note(
            "item/started",
            json!({"item": {"type": "commandExecution", "id": "c1", "command": "ls"}}),
        ),
        json!({"fake": "request", "message": {"method": "item/commandExecution/requestApproval",
            "params": {"threadId": "th-1", "turnId": "tu-1", "itemId": "c1", "command": "ls"}}}),
        json!({"fake": "request", "message": {"method": "item/fileChange/requestApproval",
            "params": {"threadId": "th-1", "turnId": "tu-1", "itemId": "f1"}}}),
        delta("m1", "I can't run that."),
        completed(),
    ]);
    let rig = make(&lines(&s), json!({})).await;
    let v: Value = chat(&rig.r.url, hello_body(false))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(v["choices"][0]["message"]["content"], "I can't run that.");
    let answers: Vec<Value> = rig
        .stdin()
        .into_iter()
        .filter(|m| m["id"].as_str().is_some_and(|i| i.starts_with("srv-")))
        .collect();
    assert_eq!(answers.len(), 2);
    for a in answers {
        assert_eq!(a["result"]["decision"], "decline");
    }
}

#[tokio::test]
async fn not_logged_in_is_503_before_any_turn() {
    let s = lines(&[
        expect("initialize", json!({})),
        expect(
            "account/read",
            json!({"account": null, "requiresOpenaiAuth": true}),
        ),
        json!({"fake": "hang"}),
    ]);
    let rig = make(&s, json!({})).await;
    let resp = chat(&rig.r.url, hello_body(false)).await;
    assert_eq!(resp.status(), 503);
    let v: Value = resp.json().await.unwrap();
    assert_eq!(v["error"]["type"], "upstream_auth_error");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("codex login")
    );
    assert!(rig.sent("thread/start").is_none());
    assert!(rig.wait_idle(Duration::from_secs(5)).await);

    // a CLI that is not installed
    let rig = make(&s, json!({"command": "abhoth-no-such-codex-cli"})).await;
    assert_eq!(chat(&rig.r.url, hello_body(false)).await.status(), 503);

    // a CLI that dies: its stderr in the answer
    let s = lines(&[
        json!({"fake": "stderr", "text": "panic: config.toml is broken"}),
        json!({"fake": "exit", "code": 3}),
    ]);
    let rig = make(&s, json!({})).await;
    let resp = chat(&rig.r.url, hello_body(false)).await;
    assert_eq!(resp.status(), 502);
    let v: Value = resp.json().await.unwrap();
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("config.toml is broken")
    );
}

#[tokio::test]
async fn usage_limits_are_429_with_retry_after() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut s = prelude();
    s.extend([
        note(
            "account/rateLimits/updated",
            json!({"rateLimits": {"primary": {"usedPercent": 100.0, "windowDurationMins": 300,
                "resetsAt": now + 120}, "secondary": null}}),
        ),
        note(
            "turn/completed",
            json!({"threadId": "th-1", "turn": {"id": "tu-1", "status": "failed", "error": {
                "message": "You've hit your usage limit.", "codexErrorInfo": "usageLimitExceeded",
                "additionalDetails": null}}}),
        ),
    ]);
    let rig = make(&lines(&s), json!({"rateLimitWaitSeconds": 5})).await;
    let resp = chat(&rig.r.url, hello_body(false)).await;
    assert_eq!(resp.status(), 429);
    let ra: u64 = resp.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((100..=121).contains(&ra), "{ra}");
    // while limited, no CLI is started
    assert_eq!(chat(&rig.r.url, hello_body(true)).await.status(), 429);
    let starts = rig
        .records()
        .iter()
        .filter(|r| r.get("argv").is_some())
        .count();
    assert_eq!(starts, 1);
}

#[tokio::test]
async fn a_hanging_cli_times_out_and_a_leaving_client_stops_it() {
    let mut s = prelude();
    s.push(json!({"fake": "hang"}));
    let rig = make(&lines(&s), json!({"timeoutSeconds": 1})).await;
    let t = Instant::now();
    assert_eq!(chat(&rig.r.url, hello_body(false)).await.status(), 504);
    assert!(t.elapsed() < Duration::from_secs(15));
    assert!(rig.wait_idle(Duration::from_secs(5)).await);

    let mut s = prelude();
    s.extend([delta("m1", "Hel"), json!({"fake": "hang"})]);
    let rig = make(&lines(&s), json!({})).await;
    let resp = chat(&rig.r.url, hello_body(true)).await;
    assert_eq!(resp.status(), 200);
    let mut body = resp.bytes_stream();
    let first = body.next().await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&first).contains("assistant"));
    drop(body);
    assert!(
        rig.wait_idle(Duration::from_secs(5)).await,
        "{:?}",
        rig.load()
    );
}

#[tokio::test]
async fn sessions_queue_then_429() {
    let mut s = prelude();
    s.push(json!({"fake": "sleep", "ms": 2500}));
    s.extend([delta("m1", "Hi"), completed()]);
    let rig = make(&lines(&s), json!({"maxSessions": 1, "queueSeconds": 1})).await;
    let url = rig.r.url.clone();
    let first = tokio::spawn(async move { chat(&url, hello_body(false)).await.status() });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(rig.load().0, 1);
    let resp = chat(&rig.r.url, hello_body(false)).await;
    assert_eq!(resp.status(), 429);
    assert!(resp.headers().contains_key("retry-after"));
    assert_eq!(first.await.unwrap(), 200);
}

#[tokio::test]
async fn access_is_admins_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("admin-key");
    std::fs::write(&key, "admin-secret\n").unwrap();
    let cfg: RouterConfig = serde_json::from_value(json!({
        "settings": {"adminKeyFile": key},
        "codex": {"enabled": true}
    }))
    .unwrap();
    let st = AppState::new(Snapshot::build(cfg, None).unwrap(), None);
    let snap = st.snapshot();
    let lan: std::net::IpAddr = "203.0.113.20".parse().unwrap();
    let local: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    let none = axum::http::HeaderMap::new();
    let mut admin = axum::http::HeaderMap::new();
    admin.insert("authorization", "Bearer admin-secret".parse().unwrap());
    use orca_router::codex::allowed;
    assert!(!allowed(&st, &snap, &none, Some(lan)).await);
    assert!(allowed(&st, &snap, &admin, Some(lan)).await);
    assert!(allowed(&st, &snap, &none, Some(local)).await);
    let cfg: RouterConfig =
        serde_json::from_value(json!({"codex": {"enabled": true, "access": "users"}})).unwrap();
    let st = AppState::new(Snapshot::build(cfg, None).unwrap(), None);
    assert!(allowed(&st, &st.snapshot(), &none, Some(lan)).await);
}

#[tokio::test]
async fn bad_requests_are_400_and_start_nothing() {
    let rig = make(&hello(), json!({})).await;
    let mut b = hello_body(false);
    b["n"] = json!(2);
    assert_eq!(chat(&rig.r.url, b).await.status(), 400);
    let mut b = hello_body(false);
    b["reasoning_effort"] = json!("turbo");
    assert_eq!(chat(&rig.r.url, b).await.status(), 400);
    assert!(rig.records().is_empty());
}

#[test]
fn the_example_config_loads() {
    let v: Value =
        serde_json::from_str(include_str!("../../../deploy/router/codex.example.json")).unwrap();
    let cfg: RouterConfig = serde_json::from_value(v).unwrap();
    assert_eq!(cfg.codex.access, "admins");
    let snap = Snapshot::build(cfg, None).unwrap();
    assert_eq!(snap.config.upstreams["codex"].lanes, 32);
    assert!(snap.config.upstreams["codex"].is_virtual());
}
