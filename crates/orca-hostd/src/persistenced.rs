//! Persistence mode that actually takes, with nvidia-persistenced running.
//!
//! With the daemon running, `nvidia-smi -pm 1` is a request to the daemon ("Enabled persistence
//! mode via daemon") and exits 0 even when the daemon cannot open the card. nvidia-persistenced
//! opens the cards it finds when it starts; a card that went to a VM (vfio-pci) and came back
//! is a card it can no longer open ("device 0000:01:00.0 - failed to open"), so its persistence
//! stays off. An idle card without persistence is torn down by the driver, which drops its app
//! clocks, power limit and clock lock: card B ran at its 1230 MHz default after every return
//! (2026-12-06 to 2026-12-12).
//!
//! [`RepairPersistence`] wraps the driver adapter: after a `-pm 1` it reads the card back, and
//! when persistence did not take and the daemon runs, it restarts the daemon (which re-opens
//! every card on the nvidia driver) and asks again. Restarting the daemon is the fix rather than
//! setting persistence without it: the driver's legacy persistence path refuses while the daemon
//! runs ("Unable to set persistence mode: Unknown Error"), and stopping the daemon for good
//! would leave every card to that deprecated path.
//!
//! A restart releases every card for a moment, so two guards:
//! - the GPU persistence lock (`run_dir/gpu-persistence.lock`, [`PmLock`]): `gpu-residence`
//!   holds it from a card's `-pm 0` to its nvidia unbind, the one window where a restarted
//!   daemon re-opening that card would make the unbind hang. hostd only tries the lock for a
//!   few seconds; when a move holds it, the repair waits for the next check.
//! - a cooldown between restarts, so a restart that does not help is not repeated every check.
//!
//! After a restart the clocks loop re-asserts every card on the host
//! ([`GpuControl::take_state_lost`]): a card the daemon alone was holding open re-initialised.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use orca_gpuctl::nvml::GpuError;
use orca_gpuctl::{GpuCommand, GpuControl, GpuReading};

/// The lock file in hostd's run dir.
pub const LOCK_FILE: &str = "gpu-persistence.lock";
/// How long hostd tries the lock before leaving the repair to the next check.
pub const HOSTD_LOCK_WAIT: Duration = Duration::from_secs(5);
/// How long `gpu-residence` waits for the lock before going on without it.
pub const MOVE_LOCK_WAIT: Duration = Duration::from_secs(60);
/// Least time between two daemon restarts.
pub const RESTART_COOLDOWN: Duration = Duration::from_secs(10 * 60);

/// The GPU persistence lock, held until dropped (an `flock` on the lock file).
#[derive(Debug)]
pub struct PmLock {
    _file: File,
}

impl PmLock {
    /// Takes the lock, trying for up to `wait`.
    pub fn acquire(run_dir: &Path, wait: Duration) -> Result<PmLock, String> {
        let path = run_dir.join(LOCK_FILE);
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let deadline = Instant::now() + wait;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(PmLock { _file: file }),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(200));
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(format!(
                        "{} is held (a card move is between -pm 0 and its unbind)",
                        path.display()
                    ));
                }
                Err(TryLockError::Error(e)) => return Err(format!("{}: {e}", path.display())),
            }
        }
    }
}

/// nvidia-persistenced, as hostd sees it.
pub trait Persistenced: Send {
    /// Whether the daemon runs.
    fn running(&mut self) -> bool;
    /// Restarts it, holding the GPU persistence lock.
    fn restart(&mut self) -> Result<(), String>;
}

/// The systemd unit `nvidia-persistenced.service`.
pub struct SystemdPersistenced {
    pub run_dir: PathBuf,
}

impl Persistenced for SystemdPersistenced {
    fn running(&mut self) -> bool {
        std::process::Command::new("systemctl")
            .args(["is-active", "--quiet", "nvidia-persistenced.service"])
            .status()
            .is_ok_and(|s| s.success())
    }

