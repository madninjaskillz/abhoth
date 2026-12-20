//! How clients find and understand the router (D149, `docs/design/ROUTER-MODE.md`):
//!
//! - `GET /.well-known/abhoth-router` ([`info`]): unauthenticated, no secrets: the router's
//!   name, version, capabilities and whether a caller from where this one is needs a key. Pasting
//!   any URL into the app's settings asks this to tell a router from another server.
//! - `GET /v1/abhoth/models` ([`models`]): the models this caller may use, each with its context
//!   window, output limit, vision, tool calling, reasoning levels, engine, live/cold state and
//!   sampling defaults, normalised from the deployments' `model_info` (LiteLLM's own
//!   `supports_vision` / `supports_function_calling` / `supports_reasoning` keys win over what
//!   the engine implies), plus whether Claude is among them and, for callers that may see them,
//!   the cards.
//! - mDNS / DNS-SD advertising ([`mdns`]) of `_abhoth-router._tcp`.
//!
//! Image input and the context window also come from the engines themselves ([`caps`]: each
//! online card's `GET /v1/models` / `GET /props`, cached) and, for cold catalog models, from the
//! control plane's catalog (`models.<id>.vision` and the on-demand pick's engine profile).
//!
//! All of it is read-only: the only requests to engines are those cached GETs to cards that are
//! online, and nothing can start a switch (GETs never do; see `switch::gate`).

pub mod caps;
pub mod mdns;

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;

use axum::http::HeaderMap;
use axum::response::Response;
use orca_core::router_mode::{
    API_VERSION, MODELS_PATH, RouterAuth, RouterCard, RouterInfo, RouterModel, RouterModels,
    RouterPaths, SERVICE,
};
use serde_json::{Map, Value};

use crate::access::{AuthError, Perm, Principal};
use crate::config::{Deployment, Snapshot};
use crate::control_api::model::RouteView;
use crate::proxy::json_response;
use crate::state::AppState;

/// `--name`, `--key-url` and whether mDNS is advertised (set once by `abhoth router`).
#[derive(Debug, Clone, Default)]
pub struct Discovery {
    /// The display name; blank = [`display_name`]'s default.
    pub name: String,
    /// Where users make API keys (the public web UI), shown to clients.
    pub key_url: Option<String>,
    /// mDNS is being advertised.
    pub mdns: bool,
}

/// This machine's host name (`HOSTNAME`, `COMPUTERNAME`, `/etc/hostname`), or "".
pub fn host_name() -> String {
    for v in ["HOSTNAME", "COMPUTERNAME"] {
        if let Ok(h) = std::env::var(v)
            && !h.trim().is_empty()
        {
            return h.trim().to_string();
        }
    }
    std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// The host name, else `fallback` (the mDNS host label).
pub fn host_name_or(fallback: &str) -> String {
    let h = host_name();
    if h.is_empty() {
        fallback.to_string()
    } else {
        h
    }
}

/// The name a router shows: `--name`, else `ABHOTH_SOTHOTH_NAME` / `ABHOTH_ROUTER_NAME`, else "Sothoth on
/// <Host>" (the host's short name, capitalised when it is all lower case; plain "Sothoth"
/// when the host name is a container id).
pub fn display_name(d: Option<&Discovery>) -> String {
    if let Some(n) = d.map(|d| d.name.trim()).filter(|n| !n.is_empty()) {
        return n.to_string();
    }
    if let Some(n) = orca_core::names::env_var("SOTHOTH_NAME", "ROUTER_NAME")
        && !n.trim().is_empty()
    {
        return n.trim().to_string();
    }
    default_name(&host_name())
}

/// "Sothoth on <Host>" for host name `host` (see [`display_name`]).
pub fn default_name(host: &str) -> String {
    let short = host.trim().split('.').next().unwrap_or_default().trim();
    let container_id = matches!(short.len(), 12 | 64)
        && short
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c));
    if short.is_empty() || container_id || short.eq_ignore_ascii_case("localhost") {
        return "Sothoth".into();
    }
    let pretty = if short.chars().any(|c| c.is_uppercase()) {
        short.to_string()
    } else {
        let mut c = short.chars();
        c.next()
            .map(|f| f.to_uppercase().chain(c).collect())
            .unwrap_or_default()
    };
    format!("Sothoth on {pretty}")
}

fn is_claude(engine: Option<&str>) -> bool {
    engine.is_some_and(|e| e.eq_ignore_ascii_case("claude-cli") || e.eq_ignore_ascii_case("claude"))
}

/// The Codex engine's deployment (crate::codex).
fn is_codex(engine: Option<&str>) -> bool {
    engine.is_some_and(|e| e.eq_ignore_ascii_case(crate::codex::ENGINE))
}

