use super::*;
use crate::control::load;

pub(crate) const SAMPLE: &str = include_str!("../../../tests/fixtures/control/sample.toml");

pub(crate) fn sample() -> ControlConfig {
    toml::from_str(SAMPLE).expect("sample parses")
}

fn errors(c: &ControlConfig) -> Vec<Issue> {
    validate(c)
        .into_iter()
        .filter(|i| i.level == Level::Error)
        .collect()
}

fn has(c: &ControlConfig, path: &str, needle: &str) -> bool {
    validate(c)
        .iter()
        .any(|i| i.path == path && i.message.contains(needle))
}

#[test]
fn sample_is_valid() {
    let e = errors(&sample());
    assert!(e.is_empty(), "{e:#?}");
}

#[test]
fn dangling_references() {
    let mut c = sample();
    c.cards.get_mut("A").unwrap().server = "nope".into();
    assert!(has(&c, "cards.A.server", "no server `nope`"));

    let mut c = sample();
    if let LayoutCard::Spec(s) = c
        .layouts
        .get_mut("dense-x2")
        .unwrap()
        .cards
        .get_mut("A")
        .unwrap()
    {
        s.profile = "9lane".into();
    }
    assert!(has(
        &c,
        "layouts.dense-x2.cards.A.profile",
        "no profile `9lane`"
    ));

    let mut c = sample();
    c.routes.get_mut("dense-27b").unwrap().targets[0] = Target {
        model: Some("ghost".into()),
        ..Default::default()
    };
    assert!(has(
        &c,
        "routes.dense-27b.targets.0.model",
        "no catalog model"
    ));

    let mut c = sample();
    c.engines.get_mut("ninfer").unwrap().key = Some("secret:missing".into());
    assert!(has(&c, "engines.ninfer.key", "not defined in [secrets]"));
}

#[test]
fn duplicate_uuid_and_bad_uuid() {
    let mut c = sample();
    c.cards.get_mut("B").unwrap().gpu_uuid = c.cards["A"].gpu_uuid.clone();
    assert!(has(&c, "cards.B.gpu_uuid", "same GPU as card `A`"));
    let mut c = sample();
    c.cards.get_mut("B").unwrap().gpu_uuid = "1".into();
    assert!(has(&c, "cards.B.gpu_uuid", "not a GPU UUID"));
}

#[test]
fn vram_over_budget_and_force() {
    let mut c = sample();
    c.models
        .get_mut("dense")
        .unwrap()
        .artifacts
        .get_mut("ninfer")
        .unwrap()
        .vram_gib = 25.0;
    // 25 + 7.5 > 32 - 1.5
    assert!(has(&c, "layouts.dense-x2.cards.A", "needs 32.5 GiB"));
    assert!(has(&c, "layouts.dense-x2.cards.B", "needs 32.5 GiB"));
    c.layouts.get_mut("dense-x2").unwrap().force = true;
    let v = validate(&c);
    let i = v
        .iter()
        .find(|i| i.path == "layouts.dense-x2.cards.A")
        .unwrap();
    assert_eq!(i.level, Level::Warning);
}

#[test]
fn on_demand_never_on_pool_or_card_routes() {
    let mut c = sample();
    let od = c.routes["small-model"].on_demand.clone();
    let r = c.routes.get_mut("dense-27b").unwrap();
    r.cold = Some(ColdPolicy::OnDemand);
    r.on_demand = od;
    assert!(has(
        &c,
        "routes.dense-27b.cold",
        "only allowed on routes whose targets are all catalog models"
    ));

    let mut c = sample();
    c.routes
        .get_mut("small-model")
        .unwrap()
        .on_demand
        .as_mut()
        .unwrap()
        .access = Some("anonymous".into());
    assert!(has(
        &c,
        "routes.small-model.on_demand.access",
        "anonymous callers never switch"
    ));

    let mut c = sample();
    c.routes
        .get_mut("small-model")
        .unwrap()
        .on_demand
        .as_mut()
        .unwrap()
        .cards = vec!["C".into()];
    assert!(has(
        &c,
        "routes.small-model.on_demand.cards",
        "managed with on_demand = true"
    ));
}

