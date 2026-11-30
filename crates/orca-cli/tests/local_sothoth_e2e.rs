//! The local Sothoth end to end (LOCAL-ENGINES.md section 4, D156 phase 6): a desktop with two
//! fake local LLM servers and a fake ComfyUI on this PC, no router configured. The machine
//! starts its local Sothoth; this PC's supervisor joins it as a bridge; chat fails over between
//! the two LLM servers; a media preference hits and misses; `generate_image` renders through
//! the router's ComfyUI workflow (a PC engine the media tools used to refuse); an unknown image
//! model is placed as `auto`; and the gateway takes calls with this process's key only.
//!
//! Its own test binary: the machine registers process-wide state (the media tools' Local
//! Engines, the local Sothoth), so nothing else may run beside it.
#![cfg(all(feature = "bridge", feature = "router", feature = "image"))]

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::routing::{get, post};
use orca_abstractions::{Tool, ToolContext};
use orca_cli::machine::Machine;
use serde_json::{Value, json};

async fn serve(app: Router) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let h = tokio::spawn(async move {
        let _ = axum::serve(l, app).await;
    });
    (addr, h)
}

/// An OpenAI-style LLM server that says its name, and counts what it served.
async fn fake_llm(
    name: &'static str,
    hits: Arc<AtomicUsize>,
) -> (u16, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route(
            "/v1/models",
            get(|| async { axum::Json(json!({"object": "list", "data": [{"id": "m"}]})) }),
        )
        .route(
            "/v1/chat/completions",
            post(move |b: Bytes| {
                let hits = hits.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let v: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
                    axum::Json(json!({
                        "id": "x", "object": "chat.completion", "model": v["model"],
                        "choices": [{"index": 0, "finish_reason": "stop",
                                     "message": {"role": "assistant", "content": format!("from {name}")}}],
                    }))
                }
            }),
        );
    let (a, h) = serve(app).await;
    (a.port(), h)
}

fn history(id: String) -> Value {
    let img = json!({"filename": "o.png", "subfolder": "", "type": "output"});
    json!({ id: {"status": {"status_str": "success"}, "outputs": {"12": {"images": [img]}}} })
}

/// A ComfyUI that renders a fixed PNG for any workflow.
async fn fake_comfy(prompts: Arc<AtomicUsize>) -> u16 {
    let app = Router::new()
        .route(
            "/queue",
            get(|| async { axum::Json(json!({"queue_running": [], "queue_pending": []})) }),
        )
        .route(
            "/system_stats",
            get(|| async { axum::Json(json!({"system": {}, "devices": []})) }),
        )
        .route(
            "/prompt",
            post(move |body: Bytes| {
                let prompts = prompts.clone();
                async move {
                    let v: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(v["prompt"]["12"]["class_type"], "SaveImage");
                    prompts.fetch_add(1, Ordering::SeqCst);
                    axum::Json(json!({"prompt_id": "p-1", "number": 1}))
                }
            }),
        )
        .route(
            "/history/{id}",
            get(
                |axum::extract::Path(id): axum::extract::Path<String>| async move {
                    axum::Json(history(id))
                },
            ),
        )
        .route(
            "/view",
            get(|| async { ([("content-type", "image/png")], b"PNGDATA".to_vec()) }),
        );
    serve(app).await.0.port()
}

