//! Settings › Team (LAYOUTS-V2.md 4.1): the agent team's definitions, read and written as the
//! same `.md` files the agents load (`<config>/agents/<name>.md`).
//!
//! * `GET /api/admin/team`: `{agents: [TeamAgentDoc], tools: [names], kinds: [..], mode}`;
//! * `PUT /api/admin/team/{name}` (a `TeamAgentDoc`): save (a starter member becomes edited);
//! * `DELETE /api/admin/team/{name}`: remove the file (a starter member goes back to its
//!   built-in definition).

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use serde_json::json;

use orca_core::orchestration::custom_agents::WATCH_KINDS;
use orca_core::orchestration::team::{self, TeamAgentDoc};

use crate::server::AppState;
use crate::tools::{GATE, bad, load};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/admin/team", get(list))
        .route("/api/admin/team/{name}", put(save).delete(remove))
}

fn config_dir(state: &AppState) -> PathBuf {
    state
        .options
        .config_home
        .clone()
        .unwrap_or_else(orca_core::config::manager::default_config_dir)
}

async fn list(State(state): State<Arc<AppState>>) -> Response {
    let m = load(&state);
    let tools: Vec<String> = state
        .options
        .tools
        .as_ref()
        .map(|h| h.catalog(&m.config))
        .unwrap_or_default()
        .into_iter()
        .map(|t| t.name)
        .collect();
    let aliases = model_aliases(&m.config).await;
    axum::Json(json!({
        "agents": team::list(&config_dir(&state)),
        "tools": tools,
        "kinds": WATCH_KINDS,
        "mode": m.config.agent.lead_mode,
        "teamMode": orca_core::agent::policies::is_team_lead(&m.config),
        "aliases": aliases,
    }))
    .into_response()
}

/// The model aliases as the router resolves them now (LAYOUTS-V2.md 9.1): `{layout, aliases:
/// {alias: model}, sources: {alias: "layout" | "default" | "fallback" | "auto"}, autoChat}`,
/// or `{error}` when the router can't be asked; null outside router mode.
async fn model_aliases(config: &orca_core::config::OrcaConfig) -> serde_json::Value {
    let lm = &config.lm_studio;
    if config.demo_mode || !lm.is_router() {
        return serde_json::Value::Null;
    }
    match orca_core::router_mode::models_cached(
        &lm.base_url,
        &lm.resolve_api_key(),
        &orca_core::router_mode::probe_client(),
    )
    .await
    {
        Ok(m) => json!({
            "layout": m.layout,
            "aliases": m.layout_aliases,
            "sources": m.alias_sources,
            "autoChat": m.auto_chat,
        }),
        Err(e) => json!({ "error": e }),
    }
}

async fn save(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    axum::Json(mut doc): axum::Json<TeamAgentDoc>,
) -> Response {
    if !team::valid_name(&name) {
        return bad(StatusCode::BAD_REQUEST, "Not an agent name.");
    }
    doc.name = name;
    let _g = GATE.lock().await;
    match team::save(&config_dir(&state), &doc) {
        Ok(path) => {
            state.audit.write(
                None,
                "team.save",
                json!({"agent": doc.name, "path": path.display().to_string()}),
            );
            axum::Json(json!({"ok": true})).into_response()
        }
        Err(e) => bad(StatusCode::BAD_REQUEST, e),
    }
}

async fn remove(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Response {
    let _g = GATE.lock().await;
    match team::remove(&config_dir(&state), &name) {
        Ok(removed) => {
            if removed {
                state
                    .audit
                    .write(None, "team.remove", json!({"agent": name}));
            }
            axum::Json(json!({"ok": true, "removed": removed})).into_response()
        }
        Err(e) => bad(StatusCode::BAD_REQUEST, e),
    }
}
