//! Teams (docs/design/TEAMS.md): each signed-in user's own agent teams, and each project's
//! chosen team. Everything here is scoped to the caller: a user (an admin too) sees and edits
//! only their own teams; built-in templates are read-only for everyone.
//!
//! * `GET /api/teams`: `{teams, templates, selected, kinds, tools, aliases}`;
//! * `POST /api/teams` `{name, from}`: a new team, a copy of a template (`builtin:starter`, the
//!   default) or of one of the caller's teams;
//! * `GET|PUT|DELETE /api/teams/{id}`: one of the caller's teams (`PUT` takes the whole team:
//!   name, lead, members; a running session on it takes the change before its next turn);
//! * `GET /api/projects/{pid}/team`: the project's team (`{team, name, mine}`);
//! * `POST /api/projects/{pid}/team` `{team}`: choose one of the caller's teams or a template
//!   for the project (null: none); it also becomes the caller's last chosen team. The session is
//!   made again with it before its next turn, as a mode change is.
//!
//! Settings › Team (`/api/admin/team`, the shared `<config>/agents/*.md` files) is gone: the
//! files still load when a session has no chosen team.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use orca_core::live::types;
use orca_core::orchestration::custom_agents::WATCH_KINDS;
use orca_core::orchestration::teams::{self, Team, TeamStore};
use serde_json::{Value, json};

use crate::login::{Principal, principal_of};
use crate::projects::manager::team_ref_text;
use crate::server::AppState;
use crate::tools::{bad, load};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/teams", get(list).post(create))
        .route("/api/teams/{id}", get(one).put(save).delete(remove))
        .route(
            "/api/projects/{pid}/team",
            get(project_team).post(choose_team),
        )
}

/// The caller (None: a server without accounts, whose teams are the server's own).
fn caller(req: &Request<Body>) -> Option<Principal> {
    principal_of(req)
}

fn store(state: &AppState, p: &Option<Principal>) -> TeamStore {
    state.projects.team_store(p.as_ref().map(|p| p.user_id))
}

fn user_of(p: &Option<Principal>) -> Option<i64> {
    p.as_ref().map(|p| p.user_id)
}

#[allow(clippy::result_large_err)]
async fn body_json(req: Request<Body>) -> Result<Value, Response> {
    let bytes = axum::body::to_bytes(req.into_body(), 4 * 1024 * 1024)
        .await
        .map_err(|_| bad(StatusCode::PAYLOAD_TOO_LARGE, "The team is too large."))?;
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes).map_err(|e| bad(StatusCode::BAD_REQUEST, e.to_string()))
}

async fn list(State(state): State<Arc<AppState>>, req: Request<Body>) -> Response {
    let p = caller(&req);
    let s = store(&state, &p);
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
    let selected = s.selected().filter(|id| s.resolve(id).is_some());
    axum::Json(json!({
        "teams": s.list(),
        "templates": teams::templates(),
        "selected": selected,
        "kinds": WATCH_KINDS,
        "tools": tools,
        "aliases": aliases,
    }))
    .into_response()
}

