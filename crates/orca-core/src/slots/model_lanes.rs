//! Lanes per model in router mode (LAYOUTS-V2.md 9.2): the router's slot registry
//! (`/slots/...`, the pig-slots protocol [`super::HttpSlotRegistry`] speaks) holds one slot per
//! lane of every card (`A1`, `B1`, ...), and each card serves one model. A model's lanes are the
//! slots of the cards that serve it now, so an agent leases a lane of *its own* model through a
//! [`SlotAllocator`] configured with just those cards: the same fair placement, sticky copies,
//! heavy task and "waiting for slot" as agents on the session's model, over the shared registry.
//!
//! Requests then go to the router as usual, carrying the lease key (`x-abhoth-slot-key`), and
//! the router's lease-aware placement sends them to the leased card.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;

use super::allocator::{AllocatorOptions, SlotAllocator};
use super::registry::{SlotHealthProbe, SlotRegistry};
use crate::config::{SlotCopyConfig, SlotsConfig};

/// The router's registry: `{router root}/slots`.
pub const SLOTS_PATH: &str = "/slots";
/// Header that names the lease a request belongs to (router placement, ROUTER-CONFIG.md 8).
pub const SLOT_KEY_HEADER: &str = "x-abhoth-slot-key";
/// How long a registry call may take.
pub const REGISTRY_TIMEOUT: Duration = Duration::from_millis(1500);

/// The registry's slot names -> lanes per card: `A1`, `A2`, `B1` -> A: 2, B: 1 (a slot's card is
/// its first letter, as the registry says).
pub fn lanes_by_card(slots: &[String]) -> BTreeMap<String, i32> {
    let mut out: BTreeMap<String, i32> = BTreeMap::new();
    for s in slots {
        let card: String = s.trim().chars().take(1).collect();
        if !card.is_empty() {
            *out.entry(card.to_uppercase()).or_default() += 1;
        }
    }
    out
}

/// The lanes of a model on `cards` (the cards that serve it now), in that order: each card with
/// its slots in the registry. Cards with no slot there are left out.
pub fn model_lanes(cards: &[String], slots: &[String]) -> Vec<(String, i32)> {
    let lanes = lanes_by_card(slots);
    let mut out: Vec<(String, i32)> = Vec::new();
    for c in cards {
        let c = c.trim().to_uppercase();
        if let Some(n) = lanes.get(&c).copied().filter(|n| *n > 0)
            && !out.iter().any(|(x, _)| *x == c)
        {
            out.push((c, n));
        }
    }
    out
}

/// The slots settings of one model's lanes: one copy per card, as many slots as its lanes. Any
/// number of agents may share a card (its lanes limit them), and nothing is released for
/// idleness (an agent holds its lane for its whole run).
pub fn lanes_config(
    model: &str,
    lanes: &[(String, i32)],
    router_url: &str,
    registry_url: Option<&str>,
) -> SlotsConfig {
    SlotsConfig {
        enabled: true,
        registry_url: registry_url.map(str::to_string),
        model: Some(model.to_string()),
        copies: lanes
            .iter()
            .map(|(card, n)| SlotCopyConfig {
                name: card.clone(),
                base_url: router_url.to_string(),
                slots: (*n).max(1),
                model: Some(model.to_string()),
                ..SlotCopyConfig::default()
            })
            .collect(),
        whole_copy_per_agent: false,
        agents_per_copy: 0,
        // The Lead holds no lane here (its requests are the router's to place), so a tie
        // between cards goes to the first, not away from a Lead card.
        lead_copy: Some(String::new()),
        idle_release_minutes: 0,
        registry_timeout_ms: REGISTRY_TIMEOUT.as_millis() as i32,
        ..SlotsConfig::default()
    }
}

/// The router's cards answer for themselves (the router places a request elsewhere when the
/// leased card is down), so every card counts as up.
pub struct RouterCardsUp;

#[async_trait]
impl SlotHealthProbe for RouterCardsUp {
    async fn is_healthy(&self, _copy: &str) -> bool {
        true
    }
}

/// An allocator for one model's lanes over `registry` (the router's; `None` = local only) and
/// `local` (used while the registry can't be reached).
pub fn model_allocator(
    config: SlotsConfig,
    registry: Option<Arc<dyn SlotRegistry>>,
    local: Arc<dyn SlotRegistry>,
    options: AllocatorOptions,
) -> Arc<SlotAllocator> {
    SlotAllocator::new(
        config,
        registry,
        local,
        Arc::new(RouterCardsUp),
        AllocatorOptions {
            only_configured_copies: true,
            ..options
        },
    )
}

/// `GET {router}/slots/list` -> the slot names in force (the active layout's lanes).
pub async fn fetch_slot_names(
    router_url: &str,
    http: &reqwest::Client,
) -> Result<Vec<String>, String> {
    let root = crate::router_mode::root_of(router_url);
    let r = http
        .get(format!("{root}{SLOTS_PATH}/list"))
        .timeout(REGISTRY_TIMEOUT)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = r.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("the router's slot registry answered {status}"));
    }
    let v: Value = r.json().await.map_err(|e| e.to_string())?;
    Ok(slot_names_of(&v))
}

/// The slot names of a `/list` answer, in its order.
pub fn slot_names_of(v: &Value) -> Vec<String> {
    v.get("slots")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_models_lanes_are_its_cards_slots() {
        let slots: Vec<String> = ["A1", "A2", "B1", "C1"].map(String::from).to_vec();
        assert_eq!(
            lanes_by_card(&slots),
            BTreeMap::from([("A".into(), 2), ("B".into(), 1), ("C".into(), 1)])
        );
        let cards = ["B".to_string(), "a".into(), "D".into()];
        assert_eq!(
            model_lanes(&cards, &slots),
            [("B".to_string(), 1), ("A".to_string(), 2)]
        );
        let c = lanes_config(
            "glimmer",
            &model_lanes(&cards, &slots),
            "http://r:8010/v1",
            None,
        );
        assert_eq!(c.copies.len(), 2);
        assert_eq!(c.copies[1].slots, 2);
        assert!(!c.whole_copy_per_agent);
        assert_eq!(c.agents_per_copy, 0);
        assert_eq!(
            slot_names_of(&json!({"slots": {"A1": null, "B1": {"key": "x"}}})),
            ["A1", "B1"]
        );
    }
}
