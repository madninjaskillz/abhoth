//! Layouts v2, phase 1 (LAYOUTS-V2.md 3 and 7): cards with a list of roles parse, validate and
//! plan; switching such a layout waits for phase 2.

use super::cell::Drift;
use super::schema::*;
use super::validate::tests::{SAMPLE, sample};
use super::validate::{Issue, Level, validate};
use crate::switch::{CardSpec as Running, Spec};

/// ComfyUI on card B (image and video, no profiles, nothing caps it) and two image models.
const ROLES: &str = r#"
[engines.comfyui]
driver = "template"
port = { B = 8188 }
templates = { start = "true", stop = "true", status = "true" }
vram_cap = "none"

[models.qimg]
kind = "image"
[models.qimg.artifacts.comfyui]
file = "qwen-image.gguf"
vram_gib = 11.0

[models.ltx]
kind = "video"
[models.ltx.artifacts.comfyui]
file = "ltx.safetensors"
vram_gib = 8.0
"#;

/// The sample with ComfyUI beside it; ninfer is capped by a flag (`--expert-cache-mib`).
fn with(extra: &str) -> ControlConfig {
    let mut c: ControlConfig =
        toml::from_str(&format!("{SAMPLE}\n{ROLES}\n{extra}")).expect("parses");
    c.engines.get_mut("ninfer").unwrap().vram_cap = Some(VramCap::Flag);
    c
}

fn issues(c: &ControlConfig, layout: &str) -> Vec<Issue> {
    let pre = format!("layouts.{layout}.");
    validate(c)
        .into_iter()
        .filter(|i| i.path.starts_with(&pre))
        .collect()
}

fn errors(c: &ControlConfig, layout: &str) -> Vec<Issue> {
    issues(c, layout)
        .into_iter()
        .filter(|i| i.level == Level::Error)
        .collect()
}

fn warns(c: &ControlConfig, layout: &str, needle: &str) -> bool {
    issues(c, layout)
        .iter()
        .any(|i| i.level == Level::Warning && i.message.contains(needle))
}

const DAILY: &str = r#"
[layouts.daily]
cards.A = [{ role = "llm", engine = "ninfer", profile = "4lane", model = "dense" }]
cards.B = [{ role = "llm", engine = "ninfer", profile = "2lane", model = "small", vram_gib = 12.0 },
           { role = "image", engine = "comfyui", model = "qimg", vram_gib = 14.0, start_last = true }]
"#;

// ── reading ──────────────────────────────────────────────────────────────────────────────────

#[test]
fn todays_layouts_load_unchanged_from_toml_and_json() {
    let c = sample();
    let l = &c.layouts["dense-x2"];
    assert!(matches!(&l.cards["A"], LayoutCard::Spec(s) if s.profile == "4lane"));
    assert_eq!(l.cards["B"], LayoutCard::Word("same".into()));
    // back out and in again (the config-edit path and the DB keep JSON)
    let json = serde_json::to_value(&c.layouts).unwrap();
    assert_eq!(
        json["dense-x2"]["cards"]["A"],
        serde_json::json!({"engine": "ninfer", "profile": "4lane", "model": "dense"})
    );
    let back: indexmap::IndexMap<String, Layout> = serde_json::from_value(json).unwrap();
    assert_eq!(back, c.layouts);
    let text = toml::to_string(&c).unwrap();
    let again: ControlConfig = toml::from_str(&text).unwrap();
    assert_eq!(again.layouts, c.layouts);
    // a one-role spec reads as a list of one, its role its model's kind
    let r = c.card_roles(l, "B");
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].role, ModelKind::Llm);
    assert!(!r[0].keep && r[0].index.is_none());
}

#[test]
fn a_list_of_roles_parses_and_round_trips() {
    let c = with(DAILY);
    let l = &c.layouts["daily"];
    let LayoutCard::Roles(b) = &l.cards["B"] else {
        panic!("roles")
    };
    assert_eq!(b.len(), 2);
    assert_eq!(b[1].role, ModelKind::Image);
    assert_eq!(b[1].vram_gib, Some(14.0));
    assert!(b[1].start_last && b[1].profile.is_none());
    let json = serde_json::to_value(l).unwrap();
    assert_eq!(json["cards"]["B"][1]["role"], "image");
    assert_eq!(serde_json::from_value::<Layout>(json).unwrap(), *l);
    let again: ControlConfig = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
    assert_eq!(again.layouts["daily"], *l);
    // what today's switch sees: the first role a switch runs
    let cards = c.resolve_layout("daily").unwrap();
    assert_eq!(cards[1].1.as_ref().unwrap().model, "small");
}

