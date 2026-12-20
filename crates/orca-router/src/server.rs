//! HTTP front: one dispatcher per listener kind. The main listener speaks LiteLLM's surface plus
//! the qfn-lb card paths; the compatibility listeners speak qfn-lb (`:8092`) and pig-slots
//! (`:8099`) on every path.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, Method};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::config::Snapshot;
use crate::proxy::{self, RequestCtx, json_response};
use crate::state::AppState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// LiteLLM's surface (`:8010`) plus `/a/`, `/b/`, `/<engine>/` and `/slots/...`.
    Gateway,
    /// qfn-lb on every path (`/` = the main engine's pool).
    Lb,
    /// pig-slots on every path.
    Slots,
}

#[derive(Clone)]
struct Ctx {
    st: Arc<AppState>,
    mode: Mode,
}

pub fn app(st: Arc<AppState>, mode: Mode) -> Router {
    Router::new()
        .fallback(dispatch)
        .with_state(Ctx { st, mode })
}

/// Serve `app` on a bound listener until `shutdown` resolves.
pub async fn serve(
    listener: tokio::net::TcpListener,
    st: Arc<AppState>,
    mode: Mode,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(
        listener,
        app(st, mode).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
}

fn not_found() -> Response {
    json_response(404, &json!({"detail": "Not Found"}))
}

async fn dispatch(State(cx): State<Ctx>, req: Request) -> Response {
    let st = cx.st.clone();
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0);
    let client = req
        .headers()
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(|s| s.trim().to_string())
        .or_else(|| peer.map(|p| p.ip().to_string()))
        .unwrap_or_default();
    let loopback = peer.is_some_and(|p| p.ip().is_loopback());
    let mut ctx = RequestCtx {
        id: st.next_id(),
        client,
        started: Some(Instant::now()),
        peer: peer.map(|p| p.ip()),
        who: None,
    };
    // A bridge dialling in (ROUTER-MEDIA-PLAN.md 13.1): a WebSocket, before any body is read.
    if cx.mode == Mode::Gateway
        && crate::bridges::ws::is_bridge_path(req.method(), req.uri().path())
    {
        return crate::bridges::ws::upgrade(st.bridges.get().cloned(), req).await;
    }
    // An avatar's device stream (AVATARS.md 10): a WebSocket with the avatar's own key.
    if cx.mode == Mode::Gateway
        && orca_avatars::listen::stream_id(req.method(), req.uri().path()).is_some()
        && let Some(n) = st.avatars.get()
    {
        return orca_avatars::listen::upgrade(n.clone(), req).await;
    }
    // Who is calling the HTTP API (logged on every request), and with `access.require_keys` a
    // keyless caller from off this machine is refused here (before any body is read).
    if keyed_path(&st, cx.mode, req.method(), req.uri()) {
        match caller(&st, req.headers(), ctx.peer, req.method(), req.uri().path()).await {
            Ok(who) => ctx.who = who,
            Err(r) => {
                let agent = req
                    .headers()
                    .get("user-agent")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                return refused(&st, &ctx, agent, req.method(), req.uri().path(), r);
            }
        }
    }
    // D153: media routes, before the body is read (each has its own limit; answers stream).
    if cx.mode == Mode::Gateway
        && st.bridges.get().is_some()
        && let Some(route) = crate::media::route_of(req.method(), req.uri().path())
    {
        return crate::media::handle(st, ctx, route, req).await;
    }
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let path_q = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| path.clone());
    let headers = req.headers().clone();
    let snap = st.snapshot();
    let limit = snap.config.settings.max_body_bytes;
    let raw = match axum::body::to_bytes(req.into_body(), limit).await {
        Ok(b) => b,
        Err(_) => {
            return proxy::error(413, "request body too large", "invalid_request_error", None);
        }
    };

    match cx.mode {
        Mode::Slots => return crate::slots::http(&st, &method, &path, &raw).await,
        Mode::Lb => {
            let (cards, rest) = lb_target(&snap, &path_q).unwrap_or((snap.main_pool(), path_q));
            return proxy::lb(st, ctx, cards, method, rest, headers, raw).await;
        }
        Mode::Gateway => {}
    }

    match (method.clone(), path.as_str()) {
        (Method::POST, "/v1/chat/completions" | "/chat/completions") => {
            proxy::chat(st, ctx, headers, raw).await
        }
        // what a client may prefer per media kind (media/choices.rs, media/prefer.rs)
        (Method::GET, orca_core::router_mode::ENGINES_PATH) => {
            crate::media::engines(&st, &path_q, &headers, peer.map(|p| p.ip())).await
        }
        (Method::GET, "/v1/models" | "/models") => match media_kind(&path_q) {
            // D153: `?kind=image|tts|stt|music|video|media` lists the inventory's media models
            Some(k) if st.bridges.get().is_some() => {
                let c = st.bridges.get().expect("checked").config();
                json_response(200, &crate::media::models(&c, &k))
            }
            _ => {
                // routes that only rename a listed model are listed once, under its name
                let routes = st
                    .control
                    .get()
                    .map(|cp| cp.backend.routes())
                    .unwrap_or_default();
                json_response(200, &models_with_routes(&snap, &routes))
            }
        },
        (Method::GET, "/v1/model/info" | "/model/info") => json_response(200, &model_info(&snap)),
        // D149: what this server is, and the models with their metadata (read-only).
        (Method::GET, orca_core::router_mode::WELL_KNOWN_PATH) => {
            crate::discovery::well_known(&st, peer.map(|p| p.ip())).await
        }
        (Method::GET, orca_core::router_mode::MODELS_PATH) => {
            crate::discovery::models(&st, &headers, peer.map(|p| p.ip())).await
        }
        // LAYOUTS-V2.md 4.4: what agents can use now, per kind (read-only).
        (Method::GET, orca_core::router_available::AVAILABLE_PATH) => {
            let q = path_q.split_once('?').map(|(_, q)| q);
            crate::available::handle(&st, q, &headers, peer.map(|p| p.ip())).await
        }
        (Method::GET, orca_core::router_mode::PLAN_PATH) if st.control.get().is_some() => {
            let q = path_q.split_once('?').map(|(_, q)| q);
            crate::user_plan::handle(&st, q, &headers, peer.map(|p| p.ip())).await
        }
        // D149: asking for a key (an admin approves it in the web UI); never switches.
        (Method::POST, orca_core::router_mode::KEY_REQUESTS_PATH) => {
            crate::key_requests::start(&st, peer.map(|p| p.ip()), &raw).await
        }
        (Method::POST, orca_core::router_mode::KEY_REQUESTS_POLL_PATH) => {
            crate::key_requests::poll(&st, peer.map(|p| p.ip()), &raw).await
        }
        (Method::GET, "/health/liveliness" | "/health/liveness") => {
            json_response(200, &Value::String("I'm alive!".into()))
        }
        (Method::GET, "/health") => {
            json_response(200, &json!({"status": "ok", "service": "abhoth-router"}))
        }
        (Method::GET, "/status") => json_response(200, &status(&st)),
        (Method::GET, "/observe") => {
            let q = path_q.split_once('?').map(|(_, q)| q);
            json_response(200, &crate::observe::view(&st, q))
        }
        (Method::GET, "/metrics") => {
            let mut text = crate::status::metrics_text(&st);
            if let Some(cp) = st.control.get() {
                text.push_str(&crate::control_api::metrics_text(cp));
            }
            text.push_str(&crate::claude::metrics_text(&st));
            text.push_str(&crate::codex::metrics_text(&st));
            let mut r = text.into_response();
            r.headers_mut().insert(
                "content-type",
                HeaderValue::from_static("text/plain; version=0.0.4"),
            );
            r
        }
        // The control plane's routes exist only while it is on; off, these paths go where they
        // went before it existed.
        (Method::GET, "/v1/abhoth/view" | "/v1/abhoth/events") if st.control.get().is_some() => {
            let cp = st.control.get().expect("checked");
            crate::control_api::user_view::handle(cp, &path, &headers, peer.map(|p| p.ip())).await
        }
        // Nyarlathotep (AVATARS.md): the avatars' own endpoints (each avatar's key) and the
        // Avatars tab's API (admins).
        (_, p) if orca_avatars::http::is_public_path(p) && st.avatars.get().is_some() => {
            let n = st.avatars.get().expect("checked");
            crate::avatars::public(n, &method, p, &headers, raw, &ctx.client).await
        }
        (_, p) if orca_avatars::http::is_admin_path(p) && st.avatars.get().is_some() => {
            let n = st.avatars.get().expect("checked");
            crate::avatars::admin(
                &st,
                n,
                &method,
                p,
                path_q.split_once('?').map(|(_, q)| q),
                &headers,
                peer.map(|p| p.ip()),
                raw,
            )
            .await
        }
        // D151: the router's own admin pages (and their sign-in) on this port.
        (_, p) if crate::admin_ui::is_ui_path(p) => {
            crate::admin_ui::handle(
                &st,
                &method,
                p,
                path_q.split_once('?').map(|(_, q)| q),
                &headers,
                peer.map(|p| p.ip()),
                &raw,
            )
            .await
        }
        (_, p)
            if (p == "/admin/api/gateway" || p.starts_with("/admin/api/gateway/"))
                && st.admin_plane().is_some() =>
        {
            let cp = st.admin_plane().expect("checked");
            crate::admin_ui::gateway(&st, cp, &method, p, &headers, peer.map(|p| p.ip()), &raw)
                .await
        }
        // the subscription engines' sign-in and sign-out (crate::sublogin)
        (_, p) if crate::sublogin::is_path(p) && st.admin_plane().is_some() => {
            let cp = st.admin_plane().expect("checked");
            crate::sublogin::handle(&st, cp, &method, p, &headers, peer.map(|p| p.ip()), &raw).await
        }
        (_, p)
            if (p == "/admin/api" || p.starts_with("/admin/api/"))
                && st.admin_plane().is_some() =>
        {
            let cp = st.admin_plane().expect("checked");
            crate::control_api::handle(
                cp,
                st.bridges.get(),
                &method,
                &path_q,
                &headers,
                peer.map(|p| p.ip()),
                &raw,
            )
            .await
        }
        (_, p) if p.starts_with("/admin/") => {
            if !loopback && !admin_allowed(&snap, &headers) {
                return proxy::error(403, "admin endpoints are loopback-only", "forbidden", None);
            }
            admin(&st, &method, p, &raw).await
        }
        (_, p) if p.starts_with("/slots/") || p == "/slots" => {
            let sub = p.strip_prefix("/slots").unwrap_or("/");
            crate::slots::http(&st, &method, if sub.is_empty() { "/" } else { sub }, &raw).await
        }
        (_, "/ondemand") => json_response(200, &crate::ondemand::view(&st).await),
        _ => match lb_target(&snap, &path_q) {
            Some((cards, rest)) => proxy::lb(st, ctx, cards, method, rest, headers, raw).await,
            None => not_found(),
        },
    }
}

