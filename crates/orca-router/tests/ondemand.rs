//! Phase 3: built-in on-demand switching against a fake profiles API.

mod common;

use std::time::{Duration, Instant};

use common::*;
use futures_util::StreamExt;
use orca_router::config::{OnDemandModel, RouterConfig, Snapshot};
use orca_router::server::Mode;
use serde_json::{Value, json};

fn fresh_guards(dir: &std::path::Path) -> String {
    let p = dir.join("guards.json");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    std::fs::write(
        &p,
        json!({"at": now, "video": null, "bench": null, "music": false}).to_string(),
    )
    .unwrap();
    p.to_string_lossy().to_string()
}

fn ondemand_cfg(
    a: &str,
    b: &str,
    relay: &str,
    api: &str,
    dir: &std::path::Path,
    dry: bool,
) -> RouterConfig {
    let mut cfg = two_cards(a, b, Some(relay), dir);
    for u in cfg.upstreams.values_mut() {
        u.catalog_model = Some("inkling2-mini".into());
    }
    let od = &mut cfg.on_demand;
    od.enabled = true;
    od.dry_run = dry;
    od.profiles_api = api.to_string();
    od.guards_file = Some(fresh_guards(dir));
    od.poll_slots = false;
    od.min_stay_seconds = 0;
    od.idle_grace_seconds = 0;
    od.models.insert(
        "flash-next".into(),
        OnDemandModel {
            model: "flash-cat".into(),
            engine: "ninfer".into(),
            engine_profile: "ninfer-x".into(),
            served_id: String::new(),
            per_card: Default::default(),
        },
    );
    cfg.slots.enabled = true; // leases from the router's own registry (none held)
    cfg
}

fn profiles_api_fake() -> impl Fn(&Seen) -> Reply + Send + Sync + 'static {
    |s: &Seen| {
        let p = s.path.split('?').next().unwrap_or("");
        match (s.method.as_str(), p) {
            ("GET", "/live") => Reply::Json(200, json!({"layout": "L", "job": null})),
            ("GET", "/profiles") => Reply::Json(
                200,
                json!({"layouts": {"L": {"picks": {
                "A": {"engine": "ninfer", "engineProfile": "p", "model": "inkling2-mini"},
                "B": {"engine": "ninfer", "engineProfile": "p", "model": "inkling2-mini"}}}}}),
            ),
            ("POST", "/compose") => Reply::Json(200, json!({"layout": "combo-test"})),
            ("GET", "/plan") => Reply::Json(200, json!({"changes": {"B": {}}})),
            ("POST", "/switch") => Reply::Json(202, json!({"id": "job1", "estimateSeconds": 5})),
            ("GET", "/jobs/job1") => Reply::Json(200, json!({"state": "running"})),
            _ => Reply::Json(404, json!({"error": "?"})),
        }
    }
}

