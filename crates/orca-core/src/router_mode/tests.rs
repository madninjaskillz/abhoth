use super::*;
use crate::config::model::SlotsConfig;

fn model(id: &str) -> RouterModel {
    RouterModel {
        id: id.into(),
        kind: "local".into(),
        ..Default::default()
    }
}

fn router_config() -> OrcaConfig {
    let mut c = OrcaConfig::default();
    c.lm_studio.connection = Some("router".into());
    c.lm_studio.base_url = "http://router.lan:8010/v1".into();
    c
}

fn get<'a>(ov: &'a [(String, Value)], k: &str) -> Option<&'a Value> {
    ov.iter().find(|(p, _)| p == k).map(|(_, v)| v)
}

#[test]
fn root_of_takes_any_form_of_the_url() {
    for u in [
        "http://h:8010",
        "http://h:8010/",
        "http://h:8010/v1",
        "http://h:8010/v1/",
        "http://h:8010/V1",
        " h:8010/v1 ",
    ] {
        assert_eq!(root_of(u), "http://h:8010", "{u}");
    }
    assert_eq!(
        root_of("https://r.example/abhoth/v1"),
        "https://r.example/abhoth"
    );
    assert_eq!(base_url_of("http://h:8010/", None), "http://h:8010/v1");
}

