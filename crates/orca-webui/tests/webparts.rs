//! The parts through the web UI (webparts.rs): `/sothoth/admin/*` signed as the acting admin
//! (a real `abhoth router` checks it), `/comfyui/*` over HTTP and WebSocket, `/nodens/`, the
//! Parts menu, and who may use them.

mod common;

use std::sync::Arc;

use axum::extract::ws::{Message as AxMsg, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::routing::{any, get};
use common::{ADMIN, ADMIN_PASSWORD, FakeSession, Host, TOKEN};
use futures_util::{SinkExt, StreamExt};
use orca_router::access::{Access, AccessSettings};
use orca_router::control_api::{ControlPlane, demo::DemoControl};
use orca_router::server::{self, Mode};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

const LINK: &str = "link-token-0123456789abcdef0123456789";

/// A real router with the link token, and the web UI linked to it.
async fn with_router() -> (Host, tempfile::TempDir) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let router = format!("http://{}", l.local_addr().unwrap());
    let snap = orca_router::config::Snapshot::build(Default::default(), None).unwrap();
    let st = orca_router::state::AppState::new(snap, None);
    let st2 = st.clone();
    tokio::spawn(async move {
        server::serve(l, st2, Mode::Gateway, std::future::pending())
            .await
            .unwrap();
    });
    let work = tempfile::tempdir().unwrap();
    let r = router.clone();
    let web = Host::start_with(FakeSession::new(work.path()), move |o| {
        o.router = Some(orca_webui::router_admin::RouterLink::new(&r, LINK).unwrap());
    })
    .await;
    let settings = AccessSettings {
        accounts_url: Some(web.url("")),
        accounts_token: Some("secret:accounts_token".into()),
        loopback_admin: false,
        ..Default::default()
    };
    let _ = st.control.set(Arc::new(ControlPlane {
        access: Access::new(settings, Some(LINK.as_bytes().to_vec())),
        backend: DemoControl::new(),
    }));
    (web, work)
}

/// What the fake part saw.
fn seen(h: &HeaderMap) -> Value {
    let get = |k: &str| h.get(k).and_then(|v| v.to_str().ok()).map(String::from);
    let acting = get(orca_core::router_link::ACTING_USER_HEADER);
    json!({
        "cookie": get("cookie"),
        "acting": acting.is_some(),
        "noSwitch": get("x-abhoth-no-switch"),
        "csrf": get("x-openorca-csrf"),
        "origin": get("origin"),
        "comfyUser": get("comfy-user"),
        "forwarded": get("x-forwarded-for").is_some(),
    })
}

/// A fake router (ComfyUI under /comfyui, echoing what it got) and a fake Nodens feed.
async fn fakes() -> (String, String) {
    let app = axum::Router::new()
        .route("/health/liveliness", get(|| async { "ok" }))
        .route(
            "/admin/session",
            get(|h: HeaderMap| async move {
                axum::Json(json!({"name": "Fake", "version": "1", "admin": true, "seen": seen(&h)}))
            }),
        )
        .route(
            "/comfyui/system_stats",
            get(|| async { axum::Json(json!({"system": {}})) }),
        )
        .route(
            "/comfyui/prompt",
            any(|h: HeaderMap, body: String| async move {
                let mut r = axum::response::IntoResponse::into_response(axum::Json(
                    json!({"seen": seen(&h), "body": body}),
                ));
                r.headers_mut().append(
                    "set-cookie",
                    "abhoth_session=stolen; Path=/".parse().unwrap(),
                );
                r
            }),
        )
        .route(
            "/comfyui/ws",
            get(|h: HeaderMap, ws: WebSocketUpgrade| async move {
                let first = seen(&h).to_string();
                ws.on_upgrade(move |mut s| async move {
                    let _ = s.send(AxMsg::text(first)).await;
                    while let Some(Ok(m)) = s.next().await {
                        if let AxMsg::Text(t) = m {
                            let _ = s.send(AxMsg::text(format!("echo:{}", t.as_str()))).await;
                        }
                    }
                })
            }),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let router = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let feed = axum::Router::new().route(
        "/api/v1/supervisor/snapshot",
        get(|| async { axum::Json(json!({"sensors": {"gpu.A.core": 41}})) }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let nodens = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, feed).await.unwrap() });
    (router, nodens)
}