    fn restart(&mut self) -> Result<(), String> {
        let _lock = PmLock::acquire(&self.run_dir, HOSTD_LOCK_WAIT)?;
        let out = std::process::Command::new("systemctl")
            .args(["restart", "nvidia-persistenced.service"])
            .output()
            .map_err(|e| format!("systemctl: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(format!(
                "systemctl restart nvidia-persistenced: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }
}

/// A driver adapter whose `-pm 1` is checked, and repaired by restarting nvidia-persistenced.
pub struct RepairPersistence<G, P> {
    pub inner: G,
    pub daemon: P,
    pub cooldown: Duration,
    last_restart: Option<Instant>,
    state_lost: bool,
}

impl<G: GpuControl, P: Persistenced> RepairPersistence<G, P> {
    pub fn new(inner: G, daemon: P) -> Self {
        RepairPersistence {
            inner,
            daemon,
            cooldown: RESTART_COOLDOWN,
            last_restart: None,
            state_lost: false,
        }
    }

    fn persistence_on(&mut self, uuid: &str) -> Option<bool> {
        self.inner.read(uuid).ok().and_then(|r| r.persistence)
    }

    fn repair(&mut self, uuid: &str) -> Result<(), GpuError> {
        // Unreadable, or on: nothing to repair here (the assert reads the card itself).
        if self.persistence_on(uuid) != Some(false) {
            return Ok(());
        }
        if !self.daemon.running() {
            return Err(GpuError(
                "-pm 1 did not take (nvidia-persistenced is not running)".into(),
            ));
        }
        if let Some(t) = self.last_restart
            && t.elapsed() < self.cooldown
        {
            return Err(GpuError(format!(
                "-pm 1 did not take; nvidia-persistenced was restarted {} s ago, not again yet",
                t.elapsed().as_secs()
            )));
        }
        eprintln!(
            "hostd: persistence did not take on {uuid} (nvidia-persistenced cannot open it): \
             restarting nvidia-persistenced"
        );
        self.daemon
            .restart()
            .map_err(|e| GpuError(format!("-pm 1 did not take; {e}")))?;
        self.last_restart = Some(Instant::now());
        self.state_lost = true;
        self.inner
            .apply(uuid, GpuCommand::SetPersistence { on: true })?;
        match self.persistence_on(uuid) {
            Some(false) => Err(GpuError(
                "-pm 1 did not take, even after restarting nvidia-persistenced".into(),
            )),
            _ => Ok(()),
        }
    }
}

impl<G: GpuControl, P: Persistenced> GpuControl for RepairPersistence<G, P> {
    fn apply(&mut self, uuid: &str, cmd: GpuCommand) -> Result<(), GpuError> {
        self.inner.apply(uuid, cmd)?;
        if cmd == (GpuCommand::SetPersistence { on: true }) {
            self.repair(uuid)?;
        }
        Ok(())
    }

    fn read(&mut self, uuid: &str) -> Result<GpuReading, GpuError> {
        self.inner.read(uuid)
    }

    fn take_state_lost(&mut self) -> bool {
        std::mem::take(&mut self.state_lost) | self.inner.take_state_lost()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orca_gpuctl::FakeNvml;
    use std::sync::{Arc, Mutex};

    const B: &str = "GPU-b";

    /// A daemon whose restart makes `-pm 1` take again (on the shared fake driver).
    struct FakeDaemon {
        running: bool,
        restarts: Arc<Mutex<u32>>,
        fails: bool,
    }

    impl Persistenced for FakeDaemon {
        fn running(&mut self) -> bool {
            self.running
        }
        fn restart(&mut self) -> Result<(), String> {
            if self.fails {
                return Err("lock held".into());
            }
            *self.restarts.lock().unwrap() += 1;
            Ok(())
        }
    }

    /// A driver where `-pm 1` "succeeds" without taking until the daemon was restarted.
    struct StaleDaemonDriver {
        fake: FakeNvml,
        restarts: Arc<Mutex<u32>>,
        takes_after_restart: bool,
    }

    impl GpuControl for StaleDaemonDriver {
        fn apply(&mut self, uuid: &str, cmd: GpuCommand) -> Result<(), GpuError> {
            self.fake.apply(uuid, cmd)?;
            if cmd == (GpuCommand::SetPersistence { on: true })
                && (*self.restarts.lock().unwrap() == 0 || !self.takes_after_restart)
            {
                self.fake.card(uuid).reading.persistence = Some(false);
            }
            Ok(())
        }
        fn read(&mut self, uuid: &str) -> Result<GpuReading, GpuError> {
            self.fake.read(uuid)
        }
    }

    fn setup(
        running: bool,
        takes_after_restart: bool,
    ) -> (
        RepairPersistence<StaleDaemonDriver, FakeDaemon>,
        Arc<Mutex<u32>>,
    ) {
        let restarts = Arc::new(Mutex::new(0));
        let mut fake = FakeNvml::default().with_card(B, 1380);
        fake.card(B).reading.persistence = Some(false);
        let r = RepairPersistence::new(
            StaleDaemonDriver {
                fake,
                restarts: restarts.clone(),
                takes_after_restart,
            },
            FakeDaemon {
                running,
                restarts: restarts.clone(),
                fails: false,
            },
        );
        (r, restarts)
    }

    const ON: GpuCommand = GpuCommand::SetPersistence { on: true };

    #[test]
    fn a_stale_daemon_is_restarted_and_persistence_takes() {
        let (mut g, restarts) = setup(true, true);
        g.apply(B, ON).unwrap();
        assert_eq!(*restarts.lock().unwrap(), 1);
        assert_eq!(g.read(B).unwrap().persistence, Some(true));
        assert_eq!(g.inner.fake.sent(B), [ON, ON], "-pm 1, restart, -pm 1");
        assert!(g.take_state_lost(), "the clocks loop re-asserts every card");
        assert!(!g.take_state_lost(), "once");
    }

    #[test]
    fn persistence_that_takes_restarts_nothing() {
        let (mut g, restarts) = setup(true, true);
        *restarts.lock().unwrap() = 1; // the daemon is healthy
        g.apply(B, ON).unwrap();
        assert_eq!(*restarts.lock().unwrap(), 1);
        assert!(!g.take_state_lost());
        // Other commands are passed through untouched.
        g.apply(B, GpuCommand::SetPowerLimit { watts: 250 })
            .unwrap();
        g.apply(B, GpuCommand::SetPersistence { on: false })
            .unwrap();
        assert_eq!(*restarts.lock().unwrap(), 1);
    }

    #[test]
    fn no_daemon_no_restart_and_the_failure_is_reported() {
        let (mut g, restarts) = setup(false, true);
        let e = g.apply(B, ON).unwrap_err();
        assert!(e.0.contains("not running"), "{e}");
        assert_eq!(*restarts.lock().unwrap(), 0);
    }

    #[test]
    fn a_restart_that_does_not_help_is_not_repeated_within_the_cooldown() {
        let (mut g, restarts) = setup(true, false);
        let e = g.apply(B, ON).unwrap_err();
        assert!(e.0.contains("even after restarting"), "{e}");
        assert_eq!(*restarts.lock().unwrap(), 1);
        let e = g.apply(B, ON).unwrap_err();
        assert!(e.0.contains("not again yet"), "{e}");
        assert_eq!(*restarts.lock().unwrap(), 1);
        // Past the cooldown it tries again.
        g.cooldown = Duration::ZERO;
        let _ = g.apply(B, ON);
        assert_eq!(*restarts.lock().unwrap(), 2);
    }

    #[test]
    fn a_held_lock_leaves_the_repair_to_the_next_check() {
        let (mut g, restarts) = setup(true, true);
        g.daemon.fails = true;
        let e = g.apply(B, ON).unwrap_err();
        assert!(e.0.contains("lock held"), "{e}");
        assert_eq!(*restarts.lock().unwrap(), 0);
        assert!(!g.take_state_lost(), "nothing was restarted");
        // No cooldown for a restart that never happened.
        g.daemon.fails = false;
        g.apply(B, ON).unwrap();
        assert_eq!(*restarts.lock().unwrap(), 1);
        assert_eq!(g.read(B).unwrap().persistence, Some(true));
    }

    #[test]
    fn the_lock_is_exclusive_and_released_on_drop() {
        let d = tempfile::tempdir().unwrap();
        let held = PmLock::acquire(d.path(), Duration::ZERO).unwrap();
        let e = PmLock::acquire(d.path(), Duration::from_millis(300)).unwrap_err();
        assert!(e.contains("held"), "{e}");
        drop(held);
        PmLock::acquire(d.path(), Duration::ZERO).unwrap();
    }
}
