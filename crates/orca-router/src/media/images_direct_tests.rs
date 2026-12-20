//! `/v1/images` on a direct model: an OpenAI-compatible image engine (Jeveration) next to
//! ComfyUI, strict by name, the fallback past a paused ComfyUI when no model is named.

use std::net::SocketAddr;

use axum::Router;
use axum::http::HeaderMap;
use axum::routing::post;
use serde_json::{Value, json};

use super::images::{Pick, choose, direct_answer, handles};
use super::tests::{config, dead_port, fake_comfy, router_for};
use crate::control::ssh::b64_encode;

const KEY: &str = "test-engine-key";

async fn serve(app: Router) -> SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    a
}

/// DeepThought's card C with ComfyUI (the qwen-image recipe) and Jeveration side by side.
fn jev_config(comfy: u16, jev: u16, key_file: &str) -> String {
    format!(
        r#"
        version = 1
        [servers.deepthought]
        host = "127.0.0.1"
        [secrets.engine_key]
        file = "{key_file}"
        [cards.C]
        server = "deepthought"
        gpu_uuid = "GPU-60e6e79a-c7f1-6f8a-111a-1f6ea200d0f5"
        vram_gib = 16.0
        engines = {{ image = ["comfyui", "jeveration"] }}
        [engines.comfyui]
        driver = "external"
        port = {{ C = {comfy} }}
        [engines.jeveration]
        title = "Jeveration (trial)"
        driver = "external"
        media_api = "openai-images"
        key = "secret:engine_key"
        port = {{ C = {jev} }}
        [models.qwen-image]
        kind = "image"
        arch = "qwen-image"
        primary = "comfyui"
        needs = ["unet", "te", "vae"]
        aliases = ["juggernaut"]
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
        [models.jeveration]
        title = "Jeveration 512 px (trial)"
        kind = "image"
        primary = "jeveration"
        servers = ["deepthought"]
        aliases = ["jeveration-512"]
        artifacts.jeveration = {{ file = "jeveration.pt", served_id = "jeveration" }}
        "#
    )
}

/// A Jeveration API: wants the engine key, answers `n` images (`"<kind>:<i>"` as the bytes).
async fn fake_jev() -> SocketAddr {
    let answer = |kind: &'static str| {
        move |h: HeaderMap, body: axum::body::Bytes| async move {
            if h.get("authorization").and_then(|v| v.to_str().ok())
                != Some(&format!("Bearer {KEY}"))
            {
                return (
                    axum::http::StatusCode::UNAUTHORIZED,
                    axum::Json(json!({"error": {"message": "Invalid or missing Bearer API key"}})),
                );
            }
            let ct = h["content-type"].to_str().unwrap().to_string();
            let n = if kind == "edit" {
                assert!(ct.starts_with("multipart/form-data"), "{ct}");
                assert!(
                    body.windows(5).any(|w| w == b"IMAGE"),
                    "the picture is forwarded"
                );
                1
            } else {
                let v: Value = serde_json::from_slice(&body).unwrap();
                v["n"].as_u64().unwrap_or(1)
            };
            let data: Vec<Value> = (0..n)
                .map(|i| json!({"b64_json": b64_encode(format!("{kind}:{i}").as_bytes())}))
                .collect();
            (
                axum::http::StatusCode::OK,
                axum::Json(
                    json!({"created": 1, "model": "jeveration", "size": "512x512",
                                  "data": data}),
                ),
            )
        }
    };
    serve(
        Router::new()
            .route("/v1/images/generations", post(answer("gen")))
            .route("/v1/images/edits", post(answer("edit"))),
    )
    .await
}

fn key_file(d: &std::path::Path) -> String {
    let p = d.join("engine_key");
    std::fs::write(&p, format!("{KEY}\n")).unwrap();
    p.to_string_lossy().replace('\\', "/")
}

#[test]
fn the_config_shape_parses_and_validates() {
    let d = tempfile::tempdir().unwrap();
    let c = config(&jev_config(1, 2, &key_file(d.path())));
    assert_eq!(
        super::place::api_of(&c, "jeveration"),
        Some(crate::control::schema::MediaApi::OpenaiImages)
    );
    let errors: Vec<_> = crate::control::validate::validate(&c)
        .into_iter()
        .filter(|i| i.level == crate::control::validate::Level::Error)
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(handles(&c));
    // a direct model alone (no ComfyUI recipe at all) is enough for the router to render
    let mut only = c.clone();
    only.models.retain(|k, _| k == "jeveration");
    only.engines.shift_remove("comfyui");
    assert!(handles(&only));
    let (picks, r) = choose(&only, None).unwrap();
    assert_eq!(
        (picks.len(), picks[0].model(), r.as_deref()),
        (1, "jeveration", Some("(default)"))
    );
}

