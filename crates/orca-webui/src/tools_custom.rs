//! Add tool (TOOLS.md 3.4): custom tools (scripts, HTTP / OpenAPI) and MCP servers.
//!
//! * `POST /api/admin/tools/custom/describe` (a definition): the tools it makes (the schema
//!   preview);
//! * `POST /api/admin/tools/custom/test` `{tool, function, args}`: run one (the Test button);
//! * `PUT|DELETE /api/admin/tools/custom/{id}`;
//! * `PUT|DELETE /api/admin/tools/mcp/{name}` `{command, args, env, enabled}`;
//! * `POST /api/admin/tools/mcp/{name}/test` (optional body: unsaved settings).
//!
//! Secret values are never returned; sending `{"secret": true}` back keeps the stored value.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{post, put};
use serde::Deserialize;
use serde_json::{Value, json};

use orca_core::agent::tool_sets::{self, DEFAULT_SET};
use orca_core::config::{CustomToolConfig, CustomToolSetting, McpServerConfig};

use crate::server::AppState;
use crate::tools::{GATE, ToolHost, bad, configured_key, load, save};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/admin/tools/custom/describe", post(describe_custom))
        .route("/api/admin/tools/custom/test", post(test_custom))
        .route(
            "/api/admin/tools/custom/{id}",
            put(save_custom).delete(delete_custom),
        )
        .route(
            "/api/admin/tools/mcp/{name}",
            put(save_mcp).delete(delete_mcp),
        )
        .route("/api/admin/tools/mcp/{name}/test", post(test_mcp))
}

fn host(state: &AppState) -> Option<Arc<dyn ToolHost>> {
    state.options.tools.clone()
}

fn no_host() -> Response {
    bad(
        StatusCode::NOT_IMPLEMENTED,
        "Tools can't be built on this server.",
    )
}

/// A definition id: `a-z0-9_`, starting with a letter, 1-64 long.
pub fn valid_id(n: &str) -> bool {
    (1..=64).contains(&n.len())
        && n.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn is_placeholder(v: &Value) -> bool {
    v.get("secret").is_some()
}

/// Secret values sent back as `{"secret": true}` (or left out) keep the stored ones.
pub fn keep_secrets(incoming: &mut CustomToolConfig, stored: Option<&CustomToolConfig>) {
    let secrets: Vec<String> = incoming
        .settings
        .iter()
        .filter(|s| s.kind == "secret")
        .map(|s| s.name.clone())
        .collect();
    for k in secrets {
        if incoming.values.get(&k).is_none_or(is_placeholder) {
            match stored.and_then(|s| s.values.get(&k)) {
                Some(v) => {
                    incoming.values.insert(k, v.clone());
                }
                None => {
                    incoming.values.shift_remove(&k);
                }
            }
        }
    }
    incoming.values.retain(|_, v| !is_placeholder(v));
}

/// Fill `functions`, `settings` (and an empty description) from what the host makes of it.
async fn described(host: &dyn ToolHost, def: &mut CustomToolConfig) -> Result<Value, String> {
    let d = host.describe_custom(def).await?;
    def.functions = d["functions"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|f| serde_json::from_value(f.clone()).ok())
                .collect()
        })
        .unwrap_or_default();
    if let Some(obj) = d["settings"].as_object() {
        def.settings = obj
            .iter()
            .map(|(name, spec)| {
                let kind = spec["type"].as_str().unwrap_or("text");
                CustomToolSetting {
                    name: name.clone(),
                    kind: if matches!(kind, "secret" | "int" | "bool") {
                        kind.into()
                    } else {
                        "text".into()
                    },
                    description: spec["description"].as_str().unwrap_or("").into(),
                    default: spec.get("default").cloned(),
                }
            })
            .collect();
    }
    if def.description.is_empty()
        && let Some(t) = d["description"].as_str()
    {
        def.description = t.to_string();
    }
    Ok(d)
}

async fn describe_custom(
    State(state): State<Arc<AppState>>,
    axum::Json(mut def): axum::Json<CustomToolConfig>,
) -> Response {
    let Some(h) = host(&state) else {
        return no_host();
    };
    match described(h.as_ref(), &mut def).await {
        Ok(d) => axum::Json(json!({"ok": true, "described": d})).into_response(),
        Err(e) => axum::Json(json!({"ok": false, "error": e})).into_response(),
    }
}

#[derive(Deserialize)]
struct TestReq {
    tool: CustomToolConfig,
    function: String,
    #[serde(default)]
    args: Value,
}

