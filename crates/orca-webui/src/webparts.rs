//! The web UI as the front door to the other parts (README "Running in Docker"): in the single
//! container only the web port needs publishing, and the parts open on the same origin.
//!
//! - `GET /api/parts/launcher` (admins): the parts that are here, each with a status, a short
//!   detail and the same-origin URL to open (the header's Parts menu).
//! - `/sothoth/admin/*` -> Sothoth's `/admin/*` (its admin pages and their API). With the router
//!   link (`ABHOTH_SOTHOTH_URL` / `ABHOTH_SOTHOTH_TOKEN_FILE`, or derived from `--with-sothoth`)
//!   each call is signed as the acting admin, so there is no second sign-in; without it the
//!   router's own sign-in shows, and only its session cookie is passed through.
//! - `/comfyui/*` -> Sothoth's `/comfyui/*` (ComfyUI's UI, API and `/ws`), signed the same way.
//! - `/nodens/` -> a status page for Nodens; `/nodens/api/v1/supervisor/*` -> its feed (GET).
//!
//! All of it needs a signed-in admin of this web UI. The web UI's own cookies, its CSRF header
//! and any client-sent acting-user header never reach a part. A cookie-authenticated state change
//! needs a matching `Origin` (the login middleware checks it); the parts' pages cannot send this
//! app's CSRF header, so [`is_part_path`] exempts them from that header only. WebSocket upgrades
//! are relayed. Calls carry the browser's address in `X-Forwarded-For`, so Sothoth never takes
//! one for a caller on its own machine (its loopback admin). Responses may be framed by this
//! origin only.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ws::{Message as AxMsg, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use futures_util::{SinkExt, StreamExt, TryStreamExt};
use orca_core::router_link::{self, ActingUser, sign_acting_user};
use serde::Serialize;
use serde_json::{Value, json};

use crate::auth::starts_with_segment as seg;
use crate::login::{Principal, principal_of};
use crate::server::AppState;

pub const SOTHOTH_PREFIX: &str = "/sothoth";
pub const NODENS_PREFIX: &str = "/nodens";
pub const COMFY_PREFIX: &str = "/comfyui";
/// The router's session cookie (passed through only when there is no link).
const ROUTER_COOKIE: &str = "abhoth_router_session";
const NO_SWITCH: &str = "x-abhoth-no-switch";

/// Where the other parts are, as this server reaches them (loopback in the single container).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PartUrls {
    /// Sothoth's root (`http://127.0.0.1:8010`); the link's URL wins when there is a link.
    pub sothoth: Option<String>,
    /// Nodens' feed root (`http://127.0.0.1:9890`).
    pub nodens: Option<String>,
}

/// A path the parts proxy answers (admin-only; CSRF by `Origin` instead of this app's header).
pub fn is_part_path(path: &str) -> bool {
    seg(path, SOTHOTH_PREFIX) || seg(path, NODENS_PREFIX) || seg(path, COMFY_PREFIX)
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/parts/launcher", get(launcher))
        .route(SOTHOTH_PREFIX, get(|| async { redirect("sothoth/admin/") }))
        .route("/sothoth/", get(|| async { redirect("admin/") }))
        .route("/sothoth/{*rest}", any(sothoth))
        .route(NODENS_PREFIX, get(|| async { redirect("nodens/") }))
        .route("/nodens/", get(nodens_page))
        .route("/nodens/{*rest}", get(nodens))
        .route(COMFY_PREFIX, any(comfy))
        .route("/comfyui/", any(comfy))
        .route("/comfyui/{*rest}", any(comfy))
}

fn redirect(to: &'static str) -> Response {
    let mut r = StatusCode::FOUND.into_response();
    r.headers_mut()
        .insert(header::LOCATION, HeaderValue::from_static(to));
    r
}

fn bad(status: StatusCode, msg: &str) -> Response {
    let mut r = (status, axum::Json(json!({ "error": msg }))).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn client() -> &'static reqwest::Client {
    static C: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("http client")
    })
}

