//! `/v1/video/generations` (video.rs) against fake ComfyUIs.

use std::net::SocketAddr;

use axum::Router;
use axum::body::Bytes;
use axum::routing::{get, post};
use serde_json::{Value, json};

use super::tests::{config, dead_port, image_config, router_for};
use super::video::{self, frames_for, plan, size, workflow};

async fn serve(app: Router) -> SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    a
}

/// Two servers with ComfyUI for video, and a Wan 2.2 TI2V 5B recipe.
fn video_config(comfy_a: u16, comfy_b: u16) -> String {
    format!(
        r#"
        version = 1
        [servers.deepthought]
        host = "127.0.0.1"
        [servers.spare]
        host = "127.0.0.1"
        [cards.C]
        server = "deepthought"
        gpu_uuid = "GPU-c"
        engines = {{ image = ["comfyui"], video = ["comfyui"] }}
        [cards.S1]
        server = "spare"
        gpu_uuid = "GPU-s"
        engines = {{ video = ["comfyui"] }}
        [engines.comfyui]
        driver = "external"
        port = {{ C = {comfy_a}, S1 = {comfy_b} }}
        [models.wan22-5b]
        kind = "video"
        arch = "wan22"
        primary = "comfyui"
        needs = ["wan-unet", "wan-te", "wan-vae"]
        aliases = ["wan", "wan2.2"]
        recipe = {{ steps = 12, fps = 16 }}
        [models.wan-unet]
        kind = "video"
        role = "diffusion"
        artifacts.comfyui = {{ file = "wan2.2_ti2v_5B-Q8_0.gguf" }}
        [models.wan-te]
        kind = "video"
        role = "text_encoder"
        artifacts.comfyui = {{ file = "umt5_xxl_fp8_e4m3fn_scaled.safetensors" }}
        [models.wan-vae]
        kind = "video"
        role = "vae"
        artifacts.comfyui = {{ file = "wan2.2_vae.safetensors" }}
        "#
    )
}

fn history(id: String, fail: bool) -> Value {
    if fail {
        let m = json!(["execution_error", {"exception_type": "OutOfMemoryError",
                                            "exception_message": "CUDA out of memory"}]);
        return json!({ id: {"status": {"status_str": "error", "messages": [m]}} });
    }
    let f = json!({"filename": "v.mp4", "subfolder": "abhoth-video", "type": "output"});
    json!({ id: {"status": {"status_str": "success"},
                 "outputs": {"11": {"images": [f], "animated": [true]}}} })
}

/// A ComfyUI that renders a fixed MP4 from the video workflow, or fails every job.
async fn fake_video_comfy(fail: bool) -> SocketAddr {
    serve(
        Router::new()
            .route(
                "/queue",
                get(|| async { axum::Json(json!({"queue_running": [], "queue_pending": []})) }),
            )
            .route(
                "/prompt",
                post(|body: Bytes| async move {
                    let v: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(v["prompt"]["11"]["class_type"], "SaveVideo");
                    assert_eq!(v["prompt"]["7"]["class_type"], "Wan22ImageToVideoLatent");
                    axum::Json(json!({"prompt_id": "v-1", "number": 1}))
                }),
            )
            .route(
                "/history/{id}",
                get(
                    move |axum::extract::Path(id): axum::extract::Path<String>| async move {
                        axum::Json(history(id, fail))
                    },
                ),
            )
            .route(
                "/view",
                get(|u: axum::http::Uri| async move {
                    assert!(u.query().unwrap().contains("filename=v.mp4"));
                    ([("content-type", "video/mp4")], b"MP4DATA".to_vec())
                }),
            ),
    )
    .await
}

