//! Cloud providers (D156 phase 2): router.toml's `[upstreams.*]` routed like a card, with
//! their key, never passed through raw.

mod common;

use common::{Fake, chat, http, start_router, two_cards};
use orca_router::control::cloud;
use orca_router::control::schema::{ControlConfig, SecretRef, UpstreamDef, UpstreamKind};
use orca_router::server::Mode;
use serde_json::{Value, json};

fn provider(
    c: &mut ControlConfig,
    id: &str,
    base: &str,
    key_file: &std::path::Path,
    models: &[&str],
) {
    c.secrets.insert(
        format!("{id}-key"),
        SecretRef {
            file: Some(key_file.to_string_lossy().to_string()),
            env: None,
        },
    );
    c.upstreams.insert(
        id.into(),
        UpstreamDef {
            kind: UpstreamKind::Openai,
            base_url: base.into(),
            key: Some(format!("secret:{id}-key")),
            enabled: true,
            models: models.iter().map(|m| m.to_string()).collect(),
            ..UpstreamDef::default()
        },
    );
}

#[tokio::test]
async fn a_cloud_model_goes_to_its_provider_with_its_key() {
    let (a, b, p) = (
        Fake::ok("A").await,
        Fake::ok("B").await,
        Fake::ok("P").await,
    );
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("cloud-key");
    std::fs::write(&key, "placeholder-cloud-key\n").unwrap();
    let mut c = ControlConfig::default();
    provider(
        &mut c,
        "example",
        &format!("{}/v1", p.url()),
        &key,
        &["cloud-model", "jarvis-brain"],
    );
    let mut cfg = two_cards(&a.url(), &b.url(), None, dir.path());
    cloud::expand(&c, &mut cfg);
    let r = start_router(cfg, None, Mode::Gateway).await;

    let resp = chat(
        &r.url,
        json!({"model": "cloud-model", "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-abhoth-card"], "cloud-example");
    let seen = p.chats();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/v1/chat/completions");
    assert_eq!(
        seen[0].headers["authorization"],
        "Bearer placeholder-cloud-key"
    );
    assert_eq!(seen[0].body["model"], "cloud-model");
    assert!(a.chats().is_empty() && b.chats().is_empty());

    // a local name stays local; the provider's copy is prefixed
    let resp = chat(
        &r.url,
        json!({"model": "jarvis-brain", "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_ne!(resp.headers()["x-abhoth-card"], "cloud-example");
    let resp = chat(
        &r.url,
        json!({"model": "example/jarvis-brain", "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(resp.headers()["x-abhoth-card"], "cloud-example");
    assert_eq!(p.chats()[1].body["model"], "jarvis-brain");

    // listed with the rest
    let models: Value = http()
        .get(format!("{}/v1/models", r.url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(
        ids.contains(&"cloud-model") && ids.contains(&"example/jarvis-brain"),
        "{ids:?}"
    );

    // the provider's raw API is not passed through, and nothing probed it
    let raw = http()
        .get(format!("{}/cloud-example/v1/models", r.url))
        .send()
        .await
        .unwrap();
    assert_eq!(raw.status(), 404);
    assert!(
        p.seen().iter().all(|s| s.path == "/v1/chat/completions"),
        "{:?}",
        p.seen()
    );
}
