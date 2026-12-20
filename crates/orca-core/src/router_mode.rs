//! Router mode (D149, `docs/design/ROUTER-MODE.md`): the client's side of talking to an
//! `abhoth router` rather than to an OpenAI-compatible server it configures itself.
//!
//! - **Identify** ([`identify`]): `GET /.well-known/abhoth-router` on any URL tells whether it is
//!   a router (name, version, capabilities, whether a key is needed). Unauthenticated, read-only,
//!   sent with `x-abhoth-no-switch: 1`; nothing else is probed (a LiteLLM `/health` would send a
//!   real request to every model).
//! - **Model metadata** ([`fetch_models`]): `GET /v1/abhoth/models` gives each model the caller
//!   may use with its context window, vision, tool calling, reasoning levels and sampling
//!   defaults, so router mode needs no model settings here.
//! - **Overrides** ([`overrides`]): what router mode puts over config.json for a session, as a
//!   profile does (never written to the file): the router's metadata for the chosen model, and
//!   the settings the router owns (backups, slots, inference profiles) turned off.
//!
//! - **Key requests** ([`start_key_request`], [`poll_key_request`]): a client without a key
//!   asks the router for one (`POST /v1/abhoth/key-requests`), shows the short code it gets, and
//!   polls until an admin approves (the new `abk_` key comes back once) or denies it.
//!
//! LAN discovery (mDNS, [`MDNS_SERVICE_TYPE`]) lives in the router (advertising) and the web
//! server (browsing); the names they share are here.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::config::OrcaConfig;

/// The identification document's path (RFC 8615 well-known URI).
pub const WELL_KNOWN_PATH: &str = "/.well-known/abhoth-router";
/// The per-model metadata path.
pub const MODELS_PATH: &str = "/v1/abhoth/models";
/// What loading a model would do, before asking for it (`GET ?model=X`; routers from 0.16.93).
pub const PLAN_PATH: &str = "/v1/abhoth/plan";
/// The media engines a client may prefer per kind (`GET`; the router's `media/choices.rs`).
pub const ENGINES_PATH: &str = "/v1/abhoth/engines";
/// Asking for a key (unauthenticated; an admin approves it): `POST` [`KeyRequestStart`].
pub const KEY_REQUESTS_PATH: &str = "/v1/abhoth/key-requests";
/// Polling a key request: `POST` [`KeyRequestPoll`] (a POST, so the poll token is never in a URL).
pub const KEY_REQUESTS_POLL_PATH: &str = "/v1/abhoth/key-requests/poll";
/// `service` in the identification document.
pub const SERVICE: &str = "abhoth-router";
/// The identification document's version.
pub const API_VERSION: u32 = 1;
/// The DNS-SD service type routers advertise on the LAN.
pub const MDNS_SERVICE_TYPE: &str = "_abhoth-router._tcp.local.";
/// Every request the client makes for discovery or metadata carries this, so it can never start
/// an on-demand layout switch (D-RC7), whatever the router's policy.
pub const NO_SWITCH_HEADER: &str = "x-abhoth-no-switch";
/// Each identification or metadata request may take this long.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(4);
/// How long fetched model metadata is reused.
pub const MODELS_TTL: Duration = Duration::from_secs(30);

/// `GET /.well-known/abhoth-router`: what a router says about itself. No secrets.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RouterInfo {
    /// Always [`SERVICE`].
    pub service: String,
    /// [`API_VERSION`].
    pub api: u32,
    /// A display name ("Lab router").
    pub name: String,
    /// The router's Abhoth version.
    pub version: String,
    /// What it offers: `chat`, `models`, `model-meta`, `user-view`, `claude`, `mdns`, ...
    pub capabilities: Vec<String>,
    pub auth: RouterAuth,
    pub paths: RouterPaths,
}

/// How a caller like this one gets in.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RouterAuth {
    /// A key is needed for a caller from where this request came from.
    pub required: bool,
    /// Abhoth API keys (`abk_...`, made in the web UI's Account settings) are accepted.
    pub keys: bool,
    /// The prefix of those keys.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_prefix: Option<String>,
    /// Where to make a key (the web UI that issues them), when the router knows a public one;
    /// also where admins approve key requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_url: Option<String>,
    /// A client may ask for a key here ([`KEY_REQUESTS_PATH`]); an admin approves it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub key_requests: bool,
}

/// Where things are, relative to the router's root.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RouterPaths {
    /// The OpenAI-compatible base (what `lmStudio.baseUrl` should be, under the root).
    pub openai: String,
    pub models: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    /// [`KEY_REQUESTS_PATH`], when the router takes key requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_requests: Option<String>,
}

impl Default for RouterPaths {
    fn default() -> Self {
        Self {
            openai: "/v1".into(),
            models: MODELS_PATH.into(),
            view: None,
            key_requests: None,
        }
    }
}

