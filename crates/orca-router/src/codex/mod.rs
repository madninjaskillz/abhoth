//! The Codex engine (ROUTER.md 21): OpenAI models (`gpt-...`) served as ordinary routes,
//! answered by the Codex CLI under the operator's own ChatGPT subscription login. The sibling
//! of the Claude engine (crate::claude), built the same way.
//!
//! It is a virtual server with one virtual card: `codex` in `router.json` adds an upstream
//! (`engine = "codex-cli"`, url `codex-cli://local`, `lanes = maxSessions`) and one deployment
//! per route. Routing, fallbacks, placement, leases, metrics and the request log treat it like
//! any card; layout switches, on-demand switching and the qfn-lb paths never touch it.
//!
//! Each request runs one short `codex app-server` (JSON-RPC over stdio): an ephemeral thread
//! with the caller's system prompt as its base instructions, the client's tools as Codex
//! dynamic tools, Codex's own tools off (and any approval it still asks for declined), a
//! read-only sandbox on an empty working directory, one turn ([`engine`], behind the
//! `codex-engine` cargo feature). The pieces here (config, expansion into the snapshot,
//! access) build without the feature so a config that names the engine is refused clearly by
//! a router built without it.

pub mod convert;
#[cfg(feature = "codex-engine")]
pub mod engine;

use std::net::IpAddr;

use axum::http::HeaderMap;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::claude::{Outcome, valid_access};
use crate::config::{Deployment, RouterConfig, Snapshot, Upstream};
use crate::state::AppState;

/// The engine kind of the virtual card.
pub const ENGINE: &str = "codex-cli";
/// The virtual card's upstream url (never dialled).
pub const VIRTUAL_URL: &str = "codex-cli://local";
/// A route model that leaves the choice to Codex (its config, else its catalog's default).
pub const DEFAULT_MODEL: &str = "default";

/// Codex features turned off for every session: everything that is a tool of Codex's own
/// (shell, exec, patching, images, web, apps, plugins, agents) or reads the operator's setup.
/// Names a Codex version does not know are ignored by it (with a warning on its stderr).
pub const DISABLED_FEATURES: &[&str] = &[
    "shell_tool",
    "unified_exec",
    "apply_patch_freeform",
    "view_image",
    "image_generation",
    "web_search_request",
    "web_search_cached",
    "apps",
    "plugins",
    "skill_mcp_dependency_install",
    "multi_agent",
    "multi_agent_v2",
    "goals",
    "memories",
    "hooks",
    "browser_use",
    "computer_use",
    "in_app_browser",
    "tool_suggest",
    "sleep_tool",
    "js_repl",
];

/// Environment variables never passed to the CLI: API keys (the subscription only) and the
/// markers a Codex that started the router sets for its shells.
pub const STRIPPED_ENV: &[&str] = &[
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "CODEX_THREAD_ID",
    "CODEX_SANDBOX",
    "CODEX_SANDBOX_NETWORK_DISABLED",
];

/// The environment of every Codex CLI the router starts (sessions, the login, its checks): the
/// API keys removed, and `CODEX_HOME` set to `codexHome` (created, private to the router's user,
/// if missing). Returns the `codexHome` in force, if any.
pub fn cli_env(
    cfg: &CodexConfig,
    cmd: &mut tokio::process::Command,
) -> std::io::Result<Option<String>> {
    for k in STRIPPED_ENV {
        cmd.env_remove(k);
    }
    let home = cfg.home();
    if let Some(h) = &home {
        crate::sublogin::ensure_dir(std::path::Path::new(h))
            .map_err(|e| std::io::Error::new(e.kind(), format!("codexHome {h}: {e}")))?;
        cmd.env("CODEX_HOME", h);
    }
    Ok(home)
}

