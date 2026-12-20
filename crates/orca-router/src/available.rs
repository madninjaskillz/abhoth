//! `GET /v1/abhoth/available[?kind=llm|image|video|music|tts|stt|embedding]` (LAYOUTS-V2.md
//! 4.4): what models a caller's agents can use now, per kind, with
//!
//! - **state**: `loaded` (it answers now: a live chat model, a cloud model, or a media model
//!   whose engine is up), `on_demand` (the router loads it when asked: the card, what it would
//!   stop and the learned load time) or `down` (why);
//! - **speed**: measured from this router's requests since it started;
//! - **card**: the model's `[models.X.card]`;
//! - the active layout and the model aliases (`big` -> a model) with where each comes from
//!   (`aliasSources`: the layout's own, the router-wide `[model_aliases]` default, `fallback`
//!   for `lead` on `big`, or `auto`: set nowhere, so whatever of its kind is loaded now; an
//!   `auto` alias with nothing loaded is in `aliasSources` only), each model listing the
//!   aliases that name it now;
//! - the media engines and whether each is up.
//!
//! Read-only and never switches; the same access as `/v1/abhoth/models`.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Arc;

use axum::http::HeaderMap;
use axum::response::Response;
use orca_core::router_available::{
    AVAILABLE_PATH, AvailableEngine, AvailableModel, AvailableModels,
};

use crate::access::{AuthError, Perm, Principal};
use crate::control::schema::{ControlConfig, LoadedChat, LoadedNow, MediaApi, Model, ModelKind};
use crate::media::choices;
use crate::proxy::json_response;
use crate::state::AppState;

/// The active layout (None without a control plane or an active layout) and the model aliases
/// as they resolve now (LAYOUTS-V2.md 4.1, 9.1).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AliasesNow {
    pub layout: Option<String>,
    /// alias -> the model it names: the layout's own, else the router-wide default, else (for
    /// `lead`) `big`'s, else what is loaded now. An `auto` alias with nothing loaded is absent.
    pub aliases: BTreeMap<String, String>,
    /// alias -> `layout`, `default`, `fallback` or `auto` (every alias, resolved or not).
    pub sources: BTreeMap<String, String>,
    /// The chat model `auto` names now (an agent's `model: auto`); None: none is loaded.
    pub auto_chat: Option<String>,
}

impl AliasesNow {
    /// The aliases of config `c` while `layout` is active (no layout: the defaults alone), with
    /// `loaded` for the ones set nowhere.
    pub fn of(c: &ControlConfig, layout: Option<String>, loaded: &LoadedNow) -> Self {
        let mut out = AliasesNow {
            layout,
            ..Default::default()
        };
        out.auto_chat = c.auto_chat_model(out.layout.as_deref(), &loaded.chat);
        for r in c.resolved_model_aliases_now(out.layout.as_deref(), loaded) {
            out.sources
                .insert(r.alias.clone(), r.source.as_str().into());
            if !r.target.is_empty() {
                out.aliases.insert(r.alias, r.target);
            }
        }
        out
    }
}

/// The chat models serving on cards now, each with how many cards serve it, in route order
/// (Cloud providers are never cards, so never here).
pub fn loaded_chat(st: &AppState, c: &ControlConfig) -> Vec<LoadedChat> {
    let Some(cp) = st.control.get() else {
        return Vec::new();
    };
    let snap = st.snapshot();
    let mut out: Vec<LoadedChat> = Vec::new();
    for r in cp.backend.routes() {
        let catalog = r.model.clone().unwrap_or_else(|| r.name.clone());
        if kind_of(Some(c), &catalog) != ModelKind::Llm {
            continue;
        }
        let mut cards = crate::discovery::serving_cards(&snap, &r).len();
        if cards == 0 {
            cards = r
                .serving_now
                .iter()
                .filter(|x| x.starts_with("card "))
                .count();
        }
        if cards > 0 && !out.iter().any(|m| m.name == r.name) {
            out.push(LoadedChat {
                name: r.name.clone(),
                model: catalog,
                cards,
            });
        }
    }
    out
}

/// The active layout and the model aliases now; empty without a control plane. Media aliases
/// set nowhere have no target here (the router's unnamed-media placement picks).
pub fn aliases_now(st: &AppState) -> AliasesNow {
    aliases_now_with(st, BTreeMap::new())
}