#[test]
fn a_bad_role_says_which() {
    let e = toml::from_str::<ControlConfig>(&format!(
        "{SAMPLE}\n[layouts.x]\ncards.A = [{{ role = \"llm\", engine = \"ninfer\", model = \"dense\" }}, {{ role = \"llm\", engin = \"x\" }}]\n"
    ))
    .unwrap_err()
    .to_string();
    assert!(e.contains("role 1"), "{e}");
    let e = toml::from_str::<ControlConfig>(&format!(
        "{SAMPLE}\n[layouts.y]\ncards.A = [{{ role = \"lmm\", engine = \"ninfer\" }}]\n"
    ))
    .unwrap_err()
    .to_string();
    assert!(e.contains("role 0"), "{e}");
}

#[test]
fn allowed_is_another_name_for_a_cards_engines() {
    let c: ControlConfig = toml::from_str(&format!(
        "{SAMPLE}\n[cards.A.allowed]\nllm = [\"ninfer\"]\n"
    ))
    .unwrap();
    assert_eq!(c.cards["A"].engines.as_ref().unwrap()["llm"], ["ninfer"]);
    // written back under its old name
    let text = toml::to_string(&c).unwrap();
    assert!(
        text.contains("engines") && !text.contains("allowed"),
        "{text}"
    );
    let both = format!(
        "{SAMPLE}\n[cards.A.allowed]\nllm = [\"ninfer\"]\n[cards.A.engines]\nllm = [\"strata\"]\n"
    );
    assert!(toml::from_str::<ControlConfig>(&both).is_err());
}

#[test]
fn a_left_out_profile_comes_from_the_model_or_the_engine() {
    let c = with(
        r#"
[layouts.p]
cards.A = [{ role = "llm", engine = "ninfer", model = "dense" }]
cards.B = [{ role = "llm", engine = "strata", model = "flash" }]
"#,
    );
    let cards = c.resolve_layout("p").unwrap();
    // dense lists 4lane first; strata has one profile
    assert_eq!(cards[0].1.as_ref().unwrap().profile, "4lane");
    assert_eq!(cards[1].1.as_ref().unwrap().profile, "2slot");
    assert!(errors(&c, "p").is_empty(), "{:#?}", errors(&c, "p"));
}

// ── standing engines as kept roles ──────────────────────────────────────────────────────────

#[test]
fn standing_engines_read_as_kept_roles() {
    let mut c = with("");
    let e = c.engines.get_mut("comfyui").unwrap();
    e.lifecycle = Some(Lifecycle::Standing);
    e.memory_gib = Some(11.5);
    let l = c.layouts["dense-a-small-b"].clone();
    let r = c.card_roles(&l, "B");
    assert_eq!(r.len(), 2);
    assert_eq!(r[1].spec.engine, "comfyui");
    assert!(r[1].keep && r[1].standing);
    assert_eq!(r[1].role, ModelKind::Image);
    assert_eq!(r[1].vram_gib, Some(11.5));
    // not on A (no port there), and not twice when the layout names it
    assert_eq!(c.card_roles(&l, "A").len(), 1);
    let c2 = {
        let mut c2 = c.clone();
        c2.layouts.insert(
            "k".into(),
            toml::from_str::<Layout>(
                r#"cards.B = [{ role = "image", engine = "comfyui", keep = true }]"#,
            )
            .unwrap(),
        );
        c2
    };
    let r = c2.card_roles(&c2.layouts["k"], "B");
    assert_eq!(r.len(), 1);
    assert!(r[0].keep && !r[0].standing && r[0].spec.model.is_empty());
    assert!(errors(&c2, "k").is_empty(), "{:#?}", errors(&c2, "k"));
}

// ── validation ───────────────────────────────────────────────────────────────────────────────

#[test]
fn a_two_role_card_is_valid_and_only_warns() {
    let c = with(DAILY);
    assert!(errors(&c, "daily").is_empty(), "{:#?}", errors(&c, "daily"));
    // the sample's one-role layouts gain nothing
    for l in ["dense-x2", "flash-x2", "dense-a-small-b"] {
        assert!(issues(&c, l).is_empty(), "{l}: {:#?}", issues(&c, l));
    }
}

