//! Atomic hot reload of `router.json` (ROUTER.md 4.3): a watcher (every 2 s, mtime + size, as
//! effort_hook) and `POST /admin/reload`. A half-written or invalid file keeps the old snapshot
//! and `/status` shows `configError`.

use std::sync::Arc;
use std::time::Duration;

use crate::config::{FileSig, Snapshot};
use crate::state::AppState;

/// Reload now. Ok(message) when swapped or unchanged.
pub fn reload_now(st: &Arc<AppState>) -> Result<String, String> {
    let Some(path) = st.config_path.clone() else {
        return Err("no config file (started without --config)".into());
    };
    match Snapshot::load(&path) {
        Ok(s) => {
            let rev = s.config.rev.clone();
            st.swap(s);
            tracing::info!("router: config reloaded (rev {rev})");
            Ok(format!("reloaded rev {rev}"))
        }
        Err(e) => {
            tracing::warn!("router: config reload failed, keeping the old one: {e}");
            *st.config_error.lock().unwrap() = Some(e.clone());
            Err(e)
        }
    }
}

/// Watch the control config (`router.toml` / `sothoth.toml`) too: a hand edit is read again
/// (the standing and media engines, the bridges and the overlay follow the loaded file), and
/// once a new revision is loaded (a hand edit or an admin save) the overlay is applied again,
/// so routes and cloud providers change without a restart. Invalid files keep the old one.
pub async fn watch_control(st: Arc<AppState>, every: Duration) {
    let Some(cp) = st.control.get().cloned() else {
        return;
    };
    let doc = cp.backend.config();
    let path = std::path::PathBuf::from(&doc.path);
    let mut sig = FileSig::of(&path);
    let mut rev = doc.rev;
    loop {
        tokio::time::sleep(every).await;
        let now = FileSig::of(&path);
        if now.is_some() && now != sig {
            sig = now;
            cp.backend.reload_from_disk();
        }
        let loaded = cp.backend.config().rev;
        if loaded != rev {
            rev = loaded;
            st.reapply_overlay();
            tracing::info!("router: control config rev {rev} applied (routes, cloud providers)");
        }
    }
}

/// One line about the config in force: names, on-demand, what each card is asked for.
pub fn summary(st: &AppState) -> String {
    let s = st.snapshot();
    let cards: Vec<String> = s
        .config
        .upstreams
        .iter()
        .filter(|(_, u)| !u.cloud && !u.served_id.is_empty())
        .map(|(k, u)| format!("{k}={}", u.served_id))
        .collect();
    format!(
        "{} names, on-demand {}, cards {}",
        s.config.deployments.len(),
        if s.config.on_demand.enabled {
            "on"
        } else {
            "off"
        },
        cards.join(" ")
    )
}

/// With the control plane: `router.json` read again (as `POST /admin/reload` does) 15 s,
/// 60 s and 180 s after the start, once the host's supervisor is up. On DeepThought the config
/// in force after a restart did not have the running layout's overlay (the cards asked for the
/// ids the file was last saved with: every chat refused until a manual reload); this heals it
/// and logs what it found, before and after.
pub async fn settle_after_start(st: Arc<AppState>) {
    let waits = [15, 45, 120].map(Duration::from_secs);
    settle(st, &waits).await;
}

/// [`settle_after_start`] with its waits (each after the one before).
pub async fn settle(st: Arc<AppState>, waits: &[Duration]) {
    for wait in waits {
        tokio::time::sleep(*wait).await;
        let before = summary(&st);
        match reload_now(&st) {
            Ok(_) => {
                let after = summary(&st);
                if after == before {
                    tracing::info!("router: start-up check: {after}");
                } else {
                    tracing::warn!(
                        "router: start-up check changed the config: was {before}; now {after}"
                    );
                }
            }
            Err(e) => tracing::warn!("router: start-up check could not read the config: {e}"),
        }
    }
}

/// Watch the config file; returns when `stop` fires.
pub async fn watch(st: Arc<AppState>, every: Duration) {
    let Some(path) = st.config_path.clone() else {
        return;
    };
    let mut last_bad: Option<FileSig> = None;
    loop {
        tokio::time::sleep(every).await;
        let sig = FileSig::of(&path);
        if sig.is_none() || sig == st.snapshot().sig || sig == last_bad {
            continue;
        }
        if reload_now(&st).is_err() {
            last_bad = sig;
        } else {
            last_bad = None;
        }
    }
}
