//! End to end: the agent's `generate_image` tool, with the user's image engine preference
//! (`orca_core::engine_prefs`), through a Sothoth Router with two fake ComfyUIs. The choice is
//! honoured, and when the chosen one is down the router falls back and says so.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::Bytes;
use axum::routing::{get, post};
use orca_abstractions::{Tool, ToolContext};
use orca_core::config::ImageGenerationConfig;
use orca_core::engine_prefs;
use orca_router::bridges::Hub;
use orca_router::config::{RouterConfig, Snapshot};
use orca_router::control::schema::ControlConfig;
use orca_tools_image::GenerateImageTool;
use serde_json::{Value, json};

async fn serve(app: Router) -> SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(l, app.into_make_service_with_connect_info::<SocketAddr>())
            .await
            .unwrap()
    });
    a
}

/// A ComfyUI that renders a fixed PNG and counts its prompts.
async fn fake_comfy(prompts: Arc<AtomicUsize>) -> SocketAddr {
    let img = json!({"filename": "o.png", "subfolder": "", "type": "output"});
    serve(
        Router::new()
            .route(
                "/queue",
                get(|| async { axum::Json(json!({"queue_running": [], "queue_pending": []})) }),
            )
            .route(
                "/prompt",
                post(move |_b: Bytes| {
                    let n = prompts.clone();
                    async move {
                        n.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({"prompt_id": "p-1", "number": 1}))
                    }
                }),
            )
            .route(
                "/history/{id}",
                get(move || {
                    let img = img.clone();
                    async move {
                        axum::Json(json!({"p-1": {"status": {"status_str": "success"},
                                                   "outputs": {"12": {"images": [img]}}}}))
                    }
                }),
            )
            .route(
                "/view",
                get(|| async { ([("content-type", "image/png")], b"PNGDATA".to_vec()) }),
            ),
    )
    .await
}

fn config(a: u16, b: u16) -> ControlConfig {
    toml::from_str(&format!(
        r#"
        version = 1
        [servers.deepthought]
        host = "127.0.0.1"
        [servers.spare]
        host = "127.0.0.1"
        [cards.C]
        server = "deepthought"
        gpu_uuid = "GPU-c"
        engines = {{ image = ["comfyui"] }}
        [cards.S1]
        server = "spare"
        gpu_uuid = "GPU-s"
        engines = {{ image = ["comfyui"] }}
        [engines.comfyui]
        driver = "external"
        port = {{ C = {a}, S1 = {b} }}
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
    ))
    .unwrap()
}

async fn router(c: ControlConfig, dir: &std::path::Path) -> SocketAddr {
    let st = orca_router::state::AppState::new(
        Snapshot::build(RouterConfig::default(), None).unwrap(),
        None,
    );
    st.bridges.set(Hub::new(dir, Arc::new(c))).ok();
    serve(orca_router::server::app(
        st,
        orca_router::server::Mode::Gateway,
    ))
    .await
}

fn tool(router: SocketAddr) -> GenerateImageTool {
    GenerateImageTool::new(
        ImageGenerationConfig {
            enabled: true,
            base_url: format!("http://{router}/v1"),
            model: Some("qwen-image".into()),
            timeout_seconds: 30,
            ..Default::default()
        },
        None,
    )
}

fn prefer(kind: &str, hint: Option<&str>) {
    let mut ch = std::collections::BTreeMap::new();
    ch.insert(kind.to_string(), hint.map(str::to_string));
    engine_prefs::update(&ch).unwrap();
}

#[tokio::test]
async fn the_image_tool_sends_the_users_engine_choice_and_falls_back() {
    let home = tempfile::tempdir().unwrap();
    engine_prefs::init(home.path());
    let work = tempfile::tempdir().unwrap();
    let ctx = ToolContext::new(work.path());
    let (na, nb) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let a = fake_comfy(na.clone()).await;
    let b = fake_comfy(nb.clone()).await;
    let d = tempfile::tempdir().unwrap();
    let r = router(config(a.port(), b.port()), d.path()).await;
    let t = tool(r);
    let args = |name: &str| json!({"prompt": "a cube", "save_path": work.path().join(name).display().to_string()});

    // Router chosen: DeepThought
    let res = t.execute(&args("1.png"), &ctx).await;
    assert!(!res.is_error, "{}", res.content);
    assert!(
        res.content
            .contains("Served by: comfyui on deepthought, card C"),
        "{}",
        res.content
    );
    assert!(!res.content.contains("preferred"), "{}", res.content);
    assert_eq!(
        (na.load(Ordering::SeqCst), nb.load(Ordering::SeqCst)),
        (1, 0)
    );

    // the user picks spare's ComfyUI: honoured
    prefer("image", Some("spare/S1/comfyui"));
    let res = t.execute(&args("2.png"), &ctx).await;
    assert!(!res.is_error, "{}", res.content);
    assert!(
        res.content
            .contains("Served by: comfyui on spare, card S1 (preferred: hit)"),
        "{}",
        res.content
    );
    assert_eq!(
        std::fs::read(work.path().join("2.png")).unwrap(),
        b"PNGDATA"
    );
    assert_eq!(nb.load(Ordering::SeqCst), 1);

    // the chosen one goes down: the router falls back to DeepThought and says why
    let dead = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let d2 = tempfile::tempdir().unwrap();
    let r2 = router(config(a.port(), dead), d2.path()).await;
    let res = tool(r2).execute(&args("3.png"), &ctx).await;
    assert!(!res.is_error, "{}", res.content);
    assert!(
        res.content
            .contains("Served by: comfyui on deepthought, card C (preferred: miss(down)"),
        "{}",
        res.content
    );

    // the engine list a client builds its dropdown from
    let v: Value = reqwest::get(format!("http://{r}/v1/abhoth/engines?kind=image"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = v["kinds"][0]["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["deepthought/C/comfyui", "spare/S1/comfyui"]);

    // back to Router chosen: no hint is sent
    prefer("image", None);
    let res = t.execute(&args("4.png"), &ctx).await;
    assert!(!res.content.contains("preferred"), "{}", res.content);
}