#[test]
fn same_as_cycles_and_route_case() {
    let mut c = sample();
    c.routes.insert(
        "x".into(),
        Route {
            same_as: Some("y".into()),
            ..Default::default()
        },
    );
    c.routes.insert(
        "y".into(),
        Route {
            same_as: Some("x".into()),
            ..Default::default()
        },
    );
    assert!(has(&c, "routes.x.same_as", "cycle"));
    let mut c = sample();
    c.routes.insert(
        "Dense-27B".into(),
        Route {
            same_as: Some("dense-27b".into()),
            ..Default::default()
        },
    );
    assert!(has(&c, "routes.Dense-27B", "case-insensitive"));
}

#[test]
fn inline_secrets_are_refused() {
    let mut c = sample();
    c.upstreams.insert(
        "cloud".into(),
        UpstreamDef {
            kind: UpstreamKind::Openai,
            base_url: "https://example.invalid/v1".into(),
            ..Default::default()
        },
    );
    c.upstreams
        .get_mut("cloud")
        .unwrap()
        .headers
        .insert("Authorization".into(), "Bearer abcdefghijklmnop".into());
    assert!(has(
        &c,
        "upstreams.cloud.headers.Authorization",
        "looks like a key"
    ));
    assert!(looks_like_secret("sk-ant-api03-abcdefghijklmnopqrstuvwxyz"));
    assert!(looks_like_secret("abk_0123456789abcdef"));
    assert!(!looks_like_secret("secret:engine_key"));
    assert!(!looks_like_secret(
        "GPU-aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"
    ));
    assert!(!looks_like_secret(
        "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA1"
    ));
    assert!(!looks_like_secret("/srv/ai/ninfer/builds/merged-20261123"));
}

#[test]
fn litellm_health_probe_refused_and_bridge_reserved() {
    let mut c = sample();
    c.upstreams.insert(
        "legacy".into(),
        UpstreamDef {
            kind: UpstreamKind::Router,
            base_url: "http://gpu-host:8010".into(),
            flavour: Some("litellm".into()),
            health_path: Some("/health".into()),
            ..Default::default()
        },
    );
    c.upstreams.insert(
        "br".into(),
        UpstreamDef {
            kind: UpstreamKind::Bridge,
            enabled: true,
            ..Default::default()
        },
    );
    assert!(has(
        &c,
        "upstreams.legacy.health_path",
        "never probe LiteLLM's /health"
    ));
    assert!(has(&c, "upstreams.br.enabled", "reserved"));
}

#[test]
fn fixed_options_and_bad_hooks() {
    let mut c = sample();
    c.engines
        .get_mut("ninfer")
        .unwrap()
        .profiles
        .get_mut("4lane")
        .unwrap()
        .options
        .insert("port".into(), 1.into());
    assert!(has(
        &c,
        "engines.ninfer.profiles.4lane.options.port",
        "fixed"
    ));
    let mut c = sample();
    c.engines
        .get_mut("strata")
        .unwrap()
        .before_start
        .push(Hook {
            builtin: Some("rm-rf".into()),
            ..Default::default()
        });
    assert!(has(
        &c,
        "engines.strata.before_start.2.builtin",
        "unknown builtin"
    ));
}

#[test]
fn guard_windows_and_trusted_warning() {
    let mut c = sample();
    c.guards.get_mut("quiet").unwrap().windows = vec!["6:45-7:30".into()];
    assert!(has(&c, "guards.quiet.windows", "HH:MM-HH:MM"));
    let mut c = sample();
    c.servers.get_mut("gpu").unwrap().hostctl = HostctlMode::Trusted;
    assert!(
        validate(&c)
            .iter()
            .any(|i| i.level == Level::Warning && i.message.contains("TRUSTED"))
    );
}

#[test]
fn issues_get_file_and_line() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("router.toml");
    std::fs::write(
        &p,
        SAMPLE.replace(
            "profile = \"2lane\", model = \"small\"",
            "profile = \"2lane\", model = \"smal\"",
        ),
    )
    .unwrap();
    let l = load::load(&p).unwrap();
    let issues = validate_loaded(&l);
    let i = issues
        .iter()
        .find(|i| i.path == "layouts.dense-a-small-b.cards.B.model")
        .expect("issue");
    let want = SAMPLE
        .lines()
        .position(|l| l.contains("model = \"small\" }"))
        .unwrap()
        + 1;
    assert_eq!(i.line, Some(want), "{i}");
    assert!(i.to_string().contains("router.toml"));
}

// ── D153: CPU cards, components ─────────────────────────────────────────────────────────────

const MEDIA: &str = r#"
[cards.CPU]
server = "gpu"
device = "cpu"
label = "EPYC"
cores = 48
ram_gib = 64.0
managed = false

