//! The control plane (ROUTER-CONFIG.md): the configuration (`router.toml`), the runtime state
//! store (`router.db`), command execution on GPU hosts (local and forced-command SSH), engine
//! drivers and the engine lifecycle. Everything here is behind `control.enabled` (off by
//! default): with it off the router is the data plane of ROUTER.md.
//!
//! Module map (owners in brackets while three agents build it):
//! - [`schema`], [`load`], [`validate`], [`edit`], [`template`]: the config (C1).
//! - [`store`]: `router.db` (core tables; other parts add their own with `migrate_part`).
//! - [`exec`], [`ssh`], [`hostctl`], [`builtins`], [`telemetry`]: execution (C3).
//! - [`driver`], [`drivers`], [`resolve`], [`lifecycle`], [`manager`]: engines (C4).
//! - [`import`]: the importer from DeepThought's files (C2).

pub mod browse;
pub mod builtins;
pub mod caps;
pub mod cell;
pub mod cloud;
pub mod downloads;
pub mod driver;
pub mod drivers;
pub mod engine_store;
pub mod exec;
pub mod fetch;
pub mod hf;
pub mod host;
pub mod hostctl;
pub mod hostd;
pub mod import;
pub mod inventory;
pub mod lifecycle;
pub mod load;
pub mod packages;
pub mod reconcile;
pub mod residence;
pub mod resolve;
pub mod schema;
pub mod ssh;
pub mod stage;
pub mod standing;
pub mod startup;
pub mod store;
pub mod telemetry;
pub mod template;
pub mod validate;

/// The config a card's commands are rendered with on its satellite VM `site` (phase 1b, VM
/// engine hosts): the satellite's `cpus` for the card and, unless `keep_mems`, no profile
/// `mems` (the VM's NUMA nodes are not the host's). `None` when `site` is not the card's
/// satellite (render with the config as it is).
pub fn satellite_view(
    c: &schema::ControlConfig,
    card: &str,
    site: &str,
) -> Option<schema::ControlConfig> {
    let sat = c.cards.get(card)?.satellite.clone()?;
    if sat.server != site {
        return None;
    }
    let mut v = c.clone();
    if let Some(x) = v.cards.get_mut(card) {
        x.cpus = sat.cpus.clone();
    }
    if !sat.keep_mems {
        for e in v.engines.values_mut() {
            for p in e.profiles.values_mut() {
                p.mems = None;
            }
        }
    }
    Some(v)
}

/// Cards observed in their satellite VM now, with the host the data plane reaches them at
/// (phase 1b). Written by the executor host's telemetry poll, read by the overlay (which
/// rewrites those cards' upstream host). Process-wide: one orchestrator per router.
static SATELLITE_SITES: std::sync::RwLock<std::collections::BTreeMap<String, String>> =
    std::sync::RwLock::new(std::collections::BTreeMap::new());

/// Record where `card` is: `Some(host)` in its satellite, `None` on its own server. Returns
/// true when that changed.
pub fn set_satellite_site(card: &str, host: Option<String>) -> bool {
    let mut g = SATELLITE_SITES.write().unwrap_or_else(|e| e.into_inner());
    let before = g.get(card).cloned();
    match &host {
        Some(h) => g.insert(card.to_string(), h.clone()),
        None => g.remove(card),
    };
    before != host
}

/// The host `card` is reached at while it is in its satellite VM.
pub fn satellite_host(card: &str) -> Option<String> {
    SATELLITE_SITES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(card)
        .cloned()
}

/// `url` with its host replaced (scheme, port and path kept).
pub fn with_host(url: &str, host: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let port = match hostport.rsplit_once(':') {
        Some((_, p)) if p.chars().all(|c| c.is_ascii_digit()) => format!(":{p}"),
        _ => String::new(),
    };
    format!("{scheme}://{host}{port}{path}")
}

#[cfg(test)]
mod satellite_tests {
    #[test]
    fn with_host_keeps_scheme_port_and_path() {
        assert_eq!(
            super::with_host("http://127.0.0.1:8096/v1", "10.77.0.11"),
            "http://10.77.0.11:8096/v1"
        );
        assert_eq!(super::with_host("http://h", "x"), "http://x");
    }
}

#[cfg(test)]
mod layouts_v2_tests;
