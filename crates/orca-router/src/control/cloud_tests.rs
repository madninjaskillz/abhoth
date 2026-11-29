use super::*;
use crate::control::schema::{Price, SecretRef, UpstreamLimits};

fn def(kind: UpstreamKind, base: &str, key: Option<&str>, models: &[&str]) -> UpstreamDef {
    UpstreamDef {
        kind,
        base_url: base.into(),
        key: key.map(str::to_string),
        enabled: true,
        models: models.iter().map(|m| m.to_string()).collect(),
        ..UpstreamDef::default()
    }
}

fn local(name: &str) -> Deployment {
    Deployment {
        name: name.into(),
        cards: vec!["A".into()],
        served_id: name.into(),
        ..Deployment::default()
    }
}

#[test]
fn base_urls_become_the_root_the_gateway_adds_v1_to() {
    assert_eq!(
        root_of("https://api.openai.com/v1"),
        "https://api.openai.com"
    );
    assert_eq!(
        root_of("https://api.anthropic.com/v1/"),
        "https://api.anthropic.com"
    );
    assert_eq!(
        root_of("https://openrouter.ai/api/v1"),
        "https://openrouter.ai/api"
    );
    assert_eq!(
        root_of("https://api.anthropic.com"),
        "https://api.anthropic.com"
    );
}

#[test]
fn providers_become_cloud_cards_with_a_deployment_per_model() {
    let mut c = ControlConfig::default();
    c.secrets.insert(
        "openai-key".into(),
        SecretRef {
            file: Some("/run/secrets/openai".into()),
            env: None,
        },
    );
    c.secrets.insert(
        "anthropic-key".into(),
        SecretRef {
            file: None,
            env: Some("EXAMPLE_ANTHROPIC_KEY".into()),
        },
    );
    let mut oa = def(
        UpstreamKind::Openai,
        "https://api.openai.com/v1",
        Some("secret:openai-key"),
        &["gpt-example", "qwen-coder"],
    );
    oa.limits = UpstreamLimits {
        concurrency: Some(3),
        ..UpstreamLimits::default()
    };
    oa.prices.insert(
        "gpt-example".into(),
        Price {
            input: 2.0,
            output: 10.0,
            ..Price::default()
        },
    );
    c.upstreams.insert("openai".into(), oa);
    c.upstreams.insert(
        "anthropic".into(),
        def(
            UpstreamKind::Anthropic,
            "https://api.anthropic.com",
            Some("secret:anthropic-key"),
            &["claude-example"],
        ),
    );
    // not routed: off, no models, another kind
    let mut off = def(
        UpstreamKind::Openai,
        "https://example.invalid/v1",
        None,
        &["m"],
    );
    off.enabled = false;
    c.upstreams.insert("off".into(), off);
    c.upstreams.insert(
        "empty".into(),
        def(
            UpstreamKind::Openai,
            "https://example.invalid/v1",
            None,
            &[],
        ),
    );
    c.upstreams.insert(
        "litellm".into(),
        def(
            UpstreamKind::Router,
            "http://litellm.example:4000",
            None,
            &["m"],
        ),
    );

    let mut rc = RouterConfig::default();
    rc.deployments.push(local("qwen-coder"));
    expand(&c, &mut rc);
    expand(&c, &mut rc); // idempotent

    let oa = &rc.upstreams["cloud-openai"];
    assert!(oa.cloud && oa.online);
    assert_eq!(oa.url, "https://api.openai.com");
    assert_eq!(oa.engine, "cloud-openai");
    assert_eq!(oa.lanes, 3);
    assert_eq!(oa.key_file.as_deref(), Some("/run/secrets/openai"));
    let an = &rc.upstreams["cloud-anthropic"];
    assert_eq!(an.key_env.as_deref(), Some("EXAMPLE_ANTHROPIC_KEY"));
    assert_eq!(an.lanes, DEFAULT_LANES);
    assert!(!rc.upstreams.contains_key("cloud-off"));
    assert!(!rc.upstreams.contains_key("cloud-empty"));
    assert!(!rc.upstreams.contains_key("cloud-litellm"));

    let names: Vec<&str> = rc.deployments.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "qwen-coder",
            "gpt-example",
            "openai/qwen-coder",
            "claude-example"
        ],
        "a local model keeps its name; the cloud one is prefixed"
    );
    let gpt = &rc.deployments[1];
    assert_eq!(gpt.cards, ["cloud-openai"]);
    assert_eq!(gpt.served_id, "gpt-example");
    assert_eq!(gpt.model_info["cloud"], true);
    assert_eq!(gpt.model_info["provider"], "openai");
    assert!((gpt.model_info["input_cost_per_token"].as_f64().unwrap() - 2e-6).abs() < 1e-12);
    assert_eq!(rc.deployments[2].served_id, "qwen-coder");
    assert!(
        rc.on_demand
            .exclude_cards
            .contains(&"cloud-openai".to_string())
    );
    assert_eq!(
        rc.on_demand
            .exclude_cards
            .iter()
            .filter(|c| *c == "cloud-openai")
            .count(),
        1
    );
}

#[test]
fn a_real_card_with_the_name_is_left_alone() {
    let mut c = ControlConfig::default();
    c.upstreams.insert(
        "x".into(),
        def(
            UpstreamKind::Openai,
            "https://example.invalid/v1",
            None,
            &["m"],
        ),
    );
    let mut rc = RouterConfig::default();
    rc.upstreams.insert(
        "cloud-x".into(),
        Upstream {
            url: "http://gpu-host:8080".into(),
            engine: "ninfer".into(),
            served_id: "m".into(),
            lanes: 1,
            key_file: None,
            online: true,
            catalog_model: None,
            held: false,
            cloud: false,
            key_env: None,
        },
    );
    expand(&c, &mut rc);
    assert!(!rc.upstreams["cloud-x"].cloud);
    assert!(rc.deployments.is_empty());
}

#[test]
fn ids_and_the_admin_view_never_show_a_key() {
    assert!(valid_id("openai") && valid_id("my-provider_2"));
    assert!(!valid_id("") && !valid_id("Bad!") && !valid_id("../x") && !valid_id(&"x".repeat(33)));
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("k");
    std::fs::write(&f, "placeholder-key-value\n").unwrap();
    let mut c = ControlConfig::default();
    c.secrets.insert(
        "k".into(),
        SecretRef {
            file: Some(f.to_string_lossy().to_string()),
            env: None,
        },
    );
    c.upstreams.insert(
        "ex".into(),
        def(
            UpstreamKind::Openai,
            "https://api.example.invalid/v1",
            Some("secret:k"),
            &["m"],
        ),
    );
    c.upstreams.insert(
        "nokey".into(),
        def(
            UpstreamKind::Anthropic,
            "https://api.example.invalid",
            None,
            &[],
        ),
    );
    c.upstreams.insert(
        "lite".into(),
        def(
            UpstreamKind::Router,
            "http://litellm.example:4000",
            None,
            &["m"],
        ),
    );
    let v = view(&c);
    let a = v.as_array().unwrap();
    assert_eq!(a.len(), 2, "routers are not Cloud providers");
    assert_eq!(a[0]["keySet"], true);
    assert_eq!(a[0]["routed"], true);
    assert_eq!(a[1]["keySet"], false);
    assert_eq!(a[1]["routed"], false, "no models: not routed");
    assert!(!v.to_string().contains("placeholder-key"));
}
