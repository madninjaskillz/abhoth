//! `make_video` in router mode: it posts to the Sothoth Router's `/video/generations` with the
//! router key, saves the MP4 out of `b64_json`, and passes on the router's "no video engine".

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::http::HeaderMap;
use axum::routing::post;
use orca_abstractions::{Tool, ToolContext};
use orca_core::config::LmStudioConfig;
use orca_tools_image::MakeVideoTool;
use orca_tools_image::media::video_bytes;
use serde_json::{Value, json};

type Seen = Arc<Mutex<Vec<(String, Value)>>>;

async fn router(seen: Seen, has_engine: bool) -> SocketAddr {
    let app = Router::new().route(
        "/v1/video/generations",
        post(move |h: HeaderMap, b: Bytes| {
            let seen = seen.clone();
            async move {
                let auth = h
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                seen.lock()
                    .unwrap()
                    .push((auth, serde_json::from_slice(&b).unwrap()));
                if has_engine {
                    (
                        axum::http::StatusCode::OK,
                        [
                            ("x-abhoth-server", "deepthought"),
                            ("x-abhoth-card", "C"),
                            ("x-abhoth-engine", "comfyui"),
                        ],
                        json!({"model": "wan22-5b",
                               "data": [{"b64_json": "TVA0REFUQQ==", "mime_type": "video/mp4"}]})
                        .to_string(),
                    )
                } else {
                    (
                        axum::http::StatusCode::SERVICE_UNAVAILABLE,
                        [
                            ("x-abhoth-server", ""),
                            ("x-abhoth-card", ""),
                            ("x-abhoth-engine", ""),
                        ],
                        json!({"error": {"message": "no video engine: this router has no video model",
                                         "type": "no_video_engine"}})
                        .to_string(),
                    )
                }
            }
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    a
}

fn lm(a: SocketAddr) -> LmStudioConfig {
    LmStudioConfig {
        connection: Some("router".into()),
        base_url: format!("http://{a}/v1"),
        api_key: "test-router-key".into(),
        ..LmStudioConfig::default()
    }
}

#[tokio::test]
async fn make_video_goes_to_the_router_and_saves_the_mp4() {
    let seen: Seen = Default::default();
    let a = router(seen.clone(), true).await;
    let work = tempfile::tempdir().unwrap();
    let ctx = ToolContext::new(work.path());
    let out = work.path().join("clip.mp4").display().to_string();
    let r = MakeVideoTool { lm: lm(a) }
        .execute(
            &json!({"prompt": "a fox in the snow", "seconds": 30, "size": "720x1280",
                    "save_path": out}),
            &ctx,
        )
        .await;
    assert!(!r.is_error, "{}", r.content);
    assert!(r.content.starts_with("Video saved: "), "{}", r.content);
    assert_eq!(
        std::fs::read(work.path().join("clip.mp4")).unwrap(),
        b"MP4DATA"
    );
    let s = seen.lock().unwrap().clone();
    assert_eq!(s[0].0, "Bearer test-router-key");
    assert_eq!(
        s[0].1,
        json!({"prompt": "a fox in the snow", "seconds": 10, "size": "720x1280"}),
        "seconds are capped at 10"
    );
}

#[tokio::test]
async fn without_a_video_engine_the_tool_says_so() {
    let a = router(Default::default(), false).await;
    let work = tempfile::tempdir().unwrap();
    let r = MakeVideoTool { lm: lm(a) }
        .execute(&json!({"prompt": "x"}), &ToolContext::new(work.path()))
        .await;
    assert!(r.is_error);
    assert!(r.content.contains("no video engine"), "{}", r.content);
}

#[test]
fn video_bytes_reads_b64_json() {
    assert_eq!(
        video_bytes(br#"{"data":[{"b64_json":"TVA0"}]}"#).unwrap(),
        b"MP4"
    );
    assert!(video_bytes(b"{}").is_err());
    assert!(video_bytes(b"not json").is_err());
}