[engines.comfyui]
driver = "template"
port = { C = 8188 }
templates = { start = "true", stop = "true", status = "true" }

[models.qwen-unet]
kind = "image"
role = "diffusion"
[models.qwen-unet.artifacts.comfyui]
file = "qwen-image-2.1-turbo-Q4_K_M.gguf"

[models.qwen-image]
kind = "image"
needs = ["qwen-unet"]
aliases = ["qwen"]
"#;

fn media(extra: &str) -> ControlConfig {
    toml::from_str(&format!("{SAMPLE}\n{MEDIA}\n{extra}")).expect("parses")
}

#[test]
fn cpu_cards_and_components_are_valid() {
    let c = media("");
    let e = errors(&c);
    assert!(e.is_empty(), "{e:#?}");
    assert!(c.cards["CPU"].is_cpu());
    assert_eq!(c.cards["CPU"].memory_gib(), Some(64.0));
    // a CPU card is never one of the cards a switch manages
    assert!(!c.managed_cards("gpu").contains(&"CPU"));
}

#[test]
fn cpu_card_rules() {
    let mut c = media("");
    {
        let cpu = c.cards.get_mut("CPU").unwrap();
        cpu.gpu_uuid = "GPU-aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".into();
        cpu.on_demand = true;
        cpu.ram_gib = None;
    }
    assert!(has(&c, "cards.CPU.gpu_uuid", "no GPU UUID"));
    assert!(has(&c, "cards.CPU.on_demand", "never part of a layout"));
    assert!(has(&c, "cards.CPU.ram_gib", "set the RAM"));
    let mut c = media("");
    c.cards.get_mut("A").unwrap().ram_gib = Some(8.0);
    assert!(has(&c, "cards.A.ram_gib", "for CPU cards"));
}

#[test]
fn roles_needs_and_aliases_are_checked() {
    use crate::control::schema::ModelKind;
    let mut c = media("");
    c.models.get_mut("qwen-unet").unwrap().role = Some("nope".into());
    assert!(has(&c, "models.qwen-unet.role", "not a component role"));
    let mut c = media("");
    c.models.get_mut("qwen-unet").unwrap().kind = Some(ModelKind::Llm);
    assert!(has(&c, "models.qwen-unet.role", "only image and video"));
    let mut c = media("");
    c.models.get_mut("qwen-image").unwrap().needs = vec!["ghost".into(), "qwen-image".into()];
    assert!(has(&c, "models.qwen-image.needs", "no model `ghost`"));
    assert!(has(&c, "models.qwen-image.needs", "not a component"));
    let mut c = media("");
    c.models.get_mut("qwen-unet").unwrap().aliases = vec!["qwen".into()];
    assert!(has(&c, "models.qwen-unet.aliases", "also an alias"));
    let mut c = media("");
    c.models.get_mut("qwen-image").unwrap().aliases = vec!["qwen-unet".into()];
    assert!(has(&c, "models.qwen-image.aliases", "already a model"));
    let mut c = media("");
    c.servers.get_mut("gpu").unwrap().comfy_root = Some("rel/path".into());
    assert!(has(&c, "servers.gpu.comfy_root", "absolute"));
}

#[test]
fn the_video_kind_is_a_card_engine_kind() {
    let mut c = media("");
    c.cards.get_mut("C").unwrap().engines = Some(
        [("video".to_string(), vec!["comfyui".to_string()])]
            .into_iter()
            .collect(),
    );
    assert!(errors(&c).is_empty(), "{:#?}", errors(&c));
    c.cards.get_mut("C").unwrap().engines = Some(
        [("lora".to_string(), vec!["comfyui".to_string()])]
            .into_iter()
            .collect(),
    );
    assert!(has(&c, "cards.C.engines.lora", "not a model type"));
}

#[test]
fn external_engines_never_sit_on_managed_cards() {
    let mut c = media("");
    let e = c.engines.get_mut("comfyui").unwrap();
    e.driver = DriverKind::External;
    e.templates = None;
    assert!(errors(&c).is_empty(), "{:#?}", errors(&c));
    c.engines.get_mut("comfyui").unwrap().port =
        super::super::schema::PerCard::Each([("A".to_string(), 8188u16)].into_iter().collect());
    assert!(has(&c, "engines.comfyui.port.A", "never observes it"));
    assert!(errors(&c).is_empty());
}