/// Sothoth's root as this server reaches it.
pub fn sothoth_url(state: &AppState) -> Option<String> {
    state
        .options
        .router
        .as_ref()
        .map(|l| l.url.clone())
        .or_else(|| state.options.parts.sothoth.clone())
        .map(|u| u.trim_end_matches('/').to_string())
}

pub fn nodens_url(state: &AppState) -> Option<String> {
    state
        .options
        .parts
        .nodens
        .clone()
        .or_else(|| {
            state
                .glance
                .as_ref()
                .and_then(|g| g.options.supervisor.clone())
        })
        .map(|u| u.trim_end_matches('/').to_string())
}

/// An admin, or the answer for anyone else: a page load goes to the app (its sign-in), the rest
/// are refused. (The login middleware already refuses signed-in non-admins.)
fn admin_or(req: &Request<Body>) -> Result<Principal, Box<Response>> {
    match principal_of(req) {
        Some(p) if p.admin => Ok(p),
        Some(_) => Err(Box::new(bad(
            StatusCode::FORBIDDEN,
            "Only an admin can do that.",
        ))),
        None if req.method() == Method::GET && !crate::auth::is_websocket(req.headers()) => {
            Err(Box::new(redirect("/")))
        }
        None => Err(Box::new(bad(StatusCode::UNAUTHORIZED, "Sign in first."))),
    }
}

/// A path that stays inside its prefix (no `.`/`..` segments, also percent-encoded, no `\`).
fn clean(path: &str) -> bool {
    !path.contains('\\')
        && path.split('/').all(|s| {
            let d = percent_encoding::percent_decode_str(s).decode_utf8_lossy();
            d != "." && d != ".." && !d.contains('/') && !d.contains('\\')
        })
}

/// Request headers never sent to a part (hop-by-hop, this app's credentials, the browser's
/// origin: the parts see a caller on this machine with this server's own credentials).
fn dropped_in(name: &str) -> bool {
    matches!(
        name,
        "host"
            | "connection"
            | "keep-alive"
            | "proxy-connection"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "cookie"
            | "authorization"
            | "origin"
            | "referer"
            | "content-length"
            | "accept-encoding"
            | "forwarded"
            | "x-real-ip"
            | "sec-websocket-key"
            | "sec-websocket-version"
            | "sec-websocket-extensions"
            | "sec-websocket-accept"
            | NO_SWITCH
            | router_link::ACTING_USER_HEADER
    ) || name.starts_with("x-forwarded-")
        || name.starts_with("x-openorca")
        || name.starts_with("x-abhoth-")
        || name.eq_ignore_ascii_case(crate::login::CSRF_HEADER)
}

/// Response headers not passed back (hop-by-hop; cookies are filtered separately).
fn dropped_out(name: &str) -> bool {
    matches!(
        name,
        "connection"
            | "keep-alive"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "set-cookie"
            | "content-length"
    )
}

/// Only the router's own session cookie, from the browser's `Cookie` header.
fn router_cookie(h: &HeaderMap) -> Option<String> {
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .map(str::trim)
        .find(|c| {
            c.split_once('=')
                .is_some_and(|(k, _)| k.trim() == ROUTER_COOKIE)
        })
        .map(String::from)
}

/// How a request reaches Sothoth: signed as the acting admin (linked), or with the router's
/// own cookie (not linked).
struct Upstream {
    root: String,
    /// The link token: sign each call.
    token: Option<Vec<u8>>,
    /// Pass the router's cookie both ways (no link).
    cookie: bool,
}

fn sothoth_upstream(state: &AppState) -> Option<Upstream> {
    if let Some(l) = &state.options.router {
        return Some(Upstream {
            root: l.url.trim_end_matches('/').to_string(),
            token: Some(l.token.clone()),
            cookie: false,
        });
    }
    sothoth_url(state).map(|root| Upstream {
        root,
        token: None,
        cookie: true,
    })
}