async fn test_custom(
    State(state): State<Arc<AppState>>,
    axum::Json(mut req): axum::Json<TestReq>,
) -> Response {
    let Some(h) = host(&state) else {
        return no_host();
    };
    let m = load(&state);
    let stored = m
        .config
        .tools
        .custom
        .iter()
        .find(|t| t.id == req.tool.id)
        .cloned();
    if let Err(e) = described(h.as_ref(), &mut req.tool).await {
        return axum::Json(json!({"ok": false, "error": e})).into_response();
    }
    keep_secrets(&mut req.tool, stored.as_ref());
    let started = std::time::Instant::now();
    let result = h
        .test_custom(&req.tool, &req.function, req.args.clone())
        .await;
    state.audit.write(
        None,
        "tools.custom.test",
        json!({"id": req.tool.id, "function": req.function, "ok": result.is_ok()}),
    );
    let ms = started.elapsed().as_millis() as u64;
    match result {
        Ok(text) => axum::Json(json!({"ok": true, "result": text, "ms": ms})).into_response(),
        Err(e) => axum::Json(json!({"ok": false, "error": e, "ms": ms})).into_response(),
    }
}

async fn save_custom(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    axum::Json(mut def): axum::Json<CustomToolConfig>,
) -> Response {
    let Some(h) = host(&state) else {
        return no_host();
    };
    if !valid_id(&id) {
        return bad(
            StatusCode::BAD_REQUEST,
            "A tool's id is lowercase letters, digits and '_', starting with a letter.",
        );
    }
    if !matches!(def.kind.as_str(), "script" | "http") {
        return bad(
            StatusCode::BAD_REQUEST,
            "A tool is a script or an HTTP tool.",
        );
    }
    def.id = id.clone();
    def.timeout_seconds = def.timeout_seconds.clamp(1, 300);
    if let Err(e) = described(h.as_ref(), &mut def).await {
        return bad(StatusCode::BAD_REQUEST, e);
    }
    if def.functions.is_empty() {
        return bad(
            StatusCode::BAD_REQUEST,
            if def.kind == "script" {
                "The script has no public functions (a tool is a top-level `def` whose name doesn't start with '_')."
            } else {
                "No operations are chosen."
            },
        );
    }
    let _g = GATE.lock().await;
    let mut m = load(&state);
    // A name may not be a built-in tool's or another custom tool's.
    let mut others = m.config.clone();
    others.tools.custom.retain(|t| t.id != id);
    let taken: Vec<String> = h
        .catalog(&others)
        .into_iter()
        .map(|t| t.name.to_ascii_lowercase())
        .collect();
    for f in &def.functions {
        if taken.contains(&f.name.to_ascii_lowercase()) {
            return bad(
                StatusCode::CONFLICT,
                format!(
                    "There is already a tool called '{}': rename the function.",
                    f.name
                ),
            );
        }
    }
    let stored = m.config.tools.custom.iter().position(|t| t.id == id);
    keep_secrets(&mut def, stored.map(|i| &m.config.tools.custom[i]));
    let new_names: Vec<String> = def
        .functions
        .iter()
        .filter(|f| {
            stored.is_none_or(|i| {
                !m.config.tools.custom[i]
                    .functions
                    .iter()
                    .any(|o| o.name == f.name)
            })
        })
        .map(|f| f.name.clone())
        .collect();
    let names: Vec<String> = def.functions.iter().map(|f| f.name.clone()).collect();
    match stored {
        Some(i) => m.config.tools.custom[i] = def,
        None => m.config.tools.custom.push(def),
    }
    // New tools start as Ask in the default set (TOOLS.md 3.5); other sets turn them on.
    if !new_names.is_empty() {
        let set_name = m
            .config
            .tools
            .default_set
            .clone()
            .unwrap_or_else(|| DEFAULT_SET.into());
        let key = match configured_key(&m.config, &set_name) {
            Some(k) => k,
            None => {
                let s = tool_sets::find_set(&m.config, &set_name).unwrap_or_default();
                m.config.tools.sets.insert(set_name.clone(), s);
                set_name.clone()
            }
        };
        if let Some(set) = m.config.tools.sets.get_mut(&key) {
            for n in &new_names {
                set.modes.entry(n.clone()).or_insert_with(|| "ask".into());
            }
        }
    }
    save(
        &state,
        m,
        "tools.custom.save",
        json!({"id": id, "tools": names}),
    )
}

async fn delete_custom(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let _g = GATE.lock().await;
    let mut m = load(&state);
    let Some(i) = m.config.tools.custom.iter().position(|t| t.id == id) else {
        return bad(StatusCode::NOT_FOUND, format!("No custom tool '{id}'."));
    };
    let gone = m.config.tools.custom.remove(i);
    for set in m.config.tools.sets.values_mut() {
        set.modes.retain(|k, _| {
            !gone
                .functions
                .iter()
                .any(|f| f.name.eq_ignore_ascii_case(k))
        });
    }
    save(&state, m, "tools.custom.delete", json!({"id": id}))
}