/// One model as `GET /v1/abhoth/models` describes it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RouterModel {
    /// The name requests send as `model`.
    pub id: String,
    /// Prompt window in tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<i64>,
    /// Takes images; `None` = the router does not know.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vision: Option<bool>,
    /// Native (OpenAI) tool calling; `None` = the router does not know.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<bool>,
    /// Thinks before answering (has reasoning levels).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<bool>,
    /// The `reasoning_effort` values it takes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub effort_levels: Vec<String>,
    /// The engine behind it (`ninfer`, `strata`, `claude-cli`, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    /// `local` (a GPU card), `cloud` (Claude and other providers) or `relay`.
    pub kind: String,
    /// `live`, `cold` or `switching` (routers with the control plane on).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// What a request does while it is cold: `reject`, `fallback` or `on_demand`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cold: Option<String>,
    /// The cards that serve it now (`["A"]`), for a live local model. Card ids only, which the
    /// router's `model_busy` refusal already tells any caller; empty when not known.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub serving: Vec<String>,
    /// Sampling defaults the router applies when a request leaves them out (`temperature`,
    /// `top_p`, `top_k`, `min_p`, `presence_penalty`, `repetition_penalty`).
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub sampling: Map<String, Value>,
    /// Other names requests may use for this same model (an engine's served id the router
    /// also takes, `inkling-2-mini` for `inkling2-mini`), not listed as models of their own.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// The catalog's display name ("Qwen4 35B-A3B"); `None`: only the id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Whether a request from this caller would be served now: live, cloud, or a cold model
    /// the router loads on request (it may still queue). `None`: the router does not say
    /// (routers before 0.16.89, or no control plane).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_load: Option<bool>,
    /// Why not, in plain words, when `can_load` is false ("No card can run it now: card A is
    /// offline.").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why_not: Option<String>,
    /// For a cold model the router would load: the card it would take now (the router picks
    /// it when the request comes, so this is a preview, not a promise).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loads_on: Option<String>,
    /// The model on that card that loading this one would unload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
    /// How long loading it should take, learned from past loads (routers from 0.16.93). A
    /// guess, never a promise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_estimate: Option<LoadEstimate>,
}

/// A load's or switch's time as the router estimates it (routers from 0.16.93).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LoadEstimate {
    /// The typical time, seconds.
    pub seconds: u64,
    pub low: u64,
    pub high: u64,
    /// Past loads it is learned from; 0 when it is the config's guess.
    pub samples: u32,
    /// `history`, `similar` (another card), `engine` (other models of the engine) or `config`.
    pub source: String,
    /// The switch goes card by card (longer in all, but some card keeps serving).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub staggered: bool,
}

/// One card (a GPU or a server's CPU), as the chat's card strip shows it: what runs there and
/// how it is doing. Never a URL, a key, a GPU UUID or who took it offline.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RouterCard {
    /// The card's letter (`A`), or the CPU card's id.
    pub id: String,
    /// The engine id that runs a model there (`ninfer-merged`), not its kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    /// The catalog model it runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// It answers requests now.
    pub online: bool,
    /// The server's display name ("DeepThought").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// What the card is ("V100-SXM3 32GB", "EPYC 96 cores").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// `gpu` or `cpu`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub device: String,
    /// VRAM (a GPU) or the RAM budget (a CPU card), GiB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_gib: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_title: Option<String>,
    /// `serving`, `busy` (replies running: `busy`), `switching`, `offline`, `service` (only
    /// always-on services run there) or `off` (nothing runs). Empty: not known.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub state: String,
    /// Replies running on it now.
    #[serde(skip_serializing_if = "is_zero")]
    pub busy: u32,
    /// Concurrent lanes of the model it serves.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lanes: Option<u32>,
    /// Context window of the model it serves, in tokens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<i64>,
    /// Another card's server spans this one (tensor parallel): that card's letter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_by: Option<String>,
    /// Always-on services on it (ComfyUI, Kokoro), by display name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<String>,
    /// What those services do (`image`, `video`, `tts`, `stt`, `music`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub service_kinds: Vec<String>,
    /// Only for callers that may read the control state: the admin's note (why it is
    /// offline, and who took it offline).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// `GET /v1/abhoth/models`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RouterModels {
    /// Who the router took the caller for (`anonymous-lan`, `user:name#3`): never a key.
    pub principal: String,
    pub models: Vec<RouterModel>,
    /// A Claude model is among them (this key may use Claude).
    pub claude: bool,
    /// The cards and what runs on each, for every caller that may list models (routers
    /// before 0.16.89: only for callers that may read the control state).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cards: Vec<RouterCard>,
    /// The router's config revision.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub rev: String,
    /// The active layout (routers from 0.17.3, with the control plane on).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    /// The model aliases as they resolve now (`big` -> `swift-qwen4-35b-a3b`; LAYOUTS-V2.md
    /// 4.1, 9.1): the active layout's own, else the router-wide default. What agents' and
    /// tools' alias model names mean now.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub layout_aliases: std::collections::BTreeMap<String, String>,
    /// Where each alias comes from: `layout` (the active layout's), `default` (the router-wide
    /// `[model_aliases]`), `fallback` (`lead` on `big`) or `auto` (set to `auto` or nowhere:
    /// what is loaded now; with nothing loaded the alias is here and not in `layout_aliases`);
    /// routers from 0.17.5 (`auto` from 0.17.7).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub alias_sources: std::collections::BTreeMap<String, String>,
    /// The chat model `auto` names now (an agent's `model: auto`); routers from 0.17.7, None
    /// when no chat model is loaded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_chat: Option<String>,
}

