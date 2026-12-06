//! VM telemetry ("vmtele"): GPUs passed through to a VM report through a virtio-serial port.
//!
//! A card that `gpu-residence to-vm` gave to a VM is gone from the host's `nvidia-smi`, but its
//! fan still needs its temperature. Inside the VM, `abhoth-vmtele` (deploy/vm/) writes one
//! `nvidia-smi --query-gpu=<sample::gpu::QUERY_FIELDS>` CSV line a second to the virtio-serial
//! port `org.abhoth.tele`. QEMU exposes the port as a unix socket in hostd's
//! [`crate::files::Paths::vmtele_dir`] (`/run/abhoth/vmtele/<vmid>.sock`, see the VM's
//! `args`). hostd connects to every socket there and keeps the latest sample per GPU UUID.
//!
//! The collector merges fresh VM samples by UUID into the GPU part of each telemetry batch, so
//! they become the same `gpu.<card>.*` readings the host's own query gives: the fan config does
//! not change. Rules:
//!
//! - **The host wins:** a UUID the host's own query reports is never taken from a VM.
//! - **Fresh only:** a sample older than [`STALE_MS`] is dropped. A silent or dead VM therefore
//!   means a *missing* temperature, never a stale one: hostd pushes nothing for that fan and the
//!   ESP fails it safe (100%) after its own timeout. Values are never invented.
//! - **Xid lines:** the sender also forwards the guest kernel's NVIDIA Xid reports as
//!   `xid,<uuid>,<code>,<bus>,<text>` lines (the VM watchdog acts on them, see
//!   [`crate::vmwatch`]). They are kept apart from the samples until the watchdog takes them.
//! - **One way:** hostd only reads. Lines that do not parse are counted and dropped; a guest can
//!   only report numbers about the GPU it holds (sanity limits below).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use orca_sensors::TimestampMs;
use orca_sensors::samples::GpuSample;

use crate::sample::gpu;

/// A VM sample older than this is dropped (3 s: the sender writes every second).
pub const STALE_MS: i64 = 3_000;

/// Temperatures outside this range are treated as garbage, not as readings.
const TEMP_RANGE: (f64, f64) = (-20.0, 130.0);

/// At most this many Xid reports wait for the watchdog (older ones are dropped).
const MAX_XIDS: usize = 64;

/// An NVIDIA Xid the guest kernel reported for a card it holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Xid {
    pub uuid: String,
    pub code: u32,
    /// The card's bus address in the VM.
    pub bus: String,
    /// The rest of the kernel line (shortened).
    pub detail: String,
    pub at: TimestampMs,
    pub source: String,
}

/// `xid,<uuid>,<code>,<bus>,<text>` (the text may hold anything but a newline).
pub fn parse_xid(line: &str, source: &str, now: TimestampMs) -> Result<Xid, String> {
    let rest = line.strip_prefix("xid,").ok_or("not an xid line")?;
    let mut f = rest.splitn(4, ',');
    let uuid = f.next().unwrap_or("").trim();
    let code = f.next().unwrap_or("").trim();
    let bus = f.next().unwrap_or("").trim();
    let detail = f.next().unwrap_or("").trim();
    if !uuid.starts_with("GPU-") || uuid.len() > 64 {
        return Err(format!("xid line: bad uuid {uuid:?}"));
    }
    let code: u32 = code
        .parse()
        .map_err(|_| format!("xid line: bad code {code:?}"))?;
    Ok(Xid {
        uuid: uuid.to_string(),
        code,
        bus: bus.chars().take(32).collect(),
        detail: detail.chars().take(200).collect(),
        at: now,
        source: source.to_string(),
    })
}

/// What one source (one VM's socket) has done lately.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceState {
    pub connected: bool,
    pub last_line: Option<TimestampMs>,
    pub lines: u64,
    pub bad_lines: u64,
    pub last_error: Option<String>,
}

#[derive(Debug, Default)]
struct Inner {
    /// UUID → (sample, source).
    samples: BTreeMap<String, (GpuSample, String)>,
    sources: BTreeMap<String, SourceState>,
    xids: Vec<Xid>,
}

/// The latest samples from every VM.
#[derive(Debug, Default)]
pub struct VmTele {
    inner: Mutex<Inner>,
}

