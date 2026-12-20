use super::*;

fn ep(kind: &str, url: &str) -> Endpoint {
    Endpoint {
        kind: kind.into(),
        url: url.into(),
        ..Default::default()
    }
}

/// This machine's inventory (as a new machine writes it: one GPU and the CPU) with an LLM
/// engine serving one model and an image engine.
fn inventory() -> ControlConfig {
    let d = tempfile::tempdir().unwrap();
    let p = crate::machine::Paths::of(d.path());
    let gpu = orca_bridge::detect::Gpu {
        index: 0,
        uuid: "GPU-abc".into(),
        name: "RTX 4090".into(),
        vram_gib: 24.0,
    };
    let cpu = orca_bridge::detect::Cpu {
        cores: 8,
        ram_gib: 31.9,
        simd: vec![],
    };
    let text = crate::machine::render_main(&p, "pc1", &[gpu], &cpu, &d.path().join("models"), None)
        + r#"
[engines.ninfer]
driver = "external"
port = { GPU0 = 8094 }

[engines.comfyui]
driver = "external"
port = { GPU0 = 8188 }

[models.qwen3-8b]
title = "Qwen3 8B"
[models.qwen3-8b.artifacts.ninfer]
file = "qwen3-8b.gguf"

[models.flux]
kind = "image"
[models.flux.artifacts.comfyui]
file = "flux.safetensors"
"#;
    let f = d.path().join("router.toml");
    std::fs::write(&f, &text).unwrap();
    orca_router::control::load::load(&f)
        .map(|l| l.config)
        .unwrap_or_else(|i| {
            panic!(
                "{i:?}
{text}"
            )
        })
}

#[test]
fn ids_are_checked_and_made_from_titles() {
    assert!(valid_id("lm-studio"));
    assert!(valid_id("a1_b"));
    assert!(!valid_id(""));
    assert!(!valid_id("-x"));
    assert!(!valid_id("LM"));
    assert!(!valid_id(&"x".repeat(41)));
    let taken: BTreeSet<String> = ["lm-studio".to_string()].into();
    assert_eq!(id_from("LM Studio", &taken), "lm-studio-2");
    assert_eq!(id_from("  ComfyUI (NAS)! ", &taken), "comfyui-nas");
    assert_eq!(id_from("!!!", &taken), "engine");
}

#[test]
fn an_endpoint_is_cleaned_and_gets_the_kinds_default_api() {
    let mut e = ep("LLM", " http://127.0.0.1:1234/v1/ ");
    e.models = vec![" a ".into(), "".into(), "a".into(), "b".into()];
    e.timeout_seconds = Some(0);
    let e = check("lm-studio", &e, &BTreeSet::new()).unwrap();
    assert_eq!(e.kind, "llm");
    assert_eq!(e.api, "openai");
    assert_eq!(e.group, "unmanaged");
    assert_eq!(e.title, "lm-studio");
    assert_eq!(e.url, "http://127.0.0.1:1234/v1");
    assert_eq!(e.models, vec!["a", "b"]);
    assert_eq!(e.timeout_seconds, None);
}

#[test]
fn a_retired_uncensored_model_key_still_loads_and_is_dropped() {
    let eps: Endpoints = serde_json::from_str(
        r#"{"endpoints": {"img": {"kind": "image", "url": "http://h:1/v1",
            "models": ["qwen-image"], "uncensoredModel": "qwen-image-uncensored"}}}"#,
    )
    .unwrap();
    assert_eq!(eps.endpoints["img"].models, ["qwen-image"]);
    assert!(!serde_json::to_string(&eps).unwrap().contains("uncensored"));
}

#[test]
fn bad_endpoints_are_refused_with_a_reason() {
    let none = BTreeSet::new();
    let err =
        |id: &str, e: Endpoint, managed: &BTreeSet<String>| check(id, &e, managed).unwrap_err();
    assert!(err("x", ep("speech", "http://h"), &none).contains("Pick a kind"));
    assert!(err("x", ep("llm", "ftp://h"), &none).contains("http://"));
    assert!(err("x", ep("llm", "http://"), &none).contains("http://"));
    let mut e = ep("image", "http://h:8188");
    e.api = "anthropic".into();
    assert!(err("x", e, &none).contains("openai-images or comfyui"));
    let mut e = ep("llm", "http://h");
    e.group = "elsewhere".into();
    assert!(err("x", e, &none).contains("Unknown group"));
    let managed: BTreeSet<String> = ["ninfer".to_string()].into();
    assert!(err("ninfer", ep("llm", "http://h"), &managed).contains("managed engine"));
    assert!(err("Bad Id", ep("llm", "http://h"), &none).contains("a-z"));
}

