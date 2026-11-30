//! Router mode (D149) keeps `lmStudio.models` empty in config.json: the router names the model.
//! A project session made while the router could not be asked (the web host starts before the
//! router in the one container; new projects are made from that startup config) had no model,
//! and every prompt failed at once with "No model is configured yet". It asks the router again.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use orca_abstractions::ToolContext;
use orca_core::agent::{AgentSession, ToolRegistry};
use orca_core::client::{ServedModels, client_from_config, client_from_config_or_unset};
use orca_core::config::OrcaConfig;
use orca_core::live::{LiveEventBus, types};
use orca_testkit::{FakeOpenAi, Reply, ServerOptions};
use orca_webui::LiveSession;
use orca_webui::native::{AgentLiveSession, ClientFactory, NativeOptions};
use serde_json::{Value, json};

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..400 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_router_mode_session_made_without_a_model_gets_the_routers_model() {
    let models = json!({"principal": "user:j#1", "claude": false,
        "models": [{"id": "router-model", "contextWindow": 65536, "tools": true, "status": "live"}]});
    let server = FakeOpenAi::start_with(
        vec![Reply::text("Hello from the router's model, all well here.")],
        ServerOptions::default().route("GET /v1/abhoth/models", 200, models.to_string()),
    )
    .await;
    // config.json in router mode, as the startup config was when the router was not up yet:
    // no models (the router names them)
    let mut config = OrcaConfig::default();
    config.lm_studio.connection = Some("router".into());
    config.lm_studio.base_url = server.base_url();
    config.lm_studio.api_key = "abk_test_key_0123456789abcdef".into();
    config.agent.verification_mode = "off".into();
    config.permissions.auto_approve_all = true;
    assert!(config.lm_studio.primary_model().is_none());

    let work = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let client = client_from_config_or_unset(&config, Arc::new(ServedModels::new()));
    let s = AgentSession::new(
        config,
        client,
        ToolRegistry::new(),
        ToolContext::new(work.path()),
    );
    let factory: ClientFactory = Arc::new(|c: &OrcaConfig| {
        client_from_config(c, Arc::new(ServedModels::new())).expect("a model by now")
    });
    let bus = Arc::new(LiveEventBus::new());
    let seen: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let sink = seen.clone();
    let _sub = bus.subscribe(move |e| sink.lock().unwrap().push((e.kind.clone(), e.data.clone())));
    let live = AgentLiveSession::start_with(
        s,
        bus.clone(),
        "worker",
        NativeOptions {
            config_home: Some(home.path().to_path_buf()),
            client_factory: Some(factory),
            ..Default::default()
        },
    );
    assert!(live.submit_prompt("hello", "web").await.is_none());
    until("the turn end", || {
        seen.lock()
            .unwrap()
            .iter()
            .any(|(k, _)| k == types::TURN_END)
    })
    .await;
    let events = seen.lock().unwrap().clone();
    let notices: Vec<&Value> = events
        .iter()
        .filter(|(k, _)| k == types::NOTICE)
        .map(|(_, d)| d)
        .collect();
    assert!(
        !notices
            .iter()
            .any(|d| d["text"].as_str().unwrap_or("").contains("No model")),
        "{notices:?}"
    );
    let reqs = server.requests();
    assert_eq!(reqs.len(), 1, "one chat request");
    assert_eq!(reqs[0].body["model"], "router-model");
    assert!(
        reqs[0]
            .header("authorization")
            .is_some_and(|a| a.starts_with("Bearer abk_"))
    );
    // the session's settings show the router's model; config.json was not given it
    assert_eq!(
        live.config().lm_studio.primary_model(),
        Some("router-model")
    );
    let file = std::fs::read_to_string(home.path().join("config.json")).unwrap_or_default();
    assert!(!file.contains("router-model"), "{file}");
    live.shutdown().await;
}

/// 0.16.58: a desktop app that ran keyless until the router required keys got its key (a key
/// request approved, saved in config.json), but its open project kept the client it was made
/// with, and every turn was refused 401 "this router needs an API key". The turn picks up the
/// saved key, and its retry (a restart's 503 page) sends it too.
#[tokio::test(flavor = "multi_thread")]
async fn a_router_key_saved_after_the_session_started_goes_with_the_turn_and_its_retry() {
    let server = FakeOpenAi::start_with(
        vec![
            Reply::error(503, "<html>upstream restarting</html>"),
            Reply::text("Hello with the key, all well here and nothing else to say."),
        ],
        ServerOptions::default(),
    )
    .await;
    let mut config = OrcaConfig::default();
    config.lm_studio.connection = Some("router".into());
    config.lm_studio.base_url = server.base_url();
    config.lm_studio.models = vec!["router-model".into()];
    config.agent.verification_mode = "off".into();
    config.permissions.auto_approve_all = true;
    let work = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    // the session as the project opened it: no key yet
    let client = client_from_config(&config, Arc::new(ServedModels::new())).unwrap();
    let s = AgentSession::new(
        config.clone(),
        client,
        ToolRegistry::new(),
        ToolContext::new(work.path()),
    );
    // then the key is saved in config.json (Settings > Connection)
    let key = "abk_saved_later_0123456789abcdef";
    let mut file = orca_core::config::ConfigManager::new(Some(home.path()));
    file.config = config;
    file.config.lm_studio.api_key = key.into();
    file.save().unwrap();

    let factory: ClientFactory =
        Arc::new(|c: &OrcaConfig| client_from_config(c, Arc::new(ServedModels::new())).unwrap());
    let bus = Arc::new(LiveEventBus::new());
    let seen: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let sink = seen.clone();
    let _sub = bus.subscribe(move |e| sink.lock().unwrap().push((e.kind.clone(), e.data.clone())));
    let live = AgentLiveSession::start_with(
        s,
        bus.clone(),
        "worker",
        NativeOptions {
            config_home: Some(home.path().to_path_buf()),
            client_factory: Some(factory),
            ..Default::default()
        },
    );
    assert!(live.submit_prompt("hello", "web").await.is_none());
    until("the turn end", || {
        seen.lock()
            .unwrap()
            .iter()
            .any(|(k, _)| k == types::TURN_END)
    })
    .await;
    let reqs = server.requests();
    assert!(reqs.len() >= 2, "the 503, then the retry: {}", reqs.len());
    let want = format!("Bearer {key}");
    for (i, r) in reqs.iter().enumerate() {
        assert_eq!(
            r.header("authorization"),
            Some(want.as_str()),
            "request {i}"
        );
    }
    let ends: Vec<Value> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|(k, _)| k == types::TURN_END)
        .map(|(_, d)| d.clone())
        .collect();
    assert_ne!(ends[0]["reason"], "error", "{ends:?}");
    assert_eq!(live.config().lm_studio.api_key, key);
    live.shutdown().await;
}
