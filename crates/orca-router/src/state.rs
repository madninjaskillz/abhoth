//! Shared router state: the config snapshot (swapped atomically on reload), per-card runtime
//! counters (in flight, cooling, draining) and card choice.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::config::Snapshot;
use crate::metrics::Metrics;
use crate::reqlog::RequestLog;

#[derive(Debug, Default, Clone)]
pub struct CardRt {
    pub inflight: u32,
    pub cooling_until: Option<Instant>,
    pub picks: u64,
    pub draining: bool,
    /// Last time a request started or ended here (on-demand idleness).
    pub last_busy: Option<Instant>,
    pub served: u64,
    pub failures: u64,
}

pub struct AppState {
    snap: RwLock<Arc<Snapshot>>,
    pub config_path: Option<PathBuf>,
    pub config_error: Mutex<Option<String>>,
    pub http: reqwest::Client,
    cards: Mutex<HashMap<String, CardRt>>,
    pub started: Instant,
    pub request_ids: AtomicU64,
    pub metrics: Metrics,
    pub log: RequestLog,
    pub ext: crate::Extensions,
    /// The control plane's admin API (`control.enabled`); unset = data plane only.
    pub control: std::sync::OnceLock<Arc<crate::control_api::ControlPlane>>,
    /// The admin pages and API without a running control plane (`--control` with
    /// `control.enabled = false`, D151): config editing, admin keys, sign-in; no switching.
    pub admin_only: std::sync::OnceLock<Arc<crate::control_api::ControlPlane>>,
    /// Ends a card's idle clock-down before a request goes to it (hostd `wake`, SUPERVISOR.md
    /// 6.3); unset = no host daemon.
    pub wake: std::sync::OnceLock<Arc<dyn crate::control::hostd::CardWake>>,
    /// The control plane's changes to every loaded `router.json` (on-demand settings, what
    /// the cards run now); unset = the file as it is.
    pub overlay: std::sync::OnceLock<ConfigOverlay>,
    /// The loaded file's config before the overlay: each overlay starts from it, so what one
    /// overlay narrowed (a deployment's cards while a card was starting) comes back.
    base: RwLock<crate::config::RouterConfig>,
    /// How the router names itself to clients (`/.well-known/abhoth-router`, mDNS; D149);
    /// unset = the defaults.
    pub discovery: std::sync::OnceLock<crate::discovery::Discovery>,
    /// What the online cards' engines say about their models (image input, context; D149).
    pub engine_caps: crate::discovery::caps::CapsCache,
    /// The bridges that dial `/bridge/ws` (ROUTER-MEDIA-PLAN.md 13); unset = none accepted.
    pub bridges: std::sync::OnceLock<Arc<crate::bridges::Hub>>,
    /// Nyarlathotep, the avatars (AVATARS.md): `/avatars/...` and `/admin/api/avatars/...`;
    /// unset = no avatars (no `--control`).
    pub avatars: std::sync::OnceLock<Arc<orca_avatars::Nyarlathotep>>,
}

/// Applied to each snapshot's config before it is swapped in.
pub type ConfigOverlay = Arc<dyn Fn(&mut crate::config::RouterConfig) + Send + Sync>;