fn slash(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// The machine folder of a PC with a ComfyUI (an external engine on its CPU card, with the
/// Qwen-Image recipe), two unmanaged LLM servers (the migrated LLM server, Engine default, and
/// LM Studio B, both serving `m`), and config.json in Local Engines mode (blank connection).
fn make_home(home: &Path, a: u16, b: u16, comfy: u16) {
    let m = home.join("machine");
    std::fs::create_dir_all(m.join("state")).unwrap();
    std::fs::write(
        home.join("config.json"),
        json!({"lmStudio": {"baseUrl": format!("http://127.0.0.1:{a}/v1"), "apiKey": "lm-studio",
                            "models": ["m"]}})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        home.join("desktop.json"),
        json!({"bridgeMode": false}).to_string(),
    )
    .unwrap();
    let toml = format!(
        r#"version = 1

[router]
id = "machine"
listen = "127.0.0.1:0"
state_dir = "{state}"

[control]
enabled = false

[inventory]
version = 1

[servers.testpc]
title = "Test PC"
host = "127.0.0.1"
exec = "local"
model_dir = "{models}"

[cards.CPU]
server = "testpc"
device = "cpu"
label = "CPU"
ram_gib = 32.0
managed = true
engines = {{ image = ["comfyui"] }}

[engines.comfyui]
driver = "external"
media_api = "comfyui"
port = {{ CPU = {comfy} }}

[engines.comfyui.health]
path = "/queue"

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
"#,
        state = slash(&m.join("state")),
        models = slash(&home.join("models")),
    );
    std::fs::write(m.join("router.toml"), toml).unwrap();
    std::fs::write(m.join("router.json"), orca_router::init::render_json()).unwrap();
    std::fs::write(m.join("engines.toml"), "").unwrap();
    std::fs::write(m.join("share.json"), "{}").unwrap();
    std::fs::write(
        m.join("endpoints.json"),
        json!({
            "endpoints": {
                "llm-server": {"title": "LLM server", "group": "unmanaged", "kind": "llm",
                               "url": format!("http://127.0.0.1:{a}/v1"), "api": "openai", "models": []},
                "lm-b": {"title": "LM Studio B", "group": "unmanaged", "kind": "llm",
                         "url": format!("http://127.0.0.1:{b}/v1"), "api": "openai", "models": ["m"]},
            },
            "migrated": ["llm-server", "providers", "image-server"],
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        m.join("tools.json"),
        json!({"exposed": {"comfyui": true}, "defaults": {"image": "comfyui"}}).to_string(),
    )
    .unwrap();
}

fn desktop(home: &Path) -> orca_core::config::DesktopConfig {
    orca_cli::machine::desktop_config(home)
}

async fn until<F: Fn() -> bool>(what: &str, f: F) {
    for _ in 0..200 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pc_with_no_router_routes_its_own_engines_through_the_local_sothoth() {
    let (hits_a, hits_b, prompts) = (
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
    );
    let (a, server_a) = fake_llm("A", hits_a.clone()).await;
    let (b, _server_b) = fake_llm("B", hits_b.clone()).await;
    let comfy = fake_comfy(prompts.clone()).await;
    let d = tempfile::tempdir().unwrap();
    let home = d.path();
    make_home(home, a, b, comfy);
    let m: Arc<Machine> = Machine::open(home, desktop).await.unwrap();
    let s = m
        .local_sothoth()
        .expect("the local Sothoth runs in Local Engines mode");
    let e = s.embedded();
    assert_eq!(orca_core::local_sothoth::get(), Some(e.clone()));
    assert!(e.base.starts_with("http://127.0.0.1:"), "{}", e.base);
    // this PC's supervisor joins it as a bridge
    until("the PC's bridge", || {
        s.status()["bridge"]["connected"] == true
    })
    .await;

    let http = reqwest::Client::new();
    let root = e.root();
    // only this process's key gets in, and there are no admin pages
    let r = http.get(format!("{root}/v1/models")).send().await.unwrap();
    assert_eq!(r.status(), 401);
    let r = http
        .get(format!("{root}/v1/models"))
        .bearer_auth("someone-elses-key")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    let r = http
        .get(format!("{root}/admin/api/inventory"))
        .bearer_auth(&e.key)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);

    // /v1/models: `m` (the Engine default server's, from config.json and its /models, and B's)
    let v: Value = http
        .get(format!("{}/models", e.base))
        .bearer_auth(&e.key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["id"].as_str())
        .collect();
    // and `auto` (the router picks a live one), last
    assert_eq!(ids, vec!["m", "auto"], "{v}");

    // chat: both servers take requests for `m`
    let chat = |http: reqwest::Client| {
        let (base, key) = (e.base.clone(), e.key.clone());
        async move {
            http.post(format!("{base}/chat/completions"))
                .bearer_auth(key)
                .json(&json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]}))
                .send()
                .await
                .unwrap()
        }
    };
    for _ in 0..6 {
        let r = chat(http.clone()).await;
        assert_eq!(r.status(), 200);
    }
    assert_eq!(
        hits_a.load(Ordering::SeqCst) + hits_b.load(Ordering::SeqCst),
        6
    );
    // A goes away: every request fails over to B
    server_a.abort();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let before_b = hits_b.load(Ordering::SeqCst);
    for _ in 0..4 {
        let r = chat(http.clone()).await;
        assert_eq!(r.status(), 200);
        let v: Value = r.json().await.unwrap();
        assert_eq!(v["choices"][0]["message"]["content"], "from B", "{v}");
    }
    assert_eq!(hits_b.load(Ordering::SeqCst), before_b + 4);

    // a media preference: a hit on this PC's ComfyUI, a miss for a server it doesn't have
    let image = |prefer: &'static str, model: &'static str| {
        let (base, key, http) = (e.base.clone(), e.key.clone(), http.clone());
        async move {
            http.post(format!("{base}/images/generations"))
                .bearer_auth(key)
                .header("x-abhoth-prefer", prefer)
                .json(&json!({"model": model, "prompt": "a red cube", "size": "1024x1024"}))
                .send()
                .await
                .unwrap()
        }
    };
    let r = image("testpc//comfyui", "qwen-image").await;
    assert_eq!(r.status(), 200, "{:?}", r.text().await);
    let r = image("testpc//comfyui", "qwen-image").await;
    assert_eq!(r.headers()["x-abhoth-preferred"], "hit");
    assert_eq!(r.headers()["x-abhoth-server"], "testpc");
    let r = image("elsewhere", "qwen-image").await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-abhoth-preferred"], "miss(unavailable)");
    // an image model it doesn't have is placed as auto (the default recipe)
    assert_eq!(r.headers().get("x-abhoth-model"), None);
    let r = image("testpc", "no-such-model").await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-abhoth-model"], "auto(no-such-model)");

    // the agent's generate_image in Local Engines mode: through the local Sothoth, to the PC's
    // ComfyUI (a workflow engine the image tools refused before), the default engine preferred
    let lm = orca_core::config::LmStudioConfig::default();
    let tool = orca_tools_image::generate::GenerateImageTool::new(
        orca_core::config::ImageGenerationConfig::default(),
        None,
    )
    .with_connection(&lm);
    let out = home.join("out.png");
    let before = prompts.load(Ordering::SeqCst);
    let r = tool
        .execute(
            &json!({"prompt": "a red cube", "save_path": slash(&out)}),
            &ToolContext::new(home),
        )
        .await;
    assert!(!r.is_error, "{}", r.content);
    assert_eq!(std::fs::read(&out).unwrap(), b"PNGDATA");
    assert!(r.content.contains("Served by: "), "{}", r.content);
    assert!(r.content.contains("testpc"), "{}", r.content);
    assert!(r.content.contains("hit"), "{}", r.content);
    assert_eq!(prompts.load(Ordering::SeqCst), before + 1);

    // /api/machine/v1 is a pass-through to it
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/api/machine/v1/chat/completions")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            json!({"model": "m", "messages": []}).to_string(),
        ))
        .unwrap();
    let r = m.handle(req).await;
    assert_eq!(r.status(), 200);

    // and its requests are logged
    let log = std::fs::read_to_string(home.join("machine/sothoth/requests.jsonl")).unwrap();
    assert!(log.lines().count() >= 10, "{log}");

    // the connection goes to a Sothoth Router: it stops
    std::fs::write(
        home.join("config.json"),
        json!({"lmStudio": {"baseUrl": "http://router.invalid:8010/v1", "connection": "router",
                            "models": ["m"]}})
        .to_string(),
    )
    .unwrap();
    m.tick().await;
    assert!(m.local_sothoth().is_none());
    assert_eq!(orca_core::local_sothoth::get(), None);
}
