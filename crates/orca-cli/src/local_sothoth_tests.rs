use super::*;

fn machine() -> ControlConfig {
    let text = r#"
        version = 1
        [servers.mypc]
        host = "127.0.0.1"
        [cards.GPU0]
        server = "mypc"
        gpu_uuid = "GPU-0"
        vram_gib = 24.0
        on_demand = true
        engines = { llm = ["llamacpp"], tts = ["kokoro"] }
        [engines.llamacpp]
        driver = "external"
        port = { GPU0 = 18080 }
        [engines.llamacpp.profiles.default]
        lanes = 4
        vram_gib = 8.0
        [engines.kokoro]
        driver = "external"
        media_api = "openai-speech"
        port = { GPU0 = 18880 }
        [models.qwen-small]
        kind = "llm"
        primary = "llamacpp"
        context = 32768
        size_gib = 5.0
        aliases = ["small"]
        artifacts.llamacpp = { file = "qwen-small-Q4_K_M.gguf" }
        "#;
    toml::from_str(text).unwrap()
}

fn endpoints() -> le::Endpoints {
    serde_json::from_value(json!({"endpoints": {
        "llm-server": {"title": "LLM server", "group": "unmanaged", "kind": "llm",
                       "url": "http://127.0.0.1:1234/v1", "api": "openai", "models": []},
        "lm-b": {"title": "B", "group": "unmanaged", "kind": "llm",
                 "url": "http://gpu-host.lan:1234/v1", "api": "openai", "models": ["m"]},
        "anthropic": {"title": "Anthropic", "group": "cloud", "kind": "llm",
                      "url": "https://api.anthropic.com/v1", "api": "anthropic",
                      "models": ["m", "claude-x"]},
        "comfy-nas": {"title": "ComfyUI on the NAS", "group": "unmanaged", "kind": "image",
                      "url": "http://nas:8188", "api": "comfyui", "models": []},
        "whisper": {"title": "Whisper", "group": "unmanaged", "kind": "stt",
                    "url": "tcp://127.0.0.1:10300", "api": "wyoming", "models": []},
        "cloud-images": {"title": "Images", "group": "cloud", "kind": "image",
                         "url": "https://images.example/v1", "api": "openai-images", "models": []},
    }}))
    .unwrap()
}

fn tools() -> le::Tools {
    serde_json::from_value(json!({
        "exposed": {"comfy-nas": true, "whisper": false, "cloud-images": true, "kokoro": true},
        "defaults": {"image": "comfy-nas", "tts": "kokoro"},
    }))
    .unwrap()
}

#[test]
fn the_gateway_pools_unmanaged_servers_keeps_cloud_apart_and_reaches_managed_engines() {
    let d = tempfile::tempdir().unwrap();
    let probed = BTreeMap::from([("llm-server".to_string(), vec!["local-a".to_string()])]);
    let b = build(&Inputs {
        machine: &machine(),
        endpoints: &endpoints(),
        tools: &tools(),
        dir: d.path(),
        own: &d.path().join("sothoth"),
        port: 4321,
        config_models: &["m".to_string()],
        probed: &probed,
    });
    let rc = &b.router;
    let dep = |name: &str| -> Vec<&Deployment> {
        rc.deployments.iter().filter(|x| x.name == name).collect()
    };
    // `m`: the Engine default server (config.json's model) and B in one pool: they fail over
    let m = dep("m");
    assert_eq!(m.len(), 1, "{:?}", rc.deployments);
    assert_eq!(m[0].cards, vec!["ep-llm-server", "ep-lm-b"]);
    assert_eq!(m[0].served_id, "m");
    // what the Engine default server listed when asked
    assert_eq!(dep("local-a")[0].cards, vec!["ep-llm-server"]);
    assert_eq!(rc.upstreams["ep-llm-server"].url, "http://127.0.0.1:1234");
    assert!(!rc.upstreams["ep-lm-b"].cloud);
    // Cloud: a model a local engine has is `<id>/<model>` (nobody pays by surprise)
    assert_eq!(dep("anthropic/m")[0].cards, vec!["cloud-anthropic"]);
    assert_eq!(dep("anthropic/m")[0].served_id, "m");
    assert_eq!(dep("claude-x")[0].cards, vec!["cloud-anthropic"]);
    assert!(rc.upstreams["cloud-anthropic"].cloud);
    assert_eq!(
        rc.upstreams["cloud-anthropic"].url,
        "https://api.anthropic.com"
    );
    // a managed LLM: placed by the router's inventory, reached over this PC's bridge
    let q = dep("qwen-small");
    assert!(!q.is_empty(), "{:?}", b.notes);
    assert_eq!(q[0].cards, vec!["pc-llamacpp-GPU0"]);
    assert_eq!(dep("small")[0].served_id, "qwen-small");
    assert_eq!(
        rc.upstreams["pc-llamacpp-GPU0"].url,
        "http://127.0.0.1:4321/abhoth-local/llamacpp/GPU0"
    );
    assert_eq!(q[0].model_info["max_input_tokens"], 32768);
    assert!(Snapshot::build(rc.clone(), None).is_ok());
    assert!(
        rc.settings
            .request_log
            .as_deref()
            .unwrap()
            .ends_with("sothoth/requests.jsonl")
    );

    // the media inventory: exposed unmanaged media engines that speak http:// or tcp://
    let inv = &b.inventory;
    assert_eq!(inv.servers["ep-comfy-nas"].host, "nas");
    assert_eq!(inv.servers["ep-comfy-nas"].exec, ExecKind::Ssh);
    assert_eq!(
        inv.cards["ep-comfy-nas"].engines.as_ref().unwrap()["image"],
        vec!["comfy-nas"]
    );
    assert_eq!(
        inv.engines["comfy-nas"].media_api,
        Some(schema::MediaApi::Comfyui)
    );
    assert_eq!(
        inv.engines["comfy-nas"].port.get("ep-comfy-nas"),
        Some(&8188)
    );
    assert!(!inv.servers.contains_key("ep-whisper"), "not exposed");
    assert!(
        !inv.servers.contains_key("ep-cloud-images"),
        "https: not routed"
    );
    assert!(
        b.notes.iter().any(|n| n.contains("cloud-images")),
        "{:?}",
        b.notes
    );
    // the machine's own engines stay (their API), with the ports left to the bridge
    assert_eq!(
        inv.engines["kokoro"].media_api,
        Some(schema::MediaApi::OpenaiSpeech)
    );
    assert_eq!(inv.engines["kokoro"].port, PerCard::Each(IndexMap::new()));
    assert!(
        inv.servers.get("mypc").is_none(),
        "the PC joins as a bridge"
    );
    assert!(!inv.control.enabled);
    // the router places media on it like any inventory
    let hub = orca_router::bridges::Hub::new(&d.path().join("hub"), Arc::new(inv.clone()));
    let c = hub.config();
    let want = orca_router::media::place::Want {
        kinds: &[ModelKind::Image],
        apis: &[schema::MediaApi::Comfyui],
        ..Default::default()
    };
    let t = orca_router::media::place::candidates(&c, &want, &|_| None);
    assert_eq!(t.len(), 1);
    assert_eq!((t[0].server.as_str(), t[0].port), ("ep-comfy-nas", 8188));
}

