//! The Tools tab (TOOLS.md): every tool the agent can have, tool sets (Off / Ask / Always allow
//! per tool), which models use which set, and user-built tools. Admin-only (`/api/admin/...`).
//!
//! * `GET /api/admin/tools`: the catalog, the sets, the assignments, the custom tools and MCP
//!   servers (secrets left out);
//! * `POST /api/admin/tools/sets` `{name, copyFrom?}`: a new set (a copy of another);
//! * `PUT /api/admin/tools/sets/{name}` `{modes?, unlisted?, rename?}`;
//! * `DELETE /api/admin/tools/sets/{name}` (not Default);
//! * `PUT /api/admin/tools/assign` `{defaultSet?, modelSets?: {model: set | null}}`.
//!
//! Changes are saved to config.json and running sessions take them before their next turn.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use orca_core::agent::tool_sets::{self, DEFAULT_SET, ToolMode, Unlisted};
use orca_core::config::{ConfigManager, OrcaConfig, ToolSetConfig};

use crate::server::AppState;

/// A tool as the Tools tab lists it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogTool {
    pub name: String,
    pub description: String,
    /// "ReadOnly", "Moderate" or "Dangerous".
    pub risk: String,
    /// "built-in", "media", "mcp", "script" or "http".
    pub source: String,
    /// A heading to group by (the MCP server, the custom tool's title, "Files"...).
    pub group: String,
}

/// What lists the tools (the CLI crate builds a registry; this crate has no tools of its own).
#[async_trait::async_trait]
pub trait ToolHost: Send + Sync {
    /// Every tool a session with `config` would have (MCP tools: the ones known so far).
    fn catalog(&self, config: &OrcaConfig) -> Vec<CatalogTool>;

    /// Connect to an MCP server and list its tools (`Add tool -> MCP server -> Test`).
    async fn probe_mcp(
        &self,
        name: &str,
        server: &orca_core::config::McpServerConfig,
    ) -> Result<Vec<CatalogTool>, String> {
        let _ = (name, server);
        Err("MCP servers can't be tested here.".into())
    }

    /// Run one tool of a custom tool definition with `args` (the editor's Test button).
    async fn test_custom(
        &self,
        tool: &orca_core::config::CustomToolConfig,
        function: &str,
        args: Value,
    ) -> Result<String, String> {
        let _ = (tool, function, args);
        Err("Custom tools can't be tested here.".into())
    }

    /// The tools a custom definition makes (the schema preview).
    async fn describe_custom(
        &self,
        tool: &orca_core::config::CustomToolConfig,
    ) -> Result<Value, String> {
        let _ = tool;
        Err("Custom tools can't be described here.".into())
    }
}

pub(crate) static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub fn routes() -> Router<Arc<AppState>> {
    register_override();
    Router::new()
        .route("/api/admin/tools", get(list))
        .route("/api/admin/tools/sets", post(create_set))
        .route(
            "/api/admin/tools/sets/{name}",
            put(update_set).delete(delete_set),
        )
        .route("/api/admin/tools/assign", put(assign))
        .route("/api/admin/tools/projects/{pid}", put(project_set))
        .merge(crate::tools_custom::routes())
}

pub(crate) fn bad(status: StatusCode, msg: impl Into<String>) -> Response {
    (
        status,
        axum::Json(json!({"ok": false, "error": msg.into()})),
    )
        .into_response()
}

pub(crate) fn load(state: &AppState) -> ConfigManager {
    let mut m = ConfigManager::new(state.options.config_home.as_deref());
    let _ = m.load();
    m
}

/// Save, tell the running sessions, audit.
pub(crate) fn save(state: &AppState, m: ConfigManager, event: &str, fields: Value) -> Response {
    if let Err(e) = m.save() {
        return bad(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    for rt in state.projects.created() {
        rt.session.reload_tools();
    }
    state.audit.write(None, event, fields);
    axum::Json(json!({"ok": true})).into_response()
}

fn sets_json(config: &OrcaConfig) -> Vec<Value> {
    tool_sets::all_sets(config)
        .into_iter()
        .map(|(name, set, built_in)| {
            json!({
                "name": name,
                "modes": set.modes,
                "unlisted": Unlisted::parse(&set.unlisted).as_str(),
                "builtIn": built_in,
            })
        })
        .collect()
}

/// The model names the config knows (the client adds the router's and Local Engines').
fn known_models(config: &OrcaConfig) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |m: &str| {
        if !m.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(m)) {
            out.push(m.to_string());
        }
    };
    for m in &config.lm_studio.models {
        add(m);
    }
    for m in config.tools.model_sets.keys() {
        add(m);
    }
    out
}