/// The sample plus `dense-tp`: one dense server over A+B (A lists both, B is "held").
pub(crate) fn sample_tp() -> ControlConfig {
    let text = format!(
        "{SAMPLE}\n[layouts.dense-tp]\ntitle = \"Dense over both\"\n\
         cards = {{ A = {{ engine = \"ninfer\", profile = \"4lane\", model = \"dense\", devices = [\"A\", \"B\"] }}, B = \"held\" }}\n"
    );
    toml::from_str(&text).expect("sample + dense-tp parses")
}

#[test]
fn one_instance_over_two_cards() {
    let c = sample_tp();
    let e = errors(&c);
    assert!(e.is_empty(), "{e:#?}");
    // B runs nothing of its own; A's spec carries both cards
    let r = c.resolve_layout("dense-tp").unwrap();
    assert_eq!(r[0].1.as_ref().unwrap().devices, ["A", "B"]);
    assert!(r[1].1.is_none());

    // "held" with nobody holding it
    let mut c = sample_tp();
    if let LayoutCard::Spec(s) = c
        .layouts
        .get_mut("dense-tp")
        .unwrap()
        .cards
        .get_mut("A")
        .unwrap()
    {
        s.devices.clear();
    }
    assert!(has(
        &c,
        "layouts.dense-tp.cards.B",
        "no other card of the layout lists this card"
    ));

    // a held card must be "held", and the own card comes first
    let mut c = sample_tp();
    c.layouts
        .get_mut("dense-tp")
        .unwrap()
        .cards
        .insert("B".into(), LayoutCard::Word("off".into()));
    assert!(has(
        &c,
        "layouts.dense-tp.cards.A.devices",
        "card `B` must be \"held\""
    ));
    let mut c = sample_tp();
    if let LayoutCard::Spec(s) = c
        .layouts
        .get_mut("dense-tp")
        .unwrap()
        .cards
        .get_mut("A")
        .unwrap()
    {
        s.devices = vec!["B".into(), "A".into()];
    }
    assert!(has(
        &c,
        "layouts.dense-tp.cards.A.devices",
        "must start with its own card `A`"
    ));
    // unmanaged or unknown cards cannot be spanned
    let mut c = sample_tp();
    if let LayoutCard::Spec(s) = c
        .layouts
        .get_mut("dense-tp")
        .unwrap()
        .cards
        .get_mut("A")
        .unwrap()
    {
        s.devices = vec!["A".into(), "B".into(), "C".into(), "Z".into()];
    }
    assert!(has(
        &c,
        "layouts.dense-tp.cards.A.devices",
        "card `C` is not a managed GPU card"
    ));
    assert!(has(&c, "layouts.dense-tp.cards.A.devices", "no card `Z`"));
    // an unknown word names "held" among the choices
    let mut c = sample_tp();
    c.layouts
        .get_mut("dense-tp")
        .unwrap()
        .cards
        .insert("B".into(), LayoutCard::Word("hold".into()));
    assert!(has(&c, "layouts.dense-tp.cards.B", "\"held\""));
}

#[test]
fn a_spanning_instance_gets_the_memory_of_every_card_it_spans() {
    // 22.5 + 7.5 = 30 GiB: over budget on one 17 GiB card (15.5 after the 1.5 reserve), fits
    // A+B's 31 GiB together
    let mut c = sample_tp();
    for k in ["A", "B"] {
        c.cards.get_mut(k).unwrap().vram_gib = Some(17.0);
    }
    assert!(has(&c, "layouts.dense-x2.cards.A", "needs 30.0 GiB"));
    assert!(
        !validate(&c)
            .iter()
            .any(|i| i.path.starts_with("layouts.dense-tp")),
        "{:#?}",
        validate(&c)
    );
    // B with 14.5 GiB: 30 of 30 fits A+B, but an even 15 GiB share is more than B has (a
    // warning, not an error)
    c.cards.get_mut("B").unwrap().vram_gib = Some(16.0);
    let tp: Vec<Issue> = validate(&c)
        .into_iter()
        .filter(|i| i.path == "layouts.dense-tp.cards.A")
        .collect();
    assert_eq!(tp.len(), 1, "{tp:#?}");
    assert_eq!(tp[0].level, Level::Warning);
    assert!(
        tp[0].message.contains("fits over A+B (30.0 of 30.0 GiB)")
            && tp[0].message.contains("more than card `B` has (14.5 GiB)"),
        "{tp:#?}"
    );
}