/// A Cloud provider's deployment (D156): `cloud-openai`, `cloud-anthropic`; or the Codex
/// engine's (a subscription, like a Cloud provider: no cards to ask, always "cloud").
fn is_cloud(engine: Option<&str>) -> bool {
    is_codex(engine) || engine.is_some_and(|e| e.starts_with(crate::control::cloud::ENGINE_PREFIX))
}

/// The router's identification document for a caller at `peer`.
pub async fn info(st: &AppState, peer: Option<IpAddr>) -> RouterInfo {
    let snap = st.snapshot();
    let d = st.discovery.get();
    let mut caps: Vec<String> = ["chat", "models", "model-meta"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let control = st.control.get();
    // Whether a caller from here needs a key: only with the control plane's access rules on.
    let required = match control {
        None => false,
        Some(cp) => {
            let anon = cp
                .access
                .authenticate(&HeaderMap::new(), peer, "GET", MODELS_PATH)
                .await
                .unwrap_or(Principal::Anonymous { lan: false });
            !cp.access.allows(&anon, Perm::Models)
        }
    };
    if control.is_some() {
        caps.push("user-view".into());
        caps.push("keys".into());
    }
    if snap
        .config
        .deployments
        .iter()
        .any(|x| is_claude(engine_of(&snap, x).as_deref()))
    {
        caps.push("claude".into());
    }
    if snap
        .config
        .deployments
        .iter()
        .any(|x| is_codex(engine_of(&snap, x).as_deref()))
    {
        caps.push("codex".into());
    }
    if d.is_some_and(|d| d.mdns) {
        caps.push("mdns".into());
    }
    let key_requests = crate::key_requests::available(st);
    if key_requests {
        caps.push("key-requests".into());
    }
    RouterInfo {
        service: SERVICE.into(),
        api: API_VERSION,
        name: display_name(d),
        version: env!("CARGO_PKG_VERSION").into(),
        capabilities: caps,
        auth: RouterAuth {
            required,
            keys: control.is_some(),
            key_prefix: control.map(|_| orca_core::router_link::API_KEY_PREFIX.to_string()),
            key_url: d.and_then(|d| d.key_url.clone()),
            key_requests,
        },
        paths: RouterPaths {
            openai: "/v1".into(),
            models: MODELS_PATH.into(),
            view: control.map(|_| "/v1/abhoth/view".to_string()),
            key_requests: key_requests
                .then(|| orca_core::router_mode::KEY_REQUESTS_PATH.to_string()),
        },
    }
}

/// `GET /.well-known/abhoth-router`.
pub async fn well_known(st: &AppState, peer: Option<IpAddr>) -> Response {
    let mut r = json_response(
        200,
        &serde_json::to_value(info(st, peer).await).unwrap_or_default(),
    );
    // Any page may ask (the app's settings in a browser): it is public and has no secrets.
    r.headers_mut().insert(
        "access-control-allow-origin",
        axum::http::HeaderValue::from_static("*"),
    );
    r
}

/// A deployment's engine: its `model_info.engine`, else its first card's.
fn engine_of(snap: &Snapshot, d: &Deployment) -> Option<String> {
    d.model_info
        .get("engine")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            d.cards
                .iter()
                .filter_map(|c| snap.config.upstreams.get(c))
                .map(|u| u.engine.clone())
                .find(|e| !e.is_empty())
        })
}

/// Engines that take OpenAI tool calls natively.
const TOOL_ENGINES: &[&str] = &[
    "ninfer",
    "strata",
    "vllm",
    "sglang",
    "llama.cpp",
    "llamacpp",
    "llama-server",
    "claude-cli",
    "claude",
    "codex-cli",
];

fn flag(mi: &Map<String, Value>, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .find_map(|k| mi.get(*k).and_then(Value::as_bool))
}

/// The sampling keys a deployment's `params` sets.
const SAMPLING_KEYS: &[&str] = &[
    "temperature",
    "top_p",
    "top_k",
    "min_p",
    "presence_penalty",
    "repetition_penalty",
    "repeat_penalty",
];

const VISION_KEYS: &[&str] = &["supports_vision", "vision"];