#[test]
fn ollama_is_kept_by_its_root_and_spoken_to_at_v1() {
    let mut e = ep("llm", "http://127.0.0.1:11434/v1/");
    e.api = "ollama".into();
    let e = check("ollama", &e, &BTreeSet::new()).unwrap();
    assert_eq!(e.url, "http://127.0.0.1:11434");
    assert_eq!(openai_base(&e), "http://127.0.0.1:11434/v1");
    let o = check("o", &ep("llm", "http://h/v1"), &BTreeSet::new()).unwrap();
    assert_eq!(openai_base(&o), "http://h/v1");
}

#[test]
fn wyoming_endpoints_may_use_tcp_and_others_may_not() {
    let mut e = ep("stt", "tcp://nas:10300");
    e.api = "wyoming".into();
    assert!(check("whisper", &e, &BTreeSet::new()).is_ok());
    assert!(check("whisper", &ep("stt", "tcp://nas:10300"), &BTreeSet::new()).is_err());
}

#[test]
fn a_model_name_served_twice_is_a_clash() {
    let c = inventory();
    let mut eps = Endpoints::default();
    let mut a = ep("llm", "http://a/v1");
    a.models = vec!["qwen3-8b".into(), "solo".into()];
    eps.endpoints.insert("a".into(), a);
    let mut b = ep("llm", "http://b/v1");
    b.models = vec!["solo".into()];
    eps.endpoints.insert("b".into(), b);
    let x = clashes(&c, &eps);
    assert_eq!(x.len(), 2, "{x:?}");
    assert!(x[0].contains("`qwen3-8b` is served by this machine's models and `a`"));
    assert!(x[1].contains("`solo` is served by `a` and `b`"));
}

#[test]
fn managed_engines_list_their_kinds_cards_and_models() {
    let c = inventory();
    let k = managed_kinds(&c);
    assert_eq!(k["ninfer"], BTreeSet::from(["llm".to_string()]));
    assert_eq!(k["comfyui"], BTreeSet::from(["image".to_string()]));
    assert_eq!(managed_models(&c, "ninfer"), vec!["qwen3-8b"]);
    assert_eq!(managed_models(&c, "comfyui"), vec!["flux"]);
}

