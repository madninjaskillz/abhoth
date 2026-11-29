//! The composer's "Engines" menu: which media engine the agent's tools prefer, per kind.
//!
//! * `GET /api/engine-choices`: `{mode, kinds, preferences, error?}`. In router mode `kinds` is
//!   the Sothoth Router's `GET /v1/abhoth/engines` (each kind's choosable engines with a label
//!   and a live status); in local mode it is empty for now (the menu hides itself).
//! * `PUT /api/engine-preferences` `{"image": "deepthought/C/comfyui", "tts": null}`: set or clear
//!   (null = "Router chosen") the user's default; answers `{preferences}`.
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
}

async fn choices(State(state): State<Arc<AppState>>) -> Response {
    let mut m = ConfigManager::new(state.options.config_home.as_deref());
    let _ = m.load();
    let lm = &m.config.lm_studio;
    let preferences = json!(engine_prefs::all());
    if !lm.is_router() {
        return axum::Json(json!({"mode": "local", "kinds": [], "preferences": preferences}))
            .into_response();
    }
    let http = orca_core::router_mode::probe_client();
    let (kinds, error) =
        match orca_core::router_mode::fetch_engines(&lm.base_url, &lm.resolve_api_key(), &http)
            .await
        {
            Ok(v) => (v.get("kinds").cloned().unwrap_or_else(|| json!([])), None),
            Err(e) => (json!([]), Some(e)),
        };
    axum::Json(
        json!({"mode": "router", "kinds": kinds, "preferences": preferences,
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

fn bad(msg: &str) -> Response {
    (StatusCode::BAD_REQUEST, axum::Json(json!({"error": msg}))).into_response()
}