fn lock(m: &Mutex<Inner>) -> std::sync::MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn sane(mut s: GpuSample) -> GpuSample {
    let ok = |v: Option<f64>| v.filter(|t| *t >= TEMP_RANGE.0 && *t <= TEMP_RANGE.1);
    s.core_c = ok(s.core_c);
    s.mem_temp_c = ok(s.mem_temp_c);
    s.hotspot_c = ok(s.hotspot_c);
    s.util_pct = s.util_pct.filter(|u| (0.0..=100.0).contains(u));
    s
}

impl VmTele {
    pub fn new() -> Arc<VmTele> {
        Arc::new(VmTele::default())
    }

    /// One line from `source`, received at `now`. The sample's time is the receive time.
    pub fn ingest(&self, source: &str, line: &str, now: TimestampMs) -> Result<(), String> {
        let line = line.trim();
        let mut g = lock(&self.inner);
        let st = g.sources.entry(source.to_string()).or_default();
        if line.is_empty() {
            return Ok(());
        }
        if line.starts_with("xid,") {
            return match parse_xid(line, source, now) {
                Ok(x) => {
                    st.lines += 1;
                    st.last_line = Some(now);
                    if g.xids.len() >= MAX_XIDS {
                        g.xids.remove(0);
                    }
                    g.xids.push(x);
                    Ok(())
                }
                Err(e) => {
                    st.bad_lines += 1;
                    st.last_error = Some(e.clone());
                    Err(e)
                }
            };
        }
        match gpu::parse_line(line, now) {
            Ok(s) => {
                st.lines += 1;
                st.last_line = Some(now);
                st.last_error = None;
                let s = sane(s);
                g.samples.insert(s.uuid.clone(), (s, source.to_string()));
                Ok(())
            }
            Err(e) => {
                st.bad_lines += 1;
                st.last_error = Some(e.clone());
                Err(e)
            }
        }
    }

    /// A source connected or went away. Going away drops its samples at once.
    pub fn set_connected(&self, source: &str, connected: bool, error: Option<String>) {
        let mut g = lock(&self.inner);
        let st = g.sources.entry(source.to_string()).or_default();
        st.connected = connected;
        if error.is_some() {
            st.last_error = error;
        }
        if !connected {
            g.samples.retain(|_, (_, src)| src != source);
        }
    }

    /// A source whose socket is gone for good (the VM stopped).
    pub fn forget(&self, source: &str) {
        let mut g = lock(&self.inner);
        g.sources.remove(source);
        g.samples.retain(|_, (_, src)| src != source);
    }

    /// Samples received in the last [`STALE_MS`].
    pub fn fresh(&self, now: TimestampMs) -> Vec<GpuSample> {
        lock(&self.inner)
            .samples
            .values()
            .filter(|(s, _)| now - s.ts <= STALE_MS)
            .map(|(s, _)| s.clone())
            .collect()
    }

    /// The Xid reports received since the last call (oldest first).
    pub fn take_xids(&self) -> Vec<Xid> {
        std::mem::take(&mut lock(&self.inner).xids)
    }

    pub fn sources(&self) -> BTreeMap<String, SourceState> {
        lock(&self.inner).sources.clone()
    }

    /// Collector health: `None` with no sources; `Err` when a connected source is silent or
    /// sends garbage.
    pub fn health(&self, now: TimestampMs) -> Option<Result<(), String>> {
        let g = lock(&self.inner);
        if g.sources.is_empty() {
            return None;
        }
        let mut errs = Vec::new();
        for (name, st) in &g.sources {
            if !st.connected {
                continue;
            }
            match st.last_line {
                Some(t) if now - t <= STALE_MS => {}
                Some(t) => errs.push(format!("{name}: silent for {} s", (now - t) / 1000)),
                None => errs.push(format!(
                    "{name}: connected, no data yet{}",
                    st.last_error
                        .as_ref()
                        .map(|e| format!(" ({e})"))
                        .unwrap_or_default()
                )),
            }
        }
        Some(if errs.is_empty() {
            Ok(())
        } else {
            Err(errs.join("; "))
        })
    }
}