fn media_kind(path_q: &str) -> Option<String> {
    let q = path_q.split_once('?')?.1;
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == "kind" && !v.is_empty() && v != "llm" && v != "chat").then(|| v.to_string())
    })
}

/// An admin key file, when configured, also allows admin calls from the LAN.
pub(crate) fn admin_allowed(snap: &Snapshot, headers: &axum::http::HeaderMap) -> bool {
    let Some(file) = snap.config.settings.admin_key_file.as_deref() else {
        return false;
    };
    let Ok(key) = std::fs::read_to_string(file) else {
        return false;
    };
    let want = format!("Bearer {}", key.trim());
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == want)
}

/// `/a/v1/...` -> (["A"], "/v1/..."); `/ninfer/...` -> the engine's cards.
pub fn lb_target(snap: &Snapshot, path_q: &str) -> Option<(Vec<String>, String)> {
    let trimmed = path_q.strip_prefix('/')?;
    let (seg, rest) = match trimmed.find(['/', '?']) {
        Some(i) => (&trimmed[..i], &trimmed[i..]),
        None => (trimmed, ""),
    };
    if seg.is_empty() {
        return None;
    }
    let cards = snap.lb_cards(seg)?;
    let rest = if rest.starts_with('/') {
        rest.to_string()
    } else {
        format!("/{rest}")
    };
    Some((cards, rest))
}

