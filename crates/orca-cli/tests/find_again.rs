//! Detect by process and "Find again" through the machine API (LOCAL-ENGINES.md): an engine
//! Detect found keeps its process, and Find again moves it to the port that process listens on
//! now. Its own test binary: Find again probes every port this test process listens on, so no
//! other test's stand-ins may share the process.
#![cfg(all(feature = "bridge", feature = "router"))]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request};
use axum::routing::get;
use orca_cli::machine::Machine;
use serde_json::{Value, json};

async fn call(m: &Arc<Machine>, method: Method, path: &str, body: Value) -> (u16, Value) {
    let req = Request::builder()
        .method(method)
        .uri(format!("/api/machine/{path}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let r = m.handle(req).await;
    let s = r.status().as_u16();
    let b = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn find_again_moves_a_detected_engine_to_the_port_its_process_listens_on() {
    // a ComfyUI stand-in in this test process, on a random port (its process: this test binary)
    let app = axum::Router::new().route(
        "/system_stats",
        get(|| async { axum::Json(json!({"system": {}})) }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let me = std::env::current_exe().unwrap();
    let process = me.file_name().unwrap().to_string_lossy().to_string();
    let gone = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };

    let d = tempfile::tempdir().unwrap();
    let home = d.path();
    std::fs::write(
        home.join("desktop.json"),
        json!({"bridgeMode": false}).to_string(),
    )
    .unwrap();
    let m: Arc<Machine> = Machine::open(home, orca_cli::machine::desktop_config)
        .await
        .unwrap();
    let ep = json!({"title": "ComfyUI (Comfy Desktop)", "kind": "image", "api": "comfyui",
                    "url": format!("http://127.0.0.1:{gone}"),
                    "findBy": {"process": process, "path": "/system_stats", "needs": "system"}});
    let (s, v) = call(&m, Method::PUT, "endpoints/comfy", json!({"endpoint": ep})).await;
    assert_eq!(s, 200, "{v}");
    // the form's save (no findBy) keeps how it was found
    let typed = json!({"title": "ComfyUI", "kind": "image", "api": "comfyui",
                       "url": format!("http://127.0.0.1:{gone}")});
    let (s, _) = call(
        &m,
        Method::PUT,
        "endpoints/comfy",
        json!({"endpoint": typed}),
    )
    .await;
    assert_eq!(s, 200);
    let (s, v) = call(&m, Method::POST, "endpoints/comfy/find", Value::Null).await;
    assert_eq!(s, 200, "{v}");
    if cfg!(any(windows, target_os = "linux")) {
        assert_eq!(v["moved"], true, "{v}");
        let (_, v) = call(&m, Method::GET, "local-engines", Value::Null).await;
        let e = v["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "comfy")
            .cloned()
            .unwrap();
        assert_eq!(e["url"], format!("http://127.0.0.1:{port}"), "{e}");
        assert_eq!(e["findBy"]["process"], json!(process));
        // and again: it is where it is
        let (_, v) = call(&m, Method::POST, "endpoints/comfy/find", Value::Null).await;
        assert_eq!(v["moved"], false, "{v}");
    }
    let (s, _) = call(&m, Method::POST, "endpoints/nothing/find", Value::Null).await;
    assert_eq!(s, 404);
    // Detect says how many listening ports it looked at; this process's own are never offered
    let (_, v) = call(&m, Method::POST, "endpoints/detect", Value::Null).await;
    assert!(v["listening"].as_u64().is_some(), "{v}");
    let mine = format!(":{port}");
    assert!(
        !v["found"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["endpoint"]["url"].as_str().unwrap_or("").ends_with(&mine)),
        "{v}"
    );
}