#[test]
fn keys_are_stored_apart_and_never_in_the_view() {
    let d = tempfile::tempdir().unwrap();
    let mut e = check(
        "cloud-a",
        &ep("llm", "https://api.example.com/v1"),
        &BTreeSet::new(),
    )
    .unwrap();
    e.key = store_key(d.path(), "cloud-a", Some(" placeholder-key ")).unwrap();
    assert_eq!(e.key.as_deref(), Some("secret:cloud-a"));
    assert_eq!(read_key(d.path(), &e).as_deref(), Some("placeholder-key"));
    let mut eps = Endpoints::default();
    eps.endpoints.insert("cloud-a".into(), e.clone());
    let v = view(
        None,
        &eps,
        d.path(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &Tools::default(),
        &BTreeMap::new(),
    );
    let text = v.to_string();
    assert!(!text.contains("placeholder-key"), "{text}");
    assert!(!text.contains("secret:"), "{text}");
    assert_eq!(v["endpoints"][0]["keySet"], json!(true));
    assert_eq!(v["endpoints"][0]["shared"], json!(false));
    assert_eq!(store_key(d.path(), "cloud-a", None).unwrap(), None);
    assert_eq!(read_key(d.path(), &e), None);
}

#[test]
fn the_view_shows_managed_engines_with_state_sharing_and_tools() {
    let d = tempfile::tempdir().unwrap();
    let c = inventory();
    let tools = Tools {
        exposed: [("comfyui".to_string(), true)].into(),
        defaults: [("image".to_string(), "comfyui".to_string())].into(),
    };
    let states: BTreeMap<String, Vec<Value>> = [(
        "ninfer".to_string(),
        vec![json!({"card": "GPU0", "state": "running"})],
    )]
    .into();
    let v = view(
        Some(&c),
        &Endpoints::default(),
        d.path(),
        &BTreeMap::new(),
        &[("ninfer".to_string(), true)].into(),
        &tools,
        &states,
    );
    let m = v["managed"].as_array().unwrap();
    let ninfer = m.iter().find(|e| e["id"] == "ninfer").unwrap();
    assert_eq!(ninfer["shared"], json!(true));
    assert_eq!(ninfer["cards"], json!(["GPU0"]));
    assert_eq!(ninfer["states"][0]["state"], json!("running"));
    let comfy = m.iter().find(|e| e["id"] == "comfyui").unwrap();
    assert_eq!(comfy["tool"], json!(true));
    assert_eq!(v["defaults"]["image"], json!("comfyui"));
    assert_eq!(v["tools"]["image"], json!("generate_image"));
    assert_eq!(v["tools"]["tts"], json!("speak"));
    assert!(v["tools"].get("llm").is_none());
}

#[test]
fn a_kinds_default_tool_engine_follows_what_is_exposed() {
    let kinds: BTreeMap<String, BTreeSet<String>> = [
        ("comfy".to_string(), BTreeSet::from(["image".to_string()])),
        ("dalle".to_string(), BTreeSet::from(["image".to_string()])),
        ("kokoro".to_string(), BTreeSet::from(["tts".to_string()])),
    ]
    .into();
    let mut t = Tools::default();
    t.exposed.insert("dalle".into(), true);
    t.exposed.insert("gone".into(), true);
    settle_defaults(&mut t, &kinds);
    assert_eq!(t.defaults.get("image").map(String::as_str), Some("dalle"));
    assert!(!t.exposed.contains_key("gone"));
    assert!(!t.defaults.contains_key("tts"));
    // a chosen default that is exposed stays
    t.exposed.insert("comfy".into(), true);
    t.defaults.insert("image".into(), "comfy".into());
    settle_defaults(&mut t, &kinds);
    assert_eq!(t.defaults["image"], "comfy");
    // not exposed any more: the next exposed one
    t.exposed.insert("comfy".into(), false);
    settle_defaults(&mut t, &kinds);
    assert_eq!(t.defaults["image"], "dalle");
    // nothing exposed: no default
    t.exposed.insert("dalle".into(), false);
    settle_defaults(&mut t, &kinds);
    assert!(!t.defaults.contains_key("image"));
}

#[test]
fn the_files_load_when_missing_and_old_share_files_still_parse() {
    let d = tempfile::tempdir().unwrap();
    assert_eq!(
        Endpoints::load(&d.path().join("endpoints.json")).unwrap(),
        Endpoints::default()
    );
    assert_eq!(Tools::load(&d.path().join("tools.json")), Tools::default());
    let bad = d.path().join("bad.json");
    std::fs::write(&bad, "{not json").unwrap();
    assert!(Endpoints::load(&bad).is_err());
    // share.json written by 0.16.36 (no `endpoints`)
    let s: crate::machine::Share =
        serde_json::from_str(r#"{"engines":{"ninfer":true},"models":{}}"#).unwrap();
    assert!(s.endpoints.is_empty());
    assert!(s.engine("ninfer"));
    // and a share.json without endpoints is written as before
    assert!(!serde_json::to_string(&s).unwrap().contains("endpoints"));
}

#[tokio::test]
async fn check_lists_an_llm_servers_models_and_reports_a_dead_one() {
    use axum::routing::get;
    let app = axum::Router::new().route(
        "/v1/models",
        get(|h: axum::http::HeaderMap| async move {
            let auth = h
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            axum::Json(json!({"data": [{"id": "m1"}, {"id": auth}]}))
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let http = reqwest::Client::new();
    let e = check(
        "x",
        &ep("llm", &format!("http://{addr}/v1")),
        &BTreeSet::new(),
    )
    .unwrap();
    let v = probe(&http, &e, Some("k1")).await;
    assert_eq!(v["ok"], json!(true), "{v}");
    assert_eq!(v["models"], json!(["m1", "Bearer k1"]));
    // nothing listening
    let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead.local_addr().unwrap();
    drop(dead);
    let e = check(
        "y",
        &ep("llm", &format!("http://{dead_addr}/v1")),
        &BTreeSet::new(),
    )
    .unwrap();
    let v = probe(&http, &e, None).await;
    assert_eq!(v["ok"], json!(false), "{v}");
    assert!(v["error"].as_str().is_some_and(|s| !s.is_empty()));
}

// ── Detect and the LLM server setting ──────────────────────────────────────────────────────

async fn serve(app: axum::Router) -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    port
}

fn leak_probe(
    port: u16,
    title: &'static str,
    kind: &'static str,
    api: &'static str,
    path: Option<&'static str>,
    base: &'static str,
    needs: Option<&'static str>,
) -> Probe {
    Probe {
        port,
        title,
        kind,
        api,
        path,
        base,
        needs,
    }
}

#[tokio::test]
async fn detect_finds_what_answers_and_only_with_read_only_gets() {
    use axum::routing::get;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let posts = std::sync::Arc::new(AtomicUsize::new(0));
    let p2 = posts.clone();
    // an LM Studio stand-in: GET /v1/models; anything else is counted
    let lm = serve(
        axum::Router::new()
            .route(
                "/v1/models",
                get(|| async { axum::Json(json!({"data": [{"id": "qwen"}]})) }),
            )
            .fallback(move || {
                p2.fetch_add(1, Ordering::SeqCst);
                async { axum::http::StatusCode::NOT_FOUND }
            }),
    )
    .await;
    // a ComfyUI stand-in on a shared port, answering /system_stats
    let comfy = serve(axum::Router::new().route(
        "/system_stats",
        get(|| async { axum::Json(json!({"system": {}})) }),
    ))
    .await;
    // something else on a port that answers JSON without the key a probe needs
    let other = serve(axum::Router::new().route(
        "/v1/models",
        get(|| async { axum::Json(json!({"hello": 1})) }),
    ))
    .await;
    // a Wyoming stand-in: anything that accepts a TCP connection
    let wy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let wy_port = wy.local_addr().unwrap().port();
    tokio::spawn(async move { while let Ok((_s, _)) = wy.accept().await {} });
    // nothing on this one
    let dead = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };

    let probes = vec![
        leak_probe(
            lm,
            "LM Studio",
            "llm",
            "openai",
            Some("/v1/models"),
            "/v1",
            Some("data"),
        ),
        leak_probe(
            comfy,
            "ComfyUI Desktop",
            "image",
            "comfyui",
            Some("/system_stats"),
            "",
            Some("system"),
        ),
        leak_probe(
            comfy,
            "OpenAI-compatible server",
            "llm",
            "openai",
            Some("/v1/models"),
            "/v1",
            Some("data"),
        ),
        leak_probe(
            other,
            "Jan",
            "llm",
            "openai",
            Some("/v1/models"),
            "/v1",
            Some("data"),
        ),
        leak_probe(
            wy_port,
            "Whisper (Wyoming)",
            "stt",
            "wyoming",
            None,
            "",
            None,
        ),
        leak_probe(
            dead,
            "Ollama",
            "llm",
            "ollama",
            Some("/api/tags"),
            "",
            Some("models"),
        ),
    ];
    let http = reqwest::Client::new();
    let taken: BTreeSet<String> = ["lm-studio".to_string()].into();
    let found = detect_on(&http, "127.0.0.1", &probes, &BTreeSet::new(), &taken).await;
    let got: Vec<(&str, &str, &str)> = found
        .iter()
        .map(|f| {
            (
                f.endpoint.title.as_str(),
                f.endpoint.url.as_str(),
                f.id.as_str(),
            )
        })
        .collect();
    assert_eq!(got.len(), 3, "{got:?}");
    assert_eq!(
        got[0],
        (
            "LM Studio",
            format!("http://127.0.0.1:{lm}/v1").as_str(),
            "lm-studio-2"
        )
    );
    assert_eq!(found[0].seen_models, vec!["qwen"]);
    assert_eq!(
        (got[1].0, found[1].endpoint.kind.as_str()),
        ("ComfyUI Desktop", "image")
    );
    assert_eq!(
        got[2],
        (
            "Whisper (Wyoming)",
            format!("tcp://127.0.0.1:{wy_port}").as_str(),
            "whisper-wyoming"
        )
    );
    // every found one is a valid endpoint as it is
    for f in &found {
        check(&f.id, &f.endpoint, &BTreeSet::new()).unwrap();
    }
    // only the probe's own GET reached the server
    assert_eq!(posts.load(Ordering::SeqCst), 0);
    // ports already in use by managed engines or endpoints are not probed
    let skip: BTreeSet<u16> = [lm, comfy, wy_port].into();
    assert!(
        detect_on(&http, "127.0.0.1", &probes, &skip, &taken)
            .await
            .is_empty()
    );
}

#[test]
fn the_built_in_probes_are_loopback_friendly_and_valid() {
    let mut seen = BTreeSet::new();
    for p in PROBES {
        let scheme = if p.path.is_none() { "tcp" } else { "http" };
        let e = Endpoint {
            kind: p.kind.into(),
            api: p.api.into(),
            url: format!("{scheme}://127.0.0.1:{}{}", p.port, p.base),
            ..Default::default()
        };
        check("x", &e, &BTreeSet::new()).unwrap_or_else(|err| panic!("{}: {err}", p.title));
        seen.insert(p.port);
    }
    for port in [1234, 11434, 8080, 8188, 8000, 5001, 10300] {
        assert!(seen.contains(&port), "{port}");
    }
}

#[test]
fn the_llm_server_setting_becomes_an_engine() {
    // server mode, LM Studio on this PC with no real key
    let (e, key) = llm_setting(&json!({"lmStudio": {"baseUrl": "http://localhost:1234/v1", "apiKey": "lm-studio", "models": []}})).unwrap();
    assert_eq!(
        (
            e.group.as_str(),
            e.kind.as_str(),
            e.api.as_str(),
            e.title.as_str()
        ),
        ("unmanaged", "llm", "openai", "LLM server")
    );
    assert!(key.is_none());
    // a LAN server with a key and models
    let (e, key) = llm_setting(&json!({"lmStudio": {"baseUrl": "http://gpu-host:8000/v1", "apiKey": "placeholder-key", "models": ["a", "b"]}})).unwrap();
    assert_eq!(
        (e.group.as_str(), e.models.len(), key.as_deref()),
        ("unmanaged", 2, Some("placeholder-key"))
    );
    // Anthropic: Cloud
    let (e, _) = llm_setting(&json!({"lmStudio": {"baseUrl": "https://api.anthropic.com/v1", "apiKey": "placeholder-key"}})).unwrap();
    assert_eq!(
        (e.group.as_str(), e.api.as_str(), e.title.as_str()),
        ("cloud", "anthropic", "Anthropic")
    );
    // router mode: the server saved before the switch
    let (e, _) = llm_setting(&json!({"lmStudio": {"connection": "router", "baseUrl": "http://router.example:8010", "serverMode": {"baseUrl": "http://127.0.0.1:8080/v1", "apiKey": "", "models": []}}})).unwrap();
    assert_eq!(e.url, "http://127.0.0.1:8080/v1");
    // never set, or router mode with nothing saved: nothing
    assert!(llm_setting(&json!({})).is_none());
    assert!(
        llm_setting(
            &json!({"lmStudio": {"connection": "router", "baseUrl": "http://router.example:8010"}})
        )
        .is_none()
    );
    assert_eq!(loopback_port("http://127.0.0.1:1234/v1"), Some(1234));
    assert_eq!(loopback_port("tcp://localhost:10300"), Some(10300));
    assert_eq!(loopback_port("http://nas:8188"), None);
}

/// A config.json as a 0.16 desktop user has it (placeholder hosts and keys).
fn old_config() -> Value {
    json!({
        "lmStudio": {"baseUrl": "http://localhost:1234/v1", "apiKey": "lm-studio", "models": ["local-model"]},
        "providers": {
            "lmstudio": {"type": "openai-compat", "baseUrl": "http://localhost:1234/v1", "models": []},
            "OpenRouter": {"type": "openai-compat", "baseUrl": "https://openrouter.ai/api/v1/", "apiKey": "placeholder-or-key", "models": ["vendor/model-a"], "model": "vendor/model-b"},
            "Claude": {"type": "anthropic", "baseUrl": "https://api.anthropic.com", "apiKeyEnv": "EXAMPLE_KEY_ENV", "models": ["claude-example"]},
            "gpu box": {"type": "ollama", "baseUrl": "http://gpu-host.lan:11434", "models": []},
            "empty": {"type": "openai-compat", "baseUrl": ""}
        },
        "imageGen": {"enabled": true, "baseUrl": "http://image-host.lan:7860/v1", "apiKey": "none", "model": "image-model", "timeoutSeconds": 300}
    })
}

#[test]
fn old_settings_become_endpoints_once_and_keys_go_to_secrets() {
    let mut eps = Endpoints::default();
    let mut tools = Tools::default();
    let mut keys = BTreeMap::new();
    let added = migrate(&old_config(), &mut eps, &mut tools, |id, k| {
        let k = k?;
        keys.insert(id.to_string(), k.to_string());
        Some(format!("secret:{id}"))
    });
    assert_eq!(
        added,
        [
            "llm-server",
            "openrouter",
            "claude",
            "gpu-box",
            "image-server"
        ]
    );
    assert_eq!(eps.migrated, MIGRATIONS);
    let e = |id: &str| eps.endpoints.get(id).unwrap();
    assert_eq!(e("llm-server").group, "unmanaged");
    assert_eq!(e("llm-server").key, None, "lm-studio is no key");
    let or = e("openrouter");
    assert_eq!(
        (or.group.as_str(), or.api.as_str(), or.url.as_str()),
        ("cloud", "openai", "https://openrouter.ai/api/v1")
    );
    assert_eq!(or.models, ["vendor/model-b", "vendor/model-a"]);
    assert_eq!(or.key.as_deref(), Some("secret:openrouter"));
    assert_eq!(keys["openrouter"], "placeholder-or-key");
    assert_eq!(e("claude").api, "anthropic");
    assert_eq!(
        e("claude").key,
        None,
        "a key in the environment stays there"
    );
    assert_eq!(
        (e("gpu-box").group.as_str(), e("gpu-box").api.as_str()),
        ("unmanaged", "ollama")
    );
    let img = e("image-server");
    assert_eq!(
        (img.kind.as_str(), img.api.as_str(), img.timeout_seconds),
        ("image", "openai-images", Some(300))
    );
    assert_eq!(img.models, ["image-model"]);
    assert_eq!(img.key, None, "\"none\" is no key");
    assert_eq!(tools.exposed.get("image-server"), Some(&true));
    assert_eq!(
        tools.defaults.get("image").map(String::as_str),
        Some("image-server")
    );
    assert!(
        !serde_json::to_string(&eps)
            .unwrap()
            .contains("placeholder-or-key")
    );

    // a second run adds nothing, even after the user removed an engine
    eps.endpoints.remove("openrouter");
    assert!(migrate(&old_config(), &mut eps, &mut tools, |_, _| None).is_empty());
    assert!(!eps.endpoints.contains_key("openrouter"));
}

#[test]
fn a_folder_from_before_runs_only_the_new_steps_and_a_default_image_server_is_skipped() {
    // 0.16.38 wrote endpoints.json with the LLM server and no `migrated` list
    let old: Endpoints = serde_json::from_str(r#"{"endpoints": {"llm-server": {"title": "LLM server", "group": "unmanaged", "kind": "llm", "url": "http://localhost:1234/v1", "api": "openai", "models": []}}}"#).unwrap();
    let mut eps = old.clone();
    eps.migrated.push("llm-server".into());
    let mut cfg = old_config();
    cfg["imageGen"] = json!({"enabled": false, "baseUrl": "http://localhost:7860/v1"});
    let mut tools = Tools::default();
    let added = migrate(&cfg, &mut eps, &mut tools, |_, _| None);
    assert_eq!(added, ["openrouter", "claude", "gpu-box"]);
    assert_eq!(
        tools,
        Tools::default(),
        "an image server never set up is not an engine"
    );
    // an older version still reads the file
    let back: Value = serde_json::to_value(&eps).unwrap();
    assert_eq!(back["migrated"], json!(MIGRATIONS));
    // a provider at the LLM server's URL is not added twice
    let mut eps2 = old;
    eps2.migrated.push("llm-server".into());
    let mut c2 = json!({"providers": {"same": {"type": "openai-compat", "baseUrl": "http://localhost:1234/v1"}}});
    c2["imageGen"] = json!(null);
    assert!(migrate(&c2, &mut eps2, &mut Tools::default(), |_, _| None).is_empty());
}

/// The real-shaped 0.16 config.json through the migration, then edits on Local Engines: the
/// old keys follow (D156 section 3), so an older version reading config.json sees the change,
/// and a key is written only when typed.
#[test]
fn local_engines_edits_are_mirrored_into_the_old_config_keys() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("config.json"), old_config().to_string()).unwrap();
    let mut m = orca_core::config::ConfigManager::new(Some(d.path()));
    m.load().unwrap();
    let mut eps = Endpoints::default();
    let mut tools = Tools::default();
    migrate(&old_config(), &mut eps, &mut tools, |id, k| {
        k.map(|_| format!("secret:{id}"))
    });

    // the LLM server moves and gets a key
    let mut e = eps.endpoints["llm-server"].clone();
    e.url = "http://gpu-host.lan:8000/v1".into();
    e.models = vec!["model-b".into()];
    eps.endpoints.insert("llm-server".into(), e.clone());
    let key = KeyChange::Set("placeholder-new-key".into());
    assert!(write_back(
        &mut m.config,
        &eps,
        &tools,
        "llm-server",
        Some(&e),
        &key
    ));
    // the image engine gets a new URL, model and timeout
    let mut img = eps.endpoints["image-server"].clone();
    img.url = "http://image-host.lan:7861/v1/".into();
    img.models = vec!["image-model-2".into()];
    img.timeout_seconds = Some(120);
    eps.endpoints.insert("image-server".into(), img.clone());
    assert!(write_back(
        &mut m.config,
        &eps,
        &tools,
        "image-server",
        Some(&img),
        &KeyChange::Kept
    ));
    // an engine that is neither: nothing changes
    let or = eps.endpoints["openrouter"].clone();
    assert!(!write_back(
        &mut m.config,
        &eps,
        &tools,
        "openrouter",
        Some(&or),
        &KeyChange::Kept
    ));
    m.save().unwrap();

    // what an older version reads
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(d.path().join("config.json")).unwrap())
            .unwrap();
    assert_eq!(v["lmStudio"]["baseUrl"], "http://gpu-host.lan:8000/v1");
    assert_eq!(v["lmStudio"]["apiKey"], "placeholder-new-key");
    assert_eq!(v["lmStudio"]["models"], json!(["model-b"]));
    assert!(
        v["lmStudio"].get("connection").is_none_or(Value::is_null),
        "Local Engines is saved blank: {v}"
    );
    assert_eq!(v["imageGen"]["baseUrl"], "http://image-host.lan:7861/v1");
    assert_eq!(v["imageGen"]["model"], "image-model-2");
    assert_eq!(v["imageGen"]["timeoutSeconds"], 120);
    assert_eq!(v["imageGen"]["apiKey"], "none", "kept");
    assert_eq!(v["imageGen"]["enabled"], true);
    // the rest is untouched
    assert_eq!(v["providers"]["OpenRouter"]["apiKey"], "placeholder-or-key");

    // Expose as tool off: imageGen follows; the engine removed: off too
    tools.exposed.insert("image-server".into(), false);
    assert!(write_back_tools(&mut m.config, &eps, &tools));
    assert!(!m.config.image_gen.enabled);
    m.config.image_gen.enabled = true;
    eps.endpoints.remove("image-server");
    assert!(write_back(
        &mut m.config,
        &eps,
        &tools,
        "image-server",
        None,
        &KeyChange::Kept
    ));
    assert!(!m.config.image_gen.enabled);

    // in router mode the LLM server is the one kept for switching back
    m.config.lm_studio.connection = Some("router".into());
    m.config.lm_studio.base_url = "http://router.example:8010/v1".into();
    let mut e2 = e.clone();
    e2.url = "http://gpu-host.lan:9000/v1".into();
    eps.endpoints.insert("llm-server".into(), e2.clone());
    assert!(write_back(
        &mut m.config,
        &eps,
        &tools,
        "llm-server",
        Some(&e2),
        &KeyChange::Removed
    ));
    assert_eq!(m.config.lm_studio.base_url, "http://router.example:8010/v1");
    let s = m.config.lm_studio.server_mode.as_ref().unwrap();
    assert_eq!(
        (s.base_url.as_str(), s.api_key.as_str()),
        ("http://gpu-host.lan:9000/v1", "")
    );
}

// ── Detect by process (engines on a port their app picked) ──────────────────────────────────

fn listener(port: u16, name: &str, cmdline: &str) -> crate::listeners::Listener {
    crate::listeners::Listener {
        port,
        // never this process (Detect skips its own ports)
        pid: std::process::id() + 1,
        name: name.into(),
        cmdline: cmdline.into(),
    }
}

#[tokio::test]
async fn detect_by_process_finds_engines_on_any_port_with_signature_gets() {
    use axum::routing::get;
    use std::sync::atomic::{AtomicUsize, Ordering};
    // a Comfy Desktop backend on a random port
    let comfy = serve(axum::Router::new().route(
        "/system_stats",
        get(|| async { axum::Json(json!({"system": {"os": "nt"}, "devices": []})) }),
    ))
    .await;
    // an Ollama on a random port (it answers /v1/models too: its own signature wins)
    let ollama = serve(
        axum::Router::new()
            .route(
                "/api/tags",
                get(|| async { axum::Json(json!({"models": [{"name": "qwen3:8b"}]})) }),
            )
            .route(
                "/v1/models",
                get(|| async { axum::Json(json!({"data": []})) }),
            ),
    )
    .await;
    // a python web app that is no engine: every GET is counted, none answers
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let h2 = hits.clone();
    let plain = serve(axum::Router::new().fallback(move |m: axum::http::Method| {
        assert_eq!(m, axum::http::Method::GET, "Detect only GETs");
        h2.fetch_add(1, Ordering::SeqCst);
        async { axum::http::StatusCode::NOT_FOUND }
    }))
    .await;
    // a system service on a port: never probed
    let sys_hits = std::sync::Arc::new(AtomicUsize::new(0));
    let s2 = sys_hits.clone();
    let system = serve(axum::Router::new().fallback(move || {
        s2.fetch_add(1, Ordering::SeqCst);
        async { axum::http::StatusCode::NOT_FOUND }
    }))
    .await;
    let ls = vec![
        listener(
            comfy,
            "python.exe",
            r"C:\Apps\Comfy Desktop\ComfyUI\.venv\python.exe main.py --port 7791",
        ),
        listener(ollama, "ollama.exe", "ollama serve"),
        listener(plain, "python3.12.exe", "python tools/site.py"),
        listener(system, "svchost.exe", ""),
        listener(80, "httpd.exe", ""),
    ];
    let http = reqwest::Client::new();
    let found = detect_listeners(&http, "127.0.0.1", &ls, &BTreeSet::new(), &BTreeSet::new()).await;
    let by_port = |p: u16| {
        found
            .iter()
            .find(|f| loopback_port(&f.endpoint.url) == Some(p))
    };
    let c = by_port(comfy).expect("the Comfy Desktop backend");
    assert_eq!(c.label, format!("ComfyUI (Comfy Desktop) on port {comfy}"));
    assert_eq!(c.endpoint.kind, "image");
    assert_eq!(c.endpoint.api, "comfyui");
    assert_eq!(c.endpoint.url, format!("http://127.0.0.1:{comfy}"));
    assert!(c.port_may_move);
    assert_eq!(c.process.as_deref(), Some("python.exe"));
    let fb = c.endpoint.find_by.clone().unwrap();
    assert_eq!(
        (fb.process.as_str(), fb.needle.as_deref(), fb.path.as_str()),
        ("python.exe", Some("comfy desktop"), "/system_stats")
    );
    let o = by_port(ollama).expect("Ollama");
    assert_eq!(o.endpoint.api, "ollama");
    assert_eq!(o.seen_models, vec!["qwen3:8b".to_string()]);
    assert_eq!(o.label, format!("Ollama on port {ollama}"));
    assert!(by_port(plain).is_none());
    assert_eq!(
        hits.load(Ordering::SeqCst),
        SIGNATURES.len(),
        "one GET per signature"
    );
    assert_eq!(
        sys_hits.load(Ordering::SeqCst),
        0,
        "system processes are not probed"
    );
    assert_eq!(found.len(), 2);
    // ports already known are skipped
    let skip = BTreeSet::from([comfy, ollama]);
    assert!(
        detect_listeners(&http, "127.0.0.1", &ls, &skip, &BTreeSet::new())
            .await
            .is_empty()
    );
    // the saved endpoint keeps how it was found
    let saved = check(&c.id, &c.endpoint, &BTreeSet::new()).unwrap();
    let back: Endpoint = serde_json::from_value(serde_json::to_value(&saved).unwrap()).unwrap();
    assert_eq!(back.find_by, Some(fb));
}

#[tokio::test]
async fn find_again_follows_the_process_to_its_new_port() {
    use axum::routing::get;
    let comfy = serve(axum::Router::new().route(
        "/system_stats",
        get(|| async { axum::Json(json!({"system": {}})) }),
    ))
    .await;
    let other = serve(axum::Router::new()).await;
    let old_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let e = Endpoint {
        title: "ComfyUI (Comfy Desktop)".into(),
        kind: "image".into(),
        api: "comfyui".into(),
        url: format!("http://127.0.0.1:{old_port}"),
        find_by: Some(FindBy {
            process: "python.exe".into(),
            needle: Some("comfy desktop".into()),
            path: "/system_stats".into(),
            needs: Some("system".into()),
        }),
        ..Default::default()
    };
    let http = reqwest::Client::new();
    let ls = vec![
        // the same runtime, another app: not it
        listener(other, "python.exe", "python other_app.py"),
        listener(comfy, "python.exe", r"C:\Comfy Desktop\ComfyUI\main.py"),
    ];
    assert_eq!(
        find_again(&http, "127.0.0.1", &e, &ls).await,
        Ok(Some(comfy))
    );
    assert_eq!(
        with_port(&e.url, comfy),
        format!("http://127.0.0.1:{comfy}")
    );
    assert_eq!(
        with_port("http://127.0.0.1:1234/v1", 4321),
        "http://127.0.0.1:4321/v1"
    );
    // where it was: no move
    let here = Endpoint {
        url: format!("http://127.0.0.1:{comfy}"),
        ..e.clone()
    };
    assert_eq!(find_again(&http, "127.0.0.1", &here, &ls).await, Ok(None));
    // not running: says so
    assert!(find_again(&http, "127.0.0.1", &e, &ls[..1]).await.is_err());
    // not found by Detect: nothing to follow
    let typed = Endpoint { find_by: None, ..e };
    assert!(find_again(&http, "127.0.0.1", &typed, &ls).await.is_err());
}

/// By hand: `cargo test -p orca-cli --lib detect_here -- --ignored --nocapture` lists what
/// Detect finds by process on this PC (read-only GETs to loopback).
#[tokio::test]
#[ignore]
async fn detect_here() {
    let ls = crate::listeners::listening();
    let found = detect_listeners(
        &reqwest::Client::new(),
        "127.0.0.1",
        &ls,
        &BTreeSet::new(),
        &BTreeSet::new(),
    )
    .await;
    println!("{} listening ports", ls.len());
    for f in found {
        println!("{} [{}]", f.label, f.process.unwrap_or_default());
    }
}
