//! The app's local server (D160): the webview loads `http://127.0.0.1:<port>/`, and this server
//! passes every request on to the web UI host with this device's key, so the phone runs the
//! host's own React client (chat, shared sessions, media, admin) same-origin, websockets and
//! server-sent events included. The key never reaches the page.
//!
//! * A per-launch secret (an HttpOnly cookie set by `/local/enter?t=…`) gates every request, so
//!   no other app on the phone can use the proxy (it listens on loopback only).
//! * Before sign-in, `/` is the connect page: the hub's address, then "Sign in with Abhoth"
//!   (the hub's consent page in this webview, back to `/sso/device-callback`).
//! * `/local/state`, `/local/connect`, `/local/sign-out`, `/local/update` are the app's own.
//! * The hub's cookies never reach the webview; a refused key (revoked) signs the app out.
//! * Notifications (FCM, when the APK has Firebase): the Android side keeps the registration
//!   token in `<files>/fcm-token`; [`push_loop`] registers it at the hub with the device key, and
//!   writes `<files>/abhoth-device-dir` so the notification actions (Allow, Deny, Answer) can
//!   find the key and answer the hub themselves.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ws::{Message as AxMessage, WebSocketUpgrade};
use axum::extract::{FromRequestParts, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{any, get, post};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message as TMessage;

use crate::device::{
    CALLBACK_PATH, DEVICE_TOKEN_PATH, Saved, Store, TokenRequest, TokenResponse, authorize_url,
    newer, origin, random,
};
use crate::net_error::describe_http_error;

pub const COOKIE: &str = "abhoth_app";
/// Where releases are listed (the in-app update check).
pub const RELEASES_API: &str = "https://api.github.com/repos/madninjaskillz/abhoth/releases/latest";

struct SignIn {
    verifier: String,
    hub: String,
    redirect: String,
}

pub struct App {
    pub port: u16,
    /// The Media screen's kept files (media.rs): `<files>/media` on Android.
    pub media_dir: std::path::PathBuf,
    pub secret: String,
    pub version: String,
    pub platform: String,
    store: Store,
    saved: Mutex<Saved>,
    sign_ins: Mutex<HashMap<String, SignIn>>,
    http: reqwest::Client,
}

impl App {
    /// The hub's origin, once set (the window keeps its pages, for the sign-in).
    pub fn hub_origin(&self) -> Option<String> {
        self.saved.lock().unwrap().hub.clone()
    }

    fn hub_and_key(&self) -> Option<(String, String)> {
        let s = self.saved.lock().unwrap();
        Some((s.hub.clone()?, s.key.clone()?))
    }

    fn update(&self, f: impl FnOnce(&mut Saved)) {
        let mut s = self.saved.lock().unwrap();
        f(&mut s);
        let _ = self.store.save(&s);
    }

    fn device_name(&self) -> String {
        self.saved
            .lock()
            .unwrap()
            .device_name
            .clone()
            .unwrap_or_else(|| "Abhoth on Android".into())
    }
}

/// Start on a free loopback port. Returns the app state (its port and launch secret).
pub async fn start(
    data_dir: &std::path::Path,
    version: &str,
    platform: &str,
) -> std::io::Result<Arc<App>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let store = Store::new(data_dir);
    let saved = store.load();
    let media_dir = files_dir(data_dir)
        .unwrap_or_else(|| data_dir.to_path_buf())
        .join("media");
    let app = Arc::new(App {
        port,
        media_dir,
        secret: random(32),
        version: version.into(),
        platform: platform.into(),
        store,
        saved: Mutex::new(saved),
        sign_ins: Mutex::new(HashMap::new()),
        http: http_client(),
    });
    let router = routes(app.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    if let Some(files) = files_dir(data_dir) {
        let _ = std::fs::create_dir_all(&files);
        let _ = std::fs::write(
            files.join(DEVICE_DIR_FILE),
            data_dir.to_string_lossy().as_bytes(),
        );
        tokio::spawn(push_loop(app.clone(), files));
    }
    Ok(app)
}

/// The app id (Android: its private folder is named after it).
pub const APP_ID: &str = "app.abhoth.mobile";
/// The FCM registration token, written by the Android side.
pub const TOKEN_FILE: &str = "fcm-token";
/// Where `device.json` is, for the Android side's notification actions.
pub const DEVICE_DIR_FILE: &str = "abhoth-device-dir";

/// Android's `Context.getFilesDir()` for this app: `<…>/app.abhoth.mobile/files`, found from the
/// app's data folder (somewhere under the app's private folder). `None` elsewhere.
pub fn files_dir(data_dir: &std::path::Path) -> Option<std::path::PathBuf> {
    data_dir
        .ancestors()
        .find(|a| a.file_name().is_some_and(|n| n == APP_ID))
        .map(|a| a.join("files"))
}

/// Registers the phone's FCM token at the hub whenever it (or the key) changes.
async fn push_loop(app: Arc<App>, files: std::path::PathBuf) {
    let mut done: Option<(String, String)> = None;
    loop {
        let token = std::fs::read_to_string(files.join(TOKEN_FILE))
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        if let (Some(token), Some((hub, key))) = (token, app.hub_and_key())
            && done.as_ref() != Some(&(token.clone(), key.clone()))
        {
            let r = app
                .http
                .post(format!("{hub}{}", crate::device::PUSH_REGISTER_PATH))
                .bearer_auth(&key)
                .json(&json!({"token": token, "platform": app.platform}))
                .timeout(Duration::from_secs(15))
                .send()
                .await;
            if r.is_ok_and(|r| r.status().is_success()) {
                done = Some((token, key));
            }
        }
        tokio::time::sleep(Duration::from_secs(20)).await;
    }
}

pub fn routes(app: Arc<App>) -> Router {
    Router::new()
        .route("/local/enter", get(enter))
        .route("/local/state", get(state))
        .route("/local/connect", post(connect))
        .route("/local/sign-out", post(sign_out))
        .route("/local/update", get(update_check))
        .route(CALLBACK_PATH, get(callback))
        .merge(crate::media::routes())
        .fallback(any(proxy))
        .layer(axum::middleware::from_fn_with_state(app.clone(), gate))
        .with_state(app)
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

fn eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// Only this app's webview (it has the launch cookie) gets past; the entry and the sign-in
/// callback carry their own proof (the launch secret, the sign-in state).
async fn gate(State(app): State<Arc<App>>, req: Request, next: axum::middleware::Next) -> Response {
    let path = req.uri().path();
    if path == "/local/enter" || path == CALLBACK_PATH {
        return next.run(req).await;
    }
    let ok = cookie(req.headers(), COOKIE).is_some_and(|c| eq(c.as_bytes(), app.secret.as_bytes()));
    if !ok {
        return (StatusCode::FORBIDDEN, "Open this from the Abhoth app.").into_response();
    }
    next.run(req).await
}

#[derive(Deserialize)]
struct EnterQuery {
    #[serde(default)]
    t: String,
}

async fn enter(State(app): State<Arc<App>>, Query(q): Query<EnterQuery>) -> Response {
    if !eq(q.t.as_bytes(), app.secret.as_bytes()) {
        return (StatusCode::FORBIDDEN, "Open this from the Abhoth app.").into_response();
    }
    let mut r = Redirect::to("/").into_response();
    if let Ok(v) = HeaderValue::from_str(&format!(
        "{COOKIE}={}; Path=/; HttpOnly; SameSite=Lax",
        app.secret
    )) {
        r.headers_mut().insert(header::SET_COOKIE, v);
    }
    r
}

fn no_store(v: Value) -> Response {
    let mut r = axum::Json(v).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn fail(code: StatusCode, text: &str) -> Response {
    let mut r = (code, axum::Json(json!({"error": text}))).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

async fn state(State(app): State<Arc<App>>) -> Response {
    let s = app.saved.lock().unwrap().clone();
    no_store(json!({
        "hub": s.hub,
        "signedIn": s.key.is_some(),
        "username": s.username,
        "deviceName": app.device_name(),
        "version": app.version,
    }))
}

/// `POST /local/connect {hub, deviceName}`: check the hub answers, then the consent URL.
async fn connect(State(app): State<Arc<App>>, axum::Json(b): axum::Json<Value>) -> Response {
    let Some(hub) = b["hub"].as_str().and_then(origin) else {
        return fail(
            StatusCode::BAD_REQUEST,
            "Enter the web UI's address (http:// or https://).",
        );
    };
    let name: String = b["deviceName"]
        .as_str()
        .unwrap_or("")
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(60)
        .collect();
    let probe = app
        .http
        .get(format!("{hub}/api/auth/state"))
        .timeout(Duration::from_secs(15))
        .send()
        .await;
    match probe {
        Ok(r) if r.status().is_success() => {}
        Ok(r) => {
            return fail(
                StatusCode::BAD_GATEWAY,
                &format!(
                    "{hub} answered HTTP {}: is it an Abhoth web UI?",
                    r.status().as_u16()
                ),
            );
        }
        Err(e) => {
            return fail(
                StatusCode::BAD_GATEWAY,
                &format!("Could not reach {hub}: {}", describe_http_error(&e)),
            );
        }
    }
    app.update(|s| {
        s.hub = Some(hub.clone());
        if !name.is_empty() {
            s.device_name = Some(name);
        }
    });
    let state = random(24);
    let verifier = random(48);
    let redirect = format!("http://127.0.0.1:{}{CALLBACK_PATH}", app.port);
    let url = authorize_url(&hub, &redirect, &state, &verifier, &app.device_name());
    let mut w = app.sign_ins.lock().unwrap();
    if w.len() > 8 {
        w.clear();
    }
    w.insert(
        state,
        SignIn {
            verifier,
            hub,
            redirect,
        },
    );
    no_store(json!({"url": url}))
}

#[derive(Deserialize)]
struct CallbackQuery {
    #[serde(default)]
    code: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    error: String,
}

fn page(title: &str, text: &str) -> Response {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    Html(format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><title>{t}</title>\
         <body style=\"font-family:system-ui,sans-serif;max-width:32rem;margin:3rem auto;padding:0 1rem\">\
         <h1 style=\"font-size:1.25rem\">{t}</h1><p>{x}</p><p><a href=\"/\">Back</a></p></body>",
        t = esc(title),
        x = esc(text)
    ))
    .into_response()
}

async fn callback(State(app): State<Arc<App>>, Query(q): Query<CallbackQuery>) -> Response {
    let pending = app.sign_ins.lock().unwrap().remove(&q.state);
    let Some(p) = pending else {
        return page(
            "Not signed in",
            "This sign-in is unknown or expired; start it again.",
        );
    };
    if !q.error.is_empty() {
        return page("Not signed in", "The sign-in was cancelled.");
    }
    let name = app.device_name();
    let body = TokenRequest {
        code: &q.code,
        redirect_uri: &p.redirect,
        code_verifier: &p.verifier,
        device_name: &name,
        platform: &app.platform,
    };
    let r = match app
        .http
        .post(format!("{}{DEVICE_TOKEN_PATH}", p.hub))
        .json(&body)
        .timeout(Duration::from_secs(15))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return page(
                "Not signed in",
                &format!("Could not reach the web UI: {}", describe_http_error(&e)),
            );
        }
    };
    let ok = r.status().is_success();
    let v: Value = r.json().await.unwrap_or(Value::Null);
    if !ok {
        let why = v["error_description"]
            .as_str()
            .or(v["error"].as_str())
            .unwrap_or("refused");
        return page(
            "Not signed in",
            &format!("The web UI refused the sign-in: {why}."),
        );
    }
    let Ok(t) = serde_json::from_value::<TokenResponse>(v) else {
        return page("Not signed in", "The web UI's answer made no sense.");
    };
    app.update(|s| {
        s.hub = Some(p.hub.clone());
        s.key = Some(t.key);
        s.key_id = Some(t.key_id);
        s.username = Some(t.username);
    });
    Redirect::to("/").into_response()
}

async fn sign_out(State(app): State<Arc<App>>) -> Response {
    let (hub, key, id) = {
        let s = app.saved.lock().unwrap();
        (s.hub.clone(), s.key.clone(), s.key_id)
    };
    if let (Some(hub), Some(key), Some(id)) = (hub, key, id) {
        // Revoke the key at the hub (best effort: offline, it stays listed there to revoke).
        let _ = app
            .http
            .delete(format!("{hub}/api/account/keys/{id}"))
            .bearer_auth(key)
            .timeout(Duration::from_secs(8))
            .send()
            .await;
    }
    app.update(|s| {
        s.key = None;
        s.key_id = None;
        s.username = None;
    });
    no_store(json!({"ok": true}))
}

/// HTTPS on Android: reqwest's usual verifier (rustls-platform-verifier) needs a JNI set-up
/// there and panics without it (and this build aborts on a panic), so the client verifies with
/// rustls against the system CA certificates read from disk (Android 14+ keeps them in the
/// Conscrypt module) plus the roots bundled in the app, for a phone whose store predates a
/// newer root. Each file is parsed on its own and one that does not parse is skipped: a single
/// odd file must not leave the app with no client. Certificates the user installed are not
/// readable by apps, so a hub behind a private CA needs plain HTTP on the home network.
fn http_client() -> reqwest::Client {
    let base = || {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
    };
    tls_roots(base()).build().unwrap_or_else(|_| {
        // A system certificate the verifier would not take: the bundled roots alone. Never
        // reqwest's default client here (on Android its verifier panics, see `tls_roots`).
        base()
            .tls_certs_only(crate::net_error::bundled_roots())
            .build()
            .expect("an HTTPS client with the bundled roots")
    })
}

#[cfg(target_os = "android")]
fn tls_roots(b: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    let mut roots = system_roots();
    roots.extend(crate::net_error::bundled_roots());
    b.tls_certs_only(roots)
}

/// The system store's certificates (the first of its folders that has any).
#[cfg(target_os = "android")]
fn system_roots() -> Vec<reqwest::Certificate> {
    let mut roots = Vec::new();
    for dir in [
        "/apex/com.android.conscrypt/cacerts",
        "/system/etc/security/cacerts",
    ] {
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        for e in rd.flatten() {
            if let Ok(pem) = std::fs::read(e.path()) {
                roots.extend(parse_roots(&pem));
            }
        }
        if !roots.is_empty() {
            break;
        }
    }
    roots
}

/// One store file's certificates, parsed now (DER) so a bad one is dropped here rather than
/// failing the whole client when it is built.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn parse_roots(pem: &[u8]) -> Vec<reqwest::Certificate> {
    reqwest::Certificate::from_pem_bundle(pem).unwrap_or_default()
}

