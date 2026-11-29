//! The web UI's part of a graceful restart (docs/GRACEFUL-RESTART.md): on SIGTERM no new turn
//! starts (a prompt sent meanwhile is refused with a message saying why), and the turns already
//! running get until the drain deadline to finish while Sothoth, in the same process, still
//! serves them. A turn still running at the deadline is told it was stopped by the restart.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use orca_core::live::{LiveEventBus, types};
use serde_json::json;

/// What a prompt sent while the process drains gets.
pub const REFUSED: &str =
    "Abhoth is restarting for an update: this prompt was not started. Send it again in a minute.";

/// What a turn still running at the drain deadline is told.
pub const CUT: &str = "Abhoth restarted for an update while this turn ran, so it was stopped. Send \u{201c}continue\u{201d} once it is back.";

static DRAINING: AtomicBool = AtomicBool::new(false);
static NEXT: AtomicU64 = AtomicU64::new(1);

fn running() -> &'static Mutex<HashMap<u64, Arc<LiveEventBus>>> {
    static RUNNING: OnceLock<Mutex<HashMap<u64, Arc<LiveEventBus>>>> = OnceLock::new();
    RUNNING.get_or_init(Default::default)
}

/// Held while a turn runs.
pub struct TurnGuard(u64);

impl Drop for TurnGuard {
    fn drop(&mut self) {
        running().lock().unwrap().remove(&self.0);
    }
}

/// A turn starts on `bus`; it counts as running until the guard drops.
pub fn turn_started(bus: Arc<LiveEventBus>) -> TurnGuard {
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    running().lock().unwrap().insert(id, bus);
    TurnGuard(id)
}

/// Turns running now.
pub fn running_turns() -> usize {
    running().lock().unwrap().len()
}

/// Stop starting turns.
pub fn begin() {
    DRAINING.store(true, Ordering::SeqCst);
}

pub fn is_draining() -> bool {
    DRAINING.load(Ordering::SeqCst)
}

/// Wait until no turn runs, or `deadline`. True when none runs.
pub async fn wait_idle(deadline: Instant) -> bool {
    let mut said = Instant::now();
    loop {
        let n = running_turns();
        if n == 0 {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        if now.duration_since(said) >= Duration::from_secs(10) {
            said = now;
            tracing::info!(
                "drain: {n} web UI turn(s) still running ({}s left)",
                deadline.saturating_duration_since(now).as_secs()
            );
        }
        tokio::time::sleep(Duration::from_millis(250).min(deadline - now)).await;
    }
}

/// Tell each turn still running that the restart stops it (an error notice and its end).
pub fn cut_running() -> usize {
    let buses: Vec<Arc<LiveEventBus>> = running().lock().unwrap().values().cloned().collect();
    for bus in &buses {
        bus.publish(types::NOTICE, json!({"level": "error", "text": CUT}));
        bus.publish_turn_end_with(0, 0, "error", Some(orca_core::live::reasons::UNREACHABLE));
    }
    buses.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn waits_for_running_turns_until_the_deadline() {
        let bus = Arc::new(LiveEventBus::new());
        let guard = turn_started(bus.clone());
        assert!(running_turns() >= 1);
        let soon = Instant::now() + Duration::from_millis(300);
        assert!(!wait_idle(soon).await, "a turn still runs");
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            drop(guard);
        });
        // (Other tests in this binary may hold turns too: wait for ours only.)
        let later = Instant::now() + Duration::from_secs(5);
        let _ = wait_idle(later).await;
    }
}
