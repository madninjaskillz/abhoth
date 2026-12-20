//! `abhoth router`: the OpenAI-compatible gateway for DeepThought (ROUTER.md). Replaces LiteLLM
//! (`:8010`), qfn-lb (`:8092`), pig-slots (`:8099`) and the profiles API's on-demand relay.

pub mod access;
pub mod admin_sso;
pub mod admin_ui;
pub mod available;
pub mod avatars;
pub mod bridges;
pub mod calendar;
pub mod claude;
pub mod cli;
pub mod codex;
pub mod config;
pub mod control;
pub mod control_api;
pub mod discovery;
pub mod drain;
pub mod effort;
pub mod guards;
pub mod import;
pub mod init;
pub mod key_requests;
pub mod leases;
pub mod media;
pub mod metrics;
pub mod observe;
pub mod ondemand;
pub mod placement;
pub mod proxy;
pub mod reload;
pub mod reqlog;
pub mod rewrite;
pub mod server;
pub mod slots;
pub mod state;
pub mod status;
pub mod sublogin;
#[cfg(any(feature = "claude-engine", feature = "codex-engine"))]
pub mod subscription;
pub mod switch;
pub mod user_plan;

/// Per-process services next to the snapshot (slots registry, admission, affinity, on-demand).
pub struct Extensions {
    pub registry: slots::Registry,
    pub admission: placement::Admission,
    pub affinity: placement::Affinity,
    pub ondemand: ondemand::Coordinator,
    pub observer: observe::Observer,
    /// The Claude engine's sessions, queue and rate-limit state (kept across reloads).
    #[cfg(feature = "claude-engine")]
    pub claude: claude::engine::Engine,
    /// The Codex engine's sessions, queue and rate-limit state (kept across reloads).
    #[cfg(feature = "codex-engine")]
    pub codex: codex::engine::Engine,
    /// Sign-ins started from the admin pages and the last login checks (crate::sublogin).
    pub logins: sublogin::Logins,
}

impl Extensions {
    pub fn new(_snap: &config::Snapshot) -> Self {
        Self {
            registry: slots::Registry::default(),
            admission: placement::Admission::default(),
            affinity: placement::Affinity::default(),
            ondemand: ondemand::Coordinator::default(),
            observer: observe::Observer::default(),
            #[cfg(feature = "claude-engine")]
            claude: claude::engine::Engine::default(),
            #[cfg(feature = "codex-engine")]
            codex: codex::engine::Engine::default(),
            logins: sublogin::Logins::default(),
        }
    }

    /// A request on `card` ended: wake admission waiters.
    pub fn notify_released(&self, _card: &str) {
        self.admission.wake();
    }
}