/// One deployment as a [`RouterModel`] (no route state yet). `caps`: what the online cards'
/// engines say ([`caps::CapsCache::current`]).
pub fn model_of(
    snap: &Snapshot,
    d: &Deployment,
    caps: &HashMap<String, caps::EngineCaps>,
) -> RouterModel {
    let mi = &d.model_info;
    let engine = engine_of(snap, d);
    // Claude and Cloud providers: no cards to ask, always "cloud", no live/cold.
    let claude = is_claude(engine.as_deref()) || is_cloud(engine.as_deref());
    let efforts = d.effort_levels().unwrap_or_default();
    let int = |k: &str| mi.get(k).and_then(Value::as_i64).filter(|n| *n > 0);
    // The engines on its online cards (not the relay's, not Claude's).
    let said = if d.relay || claude {
        caps::EngineCaps::default()
    } else {
        caps::merged(caps, &d.cards)
    };
    let context = d.max_input_tokens().filter(|n| *n > 0).or(said.context);
    // A relay deployment is another router's, except the names the router itself loads on
    // request (the control plane writes those as relay deployments it never uses).
    let od = &snap.config.on_demand;
    let relay = d.relay && !(od.enabled && od.models.contains_key(&d.name));
    RouterModel {
        id: d.name.clone(),
        context_window: context,
        max_output_tokens: int("max_output_tokens").or(if d.relay { None } else { context }),
        // The config's own key wins (an override), then the engine, then Claude's.
        vision: flag(mi, VISION_KEYS)
            .or(said.vision)
            .or(claude.then_some(true)),
        tools: flag(
            mi,
            &["supports_function_calling", "supports_tool_choice", "tools"],
        )
        .or_else(|| {
            engine
                .as_deref()
                .filter(|e| TOOL_ENGINES.iter().any(|t| t.eq_ignore_ascii_case(e)))
                .map(|_| true)
        }),
        reasoning: flag(mi, &["supports_reasoning", "reasoning"])
            .or_else(|| (!efforts.is_empty() || claude).then_some(true)),
        effort_levels: efforts,
        kind: if claude {
            "cloud"
        } else if relay {
            "relay"
        } else {
            "local"
        }
        .into(),
        status: if relay || claude {
            None
        } else if d.relay {
            // a local model the router loads on request, not loaded now
            Some("cold".into())
        } else {
            // Without the control plane: live when a card it balances over is online.
            let online = d
                .cards
                .iter()
                .filter_map(|c| snap.config.upstreams.get(c))
                .any(|u| u.online);
            Some(if online { "live" } else { "cold" }.into())
        },
        cold: None,
        serving: Vec::new(),
        sampling: SAMPLING_KEYS
            .iter()
            .filter_map(|k| {
                d.params
                    .get(*k)
                    .filter(|v| v.is_number())
                    .map(|v| (k.to_string(), v.clone()))
            })
            .collect(),
        engine,
        aliases: Vec::new(),
        ..Default::default()
    }
}

/// The model route `r` only renames: a route whose one target is catalog model `T`, under
/// another name, while a route named `T` that targets `T` is listed too. Such routes exist so
/// that requests naming the engine's served id (`inkling-2-mini` for `inkling2-mini`) are taken;
/// the listing names the model once.
fn renames(r: &RouteView, routes: &[RouteView]) -> Option<String> {
    if r.same_as.is_some() || r.targets.len() != 1 {
        return None;
    }
    let t = r.targets[0].strip_prefix("model:")?;
    if t.eq_ignore_ascii_case(&r.name) {
        return None;
    }
    routes
        .iter()
        .any(|o| o.name == t && o.model.as_deref() == Some(t))
        .then(|| t.to_string())
}

/// Each route that only renames another model ([`renames`]), with the model's name: the
/// OpenAI-style `/v1/models` lists the model once, under that name (the alias still answers).
pub(crate) fn alias_targets(routes: &[RouteView]) -> Vec<(String, String)> {
    routes
        .iter()
        .filter_map(|r| renames(r, routes).map(|t| (r.name.clone(), t)))
        .collect()
}

/// Folds the listed routes that only rename another listed model ([`renames`]) into that
/// model's `aliases`. A name whose model this caller can't see stays listed.
fn fold_aliases(models: &mut Vec<RouterModel>, routes: &[RouteView]) {
    let listed: Vec<String> = models.iter().map(|m| m.id.clone()).collect();
    let mut moved: Vec<(String, String)> = Vec::new();
    for id in &listed {
        if let Some(r) = routes.iter().find(|r| &r.name == id)
            && let Some(t) = renames(r, routes)
            && listed.contains(&t)
        {
            moved.push((id.clone(), t));
        }
    }
    models.retain(|m| !moved.iter().any(|(a, _)| *a == m.id));
    for (alias, t) in moved {
        if let Some(m) = models.iter_mut().find(|m| m.id == t)
            && !m.aliases.contains(&alias)
        {
            m.aliases.push(alias);
        }
    }
}