#[test]
fn video_recipes_plan_sizes_and_frames() {
    let c = config(&video_config(1, 2));
    assert!(video::handles(&c));
    assert_eq!(
        video::default_recipe(&c).map(String::as_str),
        Some("wan22-5b")
    );
    let p = plan(&c, "wan22-5b").unwrap();
    assert_eq!(p.unet, "wan2.2_ti2v_5B-Q8_0.gguf");
    assert_eq!((p.steps, p.fps, p.cfg, p.shift), (12, 16, 5.0, 8.0));
    assert_eq!(p.frames, 81, "5 s at 16 fps, as 4k+1");
    assert_eq!(frames_for(5.0, 24), 121, "Wan 2.2 5B's usual 121");
    assert_eq!(frames_for(60.0, 24), 241, "capped at 10 s");
    assert_eq!(frames_for(0.0, 16), 17, "at least 1 s");
    assert_eq!(size(None), (832, 480));
    assert_eq!(size(Some("1080x1920")), (480, 832));
    assert_eq!(size(Some("512x512")), (640, 640));
    let wf = workflow(&p, "a cat surfing", "blurry", (832, 480), 77, 9);
    assert_eq!(wf["1"]["class_type"], "UnetLoaderGGUF");
    assert_eq!(wf["2"]["inputs"]["type"], "wan");
    assert_eq!(wf["7"]["inputs"]["length"], 77);
    assert_eq!(wf["8"]["inputs"]["steps"], 12);
    assert_eq!(wf["8"]["inputs"]["seed"], 9);
    assert_eq!(wf["10"]["inputs"]["fps"], 16);
    assert_eq!(wf["11"]["inputs"]["format"], "mp4");
    // the files it loads are the ones the raw-workflow check sees
    let files = super::comfy::workflow_files(json!({"prompt": wf}).to_string().as_bytes());
    assert!(
        files.contains(&"wan2.2_vae.safetensors".to_string()),
        "{files:?}"
    );
    // an image-only router has no video recipe
    assert!(!video::handles(&config(&image_config(1, 2))));
}