#[test]
fn a_spanning_instance_over_budget_across_both_cards() {
    let mut c = sample_tp();
    for k in ["A", "B"] {
        c.cards.get_mut(k).unwrap().vram_gib = Some(15.0);
    }
    // 30 GiB over A+B's 13.5 + 13.5 = 27
    let e = errors(&c);
    let tp: Vec<&Issue> = e
        .iter()
        .filter(|i| i.path == "layouts.dense-tp.cards.A")
        .collect();
    assert_eq!(tp.len(), 1, "{e:#?}");
    assert_eq!(
        tp[0].message,
        "needs 30.0 GiB (model 22.5 + profile 7.5) but cards A+B have 27.0 GiB together \
         (A 13.5 (15.0 - 1.5 reserve) + B 13.5 (15.0 - 1.5 reserve))"
    );
    c.layouts.get_mut("dense-tp").unwrap().force = true;
    assert!(
        validate(&c)
            .iter()
            .any(|i| i.path == "layouts.dense-tp.cards.A"
                && i.level == Level::Warning
                && i.message.contains("allowed by force = true")),
        "{:#?}",
        validate(&c)
    );
}

/// The live default's shape (swift-sfnx-ab-8, 2026-12-21): sFNX over two 32 GB cards with 26
/// GiB of model and 26 of profile, 52 GiB in all. More than one card; fits both.
#[test]
fn a_52_gib_instance_over_two_32_gib_cards_fits() {
    let mut c = sample_tp();
    c.models
        .get_mut("dense")
        .unwrap()
        .artifacts
        .get_mut("ninfer")
        .unwrap()
        .vram_gib = 26.0;
    c.engines
        .get_mut("ninfer")
        .unwrap()
        .profiles
        .get_mut("4lane")
        .unwrap()
        .vram_gib = 26.0;
    let tp: Vec<Issue> = validate(&c)
        .into_iter()
        .filter(|i| i.path.starts_with("layouts.dense-tp"))
        .collect();
    assert!(tp.is_empty(), "{tp:#?}");
    // the one-card layouts of the same model are over
    assert!(has(&c, "layouts.dense-x2.cards.A", "needs 52.0 GiB"));
    let room = c
        .span_room(
            "A",
            &c.resolve_layout("dense-tp").unwrap()[0].1.clone().unwrap(),
            None,
        )
        .unwrap();
    assert_eq!(
        (room.label(), room.have, room.size),
        ("A+B".into(), 61.0, 64.0)
    );
}

#[test]
fn a_standing_engine_on_the_held_card_comes_off_the_span() {
    let mut c = sample_tp();
    c.models
        .get_mut("dense")
        .unwrap()
        .artifacts
        .get_mut("ninfer")
        .unwrap()
        .vram_gib = 44.5;
    // 44.5 + 7.5 = 52 of A 30.5 + B 30.5 = 61: fits
    let tp = |c: &ControlConfig| -> Vec<Issue> {
        validate(c)
            .into_iter()
            .filter(|i| i.path == "layouts.dense-tp.cards.A")
            .collect()
    };
    assert!(tp(&c).is_empty(), "{:#?}", tp(&c));
    // a second role on held card B: a standing engine holding 10 GiB there
    let e = c.engines.get_mut("strata").unwrap();
    e.lifecycle = Some(Lifecycle::Standing);
    e.memory_gib = Some(10.0);
    e.port = PerCard::Each([("B".to_string(), 8091)].into_iter().collect());
    let i = tp(&c);
    assert_eq!(i.len(), 1, "{i:#?}");
    assert_eq!(i[0].level, Level::Error);
    assert!(
        i[0].message
            .contains("but cards A+B have 51.0 GiB together")
            && i[0]
                .message
                .contains("B 20.5 (32.0 - 1.5 reserve - 10.0 standing)"),
        "{i:#?}"
    );
    // 6 GiB there leaves 30.5 + 24.5 = 55: fits again (B's even 26 GiB share is more than its
    // 24.5, a warning)
    c.engines.get_mut("strata").unwrap().memory_gib = Some(6.0);
    let i = tp(&c);
    assert!(i.iter().all(|i| i.level == Level::Warning), "{i:#?}");
    assert!(
        i.iter()
            .any(|i| i.message.contains("more than card `B` has (24.5 GiB)")),
        "{i:#?}"
    );
}

// ── LAYOUTS-V2.md 4.1 / 4.4: model aliases per layout, model cards ──────────────────────────