/// The headers for one call to `path` (no query) at the part.
fn out_headers(
    up: &Upstream,
    p: &Principal,
    method: &Method,
    path: &str,
    incoming: &HeaderMap,
) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (k, v) in incoming {
        if !dropped_in(k.as_str()) {
            out.append(k.clone(), v.clone());
        }
    }
    out.insert(NO_SWITCH, HeaderValue::from_static("1"));
    if let Some(t) = &up.token {
        let acting = ActingUser {
            user_id: p.user_id,
            name: p.username.clone(),
            admin: p.admin,
        };
        let sig = sign_acting_user(
            t,
            &acting,
            chrono::Utc::now().timestamp(),
            method.as_str(),
            path,
        );
        if let Ok(v) = HeaderValue::from_str(&sig) {
            out.insert(router_link::ACTING_USER_HEADER, v);
        }
    }
    if up.cookie
        && let Some(c) = router_cookie(incoming)
        && let Ok(v) = HeaderValue::from_str(&c)
    {
        out.insert(header::COOKIE, v);
    }
    out
}

/// `/sothoth/<rest>` -> `<router>/<rest>`: only the admin pages (`admin`, `admin/...`).
async fn sothoth(State(state): State<Arc<AppState>>, req: Request<Body>) -> Response {
    let p = match admin_or(&req) {
        Ok(p) => p,
        Err(r) => return *r,
    };
    let Some(up) = sothoth_upstream(&state) else {
        return bad(
            StatusCode::NOT_FOUND,
            "No Sothoth Router is configured here.",
        );
    };
    let raw = req.uri().path().to_string();
    let rest = &raw[SOTHOTH_PREFIX.len()..];
    if !(rest == "/admin" || rest.starts_with("/admin/")) || !clean(rest) {
        return bad(
            StatusCode::NOT_FOUND,
            "Only Sothoth's admin pages are here.",
        );
    }
    // Signed in through this app: the router's own sign-in and sign-out are not needed.
    if up.token.is_some()
        && matches!(
            rest,
            "/admin/login" | "/admin/logout" | "/admin/sso" | "/admin/sso-callback"
        )
    {
        return bad(
            StatusCode::NOT_FOUND,
            "Signed in through the app; nothing to do here.",
        );
    }
    forward(&state, up, p, rest.to_string(), req, SOTHOTH_PREFIX).await
}

/// `/comfyui/<rest>` -> `<router>/comfyui/<rest>` (same prefix: ComfyUI's URLs need no rewrite).
async fn comfy(State(state): State<Arc<AppState>>, req: Request<Body>) -> Response {
    let p = match admin_or(&req) {
        Ok(p) => p,
        Err(r) => return *r,
    };
    let Some(up) = sothoth_upstream(&state) else {
        return bad(
            StatusCode::NOT_FOUND,
            "ComfyUI is reached through Sothoth, and no Sothoth Router is configured here.",
        );
    };
    let raw = req.uri().path().to_string();
    if !clean(&raw) {
        return bad(StatusCode::BAD_REQUEST, "Bad path.");
    }
    forward(&state, up, p, raw, req, "").await
}

