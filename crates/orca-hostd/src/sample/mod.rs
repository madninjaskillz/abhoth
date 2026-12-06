//! The telemetry samplers: GPUs (`nvidia-smi`), host `/proc`, hwmon sysfs, BMC (`ipmitool`).
//!
//! Each has a pure parser tested against recorded fixtures (the fake sources) and a thin
//! reader. [`Collector`] ties them together into [`TelemetryBatch`]es.

pub mod bmc;
pub mod gpu;
pub mod host;
pub mod hwmon;

use std::collections::BTreeMap;
use std::path::PathBuf;

use orca_sensors::{Reading, SensorId, TimestampMs};

use crate::protocol::TelemetryBatch;

/// Where the samplers read from. Defaults are the real host paths.
#[derive(Debug, Clone)]
pub struct Sources {
    /// `nvidia-smi` command (a prefix such as `sudo -n nvidia-smi` is allowed).
    pub nvidia_smi: Vec<String>,
    /// `ipmitool` command; empty disables the BMC reader.
    pub ipmitool: Vec<String>,
    /// Read the Supermicro fan mode (a raw GET).
    pub bmc_fan_mode: bool,
    /// Root for `/proc` (normally `/`).
    pub proc_root: PathBuf,
    /// `/sys/class/hwmon`.
    pub hwmon_dir: PathBuf,
}

impl Default for Sources {
    fn default() -> Sources {
        Sources {
            nvidia_smi: vec!["nvidia-smi".into()],
            ipmitool: vec!["ipmitool".into()],
            bmc_fan_mode: true,
            proc_root: PathBuf::from("/"),
            hwmon_dir: PathBuf::from("/sys/class/hwmon"),
        }
    }
}

/// Which parts to sample in one call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Want {
    pub gpu: bool,
    pub host: bool,
    pub hwmon: bool,
    pub bmc: bool,
}

impl Want {
    pub const ALL: Want = Want {
        gpu: true,
        host: true,
        hwmon: true,
        bmc: true,
    };
}

/// The sampling state (host counters) and the last error per source.
#[derive(Debug)]
pub struct Collector {
    pub sources: Sources,
    host: host::HostSampler,
    /// UUID → card label, from the policy.
    pub labels: BTreeMap<String, String>,
    pub errors: BTreeMap<&'static str, String>,
    pub last_ok: BTreeMap<&'static str, TimestampMs>,
    /// GPUs passed through to VMs ([`crate::vmtele`]): merged into the GPU part by UUID.
    pub vm: Option<std::sync::Arc<crate::vmtele::VmTele>>,
    /// The BMC read in flight: ipmitool can take many seconds (20 s timeout per call), so it
    /// runs beside the loop and its result joins the first batch after it finishes.
    bmc_task: Option<tokio::task::JoinHandle<Result<orca_sensors::samples::BmcSample, String>>>,
}

impl Collector {
    pub fn new(sources: Sources) -> Collector {
        let host = host::HostSampler::new(sources.proc_root.clone());
        Collector {
            sources,
            host,
            labels: BTreeMap::new(),
            errors: BTreeMap::new(),
            last_ok: BTreeMap::new(),
            vm: None,
            bmc_task: None,
        }
    }

    fn note(&mut self, src: &'static str, r: Result<(), String>, ts: TimestampMs) {
        match r {
            Ok(()) => {
                self.errors.remove(src);
                self.last_ok.insert(src, ts);
            }
            Err(e) => {
                self.errors.insert(src, e);
            }
        }
    }

    /// The label a GPU is reported under: its policy label, else its UUID.
    pub fn label_for(&self, uuid: &str) -> String {
        self.labels
            .get(uuid)
            .cloned()
            .unwrap_or_else(|| uuid.to_string())
    }

    /// Waits for a BMC read still in flight and puts it in `b` (one-shot `collect`).
    pub async fn wait_bmc(&mut self, b: &mut TelemetryBatch) {
        if let Some(t) = self.bmc_task.take() {
            let ts = orca_sensors::now_ms();
            let r = match t.await {
                Ok(r) => r.map(|s| b.bmc = Some(s)),
                Err(e) => Err(format!("bmc read: {e}")),
            };
            self.note("bmc", r, ts);
        }
    }

