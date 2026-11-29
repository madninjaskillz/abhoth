//! `x-abhoth-prefer` (prefer.rs) and `/v1/abhoth/engines` (choices.rs) against fake engines.

use std::sync::Arc;

use serde_json::{Value, json};

use super::place::{self, Want};
use super::prefer::{HINT, Hint, Prefer};
use super::tests::{
    config, dead_port, fake_comfy, image_config, keys, openai_speech_engine, router_for,
};
use crate::control::schema::{MediaApi, ModelKind};

#[test]
fn preference_hints_parse_strictly() {
    let p = Prefer::parse("deepthought").unwrap();
    assert_eq!(
        (p.server.as_str(), p.card, p.engine),
        ("deepthought", None, None)
    );
    let p = Prefer::parse(" nas/NAS-GPU0/chatterbox ").unwrap();
    assert_eq!(p.card.as_deref(), Some("NAS-GPU0"));
    assert_eq!(p.engine.as_deref(), Some("chatterbox"));
    let p = Prefer::parse("nas/*/kokoro").unwrap();
    assert_eq!((p.card, p.engine.as_deref()), (None, Some("kokoro")));
    assert_eq!(Prefer::parse("nas//kokoro").unwrap().card, None);
    let long = "s".repeat(65);
    let deep = format!("a/{}", "b/".repeat(150));
    for bad in [
        "",
        "*",
        "/C",
        "a/b/c/d",
        "../etc",
        "a/../x",
        "a/.hidden",
        "a b",
        "a/b c",
        "a@b",
        "x\u{0}",
        &long,
        &deep,
    ] {
        assert!(Prefer::parse(bad).is_none(), "{bad:?}");
    }
}

#[test]
fn a_hint_reorders_the_candidates_and_never_adds_one() {
    let c = config(&image_config(dead_port(), dead_port()));
    let want = Want {
        kinds: &[ModelKind::Image],
        apis: &[MediaApi::Comfyui],
        ..Default::default()
    };
    let none = |_: &str| None;
    assert_eq!(
        keys(&place::candidates(&c, &want, &none)),
        ["comfyui/C@deepthought", "comfyui/S1@spare"]
    );
    let run = |raw: &str, w: &Want| {
        let h = Arc::new(Hint::new(Some(raw)));
        let v = HINT.sync_scope(h.clone(), || place::candidates(&c, w, &none));
        (keys(&v), h)
    };
    let (v, h) = run("spare", &want);
    assert_eq!(v, ["comfyui/S1@spare", "comfyui/C@deepthought"]);
    assert_eq!(
        h.outcome(Some(("spare", "S1", "comfyui"))).as_deref(),
        Some("hit")
    );
    assert_eq!(
        h.outcome(Some(("deepthought", "C", "comfyui"))).as_deref(),
        Some("miss(down)")
    );
    let (v, h) = run("elsewhere/X/comfyui", &want);
    assert_eq!(v, ["comfyui/C@deepthought", "comfyui/S1@spare"]);
    assert_eq!(h.outcome(None).as_deref(), Some("miss(unavailable)"));
    // the pin wins: only DeepThought, and the hint says why it missed
    let pinned = Want {
        server: Some("deepthought"),
        ..want.clone()
    };
    let (v, h) = run("spare", &pinned);
    assert_eq!(v, ["comfyui/C@deepthought"]);
    assert_eq!(
        h.outcome(Some(("deepthought", "C", "comfyui"))).as_deref(),
        Some("miss(pinned)")
    );
    // a kind the preferred server does not serve
    let speech = Want {
        kinds: &[ModelKind::Tts],
        apis: &[MediaApi::OpenaiSpeech],
        ..Default::default()
    };
    let (v, h) = run("spare", &speech);
    assert!(v.is_empty());
    assert_eq!(h.outcome(None).as_deref(), Some("miss(unavailable)"));
    let h = Hint::new(Some("not a hint"));
    assert_eq!(h.outcome(None).as_deref(), Some("miss(invalid)"));
    assert_eq!(Hint::new(None).outcome(None), None);
}

