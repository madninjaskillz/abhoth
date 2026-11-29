//! Cloud providers on the gateway (D156 phase 2): router.toml's `[upstreams.<id>]` of kind
//! `openai` or `anthropic`, with a base URL, a key (`secret:<id>`) and a model list, become a
//! card `cloud-<id>` with one deployment per model, so they are routed like an engine: listed in
//! `/v1/models`, placed and failed over between, logged, leased and limited as any card.
//!
//! * The card is `cloud` (config.rs): never probed, switched, polled or picked for the plain
//!   `/` pool, and its raw API (with the router's key) is never passed through.
//! * A model is its own name, unless a local deployment has it already: then `<id>/<model>`
//!   (a cloud model never takes a local one's name, so nobody pays by surprise).
//! * Anthropic is used through its OpenAI-compatible endpoint (`/v1/chat/completions`).
//! * The key is the secret's file (or environment variable), read when the snapshot is made
//!   (`Snapshot::read_cloud_keys`); it never appears in router.json, `/status` or a log.

use serde_json::{Map, json};

use crate::config::{Deployment, RouterConfig, Upstream};
use crate::control::schema::{ControlConfig, UpstreamDef, UpstreamKind};

pub const CARD_PREFIX: &str = "cloud-";
pub const ENGINE_PREFIX: &str = "cloud-";
/// Concurrent requests when `limits.concurrency` is not set.
pub const DEFAULT_LANES: u32 = 8;

pub fn card_of(id: &str) -> String {
    format!("{CARD_PREFIX}{id}")
}

/// An OpenAI-style base URL (`https://api.openai.com/v1`) as the root the gateway adds
/// `/v1/chat/completions` to.
pub fn root_of(base: &str) -> String {
    let b = base.trim().trim_end_matches('/');
    b.strip_suffix("/v1").unwrap_or(b).to_string()
}

/// Whether an upstream is a Cloud provider the gateway routes.
pub fn routed(u: &UpstreamDef) -> bool {
    u.enabled
        && matches!(u.kind, UpstreamKind::Openai | UpstreamKind::Anthropic)
        && !u.models.is_empty()
        && (u.base_url.starts_with("https://") || u.base_url.starts_with("http://"))
}

fn engine_of(kind: UpstreamKind) -> String {
    match kind {
        UpstreamKind::Anthropic => format!("{ENGINE_PREFIX}anthropic"),
        _ => format!("{ENGINE_PREFIX}openai"),
    }
}

/// The secret a key reference names: its file, else its environment variable.
fn key_source(c: &ControlConfig, r: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(s) = r
        .and_then(|r| r.strip_prefix("secret:"))
        .and_then(|id| c.secrets.get(id))
    else {
        return (None, None);
    };
    (s.file.clone(), s.env.clone())
}

/// Add the Cloud providers' cards and deployments to a gateway config.
pub fn expand(c: &ControlConfig, rc: &mut RouterConfig) {
    for (id, u) in c.upstreams.iter().filter(|(_, u)| routed(u)) {
        let card = card_of(id);
        if rc.upstreams.get(&card).is_some_and(|x| !x.cloud) {
            tracing::warn!("cloud upstream {id}: card {card} is already a real card; skipped");
            continue;
        }
        let (key_file, key_env) =
            key_source(c, u.key.as_deref().or(u.keys.first().map(String::as_str)));
        let engine = engine_of(u.kind);
        rc.upstreams.insert(
            card.clone(),
            Upstream {
                url: root_of(&u.base_url),
                engine: engine.clone(),
                served_id: String::new(),
                lanes: u.limits.concurrency.unwrap_or(DEFAULT_LANES).max(1),
                key_file,
                online: true,
                catalog_model: None,
                held: false,
                cloud: true,
                key_env,
            },
        );
        for m in u.models.iter().map(|m| m.trim()).filter(|m| !m.is_empty()) {
            let mine =
                |d: &Deployment| d.cards.len() == 1 && d.cards[0] == card && d.served_id == m;
            if rc.deployments.iter().any(mine) {
                continue;
            }
            let name = if rc.deployments.iter().any(|d| d.name == m) {
                format!("{id}/{m}")
            } else {
                m.to_string()
            };
            let mut mi = Map::new();
            mi.insert("engine".into(), json!(engine));
            mi.insert("cloud".into(), json!(true));
            mi.insert("provider".into(), json!(id));
            if let Some(p) = u.prices.get(m) {
                // LiteLLM's names, per token (the toml says per million)
                mi.insert("input_cost_per_token".into(), json!(p.input / 1e6));
                mi.insert("output_cost_per_token".into(), json!(p.output / 1e6));
            }
            rc.deployments.push(Deployment {
                name,
                cards: vec![card.clone()],
                served_id: m.to_string(),
                model_info: mi,
                ..Deployment::default()
            });
        }
        if !rc.on_demand.exclude_cards.contains(&card) {
            rc.on_demand.exclude_cards.push(card);
        }
    }
}

/// A provider id: lower-case letters, digits, `-` and `_` (it names a card and a key file).
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// The providers for the admin pages' Cloud group: never a key, only whether one is readable.
pub fn view(c: &ControlConfig) -> serde_json::Value {
    let list: Vec<serde_json::Value> = c
        .upstreams
        .iter()
        .filter(|(_, u)| matches!(u.kind, UpstreamKind::Openai | UpstreamKind::Anthropic))
        .map(|(id, u)| {
            let r = u.key.as_deref().or(u.keys.first().map(String::as_str));
            let key_set = r
                .and_then(|r| crate::control_api::resolve_secret(c, r))
                .is_some_and(|k| !k.iter().all(u8::is_ascii_whitespace));
            json!({
                "id": id,
                "kind": match u.kind { UpstreamKind::Anthropic => "anthropic", _ => "openai" },
                "baseUrl": u.base_url,
                "keyRef": r,
                "keySet": key_set,
                "models": u.models,
                "enabled": u.enabled,
                "concurrency": u.limits.concurrency,
                "card": card_of(id),
                "routed": routed(u),
            })
        })
        .collect();
    json!(list)
}

#[cfg(test)]
#[path = "cloud_tests.rs"]
mod tests;