#[cfg(not(target_os = "android"))]
fn tls_roots(b: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    b
}

/// `GET /local/update`: the latest release's APK, when it is newer than this app.
async fn update_check(State(app): State<Arc<App>>) -> Response {
    let r = app
        .http
        .get(RELEASES_API)
        .header("user-agent", "abhoth-app")
        .header("accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(10))
        .send()
        .await;
    let v: Value = match r {
        Ok(r) if r.status().is_success() => r.json().await.unwrap_or(Value::Null),
        Ok(r) => {
            let why = match r.status().as_u16() {
                403 | 429 => "GitHub is limiting update checks from this network; try again later"
                    .to_string(),
                n => format!("GitHub answered HTTP {n}"),
            };
            return fail(StatusCode::BAD_GATEWAY, &why);
        }
        Err(e) => {
            return fail(
                StatusCode::BAD_GATEWAY,
                &format!("Could not reach GitHub: {}", describe_http_error(&e)),
            );
        }
    };
    let tag = v["tag_name"].as_str().unwrap_or("");
    let latest = tag
        .trim_start_matches("abhoth-v")
        .trim_start_matches('v')
        .to_string();
    let apk = release_apk(&v);
    no_store(json!({
        "current": app.version,
        "latest": latest,
        "newer": apk.is_some() && newer(&latest, &app.version),
        "url": apk,
        "notes": v["html_url"],
    }))
}

/// The release's APK download: the signed `abhoth-<v>-android-arm64.apk` (any `.apk`
/// otherwise).
pub fn release_apk(release: &Value) -> Option<String> {
    let assets: Vec<&Value> = release["assets"].as_array().into_iter().flatten().collect();
    let url = |a: &&Value| a["browser_download_url"].as_str().map(str::to_string);
    let name = |a: &&Value| a["name"].as_str().unwrap_or("").to_string();
    assets
        .iter()
        .find(|a| name(a).ends_with("-android-arm64.apk"))
        .or_else(|| assets.iter().find(|a| name(a).ends_with(".apk")))
        .and_then(url)
}

// ---- the proxy ----

/// Request headers the hub gets: no cookies, no Origin or Referer (the hub would take the local
/// address for another site), no hop-by-hop headers, no Authorization but the device key's.
const DROP_REQUEST: &[&str] = &[
    "host",
    "cookie",
    "origin",
    "referer",
    "authorization",
    "connection",
    "upgrade",
    "te",
    "trailer",
    "transfer-encoding",
    "keep-alive",
    "proxy-connection",
    "x-openorca-csrf",
    "content-length",
];
const DROP_RESPONSE: &[&str] = &[
    "set-cookie",
    "connection",
    "keep-alive",
    "transfer-encoding",
    "content-length",
    "strict-transport-security",
];

fn is_websocket(h: &HeaderMap) -> bool {
    h.get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
}

async fn proxy(State(app): State<Arc<App>>, req: Request) -> Response {
    let Some((hub, key)) = app.hub_and_key() else {
        // Not signed in: the connect page (and nothing else).
        return if req.uri().path() == "/" {
            Html(crate::CONNECT_PAGE).into_response()
        } else {
            fail(StatusCode::UNAUTHORIZED, "Signed out.")
        };
    };
    let pq = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| "/".into());
    if is_websocket(req.headers()) {
        return websocket(app, req, hub, key, pq).await;
    }
    let (parts, body) = req.into_parts();
    // A page load (not a fetch from the page): an unreachable hub gets the offline page.
    let wants_page = parts.method == axum::http::Method::GET
        && parts
            .headers
            .get(header::ACCEPT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|a| a.contains("text/html"));
    let mut out = reqwest::header::HeaderMap::new();
    for (k, v) in &parts.headers {
        if !DROP_REQUEST.contains(&k.as_str()) {
            out.append(k.clone(), v.clone());
        }
    }
    if let Ok(v) = HeaderValue::from_str(&format!("Bearer {key}")) {
        out.insert(header::AUTHORIZATION, v);
    }
    if let Ok(v) = HeaderValue::from_str(&format!("{}/{}", app.platform, app.version)) {
        out.insert("x-abhoth-app", v);
    }
    let upstream = app
        .http
        .request(parts.method, format!("{hub}{pq}"))
        .headers(out)
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await;
    let r = match upstream {
        Ok(r) => r,
        Err(e) => {
            if wants_page {
                return offline_page(&hub);
            }
            return fail(
                StatusCode::BAD_GATEWAY,
                &format!(
                    "The web UI host is not reachable: {}",
                    describe_http_error(&e)
                ),
            );
        }
    };
    let status = r.status();
    let headers = r.headers().clone();
    if status == StatusCode::UNAUTHORIZED {
        let text = r.text().await.unwrap_or_default();
        // The hub refused the key itself (revoked): sign out; the page reloads to the connect page.
        if text.contains("Not a valid API key") {
            app.update(|s| {
                s.key = None;
                s.key_id = None;
            });
            // A page load goes straight to the connect page.
            if wants_page {
                return Redirect::to("/").into_response();
            }
        }
        let mut resp = Response::new(Body::from(text));
        *resp.status_mut() = status;
        copy_headers(&headers, resp.headers_mut());
        return resp;
    }
    let mut resp = Response::new(Body::from_stream(r.bytes_stream()));
    *resp.status_mut() = status;
    copy_headers(&headers, resp.headers_mut());
    resp
}