/// Two ComfyUIs: DeepThought's card `c0` and `spare`'s card `s1` (their own names per test:
/// cooling and a render's claim are kept per engine, card and server, and tests run at once).
fn two_comfy_config(a: u16, b: u16, c0: &str, s1: &str) -> String {
    format!(
        r#"
        version = 1
        [servers.deepthought]
        host = "127.0.0.1"
        title = "DeepThought"
        [servers.spare]
        host = "127.0.0.1"
        [cards.{c0}]
        server = "deepthought"
        gpu_uuid = "GPU-c"
        engines = {{ image = ["comfyui"] }}
        [cards.{s1}]
        server = "spare"
        gpu_uuid = "GPU-s"
        engines = {{ image = ["comfyui"] }}
        [engines.comfyui]
        driver = "external"
        port = {{ {c0} = {a}, {s1} = {b} }}
        [models.qwen-image]
        kind = "image"
        arch = "qwen-image"
        primary = "comfyui"
        needs = ["unet", "te", "vae"]
        [models.unet]
        kind = "image"
        role = "diffusion"
        artifacts.comfyui = {{ file = "turbo-Q4_K_M.gguf" }}
        [models.te]
        kind = "image"
        role = "text_encoder"
        artifacts.comfyui = {{ file = "qwen3vl.safetensors" }}
        [models.vae]
        kind = "image"
        role = "vae"
        artifacts.comfyui = {{ file = "vae.safetensors" }}
        "#
    )
}

async fn render_with(
    http: &reqwest::Client,
    addr: std::net::SocketAddr,
    model: &str,
    prefer: Option<&str>,
) -> reqwest::Response {
    let mut rb = http
        .post(format!("http://{addr}/v1/images/generations"))
        .json(&json!({"model": model, "prompt": "a red cube"}));
    if let Some(p) = prefer {
        rb = rb.header("x-abhoth-prefer", p);
    }
    rb.send().await.unwrap()
}

fn hdr(r: &reqwest::Response, k: &str) -> Option<String> {
    r.headers().get(k).map(|v| v.to_str().unwrap().to_string())
}

#[tokio::test]
async fn images_honour_a_preference() {
    let a = fake_comfy(false).await;
    let b = fake_comfy(false).await;
    let d = tempfile::tempdir().unwrap();
    let (addr, _hub) = router_for(
        config(&two_comfy_config(a.port(), b.port(), "K1", "S7")),
        d.path(),
    )
    .await;
    let http = reqwest::Client::new();
    // router chosen: DeepThought first, no outcome header
    let r = render_with(&http, addr, "qwen-image", None).await;
    assert_eq!(r.status(), 200);
    assert_eq!(hdr(&r, "x-abhoth-server").as_deref(), Some("deepthought"));
    assert_eq!(hdr(&r, "x-abhoth-preferred"), None);
    // the choice is honoured, by server or by the full id
    for p in ["spare", "spare/S7/comfyui", "spare/*/comfyui"] {
        let r = render_with(&http, addr, "qwen-image", Some(p)).await;
        assert_eq!(r.status(), 200, "{p}");
        assert_eq!(hdr(&r, "x-abhoth-server").as_deref(), Some("spare"), "{p}");
        assert_eq!(hdr(&r, "x-abhoth-preferred").as_deref(), Some("hit"), "{p}");
    }
    // a bad hint is ignored (and said so); an unknown one misses
    let r = render_with(&http, addr, "qwen-image", Some("spare/../x")).await;
    assert_eq!(r.status(), 200);
    assert_eq!(hdr(&r, "x-abhoth-server").as_deref(), Some("deepthought"));
    assert_eq!(
        hdr(&r, "x-abhoth-preferred").as_deref(),
        Some("miss(invalid)")
    );
    let r = render_with(&http, addr, "qwen-image", Some("nowhere")).await;
    assert_eq!(hdr(&r, "x-abhoth-server").as_deref(), Some("deepthought"));
    assert_eq!(
        hdr(&r, "x-abhoth-preferred").as_deref(),
        Some("miss(unavailable)")
    );
    // `@server` stays the hard pin
    let r = render_with(&http, addr, "qwen-image@deepthought", Some("spare")).await;
    assert_eq!(hdr(&r, "x-abhoth-server").as_deref(), Some("deepthought"));
    assert_eq!(
        hdr(&r, "x-abhoth-preferred").as_deref(),
        Some("miss(pinned)")
    );
}