/// The model aliases as the router resolves them now (LAYOUTS-V2.md 9.1): `{layout, aliases:
/// {alias: model}, sources: {alias: "layout" | "default" | "fallback" | "auto"}, autoChat}`,
/// or `{error}` when the router can't be asked; null outside router mode.
async fn model_aliases(config: &orca_core::config::OrcaConfig) -> Value {
    let lm = &config.lm_studio;
    if config.demo_mode || !lm.is_router() {
        return Value::Null;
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

async fn create(State(state): State<Arc<AppState>>, req: Request<Body>) -> Response {
    let p = caller(&req);
    let body = match body_json(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let name = body["name"].as_str().unwrap_or("");
    let from = body["from"].as_str().filter(|f| !f.is_empty());
    let s = store(&state, &p);
    match s.create(name, from, p.as_ref().map(|p| p.username.as_str())) {
        Ok(team) => {
            state.audit.write(
                None,
                "team.create",
                json!({"team": team.id, "from": team.from}),
            );
            axum::Json(json!({"ok": true, "team": team})).into_response()
        }
        Err(e) => bad(StatusCode::BAD_REQUEST, e),
    }
}

async fn one(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    req: Request<Body>,
) -> Response {
    let p = caller(&req);
    match store(&state, &p).resolve(&id) {
        Some(team) => axum::Json(team).into_response(),
        None => bad(StatusCode::NOT_FOUND, "No such team."),
    }
}

async fn save(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    req: Request<Body>,
) -> Response {
    let p = caller(&req);
    let body = match body_json(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let mut team: Team = match serde_json::from_value(body) {
        Ok(t) => t,
        Err(e) => return bad(StatusCode::BAD_REQUEST, e.to_string()),
    };
    team.id = id.clone();
    let s = store(&state, &p);
    if id.starts_with(teams::BUILTIN_PREFIX) {
        return bad(
            StatusCode::BAD_REQUEST,
            "Built-in templates are read-only: copy one to change it.",
        );
    }
    if s.get(&id).is_none() {
        return bad(StatusCode::NOT_FOUND, "No such team.");
    }
    match s.save(team) {
        Ok(team) => {
            state
                .audit
                .write(None, "team.save", json!({"team": team.id}));
            let updated = retarget(&state, user_of(&p), &id, Some(&team));
            axum::Json(json!({"ok": true, "team": team, "sessions": updated})).into_response()
        }
        Err(e) => bad(StatusCode::BAD_REQUEST, e),
    }
}

async fn remove(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    req: Request<Body>,
) -> Response {
    let p = caller(&req);
    match store(&state, &p).delete(&id) {
        Ok(true) => {
            state.audit.write(None, "team.delete", json!({"team": id}));
            let updated = retarget(&state, user_of(&p), &id, None);
            axum::Json(json!({"ok": true, "removed": true, "sessions": updated})).into_response()
        }
        Ok(false) => bad(StatusCode::NOT_FOUND, "No such team."),
        Err(e) => bad(StatusCode::BAD_REQUEST, e),
    }
}

/// The sessions whose project runs on `(user, id)` take `team` (None: it was deleted) before
/// their next turn. Returns how many.
fn retarget(state: &AppState, user: Option<i64>, id: &str, team: Option<&Team>) -> usize {
    let mut n = 0;
    for rt in state.projects.created() {
        if rt.read_only {
            continue;
        }
        if state.projects.project_team_ref(&rt.info) == Some((user, id.to_string())) {
            rt.session
                .set_preferred_team(team.map(|t| Arc::new(t.clone())));
            n += 1;
        }
    }
    n
}

async fn project_team(
    State(state): State<Arc<AppState>>,
    Path(pid): Path<String>,
    req: Request<Body>,
) -> Response {
    let p = caller(&req);
    let Some(rt) = state.projects.get(&pid) else {
        return bad(StatusCode::NOT_FOUND, "No such project.");
    };
    let explicit = state.projects.teams.get(&pid).filter(|v| !v.is_empty());
    let chosen = state.projects.project_team(&rt.info);
    let me = user_of(&p);
    let (team, name, mine) = match &chosen {
        Some(((user, id), t)) => (Some(id.clone()), Some(t.name.clone()), *user == me),
        None => (None, None, true),
    };
    axum::Json(json!({
        "team": team,
        "name": name,
        // the caller's own team (or a template): theirs to edit
        "mine": mine,
        // chosen for this project (else its owner's last chosen team)
        "explicit": explicit.is_some(),
        "readOnly": rt.read_only,
    }))
    .into_response()
}

async fn choose_team(
    State(state): State<Arc<AppState>>,
    Path(pid): Path<String>,
    req: Request<Body>,
) -> Response {
    let p = caller(&req);
    let body = match body_json(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Some(rt) = state.projects.get(&pid) else {
        return bad(StatusCode::NOT_FOUND, "No such project.");
    };
    if rt.read_only {
        return bad(
            StatusCode::BAD_REQUEST,
            "This is a bench run: it can be watched, not driven.",
        );
    }
    let me = user_of(&p);
    let s = store(&state, &p);
    let id = body["team"].as_str().filter(|t| !t.is_empty());
    let team = match id {
        Some(id) => match s.resolve(id) {
            Some(t) => Some(t),
            None => return bad(StatusCode::NOT_FOUND, "No such team."),
        },
        None => None,
    };
    let result = rt.session.set_team(team.clone().map(Arc::new)).await;
    if result.ok {
        match &team {
            Some(t) => {
                state.projects.teams.set(&pid, &team_ref_text(me, &t.id));
                if let Err(e) = s.set_selected(Some(&t.id)) {
                    tracing::warn!("teams: remember the last chosen team: {e}");
                }
                let text = format!(
                    "Team {}: the session restarts with it on your next prompt, on the same conversation.",
                    t.name
                );
                rt.session
                    .bus()
                    .publish(types::NOTICE, json!({"level": "info", "text": text}));
            }
            None => state.projects.teams.remove(&pid),
        }
    }
    state.audit.write(
        None,
        "team.project",
        json!({"project": pid, "team": id, "ok": result.ok}),
    );
    let status = if result.ok {
        StatusCode::OK
    } else {
        StatusCode::CONFLICT
    };
    (
        status,
        axum::Json(json!({"ok": result.ok, "team": id, "message": result.message})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::manager::parse_team_ref;

    #[test]
    fn team_refs_round_trip() {
        assert_eq!(team_ref_text(Some(3), "x-1"), "3/x-1");
        assert_eq!(
            parse_team_ref("3/builtin:starter"),
            Some((Some(3), "builtin:starter".into()))
        );
        assert_eq!(parse_team_ref("/x"), Some((None, "x".into())));
        assert_eq!(parse_team_ref("x"), None);
        assert_eq!(parse_team_ref("a/x"), None);
        assert_eq!(parse_team_ref("3/"), None);
    }
}