#[test]
fn a_cloud_key_is_its_secret_file_and_an_engine_default_server_without_models_waits() {
    let d = tempfile::tempdir().unwrap();
    let mut eps = endpoints();
    eps.endpoints.get_mut("anthropic").unwrap().key = Some("secret:anthropic".into());
    le::store_key(d.path(), "anthropic", Some("placeholder-not-a-key")).unwrap();
    let b = build(&Inputs {
        machine: &ControlConfig::default(),
        endpoints: &eps,
        tools: &le::Tools::default(),
        dir: d.path(),
        own: d.path(),
        port: 1,
        config_models: &[],
        probed: &BTreeMap::new(),
    });
    let kf = b.router.upstreams["cloud-anthropic"]
        .key_file
        .clone()
        .unwrap();
    assert!(kf.ends_with("secrets/anthropic"), "{kf}");
    // the key never appears in what is written for reading
    assert!(
        !serde_json::to_string(&b.router)
            .unwrap()
            .contains("placeholder-not-a-key")
    );
    assert!(!b.router.upstreams.contains_key("ep-llm-server"));
    assert!(
        b.notes
            .iter()
            .any(|n| n.starts_with("llm-server: Engine default"))
    );
    // no exposed media endpoint, no media servers
    assert!(b.inventory.servers.is_empty());
}

#[test]
fn preferences_name_the_engine_as_the_local_sothoth_knows_it() {
    let (c, eps, t) = (machine(), endpoints(), tools());
    assert_eq!(
        hint_for(Some(&c), &eps, &t, "image", None).as_deref(),
        Some("ep-comfy-nas/ep-comfy-nas/comfy-nas"),
        "the kind's default"
    );
    assert_eq!(
        hint_for(Some(&c), &eps, &t, "tts", None).as_deref(),
        Some("mypc//kokoro"),
        "a managed engine, on any card of this PC"
    );
    assert_eq!(
        hint_for(Some(&c), &eps, &t, "image", Some("whisper")).as_deref(),
        Some("ep-whisper/ep-whisper/whisper"),
        "the user's local:<id>"
    );
    assert_eq!(hint_for(Some(&c), &eps, &t, "music", None), None);
    assert_eq!(hint_for(Some(&c), &eps, &t, "tts", Some("gone")), None);
    // every hint parses as the router's
    for h in ["ep-comfy-nas/ep-comfy-nas/comfy-nas", "mypc//kokoro"] {
        assert!(orca_core::engine_prefs::valid_hint(h), "{h}");
    }
}

#[test]
fn the_pc_offers_its_llm_engines_and_the_media_engines_exposed_as_tools() {
    let c = machine();
    let mut t = tools();
    assert_eq!(
        offered(&c, &t),
        BTreeSet::from(["kokoro".to_string(), "llamacpp".to_string()])
    );
    t.exposed.insert("kokoro".into(), false);
    assert_eq!(offered(&c, &t), BTreeSet::from(["llamacpp".to_string()]));
}

#[tokio::test]
async fn it_takes_this_processs_key_only_and_serves_no_admin_pages() {
    let d = tempfile::tempdir().unwrap();
    let s = LocalSothoth::start(d.path()).await.unwrap();
    let e = s.embedded();
    let http = reqwest::Client::new();
    let get = |path: &str, key: Option<&str>| {
        let mut rb = http.get(format!("{}{path}", e.root()));
        if let Some(k) = key {
            rb = rb.bearer_auth(k);
        }
        rb.send()
    };
    assert_eq!(get("/v1/models", None).await.unwrap().status(), 401);
    assert_eq!(
        get("/v1/models", Some("abk_other")).await.unwrap().status(),
        401
    );
    assert_eq!(get("/v1/models", Some(&e.key)).await.unwrap().status(), 200);
    assert_eq!(get("/admin/", Some(&e.key)).await.unwrap().status(), 404);
    // x-api-key works too (Anthropic-style clients)
    let r = http
        .get(format!("{}/v1/models", e.root()))
        .header("x-api-key", &e.key)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(e.key.starts_with("abhoth-local-") && e.key.len() > 40);
    s.stop();
}