#[test]
fn over_budget_on_a_shared_card_is_a_warning() {
    // 20 + 14 + 2 x 0.5 context on a 32 GiB card less 1.5 reserve
    let c = with(&DAILY.replace("vram_gib = 12.0", "vram_gib = 20.0"));
    assert!(errors(&c, "daily").is_empty(), "{:#?}", errors(&c, "daily"));
    assert!(warns(&c, "daily", "need 35.0 GiB together"));
    let fits = with(DAILY);
    assert!(!warns(&fits, "daily", "together"));
}

#[test]
fn two_roles_without_vram_gib_warn() {
    let c = with(
        r#"
[layouts.open]
cards.B = [{ role = "llm", engine = "ninfer", profile = "2lane", model = "small" },
           { role = "image", engine = "comfyui", model = "qimg", start_last = true }]
"#,
    );
    assert!(warns(&c, "open", "set no vram_gib"));
}

#[test]
fn the_same_engine_twice_on_a_card() {
    let c = with(
        r#"
[layouts.twice]
cards.B = [{ role = "llm", engine = "ninfer", profile = "2lane", model = "small", vram_gib = 12.0 },
           { role = "llm", engine = "ninfer", profile = "2lane", model = "dense", vram_gib = 12.0 }]

[layouts.comfy]
cards.B = [{ role = "image", engine = "comfyui", model = "qimg", vram_gib = 12.0, start_last = true },
           { role = "video", engine = "comfyui", model = "ltx", vram_gib = 10.0 }]
"#,
    );
    assert!(errors(&c, "twice").iter().any(
        |i| i.path == "layouts.twice.cards.B.1.engine" && i.message.contains("already role 0")
    ));
    // ComfyUI serves several models from one instance
    assert!(
        !errors(&c, "comfy")
            .iter()
            .any(|i| i.message.contains("already role"))
    );
}

#[test]
fn roles_are_checked_one_by_one() {
    let c = with(
        r#"
[layouts.bad]
cards.B = [{ role = "image", engine = "ninfer", profile = "2lane", model = "small", vram_gib = 12.0 },
           { role = "image", engine = "comfyui", model = "nope", vram_gib = 10.0 },
           { role = "tts", engine = "ghost", model = "small" }]

[layouts.empty]
cards.A = []
"#,
    );
    let e = errors(&c, "bad");
    let at = |p: &str, m: &str| e.iter().any(|i| i.path == p && i.message.contains(m));
    assert!(
        at("layouts.bad.cards.B.0.role", "is llm, not image"),
        "{e:#?}"
    );
    assert!(
        at("layouts.bad.cards.B.1.model", "no model `nope`"),
        "{e:#?}"
    );
    assert!(
        at("layouts.bad.cards.B.2.engine", "no engine `ghost`"),
        "{e:#?}"
    );
    assert!(
        errors(&c, "empty")
            .iter()
            .any(|i| i.message.contains("no roles"))
    );
}

#[test]
fn two_engines_that_cant_be_capped_on_a_card_are_an_error_unless_forced() {
    // ninfer fills free VRAM unless a role caps it
    let two_open = r#"
[layouts.two-open]
cards.B = [{ role = "llm", engine = "ninfer", profile = "2lane", model = "small" },
           { role = "image", engine = "comfyui", model = "qimg", vram_gib = 12.0 }]
"#;
    let mut c = with(two_open);
    c.engines.get_mut("ninfer").unwrap().vram_cap = Some(VramCap::FillsFree);
    let e = errors(&c, "two-open");
    assert!(
        e.iter().any(|i| i.path == "layouts.two-open.cards.B"
            && i.message.contains("can't be capped (engine")),
        "{e:#?}"
    );
    assert!(warns(&c, "two-open", "mark it start_last"));
    // force = true lets it through, as a warning
    let mut forced = with(&format!("{two_open}force = true\n"));
    forced.engines.get_mut("ninfer").unwrap().vram_cap = Some(VramCap::FillsFree);
    assert!(
        errors(&forced, "two-open").is_empty(),
        "{:#?}",
        errors(&forced, "two-open")
    );
    assert!(warns(&forced, "two-open", "allowed by force = true"));
    // one role that can't be capped beside capped ones is no error
    let mut one = with(two_open);
    one.engines.get_mut("ninfer").unwrap().vram_cap = Some(VramCap::Flag);
    assert!(
        errors(&one, "two-open").is_empty(),
        "{:#?}",
        errors(&one, "two-open")
    );
    // capped by its vram_gib, ComfyUI marked last: quiet
    let mut ok = with(DAILY);
    ok.engines.get_mut("ninfer").unwrap().vram_cap = Some(VramCap::FillsFree);
    assert!(
        !warns(&ok, "daily", "can't be capped"),
        "{:#?}",
        issues(&ok, "daily")
    );
    // a one-role card never warns about caps
    assert!(!warns(&c, "dense-x2", "can't be capped"));
}