#[derive(Deserialize)]
struct McpReq {
    command: String,
    #[serde(default)]
    args: Vec<String>,
    /// Values; `{"secret": true}` keeps the stored one.
    #[serde(default)]
    env: serde_json::Map<String, Value>,
    #[serde(default = "yes")]
    enabled: bool,
}

fn yes() -> bool {
    true
}

fn mcp_config(req: &McpReq, stored: Option<&McpServerConfig>) -> McpServerConfig {
    let mut env = orca_core::config::Map::new();
    for (k, v) in &req.env {
        match v {
            Value::String(s) => {
                env.insert(k.clone(), s.clone());
            }
            _ => {
                if let Some(old) = stored.and_then(|s| s.env.get(k)) {
                    env.insert(k.clone(), old.clone());
                }
            }
        }
    }
    McpServerConfig {
        command: req.command.trim().to_string(),
        args: req.args.clone(),
        env,
        enabled: req.enabled,
    }
}

fn valid_server_name(n: &str) -> bool {
    (1..=40).contains(&n.len())
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

async fn save_mcp(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    axum::Json(req): axum::Json<McpReq>,
) -> Response {
    if !valid_server_name(&name) {
        return bad(
            StatusCode::BAD_REQUEST,
            "A server's name is letters, digits, '-' and '_' (up to 40).",
        );
    }
    if req.command.trim().is_empty() {
        return bad(StatusCode::BAD_REQUEST, "The command is empty.");
    }
    let _g = GATE.lock().await;
    let mut m = load(&state);
    let stored = m.config.mcp_servers.get(&name).cloned();
    let config = mcp_config(&req, stored.as_ref());
    m.config.mcp_servers.insert(name.clone(), config);
    save(
        &state,
        m,
        "tools.mcp.save",
        json!({"name": name, "command": req.command, "args": req.args, "envKeys": req.env.keys().collect::<Vec<_>>()}),
    )
}

async fn delete_mcp(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Response {
    let _g = GATE.lock().await;
    let mut m = load(&state);
    if m.config.mcp_servers.shift_remove(&name).is_none() {
        return bad(StatusCode::NOT_FOUND, format!("No MCP server '{name}'."));
    }
    let key = format!("mcp:{name}");
    for set in m.config.tools.sets.values_mut() {
        set.modes.retain(|k, _| !k.eq_ignore_ascii_case(&key));
    }
    save(&state, m, "tools.mcp.delete", json!({"name": name}))
}

/// Test a server: the body's settings (unsaved edits), else the stored ones.
async fn test_mcp(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    body: Option<axum::Json<McpReq>>,
) -> Response {
    let Some(h) = host(&state) else {
        return no_host();
    };
    let m = load(&state);
    let stored = m.config.mcp_servers.get(&name).cloned();
    let config = match (&body, &stored) {
        (Some(b), _) => mcp_config(b, stored.as_ref()),
        (None, Some(s)) => s.clone(),
        (None, None) => return bad(StatusCode::NOT_FOUND, format!("No MCP server '{name}'.")),
    };
    state.audit.write(
        None,
        "tools.mcp.test",
        json!({"name": name, "command": config.command}),
    );
    match h.probe_mcp(&name, &config).await {
        Ok(tools) => axum::Json(json!({"ok": true, "tools": tools})).into_response(),
        Err(e) => axum::Json(json!({"ok": false, "error": e})).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_kept_and_never_replaced_by_placeholders() {
        let setting = CustomToolSetting {
            name: "key".into(),
            kind: "secret".into(),
            ..Default::default()
        };
        let mut stored = CustomToolConfig {
            settings: vec![setting.clone()],
            ..Default::default()
        };
        stored.values.insert("key".into(), json!("real"));
        let mut incoming = CustomToolConfig {
            settings: vec![setting],
            ..Default::default()
        };
        incoming
            .values
            .insert("key".into(), json!({"secret": true}));
        keep_secrets(&mut incoming, Some(&stored));
        assert_eq!(incoming.values["key"], json!("real"));
        incoming.values.insert("key".into(), json!("new"));
        keep_secrets(&mut incoming, Some(&stored));
        assert_eq!(incoming.values["key"], json!("new"));
        let mut fresh = incoming.clone();
        fresh.values.insert("key".into(), json!({"secret": true}));
        keep_secrets(&mut fresh, None);
        assert!(fresh.values.is_empty());
    }

    #[test]
    fn ids() {
        assert!(valid_id("weather_2"));
        assert!(!valid_id("Weather"));
        assert!(!valid_id("../x"));
        assert!(valid_server_name("my-server_1"));
        assert!(!valid_server_name("a b"));
    }
}