/// `codex` in `router.json`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexConfig {
    pub enabled: bool,
    /// The virtual card's id (an upstream key; must not be a real card or Claude's).
    pub card: String,
    /// The CLI: `codex` on PATH, or a full path.
    pub command: String,
    /// Added after `app-server` (e.g. `["--enable", "some_feature"]`).
    pub extra_args: Vec<String>,
    /// Concurrent sessions (the card's lanes); spawned per request, none kept idle.
    pub max_sessions: u32,
    /// How long a request waits for a free session before it gets 429 + Retry-After.
    pub queue_seconds: u64,
    /// One request, start to end (the CLI is killed after it).
    pub timeout_seconds: u64,
    /// While the subscription is rate limited, a request waits this long for the reset rather
    /// than failing; a longer wait answers 429 with Retry-After.
    pub rate_limit_wait_seconds: u64,
    /// Empty directory the CLI runs in; default `<temp>/abhoth-codex`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_dir: Option<String>,
    /// The CLI's `CODEX_HOME` (its `auth.json` login, `config.toml`), created if missing. Set
    /// it to a directory of the engine's own so the operator's `AGENTS.md`, MCP servers and
    /// settings never reach it; log in there once (`CODEX_HOME=<dir> codex login
    /// --device-auth`) or copy an `auth.json` in. It must stay writable: Codex refreshes the
    /// login's tokens in it. None = the router's own `~/.codex`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_home: Option<String>,
    /// Who may use the routes: `admins` (default), `users`, `anonymous` or `keys:<names>`. It
    /// is one person's ChatGPT subscription, so it is not opened to others unless the operator
    /// says so.
    pub access: String,
    /// Used when the caller sends no system message (it replaces Codex's own instructions).
    pub default_system_prompt: String,
    /// Route name -> Codex model id (`gpt-...`), or `default` for Codex's own default.
    pub routes: IndexMap<String, String>,
    /// Reported as max_input_tokens in /v1/models.
    pub context_tokens: i64,
    /// Reported as max_output_tokens in /v1/models.
    pub max_output_tokens: i64,
    /// Codex features turned off; default [`DISABLED_FEATURES`].
    pub disable_features: Vec<String>,
    /// More Codex config for each thread (dotted keys, as `-c key=value` takes them).
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub config: Map<String, Value>,
    /// A sign-in started from the admin pages (`codex login --device-auth`) is stopped after
    /// this long (Codex's device codes last 15 minutes).
    pub login_timeout_seconds: u64,
}

impl CodexConfig {
    /// The engine's directory; the CLI runs in its empty `work/`.
    pub fn base_dir(&self) -> std::path::PathBuf {
        self.work_dir
            .as_deref()
            .filter(|d| !d.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("abhoth-codex"))
    }

    /// `codexHome`, if set (none = the router's own `~/.codex`).
    pub fn home(&self) -> Option<String> {
        self.codex_home
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(str::to_string)
    }
}

impl Default for CodexConfig {
    fn default() -> Self {
        let mut routes = IndexMap::new();
        routes.insert("codex-gpt".into(), DEFAULT_MODEL.into());
        Self {
            enabled: false,
            card: "codex".into(),
            command: "codex".into(),
            extra_args: Vec::new(),
            max_sessions: 32,
            queue_seconds: 300,
            timeout_seconds: 900,
            rate_limit_wait_seconds: 30,
            work_dir: None,
            codex_home: None,
            access: "admins".into(),
            default_system_prompt: "You are a helpful assistant.".into(),
            routes,
            context_tokens: 272_000,
            max_output_tokens: 128_000,
            disable_features: DISABLED_FEATURES.iter().map(|s| s.to_string()).collect(),
            config: Map::new(),
            login_timeout_seconds: 900,
        }
    }
}

