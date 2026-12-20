//! `GET /v1/abhoth/available[?kind=llm|image|video|music|tts|stt|embedding]` (LAYOUTS-V2.md
//! 4.4): what models a caller's agents can use now, per kind, with
//!
//! - **state**: `loaded` (it answers now: a live chat model, a cloud model, or a media model
//!   whose engine is up), `on_demand` (the router loads it when asked: the card, what it would
//!   stop and the learned load time) or `down` (why);
//! - **speed**: measured from this router's requests since it started;
//! - **card**: the model's `[models.X.card]`;
//! - the active layout and the model aliases (`big` -> a model) with where each comes from
//!   (`aliasSources`: the layout's own, or the router-wide `[model_aliases]` default), each
//!   model listing the aliases that name it now;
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
use crate::control::schema::{ControlConfig, MediaApi, Model, ModelKind};
use crate::media::choices;
use crate::proxy::json_response;
use crate::state::AppState;

/// The active layout (None without a control plane or an active layout) and the model aliases
/// as they resolve now (LAYOUTS-V2.md 4.1, 9.1).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AliasesNow {
    pub layout: Option<String>,
    /// alias -> the model it names: the layout's own, else the router-wide default.
    pub aliases: BTreeMap<String, String>,
    /// alias -> `layout` or `default`.
    pub sources: BTreeMap<String, String>,
}

impl AliasesNow {
    /// The aliases of config `c` while `layout` is active (no layout: the defaults alone).
    pub fn of(c: &ControlConfig, layout: Option<String>) -> Self {
        let mut out = AliasesNow {
            layout,
            ..Default::default()
        };
        for r in c.resolved_model_aliases(out.layout.as_deref()) {
            out.sources
                .insert(r.alias.clone(), r.source.as_str().into());
            out.aliases.insert(r.alias, r.target);
        }
        out
    }
}

/// The active layout and the model aliases now; empty without a control plane.
pub fn aliases_now(st: &AppState) -> AliasesNow {
    let layout = st.control.get().and_then(|cp| {
        cp.backend
            .state()
            .servers
            .iter()
            .find_map(|s| s.active_layout.clone())
    });
    match st.bridges.get() {
        Some(h) => AliasesNow::of(&h.config(), layout),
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
    let AliasesNow {
        layout,
        aliases,
        sources,
    } = aliases_now(st);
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
    AvailableModels {
        layout,
        aliases,
        alias_sources: sources,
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
        let now = AliasesNow::of(&c, Some("dense-x2".into()));
        assert_eq!(now.layout.as_deref(), Some("dense-x2"));
        assert_eq!(now.aliases["lead"], "dense");
        assert_eq!(now.sources["lead"], "default");
        assert_eq!(now.aliases["big"], "dense");
        assert_eq!(now.sources["big"], "layout");
        assert_eq!(now.sources["image"], "layout");
        // another layout, without aliases of its own: the defaults
        let other = AliasesNow::of(&c, Some("flash-x2".into()));
        assert_eq!(other.aliases["big"], "small");
        assert_eq!(other.sources["big"], "default");
        assert!(!other.aliases.contains_key("image"));
        // the models a resolved alias names list it
        assert_eq!(aliases_of(&now.aliases, "dense"), ["big", "lead"]);
    }
}