#[test]
fn layout_model_aliases_parse_and_unknown_targets_are_errors() {
    let c: ControlConfig = toml::from_str(&format!(
        "{SAMPLE}\n[layouts.dense-x2.model_aliases]\nbig = \"dense\"\nfast = \"no-such-model-x\"\nsmall = \"dense\"\n"
    ))
    .expect("parses");
    assert_eq!(c.layouts["dense-x2"].model_aliases["big"], "dense");
    let e = errors(&c);
    assert_eq!(e.len(), 1, "{e:#?}");
    assert_eq!(e[0].path, "layouts.dense-x2.model_aliases.fast");
    assert!(
        e[0].message.contains("no model `no-such-model-x`"),
        "{e:#?}"
    );
    assert!(has(
        &c,
        "layouts.dense-x2.model_aliases",
        "also a model's id"
    ));
    assert!(!has(&c, "layouts.dense-x2.model_aliases.big", "no model"));
}

// ── LAYOUTS-V2.md 9.1: router-wide defaults of the model aliases ─────────────────────────────

#[test]
fn default_model_aliases_are_checked_like_a_layouts() {
    let c: ControlConfig = toml::from_str(&format!(
        "{SAMPLE}\n[model_aliases]\nlead = \"dense\"\nfast = \"no-such-model-y\"\nempty = \"\"\n"
    ))
    .expect("parses");
    assert_eq!(c.model_aliases["lead"], "dense");
    let e: Vec<String> = errors(&c).iter().map(|i| i.path.clone()).collect();
    assert_eq!(e, ["model_aliases.empty", "model_aliases.fast"], "{e:?}");
    // a route, or a name router.json serves (the Claude engine's), is a model too
    let mut c = c;
    c.model_aliases.shift_remove("empty");
    c.model_aliases
        .insert("fast".into(), "claude-test-alias-target".into());
    assert!(!errors(&c).is_empty());
    set_served_elsewhere(["claude-test-alias-target".to_string()]);
    assert!(errors(&c).is_empty(), "{:#?}", errors(&c));
}

#[test]
fn an_alias_resolves_to_the_layouts_then_the_default() {
    let c: ControlConfig = toml::from_str(&format!(
        "{SAMPLE}\n[model_aliases]\nlead = \"dense\"\nbig = \"dense\"\n\
         [layouts.dense-x2.model_aliases]\nbig = \"swift\"\nimage = \"pic\"\n"
    ))
    .expect("parses");
    let r = c.resolved_model_aliases(Some("dense-x2"));
    let got: Vec<(&str, &str, &str)> = r
        .iter()
        .map(|a| (a.alias.as_str(), a.target.as_str(), a.source.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            ("lead", "dense", "default"),
            ("big", "swift", "layout"),
            ("image", "pic", "layout"),
        ]
    );
    // a layout that says nothing, or none active: the defaults alone
    let none: Vec<(String, AliasSource)> = c
        .resolved_model_aliases(None)
        .into_iter()
        .map(|a| (a.target, a.source))
        .collect();
    assert_eq!(
        none,
        [
            ("dense".to_string(), AliasSource::Default),
            ("dense".to_string(), AliasSource::Default)
        ]
    );
    assert_eq!(c.resolved_model_aliases(Some("no-layout")).len(), 2);
}

#[test]
fn lead_set_nowhere_falls_back_to_big() {
    let c: ControlConfig = toml::from_str(&format!(
        "{SAMPLE}\n[model_aliases]\nbig = \"dense\"\n\
         [layouts.dense-x2.model_aliases]\nbig = \"small\"\n\
         [layouts.flash-x2.model_aliases]\nlead = \"flash\"\n"
    ))
    .expect("parses");
    let lead = |l: Option<&str>| {
        c.resolved_model_aliases(l)
            .into_iter()
            .find(|a| a.alias == "lead")
            .map(|a| (a.target, a.source))
    };
    // the layout's `big` when it sets one, else the default's
    assert_eq!(
        lead(Some("dense-x2")),
        Some(("small".into(), AliasSource::Fallback))
    );
    assert_eq!(lead(None), Some(("dense".into(), AliasSource::Fallback)));
    // a layout that sets `lead` keeps it
    assert_eq!(
        lead(Some("flash-x2")),
        Some(("flash".into(), AliasSource::Layout))
    );
    // nothing sets `big` either: no `lead`
    assert_eq!(sample().resolved_model_aliases(None), []);
}

fn chat(name: &str, model: &str, cards: usize) -> LoadedChat {
    LoadedChat {
        name: name.into(),
        model: model.into(),
        cards,
    }
}

