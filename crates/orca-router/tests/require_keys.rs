//! `access.require_keys`: the HTTP API needs a key (keyless callers on this machine excepted);
//! every request's caller is in the request log, never the key.

mod common;

use common::*;
use orca_router::server::Mode;
use serde_json::json;

const SVC_KEY: &str = "abk_svc_pipelinepipelinepipeline";

struct Keys;

#[async_trait::async_trait]
impl orca_router::access::keys::Introspector for Keys {
    async fn introspect(&self, d: &str) -> Result<orca_core::router_link::Introspection, String> {
        use orca_core::router_link::{Introspection, Role, key_digest};
        Ok(if d == key_digest(SVC_KEY) {
            Introspection {
                active: true,
                user_id: Some(1),
                name: Some("admin".into()),
                role: Some(Role::Service),
                key_id: Some(9),
                key_name: Some("video-pipeline-ai-news".into()),
                scopes: vec!["chat".into(), "models".into()],
                ..Default::default()
            }
        } else {
            Introspection::default()
        })
    }
}

fn control_plane(require: bool) -> std::sync::Arc<orca_router::control_api::ControlPlane> {
    use orca_router::access::keys::{CacheTimes, KeyCache, system_clock};
    use orca_router::access::{Access, AccessSettings};
    let cache = KeyCache::new(
        std::sync::Arc::new(Keys),
        CacheTimes::default(),
        system_clock(),
    );
    let access = Access::with_parts(
        AccessSettings {
            loopback_admin: false,
            anonymous_lan: vec!["127.0.0.0/8".into()],
            require_keys: require,
            ..Default::default()
        },
        None,
        Some(cache),
        std::sync::Arc::new(|| chrono::Utc::now().timestamp()),
    );
    std::sync::Arc::new(orca_router::control_api::ControlPlane {
        access,
        backend: orca_router::control_api::demo::DemoControl::new(),
    })
}

fn log_lines(path: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

async fn router(require: bool, dir: &std::path::Path) -> (Router_, Fake, Fake) {
    let (a, b) = (Fake::ok("A").await, Fake::ok("B").await);
    let mut cfg = two_cards(&a.url(), &b.url(), None, dir);
    cfg.settings.request_log = Some(dir.join("requests.jsonl").to_string_lossy().to_string());
    let r = start_router(cfg, None, Mode::Gateway).await;
    let _ = r.st.control.set(control_plane(require));
    (r, a, b)
}

fn body() -> serde_json::Value {
    json!({"model": "qwen3.8-27b", "messages": [{"role": "user", "content": "hi"}]})
}

#[tokio::test]
async fn with_require_keys_a_proxied_keyless_call_is_refused_and_keys_are_logged() {
    let dir = tempfile::tempdir().unwrap();
    let (r, a, b) = router(true, dir.path()).await;
    let c = http();
    // passed on by a proxy, no key: refused before any card is asked
    let resp = c
        .post(format!("{}/v1/chat/completions", r.url))
        .header("x-forwarded-for", "203.0.113.9")
        .json(&body())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    let resp = c
        .get(format!("{}/v1/models", r.url))
        .header("x-forwarded-for", "203.0.113.9")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    assert!(a.chats().is_empty() && b.chats().is_empty());
    // a bad key: refused too
    let resp = c
        .post(format!("{}/v1/chat/completions", r.url))
        .header("x-forwarded-for", "203.0.113.9")
        .bearer_auth("abk_nope_nopenopenopenopenope")
        .json(&body())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    // ... but not from this machine (some clients always send a key, even a made-up one)
    let resp = c
        .get(format!("{}/v1/models", r.url))
        .bearer_auth("abk_nope_nopenopenopenopenope")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    // a service key works from anywhere, and the log names it
    let resp = c
        .post(format!("{}/v1/chat/completions", r.url))
        .header("x-forwarded-for", "203.0.113.9")
        .bearer_auth(SVC_KEY)
        .json(&body())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    // this machine without a key keeps working (the web UI, Nodens, the host's scripts)
    let resp = c
        .post(format!("{}/v1/chat/completions", r.url))
        .json(&body())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    // health, status and discovery stay open
    for p in ["/health", "/health/liveliness", "/status"] {
        let resp = c
            .get(format!("{}{p}", r.url))
            .header("x-forwarded-for", "203.0.113.9")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "{p}");
    }
    let log = log_lines(&dir.path().join("requests.jsonl"));
    let raw = std::fs::read_to_string(dir.path().join("requests.jsonl")).unwrap();
    assert!(!raw.contains(SVC_KEY) && !raw.contains("abk_nope"), "{raw}");
    let refused: Vec<_> = log.iter().filter(|l| l["status"] == 401).collect();
    assert_eq!(refused.len(), 3, "{raw}");
    assert!(refused.iter().all(|l| l["kind"] == "refused"));
    let ok: Vec<_> = log
        .iter()
        .filter(|l| l["status"] == 200 && l["path"] == "/v1/chat/completions")
        .collect();
    assert_eq!(ok.len(), 2, "{raw}");
    assert_eq!(ok[0]["who"], "service:video-pipeline-ai-news#9");
    assert_eq!(ok[1]["who"], "anonymous-lan");
    // the media routes take keys the same way, video included
    for p in ["/v1/video/generations", "/v1/images/generations"] {
        let resp = c
            .post(format!("{}{p}", r.url))
            .header("x-forwarded-for", "203.0.113.9")
            .json(&json!({"prompt": "a cat surfing"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 401, "{p}");
    }
}

#[tokio::test]
async fn without_require_keys_keyless_lan_callers_work_as_before() {
    let dir = tempfile::tempdir().unwrap();
    let (r, _a, _b) = router(false, dir.path()).await;
    let resp = http()
        .post(format!("{}/v1/chat/completions", r.url))
        .header("x-forwarded-for", "203.0.113.9")
        .json(&body())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    // a bad key is let in too (named in the log), as before this change
    let resp = http()
        .post(format!("{}/v1/chat/completions", r.url))
        .bearer_auth("abk_nope_nopenopenopenopenope")
        .json(&body())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let raw = std::fs::read_to_string(dir.path().join("requests.jsonl")).unwrap();
    assert!(raw.contains("\"who\":\"invalid-key\""), "{raw}");
    assert!(!raw.contains("abk_nope"), "{raw}");
}