#[test]
fn names_are_strict_and_the_default_falls_through_to_direct_models() {
    let d = tempfile::tempdir().unwrap();
    let mut c = config(&jev_config(1, 2, &key_file(d.path())));
    let models = |name: Option<&str>, c: &crate::control::schema::ControlConfig| {
        let (p, r) = choose(c, name).unwrap();
        (
            p.iter().map(|p| p.model().to_string()).collect::<Vec<_>>(),
            r,
        )
    };
    // no model, auto or an unknown one: ComfyUI's default recipe, then Jeveration
    assert_eq!(
        models(None, &c),
        (
            vec!["qwen-image".into(), "jeveration".into()],
            Some("(default)".into())
        )
    );
    assert_eq!(
        models(Some("dall-e-3"), &c),
        (
            vec!["qwen-image".into(), "jeveration".into()],
            Some("dall-e-3".into())
        )
    );
    // by name or alias: that one only
    assert_eq!(
        models(Some("Jeveration-512"), &c),
        (vec!["jeveration".into()], None)
    );
    assert_eq!(
        models(Some("juggernaut"), &c),
        (vec!["qwen-image".into()], None)
    );
    let (p, _) = choose(&c, Some("jeveration")).unwrap();
    assert!(matches!(&p[0], Pick::Direct(d) if d.edits));
    // `recipe.default` on the direct model puts it first, ComfyUI after it
    c.models.get_mut("jeveration").unwrap().recipe = Some(crate::control::schema::Recipe {
        default: true,
        edits: Some(false),
        ..Default::default()
    });
    assert_eq!(
        models(None, &c).0,
        vec!["jeveration".to_string(), "qwen-image".into()]
    );
    let (p, _) = choose(&c, Some("jeveration")).unwrap();
    assert!(!p[0].edits());
    // a component stays no model to ask for: the default
    assert_eq!(models(Some("vae"), &c).0[0], "jeveration");
}

#[test]
fn the_engine_answer_is_mapped_like_a_comfyui_render() {
    let body = json!({"created": 5, "model": "x", "size": "512x512", "note": "512 only",
                      "data": [{"b64_json": "QQ=="}, {"b64_json": "Qg=="}]});
    let v = direct_answer("jeveration", "deepthought", body.to_string().as_bytes()).unwrap();
    assert_eq!(v["model"], "jeveration");
    assert_eq!(v["backend"], "deepthought");
    assert_eq!(v["created"], 5);
    assert_eq!(v["size"], "512x512");
    assert_eq!(v["data"].as_array().unwrap().len(), 2);
    assert!(direct_answer("j", "s", br#"{"data": []}"#).is_err());
    assert!(direct_answer("j", "s", b"<html>").is_err());
}

#[tokio::test]
async fn a_paused_comfyui_falls_through_to_jeveration() {
    let jev = fake_jev().await;
    let d = tempfile::tempdir().unwrap();
    let c = config(&jev_config(dead_port(), jev.port(), &key_file(d.path())));
    let (addr, _hub) = router_for(c, d.path()).await;
    let http = reqwest::Client::new();
    let gen_ = |body: Value| {
        http.post(format!("http://{addr}/v1/images/generations"))
            .json(&body)
            .send()
    };
    // no model: ComfyUI does not answer, Jeveration renders it
    let r = gen_(json!({"prompt": "a red cube", "n": 1, "response_format": "b64_json"}))
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-abhoth-engine"], "jeveration");
    assert_eq!(r.headers()["x-abhoth-card"], "C");
    assert_eq!(r.headers()["x-abhoth-failovers"], "1");
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["model"], "jeveration");
    assert_eq!(v["data"][0]["b64_json"], b64_encode(b"gen:0"));
    // by name, n = 2: straight there
    let r = gen_(json!({"prompt": "two cats", "model": "jeveration", "n": 2}))
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.headers().get("x-abhoth-failovers").is_none());
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["data"].as_array().unwrap().len(), 2);
    // ComfyUI's recipe by name stays ComfyUI's: no fallback
    let r = gen_(json!({"prompt": "x", "model": "qwen-image"}))
        .await
        .unwrap();
    assert_eq!(r.status(), 503);
    // an edit (multipart, as image_edit sends it)
    let form = reqwest::multipart::Form::new()
        .part(
            "image",
            reqwest::multipart::Part::bytes(b"IMAGE bytes".to_vec())
                .file_name("in.png")
                .mime_str("image/png")
                .unwrap(),
        )
        .text("prompt", "as a watercolor")
        .text("n", "1")
        .text("response_format", "b64_json");
    let r = http
        .post(format!("http://{addr}/v1/images/edits"))
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-abhoth-engine"], "jeveration");
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["data"][0]["b64_json"], b64_encode(b"edit:0"));
}

#[tokio::test]
async fn comfyui_goes_first_when_it_answers() {
    let jev = fake_jev().await;
    let comfy = fake_comfy(false).await;
    let d = tempfile::tempdir().unwrap();
    let c = config(&jev_config(comfy.port(), jev.port(), &key_file(d.path())));
    let (addr, _hub) = router_for(c, d.path()).await;
    let http = reqwest::Client::new();
    let r = http
        .post(format!("http://{addr}/v1/images/generations"))
        .json(&json!({"prompt": "a red cube"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-abhoth-engine"], "comfyui");
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["model"], "qwen-image");
    // x-abhoth-prefer picks Jeveration's model for an unnamed request
    let r = http
        .post(format!("http://{addr}/v1/images/generations"))
        .header("x-abhoth-prefer", "deepthought/C/jeveration")
        .json(&json!({"prompt": "a red cube"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-abhoth-engine"], "jeveration");
}

#[tokio::test]
async fn a_wrong_engine_key_is_a_failure_not_an_answer() {
    let jev = fake_jev().await;
    let d = tempfile::tempdir().unwrap();
    let kf = d.path().join("wrong_key");
    std::fs::write(&kf, "not-the-key").unwrap();
    let c = config(&jev_config(
        dead_port(),
        jev.port(),
        &kf.to_string_lossy().replace('\\', "/"),
    ));
    let (addr, _hub) = router_for(c, d.path()).await;
    let r = reqwest::Client::new()
        .post(format!("http://{addr}/v1/images/generations"))
        .json(&json!({"prompt": "x", "model": "jeveration"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 503);
    let v: Value = r.json().await.unwrap();
    assert!(
        v["error"]["message"].as_str().unwrap().contains("401"),
        "{v}"
    );
}