/// What an alias-like name means now ([`RouterModels::alias_now`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AliasNow {
    /// The model it names.
    Model(String),
    /// An alias (or `auto`) that names nothing now: nothing of its kind is loaded, or an older
    /// router doesn't resolve it. Chat: use the default model; media: send no model.
    Unresolved,
    /// Not an alias: the name as given.
    NotAlias,
}

/// The aliases the starter team uses (LAYOUTS-V2.md 9.1): an alias even when the router doesn't
/// say so (an older router passes one set nowhere on as a name).
pub const TEAM_ALIASES: [&str; 6] = ["lead", "big", "fast", "image", "music", "video"];

/// "auto": whatever of its kind is loaded now (an alias value, or an agent's model).
pub const AUTO: &str = "auto";

impl RouterModels {
    pub fn find(&self, id: &str) -> Option<&RouterModel> {
        self.models.iter().find(|m| m.id.eq_ignore_ascii_case(id))
    }

    /// What `name` means under the active layout: its alias target, else `None`.
    pub fn alias_target(&self, name: &str) -> Option<&str> {
        alias_in(&self.layout_aliases, name)
    }

    /// [`Self::alias_target`] with where it comes from: `layout`, `default` or `fallback`
    /// (`lead` set nowhere: `big`'s model; LAYOUTS-V2.md 9.1); `None` for a router before
    /// 0.17.5, which sends no sources.
    pub fn alias_with_source(&self, name: &str) -> Option<(String, Option<String>)> {
        let name = name.trim();
        if let Some((a, t)) = self
            .layout_aliases
            .iter()
            .find(|(a, _)| a.eq_ignore_ascii_case(name))
        {
            return Some((t.clone(), self.alias_sources.get(a).cloned()));
        }
        // an older router: `lead` falls back to `big` here
        if name.eq_ignore_ascii_case(LEAD_ALIAS) {
            return self
                .alias_target(LEAD_FALLBACK)
                .map(|t| (t.to_string(), Some("fallback".to_string())));
        }
        None
    }
}

impl RouterModels {
    /// What `name` means now (LAYOUTS-V2.md 9.1): an alias's model (with `lead` on `big`), the
    /// router's `auto` chat model for `auto`; [`AliasNow::Unresolved`] for an alias the router
    /// marks `auto` with nothing loaded, a team alias it doesn't resolve, or `auto` with nothing
    /// loaded; else [`AliasNow::NotAlias`].
    pub fn alias_now(&self, name: &str) -> AliasNow {
        let name = name.trim();
        if name.eq_ignore_ascii_case(AUTO) {
            return match &self.auto_chat {
                Some(m) => AliasNow::Model(m.clone()),
                // a router before 0.17.7 picks for `auto` itself
                None if self.alias_sources.is_empty() => AliasNow::NotAlias,
                None => AliasNow::Unresolved,
            };
        }
        if let Some(t) = self.alias_target(name) {
            return AliasNow::Model(t.to_string());
        }
        let marked = self
            .alias_sources
            .iter()
            .any(|(a, s)| a.eq_ignore_ascii_case(name) && s == "auto");
        if marked || TEAM_ALIASES.iter().any(|a| a.eq_ignore_ascii_case(name)) {
            AliasNow::Unresolved
        } else {
            AliasNow::NotAlias
        }
    }
}

/// The Lead's model alias, and the alias it falls back to when neither the layout nor the
/// router-wide defaults set it (LAYOUTS-V2.md 9.1).
pub const LEAD_ALIAS: &str = "lead";
pub const LEAD_FALLBACK: &str = "big";

/// `name`'s target in `aliases` (any case); `lead` set nowhere: `big`'s.
fn alias_in<'a>(
    aliases: &'a std::collections::BTreeMap<String, String>,
    name: &str,
) -> Option<&'a str> {
    let name = name.trim();
    let find = |n: &str| {
        aliases
            .iter()
            .find(|(a, _)| a.eq_ignore_ascii_case(n))
            .map(|(_, t)| t.as_str())
    };
    find(name).or_else(|| {
        name.eq_ignore_ascii_case(LEAD_ALIAS)
            .then(|| find(LEAD_FALLBACK))
            .flatten()
    })
}