/// GET /v1/models, LiteLLM's shape: one entry per name, `owned_by: "openai"` (load-bearing for
/// OpenOrca's ServerIdentity gateway detection).
pub fn models(snap: &Snapshot) -> Value {
    models_with_routes(snap, &[])
}

/// [`models`], with the control plane's routes: a route that only renames another listed
/// model (`inkling-2-mini` for `inkling2-mini`, see `discovery::alias_targets`) is not listed,
/// so each model shows once under its own name. The alias's deployment stays, so a request
/// naming it is still served.
pub fn models_with_routes(
    snap: &Snapshot,
    routes: &[crate::control_api::model::RouteView],
) -> Value {
    let names: Vec<&str> = snap
        .config
        .deployments
        .iter()
        .map(|d| d.name.as_str())
        .collect();
    let folded: Vec<String> = crate::discovery::alias_targets(routes)
        .into_iter()
        .filter(|(a, t)| a != t && names.contains(&t.as_str()))
        .map(|(a, _)| a)
        .collect();
    let mut seen: Vec<&str> = Vec::new();
    let mut data = Vec::new();
    for d in &snap.config.deployments {
        if seen.contains(&d.name.as_str()) || folded.contains(&d.name) {
            continue;
        }
        seen.push(&d.name);
        let mut m = Map::new();
        m.insert("id".into(), json!(d.name));
        m.insert("object".into(), json!("model"));
        m.insert("created".into(), json!(1677610602));
        m.insert("owned_by".into(), json!("openai"));
        if let Some(n) = d.max_input_tokens() {
            m.insert("max_input_tokens".into(), json!(n));
            // the same window as OpenRouter (`context_length`) and vLLM / ninfer
            // (`max_model_len`, which OpenOrca's server identity reads) name it; only for names
            // that serve now (a client takes the smallest listed)
            if live(snap, d) {
                m.insert("context_length".into(), json!(n));
                m.insert("max_model_len".into(), json!(n));
            }
        }
        if let Some(n) = max_output(d) {
            m.insert("max_output_tokens".into(), json!(n));
        }
        data.push(Value::Object(m));
    }
    // `auto`: the router picks a live chat model (last, so a client that takes the first name
    // still gets a real one)
    if !seen.contains(&crate::proxy::AUTO) && crate::proxy::auto_model(snap).is_some() {
        data.push(
            json!({"id": crate::proxy::AUTO, "object": "model", "created": 1677610602,
                         "owned_by": "openai"}),
        );
    }
    json!({"data": data, "object": "list"})
}