#[test]
fn an_alias_set_nowhere_is_auto_the_layouts_main_chat_model_loaded_now() {
    let c = sample();
    let loaded = LoadedNow {
        chat: vec![
            chat("small-model", "small", 1),
            chat("dense-27b", "dense", 2),
        ],
        ..Default::default()
    };
    let got = |layout: Option<&str>, l: &LoadedNow| -> Vec<(String, String, &'static str)> {
        c.resolved_model_aliases_now(layout, l)
            .into_iter()
            .map(|a| (a.alias, a.target, a.source.as_str()))
            .collect()
    };
    // every team alias, chat ones on the layout's main model, media ones with nothing loaded
    assert_eq!(
        got(Some("dense-a-small-b"), &loaded),
        [
            ("lead".into(), "dense-27b".into(), "auto"),
            ("big".into(), "dense-27b".into(), "auto"),
            ("fast".into(), "dense-27b".into(), "auto"),
            ("image".into(), String::new(), "auto"),
            ("music".into(), String::new(), "auto"),
        ]
    );
    // no layout active: the model on the most cards
    assert_eq!(
        c.auto_chat_model(None, &loaded.chat).as_deref(),
        Some("dense-27b")
    );
    // the layout's main model isn't loaded: the most cards, then the first
    let other = [chat("small-model", "small", 1), chat("x", "x", 1)];
    assert_eq!(
        c.auto_chat_model(Some("dense-x2"), &other).as_deref(),
        Some("small-model")
    );
    // a loaded media model of the alias's kind
    let mut with_media = loaded.clone();
    with_media
        .media
        .insert("image".into(), vec!["pic".into(), "pic2".into()]);
    let image = c
        .resolved_model_aliases_now(None, &with_media)
        .into_iter()
        .find(|a| a.alias == "image")
        .unwrap();
    assert_eq!(
        (image.target.as_str(), image.source),
        ("pic", AliasSource::Auto)
    );
}