/// The active layout's aliases from the last model list fetched for this router and key, at
/// any age (never asks the router: for code that can't wait). Empty: none known.
pub fn cached_layout_aliases(
    base_url: &str,
    api_key: &str,
) -> std::collections::BTreeMap<String, String> {
    let key = (
        root_of(base_url),
        crate::router_link::key_digest(api_key.trim()),
    );
    CACHE
        .lock()
        .unwrap()
        .get(&key)
        .map(|(_, m)| m.layout_aliases.clone())
        .unwrap_or_default()
}

/// What `name` means now from the cached model list of the router `lm` talks to (any age;
/// never asks the router). Not router mode: [`AliasNow::NotAlias`]. No list yet: a team alias
/// or `auto` is unresolved, anything else as given.
pub fn alias_now_cached(lm: &crate::config::LmStudioConfig, name: &str) -> AliasNow {
    if !lm.is_router() {
        return AliasNow::NotAlias;
    }
    let key = (
        root_of(&lm.base_url),
        crate::router_link::key_digest(lm.resolve_api_key().trim()),
    );
    let models = CACHE
        .lock()
        .unwrap()
        .get(&key)
        .map(|(_, m)| m.clone())
        .unwrap_or_default();
    models.alias_now(name)
}

/// `name` with a layout alias resolved (`big` -> the model the active layout maps it to, `auto`
/// or an alias set to it -> the chat model loaded now), from the cached model list of the
/// router `lm` talks to. An alias that names nothing now (no chat model loaded): the default
/// model. As given when it is no alias or this is not router mode.
pub fn resolve_alias_cached(lm: &crate::config::LmStudioConfig, name: &str) -> String {
    match alias_now_cached(lm, name) {
        AliasNow::Model(m) => m,
        AliasNow::NotAlias => name.to_string(),
        AliasNow::Unresolved => match lm.primary_model() {
            Some(d) => {
                tracing::info!(
                    "model alias '{name}': nothing is loaded for it now; using the default model {d}"
                );
                d.to_string()
            }
            None => name.to_string(),
        },
    }
}

/// The model Team mode moves a session to (LAYOUTS-V2.md 9.1): the Lead's model with its alias
/// resolved, and where that comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeadModel {
    pub model: String,
    /// `layout`, `default`, `fallback` or `auto` when the Lead's model is an alias; None
    /// otherwise.
    pub source: Option<String>,
    /// The active layout, for `(from layout X)`.
    pub layout: Option<String>,
}

impl LeadModel {
    /// What the Lead's model name `name` means with the router's `models`: an alias resolved
    /// (with its source), else the name itself. None for an alias-like `lead` nothing resolves.
    pub fn of(models: &RouterModels, name: &str) -> Option<LeadModel> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        match models.alias_with_source(name) {
            Some((model, source)) => Some(LeadModel {
                model,
                source,
                layout: models.layout.clone(),
            }),
            // `auto`: the chat model loaded now
            None if name.eq_ignore_ascii_case(AUTO) => match models.alias_now(name) {
                AliasNow::Model(model) => Some(LeadModel {
                    model,
                    source: Some("auto".into()),
                    layout: models.layout.clone(),
                }),
                _ => None,
            },
            // an alias that names nothing now (`lead` set nowhere and nothing loaded)
            None if name.eq_ignore_ascii_case(LEAD_ALIAS)
                || models.alias_now(name) == AliasNow::Unresolved =>
            {
                None
            }
            None => Some(LeadModel {
                model: name.to_string(),
                source: None,
                layout: None,
            }),
        }
    }

    /// "Team mode: Lead runs on claude-opus (default)".
    pub fn notice(&self) -> String {
        let why = match (self.source.as_deref(), self.layout.as_deref()) {
            (Some("layout"), Some(l)) => format!(" (from layout {l})"),
            (Some("default"), _) => " (default)".to_string(),
            (Some("fallback"), _) => format!(" (fallback: {LEAD_FALLBACK})"),
            (Some("auto"), _) => " (auto: loaded now)".to_string(),
            _ => String::new(),
        };
        format!("Team mode: Lead runs on {}{why}", self.model)
    }
}

/// The model Team mode moves a session in `config` to: the Lead's model (`lead_name`, its
/// definition's, usually the `lead` alias) resolved against the router's aliases. None outside
/// router mode, when the router can't be asked, or when nothing resolves it.
pub async fn team_lead_model(
    config: &crate::config::OrcaConfig,
    lead_name: &str,
) -> Option<LeadModel> {
    let lm = &config.lm_studio;
    if config.demo_mode || !lm.is_router() {
        return None;
    }
    let models = models_cached(&lm.base_url, &lm.resolve_api_key(), &probe_client())
        .await
        .ok()?;
    LeadModel::of(&models, lead_name)
}