/// The models for `p` (`None`: no access rules, everyone sees everything).
pub fn models_for(st: &AppState, p: Option<&Principal>) -> RouterModels {
    let snap = st.snapshot();
    let cp = st.control.get();
    let caps = st.engine_caps.current(&snap);
    // Public names in order: the deployments', then routes that have none (catalog names).
    let mut by_name: Vec<RouterModel> = Vec::new();
    for d in &snap.config.deployments {
        if by_name.iter().any(|m| m.id == d.name) {
            continue;
        }
        by_name.push(model_of(&snap, d, &caps));
    }
    let mut cards_visible = p.is_none();
    let mut may_list = true;
    if let (Some(cp), Some(p)) = (cp, p) {
        cards_visible = cp.access.allows(p, Perm::ReadControl);
        let may_load = cp.access.allows(p, Perm::OnDemand);
        let routes = cp.backend.routes();
        let switching = cp.backend.state().job.is_some();
        let index: HashMap<String, usize> = routes
            .iter()
            .enumerate()
            .map(|(i, r)| (r.name.clone(), i))
            .collect();
        for r in &routes {
            if !by_name.iter().any(|m| m.id == r.name) {
                // A route with no deployment of its own: metadata from the one it is the same as.
                let base = r
                    .same_as
                    .as_deref()
                    .and_then(|s| by_name.iter().find(|m| m.id == s))
                    .cloned();
                let mut m = base.unwrap_or_default();
                m.id = r.name.clone();
                if m.kind.is_empty() {
                    m.kind = "local".into();
                }
                by_name.push(m);
            }
        }
        by_name.retain_mut(|m| {
            let Some(r) = index.get(&m.id).map(|i| &routes[*i]) else {
                // A data-plane name the control plane has no route for: its `model_info.access`.
                let access = snap
                    .config
                    .deployments
                    .iter()
                    .find(|d| d.name == m.id)
                    .and_then(|d| d.model_info.get("access"))
                    .and_then(Value::as_str)
                    .unwrap_or("users")
                    .to_string();
                return p.may_use_route(&access);
            };
            if (r.hidden && !p.is_admin()) || !p.may_use_route(&r.access) {
                return false;
            }
            if m.title.is_none() {
                m.title = r.title.clone();
            }
            if m.kind == "cloud" {
                m.can_load = Some(true);
            } else {
                let serving = serving_cards(&snap, r);
                let explicit = snap
                    .config
                    .deployments
                    .iter()
                    .find(|d| d.name == m.id)
                    .is_some_and(|d| flag(&d.model_info, VISION_KEYS).is_some());
                if !explicit {
                    if !serving.is_empty() {
                        // What runs it now says.
                        let said = caps::merged(&caps, &serving);
                        m.vision = said.vision.or(m.vision).or(r.vision);
                        if m.context_window.is_none() {
                            m.context_window = said.context;
                        }
                    } else if r.model.is_some() {
                        // Cold catalog model: the catalog (what runs on the cards is another).
                        m.vision = r.vision;
                    } else {
                        m.vision = m.vision.or(r.vision);
                    }
                }
                let live = !r.serving_now.is_empty() || !serving.is_empty();
                // Which cards: the client's model picker says "loaded on card A".
                m.serving = if !live {
                    Vec::new()
                } else if !serving.is_empty() {
                    serving.clone()
                } else {
                    // "card A (ninfer)" -> "A"
                    r.serving_now
                        .iter()
                        .filter_map(|s| s.strip_prefix("card "))
                        .filter_map(|s| s.split_whitespace().next())
                        .map(str::to_string)
                        .collect()
                };
                m.status = Some(
                    if live {
                        "live"
                    } else if switching && r.cold == "on_demand" {
                        "switching"
                    } else {
                        "cold"
                    }
                    .into(),
                );
                m.cold = Some(r.cold.clone());
                load_preview(st, &snap, m, &r.cold, live, may_load);
            }
            true
        });
        fold_aliases(&mut by_name, &routes);
        if !cp.access.allows(p, Perm::Models) {
            by_name.clear();
            may_list = false;
        }
    }
    let claude = by_name.iter().any(|m| is_claude(m.engine.as_deref()));
    // The cards, for every caller that may list models (the chat's card strip); the admin's
    // note only for those that may read the control state.
    let mut cards = cards_now(st, &snap, &caps);
    if !cards_visible {
        for c in &mut cards {
            c.note = None;
        }
    }
    if !may_list {
        cards.clear();
    }
    let now = if may_list {
        crate::available::aliases_now(st)
    } else {
        Default::default()
    };
    RouterModels {
        principal: p.map(Principal::label).unwrap_or_else(|| "anyone".into()),
        models: by_name,
        claude,
        cards,
        rev: snap.config.rev.clone(),
        layout: now.layout,
        layout_aliases: now.aliases,
        alias_sources: now.sources,
        auto_chat: now.auto_chat,
    }
}

/// Whether a request for cold model `m` would be served now, and where (`can_load`,
/// `why_not`, `loads_on`, `replaces`). `may_load`: this caller may start an on-demand load.
fn load_preview(
    st: &AppState,
    snap: &Snapshot,
    m: &mut RouterModel,
    cold: &str,
    live: bool,
    may_load: bool,
) {
    if live {
        m.can_load = Some(true);
        return;
    }
    let no = |m: &mut RouterModel, why: &str| {
        m.can_load = Some(false);
        m.why_not = Some(why.to_string());
    };
    match cold {
        "reject" => no(m, "Not loaded, and the router doesn't load it on request."),
        "fallback" => no(m, "Not loaded: a loaded model answers instead."),
        _ if !may_load => no(
            m,
            "This key may not load models on request; a loaded model can be used.",
        ),
        _ => match crate::ondemand::preview(st, snap, &m.id) {
            Ok(card) => {
                m.can_load = Some(true);
                m.replaces = snap
                    .config
                    .upstreams
                    .get(&card)
                    .and_then(|u| u.catalog_model.clone());
                m.load_estimate = crate::user_plan::load_estimate(st, snap, &m.id, &card);
                m.loads_on = Some(card).filter(|c| !c.is_empty());
            }
            Err(why) => no(m, &why),
        },
    }
}

