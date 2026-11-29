//! Project overrides (D157): every setting is global; a project overrides only the few that
//! belong to a project (its model, agent mode, engine, approvals, and what other features
//! register, such as tool sets), and the settings page lists what it overrides in one short
//! "This project" list.
//!
//! * The registry ([`register`], [`overridable`]) says which keys a project may override and
//!   why; a feature adds its own with [`register`] (a [`Backing::Value`] it reads back with
//!   [`OverrideStore::value`]).
//! * The engine, the inference profile and the mode keep their own files
//!   (`project-engines.json`, `project-profiles.json`, `project-modes.json`), as older versions
//!   read them; config settings and registered values go in `project-overrides.json`.
//! * A stored value for a key that is not (or no longer) overridable is never applied. On load
//!   it is dropped when it equals the global value, else kept as a dormant entry (still in the
//!   file under its old key, so an older version reads it) that the page lists once under
//!   "Settings this project used to override" with Make global or Discard.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where an override is kept and how it reaches the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Backing {
    /// The agent engine (`project-engines.json`).
    Engine,
    /// The inference profile (`project-profiles.json`): the models a project runs on.
    Profile,
    /// The agent mode (`project-modes.json`).
    Mode,
    /// A config setting (its schema key): applied to the project's session on top of the global
    /// config, never saved to config.json.
    Setting,
    /// A value a feature reads itself (e.g. the tool set).
    Value,
}

/// A key a project may override.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Overridable {
    pub key: String,
    pub label: String,
    /// Why it belongs to a project (shown as the button's hint, and in the design doc).
    pub why: String,
    /// The settings tab it is on, for the list's links.
    pub tab: String,
    pub backing: Backing,
}

impl Overridable {
    pub fn new(key: &str, label: &str, why: &str, tab: &str, backing: Backing) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            why: why.into(),
            tab: tab.into(),
            backing,
        }
    }
}

const APPROVALS_WHY: &str = "How much runs without asking depends on the project: a scratch folder can allow more than a production repo.";

fn builtins() -> Vec<Overridable> {
    vec![
        Overridable::new(
            "engine",
            "Agent engine",
            "Which agent runs a project's turns (built-in, Claude Code, Codex) is a per-project choice, as in the chat footer.",
            "agent",
            Backing::Engine,
        ),
        Overridable::new(
            "profile",
            "Model (inference profile)",
            "Projects need different models: a big coder for one repo, a fast model for notes. The chat footer picks it per project.",
            "general",
            Backing::Profile,
        ),
        Overridable::new(
            "lmStudio.models",
            "Model",
            "Without inference profiles, the model a project's session asks for.",
            "connection",
            Backing::Setting,
        ),
        Overridable::new(
            "mode",
            "Agent mode",
            "Plan, code or review depends on the work in that project, not on the machine.",
            "agent",
            Backing::Mode,
        ),
        Overridable::new(
            "permissions.autoApproveReadOnly",
            "Approve read-only tools",
            APPROVALS_WHY,
            "agent",
            Backing::Setting,
        ),
        Overridable::new(
            "permissions.autoApproveModerate",
            "Approve moderate tools",
            APPROVALS_WHY,
            "agent",
            Backing::Setting,
        ),
        Overridable::new(
            "permissions.autoApproveAll",
            "Approve every tool",
            APPROVALS_WHY,
            "agent",
            Backing::Setting,
        ),
        Overridable::new(
            "permissions.alwaysApprove",
            "Always-approved tools",
            APPROVALS_WHY,
            "agent",
            Backing::Setting,
        ),
    ]
}

static REGISTRY: LazyLock<RwLock<Vec<Overridable>>> = LazyLock::new(|| RwLock::new(builtins()));

/// Make a key overridable per project (a feature's own, e.g. `toolSet`); the same key again
/// replaces it.
pub fn register(o: Overridable) {
    let mut r = REGISTRY.write().unwrap_or_else(|e| e.into_inner());
    if let Some(x) = r.iter_mut().find(|x| x.key == o.key) {
        *x = o;
    } else {
        r.push(o);
    }
}