#[test]
fn auto_never_picks_claude_or_codex_and_says_when_nothing_is_loaded() {
    let c = sample();
    let subs = [
        chat("claude-opus", "claude-opus", 2),
        chat("codex-mini", "codex-mini", 2),
        chat("Claude-Sonnet", "claude-sonnet", 1),
    ];
    assert_eq!(c.auto_chat_model(None, &subs), None);
    let mixed = [
        chat("claude-opus", "claude-opus", 2),
        chat("dense-27b", "dense", 1),
    ];
    assert_eq!(
        c.auto_chat_model(None, &mixed).as_deref(),
        Some("dense-27b")
    );
    // nothing loaded: auto, with no model; a set alias and `lead` on `big` are unchanged
    let c2: ControlConfig =
        toml::from_str(&format!("{SAMPLE}\n[model_aliases]\nbig = \"dense\"\n")).expect("parses");
    let r: Vec<(String, String, &'static str)> = c2
        .resolved_model_aliases_now(None, &LoadedNow::default())
        .into_iter()
        .map(|a| (a.alias, a.target, a.source.as_str()))
        .collect();
    assert_eq!(
        r,
        [
            ("big".into(), "dense".into(), "default"),
            ("lead".into(), "dense".into(), "fallback"),
            ("fast".into(), String::new(), "auto"),
            ("image".into(), String::new(), "auto"),
            ("music".into(), String::new(), "auto"),
        ]
    );
    assert!(is_subscription_model("codex"));
    assert!(!is_subscription_model("claudette-7b"));
}

#[test]
fn a_custom_alias_takes_the_kind_of_what_it_names_elsewhere() {
    let c: ControlConfig = toml::from_str(&format!(
        "{SAMPLE}\n[layouts.flash-x2.model_aliases]\ncoder = \"flash\"\n"
    ))
    .expect("parses");
    assert_eq!(c.alias_kind("coder"), ModelKind::Llm);
    assert_eq!(c.alias_kind("video"), ModelKind::Video);
    assert!(c.alias_names().contains(&"coder".to_string()));
    // another layout doesn't set it: auto, on what is loaded
    let loaded = LoadedNow {
        chat: vec![chat("dense-27b", "dense", 2)],
        ..Default::default()
    };
    let coder = c
        .resolved_model_aliases_now(Some("dense-x2"), &loaded)
        .into_iter()
        .find(|a| a.alias == "coder")
        .unwrap();
    assert_eq!(coder.target, "dense-27b");
    assert_eq!(coder.source, AliasSource::Auto);
    assert_eq!(c.layout_chat_models(Some("dense-x2")), ["dense"]);
    assert_eq!(
        c.layout_chat_models(Some("dense-a-small-b")),
        ["dense", "small"]
    );
}

#[test]
fn auto_may_be_set_at_either_level_and_a_layouts_auto_beats_the_default() {
    let c: ControlConfig = toml::from_str(&format!(
        "{SAMPLE}\n[model_aliases]\nbig = \"small\"\nfast = \"AUTO\"\nimage = \"auto\"\n\
         [layouts.dense-x2.model_aliases]\nbig = \"auto\"\n"
    ))
    .expect("parses");
    // "auto" is no unknown model
    assert!(errors(&c).is_empty(), "{:?}", errors(&c));
    let loaded = LoadedNow {
        chat: vec![
            chat("dense-27b", "dense", 2),
            chat("small-model", "small", 1),
        ],
        media: [("image".to_string(), vec!["pic".to_string()])].into(),
    };
    let get = |layout: Option<&str>| -> Vec<(String, String, &'static str)> {
        c.resolved_model_aliases_now(layout, &loaded)
            .into_iter()
            .map(|a| (a.alias, a.target, a.source.as_str()))
            .collect()
    };
    // the layout's auto beats big = small; lead falls back to that big, so auto too
    assert_eq!(
        get(Some("dense-x2")),
        [
            ("big".into(), "dense-27b".into(), "auto"),
            ("fast".into(), "dense-27b".into(), "auto"),
            ("image".into(), "pic".into(), "auto"),
            ("lead".into(), "dense-27b".into(), "auto"),
            ("music".into(), String::new(), "auto"),
        ]
    );
    // another layout: the default big; the defaults' auto for fast and image
    let other = get(Some("flash-x2"));
    assert!(other.contains(&("big".into(), "small".into(), "default")));
    assert!(other.contains(&("lead".into(), "small".into(), "fallback")));
    assert!(other.contains(&("fast".into(), "dense-27b".into(), "auto")));
}

#[test]
fn a_model_or_route_named_auto_is_an_error() {
    let c: ControlConfig = toml::from_str(&format!(
        "{SAMPLE}\n[models.auto]\ntitle = \"x\"\n[routes.Auto]\ntargets = [{{ pool = \"live\" }}]\n"
    ))
    .expect("parses");
    let e = errors(&c);
    assert!(
        e.iter()
            .any(|i| i.path == "models.auto" && i.message.contains("reserved")),
        "{e:?}"
    );
    assert!(e.iter().any(|i| i.path == "routes.Auto"), "{e:?}");
}

#[test]
fn the_drafted_model_cards_fit_the_schema() {
    // docs/design/model-cards-draft.toml: each card must paste into [models.X.card] as it is
    let draft: toml::Table = toml::from_str(include_str!(
        "../../../../../docs/design/model-cards-draft.toml"
    ))
    .expect("the draft parses");
    let models = draft["models"].as_table().unwrap();
    assert!(models.len() >= 15);
    for (id, m) in models {
        let card: ModelCardSpec = m["card"]
            .clone()
            .try_into()
            .unwrap_or_else(|e| panic!("{id}: {e}"));
        assert!(card.summary.is_some(), "{id}");
        assert_eq!(card.wire().strengths, card.strengths);
    }
    let c: ControlConfig = toml::from_str(&format!(
        "{SAMPLE}\n[models.dense.card]\nsummary = \"x\"\nedits = false\nsizes = [\"1:1\"]\n"
    ))
    .expect("a card parses");
    assert_eq!(c.models["dense"].card.as_ref().unwrap().sizes, ["1:1"]);
}

/// Inventory's "Where it runs now" (on-demand placement is one card): a model too big for one
/// card says that a layout runs it over A+B, with their memory together.
#[test]
fn placement_names_the_layout_that_spans_a_model_too_big_for_one_card() {
    let mut c = sample_tp();
    c.models
        .get_mut("dense")
        .unwrap()
        .artifacts
        .get_mut("ninfer")
        .unwrap()
        .vram_gib = 44.5;
    let p = crate::control::inventory::place(&c, "dense", &Default::default());
    let a = p.iter().find(|o| o.card == "A").unwrap();
    assert!(!a.ok, "{a:#?}");
    assert!(
        a.why
            .iter()
            .any(|w| w.contains("needs 52.0 GiB with ninfer/4lane")
                && w.contains("layout dense-tp runs it over A+B (61.0 GiB)")),
        "{a:#?}"
    );
}
