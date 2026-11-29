//! The local Sothoth (LOCAL-ENGINES.md section 4, D156 phase 6): with no router server, the
//! host runs a Sothoth of its own over this PC's inventory (This PC, Cloud and unmanaged URLs),
//! and the agent's Local Engines connection goes through it: the same placement, failover,
//! `x-abhoth-prefer`, media adapters and request log a real router has.
//!
//! The host (orca-cli's machine) starts it and registers it here ([`set`]); the session's config
//! then gets a runtime-only overlay ([`overrides`]) that points the connection at it as a router.
//! Nothing here is ever written to config.json: the stored connection stays blank ("Local
//! Engines"), which older versions read as their OpenAI-compatible server mode.
//!
//! It listens on loopback only, and every call needs the process's own key ([`Embedded::key`],
//! made at start, kept in memory, never written): other programs on this PC can't use the
//! Cloud keys or edit anything through it.

use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

/// A running local Sothoth.
#[derive(Debug, Clone, PartialEq)]
pub struct Embedded {
    /// Its OpenAI base URL (`http://127.0.0.1:<port>/v1`).
    pub base: String,
    /// The key every call carries (a bearer token; this process's, random).
    pub key: String,
}

impl Embedded {
    /// The root (`http://127.0.0.1:<port>`).
    pub fn root(&self) -> String {
        crate::router_mode::root_of(&self.base)
    }
}

fn slot() -> &'static RwLock<Option<Embedded>> {
    static S: OnceLock<RwLock<Option<Embedded>>> = OnceLock::new();
    S.get_or_init(|| RwLock::new(None))
}

/// Register the host's local Sothoth (replaces an earlier one).
pub fn set(e: Embedded) {
    *slot().write().unwrap() = Some(e);
}

/// It stopped (the connection went to a Sothoth Router, or the host is closing).
pub fn clear() {
    *slot().write().unwrap() = None;
}

pub fn get() -> Option<Embedded> {
    slot().read().unwrap().clone()
}

/// Whether `base` (an OpenAI base URL) is the local Sothoth's.
pub fn is_local_base(base: &str) -> bool {
    get().is_some_and(|e| same_base(&e.base, base))
}

fn same_base(a: &str, b: &str) -> bool {
    a.trim().trim_end_matches('/') == b.trim().trim_end_matches('/')
}

/// Wait up to `limit` for the host to start it (a session made at start-up, before the host's
/// machine is open). `None` when it did not come.
pub async fn wait(limit: Duration) -> Option<Embedded> {
    let until = Instant::now() + limit;
    loop {
        if let Some(e) = get() {
            return Some(e);
        }
        if Instant::now() >= until {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The overlay that sends a Local Engines session through `e`: router mode on its URL with its
/// key, for this process only (the session never saves these paths). Empty when the config is
/// already in router mode, or when a profile or mode chose the LLM server itself
/// (`overlay_paths` has `lmStudio.baseUrl`): that choice is kept, as before.
pub fn overrides(
    lm: &crate::config::LmStudioConfig,
    overlay_paths: &[String],
    e: &Embedded,
) -> Vec<(String, serde_json::Value)> {
    if lm.is_router()
        || overlay_paths
            .iter()
            .any(|p| p == "lmStudio" || p == "lmStudio.baseUrl")
    {
        return Vec::new();
    }
    use serde_json::json;
    vec![
        ("lmStudio.connection".into(), json!("router")),
        ("lmStudio.baseUrl".into(), json!(e.base)),
        ("lmStudio.apiKey".into(), json!(e.key)),
        ("lmStudio.apiKeyEnv".into(), serde_json::Value::Null),
        ("lmStudio.provider".into(), serde_json::Value::Null),
    ]
}

/// Put the local Sothoth over a Local Engines config (when it runs): [`overrides`] through
/// [`crate::config::ConfigManager::apply_router`], then the router's model metadata as router
/// mode has it. Returns notices; nothing when it does not run or does not apply.
pub async fn apply(
    manager: &mut crate::config::ConfigManager,
    http: &reqwest::Client,
    wait_for: Duration,
) -> Vec<String> {
    if manager.config.lm_studio.is_router() {
        return Vec::new();
    }
    let Some(e) = (match get() {
        Some(e) => Some(e),
        None if !wait_for.is_zero() => wait(wait_for).await,
        None => None,
    }) else {
        return Vec::new();
    };
    let ov = overrides(&manager.config.lm_studio, manager.overlay_paths(), &e);
    if ov.is_empty() {
        return Vec::new();
    }
    if let Err(err) = manager.apply_router(&ov) {
        return vec![format!(
            "Local Engines: the local Sothoth was not applied: {err}"
        )];
    }
    crate::router_mode::apply(manager, http).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_overlay_points_a_local_engines_config_at_it_and_leaves_router_mode_alone() {
        let e = Embedded {
            base: "http://127.0.0.1:4321/v1".into(),
            key: "local-key".into(),
        };
        let lm = crate::config::LmStudioConfig {
            base_url: "http://127.0.0.1:1234/v1".into(),
            api_key_env: Some("SOME_KEY".into()),
            ..Default::default()
        };
        let ov = overrides(&lm, &[], &e);
        let get = |k: &str| ov.iter().find(|(p, _)| p == k).map(|(_, v)| v.clone());
        assert_eq!(get("lmStudio.connection").unwrap(), "router");
        assert_eq!(get("lmStudio.baseUrl").unwrap(), "http://127.0.0.1:4321/v1");
        assert_eq!(get("lmStudio.apiKey").unwrap(), "local-key");
        assert!(get("lmStudio.apiKeyEnv").unwrap().is_null());
        // a profile that chose its own server keeps it
        assert!(overrides(&lm, &["lmStudio.baseUrl".into()], &e).is_empty());
        let router = crate::config::LmStudioConfig {
            connection: Some("router".into()),
            ..Default::default()
        };
        assert!(overrides(&router, &[], &e).is_empty());
        assert!(same_base("http://h:1/v1/", "http://h:1/v1"));
    }

    #[tokio::test]
    async fn applied_through_the_manager_it_is_never_saved() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("config.json"),
            r#"{"lmStudio": {"baseUrl": "http://127.0.0.1:1234/v1", "apiKey": "lm-studio", "models": ["m"]}}"#,
        )
        .unwrap();
        let mut m = crate::config::ConfigManager::new(Some(d.path()));
        m.load().unwrap();
        let e = Embedded {
            base: "http://127.0.0.1:9/v1".into(),
            key: "k".into(),
        };
        let ov = overrides(&m.config.lm_studio, m.overlay_paths(), &e);
        m.apply_router(&ov).unwrap();
        assert!(m.config.lm_studio.is_router());
        assert_eq!(m.config.lm_studio.base_url, "http://127.0.0.1:9/v1");
        let saved = m.serialize_for_save().unwrap();
        assert!(saved.contains("http://127.0.0.1:1234/v1"), "{saved}");
        assert!(!saved.contains("127.0.0.1:9"), "{saved}");
        assert!(!saved.contains("\"connection\""), "{saved}");
    }
}