/// One call to the part: plain HTTP (streamed both ways) or a WebSocket relay.
async fn forward(
    state: &AppState,
    up: Upstream,
    p: Principal,
    path: String,
    req: Request<Body>,
    prefix: &'static str,
) -> Response {
    let method = req.method().clone();
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let mut headers = out_headers(&up, &p, &method, &path, req.headers());
    // The browser's address: a part never takes a call through here for one from its own
    // machine (Sothoth's loopback admin), and knows the prefix and scheme it is shown under.
    let seen = req
        .extensions()
        .get::<crate::login::Current>()
        .map(|c| c.seen.clone());
    let ip = seen
        .as_ref()
        .and_then(|s| s.ip_text())
        .unwrap_or_else(|| "unknown".into());
    if let Ok(v) = HeaderValue::from_str(&ip) {
        headers.insert("x-forwarded-for", v);
    }
    if seen.as_ref().is_some_and(|s| s.https) {
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
    }
    if !prefix.is_empty() {
        headers.insert("x-forwarded-prefix", HeaderValue::from_static(prefix));
    }
    if crate::auth::is_websocket(req.headers()) {
        return websocket(up, headers, path, query, req).await;
    }
    let changes = !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS);
    let has_body = changes || req.headers().contains_key(header::CONTENT_LENGTH);
    let rm =
        reqwest::Method::from_bytes(method.as_str().as_bytes()).unwrap_or(reqwest::Method::GET);
    let mut call = client()
        .request(rm, format!("{}{path}{query}", up.root))
        .headers(headers);
    if has_body {
        call = call.body(reqwest::Body::wrap_stream(
            req.into_body().into_data_stream(),
        ));
    }
    let resp = match call.send().await {
        Ok(r) => r,
        Err(e) => {
            let why = if e.is_connect() {
                "The part is not reachable."
            } else {
                "The part did not answer."
            };
            return bad(StatusCode::BAD_GATEWAY, why);
        }
    };
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    if changes && prefix == SOTHOTH_PREFIX {
        state.login.record(
            "router.admin",
            Some(&p),
            Some(&path),
            None,
            json!({"method": method.as_str(), "status": status.as_u16(), "via": "parts"}),
        );
    }
    let mut out = HeaderMap::new();
    for (k, v) in resp.headers() {
        let name = k.as_str();
        if dropped_out(name) {
            continue;
        }
        if let (Ok(k), Ok(v)) = (
            HeaderName::from_bytes(k.as_str().as_bytes()),
            HeaderValue::from_bytes(v.as_bytes()),
        ) {
            out.append(k, v);
        }
    }
    // Only the router's own session cookie comes back, and only when there is no link.
    if up.cookie {
        for v in resp.headers().get_all(reqwest::header::SET_COOKIE) {
            if v.to_str()
                .is_ok_and(|s| s.trim_start().starts_with(&format!("{ROUTER_COOKIE}=")))
                && let Ok(v) = HeaderValue::from_bytes(v.as_bytes())
            {
                out.append(header::SET_COOKIE, v);
            }
        }
    }
    // An absolute redirect inside the part stays under its prefix here.
    if !prefix.is_empty()
        && let Some(loc) = out.get(header::LOCATION).and_then(|v| v.to_str().ok())
        && loc.starts_with('/')
        && !loc.starts_with("//")
        && let Ok(v) = HeaderValue::from_str(&format!("{prefix}{loc}"))
    {
        out.insert(header::LOCATION, v);
    }
    // Framed by this origin only (the app's own settings may show the pages).
    if !out.contains_key(header::X_FRAME_OPTIONS) {
        out.insert(
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("SAMEORIGIN"),
        );
    }
    out.insert("x-accel-buffering", HeaderValue::from_static("no"));
    let stream = resp.bytes_stream().map_err(std::io::Error::other);
    let mut r = Response::new(Body::from_stream(stream));
    *r.status_mut() = status;
    *r.headers_mut() = out;
    r
}

