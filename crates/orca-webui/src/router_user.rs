//! `/api/router/v1/*`: the router's model and media API for apps signed in with a key (D160,
//! the phone's voice, talk mode and media screens). The caller's own `abk_` key goes on to
//! the router, which asks this web UI who it is (router_admin.rs, introspection), so the
//! router's rules, quotas and audit see the user, not the web UI.
//!
//! Only a short list of the router's routes pass (models, chat, speech, transcription, music,
//! images, video), and only for API-key callers: a browser session has no key to pass on.
//! Bodies and answers stream (audio up, MP3 or MP4 down); there is no overall timeout, as a
//! video can take minutes.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use serde_json::json;

use crate::login::{Current, Via, error, principal_of};
use crate::server::AppState;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/api/router/v1/{*rest}", any(forward))
}

/// Which of the router's `/v1/<rest>` calls pass, by method.
pub fn allowed(method: &Method, rest: &str) -> bool {
    if rest
        .split('/')
        .any(|s| s.is_empty() || s == ".." || s == ".")
    {
        return false;
    }
    let get = method == Method::GET;
    let post = method == Method::POST;
    match rest {
        "models" => get,
        "chat/completions"
        | "audio/speech"
        | "audio/transcriptions"
        | "audio/music"
        | "images/generations"
        | "video/generations" => post,
        r => {
            // A music job's state and file: audio/music/<id>, audio/music/<id>.mp3.
            get && r
                .strip_prefix("audio/music/")
                .is_some_and(|id| !id.contains('/') && id.len() <= 80)
        }
    }
}

const FORWARD_IN: &[&str] = &["content-type", "accept", "x-abhoth-prefer"];
const FORWARD_OUT: &[&str] = &[
    "content-type",
    "content-length",
    "cache-control",
    "retry-after",
    "x-abhoth-model",
    "x-abhoth-backend",
];

fn http_client() -> &'static reqwest::Client {
    static C: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .build()
            .expect("http client")
    })
}

async fn forward(
    State(state): State<Arc<AppState>>,
    Path(rest): Path<String>,
    req: Request<Body>,
) -> Response {
    let Some(link) = state.options.router.clone() else {
        return error(StatusCode::NOT_FOUND, "No router is linked to this web UI.");
    };
    let Some(p) = principal_of(&req) else {
        return error(StatusCode::UNAUTHORIZED, "Sign in first.");
    };
    if !matches!(p.via, Via::ApiKey(_)) {
        return error(
            StatusCode::FORBIDDEN,
            "The router's API is for apps signed in with a key (the phone app).",
        );
    }
    let method = req.method().clone();
    if !allowed(&method, &rest) {
        return error(
            StatusCode::NOT_FOUND,
            "Not one of the router's routes here.",
        );
    }
    // The caller's own key goes on (the principal says it was a valid one).
    let Some(auth) = req.headers().get(header::AUTHORIZATION).cloned() else {
        return error(StatusCode::UNAUTHORIZED, "No key.");
    };
    let mut out = reqwest::header::HeaderMap::new();
    out.insert(header::AUTHORIZATION, auth);
    for h in FORWARD_IN {
        if let Some(v) = req.headers().get(*h) {
            out.insert(*h, v.clone());
        }
    }
    let ip = req
        .extensions()
        .get::<Current>()
        .and_then(|c| c.seen.ip_text());
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let url = format!("{}/v1/{rest}{query}", link.url);
    let body = reqwest::Body::wrap_stream(req.into_body().into_data_stream());
    let sent = http_client()
        .request(method.clone(), url)
        .headers(out)
        .body(body)
        .send()
        .await;
    let resp = match sent {
        Ok(r) => r,
        Err(e) => {
            let why = if e.is_connect() {
                "The router is not reachable."
            } else {
                "The router did not answer."
            };
            return error(StatusCode::BAD_GATEWAY, why);
        }
    };
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    if method == Method::POST {
        // What was asked of the router, never its content.
        state.login.record(
            "router.media",
            Some(&p),
            Some(&format!("/v1/{rest}")),
            ip.as_deref(),
            json!({"status": status.as_u16()}),
        );
    }
    let mut builder = Response::builder().status(status);
    for h in FORWARD_OUT {
        if let Some(v) = resp.headers().get(*h)
            && let Ok(v) = HeaderValue::from_bytes(v.as_bytes())
        {
            builder = builder.header(*h, v);
        }
    }
    builder
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(resp.bytes_stream()))
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_listed_routes_pass() {
        let (g, p) = (Method::GET, Method::POST);
        assert!(allowed(&g, "models"));
        assert!(!allowed(&p, "models"));
        for r in [
            "chat/completions",
            "audio/speech",
            "audio/transcriptions",
            "audio/music",
            "images/generations",
            "video/generations",
        ] {
            assert!(allowed(&p, r), "{r}");
            assert!(!allowed(&g, r), "{r}");
        }
        assert!(allowed(&g, "audio/music/abc123"));
        assert!(allowed(&g, "audio/music/abc123.mp3"));
        assert!(!allowed(&g, "audio/music/a/b"));
        assert!(!allowed(&p, "images/edits"));
        assert!(!allowed(&g, "../admin/api/state"));
        assert!(!allowed(&p, "chat/../completions"));
        assert!(!allowed(&p, "chat//completions"));
        assert!(!allowed(&Method::DELETE, "audio/music/x"));
    }
}