/// The web UI with the fakes: linked (signed calls) or not (router cookie passed).
async fn with_fakes(linked: bool) -> (Host, tempfile::TempDir) {
    let (router, nodens) = fakes().await;
    let work = tempfile::tempdir().unwrap();
    let web = Host::start_with(FakeSession::new(work.path()), move |o| {
        if linked {
            o.router = Some(orca_webui::router_admin::RouterLink::new(&router, LINK).unwrap());
        } else {
            o.parts.sothoth = Some(router);
        }
        o.parts.nodens = Some(nodens);
    })
    .await;
    (web, work)
}

/// Signs in as the admin: the session cookie and its CSRF token.
async fn sign_in(web: &Host) -> (String, String) {
    let r = web
        .http()
        .post(web.url("/api/auth/login"))
        .header("Origin", web.url(""))
        .json(&json!({"username": ADMIN, "password": ADMIN_PASSWORD}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let cookie = r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let v: Value = r.json().await.unwrap();
    (cookie, v["csrf"].as_str().unwrap().to_string())
}

#[tokio::test(flavor = "multi_thread")]
async fn sothoth_admin_is_signed_as_the_acting_admin() {
    let (web, _w) = with_router().await;
    // no second sign-in: the router sees this app's admin
    let r = web
        .api(Method::GET, "/sothoth/admin/session")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let s: Value = r.json().await.unwrap();
    assert_eq!(
        (s["admin"].as_bool(), s["via"].as_str()),
        (Some(true), Some("web")),
        "{s}"
    );
    let who: Value = web
        .api(Method::GET, "/sothoth/admin/api/whoami")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(who["admin"], true, "{who}");
    // the page and its folder redirect; other router paths are not here
    let r = web.api(Method::GET, "/sothoth").send().await.unwrap();
    assert_eq!(r.status(), StatusCode::FOUND);
    assert_eq!(r.headers()["location"], "sothoth/admin/");
    let r = web.api(Method::GET, "/sothoth/admin").send().await.unwrap();
    assert_eq!(
        r.headers()["location"],
        "admin/",
        "relative: kept under the prefix"
    );
    for p in [
        "/sothoth/v1/models",
        "/sothoth/admin/../v1/models",
        "/sothoth/admin/login",
    ] {
        let r = web.api(Method::GET, p).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND, "{p}");
    }
    // the settings' Sothoth tabs show (linked, admin)
    let info: Value = web
        .api(Method::GET, "/api/info")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["router"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn signed_out_and_non_admins_get_nothing() {
    let (web, _w) = with_fakes(true).await;
    let anon = web.http();
    // a page load goes to the app's sign-in; API calls and sockets are refused
    let r = anon.get(web.url("/sothoth/admin/")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::FOUND);
    assert_eq!(r.headers()["location"], "/");
    let r = anon
        .post(web.url("/comfyui/prompt"))
        .header("Origin", web.url(""))
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = anon
        .get(web.url("/api/parts/launcher"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let ws = format!("ws://127.0.0.1:{}/comfyui/ws", web.server.port());
    match tokio_tungstenite::connect_async(ws).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(r)) => assert_eq!(r.status(), 401),
        other => panic!("socket without a sign-in: {:?}", other.map(|_| ())),
    }
    // a signed-in user who is not an admin
    let made = web
        .api(Method::POST, "/api/admin/users")
        .json(&json!({"username": "bob", "password": "bob password 1234", "admin": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(made.status(), 200, "{}", made.text().await.unwrap());
    {
        let r = web
            .http()
            .post(web.url("/api/auth/login"))
            .header("Origin", web.url(""))
            .json(&json!({"username": "bob", "password": "bob password 1234"}))
            .send()
            .await
            .unwrap();
        let cookie = r.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        for p in [
            "/sothoth/admin/session",
            "/nodens/",
            "/comfyui/system_stats",
            "/api/parts/launcher",
        ] {
            let r = web
                .http()
                .get(web.url(p))
                .header("Cookie", &cookie)
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::FORBIDDEN, "{p}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn comfyui_over_http_and_websocket_with_a_session() {
    let (web, _w) = with_fakes(true).await;
    let (cookie, csrf) = sign_in(&web).await;
    let both = format!("{cookie}; abhoth_router_session=r1");
    // a POST from the page: Origin must match (no app CSRF header needed); nothing of the web
    // session reaches the part, and no cookie comes back from it
    let r = web
        .http()
        .post(web.url("/comfyui/prompt?x=1"))
        .header("Cookie", &both)
        .header("Origin", web.url(""))
        .header("Comfy-User", "")
        .header("x-openorca-csrf", &csrf)
        .header(orca_core::router_link::ACTING_USER_HEADER, "forged")
        .body(r#"{"prompt":{}}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.headers().get("set-cookie").is_none());
    assert_eq!(r.headers()["x-frame-options"], "SAMEORIGIN");
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["body"], r#"{"prompt":{}}"#);
    let s = &v["seen"];
    assert_eq!(
        (s["acting"].as_bool(), s["noSwitch"].as_str()),
        (Some(true), Some("1"))
    );
    assert_eq!(s["forwarded"], true, "never a loopback caller at the part");
    assert!(
        s["cookie"].is_null() && s["csrf"].is_null() && s["origin"].is_null(),
        "{s}"
    );
    // another site's page, or none, may not
    for origin in [Some("http://evil.example"), None] {
        let mut r = web
            .http()
            .post(web.url("/comfyui/prompt"))
            .header("Cookie", &cookie)
            .body("{}");
        if let Some(o) = origin {
            r = r.header("Origin", o);
        }
        assert_eq!(
            r.send().await.unwrap().status(),
            StatusCode::FORBIDDEN,
            "{origin:?}"
        );
    }
    // the app's own API still needs its CSRF header
    let r = web
        .http()
        .post(web.url("/api/projects/x/settings"))
        .header("Cookie", &cookie)
        .header("Origin", web.url(""))
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    // the socket: relayed both ways, signed, without the web cookie
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut req = format!(
        "ws://127.0.0.1:{}/comfyui/ws?clientId=abc",
        web.server.port()
    )
    .into_client_request()
    .unwrap();
    req.headers_mut().insert("cookie", both.parse().unwrap());
    req.headers_mut()
        .insert("origin", web.url("").parse().unwrap());
    let (mut s, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    let first = s.next().await.unwrap().unwrap();
    let saw: Value = serde_json::from_str(first.to_text().unwrap()).unwrap();
    assert_eq!(saw["acting"], true, "{saw}");
    assert!(saw["cookie"].is_null(), "{saw}");
    s.send(Message::text("hi")).await.unwrap();
    assert_eq!(
        s.next().await.unwrap().unwrap().to_text().unwrap(),
        "echo:hi"
    );
    // a socket from another site is refused
    let mut req = format!("ws://127.0.0.1:{}/comfyui/ws", web.server.port())
        .into_client_request()
        .unwrap();
    req.headers_mut().insert("cookie", cookie.parse().unwrap());
    req.headers_mut()
        .insert("origin", "http://evil.example".parse().unwrap());
    assert!(tokio_tungstenite::connect_async(req).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_link_only_the_router_cookie_passes() {
    let (web, _w) = with_fakes(false).await;
    let (cookie, _) = sign_in(&web).await;
    let r = web
        .http()
        .get(web.url("/sothoth/admin/session"))
        .header("Cookie", format!("{cookie}; abhoth_router_session=r1"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["seen"]["cookie"], "abhoth_router_session=r1", "{v}");
    assert_eq!(v["seen"]["acting"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_parts_menu_and_nodens() {
    let (web, _w) = with_fakes(true).await;
    let v: Value = web
        .api(Method::GET, "/api/parts/launcher")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = v["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["sothoth", "engine-store", "comfyui", "nodens"], "{v}");
    for p in v["parts"].as_array().unwrap() {
        assert_eq!(p["status"], "up", "{p}");
        assert!(
            p["url"].as_str().unwrap().starts_with('/'),
            "same origin: {p}"
        );
    }
    assert_eq!(v["parts"][0]["detail"], "Fake v1");
    // Nodens: a page of this server, and its feed (read-only)
    let r = web.api(Method::GET, "/nodens/").send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-frame-options"], "SAMEORIGIN");
    assert!(r.text().await.unwrap().contains(r#"data-status="up""#));
    let snap: Value = web
        .api(Method::GET, "/nodens/api/v1/supervisor/snapshot")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap["sensors"]["gpu.A.core"], 41);
    let r = web
        .api(Method::GET, "/nodens/etc/passwd")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    // nothing configured: an empty menu, and the paths are 404s
    let work = tempfile::tempdir().unwrap();
    let alone = Host::start(FakeSession::new(work.path())).await;
    let v: Value = alone
        .api(Method::GET, "/api/parts/launcher")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["parts"], json!([]));
    let r = alone
        .http()
        .get(alone.url("/comfyui/"))
        .header("X-OpenOrca-Token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}