/// A deployment on cards that are all online (not the relay's names).
fn live(snap: &Snapshot, d: &crate::config::Deployment) -> bool {
    !d.relay
        && !d.cards.is_empty()
        && d.cards
            .iter()
            .all(|c| snap.config.upstreams.get(c).is_some_and(|u| u.online))
}

/// LiteLLM reports max_output_tokens = max_input_tokens for deployments on a card and none for
/// the relay ones (observed 2026-11-25); an explicit value wins.
fn max_output(d: &crate::config::Deployment) -> Option<i64> {
    d.model_info
        .get("max_output_tokens")
        .and_then(Value::as_i64)
        .or_else(|| if d.relay { None } else { d.max_input_tokens() })
}

/// GET /v1/model/info: our keys only (no cost fields, never a key), `gateway_rev` = config rev.
pub fn model_info(snap: &Snapshot) -> Value {
    let mut data = Vec::new();
    for d in &snap.config.deployments {
        let base = if d.relay {
            snap.config
                .relay
                .as_ref()
                .map(|r| r.url.clone())
                .unwrap_or_default()
        } else {
            d.cards
                .iter()
                .filter_map(|c| snap.config.upstreams.get(c))
                .map(|u| format!("{}/v1", u.url.trim_end_matches('/')))
                .collect::<Vec<_>>()
                .join(",")
        };
        let mut h = Sha256::new();
        h.update(format!("{}|{}|{}", d.name, d.served_id, base).as_bytes());
        let id: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let mut mi = Map::new();
        mi.insert("id".into(), json!(id));
        // LiteLLM leaves out our keys whose value is null (e.g. "cards": null)
        for (k, v) in &d.model_info {
            if k != "gateway_rev" && !v.is_null() {
                mi.insert(k.clone(), v.clone());
            }
        }
        // LiteLLM: null in model_info when unknown (the relay names)
        mi.insert(
            "max_output_tokens".into(),
            max_output(d).map_or(Value::Null, |n| json!(n)),
        );
        if let Some(n) = d.max_input_tokens().filter(|_| live(snap, d)) {
            mi.insert("context_length".into(), json!(n));
            mi.insert("max_model_len".into(), json!(n));
        }
        mi.insert("gateway_rev".into(), json!(snap.config.rev));
        let mut lp = Map::new();
        lp.insert("model".into(), json!(format!("openai/{}", d.served_id)));
        lp.insert("api_base".into(), json!(base));
        // shown as LiteLLM shows it (the drop itself happens in rewrite)
        if !d.drop_params.is_empty() {
            lp.insert("additional_drop_params".into(), json!(d.drop_params));
        }
        // the defaults filled in when a request leaves them out (sampling included), as
        // LiteLLM lists its litellm_params
        for (k, v) in &d.params {
            lp.entry(k.clone()).or_insert_with(|| v.clone());
        }
        data.push(json!({
            "model_name": d.name,
            "litellm_params": lp,
            "model_info": mi,
        }));
    }
    json!({"data": data})
}

