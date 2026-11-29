//! The "This project" list (D157): what a project overrides, over the global settings.
//! * `GET /api/projects/{pid}/overrides`: the overridable keys, the project's overrides and its
//!   dormant entries, each with the global value beside it;
//! * `PUT /api/projects/{pid}/overrides/{key}` `{value}`: override a setting (or a registered
//!   value); the engine, the profile and the mode are picked in the chat footer;
//! * `DELETE /api/projects/{pid}/overrides/{key}`: back to the global value; for a dormant
//!   entry, discard it ("Make global" is a global settings change, then this).
//!
//! Anyone who may use the project: nothing here writes config.json.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use orca_core::config::schema;
use orca_core::config::{ConfigManager, OrcaConfig};
use orca_core::engines::AgentEngines;
use serde_json::{Value, json};

use crate::audit::Caller;
use crate::projects::manager::ProjectRuntime;
use crate::projects::overrides::{self, Backing, ProjectOverrides};
use crate::server::AppState;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/projects/{pid}/overrides", get(list))
        .route(
            "/api/projects/{pid}/overrides/{key}",
            axum::routing::put(set).delete(reset),
        )
}

fn err(code: StatusCode, text: &str) -> Response {
    (code, axum::Json(json!({"error": text}))).into_response()
}

fn global_config(state: &AppState) -> OrcaConfig {
    let mut m = ConfigManager::new(state.options.config_home.as_deref());
    let _ = m.load();
    m.config
}

fn runtime(state: &AppState, pid: &str) -> Result<Arc<ProjectRuntime>, Box<Response>> {
    let rt = state
        .projects
        .get(pid)
        .ok_or_else(|| Box::new(err(StatusCode::NOT_FOUND, "No such project.")))?;
    if rt.read_only {
        return Err(Box::new(err(
            StatusCode::BAD_REQUEST,
            "This is a bench run: it can be watched, not driven.",
        )));
    }
    Ok(rt)
}

fn shown(key: &str, v: &Value) -> String {
    schema::display_json(key, v).unwrap_or_else(|| match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    })
}

/// A choice's value, or `None` when the project uses the global one.
fn choice(state: &AppState, pid: &str, b: Backing) -> Option<String> {
    let p = &state.projects;
    match b {
        Backing::Engine => p.engines.get(pid),
        Backing::Profile => p.profiles.get(pid),
        Backing::Mode => p.modes.get(pid),
        _ => None,
    }
    .filter(|v| !v.is_empty())
}

/// What the project gets without an override, as shown.
fn global_shown(c: &OrcaConfig, key: &str, b: Backing) -> String {
    match b {
        Backing::Engine => AgentEngines::display_name_of(
            AgentEngines::normalize(Some(&c.agent.engine)).unwrap_or(AgentEngines::NATIVE),
        )
        .to_string(),
        Backing::Profile => c
            .profiles
            .active
            .clone()
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "the config's own settings".into()),
        Backing::Mode => "the profile's own".into(),
        _ => schema::value_of(c, key)
            .map(|v| shown(key, &v))
            .unwrap_or_else(|| "(not set)".into()),
    }
}

pub fn describe(state: &AppState, pid: &str) -> Value {
    let global = global_config(state);
    // Dormant entries equal to the global value are dropped (they changed nothing).
    let mine: ProjectOverrides = state
        .projects
        .overrides
        .settle(pid, |k| schema::value_of(&global, k));
    let reg = overrides::overridable();
    let mut list = Vec::new();
    for o in &reg {
        let value = match o.backing {
            Backing::Engine | Backing::Profile | Backing::Mode => choice(state, pid, o.backing)
                .map(|v| {
                    let d = if o.backing == Backing::Engine {
                        AgentEngines::display_name_of(
                            AgentEngines::normalize(Some(&v)).unwrap_or(AgentEngines::NATIVE),
                        )
                        .to_string()
                    } else {
                        v.clone()
                    };
                    (Value::String(v), d)
                }),
            Backing::Setting | Backing::Value => mine
                .settings
                .get(&o.key)
                .map(|v| (v.clone(), shown(&o.key, v))),
        };
        if let Some((value, display)) = value {
            list.push(json!({
                "key": o.key, "label": o.label, "tab": o.tab, "backing": o.backing,
                "value": value, "display": display,
                "globalDisplay": global_shown(&global, &o.key, o.backing),
            }));
        }
    }
    let dormant: Vec<Value> = mine
        .dormant()
        .iter()
        .map(|(k, v)| {
            let def = schema::find(k);
            json!({
                "key": k,
                "label": def.map_or(k.as_str(), |d| d.label),
                "known": def.is_some(),
                "value": v, "display": shown(k, v),
                "globalDisplay": schema::value_of(&global, k).map(|g| shown(k, &g)),
            })
        })
        .collect();
    json!({"overridable": reg, "overrides": list, "dormant": dormant})
}