/// A WebSocket upgrade: accept the browser's, dial the part's with the same signed headers,
/// then relay both ways until either side closes.
async fn websocket(
    up: Upstream,
    headers: HeaderMap,
    path: String,
    query: String,
    req: Request<Body>,
) -> Response {
    let (mut parts, _) = req.into_parts();
    let protocols: Vec<String> = parts
        .headers
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(',').map(|s| s.trim().to_string()).collect())
        .unwrap_or_default();
    let ws = match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        Ok(u) => u,
        Err(e) => return e.into_response(),
    };
    let root = up
        .root
        .replacen("http://", "ws://", 1)
        .replacen("https://", "wss://", 1);
    let url = format!("{root}{path}{query}");
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut creq = match url.as_str().into_client_request() {
        Ok(r) => r,
        Err(_) => return bad(StatusCode::BAD_GATEWAY, "Bad upstream address."),
    };
    for (k, v) in &headers {
        if k == header::SEC_WEBSOCKET_PROTOCOL {
            continue;
        }
        if let (Ok(k), Ok(v)) = (
            tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(k.as_str().as_bytes()),
            tokio_tungstenite::tungstenite::http::HeaderValue::from_bytes(v.as_bytes()),
        ) {
            creq.headers_mut().append(k, v);
        }
    }
    if !protocols.is_empty()
        && let Ok(v) =
            tokio_tungstenite::tungstenite::http::HeaderValue::from_str(&protocols.join(", "))
    {
        creq.headers_mut().insert(
            tokio_tungstenite::tungstenite::http::header::SEC_WEBSOCKET_PROTOCOL,
            v,
        );
    }
    // Dial first, so a refusal (401, 503 "no ComfyUI") reaches the browser as a status.
    let (upstream, resp) = match tokio::time::timeout(
        Duration::from_secs(10),
        tokio_tungstenite::connect_async(creq),
    )
    .await
    {
        Ok(Ok(x)) => x,
        Ok(Err(tokio_tungstenite::tungstenite::Error::Http(r))) => {
            let st = StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            return bad(st, "The part refused the WebSocket.");
        }
        _ => {
            return bad(
                StatusCode::BAD_GATEWAY,
                "The part's WebSocket is not reachable.",
            );
        }
    };
    let chosen = resp
        .headers()
        .get(tokio_tungstenite::tungstenite::http::header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let ws = match chosen {
        Some(p) => ws.protocols([p]),
        None => ws,
    };
    ws.max_message_size(64 << 20)
        .on_upgrade(move |socket| relay(socket, upstream))
}

type Upstream2 =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn relay(browser: WebSocket, part: Upstream2) {
    use tokio_tungstenite::tungstenite::Message as TMsg;
    let (mut b_tx, mut b_rx) = browser.split();
    let (mut p_tx, mut p_rx) = part.split();
    let to_part = async {
        while let Some(Ok(m)) = b_rx.next().await {
            let m = match m {
                AxMsg::Text(t) => TMsg::text(t.as_str()),
                AxMsg::Binary(b) => TMsg::binary(b),
                AxMsg::Ping(b) => TMsg::Ping(b),
                AxMsg::Pong(b) => TMsg::Pong(b),
                AxMsg::Close(_) => break,
            };
            if p_tx.send(m).await.is_err() {
                break;
            }
        }
        let _ = p_tx.close().await;
    };
    let to_browser = async {
        while let Some(Ok(m)) = p_rx.next().await {
            let m = match m {
                TMsg::Text(t) => AxMsg::text(t.as_str()),
                TMsg::Binary(b) => AxMsg::binary(b),
                TMsg::Ping(b) => AxMsg::Ping(b),
                TMsg::Pong(b) => AxMsg::Pong(b),
                TMsg::Close(_) => break,
                TMsg::Frame(_) => continue,
            };
            if b_tx.send(m).await.is_err() {
                break;
            }
        }
        let _ = b_tx.close().await;
    };
    tokio::select! {
        _ = to_part => {}
        _ = to_browser => {}
    }
}

