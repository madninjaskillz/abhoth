//! The composer's "Engines" menu: which media engine the agent's tools prefer, per kind.
//!
//! * `GET /api/engine-choices`: `{mode, kinds, preferences, error?}`. In router mode `kinds` is
//!   the Sothoth Router's `GET /v1/abhoth/engines` (each kind's choosable engines with a label
//!   and a live status); in Local Engines mode it is the local Sothoth's, when this host runs
//!   one (D156 phase 6), else empty (the menu hides itself).
//! * `PUT /api/engine-preferences` `{"image": "deepthought/C/comfyui", "tts": null}`: set or clear
//!   (null = "Router chosen") the user's default; answers `{preferences}`.
//!
//! * `GET /api/image-target`: where generate_image sends its work now ("Send images to" in
//!   Settings): `{mode, sendTo: "router" | "custom" | "local:<id>" | "default", custom: {url,
//!   enabled}, problem?}`. `problem` flags a custom image server in router mode that is the
//!   retired image shim (port 8189) or doesn't answer; nothing is changed by itself (the user
//!   picks "Use Sothoth Router instead", which turns `imageGen.enabled` off).
//!
//! The preferences are `orca_core::engine_prefs` (the user's, shared by every project); the
//! media tools send them as `x-abhoth-prefer`.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use orca_core::config::ConfigManager;
use orca_core::engine_prefs;
use serde_json::{Value, json};

use crate::server::AppState;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/engine-choices", get(choices))
        .route("/api/engine-preferences", put(set_preferences))
        .route("/api/image-target", get(image_target))
}

async fn choices(State(state): State<Arc<AppState>>) -> Response {
    let mut m = ConfigManager::new(state.options.config_home.as_deref());
    let _ = m.load();
    let lm = &m.config.lm_studio;
    let preferences = json!(engine_prefs::all());
    let (mode, base, key) = if lm.is_router() {
        ("router", lm.base_url.clone(), lm.resolve_api_key())
    } else if let Some(e) = orca_core::local_sothoth::get() {
        ("local", e.base, e.key)
    } else {
        return axum::Json(json!({"mode": "local", "kinds": [], "preferences": preferences}))
            .into_response();
    };
    let http = orca_core::router_mode::probe_client();
    let (kinds, error) = match orca_core::router_mode::fetch_engines(&base, &key, &http).await {
        Ok(v) => (v.get("kinds").cloned().unwrap_or_else(|| json!([])), None),
        Err(e) => (json!([]), Some(e)),
    };
    axum::Json(
        json!({"mode": mode, "kinds": kinds, "preferences": preferences,
                      "error": error}),
    )
    .into_response()
}

async fn set_preferences(axum::Json(body): axum::Json<Value>) -> Response {
    let Some(obj) = body.as_object() else {
        return bad("Send an object of kind: engine id (or null).");
    };
    let mut changes = BTreeMap::new();
    for (k, v) in obj {
        let v = match v {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            _ => return bad("Each preference is an engine id or null."),
        };
        changes.insert(k.clone(), v);
    }
    match engine_prefs::update(&changes) {
        Ok(p) => axum::Json(json!({"preferences": p})).into_response(),
        Err(e) => bad(&e),
    }
}

async fn image_target(State(state): State<Arc<AppState>>) -> Response {
    let mut m = ConfigManager::new(state.options.config_home.as_deref());
    let _ = m.load();
    let lm = &m.config.lm_studio;
    let ig = &m.config.image_gen;
    let router = lm.is_router();
    let local = engine_prefs::local_engine(engine_prefs::kinds::IMAGE);
    let custom = image_custom(ig, lm);
    let send_to = match (&local, router, custom) {
        (Some(id), _, _) => format!("{}{id}", engine_prefs::LOCAL_PREFIX),
        (None, true, true) => "custom".into(),
        (None, true, false) => "router".into(),
        (None, false, _) => "default".into(),
    };
    let problem = if router && custom && local.is_none() {
        image_server_problem(&ig.base_url, &orca_core::router_mode::probe_client()).await
    } else {
        None
    };
    axum::Json(json!({
        "mode": if router { "router" } else { "local" },
        "sendTo": send_to,
        "custom": {"url": ig.base_url, "enabled": ig.enabled},
        "problem": problem,
    }))
    .into_response()
}

/// In router mode `imageGen` is a custom image server when it is on and not at the router's
/// address (generate.rs `own_server`).
pub fn image_custom(
    ig: &orca_core::config::ImageGenerationConfig,
    lm: &orca_core::config::LmStudioConfig,
) -> bool {
    ig.enabled
        && orca_core::router_mode::root_of(&ig.base_url)
            != orca_core::router_mode::root_of(&lm.base_url)
}

/// Why a custom image server is no good: the retired image shim (port 8189, replaced by the
/// Sothoth Router's image route), or no answer at all. `None` when it answers.
pub async fn image_server_problem(url: &str, http: &reqwest::Client) -> Option<Value> {
    if retired_image_shim(url) {
        return Some(json!({"kind": "retired",
            "message": "This is the old image shim (port 8189), which is retired: the Sothoth Router serves images now."}));
    }
    let base = url.trim().trim_end_matches('/');
    match http
        .get(format!("{base}/models"))
        .timeout(std::time::Duration::from_secs(3))
        .send()
        .await
    {
        Ok(_) => None,
        Err(e) => Some(json!({"kind": "unreachable",
            "message": format!("It doesn't answer ({}).", e.without_url())})),
    }
}

/// The retired image shim's address: anything on port 8189.
pub fn retired_image_shim(url: &str) -> bool {
    reqwest::Url::parse(url.trim()).is_ok_and(|u| u.port() == Some(8189))
}

fn bad(msg: &str) -> Response {
    (StatusCode::BAD_REQUEST, axum::Json(json!({"error": msg}))).into_response()
}