impl AppState {
    pub fn new(snap: Snapshot, config_path: Option<PathBuf>) -> Arc<Self> {
        let connect = Duration::from_secs(snap.config.settings.connect_timeout_seconds.max(1));
        let http = reqwest::Client::builder()
            .connect_timeout(connect)
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(60))
            .build()
            .expect("http client");
        let log = RequestLog::open(snap.config.settings.request_log.as_deref());
        let ext = crate::Extensions::new(&snap);
        crate::control::validate::set_served_elsewhere(snap.config.served_names());
        Arc::new(Self {
            base: RwLock::new(snap.config.clone()),
            snap: RwLock::new(Arc::new(snap)),
            config_path,
            config_error: Mutex::new(None),
            http,
            cards: Mutex::new(HashMap::new()),
            started: Instant::now(),
            request_ids: AtomicU64::new(1),
            metrics: Metrics::default(),
            log,
            ext,
            control: std::sync::OnceLock::new(),
            admin_only: std::sync::OnceLock::new(),
            discovery: std::sync::OnceLock::new(),
            engine_caps: Default::default(),
            wake: std::sync::OnceLock::new(),
            overlay: std::sync::OnceLock::new(),
            bridges: std::sync::OnceLock::new(),
            avatars: std::sync::OnceLock::new(),
        })
    }

    /// What serves `/admin/api` and the admin pages: the control plane, or the admin-only
    /// plane (D151).
    pub fn admin_plane(&self) -> Option<&Arc<crate::control_api::ControlPlane>> {
        self.control.get().or_else(|| self.admin_only.get())
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.snap.read().unwrap().clone()
    }

    /// Swap in a new snapshot; requests in flight keep theirs.
    pub fn swap(&self, mut snap: Snapshot) {
        crate::control::validate::set_served_elsewhere(snap.config.served_names());
        *self.base.write().unwrap() = snap.config.clone();
        if let Some(f) = self.overlay.get() {
            f(&mut snap.config);
            snap.read_cloud_keys();
        }
        self.log.reopen(snap.config.settings.request_log.as_deref());
        *self.snap.write().unwrap() = Arc::new(snap);
        *self.config_error.lock().unwrap() = None;
    }

    /// Apply the overlay again to the config in force (after what it reflects changed).
    pub fn reapply_overlay(&self) {
        let Some(f) = self.overlay.get() else {
            return;
        };
        let mut g = self.snap.write().unwrap();
        let mut config = self.base.read().unwrap().clone();
        f(&mut config);
        let mut s = match g.with_config(config.clone()) {
            Ok(s) => s,
            Err(e) => {
                // Applied all the same, as a reload (`swap`) applies it: keeping the config
                // without the overlay sent every chat to the ids the file was last saved with
                // (`inkling-2-mini` to cards serving another model: 404 for every request).
                tracing::warn!(
                    "router: the overlaid config does not validate, applied anyway: {e}"
                );
                *self.config_error.lock().unwrap() = Some(format!("overlay: {e}"));
                g.overlaid(config)
            }
        };
        s.sig = g.sig;
        *g = Arc::new(s);
        drop(g);
        tracing::info!("router: overlay applied: {}", crate::reload::summary(self));
    }

    pub fn next_id(&self) -> u64 {
        self.request_ids.fetch_add(1, Ordering::Relaxed)
    }

    pub fn cards(&self) -> HashMap<String, CardRt> {
        self.cards.lock().unwrap().clone()
    }

    pub fn card(&self, card: &str) -> CardRt {
        self.cards
            .lock()
            .unwrap()
            .get(card)
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_draining(&self, card: &str, draining: bool) {
        self.cards
            .lock()
            .unwrap()
            .entry(card.to_string())
            .or_default()
            .draining = draining;
    }

    pub fn cool(&self, card: &str, secs: u64) {
        let mut m = self.cards.lock().unwrap();
        let c = m.entry(card.to_string()).or_default();
        c.cooling_until = Some(Instant::now() + Duration::from_secs(secs));
        c.failures += 1;
    }

    /// Cards that can take a request now, in preference order is not implied.
    pub fn eligible(
        &self,
        snap: &Snapshot,
        candidates: &[String],
        exclude: &[String],
    ) -> Vec<String> {
        let now = Instant::now();
        let m = self.cards.lock().unwrap();
        let usable: Vec<&String> = candidates
            .iter()
            .filter(|c| !exclude.contains(c))
            .filter(|c| snap.config.upstreams.get(*c).is_some_and(|u| u.online))
            .filter(|c| !m.get(*c).is_some_and(|r| r.draining))
            .collect();
        let warm: Vec<String> = usable
            .iter()
            .filter(|c| {
                !m.get(**c)
                    .and_then(|r| r.cooling_until)
                    .is_some_and(|t| t > now)
            })
            .map(|c| (*c).clone())
            .collect();
        // every candidate cooling: try them anyway rather than refuse (a pinned name has one)
        if warm.is_empty() {
            usable.into_iter().cloned().collect()
        } else {
            warm
        }
    }

    /// Weighted least-in-flight (nginx least_conn with weight = lanes); ties by fewest picks,
    /// then config order.
    pub fn pick(&self, snap: &Snapshot, eligible: &[String]) -> Option<String> {
        let m = self.cards.lock().unwrap();
        let mut best: Option<(u64, u64, usize, &String)> = None;
        for (i, c) in eligible.iter().enumerate() {
            let lanes = snap.config.upstreams.get(c).map_or(1, |u| u.lanes.max(1)) as u64;
            let rt = m.get(c);
            let load = rt.map_or(0, |r| r.inflight as u64) * 1_000_000 / lanes;
            let picks = rt.map_or(0, |r| r.picks) * 1_000_000 / lanes;
            let key = (load, picks, i, c);
            if best
                .as_ref()
                .is_none_or(|b| (key.0, key.1, key.2) < (b.0, b.1, b.2))
            {
                best = Some(key);
            }
        }
        best.map(|b| b.3.clone())
    }

    /// Count a request on `card` until the guard drops.
    pub fn begin(self: &Arc<Self>, card: &str) -> CardGuard {
        // Every request to a card starts here: wake its clocks first (non-blocking, debounced).
        if let Some(w) = self.wake.get() {
            w.wake(card);
        }
        let mut m = self.cards.lock().unwrap();
        let c = m.entry(card.to_string()).or_default();
        c.inflight += 1;
        c.picks += 1;
        c.last_busy = Some(Instant::now());
        CardGuard {
            state: self.clone(),
            card: card.to_string(),
        }
    }

    /// In-flight on `card` for placement: the router's own count, or the engine's own (from
    /// `observe`) when that is higher and `observe.feedPlacement` is on.
    pub fn load(&self, card: &str) -> u32 {
        let own = self.inflight(card);
        let snap = self.snapshot();
        if snap.config.observe.enabled && snap.config.observe.feed_placement {
            own.max(self.ext.observer.external_load(card).unwrap_or(0))
        } else {
            own
        }
    }

    pub fn inflight(&self, card: &str) -> u32 {
        self.card(card).inflight
    }
}