/// The root of a base URL: `http://h:8010/v1/` -> `http://h:8010`. A URL without a scheme gets
/// `http://`.
pub fn root_of(url: &str) -> String {
    let mut u = url.trim().trim_end_matches('/').to_string();
    if !u.contains("://") {
        u = format!("http://{u}");
    }
    if u.len() >= 3 && u[u.len() - 3..].eq_ignore_ascii_case("/v1") {
        u.truncate(u.len() - 3);
    }
    u.trim_end_matches('/').to_string()
}

/// The OpenAI-compatible base URL of a router at `url` (its root plus `paths.openai`).
pub fn base_url_of(url: &str, info: Option<&RouterInfo>) -> String {
    let path = info
        .map(|i| i.paths.openai.as_str())
        .filter(|p| p.starts_with('/'))
        .unwrap_or("/v1");
    format!("{}{}", root_of(url), path)
}

/// A client for probes: short timeout, no redirects (a probe never follows one elsewhere).
pub fn probe_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(PROBE_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("reqwest client builds with static settings")
}

/// Whether the server at `url` (any form: root, `/v1`, with or without a slash) is an Abhoth
/// router. `Ok(None)`: it answered and is not one. `Err`: it did not answer.
pub async fn identify(url: &str, http: &reqwest::Client) -> Result<Option<RouterInfo>, String> {
    let root = root_of(url);
    let response = http
        .get(format!("{root}{WELL_KNOWN_PATH}"))
        .header(NO_SWITCH_HEADER, "1")
        .header("accept", "application/json")
        .send()
        .await
        .map_err(|e| short_error(&e))?;
    if !response.status().is_success() {
        return Ok(None);
    }
    let text = response.text().await.map_err(|e| short_error(&e))?;
    Ok(parse_info(&text))
}

/// The identification document, when `text` is one.
pub fn parse_info(text: &str) -> Option<RouterInfo> {
    let info: RouterInfo = serde_json::from_str(text).ok()?;
    (info.service == SERVICE).then_some(info)
}

fn short_error(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timed out".into()
    } else if e.is_connect() {
        "could not connect".into()
    } else {
        // reqwest's text can carry the URL; it never carries a header (the key).
        e.to_string()
    }
}

/// `GET /v1/abhoth/models` of the router at `base_url`, as `api_key` (blank: none).
pub async fn fetch_models(
    base_url: &str,
    api_key: &str,
    http: &reqwest::Client,
) -> Result<RouterModels, String> {
    let root = root_of(base_url);
    let mut req = http
        .get(format!("{root}{MODELS_PATH}"))
        .header(NO_SWITCH_HEADER, "1")
        .header("accept", "application/json");
    if is_router_key(api_key) {
        req = req.bearer_auth(api_key.trim());
    }
    let response = req.send().await.map_err(|e| short_error(&e))?;
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(format!(
            "the router refused the API key ({})",
            status.as_u16()
        ));
    }
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err("this router has no model metadata (older than D149)".into());
    }
    if !status.is_success() {
        return Err(format!("the router answered {}", status.as_u16()));
    }
    let text = response.text().await.map_err(|e| short_error(&e))?;
    serde_json::from_str(&text).map_err(|e| format!("unreadable model metadata: {e}"))
}

/// `GET /v1/abhoth/engines` of the router at `base_url` (the media engines a user may prefer,
/// per kind; see [`crate::engine_prefs`]), as `api_key` (blank: none). Never switches a layout.
pub async fn fetch_engines(
    base_url: &str,
    api_key: &str,
    http: &reqwest::Client,
) -> Result<serde_json::Value, String> {
    let root = root_of(base_url);
    let mut req = http
        .get(format!("{root}{ENGINES_PATH}"))
        .header(NO_SWITCH_HEADER, "1")
        .header("accept", "application/json");
    if is_router_key(api_key) {
        req = req.bearer_auth(api_key.trim());
    }
    let response = req.send().await.map_err(|e| short_error(&e))?;
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(format!(
            "the router refused the API key ({})",
            status.as_u16()
        ));
    }
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err("this router has no engine list (it is older than engine choices)".into());
    }
    if !status.is_success() {
        return Err(format!("the router answered {}", status.as_u16()));
    }
    let text = response.text().await.map_err(|e| short_error(&e))?;
    serde_json::from_str(&text).map_err(|e| format!("unreadable engine list: {e}"))
}