/// `/nodens/<rest>`: Nodens' feed (`api/v1/supervisor/...`), read-only.
async fn nodens(State(state): State<Arc<AppState>>, req: Request<Body>) -> Response {
    let p = match admin_or(&req) {
        Ok(p) => p,
        Err(r) => return *r,
    };
    let Some(root) = nodens_url(&state) else {
        return bad(
            StatusCode::NOT_FOUND,
            "No Nodens Supervisor is configured here.",
        );
    };
    let raw = req.uri().path().to_string();
    let rest = &raw[NODENS_PREFIX.len()..];
    if !rest.starts_with("/api/v1/supervisor/") || !clean(rest) {
        return bad(StatusCode::NOT_FOUND, "Only Nodens' feed is here.");
    }
    let up = Upstream {
        root,
        token: None,
        cookie: false,
    };
    forward(&state, up, p, rest.to_string(), req, NODENS_PREFIX).await
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// `/nodens/`: Nodens has no pages of its own; this one says how it is and links its feed.
async fn nodens_page(State(state): State<Arc<AppState>>, req: Request<Body>) -> Response {
    if let Err(r) = admin_or(&req) {
        return *r;
    }
    let Some(root) = nodens_url(&state) else {
        return bad(
            StatusCode::NOT_FOUND,
            "No Nodens Supervisor is configured here.",
        );
    };
    let (status, detail) = probe_nodens(&root).await;
    let part = crate::parts::get("supervisor");
    let restarts = part.as_ref().map(|p| p.restarts).unwrap_or(0);
    let last = part
        .as_ref()
        .and_then(|p| p.last_error.clone())
        .unwrap_or_default();
    let glance = if state.glance.is_some() {
        r#"<li><a href="/?glance=1#glance">Glance</a>: the live dashboard on this feed</li>"#
    } else {
        ""
    };
    let html = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Nodens Supervisor</title><style>
:root{{color-scheme:light dark;--bg:#fff;--fg:#1b1b1f;--mut:#666;--line:#ddd;--ok:#1a7f37;--bad:#c62828}}
@media (prefers-color-scheme:dark){{:root{{--bg:#16161a;--fg:#e8e8ec;--mut:#9a9aa5;--line:#2c2c33;--ok:#4ac26b;--bad:#ff6b6b}}}}
body{{background:var(--bg);color:var(--fg);font:14px/1.5 system-ui,sans-serif;margin:0;padding:24px 16px;max-width:720px;margin-inline:auto}}
h1{{font-size:20px;margin:0 0 4px}}p,li{{color:var(--mut)}}a{{color:inherit}}code{{font-size:12px}}
.st{{display:inline-flex;gap:6px;align-items:center;border:1px solid var(--line);border-radius:6px;padding:4px 10px;margin:8px 0}}
.dot{{width:8px;height:8px;border-radius:50%;background:var(--{cls})}}
</style></head><body>
<h1>Nodens Supervisor</h1>
<p>The guardian: fans, thermals, clocks and GPU health. It has no pages of its own; its feed is below, through this web UI.</p>
<div class="st" data-status="{status}"><span class="dot"></span><span>{status}</span><span>{detail}</span></div>
{restarts_line}
<ul>
{glance}
<li><a href="api/v1/supervisor/snapshot">Snapshot</a> (JSON)</li>
<li><a href="api/v1/supervisor/history?range=1h">History, last hour</a> (JSON)</li>
<li><a href="api/v1/supervisor/stream">Live stream</a> (server-sent events)</li>
</ul>
<p><a href="/">Back to the web UI</a></p>
</body></html>"#,
        cls = if status == "up" { "ok" } else { "bad" },
        status = status,
        detail = esc(&detail),
        glance = glance,
        restarts_line = if restarts > 0 || !last.is_empty() {
            format!(
                "<p>Restarts in this container: {restarts}{}</p>",
                if last.is_empty() {
                    String::new()
                } else {
                    format!(". Last error: <code>{}</code>", esc(&last))
                }
            )
        } else {
            String::new()
        },
    );
    let mut r = Response::new(Body::from(html));
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'self'",
        ),
    );
    h.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static("SAMEORIGIN"),
    );
    r
}

/// One entry of the Parts menu.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LauncherPart {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    /// Same-origin URL to open.
    pub url: String,
    /// `up`, `down`, `restarting` or `unknown`.
    pub status: &'static str,
    pub detail: String,
}

fn part_state(name: &str) -> Option<(&'static str, String)> {
    let p = crate::parts::get(name)?;
    match p.state {
        crate::parts::PartState::Running => None,
        crate::parts::PartState::Restarting => Some((
            "restarting",
            p.last_error
                .unwrap_or_else(|| format!("restarting (restart {})", p.restarts)),
        )),
        crate::parts::PartState::Stopped => {
            Some(("down", p.last_error.unwrap_or_else(|| "stopped".into())))
        }
    }
}

async fn get_status(url: &str, headers: HeaderMap) -> Result<(u16, Value), String> {
    let r = client()
        .get(url)
        .headers(headers)
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                "no answer in time".to_string()
            } else {
                "not reachable".to_string()
            }
        })?;
    let st = r.status().as_u16();
    Ok((st, r.json().await.unwrap_or(Value::Null)))
}