/// Add the virtual card and its deployments to a config (idempotent). Called on every
/// snapshot build, before validation.
pub fn expand(c: &mut RouterConfig) -> Result<(), String> {
    if !c.codex.enabled {
        return Ok(());
    }
    if !cfg!(feature = "codex-engine") {
        return Err("codex.enabled: this router was built without the codex-engine feature".into());
    }
    let cc = c.codex.clone();
    let card = cc.card.trim().to_string();
    if card.is_empty() {
        return Err("codex.card is empty".into());
    }
    if cc.command.trim().is_empty() {
        return Err("codex.command is empty".into());
    }
    if cc.max_sessions == 0 {
        return Err("codex.maxSessions must be at least 1".into());
    }
    if !valid_access(&cc.access) {
        return Err(format!(
            "codex.access must be admins, users, anonymous or keys:<names>: {}",
            cc.access
        ));
    }
    if c.claude.enabled && c.claude.card.trim() == card {
        return Err(format!(
            "codex.card `{card}` is the Claude engine's card; pick another id"
        ));
    }
    if let Some(u) = c.upstreams.get(&card)
        && u.url != VIRTUAL_URL
    {
        return Err(format!(
            "codex.card `{card}` is already an upstream; pick another id"
        ));
    }
    c.upstreams.insert(
        card.clone(),
        Upstream {
            url: VIRTUAL_URL.into(),
            engine: ENGINE.into(),
            served_id: String::new(),
            lanes: cc.max_sessions,
            key_file: None,
            online: true,
            catalog_model: None,
            held: false,
            cloud: false,
            key_env: None,
        },
    );
    for (name, model) in &cc.routes {
        if model.trim().is_empty() {
            return Err(format!(
                "codex.routes.{name}: empty model (`{DEFAULT_MODEL}` for Codex's own)"
            ));
        }
        if let Some(d) = c
            .deployments
            .iter_mut()
            .find(|d| &d.name == name && d.cards == [card.clone()])
        {
            d.served_id = model.clone();
            continue;
        }
        let mut mi = Map::new();
        mi.insert("engine".into(), json!(ENGINE));
        mi.insert("max_input_tokens".into(), json!(cc.context_tokens));
        mi.insert("max_output_tokens".into(), json!(cc.max_output_tokens));
        mi.insert("access".into(), json!(cc.access));
        c.deployments.push(Deployment {
            name: name.clone(),
            cards: vec![card.clone()],
            served_id: model.clone(),
            model_info: mi,
            ..Deployment::default()
        });
    }
    // never switched by on-demand
    if !c.on_demand.exclude_cards.contains(&card) {
        c.on_demand.exclude_cards.push(card);
    }
    Ok(())
}

/// Is this card the Codex engine's?
pub fn is_codex_card(snap: &Snapshot, card: &str) -> bool {
    snap.config.codex.enabled
        && snap
            .config
            .upstreams
            .get(card)
            .is_some_and(|u| u.url == VIRTUAL_URL)
}

/// May this caller use the Codex routes (`codex.access`)? As for Claude
/// ([`crate::claude::allowed`]).
pub async fn allowed(
    st: &AppState,
    snap: &Snapshot,
    headers: &HeaderMap,
    peer: Option<IpAddr>,
) -> bool {
    crate::claude::allowed_for(st, snap, &snap.config.codex.access, headers, peer).await
}

/// Run one chat on the virtual card. `body` is the rewritten request (`model` = the Codex
/// model).
#[cfg(feature = "codex-engine")]
pub async fn send(
    st: &std::sync::Arc<AppState>,
    snap: &Snapshot,
    card: &str,
    body: &Map<String, Value>,
) -> Outcome {
    engine::send(st, snap, card, body).await
}

#[cfg(not(feature = "codex-engine"))]
pub async fn send(
    _st: &std::sync::Arc<AppState>,
    _snap: &Snapshot,
    _card: &str,
    _body: &Map<String, Value>,
) -> Outcome {
    crate::claude::failed("built without the codex-engine feature", None)
}

/// Prometheus lines for the engine (none without the feature or with it off).
pub fn metrics_text(st: &AppState) -> String {
    #[cfg(feature = "codex-engine")]
    {
        if st.snapshot().config.codex.enabled {
            return st.ext.codex.metrics_text("codex");
        }
    }
    let _ = st;
    String::new()
}

#[cfg(test)]
mod tests;