/// [`aliases_now`] with the loaded media models per kind.
fn aliases_now_with(st: &AppState, media: BTreeMap<String, Vec<String>>) -> AliasesNow {
    let layout = st.control.get().and_then(|cp| {
        cp.backend
            .state()
            .servers
            .iter()
            .find_map(|s| s.active_layout.clone())
    });
    match st.bridges.get() {
        Some(h) => {
            let c = h.config();
            let loaded = LoadedNow {
                chat: loaded_chat(st, &c),
                media,
            };
            AliasesNow::of(&c, layout, &loaded)
        }
        None => AliasesNow {
            layout,
            ..Default::default()
        },
    }
}

fn kind_of(c: Option<&ControlConfig>, id: &str) -> ModelKind {
    c.and_then(|c| c.models.get(id))
        .map(Model::kind)
        .unwrap_or_default()
}

fn card_of(c: Option<&ControlConfig>, id: &str) -> Option<orca_core::router_available::ModelCard> {
    c?.models.get(id)?.card.as_ref().map(|k| k.wire())
}

fn aliases_of(aliases: &BTreeMap<String, String>, id: &str) -> Vec<String> {
    aliases
        .iter()
        .filter(|(_, t)| t.eq_ignore_ascii_case(id))
        .map(|(a, _)| a.clone())
        .collect()
}

/// The chat (and embedding) models of `/v1/abhoth/models`, as available models.
fn chat_models(
    st: &AppState,
    p: Option<&Principal>,
    c: Option<&ControlConfig>,
    aliases: &BTreeMap<String, String>,
) -> Vec<AvailableModel> {
    let listed = crate::discovery::models_for(st, p);
    let routes = st
        .control
        .get()
        .map(|cp| cp.backend.routes())
        .unwrap_or_default();
    let snap = st.snapshot();
    listed
        .models
        .into_iter()
        .map(|m| {
            // the catalog model behind it: its own id, else its route's model
            let catalog = routes
                .iter()
                .find(|r| r.name == m.id)
                .and_then(|r| r.model.clone())
                .unwrap_or_else(|| m.id.clone());
            let kind = match kind_of(c, &catalog) {
                ModelKind::Embedding => "embedding",
                _ => "llm",
            };
            let state = if m.kind == "cloud" || m.status.as_deref() == Some("live") {
                "loaded"
            } else if m.can_load == Some(true) {
                "on_demand"
            } else if m.can_load.is_none() && m.status.is_none() {
                // no control plane: whatever is listed answers
                "loaded"
            } else {
                "down"
            };
            let cards = if state == "on_demand" {
                m.loads_on.clone().into_iter().collect()
            } else {
                m.serving.clone()
            };
            AvailableModel {
                max_sessions: (state == "loaded")
                    .then(|| sessions_at_once(&snap.config.upstreams, m.engine.as_deref()))
                    .flatten(),
                speed: st.metrics.model_speed(&m.id),
                aliases: aliases_of(aliases, &m.id),
                card: card_of(c, &catalog).or_else(|| card_of(c, &m.id)),
                kind: kind.into(),
                state: state.into(),
                cards,
                engines: m.engine.clone().into_iter().collect(),
                why_not: m.why_not.clone(),
                replaces: m.replaces.clone(),
                load_estimate: m.load_estimate.clone(),
                title: m.title.clone(),
                id: m.id,
            }
        })
        .collect()
}

/// "Sessions at once" of the subscription engine (Claude, Codex) or Cloud provider behind
/// `engine`: the lanes of its upstream (`claude.maxSessions`, `codex.maxSessions`, a Cloud
/// upstream's `lanes`). None for an engine on cards: their lanes are the slot registry's.
pub fn sessions_at_once(
    upstreams: &indexmap::IndexMap<String, crate::config::Upstream>,
    engine: Option<&str>,
) -> Option<u32> {
    let engine = engine.filter(|e| !e.trim().is_empty())?;
    upstreams
        .values()
        .find(|u| (u.is_virtual() || u.cloud) && u.engine.eq_ignore_ascii_case(engine))
        .map(|u| u.lanes.max(1))
}

/// Can `engine` run media model `m` (by its config: primary, preferences, artifacts; a ComfyUI
/// recipe on any ComfyUI)?
fn runs(c: &ControlConfig, m: &Model, engine: &str) -> bool {
    let named = m.primary.as_deref() == Some(engine)
        || m.prefer.iter().any(|e| e == engine)
        || m.allow.iter().any(|e| e == engine)
        || m.artifacts.contains_key(engine);
    if m.deny.iter().any(|e| e == engine) {
        return false;
    }
    named
        || (!m.needs.is_empty()
            && crate::media::place::api_of(c, engine) == Some(MediaApi::Comfyui))
}

