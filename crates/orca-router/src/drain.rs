//! Graceful drain (docs/GRACEFUL-RESTART.md): on SIGTERM (`docker stop`, a deploy) Sothoth stops
//! accepting connections, so clients see "connection refused" and send their request again until
//! the new process answers (`orca_core::client::reconnect`), while the requests and streams in
//! flight run to the end, for up to [`limit`] (`ABHOTH_DRAIN_SECONDS`, default 120 s). Then it
//! stops.
//!
//! Standalone, the router waits for SIGTERM (or Ctrl-C) itself. In the single container the
//! process owner (`abhoth --hostui --with-router`) calls [`embed`] before starting it and
//! [`begin`] once the web UI's own turns are done, so the web UI's requests are still served
//! while it drains.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::watch;

/// The drain limit when `ABHOTH_DRAIN_SECONDS` does not say.
pub const DEFAULT_SECONDS: u64 = 120;

/// How long the requests in flight may run after SIGTERM (`ABHOTH_DRAIN_SECONDS`).
pub fn limit() -> Duration {
    let secs = std::env::var("ABHOTH_DRAIN_SECONDS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_SECONDS);
    Duration::from_secs(secs)
}

static EMBEDDED: AtomicBool = AtomicBool::new(false);

/// `Some(deadline)` once the drain has started.
fn state() -> &'static watch::Sender<Option<Instant>> {
    static STATE: OnceLock<watch::Sender<Option<Instant>>> = OnceLock::new();
    STATE.get_or_init(|| watch::channel(None).0)
}

/// The process owner starts the drain ([`begin`]); the router does not watch for SIGTERM.
pub fn embed() {
    EMBEDDED.store(true, Ordering::SeqCst);
}

/// Start draining: stop accepting, and stop by `deadline`. A second call keeps the first
/// deadline.
pub fn begin(deadline: Instant) {
    state().send_if_modified(|s| {
        if s.is_some() {
            return false;
        }
        *s = Some(deadline);
        true
    });
}

/// When the drain must end, once it has started.
pub fn deadline() -> Option<Instant> {
    *state().borrow()
}

pub fn is_draining() -> bool {
    deadline().is_some()
}

/// Resolves once the drain has started (at once when it already has).
pub async fn started() {
    let mut rx = state().subscribe();
    let _ = rx.wait_for(Option::is_some).await;
}

/// What `abhoth router` waits for before it drains: SIGTERM or Ctrl-C (which start the drain
/// with [`limit`]), or, embedded, the owner's [`begin`].
pub async fn wait_for_stop() {
    if !EMBEDDED.load(Ordering::SeqCst) {
        tokio::select! {
            _ = signal() => begin(Instant::now() + limit()),
            _ = started() => {}
        }
    }
    started().await;
}

async fn signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_defaults_to_two_minutes() {
        // (The variable is not set in the test environment.)
        if std::env::var_os("ABHOTH_DRAIN_SECONDS").is_none() {
            assert_eq!(limit(), Duration::from_secs(DEFAULT_SECONDS));
        }
    }
}