/// A custom tool as the API shows it: secret values replaced by whether they are set.
pub(crate) fn redact_custom(t: &orca_core::config::CustomToolConfig) -> Value {
    let mut v = serde_json::to_value(t).unwrap_or(Value::Null);
    let secrets: Vec<&str> = t
        .settings
        .iter()
        .filter(|s| s.kind == "secret")
        .map(|s| s.name.as_str())
        .collect();
    if let Some(values) = v.get_mut("values").and_then(Value::as_object_mut) {
        for k in secrets {
            if values.contains_key(k) {
                values.insert(k.to_string(), json!({"secret": true}));
            }
        }
    }
    v
}

/// MCP servers without their environment values (they are often keys).
pub(crate) fn redact_mcp(config: &OrcaConfig) -> Value {
    let mut out = serde_json::Map::new();
    for (name, s) in &config.mcp_servers {
        out.insert(
            name.clone(),
            json!({
                "command": s.command,
                "args": s.args,
                "envKeys": s.env.keys().collect::<Vec<_>>(),
                "enabled": s.enabled,
            }),
        );
    }
    Value::Object(out)
}

async fn list(State(state): State<Arc<AppState>>) -> Response {
    let m = load(&state);
    let config = &m.config;
    let availability = media_availability(config).await;
    let tools: Vec<Value> = state
        .options
        .tools
        .as_ref()
        .map(|h| h.catalog(config))
        .unwrap_or_default()
        .into_iter()
        .map(|t| {
            let mut v = serde_json::to_value(&t).unwrap_or(Value::Null);
            v["settingsKeys"] = json!(tool_sets::settings_keys(&t.name));
            v["mediaKind"] = json!(tool_sets::media_kind(&t.name));
            if let Some(k) = tool_sets::media_kind(&t.name) {
                v["availability"] = availability.get(k).cloned().unwrap_or(Value::Null);
            }
            v["advertisedByDefault"] = json!(
                orca_core::agent::tool_exposure::is_advertised_by_lists(&t.name, config)
            );
            v["legacy"] = json!(if config
                .permissions
                .disabled_tools
                .iter()
                .any(|x| x.eq_ignore_ascii_case(&t.name))
            {
                Some("off")
            } else if config
                .permissions
                .always_approve
                .iter()
                .any(|x| x.eq_ignore_ascii_case(&t.name))
            {
                Some("allow")
            } else {
                None
            });
            v
        })
        .collect();
    axum::Json(json!({
        "tools": tools,
        "sets": sets_json(config),
        "defaultSet": config.tools.default_set.clone().unwrap_or_else(|| DEFAULT_SET.into()),
        "modelSets": config.tools.model_sets,
        "models": known_models(config),
        "approvals": {
            "readOnly": config.permissions.auto_approve_read_only,
            "moderate": config.permissions.auto_approve_moderate,
            "all": config.permissions.auto_approve_all,
        },
        "toolProfile": config.tool_profile,
        "custom": config.tools.custom.iter().map(redact_custom).collect::<Vec<_>>(),
        "mcpServers": redact_mcp(config),
        "projectKey": "project.toolSet",
    "projects": state.projects.list().iter().filter(|p| !p.read_only).map(|p| json!({
            "id": p.id(),
            "name": p.info.name,
            "set": project_tool_set(&state.projects.overrides, p.id()),
        })).collect::<Vec<_>>(),
    }))
    .into_response()
}

/// A set name: 1-40 printable characters, no `/`.
fn valid_set_name(n: &str) -> bool {
    let t = n.trim();
    !t.is_empty() && t.len() <= 40 && t == n && !n.contains('/') && !n.chars().any(char::is_control)
}