/// The hub did not answer a page load (no network, the host down): say so, try again every few
/// seconds, and offer to sign out (to pick another host).
fn offline_page(hub: &str) -> Response {
    let esc = hub
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    let mut r = Html(OFFLINE_PAGE.replace("{hub}", &esc)).into_response();
    *r.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

const OFFLINE_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>Abhoth: offline</title>
<style>
body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#0e1017;color:#dde2ec;font:16px system-ui,sans-serif}
main{max-width:22rem;padding:24px;text-align:center}
h1{font-size:1.25rem;margin:0 0 .5rem}p{color:#97a0b3;line-height:1.5;margin:.5rem 0 1.25rem}
code{color:#dde2ec;word-break:break-all}
button{display:block;width:100%;min-height:48px;margin:.5rem 0;border-radius:10px;border:1px solid #2b3042;background:#181b27;color:#dde2ec;font-size:16px}
button.p{background:#c084fc;border-color:#c084fc;color:#11131c;font-weight:600}
#s{font-size:13px;color:#97a0b3}
</style></head><body><main data-testid="offline-page">
<h1>Can't reach your web UI</h1>
<p><code>{hub}</code> is not answering. Check the phone's connection (or the VPN); this page tries again by itself.</p>
<button class="p" onclick="location.reload()">Try again</button>
<button onclick="fetch('/local/sign-out',{method:'POST'}).then(function(){location.replace('/')})">Sign out and pick another host</button>
<div id="s"></div>
</main><script>
var n=10;setInterval(function(){n--;document.getElementById('s').textContent=n>0?'Trying again in '+n+' s':'Trying…';if(n<=0){n=10;fetch('/api/auth/state',{cache:'no-store'}).then(function(r){if(r.ok)location.reload()}).catch(function(){})}},1000);
</script></body></html>"#;

fn copy_headers(from: &reqwest::header::HeaderMap, to: &mut HeaderMap) {
    for (k, v) in from {
        if !DROP_RESPONSE.contains(&k.as_str()) {
            to.append(k.clone(), v.clone());
        }
    }
}

async fn websocket(app: Arc<App>, req: Request, hub: String, key: String, pq: String) -> Response {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let (mut parts, _) = req.into_parts();
    let Ok(ws) = WebSocketUpgrade::from_request_parts(&mut parts, &()).await else {
        return fail(StatusCode::BAD_REQUEST, "Not a websocket.");
    };
    let url = format!(
        "{}{pq}",
        hub.replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1)
    );
    let Ok(mut up) = url.into_client_request() else {
        return fail(StatusCode::BAD_GATEWAY, "Bad address.");
    };
    if let Ok(v) = format!("Bearer {key}").parse() {
        up.headers_mut().insert("authorization", v);
    }
    if let Ok(v) = format!("{}/{}", app.platform, app.version).parse() {
        up.headers_mut().insert("x-abhoth-app", v);
    }
    let upstream = match tokio::time::timeout(
        Duration::from_secs(15),
        tokio_tungstenite::connect_async(up),
    )
    .await
    {
        Ok(Ok((s, _))) => s,
        Ok(Err(tokio_tungstenite::tungstenite::Error::Http(r))) => {
            return fail(
                StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                "The web UI host refused the websocket.",
            );
        }
        _ => return fail(StatusCode::BAD_GATEWAY, "The web UI host is not reachable."),
    };
    ws.max_message_size(16 * 1024 * 1024)
        .on_upgrade(move |local| async move {
            let (mut lsink, mut lstream) = local.split();
            let (mut usink, mut ustream) = upstream.split();
            let down = async {
                while let Some(Ok(m)) = ustream.next().await {
                    let m = match m {
                        TMessage::Text(t) => AxMessage::Text(t.as_str().into()),
                        TMessage::Binary(b) => AxMessage::Binary(b),
                        TMessage::Ping(p) => AxMessage::Ping(p),
                        TMessage::Pong(p) => AxMessage::Pong(p),
                        TMessage::Close(_) => break,
                        TMessage::Frame(_) => continue,
                    };
                    if lsink.send(m).await.is_err() {
                        break;
                    }
                }
                let _ = lsink.close().await;
            };
            let up = async {
                while let Some(Ok(m)) = lstream.next().await {
                    let m = match m {
                        AxMessage::Text(t) => TMessage::Text(t.as_str().into()),
                        AxMessage::Binary(b) => TMessage::Binary(b),
                        AxMessage::Ping(p) => TMessage::Ping(p),
                        AxMessage::Pong(p) => TMessage::Pong(p),
                        AxMessage::Close(_) => break,
                    };
                    if usink.send(m).await.is_err() {
                        break;
                    }
                }
                let _ = usink.close().await;
            };
            tokio::select! {
                _ = down => {}
                _ = up => {}
            }
        })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_update_check_takes_the_signed_apk() {
        let rel = serde_json::json!({"assets": [
            {"name": "abhoth-0.16.49-win-x64.zip", "browser_download_url": "https://x/zip"},
            {"name": "abhoth-android-debug.apk", "browser_download_url": "https://x/debug"},
            {"name": "abhoth-0.16.49-android-arm64.apk", "browser_download_url": "https://x/arm64"},
        ]});
        assert_eq!(super::release_apk(&rel).as_deref(), Some("https://x/arm64"));
        assert_eq!(super::release_apk(&serde_json::json!({"assets": []})), None);
    }

    #[test]
    fn the_android_files_folder_is_found_from_the_data_folder() {
        use std::path::Path;
        assert_eq!(
            super::files_dir(Path::new("/data/user/0/app.abhoth.mobile")),
            Some(Path::new("/data/user/0/app.abhoth.mobile/files").to_path_buf())
        );
        assert_eq!(
            super::files_dir(Path::new("/data/user/0/app.abhoth.mobile/files/x")),
            Some(Path::new("/data/user/0/app.abhoth.mobile/files").to_path_buf())
        );
        assert_eq!(
            super::files_dir(Path::new("/home/me/.local/share/abhoth")),
            None
        );
    }

    use super::*;

    async fn started() -> (Arc<App>, tempfile::TempDir) {
        let d = tempfile::tempdir().unwrap();
        let app = start(d.path(), "0.16.43", "android").await.unwrap();
        (app, d)
    }

    #[test]
    fn store_files_parse_one_by_one_and_bad_ones_are_dropped() {
        // Android's files: the PEM, then `openssl x509 -text` output.
        let root = include_bytes!("../../../crates/orca-core/tests/fixtures/tls/old-root.pem");
        let mut android = root.to_vec();
        android.extend_from_slice(
            b"Certificate:
    Data:
        Version: 3 (0x2)
",
        );
        assert_eq!(parse_roots(&android).len(), 1);
        assert!(
            parse_roots(
                b"-----BEGIN CERTIFICATE-----
not base64!
-----END CERTIFICATE-----
"
            )
            .is_empty()
        );
        assert!(parse_roots(b"").is_empty());
        // The client builds, and with roots to spare.
        let _ = http_client();
        assert!(crate::net_error::bundled_roots().len() > 100);
    }

    fn client() -> reqwest::Client {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn only_the_webview_with_the_launch_secret_gets_in() {
        let (app, _d) = started().await;
        let base = format!("http://127.0.0.1:{}", app.port);
        let c = client();
        assert_eq!(
            c.get(format!("{base}/")).send().await.unwrap().status(),
            403
        );
        assert_eq!(
            c.get(format!("{base}/local/enter?t=wrong"))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        let r = c
            .get(format!("{base}/local/enter?t={}", app.secret))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 303);
        let set = r.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .to_string();
        assert!(set.contains("HttpOnly") && set.contains("SameSite=Lax"));
        let cookie = set.split(';').next().unwrap().to_string();
        let r = c
            .get(format!("{base}/"))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert!(
            r.text().await.unwrap().contains("Sign in with Abhoth"),
            "the connect page"
        );
        let v: Value = c
            .get(format!("{base}/local/state"))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(v["signedIn"], false);
        // Signed out, the proxy passes nothing on.
        let r = c
            .get(format!("{base}/api/synced"))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 401);
        // An unknown sign-in callback is refused politely.
        let t = c
            .get(format!("{base}{CALLBACK_PATH}?code=x&state=y"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(t.contains("Not signed in"));
    }

    #[tokio::test]
    async fn signed_in_requests_reach_the_hub_with_the_key_and_without_cookies() {
        // A stand-in hub that echoes what it got.
        let hub = Router::new().fallback(any(|req: Request| async move {
            let h = req.headers();
            let get = |k: &str| {
                h.get(k)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string()
            };
            let mut r = axum::Json(json!({
                "path": req.uri().to_string(),
                "auth": get("authorization"),
                "cookie": get("cookie"),
                "origin": get("origin"),
                "app": get("x-abhoth-app"),
            }))
            .into_response();
            r.headers_mut()
                .insert(header::SET_COOKIE, HeaderValue::from_static("hub=1"));
            r
        }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hub_url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, hub).await.unwrap() });
        let (app, _d) = started().await;
        app.update(|s| {
            s.hub = Some(hub_url.clone());
            s.key = Some("abk_secret".into());
        });
        let base = format!("http://127.0.0.1:{}", app.port);
        let cookie = format!("{COOKIE}={}", app.secret);
        let r = client()
            .post(format!("{base}/api/synced/d:p/relay?x=1"))
            .header("cookie", &cookie)
            .header("origin", &base)
            .body("{}")
            .send()
            .await
            .unwrap();
        assert!(
            r.headers().get(header::SET_COOKIE).is_none(),
            "the hub's cookies stay out"
        );
        let v: Value = r.json().await.unwrap();
        assert_eq!(v["path"], "/api/synced/d:p/relay?x=1");
        assert_eq!(v["auth"], "Bearer abk_secret");
        assert_eq!(
            (v["cookie"].as_str(), v["origin"].as_str()),
            (Some(""), Some(""))
        );
        assert_eq!(v["app"], "android/0.16.43");
    }

    #[tokio::test]
    async fn the_media_screen_keeps_lists_serves_and_deletes_its_files() {
        let (app, _d) = started().await;
        let base = format!("http://127.0.0.1:{}", app.port);
        let cookie = format!("{COOKIE}={}", app.secret);
        let c = client();
        let png = vec![9u8; 1000];
        let v: Value = c
            .post(format!(
                "{base}/local/media?ext=png&prompt=a%20lighthouse&kind=image"
            ))
            .header("cookie", &cookie)
            .header("content-type", "image/png")
            .body(png.clone())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let name = v["name"].as_str().unwrap().to_string();
        assert!(crate::media::valid_name(&name), "{name}");
        let l: Value = c
            .get(format!("{base}/local/media"))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(l["files"][0]["name"], name.as_str());
        assert_eq!(l["files"][0]["prompt"], "a lighthouse");
        assert_eq!(l["files"][0]["mime"], "image/png");
        let r = c
            .get(format!("{base}/local/media/{name}"))
            .header("cookie", &cookie)
            .header("range", "bytes=10-19")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 206);
        assert_eq!(r.headers()["content-range"], "bytes 10-19/1000");
        assert_eq!(r.bytes().await.unwrap().len(), 10);
        let w: Value = c
            .get(format!("{base}/local/media/{name}?where=1"))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(w["path"].as_str().unwrap().ends_with(&name));
        // Not without the launch cookie, and not outside the folder.
        assert_eq!(
            c.get(format!("{base}/local/media"))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        let r = c
            .get(format!("{base}/local/media/..%2Fdevice.json"))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        c.delete(format!("{base}/local/media/{name}"))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        let r = c
            .get(format!("{base}/local/media/{name}"))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
    }

    #[tokio::test]
    async fn an_unreachable_hub_gets_the_offline_page_on_a_page_load() {
        let (app, _d) = started().await;
        // A port nothing listens on.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead = format!("http://{}", l.local_addr().unwrap());
        drop(l);
        app.update(|s| {
            s.hub = Some(dead.clone());
            s.key = Some("abk_secret".into());
        });
        let base = format!("http://127.0.0.1:{}", app.port);
        let cookie = format!("{COOKIE}={}", app.secret);
        let r = client()
            .get(format!("{base}/"))
            .header("cookie", &cookie)
            .header("accept", "text/html,application/xhtml+xml")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 503);
        let t = r.text().await.unwrap();
        assert!(t.contains("offline-page") && t.contains(&dead), "{t}");
        // A fetch from the page gets JSON.
        let r = client()
            .get(format!("{base}/api/info"))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 502);
        let v: Value = r.json().await.unwrap();
        assert!(v["error"].as_str().unwrap().contains("not reachable"));
    }

    #[tokio::test]
    async fn a_revoked_key_signs_the_app_out_and_a_page_load_goes_to_the_connect_page() {
        let hub = Router::new().fallback(any(|| async {
            (
                StatusCode::UNAUTHORIZED,
                axum::Json(json!({"error": "Not a valid API key."})),
            )
        }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hub_url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, hub).await.unwrap() });
        let (app, _d) = started().await;
        app.update(|s| {
            s.hub = Some(hub_url.clone());
            s.key = Some("abk_revoked".into());
        });
        let base = format!("http://127.0.0.1:{}", app.port);
        let cookie = format!("{COOKIE}={}", app.secret);
        let r = client()
            .get(format!("{base}/"))
            .header("cookie", &cookie)
            .header("accept", "text/html")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 303);
        assert_eq!(r.headers()[header::LOCATION], "/");
        assert!(app.hub_and_key().is_none(), "signed out");
        let r = client()
            .get(format!("{base}/"))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert!(r.text().await.unwrap().contains("Sign in with Abhoth"));
    }
}