/// GET /status: one JSON for the dash.
pub fn status(st: &AppState) -> Value {
    crate::status::status(st)
}

async fn admin(st: &Arc<AppState>, method: &Method, path: &str, raw: &Bytes) -> Response {
    match (method.clone(), path) {
        (Method::POST, "/admin/reload") => match crate::reload::reload_now(st) {
            Ok(msg) => json_response(200, &json!({"ok": true, "message": msg})),
            Err(e) => json_response(400, &json!({"ok": false, "error": e})),
        },
        (Method::POST, p) if p.starts_with("/admin/cards/") => {
            // /admin/cards/<card>/drain | /undrain
            let rest = &p["/admin/cards/".len()..];
            let mut parts = rest.split('/');
            let card = parts.next().unwrap_or("").to_uppercase();
            let action = parts.next().unwrap_or("");
            crate::ondemand::card_admin(st, &card, action, raw).await
        }
        _ => not_found(),
    }
}

/// Paths that run models: chat, the model lists, media (and `/comfyui`), the card paths
/// (`/a/...`, `/<engine>/...`) and every path of the `:8092` pool. Health, status, metrics,
/// discovery, key requests, the admin pages and the slots/profiles listeners are not.
fn keyed_path(st: &AppState, mode: Mode, method: &Method, uri: &axum::http::Uri) -> bool {
    let path = uri.path();
    match mode {
        Mode::Slots => false,
        Mode::Lb => !path.starts_with("/health"),
        Mode::Gateway => {
            if crate::bridges::ws::is_bridge_path(method, path) {
                return false;
            }
            if crate::media::route_of(method, path).is_some() {
                return true;
            }
            match path {
                "/v1/chat/completions"
                | "/chat/completions"
                | "/v1/completions"
                | "/completions"
                | "/v1/embeddings"
                | "/embeddings"
                | "/v1/models"
                | "/models"
                | "/v1/model/info"
                | "/model/info" => true,
                p if p == orca_core::router_mode::ENGINES_PATH => true,
                p if crate::admin_ui::is_ui_path(p)
                    || orca_avatars::http::is_public_path(p)
                    || p.starts_with("/admin")
                    || p.starts_with("/slots")
                    || p.starts_with("/health")
                    || p.starts_with("/v1/abhoth/")
                    || p.starts_with("/.well-known/") =>
                {
                    false
                }
                _ => {
                    let path_q = uri
                        .path_and_query()
                        .map(|p| p.as_str().to_string())
                        .unwrap_or_else(|| path.to_string());
                    lb_target(&st.snapshot(), &path_q).is_some()
                }
            }
        }
    }
}

