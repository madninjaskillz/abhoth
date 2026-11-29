//! This Machine's own page (machine.html, framed in Settings): a signed-in admin's
//! state-changing calls (Detect, add engine, store installs, share toggles…) carry the session's
//! CSRF header, which the page reads from /api/auth/state when it starts, as the app's main
//! page does. Before 0.16.43 it never read it, and every POST answered "Missing or wrong CSRF
//! token." in the desktop app.

mod common;

use std::sync::{Arc, Mutex};

use common::{FakeSession, Host};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

#[tokio::test(flavor = "multi_thread")]
async fn the_framed_machine_page_posts_detect_with_the_sessions_csrf_header() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let s2 = seen.clone();
    let dir = tempfile::tempdir().unwrap();
    let h = Host::start_with(FakeSession::new(dir.path()), move |o| {
        let machine: orca_webui::server::MachineFn = Arc::new(move |req| {
            let seen = s2.clone();
            Box::pin(async move {
                seen.lock()
                    .unwrap()
                    .push(format!("{} {}", req.method(), req.uri().path()));
                axum::Json(json!({"found": [], "checked": [1234]})).into_response()
            })
        });
        o.machine = Some(machine);
    })
    .await;
    // An admin with a password (the desktop app's local admin signs in the same way).
    let r = h
        .api(Method::POST, "/api/admin/users")
        .json(&json!({"username": "ann", "password": "admin password 123", "admin": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK, "{}", r.text().await.unwrap());
    let http = reqwest::Client::new();
    let login = http
        .post(h.url("/api/auth/login"))
        .json(&json!({"username": "ann", "password": "admin password 123"}))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::OK);
    let cookie = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let origin = h.url("").trim_end_matches('/').to_string();
    let detect = |csrf: Option<String>| {
        let mut rb = http
            .post(h.url("/api/machine/endpoints/detect"))
            .header("Cookie", &cookie)
            .header("Origin", &origin)
            .header("Referer", h.url("/machine.html"));
        if let Some(c) = csrf {
            rb = rb.header("X-OpenOrca-CSRF", c);
        }
        rb.send()
    };

    // What the page sent before: no header. Refused, and nothing reached the machine.
    let r = detect(None).await.unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    assert!(r.text().await.unwrap().contains("CSRF"));
    assert!(seen.lock().unwrap().is_empty());

    // What it does now: /api/auth/state first (loadAuth in machine-main.tsx), then the header.
    let state: Value = http
        .get(h.url("/api/auth/state"))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(state["stage"], "ok", "{state}");
    let csrf = state["csrf"]
        .as_str()
        .expect("the session's CSRF token")
        .to_string();
    let r = detect(Some(csrf)).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK, "{}", r.text().await.unwrap());
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["POST /api/machine/endpoints/detect".to_string()]
    );
    // A wrong one is still refused.
    let r = detect(Some("not-the-token".into())).await.unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
}

use axum::response::IntoResponse;