/// Puts fresh VM samples into a batch's GPUs, by UUID, under the card label. The host's own
/// samples win: a UUID already in `gpus` is left alone.
pub fn merge(
    gpus: &mut BTreeMap<String, GpuSample>,
    vm: Vec<GpuSample>,
    label_for: impl Fn(&str) -> String,
) -> usize {
    let mut n = 0;
    for s in vm {
        if gpus.values().any(|h| h.uuid == s.uuid) {
            continue;
        }
        let label = label_for(&s.uuid);
        if gpus.contains_key(&label) {
            continue;
        }
        gpus.insert(label, s);
        n += 1;
    }
    n
}

/// Reads every `*.sock` in `dir` (rescanned every 2 s), one task per socket.
#[cfg(unix)]
pub fn spawn(dir: std::path::PathBuf, tele: Arc<VmTele>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let active: Arc<Mutex<std::collections::BTreeSet<String>>> = Arc::default();
        loop {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let path = e.path();
                    if path.extension().and_then(|x| x.to_str()) != Some("sock") {
                        continue;
                    }
                    let name = path
                        .file_stem()
                        .and_then(|x| x.to_str())
                        .unwrap_or("vm")
                        .to_string();
                    let fresh = active
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(name.clone());
                    if fresh {
                        tokio::spawn(read_socket(path, name, tele.clone(), active.clone()));
                    }
                }
            }
            // Sources whose socket file is gone (the VM stopped and QEMU removed it).
            for (name, st) in tele.sources() {
                if !st.connected && !dir.join(format!("{name}.sock")).exists() {
                    tele.forget(&name);
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    })
}