pub(crate) fn configured_key(config: &OrcaConfig, name: &str) -> Option<String> {
    config
        .tools
        .sets
        .keys()
        .find(|k| k.eq_ignore_ascii_case(name))
        .cloned()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSet {
    name: String,
    #[serde(default)]
    copy_from: Option<String>,
}

async fn create_set(
    State(state): State<Arc<AppState>>,
    axum::Json(req): axum::Json<CreateSet>,
) -> Response {
    let _g = GATE.lock().await;
    let mut m = load(&state);
    if !valid_set_name(&req.name) {
        return bad(
            StatusCode::BAD_REQUEST,
            "A set's name is 1-40 characters, without '/'.",
        );
    }
    if tool_sets::find_set(&m.config, &req.name).is_some() {
        return bad(
            StatusCode::CONFLICT,
            format!("There is already a set '{}'.", req.name),
        );
    }
    let set = match req.copy_from.as_deref() {
        Some(from) => match tool_sets::find_set(&m.config, from) {
            Some(s) => s,
            None => return bad(StatusCode::NOT_FOUND, format!("No set '{from}'.")),
        },
        None => ToolSetConfig::default(),
    };
    m.config.tools.sets.insert(req.name.clone(), set);
    save(
        &state,
        m,
        "tools.set.create",
        json!({"name": req.name, "copyFrom": req.copy_from}),
    )
}

#[derive(Deserialize)]
struct UpdateSet {
    #[serde(default)]
    modes: Option<serde_json::Map<String, Value>>,
    #[serde(default)]
    unlisted: Option<String>,
    #[serde(default)]
    rename: Option<String>,
}

/// Apply `{tool: mode | null}` to a set. In Default, a tool given a mode leaves the old lists.
fn apply_modes(
    config: &mut OrcaConfig,
    key: &str,
    modes: &serde_json::Map<String, Value>,
) -> Result<(), String> {
    let legacy = key.eq_ignore_ascii_case(DEFAULT_SET);
    for (tool, v) in modes {
        if tool.trim().is_empty() {
            return Err("A tool name is empty.".into());
        }
        let set = config.tools.sets.get_mut(key).expect("set exists");
        let existing = set
            .modes
            .keys()
            .find(|k| k.eq_ignore_ascii_case(tool))
            .cloned();
        match v {
            Value::Null => {
                if let Some(k) = existing {
                    set.modes.shift_remove(&k);
                }
            }
            Value::String(s) => {
                let mode =
                    ToolMode::parse(s).ok_or_else(|| format!("'{s}' is not off, ask or allow."))?;
                let k = existing.unwrap_or_else(|| tool.clone());
                set.modes.insert(k, mode.as_str().into());
            }
            _ => return Err(format!("The mode of '{tool}' is not a string.")),
        }
        if legacy {
            let p = &mut config.permissions;
            p.disabled_tools.retain(|t| !t.eq_ignore_ascii_case(tool));
            p.always_approve.retain(|t| !t.eq_ignore_ascii_case(tool));
        }
    }
    Ok(())
}

async fn update_set(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    axum::Json(req): axum::Json<UpdateSet>,
) -> Response {
    let _g = GATE.lock().await;
    let mut m = load(&state);
    let key = match configured_key(&m.config, &name) {
        Some(k) => k,
        None => match tool_sets::find_set(&m.config, &name) {
            // A built-in set is written the first time it is edited.
            Some(s) => {
                let canonical = tool_sets::BUILT_IN_SETS
                    .iter()
                    .find(|b| b.eq_ignore_ascii_case(&name))
                    .map_or(name.clone(), |b| b.to_string());
                m.config.tools.sets.insert(canonical.clone(), s);
                canonical
            }
            None => return bad(StatusCode::NOT_FOUND, format!("No set '{name}'.")),
        },
    };
    if let Some(modes) = &req.modes
        && let Err(e) = apply_modes(&mut m.config, &key, modes)
    {
        return bad(StatusCode::BAD_REQUEST, e);
    }
    if let Some(u) = &req.unlisted {
        let parsed = Unlisted::parse(u);
        if parsed == Unlisted::Default && !matches!(u.trim(), "" | "default") {
            return bad(
                StatusCode::BAD_REQUEST,
                format!("'{u}' is not default, on, off, ask or allow."),
            );
        }
        let set = m.config.tools.sets.get_mut(&key).expect("set exists");
        set.unlisted = match parsed {
            Unlisted::Default => String::new(),
            other => other.as_str().into(),
        };
    }
    if let Some(new) = req.rename.as_deref().filter(|n| *n != key) {
        if key.eq_ignore_ascii_case(DEFAULT_SET) {
            return bad(StatusCode::BAD_REQUEST, "The Default set can't be renamed.");
        }
        if !valid_set_name(new) {
            return bad(
                StatusCode::BAD_REQUEST,
                "A set's name is 1-40 characters, without '/'.",
            );
        }
        if !new.eq_ignore_ascii_case(&key) && tool_sets::find_set(&m.config, new).is_some() {
            return bad(
                StatusCode::CONFLICT,
                format!("There is already a set '{new}'."),
            );
        }
        let t = &mut m.config.tools;
        if let Some(i) = t.sets.get_index_of(&key) {
            let (_, v) = t.sets.shift_remove_index(i).expect("index exists");
            t.sets.shift_insert(i, new.to_string(), v);
        }
        for v in t.model_sets.values_mut() {
            if v.eq_ignore_ascii_case(&key) {
                *v = new.to_string();
            }
        }
        if t.default_set
            .as_deref()
            .is_some_and(|d| d.eq_ignore_ascii_case(&key))
        {
            t.default_set = Some(new.to_string());
        }
        for p in state.projects.list() {
            if project_tool_set(&state.projects.overrides, p.id())
                .is_some_and(|s| s.eq_ignore_ascii_case(&key))
            {
                state
                    .projects
                    .overrides
                    .set(p.id(), TOOL_SET_KEY, Some(json!(new)));
                p.session.set_project_tool_set(Some(new));
            }
        }
    }
    save(
        &state,
        m,
        "tools.set.update",
        json!({"name": key, "modes": req.modes, "unlisted": req.unlisted, "rename": req.rename}),
    )
}

async fn delete_set(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Response {
    let _g = GATE.lock().await;
    if name.eq_ignore_ascii_case(DEFAULT_SET) {
        return bad(StatusCode::BAD_REQUEST, "The Default set can't be deleted.");
    }
    let mut m = load(&state);
    let t = &mut m.config.tools;
    if let Some(k) = t
        .sets
        .keys()
        .find(|k| k.eq_ignore_ascii_case(&name))
        .cloned()
    {
        t.sets.shift_remove(&k);
    }
    // A built-in set can't be deleted for good: it is shown again, unconfigured.
    t.model_sets.retain(|_, v| !v.eq_ignore_ascii_case(&name));
    if t.default_set
        .as_deref()
        .is_some_and(|d| d.eq_ignore_ascii_case(&name))
    {
        t.default_set = None;
    }
    save(&state, m, "tools.set.delete", json!({"name": name}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Assign {
    /// `Some(None)`: back to Default.
    #[serde(default, with = "double_option")]
    default_set: Option<Option<String>>,
    #[serde(default)]
    model_sets: Option<serde_json::Map<String, Value>>,
}

mod double_option {
    use serde::{Deserialize, Deserializer};
    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Option<String>>, D::Error> {
        Ok(Some(Option::deserialize(d)?))
    }
}

async fn assign(
    State(state): State<Arc<AppState>>,
    axum::Json(req): axum::Json<Assign>,
) -> Response {
    let _g = GATE.lock().await;
    let mut m = load(&state);
    let known = |c: &OrcaConfig, n: &str| tool_sets::find_set(c, n).is_some();
    if let Some(d) = &req.default_set {
        match d.as_deref().filter(|s| !s.is_empty()) {
            Some(n) if !known(&m.config, n) => {
                return bad(StatusCode::NOT_FOUND, format!("No set '{n}'."));
            }
            Some(n) if n.eq_ignore_ascii_case(DEFAULT_SET) => m.config.tools.default_set = None,
            Some(n) => m.config.tools.default_set = Some(n.to_string()),
            None => m.config.tools.default_set = None,
        }
    }
    if let Some(ms) = &req.model_sets {
        for (model, v) in ms {
            let model = model.trim();
            if model.is_empty() {
                return bad(StatusCode::BAD_REQUEST, "A model name is empty.");
            }
            let existing = m
                .config
                .tools
                .model_sets
                .keys()
                .find(|k| k.eq_ignore_ascii_case(model))
                .cloned();
            match v.as_str().filter(|s| !s.is_empty()) {
                None => {
                    if let Some(k) = existing {
                        m.config.tools.model_sets.shift_remove(&k);
                    }
                }
                Some(set) if !known(&m.config, set) => {
                    return bad(StatusCode::NOT_FOUND, format!("No set '{set}'."));
                }
                Some(set) => {
                    m.config.tools.model_sets.insert(
                        existing.unwrap_or_else(|| model.to_string()),
                        set.to_string(),
                    );
                }
            }
        }
    }
    save(
        &state,
        m,
        "tools.assign",
        json!({"defaultSet": req.default_set, "modelSets": req.model_sets}),
    )
}

/// The project override key of the tool set (TOOLS.md 3.1), a value in 🟦A's
/// `project-overrides.json` (`Backing::Value`): shown and reset in This project like the others.
pub const TOOL_SET_KEY: &str = "toolSet";

/// Make the tool set overridable per project (called once when the routes are built).
pub fn register_override() {
    crate::projects::overrides::register(crate::projects::overrides::Overridable::new(
        TOOL_SET_KEY,
        "Tool set",
        "Which tools the agent has (Off, Ask, Always allow): a project may need another set than its model's, e.g. Chat only for notes.",
        "tools",
        crate::projects::overrides::Backing::Value,
    ));
}

/// A project's tool set override, if any.
pub fn project_tool_set(
    store: &crate::projects::overrides::OverrideStore,
    pid: &str,
) -> Option<String> {
    store
        .value(pid, TOOL_SET_KEY)
        .and_then(|v| v.as_str().map(str::to_string))
        .filter(|s| !s.is_empty())
}

/// `PUT /api/admin/tools/projects/{pid}` `{set: name | null}`: the project's tool set override,
/// applied to its session before the next request.
async fn project_set(
    State(state): State<Arc<AppState>>,
    Path(pid): Path<String>,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    let Some(rt) = state.projects.get(&pid) else {
        return bad(StatusCode::NOT_FOUND, "No such project.");
    };
    let set = body["set"].as_str().filter(|s| !s.is_empty());
    if let Some(n) = set
        && tool_sets::find_set(&load(&state).config, n).is_none()
    {
        return bad(StatusCode::NOT_FOUND, format!("No set '{n}'."));
    }
    state
        .projects
        .overrides
        .set(&pid, TOOL_SET_KEY, set.map(|s| json!(s)));
    rt.session.set_project_tool_set(set);
    state
        .audit
        .write(None, "tools.project", json!({"project": pid, "set": set}));
    axum::Json(json!({"ok": true})).into_response()
}

/// The media kinds' availability for the Tools tab (a tool with no engine is shown disabled,
/// with why and where to fix it; the model is offered only the tools that work now, as
/// `tool_exposure` decides): `{kind: {available, reason, fix}}`. `fix.kind`: `add-engine`
/// (Local Engines, that kind), `router` (the router has no engine of it) or `use-router` (a
/// custom image server that won't work).
async fn media_availability(config: &OrcaConfig) -> serde_json::Map<String, Value> {
    use orca_core::engine_prefs::kinds;
    use orca_core::media_route;
    let lm = &config.lm_studio;
    let router = lm.is_router();
    if router {
        media_route::refresh_router_kinds(
            &lm.base_url,
            &lm.resolve_api_key(),
            &orca_core::router_mode::probe_client(),
        )
        .await;
    }
    let label = |k: &str| match k {
        kinds::IMAGE => "image",
        kinds::TTS => "speech",
        kinds::STT => "transcription",
        kinds::MUSIC => "music",
        kinds::VIDEO => "video",
        _ => "media",
    };
    let mut out = serde_json::Map::new();
    for k in kinds::ALL {
        let custom =
            k == kinds::IMAGE && crate::engine_choices::image_custom(&config.image_gen, lm);
        let ok = media_route::available(lm, k) || (k == kinds::IMAGE && config.image_gen.enabled);
        let v = if !ok && router {
            json!({"available": false, "reason": format!("No {} engine: the Sothoth Router has none.", label(k)),
                   "fix": {"kind": "router", "engineKind": k}})
        } else if !ok {
            json!({"available": false, "reason": format!("No {} engine in Local Engines (or none exposed as a tool).", label(k)),
                   "fix": {"kind": "add-engine", "engineKind": k}})
        } else if router && custom {
            match crate::engine_choices::image_server_problem(
                &config.image_gen.base_url,
                &orca_core::router_mode::probe_client(),
            )
            .await
            {
                Some(p) => json!({"available": true,
                    "reason": format!("Images go to {}: {}", config.image_gen.base_url, p["message"].as_str().unwrap_or_default()),
                    "fix": {"kind": "use-router", "engineKind": k}}),
                None => json!({"available": true}),
            }
        } else {
            json!({"available": true})
        };
        out.insert(k.to_string(), v);
    }
    out
}