/// The cards now: the control plane's picture ([`ControlBackend::chat_cards`]) with what the
/// data plane knows over it (online, replies running, lanes, the served context, a card an
/// on-demand load is bringing up). Without the control plane: the upstreams. Cloud providers
/// are never cards.
///
/// [`ControlBackend::chat_cards`]: crate::control_api::ControlBackend::chat_cards
pub(crate) fn cards_now(
    st: &AppState,
    snap: &Snapshot,
    caps: &HashMap<String, caps::EngineCaps>,
) -> Vec<RouterCard> {
    let mut cards = st
        .control
        .get()
        .map(|cp| cp.backend.chat_cards())
        .unwrap_or_default();
    if cards.is_empty() {
        cards = snap
            .config
            .upstreams
            .iter()
            .filter(|(_, u)| !u.cloud && !u.is_virtual())
            .map(|(id, u)| RouterCard {
                id: id.clone(),
                engine: Some(u.engine.clone()).filter(|e| !e.is_empty()),
                model: u
                    .catalog_model
                    .clone()
                    .or_else(|| Some(u.served_id.clone()).filter(|s| !s.is_empty())),
                online: u.online,
                device: "gpu".into(),
                state: if u.online { "serving" } else { "offline" }.into(),
                ..Default::default()
            })
            .collect();
    }
    let switching = st.ext.ondemand.switching_cards();
    for c in &mut cards {
        if let Some(u) = snap.config.upstreams.get(&c.id).filter(|u| !u.cloud) {
            // The proxy's view of whether it answers wins over the instance's.
            if c.state == "serving" && !u.online && c.held_by.is_none() {
                c.state = "offline".into();
            }
            c.online = u.online;
            if u.online {
                c.lanes = Some(u.lanes).filter(|n| *n > 0).or(c.lanes);
                c.context = caps::merged(caps, [&c.id]).context.or(c.context);
            }
        }
        if switching.contains(&c.id) {
            c.state = "switching".into();
        }
        c.busy = st.card(&c.id).inflight;
        if c.state == "serving" && c.busy > 0 {
            c.state = "busy".into();
        }
    }
    cards
}