/// `s` for a URL query value (RFC 3986 unreserved characters kept, the rest `%XX`).
pub fn query_escape(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `GET /v1/abhoth/plan?model=X` of the router at `base_url` (what loading `model` would do:
/// the card, what unloads, replies running there, the estimate), as `api_key` (blank: none).
/// Read-only: never loads or switches anything.
pub async fn fetch_plan(
    base_url: &str,
    api_key: &str,
    model: &str,
    http: &reqwest::Client,
) -> Result<(u16, serde_json::Value), String> {
    let root = root_of(base_url);
    let mut req = http
        .get(format!("{root}{PLAN_PATH}?model={}", query_escape(model)))
        .header(NO_SWITCH_HEADER, "1")
        .header("accept", "application/json");
    if is_router_key(api_key) {
        req = req.bearer_auth(api_key.trim());
    }
    let response = req.send().await.map_err(|e| short_error(&e))?;
    let status = response.status().as_u16();
    if status == 404
        && !response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|c| c.contains("json"))
    {
        return Err("this router has no switch preview (it is older than 0.16.93)".into());
    }
    let text = response.text().await.map_err(|e| short_error(&e))?;
    let v = serde_json::from_str(&text)
        .map_err(|_| format!("the router answered {status} without a plan"))?;
    Ok((status, v))
}

/// LM Studio's default key (`lm-studio`): a placeholder, never sent to a router.
pub fn is_placeholder_key(key: &str) -> bool {
    key.trim().eq_ignore_ascii_case("lm-studio")
}

/// Whether `key` is one a router takes (an Abhoth key, `abk_…`). Any other key (LM Studio's
/// placeholder, a gateway's `sk-…`) is never sent to a router: it would refuse it with 401 where
/// no key at all gets the LAN's anonymous access.
pub fn is_router_key(key: &str) -> bool {
    let k = key.trim();
    k.starts_with(crate::router_link::API_KEY_PREFIX)
        && k.len() > crate::router_link::API_KEY_PREFIX.len()
        && !k.chars().any(char::is_whitespace)
}

/// What kind of key `key` (the resolved API key) is, for the connection panel (never the key):
/// `none`, `placeholder` (LM Studio's, not sent), `abhoth` (`abk_…`) or `other`.
pub fn key_kind(key: &str) -> &'static str {
    let k = key.trim();
    if k.is_empty() {
        "none"
    } else if is_placeholder_key(k) {
        "placeholder"
    } else if k.starts_with(crate::router_link::API_KEY_PREFIX) {
        "abhoth"
    } else {
        "other"
    }
}

/// How long a key request waits for an admin.
pub const KEY_REQUEST_TTL_SECS: u64 = 15 * 60;

/// `POST /v1/abhoth/key-requests`: who is asking ("Abhoth desktop on Laptop").
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KeyRequestStart {
    pub client: String,
}

/// The router's answer to a key request: show `code` to the user (an admin approves the request
/// that carries it) and poll with `id` and `poll` (a secret: only this client can collect the
/// key) every `interval` seconds until `expires_in` runs out.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KeyRequestTicket {
    pub id: String,
    /// "ABCD-2345": what the admin sees beside the request.
    pub code: String,
    pub poll: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// `POST /v1/abhoth/key-requests/poll`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KeyRequestPoll {
    pub id: String,
    pub poll: String,
}

/// Where a key request is: `pending`, `approved` (with `key`, given once: the request is gone
/// after this answer), `denied` or `expired` (also: unknown, or already collected).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KeyRequestStatus {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The key's name (what the admin called it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The admin let this key use Claude.
    #[serde(default)]
    pub claude: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<u64>,
}

impl std::fmt::Display for KeyRequestStatus {
    /// Never the key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.status)
    }
}

async fn error_text(response: reqwest::Response) -> String {
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    let why = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| e.get("message").or(Some(e)))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    if why.is_empty() {
        format!("the router answered {status}")
    } else {
        format!("the router answered {status}: {why}")
    }
}

/// Ask the router at `base_url` for a key, as `client` (a name the admin sees). Sent with
/// `x-abhoth-no-switch: 1`, no key, no redirects.
pub async fn start_key_request(
    base_url: &str,
    client: &str,
    http: &reqwest::Client,
) -> Result<KeyRequestTicket, String> {
    let response = http
        .post(format!("{}{KEY_REQUESTS_PATH}", root_of(base_url)))
        .header(NO_SWITCH_HEADER, "1")
        .json(&KeyRequestStart {
            client: client.to_string(),
        })
        .send()
        .await
        .map_err(|e| short_error(&e))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Err("this router does not take key requests (ask its admin for a key)".into());
    }
    if !response.status().is_success() {
        return Err(error_text(response).await);
    }
    response
        .json()
        .await
        .map_err(|e| format!("unreadable answer: {e}"))
}

/// Where the key request `ticket` is (see [`KeyRequestStatus`]).
pub async fn poll_key_request(
    base_url: &str,
    id: &str,
    poll: &str,
    http: &reqwest::Client,
) -> Result<KeyRequestStatus, String> {
    let response = http
        .post(format!("{}{KEY_REQUESTS_POLL_PATH}", root_of(base_url)))
        .header(NO_SWITCH_HEADER, "1")
        .json(&KeyRequestPoll {
            id: id.to_string(),
            poll: poll.to_string(),
        })
        .send()
        .await
        .map_err(|e| short_error(&e))?;
    if !response.status().is_success() {
        return Err(error_text(response).await);
    }
    response
        .json()
        .await
        .map_err(|e| format!("unreadable answer: {e}"))
}