#[test]
fn a_keep_role_on_an_engine_that_is_not_standing_warns() {
    let c = with(
        r#"
[layouts.kept]
cards.B = [{ role = "llm", engine = "ninfer", profile = "2lane", model = "small", vram_gib = 12.0 },
           { role = "image", engine = "comfyui", model = "qimg", vram_gib = 12.0, keep = true, start_last = true }]
"#,
    );
    assert!(errors(&c, "kept").is_empty(), "{:#?}", errors(&c, "kept"));
    assert!(warns(&c, "kept", "is not standing"));
    // one switchable role: it may switch
    assert!(c.switch_refusal("kept").is_none());
}

// ── switching waits for phase 2 ──────────────────────────────────────────────────────────────

#[test]
fn a_card_with_two_switchable_roles_is_refused_with_a_reason() {
    let c = with(DAILY);
    let why = c.switch_refusal("daily").expect("refused");
    assert!(
        why.contains("card B has 2 switchable roles (llm, image)"),
        "{why}"
    );
    assert!(
        why.contains("multi-role switching arrives in phase 2"),
        "{why}"
    );
    assert!(c.switch_refusal("dense-x2").is_none());
    // "same" copies the whole card
    let c = with(&format!("{DAILY}\n[layouts.copy]\ncards.A = \"off\"\n"));
    let mut c = c;
    let mut l = c.layouts["daily"].clone();
    l.cards.insert("C".into(), LayoutCard::Word("same".into()));
    c.layouts.insert("copy".into(), l);
    assert_eq!(c.multi_role_cards(&c.layouts["copy"]).len(), 2);
}

// ── template variables ───────────────────────────────────────────────────────────────────────

#[test]
fn vram_variables_render_per_role() {
    let mut c = sample();
    let p = c
        .engines
        .get_mut("ninfer")
        .unwrap()
        .profiles
        .get_mut("2lane")
        .unwrap();
    p.options.insert(
        "expert-cache-mib".into(),
        serde_json::json!("{vram_cap_mib}"),
    );
    p.options
        .insert("mem-fraction".into(), serde_json::json!("{vram_fraction}"));
    p.options.insert(
        "leave".into(),
        serde_json::json!("{vram_leave_mib}/{card_vram_mib}"),
    );
    let spec = CardSpec {
        engine: "ninfer".into(),
        profile: "2lane".into(),
        model: "small".into(),
        devices: Vec::new(),
    };
    let docker = super::drivers::Docker::from(&c.engines["ninfer"]);
    let flag = |r: &crate::control::driver::Resolved, f: &str| {
        let argv = docker.run_argv(r).unwrap();
        let i = argv
            .iter()
            .position(|a| a == f)
            .unwrap_or_else(|| panic!("{f}: {argv:?}"));
        argv[i + 1].clone()
    };
    let arg = |r: &crate::control::driver::Resolved| flag(r, "--expert-cache-mib");
    // no cap: model 12 + profile 5
    let r = super::resolve::resolve(&c, "A", &spec).unwrap();
    assert_eq!(arg(&r), "17408");
    let r = super::resolve::resolve_capped(&c, "A", &spec, Some(16.0)).unwrap();
    assert_eq!(arg(&r), "16384");
    assert_eq!(flag(&r, "--mem-fraction"), "0.500");
    assert_eq!(flag(&r, "--leave"), "14848/32768");
    assert!(
        super::validate::validate(&c)
            .iter()
            .all(|i| i.level != Level::Error)
    );
}