#[tokio::test]
async fn without_a_video_model_the_answer_is_no_video_engine_and_none_is_listed() {
    let comfy = fake_video_comfy(false).await;
    let d = tempfile::tempdir().unwrap();
    let (addr, _hub) = router_for(config(&image_config(comfy.port(), dead_port())), d.path()).await;
    let http = reqwest::Client::new();
    let r = http
        .post(format!("http://{addr}/v1/video/generations"))
        .json(&json!({"prompt": "a cat surfing"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 503);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["error"]["type"], video::NO_ENGINE, "{v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("no video engine")
    );
    let v: Value = http
        .get(format!("http://{addr}/v1/abhoth/engines?kind=video"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let kinds = v["kinds"].as_array().unwrap();
    assert!(
        kinds
            .iter()
            .all(|k| k["kind"] != "video" || k["choices"].as_array().is_none_or(|c| c.is_empty())),
        "{v}"
    );
    // a body without a prompt is still a 400
    let r = http
        .post(format!("http://{addr}/v1/video/generations"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
}

#[tokio::test]
async fn video_renders_fails_over_takes_auto_and_a_preference() {
    let bad = fake_video_comfy(true).await;
    let good = fake_video_comfy(false).await;
    let d = tempfile::tempdir().unwrap();
    let (addr, _hub) = router_for(config(&video_config(bad.port(), good.port())), d.path()).await;
    let http = reqwest::Client::new();
    let post = |body: Value, prefer: Option<&str>| {
        let mut rb = http
            .post(format!("http://{addr}/v1/video/generations"))
            .json(&body);
        if let Some(p) = prefer {
            rb = rb.header("x-abhoth-prefer", p);
        }
        rb.send()
    };
    // DeepThought first, its job fails, the spare renders it
    let r = post(
        json!({"model": "wan", "prompt": "a cat surfing", "seconds": 3}),
        None,
    )
    .await
    .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-abhoth-server"], "spare");
    assert_eq!(r.headers()["x-abhoth-failovers"], "1");
    assert!(r.headers().get("x-abhoth-model").is_none());
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["model"], "wan22-5b");
    assert_eq!(v["frames"], 49);
    assert_eq!(v["data"][0]["mime_type"], "video/mp4");
    assert_eq!(
        v["data"][0]["b64_json"],
        crate::control::ssh::b64_encode(b"MP4DATA")
    );
    // an unknown model is auto; a preference goes straight to the spare
    let r = post(json!({"model": "sora-2", "prompt": "x"}), Some("spare"))
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-abhoth-model"], "auto(sora-2)");
    assert_eq!(r.headers()["x-abhoth-preferred"], "hit");
    assert!(r.headers().get("x-abhoth-failovers").is_none());
    // pinned to DeepThought only (which fails every job): 500 naming the reason
    let r = post(json!({"model": "auto@deepthought", "prompt": "x"}), None)
        .await
        .unwrap();
    assert_eq!(r.status(), 500);
    let v: Value = r.json().await.unwrap();
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("OutOfMemoryError"),
        "{v}"
    );
    // an unknown model pinned stays an error
    let r = post(json!({"model": "sora-2@spare", "prompt": "x"}), None)
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
}

/// LTX-Video 2B distilled: one checkpoint (model and VAE) and T5; 8 steps at cfg 1, 8k+1
/// frames, 768x512, a tiled decode.
#[test]
fn an_ltx_video_recipe_builds_its_workflow() {
    let toml = r#"
        version = 1
        [servers.deepthought]
        host = "127.0.0.1"
        [cards.C]
        server = "deepthought"
        gpu_uuid = "GPU-c"
        engines = { image = ["comfyui"], video = ["comfyui"] }
        [engines.comfyui]
        driver = "external"
        port = { C = 1 }
        [models.ltxv-2b-distilled]
        kind = "video"
        arch = "ltxv"
        primary = "comfyui"
        needs = ["ltxv-2b-ckpt", "t5xxl-fp8"]
        aliases = ["ltx-video"]
        recipe = { default = true }
        [models.ltxv-2b-ckpt]
        kind = "video"
        role = "checkpoint"
        artifacts.comfyui = { file = "ltxv-2b-0.9.8-distilled.safetensors" }
        [models.t5xxl-fp8]
        kind = "video"
        role = "text_encoder"
        artifacts.comfyui = { file = "t5xxl_fp8_e4m3fn.safetensors" }
    "#;
    let c = config(toml);
    assert!(video::handles(&c));
    assert_eq!(
        video::default_recipe(&c).map(String::as_str),
        Some("ltxv-2b-distilled")
    );
    let p = plan(&c, "ltxv-2b-distilled").unwrap();
    assert_eq!(p.family, video::Family::Ltxv);
    assert_eq!(p.vae, p.unet, "the checkpoint's VAE");
    assert_eq!(
        p.files,
        vec![
            "ltxv-2b-0.9.8-distilled.safetensors",
            "t5xxl_fp8_e4m3fn.safetensors"
        ]
    );
    assert_eq!((p.steps, p.cfg, p.fps), (8, 1.0, 24));
    assert_eq!(p.frames, 121, "5 s at 24 fps, 8k+1");
    assert_eq!(video::frames_in(1.0, 24, 8), 25);
    assert_eq!(video::frames_in(60.0, 24, 8), 241);
    assert_eq!(video::size_in(None, p.family.sizes()), (768, 512));
    assert_eq!(
        video::size_in(Some("1080x1920"), p.family.sizes()),
        (512, 768)
    );
    let wf = workflow(&p, "a fox in snow", "blurry", (768, 512), 121, 7);
    assert_eq!(wf["1"]["class_type"], "CheckpointLoaderSimple");
    assert_eq!(wf["2"]["inputs"]["type"], "ltxv");
    assert_eq!(wf["5"]["class_type"], "LTXVConditioning");
    assert_eq!(wf["6"]["inputs"]["length"], 121);
    assert_eq!(wf["7"]["inputs"]["cfg"], 1.0);
    assert_eq!(wf["9"]["inputs"]["sigmas"], video::LTXV_SIGMAS);
    assert_eq!(wf["12"]["class_type"], "VAEDecodeTiled");
    assert_eq!(wf["12"]["inputs"]["vae"], json!(["1", 2]));
    assert_eq!(wf["14"]["class_type"], "SaveVideo");
    assert!(wf.get("15").is_none());
}