/// The online cards that serve route `r` now: its first targets that have any, else its
/// fallback targets' (`pool:live [(engine)]`, `card:X`, `model:<catalog id>` by what each card
/// runs; another upstream's names are not counted).
pub(crate) fn serving_cards(
    snap: &Snapshot,
    r: &crate::control_api::model::RouteView,
) -> Vec<String> {
    let online: Vec<(&String, &crate::config::Upstream)> = snap
        .config
        .upstreams
        .iter()
        // a Cloud provider is never a card (D156), whatever a pool takes
        .filter(|(_, u)| u.online && !u.is_virtual() && !u.cloud)
        .collect();
    let hit = |t: &str| -> Vec<String> {
        let pick = |f: &dyn Fn(&String, &crate::config::Upstream) -> bool| {
            online
                .iter()
                .filter(|(id, u)| f(id, u))
                .map(|(id, _)| (*id).clone())
                .collect::<Vec<_>>()
        };
        if let Some(rest) = t.strip_prefix("pool:") {
            let engine = rest
                .split_once(" (")
                .map(|(_, e)| e.trim_end_matches(')').to_string());
            pick(&|_, u| engine.as_deref().is_none_or(|e| u.engine == e))
        } else if let Some(c) = t.strip_prefix("card:") {
            pick(&|id, _| id == c)
        } else if let Some(m) = t.strip_prefix("model:") {
            pick(&|_, u| u.catalog_model.as_deref() == Some(m))
        } else {
            Vec::new()
        }
    };
    let mut out: Vec<String> = Vec::new();
    for fallback in [false, true] {
        for t in &r.targets {
            let (t, fb) = match t.strip_suffix(" (fallback)") {
                Some(t) => (t, true),
                None => (t.as_str(), false),
            };
            if fb == fallback {
                for c in hit(t) {
                    if !out.contains(&c) {
                        out.push(c);
                    }
                }
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

/// `GET /v1/abhoth/models`.
pub async fn models(st: &Arc<AppState>, headers: &HeaderMap, peer: Option<IpAddr>) -> Response {
    // What the online cards' engines say (cached; cold cards are never asked), once the caller
    // may list models.
    let refresh = || async {
        let snap = st.snapshot();
        caps::refresh(&st.engine_caps, &st.http, &snap).await
    };
    let Some(cp) = st.control.get() else {
        refresh().await;
        return json_response(
            200,
            &serde_json::to_value(models_for(st, None)).unwrap_or_default(),
        );
    };
    let p = match cp
        .access
        .authenticate(headers, peer, "GET", MODELS_PATH)
        .await
    {
        Ok(p) => p,
        Err(AuthError::Unauthorized(m)) => return err(401, m),
        Err(AuthError::Unavailable) => {
            return err(
                503,
                "the accounts server can't vouch for this key right now",
            );
        }
    };
    if !cp.access.allows(&p, Perm::Models) {
        return err(
            if matches!(p, Principal::Anonymous { .. }) {
                401
            } else {
                403
            },
            "this caller may not list models (an Abhoth API key is needed)",
        );
    }
    refresh().await;
    json_response(
        200,
        &serde_json::to_value(models_for(st, Some(&p))).unwrap_or_default(),
    )
}

fn err(status: u16, message: &str) -> Response {
    json_response(
        status,
        &serde_json::json!({"error": {"message": message, "type": "auth_error"}}),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn default_names_read_well() {
        assert_eq!(default_name("gpu-host"), "Sothoth on Gpu-host");
        assert_eq!(default_name("gpu-host.lan"), "Sothoth on Gpu-host");
        assert_eq!(default_name("MyServer"), "Sothoth on MyServer");
        assert_eq!(default_name("3f2a9c1b7d4e"), "Sothoth", "a container id");
        assert_eq!(default_name(""), "Sothoth");
        assert_eq!(default_name("localhost"), "Sothoth");
        let d = Discovery {
            name: "  Lab box ".into(),
            ..Default::default()
        };
        assert_eq!(display_name(Some(&d)), "Lab box");
    }

    fn route(name: &str, targets: &[&str]) -> RouteView {
        RouteView {
            name: name.into(),
            targets: targets.iter().map(|s| s.to_string()).collect(),
            model: targets
                .first()
                .and_then(|t| t.strip_prefix("model:"))
                .map(str::to_string),
            ..Default::default()
        }
    }

    fn listed(ids: &[&str]) -> Vec<RouterModel> {
        ids.iter()
            .map(|id| RouterModel {
                id: id.to_string(),
                kind: "local".into(),
                status: Some("live".into()),
                ..Default::default()
            })
            .collect()
    }

    #[test]
    fn a_served_id_route_is_listed_once_under_the_model_name() {
        // The live config: `routes.inkling-2-mini` (the engine's served id) targets
        // `model = "inkling2-mini"`, which has its own route.
        let routes = vec![
            route("flash-next", &["model:flash-next"]),
            route("inkling-2-mini", &["model:inkling2-mini"]),
            route("inkling2-mini", &["model:inkling2-mini"]),
            route("qwen3.8-27b", &["pool:live"]),
            route("pinned", &["card:A"]),
        ];
        let mut m = listed(&[
            "flash-next",
            "inkling-2-mini",
            "inkling2-mini",
            "qwen3.8-27b",
            "pinned",
        ]);
        fold_aliases(&mut m, &routes);
        let ids: Vec<&str> = m.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(
            ids,
            ["flash-next", "inkling2-mini", "qwen3.8-27b", "pinned"]
        );
        let ink = m.iter().find(|x| x.id == "inkling2-mini").unwrap();
        assert_eq!(ink.aliases, ["inkling-2-mini"]);
        assert!(
            m.iter()
                .filter(|x| x.id != "inkling2-mini")
                .all(|x| x.aliases.is_empty())
        );
        // "auto" names each live model once.
        let live: Vec<&str> = m
            .iter()
            .filter(|x| x.status.as_deref() == Some("live"))
            .map(|x| x.id.as_str())
            .collect();
        assert_eq!(live.iter().filter(|x| x.contains("inkling")).count(), 1);
    }

    #[test]
    fn a_served_id_route_stays_when_it_is_the_only_name() {
        // No `inkling2-mini` route (the demo config), or one this caller can't see: the
        // served-id name is the only way to the model, so it stays.
        let routes = vec![route("inkling-2-mini", &["model:inkling2-mini"])];
        let mut m = listed(&["inkling-2-mini"]);
        fold_aliases(&mut m, &routes);
        assert_eq!(m[0].id, "inkling-2-mini");
        let routes = vec![
            route("inkling-2-mini", &["model:inkling2-mini"]),
            route("inkling2-mini", &["model:inkling2-mini"]),
        ];
        let mut m = listed(&["inkling-2-mini"]);
        fold_aliases(&mut m, &routes);
        assert_eq!(m.len(), 1);
        assert!(m[0].aliases.is_empty());
        // `same_as` routes and routes with several targets are names of their own.
        let mut same = route("nick", &["model:inkling2-mini"]);
        same.same_as = Some("inkling2-mini".into());
        let routes = vec![
            same,
            route("two", &["model:inkling2-mini", "model:other"]),
            route("inkling2-mini", &["model:inkling2-mini"]),
        ];
        let mut m = listed(&["nick", "two", "inkling2-mini"]);
        fold_aliases(&mut m, &routes);
        assert_eq!(m.len(), 3);
    }

    #[test]
    fn alias_targets_names_only_routes_that_rename_a_listed_model() {
        let mut same = route("nick", &["model:inkling2-mini"]);
        same.same_as = Some("inkling2-mini".into());
        let routes = vec![
            route("flash-next", &["model:flash-next"]),
            route("inkling-2-mini", &["model:inkling2-mini"]),
            route("inkling2-mini", &["model:inkling2-mini"]),
            route("qwen-alias", &["model:qwen4"]),
            route("qwen4", &["model:qwen4"]),
            route("orphan", &["model:not-a-route"]),
            route("pinned", &["card:A"]),
            same,
            route("two", &["model:inkling2-mini", "model:other"]),
        ];
        assert_eq!(
            alias_targets(&routes),
            [
                ("inkling-2-mini".to_string(), "inkling2-mini".to_string()),
                ("qwen-alias".to_string(), "qwen4".to_string()),
            ]
        );
    }

    fn snap_with(names: &[&str]) -> crate::config::Snapshot {
        let deployments: Vec<serde_json::Value> = names
            .iter()
            .map(|n| serde_json::json!({"name": n, "cards": ["A"], "servedId": "inkling-2-mini"}))
            .collect();
        let c: crate::config::RouterConfig = serde_json::from_value(serde_json::json!({
            "upstreams": {"A": {"url": "http://e:1"}},
            "deployments": deployments,
        }))
        .unwrap();
        crate::config::Snapshot::build(c, None).unwrap()
    }

    fn v1_ids(v: &serde_json::Value) -> Vec<String> {
        v["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn v1_models_lists_a_renamed_model_once_under_its_own_name() {
        let snap = snap_with(&["flash-next", "inkling-2-mini", "inkling2-mini"]);
        let routes = vec![
            route("flash-next", &["model:flash-next"]),
            route("inkling-2-mini", &["model:inkling2-mini"]),
            route("inkling2-mini", &["model:inkling2-mini"]),
        ];
        let ids = v1_ids(&crate::server::models_with_routes(&snap, &routes));
        assert!(ids.contains(&"inkling2-mini".to_string()));
        assert!(!ids.contains(&"inkling-2-mini".to_string()));
        assert_eq!(ids.iter().filter(|i| i.contains("inkling")).count(), 1);
        assert!(ids.contains(&"flash-next".to_string()));
        // Without routes (no control plane) nothing is folded.
        let ids = v1_ids(&crate::server::models(&snap));
        assert!(ids.contains(&"inkling-2-mini".to_string()));
        assert!(ids.contains(&"inkling2-mini".to_string()));
        // The alias stays routable: its deployment is still in the config.
        assert!(!snap.deployments_named("inkling-2-mini").is_empty());
    }

    /// A router with the control plane over the sample config: `dense` ready on A and B (A
    /// with two replies running), `small-model` loadable on request, card C unmanaged.
    pub(crate) fn router_with_cards() -> (
        tempfile::TempDir,
        Arc<AppState>,
        Vec<crate::state::CardGuard>,
    ) {
        use crate::control::lifecycle::{Instance, InstanceState};
        let rc: crate::config::RouterConfig = serde_json::from_value(serde_json::json!({
            "upstreams": {
                "A": {"url": "http://e:1", "engine": "ninfer", "servedId": "dense-27b", "lanes": 4, "catalogModel": "dense"},
                "B": {"url": "http://e:2", "engine": "ninfer", "servedId": "dense-27b", "lanes": 4, "catalogModel": "dense"},
                "claude": {"url": "http://claude:1", "engine": "claude-cli", "cloud": true},
            },
            "deployments": [
                {"name": "dense-27b", "cards": ["A", "B"], "servedId": "dense-27b"},
                {"name": "dense-27b-a", "cards": ["A"], "servedId": "dense-27b"},
                {"name": "small-model", "relay": true, "servedId": "small-model"},
            ],
            "relay": {"url": "http://127.0.0.1:9/"},
            "onDemand": {"enabled": true, "dryRun": false,
                "models": {"small-model": {"model": "small", "engine": "ninfer", "engineProfile": "2lane"}}},
        }))
        .unwrap();
        let st = AppState::new(crate::config::Snapshot::build(rc, None).unwrap(), None);
        let d = tempfile::tempdir().unwrap();
        let main = d.path().join("router.toml");
        std::fs::write(&main, include_str!("../tests/fixtures/control/sample.toml")).unwrap();
        let store = Arc::new(crate::control::store::Store::memory().unwrap());
        for card in ["A", "B"] {
            store
                .put_instance(&Instance {
                    server: "gpu".into(),
                    card: card.into(),
                    engine: "ninfer".into(),
                    spec: Some(crate::control::schema::CardSpec {
                        engine: "ninfer".into(),
                        profile: "4lane".into(),
                        model: "dense".into(),
                        devices: vec![],
                    }),
                    state: InstanceState::Ready,
                    ..Default::default()
                })
                .unwrap();
        }
        let backend = crate::control_api::live::ConfigBackend::new(&main, d.path(), store);
        let cp = crate::control_api::ControlPlane {
            access: crate::access::Access::with_parts(
                crate::access::AccessSettings::default(),
                None,
                None,
                Arc::new(|| 0),
            ),
            backend,
        };
        let _ = st.control.set(Arc::new(cp));
        // two replies running on A
        let replies = vec![st.begin("A"), st.begin("A")];
        (d, st, replies)
    }

    #[test]
    fn the_model_list_says_where_each_model_runs_and_what_loading_one_takes() {
        let (_d, st, _replies) = router_with_cards();
        let lan = Principal::Anonymous { lan: true };
        let m = models_for(&st, Some(&lan));
        let find = |id: &str| m.models.iter().find(|x| x.id == id).cloned().unwrap();
        let dense = find("dense-27b-a");
        assert_eq!(dense.status.as_deref(), Some("live"));
        assert_eq!(dense.serving, ["A"]);
        assert_eq!(dense.can_load, Some(true));
        // A cold model the router loads on request is a local model, not a relay's, and says
        // which card it would take (a tie goes to B) and what that unloads.
        let small = find("small-model");
        assert_eq!(small.kind, "local");
        assert_eq!(small.status.as_deref(), Some("cold"));
        assert_eq!(small.title.as_deref(), Some("Small model"));
        assert_eq!(small.can_load, Some(true), "{small:?}");
        assert_eq!(small.loads_on.as_deref(), Some("B"));
        assert_eq!(small.replaces.as_deref(), Some("dense"));
        assert!(small.why_not.is_none());
        // Every caller that may list models gets the cards, with no admin note and no cloud
        // provider among them.
        let ids: Vec<&str> = m.cards.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["A", "B", "C"]);
        let a = &m.cards[0];
        assert_eq!(a.state, "busy");
        assert_eq!(a.busy, 2);
        assert_eq!(a.engine.as_deref(), Some("ninfer"));
        assert_eq!(a.model_title.as_deref(), Some("Dense 27B"));
        assert_eq!(a.label.as_deref(), Some("fast card"));
        assert_eq!(a.memory_gib, Some(32.0));
        assert_eq!(a.lanes, Some(4));
        assert_eq!(a.context, Some(131072));
        assert_eq!(a.server.as_deref(), Some("GPU host"));
        assert_eq!(m.cards[1].state, "serving");
        assert_eq!(m.cards[2].state, "off");
        assert!(m.cards.iter().all(|c| c.note.is_none()));
        let json = serde_json::to_string(&m.cards).unwrap();
        assert!(!json.contains("GPU-") && !json.contains("http"), "{json}");
    }

    #[test]
    fn the_user_view_agrees_with_the_model_list() {
        let (_d, st, _replies) = router_with_cards();
        let cp = st.control.get().unwrap().clone();
        let lan = Principal::Anonymous { lan: true };
        let v = crate::control_api::user_view::view_for(&cp, cp.backend.as_ref(), &lan);
        let m = models_for(&st, Some(&lan));
        for name in ["dense-27b", "dense-27b-a", "small-model"] {
            let in_view = v.models.iter().find(|x| x.name == name).unwrap();
            let listed = m.models.iter().find(|x| x.id == name).unwrap();
            assert_eq!(
                Some(in_view.status.as_str()),
                listed.status.as_deref(),
                "{name}"
            );
            assert_eq!(in_view.serving, listed.serving, "{name}");
        }
        let dense = v.models.iter().find(|x| x.name == "dense-27b").unwrap();
        assert_eq!(dense.status, "live");
        assert_eq!(dense.serving, ["A", "B"]);
        // anyone on the LAN who may chat may load a model on request
        let small = v.models.iter().find(|x| x.name == "small-model").unwrap();
        assert!(small.can_switch_on_demand);
        assert_eq!(small.title.as_deref(), Some("Small model"));
    }

    #[test]
    fn v1_models_keeps_an_alias_whose_model_is_not_listed() {
        // Only the served-id name has a deployment: it is the one way to the model.
        let snap = snap_with(&["inkling-2-mini"]);
        let routes = vec![
            route("inkling-2-mini", &["model:inkling2-mini"]),
            route("inkling2-mini", &["model:inkling2-mini"]),
        ];
        let ids = v1_ids(&crate::server::models_with_routes(&snap, &routes));
        assert!(ids.contains(&"inkling-2-mini".to_string()));
    }
}