#[cfg(unix)]
async fn read_socket(
    path: std::path::PathBuf,
    name: String,
    tele: Arc<VmTele>,
    active: Arc<Mutex<std::collections::BTreeSet<String>>>,
) {
    use tokio::io::AsyncBufReadExt;
    match tokio::net::UnixStream::connect(&path).await {
        Ok(s) => {
            tele.set_connected(&name, true, None);
            let mut lines = tokio::io::BufReader::new(s).lines();
            let err = loop {
                // A guest that stops writing is noticed by the staleness rule; this read waits.
                match lines.next_line().await {
                    Ok(Some(l)) => {
                        let _ = tele.ingest(&name, &l, orca_sensors::now_ms());
                    }
                    Ok(None) => break None,
                    Err(e) => break Some(e.to_string()),
                }
            };
            tele.set_connected(&name, false, err);
        }
        Err(e) => tele.set_connected(&name, false, Some(format!("connect: {e}"))),
    }
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    active
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&name);
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: &str = "GPU-bc06470a-f862-e844-a068-285503151549";

    /// A line as nvidia-smi prints it under nvdriver in VM 900: power.draw is N/A.
    fn line(temp: &str, util: &str) -> String {
        format!(
            "0, {B}, 00000000:01:00.0, Tesla V100-PCIE-32GB, {temp}, 38, [N/A], 250.00, 1290, 877, 1290, {util}, 3, 30000, 32768, [N/A], P0, 0x0000000000000000, Enabled, 1290, 877"
        )
    }

    #[test]
    fn the_sender_script_queries_hostd_fields_in_order() {
        let script = include_str!("../deploy/vm/abhoth-vmtele.sh");
        let fields = script
            .lines()
            .find_map(|l| l.strip_prefix("FIELDS="))
            .expect("FIELDS= line")
            .trim_matches('"');
        assert_eq!(fields, gpu::QUERY_FIELDS.join(","));
    }

    #[test]
    fn xid_lines_are_kept_for_the_watchdog_not_as_samples() {
        let t = VmTele::new();
        t.ingest(
            "900",
            "xid,GPU-284c4e20-6c12-86a9-fbe9-586dfd07fb32,31,0000:01:00.0,pid=97444, name=kworker/29:0, FaultVA 0x7fdffa0e9000",
            1_000,
        )
        .unwrap();
        assert!(t.ingest("900", "xid,GPU-x,notanumber,b,c", 1_001).is_err());
        assert!(t.ingest("900", "xid,nonsense,31,b,c", 1_002).is_err());
        assert!(t.fresh(1_000).is_empty(), "an Xid is not a sample");
        let x = t.take_xids();
        assert_eq!(x.len(), 1);
        assert_eq!(x[0].code, 31);
        assert_eq!(x[0].bus, "0000:01:00.0");
        assert!(x[0].detail.contains("FaultVA"), "{:?}", x[0]);
        assert!(t.take_xids().is_empty(), "taken once");
        assert_eq!(t.sources()["900"].bad_lines, 2);
    }

    #[test]
    fn ingest_fresh_and_stale() {
        let t = VmTele::new();
        t.set_connected("900", true, None);
        t.ingest("900", &line("41", "97"), 10_000).unwrap();
        let f = t.fresh(12_000);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].uuid, B);
        assert_eq!(f[0].core_c, Some(41.0));
        assert_eq!(f[0].util_pct, Some(97.0));
        assert_eq!(f[0].power_w, None, "N/A stays missing");
        assert_eq!(t.health(12_000), Some(Ok(())));
        // Silent for longer than STALE_MS: no sample, and the source is unhealthy.
        assert!(t.fresh(10_000 + STALE_MS + 1).is_empty());
        assert!(t.health(10_000 + STALE_MS + 1).unwrap().is_err());
        // Garbage is counted, never stored.
        assert!(t.ingest("900", "hello", 13_000).is_err());
        assert_eq!(t.sources()["900"].bad_lines, 1);
        // Disconnect drops the samples at once.
        t.ingest("900", &line("42", "0"), 14_000).unwrap();
        t.set_connected("900", false, Some("eof".into()));
        assert!(t.fresh(14_000).is_empty());
        t.forget("900");
        assert_eq!(t.health(14_000), None);
    }

    #[test]
    fn insane_values_are_dropped() {
        let t = VmTele::new();
        t.ingest("900", &line("4000", "250"), 1_000).unwrap();
        let f = t.fresh(1_000);
        assert_eq!(f[0].core_c, None);
        assert_eq!(f[0].util_pct, None);
    }

    #[test]
    fn merge_host_wins_and_labels_by_uuid() {
        let t = VmTele::new();
        t.ingest("900", &line("41", "5"), 1_000).unwrap();
        let label = |u: &str| {
            if u == B {
                "B".to_string()
            } else {
                u.to_string()
            }
        };
        // Card B is still on the host: the VM's copy is ignored.
        let mut gpus = BTreeMap::new();
        gpus.insert(
            "B".to_string(),
            GpuSample {
                uuid: B.into(),
                core_c: Some(30.0),
                ..Default::default()
            },
        );
        assert_eq!(merge(&mut gpus, t.fresh(1_000), label), 0);
        assert_eq!(gpus["B"].core_c, Some(30.0));
        // Card B is in the VM: it appears as B.
        let mut gpus = BTreeMap::new();
        assert_eq!(merge(&mut gpus, t.fresh(1_000), label), 1);
        assert_eq!(gpus["B"].core_c, Some(41.0));
        let readings = gpus["B"].readings("B");
        assert!(
            readings
                .iter()
                .any(|(id, r)| id.to_string() == "gpu.B.core" && r.value == 41.0)
        );
        assert!(
            !readings
                .iter()
                .any(|(id, _)| id.to_string() == "gpu.B.power_pct"),
            "no power under nvdriver: the fan load falls back to util"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reads_a_socket_like_qemus() {
        use tokio::io::AsyncWriteExt;
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("900.sock");
        let l = tokio::net::UnixListener::bind(&path).unwrap();
        let t = VmTele::new();
        let h = spawn(d.path().to_path_buf(), t.clone());
        let (mut s, _) = tokio::time::timeout(std::time::Duration::from_secs(10), l.accept())
            .await
            .unwrap()
            .unwrap();
        s.write_all(format!("{}\n", line("44", "12")).as_bytes())
            .await
            .unwrap();
        let mut got = Vec::new();
        for _ in 0..100 {
            got = t.fresh(orca_sensors::now_ms());
            if !got.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].core_c, Some(44.0));
        assert!(t.sources()["900"].connected);
        // The VM goes away: samples vanish (missing, never stale).
        drop(s);
        for _ in 0..100 {
            if !t.sources()["900"].connected {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(t.fresh(orca_sensors::now_ms()).is_empty());
        h.abort();
    }
}
