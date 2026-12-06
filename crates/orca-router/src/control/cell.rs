//! Hot reload of the control config (ROUTER-CONFIG.md 4.9, D-RC3).
//!
//! - [`ConfigCell`]: the config every part of a running control plane reads at the moment of
//!   use (the switch and card-start path, the host side and its satellites, reconcile, the
//!   shim). A reload swaps it; a switch already running keeps the snapshot it started with.
//! - [`DefBook`] (`card-defs.json`): what the router last started on each card, as the spec,
//!   the container label and a fingerprint of the rendered start commands. A reload never
//!   restarts anything: a card whose running definition differs from what the active layout
//!   renders now is **drift**, shown with a plan and applied only by an admin (a switch to the
//!   same layout name, or the card offline and online).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::schema::ControlConfig;
use crate::switch::CardSpec;

/// The control config as last loaded (a swappable handle, cheap to clone).
#[derive(Clone)]
pub struct ConfigCell(Arc<RwLock<Arc<ControlConfig>>>);

impl ConfigCell {
    pub fn new(c: Arc<ControlConfig>) -> Self {
        ConfigCell(Arc::new(RwLock::new(c)))
    }

    /// The config now (read at the moment of use; never keep it across a wait).
    pub fn get(&self) -> Arc<ControlConfig> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set(&self, c: Arc<ControlConfig>) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = c;
    }
}

/// What the router started on a card.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DefEntry {
    pub spec: CardSpec,
    /// The container's spec label as rendered at the start (how it is recognised later, even
    /// once the config no longer renders that label).
    #[serde(default)]
    pub label: Value,
    /// Fingerprint of the start commands (their allowlist ids: they hash the command text).
    pub def: String,
    /// The start commands' text, secrets scrubbed (to say what changed).
    #[serde(default)]
    pub words: Vec<String>,
    /// Epoch ms.
    #[serde(default)]
    pub at: i64,
}

/// A card whose running definition differs from what the active layout renders now.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Drift {
    pub card: String,
    /// "engine/profile/model" before and after.
    pub before: String,
    pub after: String,
    /// What changed, short ("--max-context 131072 -> 262144", "profile x -> y").
    pub reason: String,
}

/// `card-defs.json`: card -> [`DefEntry`].
#[derive(Default)]
pub struct DefBook {
    file: Option<PathBuf>,
    entries: Mutex<BTreeMap<String, DefEntry>>,
}

impl DefBook {
    pub fn open(file: Option<PathBuf>) -> Self {
        let entries = file
            .as_ref()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        DefBook {
            file,
            entries: Mutex::new(entries),
        }
    }

    pub fn get(&self, card: &str) -> Option<DefEntry> {
        self.lock().get(card).cloned()
    }

    pub fn set(&self, card: &str, e: DefEntry) {
        let snapshot = {
            let mut g = self.lock();
            g.insert(card.to_string(), e);
            g.clone()
        };
        if let Some(f) = &self.file {
            let tmp = f.with_extension("json.tmp");
            let ok = serde_json::to_string_pretty(&snapshot)
                .ok()
                .and_then(|t| std::fs::write(&tmp, t).ok())
                .and_then(|_| std::fs::rename(&tmp, f).ok());
            if ok.is_none() {
                tracing::warn!("{}: could not be written", f.display());
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, DefEntry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The fingerprint of a card's start commands (their ids hash their text).
pub fn fingerprint(ids: &[String]) -> String {
    ids.join(" ")
}

/// What changed between two renderings of a card's start commands, short: the words only one
/// side has (`- old` / `+ new`), at most `max` characters.
pub fn word_diff(before: &[String], after: &[String], max: usize) -> String {
    let split = |v: &[String]| -> Vec<String> {
        v.iter()
            .flat_map(|t| t.split_whitespace().map(str::to_string).collect::<Vec<_>>())
            .collect()
    };
    let (b, a) = (split(before), split(after));
    let gone: Vec<&String> = b.iter().filter(|w| !a.contains(w)).collect();
    let new: Vec<&String> = a.iter().filter(|w| !b.contains(w)).collect();
    let mut out = Vec::new();
    if !gone.is_empty() {
        out.push(format!(
            "- {}",
            gone.iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }
    if !new.is_empty() {
        out.push(format!(
            "+ {}",
            new.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" ")
        ));
    }
    let s = if out.is_empty() {
        "the start commands changed".to_string()
    } else {
        out.join("; ")
    };
    if s.chars().count() > max {
        format!("{}…", s.chars().take(max).collect::<String>())
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cell_swaps_what_every_reader_sees() {
        let c = ConfigCell::new(Arc::new(ControlConfig::default()));
        let other = c.clone();
        let mut next = ControlConfig::default();
        next.router.state_dir = "/elsewhere".into();
        c.set(Arc::new(next));
        assert_eq!(other.get().router.state_dir, "/elsewhere");
    }

    #[test]
    fn the_book_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("card-defs.json");
        let b = DefBook::open(Some(f.clone()));
        let e = DefEntry {
            spec: CardSpec::new("ninfer", "1card", "m", 1),
            label: serde_json::json!({"engine": "ninfer"}),
            def: "docker-run:ninfer:A:abc".into(),
            words: vec!["docker run x".into()],
            at: 1,
        };
        b.set("A", e.clone());
        assert_eq!(DefBook::open(Some(f)).get("A"), Some(e));
    }

    #[test]
    fn word_diff_names_the_changed_words() {
        let b = vec!["run --max-context 131072 --vision".to_string()];
        let a = vec!["run --max-context 262144 --vision".to_string()];
        assert_eq!(word_diff(&b, &a, 200), "- 131072; + 262144");
        assert_eq!(word_diff(&b, &b, 200), "the start commands changed");
        assert!(word_diff(&b, &a, 5).ends_with('…'));
    }
}