async fn list(State(state): State<Arc<AppState>>, Path(pid): Path<String>) -> Response {
    if let Err(r) = runtime(&state, &pid) {
        return *r;
    }
    axum::Json(describe(&state, &pid)).into_response()
}

fn apply_to_session(state: &AppState, rt: &ProjectRuntime, pid: &str) {
    let applied: BTreeMap<String, Value> = state.projects.overrides.get(pid).applied();
    rt.session.set_overrides(applied);
    // A registered value the session needs: the project's tool set (TOOLS.md 3.1).
    rt.session.set_project_tool_set(
        crate::tools::project_tool_set(&state.projects.overrides, pid).as_deref(),
    );
}

fn audit(state: &AppState, addr: SocketAddr, event: &str, pid: &str, key: &str, ok: bool) {
    state.audit.write(
        Some(&Caller {
            ip: Some(addr.ip().to_string()),
            ..Default::default()
        }),
        event,
        json!({"project": pid, "key": key, "ok": ok}),
    );
}

async fn set(
    State(state): State<Arc<AppState>>,
    Path((pid, key)): Path<(String, String)>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    let rt = match runtime(&state, &pid) {
        Ok(rt) => rt,
        Err(r) => return *r,
    };
    let Some(o) = overrides::find(&key) else {
        return err(
            StatusCode::BAD_REQUEST,
            &format!("{key} is a global setting: a project can't override it."),
        );
    };
    let Some(value) = body.get("value").cloned().filter(|v| !v.is_null()) else {
        return err(StatusCode::BAD_REQUEST, "No value.");
    };
    let value = match o.backing {
        Backing::Engine | Backing::Profile | Backing::Mode => {
            return err(
                StatusCode::BAD_REQUEST,
                &format!("Pick the {} in the chat footer.", o.label.to_lowercase()),
            );
        }
        Backing::Value => value,
        Backing::Setting => {
            // Checked as the settings page checks it; stored as it reads back.
            let mut c = global_config(&state);
            let change = schema::apply(&mut c, &key, Some(&value), false, None);
            if !change.ok {
                audit(&state, addr, "override.set", &pid, &key, false);
                return err(
                    StatusCode::BAD_REQUEST,
                    &change.error.unwrap_or_else(|| "Refused.".into()),
                );
            }
            schema::value_of(&c, &key).unwrap_or(value)
        }
    };
    state.projects.overrides.set(&pid, &key, Some(value));
    apply_to_session(&state, &rt, &pid);
    audit(&state, addr, "override.set", &pid, &key, true);
    axum::Json(describe(&state, &pid)).into_response()
}

async fn reset(
    State(state): State<Arc<AppState>>,
    Path((pid, key)): Path<(String, String)>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Response {
    let rt = match runtime(&state, &pid) {
        Ok(rt) => rt,
        Err(r) => return *r,
    };
    let backing = overrides::find(&key).map(|o| o.backing);
    let refused = match backing {
        Some(Backing::Engine) => {
            let g = global_config(&state);
            let id = AgentEngines::normalize(Some(&g.agent.engine)).unwrap_or(AgentEngines::NATIVE);
            let r = rt.session.set_engine(id).await;
            r.ok.then(|| state.projects.engines.remove(&pid));
            (!r.ok).then_some(r.message)
        }
        Some(Backing::Profile) => {
            let r = rt.session.set_profile(None).await;
            r.ok.then(|| state.projects.profiles.remove(&pid));
            (!r.ok).then_some(r.message)
        }
        Some(Backing::Mode) => {
            let r = rt.session.set_mode(None).await;
            r.ok.then(|| state.projects.modes.remove(&pid));
            (!r.ok).then_some(r.message)
        }
        // a setting, a registered value, or a dormant entry
        _ => {
            state.projects.overrides.set(&pid, &key, None);
            apply_to_session(&state, &rt, &pid);
            None
        }
    };
    audit(
        &state,
        addr,
        "override.reset",
        &pid,
        &key,
        refused.is_none(),
    );
    match refused {
        Some(m) => err(
            StatusCode::CONFLICT,
            &m.unwrap_or_else(|| "The session refused it.".into()),
        ),
        None => axum::Json(describe(&state, &pid)).into_response(),
    }
}