/// The media models of `kinds` and their engines, with each engine's status.
async fn media(
    st: &AppState,
    c: &ControlConfig,
    kinds: &[ModelKind],
    aliases: &BTreeMap<String, String>,
) -> (Vec<AvailableModel>, Vec<AvailableEngine>) {
    let all = {
        let hub = st.bridges.get();
        let cx = crate::media::Cx {
            http: crate::media::client(),
            hub: hub.map(|h| h.as_ref()),
            c,
        };
        choices::list(c, kinds, &cx.bridge_priority())
    };
    let statuses = choices::statuses(c, &all).await;
    let engines: Vec<AvailableEngine> = all
        .iter()
        .zip(&statuses)
        .map(|(ch, s)| AvailableEngine {
            kind: ch.kind.as_str().into(),
            engine: ch.target.engine.clone(),
            label: ch.label.clone(),
            card: ch.target.card.clone(),
            status: (*s).into(),
        })
        .collect();
    let mut models = Vec::new();
    for kind in kinds {
        let of_kind: Vec<(usize, &choices::Choice)> = all
            .iter()
            .enumerate()
            .filter(|(_, ch)| ch.kind == *kind)
            .collect();
        for (id, m) in &c.models {
            if m.kind != Some(*kind) || m.is_component() {
                continue;
            }
            let mut cands: Vec<&(usize, &choices::Choice)> = of_kind
                .iter()
                .filter(|(_, ch)| runs(c, m, &ch.target.engine))
                .collect();
            if cands.is_empty() {
                // the config names no engine for it: any engine of its kind may
                cands = of_kind.iter().collect();
            }
            let up: Vec<&choices::Choice> = cands
                .iter()
                .filter(|(i, _)| statuses[*i] == "up")
                .map(|(_, ch)| *ch)
                .collect();
            let mut engines_of: Vec<String> = Vec::new();
            for (_, ch) in &cands {
                if !engines_of.contains(&ch.target.engine) {
                    engines_of.push(ch.target.engine.clone());
                }
            }
            let (state, why_not) = if !up.is_empty() {
                ("loaded", None)
            } else if cands.is_empty() {
                ("down", Some("no engine for it is set up".to_string()))
            } else {
                (
                    "down",
                    Some(format!(
                        "its engine is down: {}",
                        cands
                            .iter()
                            .map(|(_, ch)| ch.label.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
                )
            };
            let mut cards: Vec<String> = Vec::new();
            for ch in &up {
                if !cards.contains(&ch.target.card) {
                    cards.push(ch.target.card.clone());
                }
            }
            models.push(AvailableModel {
                id: id.clone(),
                title: Some(m.title.clone()).filter(|t| !t.trim().is_empty()),
                kind: kind.as_str().into(),
                state: state.into(),
                cards,
                engines: engines_of,
                why_not,
                replaces: None,
                load_estimate: None,
                max_sessions: None,
                speed: st.metrics.model_speed(id),
                aliases: aliases_of(aliases, id),
                card: m.card.as_ref().map(|k| k.wire()),
            });
        }
    }
    (models, engines)
}

/// The document for caller `p` (`None`: no control plane, anyone), kinds `kind` (all: None).
pub async fn document(st: &AppState, p: Option<&Principal>, kind: Option<&str>) -> AvailableModels {
    let want = |k: &str| kind.is_none_or(|w| w == k);
    let c = st.bridges.get().map(|h| h.config());
    let first = aliases_now(st);
    let aliases = first.aliases.clone();
    let mut models: Vec<AvailableModel> = Vec::new();
    if want("llm") || want("embedding") {
        models.extend(
            chat_models(st, p, c.as_ref(), &aliases)
                .into_iter()
                .filter(|m| want(&m.kind)),
        );
    }
    let mut engines = Vec::new();
    if let Some(c) = &c {
        let kinds: Vec<ModelKind> = choices::KINDS
            .iter()
            .copied()
            .filter(|k| want(k.as_str()))
            .collect();
        if !kinds.is_empty() {
            let (m, e) = media(st, c, &kinds, &aliases).await;
            models.extend(m);
            engines = e;
        }
    }
    // Media aliases set nowhere: the first loaded model of their kind.
    let mut media_loaded: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for m in &models {
        if m.state == "loaded" && !matches!(m.kind.as_str(), "llm" | "embedding") {
            media_loaded
                .entry(m.kind.clone())
                .or_default()
                .push(m.id.clone());
        }
    }
    let now = if media_loaded.is_empty() {
        first
    } else {
        let now = aliases_now_with(st, media_loaded);
        for m in &mut models {
            m.aliases = aliases_of(&now.aliases, &m.id);
        }
        now
    };
    AvailableModels {
        layout: now.layout,
        aliases: now.aliases,
        alias_sources: now.sources,
        auto_chat: now.auto_chat,
        models,
        engines,
    }
}

/// `GET /v1/abhoth/available`.
pub async fn handle(
    st: &Arc<AppState>,
    query: Option<&str>,
    headers: &HeaderMap,
    peer: Option<IpAddr>,
) -> Response {
    let kind = crate::admin_sso::query_param(query, "kind")
        .map(|k| k.trim().to_ascii_lowercase())
        .filter(|k| !k.is_empty() && k != "all");
    {
        let snap = st.snapshot();
        crate::discovery::caps::refresh(&st.engine_caps, &st.http, &snap).await;
    }
    let Some(cp) = st.control.get() else {
        let doc = document(st, None, kind.as_deref()).await;
        return json_response(200, &serde_json::to_value(doc).unwrap_or_default());
    };
    let p = match cp
        .access
        .authenticate(headers, peer, "GET", AVAILABLE_PATH)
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
    let doc = document(st, Some(&p), kind.as_deref()).await;
    json_response(200, &serde_json::to_value(doc).unwrap_or_default())
}

fn err(status: u16, message: &str) -> Response {
    json_response(
        status,
        &serde_json::json!({"error": {"message": message, "type": "auth_error"}}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_active_layouts_alias_wins_over_the_default_and_says_so() {
        let c: ControlConfig = toml::from_str(&format!(
            "{}\n[model_aliases]\nlead = \"dense\"\nbig = \"small\"\n\
             [layouts.dense-x2.model_aliases]\nbig = \"dense\"\nimage = \"flash\"\n",
            crate::control::validate::tests::SAMPLE
        ))
        .unwrap();
        let none = LoadedNow::default();
        let now = AliasesNow::of(&c, Some("dense-x2".into()), &none);
        assert_eq!(now.layout.as_deref(), Some("dense-x2"));
        assert_eq!(now.aliases["lead"], "dense");
        assert_eq!(now.sources["lead"], "default");
        assert_eq!(now.aliases["big"], "dense");
        assert_eq!(now.sources["big"], "layout");
        assert_eq!(now.sources["image"], "layout");
        // another layout, without aliases of its own: the defaults
        let other = AliasesNow::of(&c, Some("flash-x2".into()), &none);
        assert_eq!(other.aliases["big"], "small");
        assert_eq!(other.sources["big"], "default");
        // set nowhere and nothing loaded: `auto`, with no model
        assert!(!other.aliases.contains_key("image"));
        assert_eq!(other.sources["image"], "auto");
        assert_eq!(other.sources["fast"], "auto");
        assert!(!other.aliases.contains_key("fast"));
        // the models a resolved alias names list it
        assert_eq!(aliases_of(&now.aliases, "dense"), ["big", "lead"]);
    }

    #[test]
    fn sessions_at_once_are_the_subscription_engines_lanes_and_never_a_cards() {
        let up = |url: &str, engine: &str, lanes: u32, cloud: bool| crate::config::Upstream {
            url: url.into(),
            engine: engine.into(),
            served_id: String::new(),
            lanes,
            key_file: None,
            online: true,
            catalog_model: None,
            held: false,
            cloud,
            key_env: None,
        };
        let mut u = indexmap::IndexMap::new();
        u.insert("A".to_string(), up("http://a:8080", "vxd", 1, false));
        u.insert(
            "claude".to_string(),
            up("claude-cli://local", "claude-cli", 32, false),
        );
        u.insert(
            "codex".to_string(),
            up(crate::codex::VIRTUAL_URL, "codex-cli", 4, false),
        );
        u.insert(
            "oai".to_string(),
            up("https://api.example", "cloud-openai", 8, true),
        );
        assert_eq!(sessions_at_once(&u, Some("claude-cli")), Some(32));
        assert_eq!(sessions_at_once(&u, Some("CODEX-CLI")), Some(4));
        assert_eq!(sessions_at_once(&u, Some("cloud-openai")), Some(8));
        // a card's engine: its lanes are the slot registry's
        assert_eq!(sessions_at_once(&u, Some("vxd")), None);
        assert_eq!(sessions_at_once(&u, None), None);
    }
}