/// The caller's label for the log, or the refusal (401 for a bad key or, with
/// `require_keys`, none; 503 when the accounts server can't vouch for a key).
async fn caller(
    st: &AppState,
    headers: &axum::http::HeaderMap,
    peer: Option<std::net::IpAddr>,
    method: &Method,
    path: &str,
) -> Result<Option<String>, (u16, &'static str)> {
    let Some(cp) = st.admin_plane() else {
        return Ok(None);
    };
    match cp
        .access
        .authenticate(headers, peer, method.as_str(), path)
        .await
    {
        Ok(p) => {
            if cp.access.keyless_refused(&p, peer, headers) {
                return Err((
                    401,
                    "this router needs an API key: send Authorization: Bearer abk_... (ask an admin for a service key, or request one in the app)",
                ));
            }
            Ok(Some(p.label()))
        }
        // Enforcing: a key that is not good is refused, except from this machine. Not
        // enforcing: let it in as before (keyless LAN callers were never asked for one), and
        // name it in the log.
        Err(crate::access::AuthError::Unauthorized(m)) => {
            if cp.access.bad_key_refused(peer, headers) {
                Err((401, m))
            } else {
                Ok(Some("invalid-key".into()))
            }
        }
        Err(crate::access::AuthError::Unavailable) => {
            if cp.access.bad_key_refused(peer, headers) {
                Err((503, "the accounts server could not check the key"))
            } else {
                Ok(Some("unchecked-key".into()))
            }
        }
    }
}

/// Answer a refused request: logged (no key ever) and, once per caller and path per 10
/// minutes, written to the audit.
fn refused(
    st: &AppState,
    ctx: &RequestCtx,
    agent: &str,
    method: &Method,
    path: &str,
    (status, msg): (u16, &'static str),
) -> Response {
    let mut rec = Map::new();
    rec.insert(
        "at".into(),
        json!(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
    );
    rec.insert("id".into(), json!(ctx.id));
    rec.insert("client".into(), json!(ctx.client));
    rec.insert("path".into(), json!(path));
    rec.insert("peer".into(), json!(ctx.peer.map(|p| p.to_string())));
    rec.insert("agent".into(), json!(agent));
    rec.insert("kind".into(), json!("refused"));
    rec.insert("status".into(), json!(status));
    rec.insert("error".into(), json!(msg));
    st.log.write(&Value::Object(rec));
    if let Some(cp) = st.admin_plane()
        && audit_due(&format!("{}|{}|{}", ctx.client, method, path))
    {
        cp.backend.record(
            &format!("ip:{}", ctx.client),
            "access.refused",
            path,
            "",
            "",
            "",
            msg,
        );
    }
    // the peer and user agent too, so a keyless caller can be found (a forwarded `client`
    // hides the hop that sent it)
    let agent: String = agent.chars().take(80).collect();
    tracing::info!(
        "refused {method} {path} from {} (peer {}, agent {agent:?}): {status} {msg}",
        ctx.client,
        ctx.peer.map(|p| p.to_string()).unwrap_or_default()
    );
    proxy::error(
        status,
        msg,
        if status == 401 {
            "authentication_error"
        } else {
            "service_unavailable"
        },
        None,
    )
}

/// One audit row per caller and path per 10 minutes (a polling client is not a flood).
fn audit_due(k: &str) -> bool {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static SEEN: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);
    let mut g = SEEN.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    let now = Instant::now();
    m.retain(|_, t| now.duration_since(*t).as_secs() < 600);
    if m.contains_key(k) {
        return false;
    }
    if m.len() < 10_000 {
        m.insert(k.to_string(), now);
    }
    true
}