type CacheKey = (String, String);
static CACHE: LazyLock<Mutex<HashMap<CacheKey, (Instant, RouterModels)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// [`fetch_models`], reused for [`MODELS_TTL`] per router and key.
pub async fn models_cached(
    base_url: &str,
    api_key: &str,
    http: &reqwest::Client,
) -> Result<RouterModels, String> {
    let key = (
        root_of(base_url),
        crate::router_link::key_digest(api_key.trim()),
    );
    if let Some((at, m)) = CACHE.lock().unwrap().get(&key)
        && at.elapsed() < MODELS_TTL
    {
        return Ok(m.clone());
    }
    let m = fetch_models(base_url, api_key, http).await?;
    CACHE
        .lock()
        .unwrap()
        .insert(key, (Instant::now(), m.clone()));
    Ok(m)
}

/// Forget cached metadata (the settings changed).
pub fn clear_cache() {
    CACHE.lock().unwrap().clear();
}

/// What router mode puts over config.json: dotted config paths and values (applied like a
/// profile's, never saved), and notices for the user. `models`: the router's metadata, or
/// `None` when it could not be fetched (only the settings the router owns are turned off).
pub fn overrides(
    config: &OrcaConfig,
    models: Option<&RouterModels>,
) -> (Vec<(String, Value)>, Vec<String>) {
    let mut out: Vec<(String, Value)> = Vec::new();
    let mut notices = Vec::new();
    let lm = &config.lm_studio;
    // The router speaks the OpenAI API (it adapts to Anthropic itself).
    if lm.provider.is_some() {
        out.push(("lmStudio.provider".into(), Value::Null));
    }
    // Only an Abhoth key goes to a router: LM Studio's placeholder or another server's key
    // would be refused (401), where no key gets the LAN's anonymous access.
    let key = lm.resolve_api_key();
    if !is_router_key(&key) {
        // (an env var's other key may hide an Abhoth key in apiKey: that one is then used)
        if !lm.api_key.is_empty() && !is_router_key(&lm.api_key) {
            out.push(("lmStudio.apiKey".into(), json!("")));
        }
        if lm.api_key_env.is_some() {
            out.push(("lmStudio.apiKeyEnv".into(), Value::Null));
        }
        if key_kind(&key) == "other" && !is_router_key(&lm.api_key) {
            notices.push(
                "The API key is not an Abhoth key (abk_...), so it is not sent to the router; add one in Settings > Models > Connection.".into(),
            );
        }
        for (name, p) in &config.providers {
            if !name.contains('.')
                && root_of(&p.base_url) == root_of(&lm.base_url)
                && p.api_key
                    .as_deref()
                    .is_some_and(|k| !k.is_empty() && !is_router_key(k))
            {
                out.push((format!("providers.{name}.apiKey"), json!("")));
            }
        }
    }
    // Backups and pair mode: the router's routes fail over; one model is asked.
    if lm.backup_min_response_length != 0 {
        out.push(("lmStudio.backupMinResponseLength".into(), json!(0)));
    }
    if lm.backup_on_refusal {
        out.push(("lmStudio.backupOnRefusal".into(), json!(false)));
    }
    if lm.pair_model_programming {
        out.push(("lmStudio.pairModelProgramming".into(), json!(false)));
    }
    // The window comes from the router, not from probing LM Studio / Ollama paths.
    if config.context.auto_detect_context_window {
        out.push(("context.autoDetectContextWindow".into(), json!(false)));
    }
    // pig-slots and the inference profiles (layout switching) are the router's.
    if config.slots.as_ref().is_some_and(|s| s.enabled) {
        out.push(("slots.enabled".into(), json!(false)));
    }
    if config.profiles.active.is_some() {
        out.push(("profiles.active".into(), Value::Null));
    }
    let Some(models) = models else {
        return (out, notices);
    };
    let chosen = lm.primary_model().filter(|m| !m.trim().is_empty());
    let meta = match chosen {
        Some(m) => {
            let found = models.find(m);
            if found.is_none() {
                notices.push(format!(
                    "The router does not offer model '{m}' to this key; requests may be refused. Pick one in Settings > Models."
                ));
            }
            found
        }
        None => {
            // No model chosen yet: the router's first live one, else its first.
            let pick = models
                .models
                .iter()
                .find(|m| m.status.as_deref() == Some("live"))
                .or_else(|| models.models.first());
            if let Some(p) = pick {
                notices.push(format!(
                    "No model is chosen: using the router's '{}' (choose one in Settings > Models).",
                    p.id
                ));
            }
            pick
        }
    };
    // One model: the router's routes do the failing over.
    let model_list: Vec<String> = match (chosen, meta) {
        (_, Some(found)) => vec![found.id.clone()],
        (Some(m), None) => vec![m.to_string()],
        (None, None) => Vec::new(),
    };
    if model_list != lm.models {
        out.push(("lmStudio.models".into(), json!(model_list)));
    }
    let Some(meta) = meta else {
        return (out, notices);
    };
    if let Some(n) = meta
        .context_window
        .and_then(|n| i32::try_from(n).ok())
        .filter(|n| *n > 0)
    {
        out.push(("context.contextWindowSize".into(), json!(n)));
    }
    if let Some(v) = meta.vision {
        out.push(("lmStudio.vision".into(), json!(v)));
    }
    if let Some(t) = meta.tools {
        out.push(("lmStudio.nativeToolCalling".into(), json!(t)));
    }
    let sampling = sampling_of(&meta.sampling);
    if !sampling.is_empty() {
        // The whole map (model names have dots, which a dotted path would split).
        let mut all: Map<String, Value> = lm
            .model_sampling
            .as_ref()
            .and_then(|m| serde_json::to_value(m).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        let entry = all
            .entry(meta.id.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Value::Object(o) = entry {
            for (k, v) in sampling {
                // A value set here for this model still wins.
                o.entry(k).or_insert(v);
            }
        }
        out.push(("lmStudio.modelSampling".into(), Value::Object(all)));
    }
    (out, notices)
}

/// The router's sampling defaults as `SamplingConfig` keys (camelCase).
fn sampling_of(m: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, name) in [
        ("temperature", "temperature"),
        ("top_p", "topP"),
        ("top_k", "topK"),
        ("min_p", "minP"),
        ("presence_penalty", "presencePenalty"),
        ("repetition_penalty", "repetitionPenalty"),
        ("repeat_penalty", "repetitionPenalty"),
    ] {
        if let Some(v) = m.get(k).filter(|v| v.is_number())
            && !out.contains_key(name)
        {
            out.insert(name.into(), v.clone());
        }
    }
    out
}

/// Put router mode over `manager`'s config for a session: fetch the router's metadata (cached)
/// and apply [`overrides`]. Nothing outside router mode. Returns notices for the user.
pub async fn apply(
    manager: &mut crate::config::ConfigManager,
    http: &reqwest::Client,
) -> Vec<String> {
    if !manager.config.lm_studio.is_router() {
        return Vec::new();
    }
    let base = manager.config.lm_studio.base_url.clone();
    let key = manager.config.lm_studio.resolve_api_key();
    let fetched = models_cached(&base, &key, http).await;
    // which media kinds it serves, so speak / transcribe / make_music are offered only then
    crate::media_route::refresh_router_kinds(&base, &key, http).await;
    let mut notices = Vec::new();
    let models = match fetched {
        Ok(m) => Some(m),
        Err(e) => {
            notices.push(format!(
                "Router model metadata unavailable ({e}): using this config's model settings."
            ));
            None
        }
    };
    let (ov, more) = overrides(&manager.config, models.as_ref());
    notices.extend(more);
    if let Err(e) = manager.apply_router(&ov) {
        notices.push(format!("Router settings not applied: {e}"));
    }
    notices
}

/// A router-mode config with no model yet (config.json keeps `lmStudio.models` empty: the
/// router names it), made while the router could not be asked, as when the web host starts
/// before the router in the same container: ask it again. The config with the router's
/// metadata over it and the paths that came from the router (they stay out of config.json),
/// or `None` (not router mode, a model already set, or the router still names none).
pub async fn resolve_model(
    config: &OrcaConfig,
    http: &reqwest::Client,
) -> Option<(OrcaConfig, Vec<String>)> {
    if !config.lm_studio.is_router() || config.lm_studio.primary_model().is_some() {
        return None;
    }
    let mut m = crate::config::ConfigManager::new(None);
    m.config = config.clone();
    for n in apply(&mut m, http).await {
        tracing::info!("{n}");
    }
    m.config.lm_studio.primary_model()?;
    let paths = m.router_paths().to_vec();
    Some((m.config, paths))
}

/// The router's metadata (context window, vision, tools, sampling) over a router-mode config
/// that already names its model, as [`apply`] puts it at start: for a session made while the
/// router could not be asked (the web host starts before the in-process router, so the window
/// stayed config.json's). `None`: not router mode, or the router still can't be asked.
pub async fn refresh(
    config: &OrcaConfig,
    http: &reqwest::Client,
) -> Option<(OrcaConfig, Vec<String>)> {
    if !config.lm_studio.is_router() {
        return None;
    }
    let key = config.lm_studio.resolve_api_key();
    models_cached(&config.lm_studio.base_url, &key, http)
        .await
        .ok()?;
    let mut m = crate::config::ConfigManager::new(None);
    m.config = config.clone();
    for n in apply(&mut m, http).await {
        tracing::info!("{n}");
    }
    let paths = m.router_paths().to_vec();
    Some((m.config, paths))
}

#[cfg(test)]
mod tests;