fn probe_headers() -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(NO_SWITCH, HeaderValue::from_static("1"));
    h
}

async fn probe_nodens(root: &str) -> (&'static str, String) {
    match get_status(
        &format!("{root}/api/v1/supervisor/snapshot"),
        probe_headers(),
    )
    .await
    {
        Ok((200, _)) => ("up", String::new()),
        Ok((s, _)) => ("down", format!("answered {s}")),
        Err(e) => ("down", e),
    }
}

/// `GET /api/parts/launcher`: the parts here, for the header's Parts menu (admins).
async fn launcher(State(state): State<Arc<AppState>>, req: Request<Body>) -> Response {
    let p = match principal_of(&req).filter(|p| p.admin) {
        Some(p) => p,
        None => return bad(StatusCode::FORBIDDEN, "Only an admin can do that."),
    };
    let mut parts = Vec::new();
    let sothoth = sothoth_upstream(&state);
    let nodens = nodens_url(&state);
    let sothoth_probe = async {
        let up = sothoth.as_ref()?;
        let live = get_status(&format!("{}/health/liveliness", up.root), probe_headers()).await;
        let session = get_status(
            &format!("{}/admin/session", up.root),
            out_headers(up, &p, &Method::GET, "/admin/session", &HeaderMap::new()),
        )
        .await
        .ok();
        let comfy = get_status(
            &format!("{}/comfyui/system_stats", up.root),
            out_headers(
                up,
                &p,
                &Method::GET,
                "/comfyui/system_stats",
                &HeaderMap::new(),
            ),
        )
        .await;
        Some((live, session, comfy))
    };
    let nodens_probe = async {
        match &nodens {
            Some(root) => Some(probe_nodens(root).await),
            None => None,
        }
    };
    let (s, n) = tokio::join!(sothoth_probe, nodens_probe);
    if let (Some(up), Some((live, session, comfy))) = (&sothoth, s) {
        let (mut status, mut detail) = match &live {
            Ok((200, _)) => ("up", String::new()),
            Ok((st, _)) => ("down", format!("answered {st}")),
            Err(e) => ("down", e.clone()),
        };
        let mut control = true;
        if let Some((200, v)) = &session {
            let name = v["name"].as_str().unwrap_or("Sothoth");
            let version = v["version"].as_str().unwrap_or("");
            detail = format!("{name} v{version}");
            control = v["controlPlane"].as_bool().unwrap_or(true);
            if up.token.is_none() {
                detail.push_str(" · sign in with an admin key (no link)");
            } else if !v["admin"].as_bool().unwrap_or(false) {
                detail.push_str(" · the router did not accept this server's link");
            }
        }
        if let Some((st, why)) = part_state("router") {
            status = st;
            detail = why;
        }
        parts.push(LauncherPart {
            id: "sothoth",
            name: "Sothoth Router admin",
            description: "Servers, cards, engines, layouts, routes, jobs and the audit.",
            url: "/sothoth/admin/".into(),
            status,
            detail: detail.clone(),
        });
        if control {
            parts.push(LauncherPart {
                id: "engine-store",
                name: "Engine store",
                description: "Install and update engines on the GPU servers.",
                url: "/sothoth/admin/#store".into(),
                status,
                detail: String::new(),
            });
        }
        let (cs, cd) = match (&comfy, status) {
            (_, "restarting") | (_, "down") => (status, "through Sothoth".to_string()),
            (Ok((200, _)), _) => ("up", String::new()),
            (Ok((503, v)), _) => (
                "down",
                v["error"]
                    .as_str()
                    .unwrap_or("no ComfyUI is available")
                    .to_string(),
            ),
            (Ok((401 | 403, _)), _) => ("unknown", "needs a router sign-in".into()),
            (Ok((st, _)), _) => ("unknown", format!("answered {st}")),
            (Err(e), _) => ("down", e.clone()),
        };
        parts.push(LauncherPart {
            id: "comfyui",
            name: "ComfyUI",
            description: "Image workflows on the GPU servers, through Sothoth.",
            url: "/comfyui/".into(),
            status: cs,
            detail: cd,
        });
    }
    if let (Some(_), Some((mut status, mut detail))) = (&nodens, n) {
        if let Some((st, why)) = part_state("supervisor") {
            status = st;
            detail = why;
        }
        parts.push(LauncherPart {
            id: "nodens",
            name: "Nodens Supervisor",
            description: "Fans, thermals, clocks and GPU health: status and live feed.",
            url: "/nodens/".into(),
            status,
            detail,
        });
    }
    if state.glance.is_some() {
        parts.push(LauncherPart {
            id: "glance",
            name: "Glance",
            description: "The GPU host's live dashboard.",
            url: "/?glance=1#glance".into(),
            status: "up",
            detail: String::new(),
        });
    }
    let mut r = axum::Json(json!({ "parts": parts })).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn part_paths() {
        assert!(is_part_path("/sothoth"));
        assert!(is_part_path("/sothoth/admin/"));
        assert!(is_part_path("/comfyui/ws"));
        assert!(is_part_path("/nodens/"));
        assert!(!is_part_path("/sothothx"));
        assert!(!is_part_path("/api/parts"));
    }

    #[test]
    fn paths_stay_inside() {
        assert!(clean("/admin/api/state"));
        assert!(!clean("/admin/../etc"));
        assert!(!clean("/admin/%2e%2e/x"));
        assert!(!clean("/admin/a%2fb"));
        assert!(!clean("/admin\\x"));
    }

    #[test]
    fn only_the_router_cookie_is_passed() {
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            HeaderValue::from_static("abhoth_session=web; abhoth_router_session=r1; x=y"),
        );
        assert_eq!(
            router_cookie(&h).as_deref(),
            Some("abhoth_router_session=r1")
        );
        let up = Upstream {
            root: "http://127.0.0.1:1".into(),
            token: Some(b"t".repeat(40)),
            cookie: false,
        };
        let p = Principal {
            user_id: 1,
            username: "a".into(),
            admin: true,
            via: crate::login::Via::Session {
                id: 1,
                csrf: "c".into(),
            },
        };
        h.insert(
            router_link::ACTING_USER_HEADER,
            HeaderValue::from_static("forged"),
        );
        h.insert("x-forwarded-for", HeaderValue::from_static("1.2.3.4"));
        h.insert(header::ACCEPT, HeaderValue::from_static("text/html"));
        let out = out_headers(&up, &p, &Method::GET, "/admin/session", &h);
        assert!(
            out.get(header::COOKIE).is_none(),
            "linked: no cookie at all"
        );
        assert!(out.get("x-forwarded-for").is_none());
        assert_ne!(out[router_link::ACTING_USER_HEADER], "forged");
        assert_eq!(out[NO_SWITCH], "1");
        assert_eq!(out[header::ACCEPT], "text/html");
        let up = Upstream {
            token: None,
            cookie: true,
            ..up
        };
        let out = out_headers(&up, &p, &Method::GET, "/admin/session", &h);
        assert_eq!(out[header::COOKIE], "abhoth_router_session=r1");
        assert!(out.get(router_link::ACTING_USER_HEADER).is_none());
    }
}