/// The keys a project may override, in the order the page lists them.
pub fn overridable() -> Vec<Overridable> {
    REGISTRY.read().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn find(key: &str) -> Option<Overridable> {
    overridable().into_iter().find(|o| o.key == key)
}

/// One project's entry in `project-overrides.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectOverrides {
    /// Key → value: config settings and registered values. Keys that are not overridable stay
    /// here (an older version reads them) and are listed as dormant.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, Value>,
}

impl ProjectOverrides {
    /// The `Setting` overrides, for the session.
    pub fn applied(&self) -> BTreeMap<String, Value> {
        let reg = overridable();
        self.settings
            .iter()
            .filter(|(k, _)| {
                reg.iter()
                    .any(|o| &o.key == *k && o.backing == Backing::Setting)
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// Entries for keys a project may not override.
    pub fn dormant(&self) -> BTreeMap<String, Value> {
        let reg = overridable();
        self.settings
            .iter()
            .filter(|(k, _)| !reg.iter().any(|o| &o.key == *k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

/// `project-overrides.json` next to `projects.json`: project id → its overrides.
pub struct OverrideStore {
    file: PathBuf,
    lock: Mutex<()>,
}

impl OverrideStore {
    pub fn new(dir: &Path) -> Self {
        Self {
            file: dir.join("project-overrides.json"),
            lock: Mutex::new(()),
        }
    }

    pub fn get(&self, pid: &str) -> ProjectOverrides {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.load().remove(pid).unwrap_or_default()
    }

    /// A registered value (`Backing::Value`), e.g. the project's tool set.
    pub fn value(&self, pid: &str, key: &str) -> Option<Value> {
        self.get(pid).settings.get(key).cloned()
    }

    /// Set (`Some`) or clear (`None`) one key; the project's entry after it.
    pub fn set(&self, pid: &str, key: &str, value: Option<Value>) -> ProjectOverrides {
        self.update(pid, |p| match value {
            Some(v) => {
                p.settings.insert(key.into(), v);
            }
            None => {
                p.settings.remove(key);
            }
        })
    }

    pub fn remove(&self, pid: &str) {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.load();
        if all.remove(pid).is_some() {
            self.save(&all);
        }
    }

    /// Drop the dormant entries equal to the global value (`global`: a key's value in
    /// config.json, `None` when unknown); the ones that differ are kept. Done when the page
    /// asks for a project's overrides, so a value that only matched later is dropped too.
    pub fn settle(&self, pid: &str, global: impl Fn(&str) -> Option<Value>) -> ProjectOverrides {
        self.update(pid, |p| {
            for (k, v) in p.dormant() {
                if global(&k).is_some_and(|g| same(&g, &v)) {
                    p.settings.remove(&k);
                }
            }
        })
    }

    fn update(&self, pid: &str, f: impl FnOnce(&mut ProjectOverrides)) -> ProjectOverrides {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.load();
        let mut p = all.get(pid).cloned().unwrap_or_default();
        let before = p.clone();
        f(&mut p);
        if p != before {
            if p == ProjectOverrides::default() {
                all.remove(pid);
            } else {
                all.insert(pid.into(), p.clone());
            }
            self.save(&all);
        }
        p
    }

    fn load(&self) -> BTreeMap<String, ProjectOverrides> {
        std::fs::read_to_string(&self.file)
            .ok()
            .and_then(|t| serde_json::from_str(t.trim_start_matches('\u{feff}')).ok())
            .unwrap_or_default()
    }

    fn save(&self, all: &BTreeMap<String, ProjectOverrides>) {
        if let Some(dir) = self.file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = PathBuf::from(format!("{}.tmp", self.file.display()));
        let text = serde_json::to_string_pretty(all).unwrap_or_default();
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &self.file);
        }
    }
}

/// Equal as settings: numbers by value, text ignoring case, lists item by item.
pub fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::String(x), Value::String(y)) => x.eq_ignore_ascii_case(y),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same(a, b))
        }
        _ => a == b,
    }
}

#[cfg(test)]
#[path = "overrides_tests.rs"]
mod tests;