// ── the plan, role by role ───────────────────────────────────────────────────────────────────

fn spec_of(c: &ControlConfig, layout: &str) -> Spec {
    crate::switch::wiring::target_spec(c, "gpu", layout, &[]).unwrap()
}

#[test]
fn the_plan_reports_each_role() {
    let mut c = with(DAILY);
    c.engines.get_mut("ninfer").unwrap().vram_cap = Some(VramCap::Flag);
    let before = spec_of(&c, "dense-x2");
    let target = spec_of(&c, "daily");
    let restart = vec!["B".to_string()];
    let rows = super::startup::plan_roles(&c, "daily", &before, &target, &restart, &[]);
    let find = |card: &str, role: &str| {
        rows.iter()
            .find(|r| r.card == card && r.role == role)
            .unwrap_or_else(|| panic!("{card} {role}: {rows:#?}"))
    };
    assert_eq!(find("A", "llm").action, "keep");
    let b = find("B", "llm");
    assert_eq!(b.action, "restart");
    assert_eq!(b.before, "ninfer/4lane/dense");
    assert_eq!(b.after, "ninfer/2lane/small");
    assert_eq!(b.order, Some(1));
    let img = find("B", "image");
    assert_eq!(img.action, "start");
    assert_eq!(img.before, "off");
    assert_eq!(img.after, "comfyui/qimg");
    assert_eq!(img.order, Some(2), "ComfyUI can't be capped: last");
    assert_eq!(img.vram_gib, Some(14.0));
    assert!(c.card_roles(&c.layouts["daily"], "C").is_empty());

    // back: the image role goes away, the llm comes back
    let rows = super::startup::plan_roles(&c, "dense-x2", &target, &before, &restart, &[]);
    let b: Vec<_> = rows.iter().filter(|r| r.card == "B").collect();
    assert_eq!(b.len(), 1, "{b:#?}");
    assert_eq!(b[0].action, "restart");
}

#[test]
fn the_plan_stops_a_role_of_another_engine_and_keeps_standing_ones() {
    let mut c = with("");
    let e = c.engines.get_mut("comfyui").unwrap();
    e.lifecycle = Some(Lifecycle::Standing);
    e.memory_gib = Some(11.5);
    let before = spec_of(&c, "dense-x2");
    let target = spec_of(&c, "flash-x2");
    let restart = vec!["A".to_string(), "B".to_string()];
    let drift = vec![Drift {
        card: "A".into(),
        before: String::new(),
        after: String::new(),
        reason: "profile x -> y".into(),
    }];
    let rows = super::startup::plan_roles(&c, "flash-x2", &before, &target, &restart, &drift);
    let a: Vec<_> = rows.iter().filter(|r| r.card == "A").collect();
    assert_eq!(
        a.iter()
            .map(|r| (r.engine.as_str(), r.action.as_str()))
            .collect::<Vec<_>>(),
        [("strata", "start"), ("ninfer", "stop")]
    );
    let comfy = rows.iter().find(|r| r.engine == "comfyui").unwrap();
    assert_eq!((comfy.card.as_str(), comfy.action.as_str()), ("B", "keep"));
    assert!(comfy.keep && comfy.reason.contains("standing"));
    // an offline card: its running role stops, nothing starts
    let mut target = target;
    target.insert("B".into(), Running::off());
    let rows = super::startup::plan_roles(&c, "flash-x2", &before, &target, &restart, &[]);
    let b: Vec<_> = rows
        .iter()
        .filter(|r| r.card == "B" && !r.keep)
        .map(|r| r.action.as_str())
        .collect();
    assert_eq!(b, ["stop"]);
    // unchanged and not restarting: kept
    let same = spec_of(&c, "dense-x2");
    let rows = super::startup::plan_roles(&c, "dense-x2", &same, &same, &[], &[]);
    assert!(rows.iter().all(|r| r.action == "keep"), "{rows:#?}");
}

#[test]
fn a_plan_kept_before_roles_existed_still_reads() {
    // router.db keeps each job's plan as JSON
    let mut old = serde_json::to_value(crate::control_api::model::Plan::default()).unwrap();
    old.as_object_mut().unwrap().remove("roles");
    let p: crate::control_api::model::Plan = serde_json::from_value(old).unwrap();
    assert!(p.roles.is_empty());
}