#[tokio::test]
async fn a_preferred_engine_that_is_down_falls_back_then_cools() {
    let a = fake_comfy(false).await;
    let dead = dead_port();
    let d = tempfile::tempdir().unwrap();
    let (addr, _hub) = router_for(
        config(&two_comfy_config(a.port(), dead, "K2", "P1")),
        d.path(),
    )
    .await;
    let http = reqwest::Client::new();
    let r = render_with(&http, addr, "qwen-image", Some("spare")).await;
    assert_eq!(r.status(), 200);
    assert_eq!(hdr(&r, "x-abhoth-server").as_deref(), Some("deepthought"));
    assert_eq!(hdr(&r, "x-abhoth-preferred").as_deref(), Some("miss(down)"));
    // it failed just now: not tried first again while it cools
    let r = render_with(&http, addr, "qwen-image", Some("spare")).await;
    assert_eq!(hdr(&r, "x-abhoth-server").as_deref(), Some("deepthought"));
    assert_eq!(
        hdr(&r, "x-abhoth-preferred").as_deref(),
        Some("miss(cooling)")
    );
    // the engine list shows it
    let v: Value = http
        .get(format!("http://{addr}/v1/abhoth/engines"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["header"], "x-abhoth-prefer");
    let kinds = v["kinds"].as_array().unwrap();
    assert_eq!(kinds.len(), 1, "{v}");
    assert_eq!(kinds[0]["kind"], "image");
    let ch = kinds[0]["choices"].as_array().unwrap();
    assert_eq!(ch.len(), 2);
    assert_eq!(ch[0]["id"], "deepthought/K2/comfyui");
    assert_eq!(ch[0]["label"], "ComfyUI on DeepThought (card K2)");
    assert_eq!(ch[0]["status"], "up");
    assert_eq!(ch[1]["id"], "spare/P1/comfyui");
    assert_eq!(ch[1]["label"], "ComfyUI on spare (card P1)");
    assert_eq!(ch[1]["status"], "cooling");
    let v: Value = http
        .get(format!("http://{addr}/v1/abhoth/engines?kind=tts"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["kinds"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn the_engine_list_marks_a_refusing_engine_down() {
    let a = fake_comfy(false).await;
    let d = tempfile::tempdir().unwrap();
    let (addr, _hub) = router_for(
        config(&two_comfy_config(a.port(), dead_port(), "K3", "P2")),
        d.path(),
    )
    .await;
    let v: Value = reqwest::get(format!("http://{addr}/v1/abhoth/engines?kind=image"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ch = v["kinds"][0]["choices"].as_array().unwrap();
    assert_eq!(ch[0]["status"], "up");
    assert_eq!(ch[1]["status"], "down");
}

#[tokio::test]
async fn speech_takes_a_preference_too() {
    // two speech engines on DeepThought's card D, each answering with its own tag
    let cb = openai_speech_engine("chatterbox").await;
    let ko = openai_speech_engine("kokoro").await;
    let toml_text = format!(
        r#"
        version = 1
        [servers.deepthought]
        host = "127.0.0.1"
        [cards.D]
        server = "deepthought"
        gpu_uuid = "GPU-d"
        engines = {{ tts = ["chatterbox", "kokoro"] }}
        [engines.chatterbox]
        driver = "external"
        port = {{ D = {} }}
        [engines.kokoro]
        driver = "external"
        port = {{ D = {} }}
        "#,
        cb.port(),
        ko.port()
    );
    let d = tempfile::tempdir().unwrap();
    let (addr, _hub) = router_for(config(&toml_text), d.path()).await;
    let http = reqwest::Client::new();
    for (prefer, want) in [
        ("deepthought/D/kokoro", "kokoro"),
        ("deepthought//chatterbox", "chatterbox"),
    ] {
        let r = http
            .post(format!("http://{addr}/v1/audio/speech"))
            .header("x-abhoth-prefer", prefer)
            .json(&json!({"input": "hi", "voice": "af"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(hdr(&r, "x-abhoth-engine").as_deref(), Some(want));
        assert_eq!(hdr(&r, "x-abhoth-preferred").as_deref(), Some("hit"));
        assert!(r.text().await.unwrap().starts_with(want));
    }
}