#[tokio::test]
async fn dry_run_decides_but_never_switches() {
    let (a, b) = (Fake::ok("A").await, Fake::ok("B").await);
    let relay = Fake::ok("relay").await;
    let api = Fake::start(profiles_api_fake()).await;
    let dir = tempfile::tempdir().unwrap();
    let cfg = ondemand_cfg(
        &a.url(),
        &b.url(),
        &relay.url(),
        &api.url(),
        dir.path(),
        true,
    );
    let r = start_router(cfg, None, Mode::Gateway).await;
    let resp = chat(&r.url, json!({"model": "flash-next", "messages": []})).await;
    assert_eq!(resp.status(), 503);
    assert!(resp.headers().contains_key("retry-after"));
    let e: Value = resp.json().await.unwrap();
    let msg = e["error"]["message"].as_str().unwrap();
    assert!(msg.contains("dry run: would switch card B"), "{msg}");
    // nothing was asked of the profiles API beyond reads, nothing went to the relay or the cards
    assert!(
        api.seen().iter().all(|s| s.method == "GET"),
        "{:?}",
        api.seen()
            .iter()
            .map(|s| s.path.clone())
            .collect::<Vec<_>>()
    );
    assert!(relay.seen().is_empty() && a.chats().is_empty() && b.chats().is_empty());
    let v: Value = http()
        .get(format!("{}/ondemand", r.url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["dryRun"], true);
    assert_eq!(v["recent"][0]["action"], "block");
    // a live catalog name still goes straight to its card
    let resp = chat(&r.url, json!({"model": "qwen3.8-27b", "messages": []})).await;
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn quiet_or_video_blocks_with_retry_after() {
    let (a, b) = (Fake::ok("A").await, Fake::ok("B").await);
    let relay = Fake::ok("relay").await;
    let api = Fake::start(profiles_api_fake()).await;
    let dir = tempfile::tempdir().unwrap();
    let cfg = ondemand_cfg(
        &a.url(),
        &b.url(),
        &relay.url(),
        &api.url(),
        dir.path(),
        false,
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    std::fs::write(
        cfg.on_demand.guards_file.as_ref().unwrap(),
        json!({"at": now, "video": "ai-news"}).to_string(),
    )
    .unwrap();
    let r = start_router(cfg, None, Mode::Gateway).await;
    let resp = chat(&r.url, json!({"model": "flash-next", "messages": []})).await;
    assert_eq!(resp.status(), 503);
    assert_eq!(resp.headers()["retry-after"], "300");
    assert!(resp.text().await.unwrap().contains("video pipeline"));
    assert!(api.seen().iter().all(|s| s.method == "GET"));
}

#[tokio::test]
async fn switch_then_stream_from_the_new_card() {
    let (a, b) = (Fake::ok("A").await, Fake::ok("B").await);
    let relay = Fake::ok("relay").await;
    let api = Fake::start(profiles_api_fake()).await;
    let dir = tempfile::tempdir().unwrap();
    let cfg = ondemand_cfg(
        &a.url(),
        &b.url(),
        &relay.url(),
        &api.url(),
        dir.path(),
        false,
    );
    let r = start_router(cfg.clone(), None, Mode::Gateway).await;
    let resp = chat(
        &r.url,
        json!({"model": "flash-next", "messages": [], "stream": true}),
    )
    .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["content-type"], "text/event-stream");
    let mut s = resp.bytes_stream();
    let first = String::from_utf8_lossy(&s.next().await.unwrap().unwrap()).to_string();
    assert!(
        first.contains("reasoning_content") && first.contains("Switching card B to flash-next"),
        "{first}"
    );
    // the profiles API got the composed layout and the switch request
    let posts: Vec<Seen> = api
        .seen()
        .into_iter()
        .filter(|s| s.method == "POST")
        .collect();
    assert_eq!(posts[0].path, "/compose");
    assert_eq!(
        posts[0].body["cards"]["B"],
        json!({"engine": "ninfer", "engineProfile": "ninfer-x", "model": "flash-cat"})
    );
    assert_eq!(posts[0].body["cards"]["A"]["model"], "inkling2-mini");
    assert_eq!(posts[1].path, "/switch");
    assert_eq!(posts[1].body["layout"], "combo-test");
    // the runner switched card B: the next router.json says so
    let mut c2 = cfg.clone();
    c2.upstreams["B"].catalog_model = Some("flash-cat".into());
    c2.upstreams["B"].served_id = "flash-served".into();
    r.st.swap(Snapshot::build(c2, None).unwrap());
    let t0 = Instant::now();
    let mut rest = String::new();
    while let Some(c) = tokio::time::timeout(Duration::from_secs(10), s.next())
        .await
        .unwrap()
    {
        rest.push_str(&String::from_utf8_lossy(&c.unwrap()));
    }
    assert!(t0.elapsed() < Duration::from_secs(9));
    assert!(rest.contains("flash-next is live on card B"), "{rest}");
    assert!(
        rest.contains("\"content\":\"B\"") && rest.ends_with("data: [DONE]\n\n"),
        "{rest}"
    );
    // forwarded to card B with its served id; only one switch for the target
    assert_eq!(b.chats().last().unwrap().body["model"], "flash-served");
    assert_eq!(api.seen().iter().filter(|s| s.path == "/switch").count(), 1);
    assert!(relay.seen().is_empty());
}

// ── 0.16.85: strict names, load on demand, busy cards ───────────────────────────────────────

/// A card that streams without end (a request in flight for as long as the client reads) and
/// answers a plain chat at once.
async fn busy_card(who: &'static str) -> Fake {
    Fake::start(move |s| {
        if s.body.get("stream") == Some(&Value::Bool(true)) {
            Reply::Endless
        } else {
            Reply::Json(
                200,
                json!({"id": "c1", "object": "chat.completion", "model": s.body["model"],
                "choices": [{"index": 0, "message": {"role": "assistant", "content": who},
                             "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}}),
            )
        }
    })
    .await
}

fn switches(api: &Fake) -> usize {
    api.seen().iter().filter(|s| s.path == "/switch").count()
}

async fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    let t0 = Instant::now();
    while !ok() {
        assert!(t0.elapsed() < Duration::from_secs(15), "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// One endless stream on each card (the first chunk read, so both are in flight).
async fn occupy_both(r: &Router_, a: &Fake, b: &Fake) -> Vec<reqwest::Response> {
    let mut held = Vec::new();
    for name in ["qwen3.8-flash-next-a", "qwen3.8-flash-next-b"] {
        let mut resp = chat(
            &r.url,
            json!({"model": name, "messages": [], "stream": true}),
        )
        .await;
        assert_eq!(resp.status(), 200);
        resp.chunk().await.unwrap();
        held.push(resp);
    }
    assert_eq!(
        (
            *a.open_streams.lock().unwrap(),
            *b.open_streams.lock().unwrap()
        ),
        (1, 1)
    );
    held
}

#[tokio::test]
async fn strict_names_answer_only_with_their_model() {
    let a = Fake::ok("A").await;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = two_cards(&a.url(), &a.url(), None, dir.path());
    cfg.strict_models = true;
    cfg.route_names = vec!["qwen3.8-27b".into(), "cold-model".into()];
    let r = start_router(cfg, None, Mode::Gateway).await;
    let msg = json!([{"role": "user", "content": "x"}]);
    // a name the router offers goes to its cards, untouched
    let resp = chat(&r.url, json!({"model": "qwen3.8-27b", "messages": msg})).await;
    assert_eq!(resp.status(), 200);
    assert!(resp.headers().get("x-abhoth-model").is_none());
    // a removed or mistyped name is refused, and the refusal names `auto`
    let resp = chat(
        &r.url,
        json!({"model": "qwen3.6-27b-coder", "messages": msg}),
    )
    .await;
    assert_eq!(resp.status(), 404);
    let e: Value = resp.json().await.unwrap();
    assert_eq!(e["error"]["type"], "model_not_found");
    assert_eq!(e["error"]["model"], "qwen3.6-27b-coder");
    let text = e["error"]["message"].as_str().unwrap();
    assert!(
        text.contains("unknown model") && text.contains("`auto`"),
        "{text}"
    );
    assert_eq!(e["error"]["loaded"].as_array().unwrap().len(), 0, "{e}");
    // a route of this router whose model runs nowhere and is not loaded on demand
    let resp = chat(&r.url, json!({"model": "cold-model", "messages": msg})).await;
    assert_eq!(resp.status(), 503);
    let e: Value = resp.json().await.unwrap();
    assert_eq!(e["error"]["type"], "model_not_loaded");
    // `auto` and no model still get the router's pick, which says what it was
    for body in [
        json!({"model": "auto", "messages": msg}),
        json!({"messages": msg}),
    ] {
        let resp = chat(&r.url, body).await;
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.headers()["x-abhoth-model"], "jarvis-brain");
    }
    // only the real name and the two auto requests reached a card
    assert_eq!(a.chats().len(), 3);
}

#[tokio::test]
async fn auto_picks_an_on_demand_name_that_is_live() {
    let (a, b) = (Fake::ok("A").await, Fake::ok("B").await);
    let relay = Fake::ok("relay").await;
    let api = Fake::start(profiles_api_fake()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = ondemand_cfg(
        &a.url(),
        &b.url(),
        &relay.url(),
        &api.url(),
        dir.path(),
        false,
    );
    // the only names left are on-demand ones; card B runs flash-next's model
    cfg.strict_models = true;
    cfg.deployments.retain(|d| d.relay);
    cfg.upstreams["B"].catalog_model = Some("flash-cat".into());
    cfg.upstreams["B"].served_id = "flash-served".into();
    let r = start_router(cfg, None, Mode::Gateway).await;
    let resp = chat(&r.url, json!({"model": "auto", "messages": []})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-abhoth-model"], "flash-next");
    assert_eq!(b.chats().last().unwrap().body["model"], "flash-served");
    assert!(a.chats().is_empty() && switches(&api) == 0);
}

#[tokio::test]
async fn concurrent_requests_for_an_unloaded_model_share_one_switch() {
    let (a, b) = (Fake::ok("A").await, Fake::ok("B").await);
    let relay = Fake::ok("relay").await;
    let api = Fake::start(profiles_api_fake()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = ondemand_cfg(
        &a.url(),
        &b.url(),
        &relay.url(),
        &api.url(),
        dir.path(),
        false,
    );
    cfg.on_demand.when_busy = "fail".into();
    let r = start_router(cfg.clone(), None, Mode::Gateway).await;
    let asks: Vec<_> = (0..3)
        .map(|_| {
            let url = r.url.clone();
            tokio::spawn(
                async move { chat(&url, json!({"model": "flash-next", "messages": []})).await },
            )
        })
        .collect();
    wait_until("the switch is asked for", || switches(&api) == 1).await;
    // all three wait for the one switch (none failed, none asked for another)
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(asks.iter().all(|h| !h.is_finished()));
    assert_eq!(switches(&api), 1);
    let mut c2 = cfg.clone();
    c2.upstreams["B"].catalog_model = Some("flash-cat".into());
    c2.upstreams["B"].served_id = "flash-served".into();
    r.st.swap(Snapshot::build(c2, None).unwrap());
    for h in asks {
        let resp = tokio::time::timeout(Duration::from_secs(10), h)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resp.status(), 200);
    }
    // the model's own card answered all three; the other card was left alone
    assert_eq!(b.chats().len(), 3);
    assert!(b.chats().iter().all(|c| c.body["model"] == "flash-served"));
    assert!(a.chats().is_empty());
    assert_eq!(switches(&api), 1);
}

#[tokio::test]
async fn every_card_busy_is_a_model_busy_error_and_the_wait_header_queues() {
    let (a, b) = (busy_card("A").await, busy_card("B").await);
    let relay = Fake::ok("relay").await;
    let api = Fake::start(profiles_api_fake()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = ondemand_cfg(
        &a.url(),
        &b.url(),
        &relay.url(),
        &api.url(),
        dir.path(),
        false,
    );
    cfg.on_demand.when_busy = "fail".into();
    let r = start_router(cfg.clone(), None, Mode::Gateway).await;
    let mut held = occupy_both(&r, &a, &b).await;

    // plain and streaming requests both get the HTTP error (never a 200 stream), at once
    for stream in [false, true] {
        let t0 = Instant::now();
        let resp = chat(
            &r.url,
            json!({"model": "flash-next", "messages": [], "stream": stream}),
        )
        .await;
        assert_eq!(resp.status(), 503, "stream={stream}");
        assert!(t0.elapsed() < Duration::from_secs(2));
        assert_eq!(resp.headers()["retry-after"], "30");
        let e: Value = resp.json().await.unwrap();
        let e = &e["error"];
        assert_eq!(e["type"], "model_busy", "{e}");
        assert_eq!(e["model"], "flash-next");
        assert_eq!(e["wait_header"], "x-abhoth-wait");
        let reason = e["reason"].as_str().unwrap();
        assert!(
            reason.contains("card A is busy") && reason.contains("card B is busy"),
            "{reason}"
        );
        let loaded = e["loaded"].as_array().unwrap();
        assert_eq!(loaded.len(), 2, "{e}");
        assert_eq!(loaded[0]["card"], "A");
        assert_eq!(loaded[0]["model"], "inkling2-mini");
        assert!(e["message"].as_str().unwrap().contains("x-abhoth-wait"));
    }
    // nothing in flight was touched and no switch was asked for
    assert_eq!(switches(&api), 0);
    assert_eq!(
        (
            *a.open_streams.lock().unwrap(),
            *b.open_streams.lock().unwrap()
        ),
        (1, 1)
    );

    // with the header the request queues for a card instead
    let url = r.url.clone();
    let waiting = tokio::spawn(async move {
        http()
            .post(format!("{url}/v1/chat/completions"))
            .header("x-abhoth-wait", "1")
            .json(&json!({"model": "flash-next", "messages": []}))
            .send()
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!waiting.is_finished());
    assert_eq!(switches(&api), 0);
    // card B's request ends: B, now idle, is the card that switches (A keeps its request)
    drop(held.pop());
    wait_until("B's stream closes", || *b.open_streams.lock().unwrap() == 0).await;
    wait_until("the switch is asked for", || switches(&api) == 1).await;
    let compose = api
        .seen()
        .into_iter()
        .find(|s| s.path == "/compose")
        .unwrap();
    assert_eq!(compose.body["cards"]["B"]["model"], "flash-cat");
    assert_eq!(compose.body["cards"]["A"]["model"], "inkling2-mini");
    let mut c2 = cfg.clone();
    c2.upstreams["B"].catalog_model = Some("flash-cat".into());
    c2.upstreams["B"].served_id = "flash-served".into();
    r.st.swap(Snapshot::build(c2, None).unwrap());
    let resp = tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(b.chats().last().unwrap().body["model"], "flash-served");
    assert_eq!(*a.open_streams.lock().unwrap(), 1);
}

#[tokio::test]
async fn a_card_brought_up_for_waiting_requests_is_not_taken_for_another_model() {
    let (a, b) = (Fake::ok("A").await, Fake::ok("B").await);
    let relay = Fake::ok("relay").await;
    let api = Fake::start(profiles_api_fake()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = ondemand_cfg(
        &a.url(),
        &b.url(),
        &relay.url(),
        &api.url(),
        dir.path(),
        false,
    );
    cfg.on_demand.when_busy = "fail".into();
    // a second on-demand model, and the cards as they are just after a switch: A serves
    // inkling2-mini, B has come up with flash-next's model for requests still waiting for it
    cfg.on_demand.models.insert(
        "third".into(),
        OnDemandModel {
            model: "third-cat".into(),
            engine: "ninfer".into(),
            engine_profile: "ninfer-x".into(),
            served_id: String::new(),
            per_card: Default::default(),
        },
    );
    cfg.deployments.push(
        serde_json::from_value(json!({"name": "third", "relay": true, "servedId": "third"}))
            .unwrap(),
    );
    cfg.upstreams["B"].catalog_model = Some("flash-cat".into());
    let r = start_router(cfg, None, Mode::Gateway).await;
    let for_flash = orca_router::ondemand::Coordinator::wait_for(&r.st, "flash-cat");
    let on_a = orca_router::ondemand::Coordinator::wait_for(&r.st, "inkling2-mini");
    // both cards are spoken for: the third model gets neither (no flip back and forth)
    let resp = chat(&r.url, json!({"model": "third", "messages": []})).await;
    assert_eq!(resp.status(), 503);
    let e: Value = resp.json().await.unwrap();
    assert_eq!(e["error"]["type"], "model_busy", "{e}");
    assert_eq!(switches(&api), 0);
    // B's waiters still are: A, free again, is the card that goes, never B
    drop(on_a);
    let url = r.url.clone();
    let ask =
        tokio::spawn(async move { chat(&url, json!({"model": "third", "messages": []})).await });
    wait_until("the switch is asked for", || switches(&api) == 1).await;
    let compose = api
        .seen()
        .into_iter()
        .find(|s| s.path == "/compose")
        .unwrap();
    assert_eq!(compose.body["cards"]["A"]["model"], "third-cat");
    drop(for_flash);
    ask.abort();
}