#[test]
fn only_a_document_naming_the_router_service_identifies_one() {
    let doc = json!({"service": "abhoth-router", "api": 1, "name": "DT", "version": "0.16.9",
        "capabilities": ["chat", "model-meta"], "auth": {"required": false, "keys": true}});
    let info = parse_info(&doc.to_string()).unwrap();
    assert_eq!(info.name, "DT");
    assert_eq!(info.paths.models, MODELS_PATH);
    assert!(parse_info(r#"{"service":"something-else"}"#).is_none());
    assert!(parse_info("<html>not found</html>").is_none());
    // Unknown fields from a newer router are fine.
    let newer = json!({"service": "abhoth-router", "api": 2, "future": {"x": 1}});
    assert_eq!(parse_info(&newer.to_string()).unwrap().api, 2);
}

#[test]
fn server_mode_gets_no_overrides_from_apply() {
    let dir = tempfile::tempdir().unwrap();
    let mut m = crate::config::ConfigManager::new(Some(dir.path()));
    m.load().unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let notices = rt.block_on(apply(&mut m, &probe_client()));
    assert!(notices.is_empty());
    assert!(m.overlay_paths().is_empty());
}

#[test]
fn the_router_owned_settings_are_turned_off_even_without_metadata() {
    let mut c = router_config();
    c.lm_studio.provider = Some("anthropic".into());
    c.lm_studio.backup_on_refusal = true;
    c.lm_studio.backup_min_response_length = 20;
    c.lm_studio.pair_model_programming = true;
    c.slots = Some(SlotsConfig {
        enabled: true,
        ..Default::default()
    });
    c.profiles.active = Some("dense2".into());
    let (ov, notices) = overrides(&c, None);
    assert!(notices.is_empty());
    assert_eq!(get(&ov, "lmStudio.provider"), Some(&Value::Null));
    assert_eq!(get(&ov, "lmStudio.backupOnRefusal"), Some(&json!(false)));
    assert_eq!(
        get(&ov, "lmStudio.backupMinResponseLength"),
        Some(&json!(0))
    );
    assert_eq!(
        get(&ov, "lmStudio.pairModelProgramming"),
        Some(&json!(false))
    );
    assert_eq!(get(&ov, "slots.enabled"), Some(&json!(false)));
    assert_eq!(get(&ov, "profiles.active"), Some(&Value::Null));
    assert_eq!(
        get(&ov, "context.autoDetectContextWindow"),
        Some(&json!(false))
    );
    // Nothing about the model without metadata.
    assert!(get(&ov, "context.contextWindowSize").is_none());
    assert!(get(&ov, "lmStudio.models").is_none());
}

#[test]
fn the_chosen_models_metadata_replaces_the_local_model_settings() {
    let mut c = router_config();
    c.lm_studio.models = vec!["Coder".into(), "backup".into()];
    c.lm_studio.native_tool_calling = false;
    let mut coder = model("coder");
    coder.context_window = Some(65536);
    coder.max_output_tokens = Some(65536);
    coder.vision = Some(false);
    coder.tools = Some(true);
    coder.sampling = json!({"temperature": 0.6, "top_k": 20, "reasoning_effort": "low"})
        .as_object()
        .unwrap()
        .clone();
    let doc = RouterModels {
        models: vec![model("other"), coder],
        ..Default::default()
    };
    let (ov, notices) = overrides(&c, Some(&doc));
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(get(&ov, "context.contextWindowSize"), Some(&json!(65536)));
    assert_eq!(get(&ov, "lmStudio.vision"), Some(&json!(false)));
    assert_eq!(get(&ov, "lmStudio.nativeToolCalling"), Some(&json!(true)));
    // No output cap from the router's limit (none is sent; the negotiator is skipped).
    assert!(get(&ov, "lmStudio.maxTokens").is_none());
    // The router's spelling, and no client-side backups.
    assert_eq!(get(&ov, "lmStudio.models"), Some(&json!(["coder"])));
    assert_eq!(
        get(&ov, "lmStudio.modelSampling"),
        Some(&json!({"coder": {"temperature": 0.6, "topK": 20}}))
    );
}

#[test]
fn unknown_capabilities_leave_the_local_values() {
    let mut c = router_config();
    c.lm_studio.models = vec!["m".into()];
    let doc = RouterModels {
        models: vec![model("m")],
        ..Default::default()
    };
    let (ov, _) = overrides(&c, Some(&doc));
    assert!(get(&ov, "lmStudio.vision").is_none());
    assert!(get(&ov, "lmStudio.nativeToolCalling").is_none());
    assert!(get(&ov, "context.contextWindowSize").is_none());
    assert!(get(&ov, "lmStudio.models").is_none(), "unchanged list");
}

#[test]
fn a_local_per_model_sampling_value_wins_over_the_routers() {
    let mut c = router_config();
    c.lm_studio.models = vec!["m".into()];
    let mut ms = crate::config::model::Map::new();
    ms.insert(
        "m".into(),
        crate::config::model::SamplingConfig {
            temperature: Some(1.1),
            ..Default::default()
        },
    );
    c.lm_studio.model_sampling = Some(ms);
    let mut m = model("m");
    m.sampling = json!({"temperature": 0.6, "top_p": 0.9})
        .as_object()
        .unwrap()
        .clone();
    let (ov, _) = overrides(
        &c,
        Some(&RouterModels {
            models: vec![m],
            ..Default::default()
        }),
    );
    let s = &get(&ov, "lmStudio.modelSampling").unwrap()["m"];
    assert_eq!(s["topP"], json!(0.9));
    assert!((s["temperature"].as_f64().unwrap() - 1.1).abs() < 1e-6);
}

#[test]
fn no_model_chosen_picks_a_live_one_and_says_so() {
    let c = router_config();
    let mut live = model("live-one");
    live.status = Some("live".into());
    let mut cold = model("cold-one");
    cold.status = Some("cold".into());
    let doc = RouterModels {
        models: vec![cold, live],
        ..Default::default()
    };
    let (ov, notices) = overrides(&c, Some(&doc));
    assert_eq!(get(&ov, "lmStudio.models"), Some(&json!(["live-one"])));
    assert!(notices[0].contains("live-one"), "{notices:?}");
}

#[test]
fn a_model_the_router_does_not_offer_is_kept_and_reported() {
    let mut c = router_config();
    c.lm_studio.models = vec!["gone".into()];
    let doc = RouterModels {
        models: vec![model("m")],
        ..Default::default()
    };
    let (ov, notices) = overrides(&c, Some(&doc));
    assert!(get(&ov, "lmStudio.models").is_none());
    assert!(notices[0].contains("'gone'"), "{notices:?}");
}

#[test]
fn router_overrides_never_reach_config_json() {
    let dir = tempfile::tempdir().unwrap();
    let mut m = crate::config::ConfigManager::new(Some(dir.path()));
    m.load().unwrap();
    m.config.lm_studio.connection = Some("router".into());
    m.config.lm_studio.models = vec!["a".into(), "b".into()];
    m.config.context.context_window_size = 8192;
    m.save().unwrap();
    m.load().unwrap();
    let mut meta = model("a");
    meta.context_window = Some(131072);
    meta.tools = Some(true);
    let (ov, _) = overrides(
        &m.config,
        Some(&RouterModels {
            models: vec![meta],
            ..Default::default()
        }),
    );
    m.apply_router(&ov).unwrap();
    assert_eq!(m.config.context.context_window_size, 131072);
    assert!(m.config.lm_studio.native_tool_calling);
    assert_eq!(m.config.lm_studio.models, vec!["a".to_string()]);
    assert!(m.config.lm_studio.is_router());
    m.save().unwrap();
    let text = std::fs::read_to_string(m.file_path()).unwrap();
    let saved: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(saved["context"]["contextWindowSize"], json!(8192));
    assert_eq!(saved["lmStudio"]["models"], json!(["a", "b"]));
    assert_eq!(saved["lmStudio"]["nativeToolCalling"], json!(false));
    assert_eq!(saved["lmStudio"]["connection"], json!("router"));
}

/// A tiny HTTP server: answers `path` with `body`, records the request headers.
async fn serve_once(
    path: &'static str,
    body: Value,
) -> (String, std::sync::Arc<Mutex<Vec<(String, String)>>>) {
    use axum::routing::get;
    let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    let app = axum::Router::new().route(
        path,
        get(move |h: axum::http::HeaderMap| {
            let s2 = s2.clone();
            let body = body.clone();
            async move {
                let mut v = s2.lock().unwrap();
                for (k, val) in &h {
                    v.push((k.to_string(), val.to_str().unwrap_or("").to_string()));
                }
                axum::Json(body)
            }
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(l, app).await;
    });
    (format!("http://{addr}"), seen)
}

#[tokio::test]
async fn identify_asks_the_well_known_path_without_switching() {
    let doc = json!({"service": "abhoth-router", "api": 1, "name": "Test router"});
    let (root, seen) = serve_once(WELL_KNOWN_PATH, doc).await;
    let info = identify(&format!("{root}/v1/"), &probe_client())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(info.name, "Test router");
    let h = seen.lock().unwrap().clone();
    assert!(h.contains(&(NO_SWITCH_HEADER.to_string(), "1".to_string())));
    assert!(!h.iter().any(|(k, _)| k == "authorization"));
}

#[tokio::test]
async fn a_plain_server_is_not_a_router_and_a_dead_one_is_an_error() {
    // Answers 404 on the well-known path.
    let (root, _) = serve_once("/v1/models", json!({"data": []})).await;
    assert_eq!(identify(&root, &probe_client()).await, Ok(None));
    let dead = format!("http://127.0.0.1:{}", orca_testkit::closed_port());
    assert!(identify(&dead, &probe_client()).await.is_err());
}

#[tokio::test]
async fn model_metadata_is_fetched_with_the_key_and_no_switch() {
    let doc = json!({"principal": "user:j#1", "claude": true,
        "models": [{"id": "m", "contextWindow": 4096, "tools": true, "kind": "local"}]});
    let (root, seen) = serve_once(MODELS_PATH, doc).await;
    let m = fetch_models(&format!("{root}/v1"), "abk_secret", &probe_client())
        .await
        .unwrap();
    assert!(m.claude);
    assert_eq!(m.find("M").unwrap().context_window, Some(4096));
    let h = seen.lock().unwrap().clone();
    assert!(h.contains(&("authorization".to_string(), "Bearer abk_secret".to_string())));
    assert!(h.contains(&(NO_SWITCH_HEADER.to_string(), "1".to_string())));
}

#[test]
fn a_sessions_save_keeps_the_router_values_out_of_config_json() {
    use crate::config::schema::{ProfileOverlay, ROUTER_OVERLAY};
    let dir = tempfile::tempdir().unwrap();
    let mut m = crate::config::ConfigManager::new(Some(dir.path()));
    m.load().unwrap();
    m.config.lm_studio.connection = Some("router".into());
    m.save().unwrap();
    m.load().unwrap();
    let mut meta = model("a");
    meta.context_window = Some(131072);
    let (ov, _) = overrides(
        &m.config,
        Some(&RouterModels {
            models: vec![meta],
            ..Default::default()
        }),
    );
    m.apply_router(&ov).unwrap();
    let overlay = ProfileOverlay::of(&m).unwrap();
    assert_eq!(overlay.profile, ROUTER_OVERLAY);
    assert!(overlay.covers("context.contextWindowSize"));
    assert!(!overlay.covers("permissions.autoApproveAll"));
    // As the web UI's project settings save: the session's config adopted with the overlay.
    let mut session = m.config.clone();
    session.permissions.auto_approve_read_only = !session.permissions.auto_approve_read_only;
    let mut saver = crate::config::ConfigManager::new(Some(dir.path()));
    saver.load().unwrap();
    saver.adopt(session.clone(), overlay.paths.clone());
    saver.save().unwrap();
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(saver.file_path()).unwrap()).unwrap();
    assert_eq!(saved["context"]["contextWindowSize"], json!(8192));
    assert!(saved["lmStudio"]["models"].as_array().unwrap().is_empty());
    assert_eq!(
        saved["permissions"]["autoApproveReadOnly"],
        json!(session.permissions.auto_approve_read_only)
    );
}

#[test]
fn lm_studios_placeholder_key_is_not_sent_to_a_router() {
    let mut c = router_config();
    crate::config::manager::synthesize_default_provider(&mut c);
    assert_eq!(c.lm_studio.api_key, "lm-studio");
    let (ov, _) = overrides(&c, None);
    assert_eq!(get(&ov, "lmStudio.apiKey"), Some(&json!("")));
    assert_eq!(get(&ov, "providers.lmstudio.apiKey"), Some(&json!("")));
    // A real key stays.
    c.lm_studio.api_key = "abk_user_x".into();
    let (ov, _) = overrides(&c, None);
    assert!(get(&ov, "lmStudio.apiKey").is_none());
}

#[tokio::test]
async fn the_placeholder_key_is_not_sent_for_metadata() {
    let (root, seen) = serve_once(MODELS_PATH, json!({"models": []})).await;
    fetch_models(&root, "lm-studio", &probe_client())
        .await
        .unwrap();
    assert!(
        !seen
            .lock()
            .unwrap()
            .iter()
            .any(|(k, _)| k == "authorization")
    );
}

#[test]
fn key_kinds_never_show_the_key() {
    assert_eq!(key_kind(""), "none");
    assert_eq!(key_kind(" lm-studio "), "placeholder");
    assert_eq!(key_kind("LM-Studio"), "placeholder");
    assert_eq!(key_kind("abk_user_secretsecret"), "abhoth");
    assert_eq!(key_kind("sk-something"), "other");
}

#[test]
fn only_abhoth_keys_go_to_a_router() {
    assert!(is_router_key("abk_0123456789abcdef"));
    assert!(is_router_key(" abk_0123456789abcdef "));
    for k in [
        "",
        "abk_",
        "lm-studio",
        "sk-ant-x",
        "sk-gateway",
        "abk_has space",
    ] {
        assert!(!is_router_key(k), "{k}");
    }
    // A config already in router mode with another server's key: no key is sent, with a note.
    let mut c = router_config();
    c.lm_studio.api_key = "sk-gateway-key".into();
    let (ov, notes) = overrides(&c, None);
    assert_eq!(get(&ov, "lmStudio.apiKey"), Some(&json!("")));
    assert!(
        notes.iter().any(|n| n.contains("not an Abhoth key")),
        "{notes:?}"
    );
    assert!(notes.iter().all(|n| !n.contains("sk-gateway-key")));
    // An env var holding one is cleared too.
    let mut c = router_config();
    c.lm_studio.api_key = String::new();
    c.lm_studio.api_key_env = Some("ABHOTH_TEST_NOT_SET_ANYWHERE".into());
    let (ov, notes) = overrides(&c, None);
    assert_eq!(get(&ov, "lmStudio.apiKeyEnv"), Some(&Value::Null));
    assert!(
        notes.is_empty(),
        "no key at all is not worth a note: {notes:?}"
    );
}

#[tokio::test]
async fn another_servers_key_is_not_sent_for_metadata() {
    let (root, seen) = serve_once(MODELS_PATH, json!({"models": []})).await;
    fetch_models(&root, "sk-gateway-key", &probe_client())
        .await
        .unwrap();
    assert!(
        !seen
            .lock()
            .unwrap()
            .iter()
            .any(|(k, _)| k == "authorization")
    );
}

#[tokio::test]
async fn key_requests_post_without_a_key_and_never_switch() {
    use axum::routing::post;
    let seen = std::sync::Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let s2 = seen.clone();
    let s3 = seen.clone();
    let app = axum::Router::new()
        .route(
            KEY_REQUESTS_PATH,
            post(move |h: axum::http::HeaderMap, axum::Json(b): axum::Json<Value>| {
                let s2 = s2.clone();
                async move {
                    assert_eq!(h[NO_SWITCH_HEADER], "1");
                    assert!(h.get("authorization").is_none());
                    s2.lock().unwrap().push(("start".into(), b));
                    axum::Json(json!({"id": "r1", "code": "ABCD-2345", "poll": "p", "expiresIn": 900, "interval": 3}))
                }
            }),
        )
        .route(
            KEY_REQUESTS_POLL_PATH,
            post(move |axum::Json(b): axum::Json<Value>| {
                let s3 = s3.clone();
                async move {
                    s3.lock().unwrap().push(("poll".into(), b));
                    axum::Json(json!({"status": "approved", "key": "abk_new", "name": "desk"}))
                }
            }),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(l, app).await;
    });
    let base = format!("http://{addr}/v1");
    let t = start_key_request(&base, "Abhoth desktop on Test", &probe_client())
        .await
        .unwrap();
    assert_eq!((t.code.as_str(), t.interval), ("ABCD-2345", 3));
    let st = poll_key_request(&base, &t.id, &t.poll, &probe_client())
        .await
        .unwrap();
    assert_eq!(st.status, "approved");
    assert_eq!(st.to_string(), "approved", "Display never shows the key");
    let calls = seen.lock().unwrap().clone();
    assert_eq!(calls[0].1, json!({"client": "Abhoth desktop on Test"}));
    assert_eq!(calls[1].1, json!({"id": "r1", "poll": "p"}));
    // A router without the feature: a clear answer.
    let (root, _) = serve_once("/nothing", json!({})).await;
    let e = start_key_request(&root, "x", &probe_client())
        .await
        .unwrap_err();
    assert!(e.contains("does not take key requests"), "{e}");
}

/// The web host started before the router (one container): its sessions had no model and
/// every prompt failed with "No model is configured yet". The next ask resolves it.
#[tokio::test]
async fn a_config_made_while_the_router_was_down_gets_its_model_when_asked_again() {
    let mut c = router_config();
    c.lm_studio.api_key = "abk_test_key_0123456789abcdef".into();
    // config.json in router mode: no models, the router names them
    assert!(c.lm_studio.models.is_empty());
    let port = orca_testkit::closed_port();
    c.lm_studio.base_url = format!("http://127.0.0.1:{port}/v1");
    // router down: nothing yet
    assert!(resolve_model(&c, &probe_client()).await.is_none());
    let doc = json!({"principal": "user:j#1",
        "models": [{"id": "qwen-test", "contextWindow": 32768, "status": "live", "kind": "local"}]});
    let (root, seen) = serve_once(MODELS_PATH, doc).await;
    c.lm_studio.base_url = format!("{root}/v1");
    let (got, paths) = resolve_model(&c, &probe_client()).await.unwrap();
    assert_eq!(got.lm_studio.primary_model(), Some("qwen-test"));
    assert_eq!(got.context.context_window_size, 32768);
    assert!(paths.iter().any(|p| p == "lmStudio.models"));
    assert_eq!(got.lm_studio.api_key, c.lm_studio.api_key);
    let h = seen.lock().unwrap().clone();
    assert!(
        h.iter()
            .any(|(k, v)| k == "authorization" && v.starts_with("Bearer abk_"))
    );
    // a config that has its model, or is not router mode, is left alone
    assert!(resolve_model(&got, &probe_client()).await.is_none());
    let mut server = c.clone();
    server.lm_studio.connection = None;
    assert!(resolve_model(&server, &probe_client()).await.is_none());
}

#[test]
fn a_plan_query_escapes_the_model_name() {
    assert_eq!(query_escape("inkling2-mini"), "inkling2-mini");
    assert_eq!(query_escape("Qwen4 35B/A3B&x"), "Qwen4%2035B%2FA3B%26x");
}

// ── LAYOUTS-V2.md 9.1: the Lead's model in Team mode ───────────────────────────────────────

fn with_aliases(pairs: &[(&str, &str, &str)], layout: Option<&str>) -> RouterModels {
    RouterModels {
        layout: layout.map(str::to_string),
        layout_aliases: pairs
            .iter()
            .map(|(a, t, _)| (a.to_string(), t.to_string()))
            .collect(),
        alias_sources: pairs
            .iter()
            .filter(|(_, _, s)| !s.is_empty())
            .map(|(a, _, s)| (a.to_string(), s.to_string()))
            .collect(),
        ..Default::default()
    }
}

#[test]
fn the_lead_model_says_where_it_comes_from() {
    let m = with_aliases(
        &[
            ("lead", "claude-opus", "default"),
            ("big", "swift", "layout"),
        ],
        Some("daily"),
    );
    let lead = LeadModel::of(&m, "lead").unwrap();
    assert_eq!(lead.model, "claude-opus");
    assert_eq!(
        lead.notice(),
        "Team mode: Lead runs on claude-opus (default)"
    );
    let big = LeadModel::of(&m, "BIG").unwrap();
    assert_eq!(
        big.notice(),
        "Team mode: Lead runs on swift (from layout daily)"
    );
    // a Lead edited to a model by name: that model
    assert_eq!(
        LeadModel::of(&m, "claude-sonnet").unwrap().notice(),
        "Team mode: Lead runs on claude-sonnet"
    );
    let fb = with_aliases(
        &[("lead", "swift", "fallback"), ("big", "swift", "layout")],
        None,
    );
    assert_eq!(
        LeadModel::of(&fb, "lead").unwrap().notice(),
        "Team mode: Lead runs on swift (fallback: big)"
    );
}

#[test]
fn lead_set_nowhere_falls_back_to_big_with_an_older_router() {
    // a router before 0.17.5: no sources, no `lead`
    let m = with_aliases(&[("big", "swift", "")], Some("daily"));
    assert_eq!(m.alias_target("lead"), Some("swift"));
    assert_eq!(
        m.alias_with_source("lead"),
        Some(("swift".into(), Some("fallback".into())))
    );
    assert_eq!(
        LeadModel::of(&m, "lead").unwrap().notice(),
        "Team mode: Lead runs on swift (fallback: big)"
    );
    // neither: nothing to move to
    let none = with_aliases(&[], None);
    assert_eq!(LeadModel::of(&none, "lead"), None);
    assert_eq!(none.alias_target("fast"), None);
}

// ── LAYOUTS-V2.md 9.1: `auto` aliases (0.17.7) ─────────────────────────────────────────────

#[test]
fn an_auto_alias_names_the_loaded_model_or_nothing() {
    let mut m = with_aliases(
        &[
            ("lead", "muse-glimmer", "auto"),
            ("big", "muse-glimmer", "auto"),
            ("image", "pic", "layout"),
        ],
        Some("daily"),
    );
    // nothing loaded for `fast`: listed as auto, with no model
    m.alias_sources.insert("fast".into(), "auto".into());
    m.auto_chat = Some("muse-glimmer".into());
    assert_eq!(m.alias_now("big"), AliasNow::Model("muse-glimmer".into()));
    assert_eq!(m.alias_now("FAST"), AliasNow::Unresolved);
    // `model: auto` (an agent's): the chat model loaded now
    assert_eq!(m.alias_now("auto"), AliasNow::Model("muse-glimmer".into()));
    assert_eq!(m.alias_now("qwen4-35b"), AliasNow::NotAlias);
    assert_eq!(
        LeadModel::of(&m, "lead").unwrap().notice(),
        "Team mode: Lead runs on muse-glimmer (auto: loaded now)"
    );
    assert_eq!(
        LeadModel::of(&m, "auto").unwrap().notice(),
        "Team mode: Lead runs on muse-glimmer (auto: loaded now)"
    );
    // no chat model loaded: `auto` and the auto aliases name nothing; the Lead stays put
    m.auto_chat = None;
    m.layout_aliases.retain(|a, _| a == "image");
    assert_eq!(m.alias_now("auto"), AliasNow::Unresolved);
    assert_eq!(m.alias_now("big"), AliasNow::Unresolved);
    assert_eq!(LeadModel::of(&m, "lead"), None);
    assert_eq!(LeadModel::of(&m, "big"), None);
    assert_eq!(LeadModel::of(&m, "auto"), None);
}

#[test]
fn an_older_router_leaves_auto_to_itself_and_unset_team_aliases_unresolved() {
    // before 0.17.7: no sources for an unset alias, no autoChat
    let m = with_aliases(&[("big", "swift", "")], None);
    assert_eq!(m.alias_now("auto"), AliasNow::NotAlias);
    assert_eq!(m.alias_now("fast"), AliasNow::Unresolved);
    assert_eq!(m.alias_now("music"), AliasNow::Unresolved);
    assert_eq!(m.alias_now("big"), AliasNow::Model("swift".into()));
    assert_eq!(m.alias_now("coder"), AliasNow::NotAlias);
}