    /// Samples the wanted parts. Failures are recorded in `errors` and leave the part absent.
    pub async fn collect(&mut self, want: Want) -> TelemetryBatch {
        let ts = orca_sensors::now_ms();
        let mut b = TelemetryBatch {
            ts,
            ..Default::default()
        };
        if want.gpu {
            let r = gpu::query(&self.sources.nvidia_smi).await;
            let r = r.map(|v| {
                for s in v {
                    b.gpus.insert(self.label_for(&s.uuid), s);
                }
            });
            self.note("gpu", r, ts);
            if let Some(vm) = self.vm.clone() {
                let labels = &self.labels;
                crate::vmtele::merge(&mut b.gpus, vm.fresh(ts), |u| {
                    labels.get(u).cloned().unwrap_or_else(|| u.to_string())
                });
                match vm.health(ts) {
                    Some(r) => self.note("vm", r, ts),
                    None => {
                        self.errors.remove("vm");
                    }
                }
            }
        }
        if want.host {
            let r = self.host.sample(ts).map(|h| b.host = Some(h));
            self.note("host", r, ts);
        }
        if want.hwmon {
            b.hwmon = Some(hwmon::read(&self.sources.hwmon_dir, ts));
            self.note("hwmon", Ok(()), ts);
        }
        if self.bmc_task.as_ref().is_some_and(|t| t.is_finished())
            && let Some(t) = self.bmc_task.take()
        {
            let r = match t.await {
                Ok(r) => r.map(|s| b.bmc = Some(s)),
                Err(e) => Err(format!("bmc read: {e}")),
            };
            self.note("bmc", r, ts);
        }
        if want.bmc && !self.sources.ipmitool.is_empty() && self.bmc_task.is_none() {
            let (cmd, mode) = (self.sources.ipmitool.clone(), self.sources.bmc_fan_mode);
            self.bmc_task = Some(tokio::spawn(async move {
                bmc::read(&cmd, mode, orca_sensors::now_ms()).await
            }));
        }
        b
    }
}

/// Every sensor reading in a batch (`gpu.*`, `host.*`, `hwmon.*`, `bmc.*`, `fan.*`).
pub fn batch_readings(b: &TelemetryBatch) -> Vec<(SensorId, Reading)> {
    let mut out = Vec::new();
    for (label, g) in &b.gpus {
        out.extend(g.readings(label));
    }
    if let Some(h) = &b.host {
        out.extend(h.readings());
    }
    if let Some(h) = &b.hwmon {
        out.extend(h.readings());
    }
    if let Some(m) = &b.bmc {
        out.extend(m.readings());
    }
    for f in &b.fans {
        out.extend(f.readings());
    }
    out
}

#[cfg(all(test, unix))]
mod bmc_off_loop_tests {
    use super::*;

    /// A slow BMC (ipmitool taking seconds) never holds up a pass of the loop: its result
    /// joins a later batch.
    #[tokio::test]
    async fn a_slow_bmc_read_does_not_block_the_pass() {
        let mut c = Collector::new(Sources {
            nvidia_smi: vec!["true".into()],
            ipmitool: vec![
                "sh".into(),
                "-c".into(),
                "sleep 2; echo 'CPU1 Temp | 40 degrees C | ok'".into(),
                "ipmitool".into(),
            ],
            bmc_fan_mode: false,
            proc_root: "/nonexistent".into(),
            hwmon_dir: "/nonexistent".into(),
        });
        let want = Want {
            gpu: false,
            host: false,
            hwmon: false,
            bmc: true,
        };
        let t = std::time::Instant::now();
        let b = c.collect(want).await;
        assert!(t.elapsed() < std::time::Duration::from_millis(500));
        assert!(b.bmc.is_none());
        tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
        let b = c.collect(want).await;
        assert!(t.elapsed() < std::time::Duration::from_millis(3500));
        let sdr = b.bmc.expect("the finished read joins this batch").sdr;
        assert_eq!(sdr[0].name, "CPU1 Temp");
    }
}