/// Decrements the card's in-flight count when the request (or its streamed body) ends.
pub struct CardGuard {
    state: Arc<AppState>,
    pub card: String,
}

impl Drop for CardGuard {
    fn drop(&mut self) {
        let mut m = self.state.cards.lock().unwrap();
        if let Some(c) = m.get_mut(&self.card) {
            c.inflight = c.inflight.saturating_sub(1);
            c.served += 1;
            c.last_busy = Some(Instant::now());
        }
        drop(m);
        self.state.ext.notify_released(&self.card);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::RouterConfig;

    fn config() -> RouterConfig {
        serde_json::from_value(serde_json::json!({
            "rev": "r1",
            "upstreams": {"A": {"url": "http://127.0.0.1:9", "engine": "ninfer",
                                "servedId": "inkling-2-mini", "lanes": 2}},
            "deployments": [{"name": "qwen3.8-flash-next", "cards": ["A"], "servedId": "inkling-2-mini"}]
        }))
        .unwrap()
    }

    /// 0.16.58-0.16.62: an overlaid config that did not validate was dropped without a word, so
    /// the cards kept the ids the file was saved with and every chat was refused by the engine.
    #[test]
    fn an_overlay_whose_config_does_not_validate_is_applied_and_reported() {
        let st = AppState::new(Snapshot::build(config(), None).unwrap(), None);
        st.overlay
            .set(Arc::new(|rc: &mut RouterConfig| {
                rc.upstreams.get_mut("A").unwrap().served_id = "qwen3.8-27b".into();
                // something validation refuses
                rc.upstreams.get_mut("A").unwrap().lanes = 0;
            }))
            .ok();
        st.reapply_overlay();
        assert_eq!(st.snapshot().config.upstreams["A"].served_id, "qwen3.8-27b");
        let e = st.config_error.lock().unwrap().clone().unwrap_or_default();
        assert!(e.starts_with("overlay: ") && e.contains("lanes"), "{e}");
    }

    /// The start-up check reads router.json again, as `POST /admin/reload` does: a config in
    /// force without the overlay (seen on DeepThought after restarts) gets it.
    #[tokio::test]
    async fn the_start_up_check_puts_the_overlay_over_a_config_without_it() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("router.json");
        std::fs::write(&path, serde_json::to_string(&config()).unwrap()).unwrap();
        let st = AppState::new(Snapshot::load(&path).unwrap(), Some(path));
        st.overlay
            .set(Arc::new(|rc: &mut RouterConfig| {
                rc.upstreams.get_mut("A").unwrap().served_id = "qwen3.8-27b".into();
            }))
            .ok();
        // in force without it, as it was found
        assert_eq!(
            st.snapshot().config.upstreams["A"].served_id,
            "inkling-2-mini"
        );
        crate::reload::settle(st.clone(), &[Duration::from_millis(10)]).await;
        assert_eq!(st.snapshot().config.upstreams["A"].served_id, "qwen3.8-27b");
        assert!(crate::reload::summary(&st).contains("A=qwen3.8-27b"));
    }

    #[test]
    fn a_valid_overlay_is_applied_with_no_error() {
        let st = AppState::new(Snapshot::build(config(), None).unwrap(), None);
        st.overlay
            .set(Arc::new(|rc: &mut RouterConfig| {
                rc.upstreams.get_mut("A").unwrap().served_id = "qwen3.8-27b".into();
            }))
            .ok();
        st.reapply_overlay();
        assert_eq!(st.snapshot().config.upstreams["A"].served_id, "qwen3.8-27b");
        assert!(st.config_error.lock().unwrap().is_none());
    }
}
