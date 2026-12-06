//! `abhoth-hostd gpu-residence status|to-vm|to-host --card X --vm N`: moves a GPU between the
//! host's nvidia driver and a VM (VFIO passthrough), and tells hostd (`card.away` /
//! `card.back`) so clock control pauses and resumes around the move.
//!
//! ```text
//! to-vm:   holders? ─▶ card.away ─▶ -pm 0 ─▶ unbind nvidia (30 s, hang = stranded)
//!          ─▶ driver_override=vfio-pci, bind vfio-pci ─▶ qm start ─▶ VM telemetry fresh (180 s)
//!          (VM never reports: qm stop, then to-host)
//! to-host: qm shutdown (120 s) / qm stop ─▶ /dev/vfio/<group> released ─▶ unbind vfio-pci,
//!          clear driver_override ─▶ bind nvidia directly, ×3 at 5 s ─▶ bus reset + bind
//!          ─▶ (still nothing: STRANDED: card.away stranded, critical event, never a reboot)
//!          ─▶ -pm 1 ─▶ card.back (hostd asserts the whole policy, app clocks included)
//! ```
//!
//! Every step looks at the current state first, so a command can be re-run after a failure or
//! an interruption and carries on from where things are. The machine is written against
//! [`Sys`] so the tests drive it with a fake host.
//!
//! The card's identity (UUID, bus) comes from hostd's policy (`[cards.X]`). The VM's config
//! must pass the card through (`hostpci0: 0000:01:00.0`) and carry the telemetry port
//! (deploy/vm/qemu-args.txt); the guest runs `abhoth-vmtele` (deploy/vm/).

use std::time::{Duration, Instant};

use crate::protocol::{FromHostd, ToHostd};

pub const NVIDIA: &str = "nvidia";
pub const VFIO: &str = "vfio-pci";

/// How long a VM may take to report the card's telemetry after `qm start`.
pub const TELE_WAIT: Duration = Duration::from_secs(180);
/// An unbind that has not returned by then is hung (a process still holds the card).
pub const UNBIND_WAIT: Duration = Duration::from_secs(30);
/// How long a bind may take to show the card in `nvidia-smi`.
pub const BIND_WAIT: Duration = Duration::from_secs(30);
pub const BIND_TRIES: u32 = 3;
/// `qm start --timeout`: VFIO pins all of the VM's RAM before it boots, which takes minutes
/// when the node's free memory has to be reclaimed first (Proxmox's default killed it).
pub const QM_START_TIMEOUT_S: &str = "1800";

/// The card being moved.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub label: String,
    pub uuid: String,
    /// Full PCI address, `0000:01:00.0`.
    pub bdf: String,
}

impl Card {
    pub fn new(label: &str, uuid: &str, bus: &str) -> Card {
        let bdf = if bus.matches(':').count() == 1 {
            format!("0000:{}", bus.to_lowercase())
        } else {
            bus.to_lowercase()
        };
        Card {
            label: label.into(),
            uuid: uuid.into(),
            bdf,
        }
    }
    fn dev(&self) -> String {
        format!("/sys/bus/pci/devices/{}", self.bdf)
    }
}

/// A process holding a device open.
#[derive(Debug, Clone, PartialEq)]
pub struct Holder {
    pub pid: u32,
    pub comm: String,
    /// Docker container id, when the process runs in one.
    pub container: Option<String>,
}

/// What the state machine needs from the host.
pub trait Sys {
    fn read(&self, path: &str) -> Option<String>;
    /// Writes to a sysfs file; an error if it fails or does not return within `timeout`.
    fn write(&mut self, path: &str, data: &str, timeout: Duration) -> Result<(), String>;
    /// The driver bound to the PCI device (`nvidia`, `vfio-pci`), if any.
    fn driver(&self, bdf: &str) -> Option<String>;
    /// The device's IOMMU group number.
    fn iommu_group(&self, bdf: &str) -> Option<String>;
    /// Runs a command; its stdout, or an error with its stderr.
    fn run(&mut self, argv: &[&str]) -> Result<String, String>;
    /// Processes holding any of these device files open.
    fn holders(&self, devs: &[String]) -> Vec<Holder>;
    /// One request to the running hostd.
    fn hostd(&mut self, msg: ToHostd) -> Result<FromHostd, String>;
    /// Waits until hostd's telemetry carries a fresh sample (with a temperature) for `uuid`.
    fn wait_telemetry(&mut self, uuid: &str, timeout: Duration) -> Result<(), String>;
    fn sleep(&mut self, d: Duration);
    fn say(&mut self, line: &str);
}

/// The result of a move: what happened, with timings.
#[derive(Debug, Default)]
pub struct Report {
    pub steps: Vec<(String, Duration)>,
    /// Nothing needed doing.
    pub already: bool,
}

struct Steps<'a, S: Sys + ?Sized> {
    sys: &'a mut S,
    start: Instant,
    last: Instant,
    report: Report,
}

impl<'a, S: Sys + ?Sized> Steps<'a, S> {
    fn new(sys: &'a mut S) -> Self {
        let now = Instant::now();
        Steps {
            sys,
            start: now,
            last: now,
            report: Report::default(),
        }
    }
    fn done(&mut self, what: impl Into<String>) {
        let now = Instant::now();
        let d = now - self.last;
        self.last = now;
        let what = what.into();
        self.sys.say(&format!(
            "  [{:>6.1}s] {what} ({:.1}s)",
            (now - self.start).as_secs_f64(),
            d.as_secs_f64()
        ));
        self.report.steps.push((what, d));
    }
}

fn vm_running<S: Sys + ?Sized>(sys: &mut S, vmid: &str) -> Result<bool, String> {
    let out = sys.run(&["qm", "status", vmid])?;
    Ok(out.contains("status: running"))
}

fn smi_sees<S: Sys + ?Sized>(sys: &mut S, uuid: &str) -> bool {
    sys.run(&["nvidia-smi", "--query-gpu=uuid", "--format=csv,noheader"])
        .map(|o| o.lines().any(|l| l.trim() == uuid))
        .unwrap_or(false)
}

/// The nvidia device file of a card on the nvidia driver (`/dev/nvidia<minor>`).
fn nvidia_dev<S: Sys + ?Sized>(sys: &S, card: &Card) -> Option<String> {
    let info = sys.read(&format!(
        "/proc/driver/nvidia/gpus/{}/information",
        card.bdf
    ))?;
    info.lines()
        .find_map(|l| l.strip_prefix("Device Minor:"))
        .map(|m| format!("/dev/nvidia{}", m.trim()))
}

/// nvidia-persistenced (its `comm` is cut to 15 characters: `nvidia-persiste`). `-pm 0` makes
/// it let go of the card.
fn is_persistenced(comm: &str) -> bool {
    "nvidia-persistenced".starts_with(comm) && comm.len() >= 15
}

/// A short-lived query tool (a telemetry poll's `nvidia-smi`): not a reason to refuse; the
/// wait for no holders after `-pm 0` lets it finish.
fn is_transient(comm: &str) -> bool {
    comm == "nvidia-smi"
}

fn hostd_note<S: Sys + ?Sized>(sys: &mut S, msg: ToHostd) -> Option<FromHostd> {
    match sys.hostd(msg) {
        Ok(FromHostd::Error { message, .. }) => {
            sys.say(&format!("  warning: hostd refused: {message}"));
            None
        }
        Ok(r) => Some(r),
        Err(e) => {
            sys.say(&format!(
                "  warning: hostd not told ({e}); it will catch up from the residence file"
            ));
            None
        }
    }
}

/// Marks the card stranded (hostd raises a critical alert) and returns the error. Never
/// reboots: recovering a stranded card is a person's decision.
fn strand<S: Sys + ?Sized>(sys: &mut S, card: &Card, why: &str) -> String {
    hostd_note(
        sys,
        ToHostd::CardAway {
            card: card.label.clone(),
            reason: why.to_string(),
            stranded: true,
        },
    );
    format!(
        "card {} is STRANDED: {why}. Not rebooting. Check `lspci -k -s {}` and dmesg; once \
         fixed, `gpu-residence to-host --card {}` (re-runnable) brings it back",
        card.label, card.bdf, card.label
    )
}

/// Gives the card to VM `vmid`.
pub fn to_vm<S: Sys + ?Sized>(
    sys: &mut S,
    card: &Card,
    vmid: &str,
    stop_holders: bool,
) -> Result<Report, String> {
    let mut st = Steps::new(sys);
    let drv = st.sys.driver(&card.bdf);
    let running = vm_running(st.sys, vmid)?;
    st.done(format!(
        "observed: driver {}, VM {vmid} {}",
        drv.as_deref().unwrap_or("none"),
        if running { "running" } else { "stopped" }
    ));
    if drv.as_deref() == Some(VFIO) && running {
        hostd_note(st.sys, away_msg(card, vmid));
        st.sys.wait_telemetry(&card.uuid, TELE_WAIT).map_err(|e| {
            format!(
                "card {} is in VM {vmid} but its telemetry is missing: {e}",
                card.label
            )
        })?;
        st.done("already in the VM; telemetry fresh");
        st.report.already = true;
        return Ok(st.report);
    }
    if running {
        return Err(format!(
            "VM {vmid} is running without card {} (it is on {}): stop the VM first",
            card.label,
            drv.as_deref().unwrap_or("no driver")
        ));
    }
    if drv.as_deref() == Some(NVIDIA) {
        let devs: Vec<String> = nvidia_dev(st.sys, card).into_iter().collect();
        let holders: Vec<Holder> = st
            .sys
            .holders(&devs)
            .into_iter()
            .filter(|h| !is_persistenced(&h.comm) && !is_transient(&h.comm))
            .collect();
        let loose: Vec<String> = holders
            .iter()
            .filter(|h| h.container.is_none())
            .map(|h| format!("{} ({})", h.pid, h.comm))
            .collect();
        if !loose.is_empty() {
            return Err(format!(
                "card {} is in use by processes outside containers: {}; refusing",
                card.label,
                loose.join(", ")
            ));
        }
        let mut containers: Vec<String> =
            holders.iter().filter_map(|h| h.container.clone()).collect();
        containers.sort();
        containers.dedup();
        if !containers.is_empty() {
            if !stop_holders {
                return Err(format!(
                    "card {} is in use by containers {}: move them off first (switch the \
                     layout), or pass --stop-holders",
                    card.label,
                    containers.join(", ")
                ));
            }
            for c in &containers {
                st.sys.run(&["docker", "stop", c])?;
            }
            st.done(format!(
                "stopped containers {} (left stopped)",
                containers.join(", ")
            ));
        }
        hostd_note(st.sys, away_msg(card, vmid));
        st.done("hostd: card.away (clock control paused)");
        if let Err(e) = st.sys.run(&["nvidia-smi", "-i", &card.uuid, "-pm", "0"]) {
            st.sys.say(&format!("  warning: -pm 0: {e}"));
        }
        // Nothing may hold the card now, persistenced included (`-pm 0` lets it go): an
        // unbind with a holder hangs in the driver.
        let mut left: Vec<String> = Vec::new();
        for _ in 0..10 {
            left = st
                .sys
                .holders(&devs)
                .into_iter()
                .map(|h| format!("{} ({})", h.pid, h.comm))
                .collect();
            if left.is_empty() {
                break;
            }
            st.sys.sleep(Duration::from_millis(500));
        }
        if !left.is_empty() {
            hostd_note(
                st.sys,
                ToHostd::CardBack {
                    card: card.label.clone(),
                },
            );
            return Err(format!(
                "card {} is still held by {}; left on the host",
                card.label,
                left.join(", ")
            ));
        }
        st.done("persistence off, no holders");
        if let Err(e) = st
            .sys
            .write("/sys/bus/pci/drivers/nvidia/unbind", &card.bdf, UNBIND_WAIT)
        {
            return Err(strand(st.sys, card, &format!("nvidia unbind failed: {e}")));
        }
        st.done("unbound from nvidia");
    } else {
        // No driver (an earlier run stopped half way), or vfio-pci with the VM stopped.
        hostd_note(st.sys, away_msg(card, vmid));
    }
    if st.sys.driver(&card.bdf).as_deref() != Some(VFIO) {
        if let Some(d) = st.sys.driver(&card.bdf) {
            return Err(format!(
                "card {} is on driver {d}, not nvidia or vfio-pci; not touching it",
                card.label
            ));
        }
        st.sys.write(
            &format!("{}/driver_override", card.dev()),
            VFIO,
            Duration::from_secs(5),
        )?;
        let _ = st.sys.run(&["modprobe", VFIO]);
        let _ = st.sys.write(
            "/sys/bus/pci/drivers/vfio-pci/bind",
            &card.bdf,
            Duration::from_secs(10),
        );
        if st.sys.driver(&card.bdf).as_deref() != Some(VFIO) {
            st.sys
                .say("  vfio-pci bind failed: putting the card back on the host");
            to_host_inner(&mut st, card, vmid)?;
            return Err(format!("card {}: binding vfio-pci failed", card.label));
        }
        st.done("bound to vfio-pci");
    }
    // With THP defrag on `madvise`, every 2 MiB fault of the VM's (madvised) RAM compacts
    // directly; on a fragmented host the VFIO pin then crawls (2026-12-06: 52 GiB stalled at
    // ~10 MB/s; `defer`: 2 GB/s). Defer for the start, then put the setting back.
    let thp = st.sys.read(THP_DEFRAG).and_then(|v| thp_mode(&v));
    let defer = matches!(thp.as_deref(), Some("madvise" | "always" | "defer+madvise"));
    if defer {
        let _ = st.sys.write(THP_DEFRAG, "defer", Duration::from_secs(5));
    }
    let started = st
        .sys
        .run(&["qm", "start", vmid, "--timeout", QM_START_TIMEOUT_S]);
    if defer && let Some(m) = &thp {
        let _ = st.sys.write(THP_DEFRAG, m, Duration::from_secs(5));
    }
    if let Err(e) = started {
        st.sys
            .say(&format!("  qm start failed ({e}): putting the card back"));
        to_host_inner(&mut st, card, vmid)?;
        return Err(format!("VM {vmid} did not start: {e}"));
    }
    st.done(format!("VM {vmid} started"));
    if let Err(e) = st.sys.wait_telemetry(&card.uuid, TELE_WAIT) {
        st.sys.say(&format!(
            "  no telemetry from the VM ({e}): stopping it and putting the card back"
        ));
        to_host_inner(&mut st, card, vmid)?;
        return Err(format!(
            "VM {vmid} never reported card {}'s telemetry; the card is back on the host",
            card.label
        ));
    }
    st.done("VM telemetry fresh (fans follow the VM)");
    Ok(st.report)
}

pub const THP_DEFRAG: &str = "/sys/kernel/mm/transparent_hugepage/defrag";

/// The selected mode of a sysfs THP setting (`always defer [madvise] never` -> `madvise`).
fn thp_mode(v: &str) -> Option<String> {
    let a = v.find('[')?;
    let b = v[a..].find(']')? + a;
    Some(v[a + 1..b].to_string())
}

fn away_msg(card: &Card, vmid: &str) -> ToHostd {
    ToHostd::CardAway {
        card: card.label.clone(),
        reason: format!("vm {vmid}"),
        stranded: false,
    }
}

/// Brings the card back from VM `vmid` to the host's nvidia driver.
pub fn to_host<S: Sys + ?Sized>(sys: &mut S, card: &Card, vmid: &str) -> Result<Report, String> {
    let mut st = Steps::new(sys);
    to_host_inner(&mut st, card, vmid)?;
    Ok(st.report)
}

fn to_host_inner<S: Sys + ?Sized>(
    st: &mut Steps<'_, S>,
    card: &Card,
    vmid: &str,
) -> Result<(), String> {
    let drv = st.sys.driver(&card.bdf);
    st.done(format!(
        "observed: driver {}",
        drv.as_deref().unwrap_or("none")
    ));
    if drv.as_deref() == Some(NVIDIA) && smi_sees(st.sys, &card.uuid) {
        finish_back(st, card);
        st.report.already = true;
        return Ok(());
    }
    if vm_running(st.sys, vmid)? {
        let _ = st.sys.run(&["qm", "shutdown", vmid, "--timeout", "120"]);
        if vm_running(st.sys, vmid)? {
            st.sys.say("  shutdown timed out: qm stop");
            st.sys.run(&["qm", "stop", vmid])?;
        }
        st.done(format!("VM {vmid} stopped"));
    }
    if drv.as_deref() == Some(VFIO) {
        let group = st.sys.iommu_group(&card.bdf);
        let devs: Vec<String> = group.iter().map(|g| format!("/dev/vfio/{g}")).collect();
        let mut waited = 0;
        while !devs.is_empty() && !st.sys.holders(&devs).is_empty() {
            if waited >= 30 {
                return Err(strand(
                    st.sys,
                    card,
                    &format!("{} still held after the VM stopped", devs.join(",")),
                ));
            }
            st.sys.sleep(Duration::from_secs(1));
            waited += 1;
        }
        if let Err(e) = st.sys.write(
            "/sys/bus/pci/drivers/vfio-pci/unbind",
            &card.bdf,
            UNBIND_WAIT,
        ) {
            return Err(strand(
                st.sys,
                card,
                &format!("vfio-pci unbind failed: {e}"),
            ));
        }
        st.done("unbound from vfio-pci");
    }
    // A newline clears the override (an empty write is refused by some kernels).
    st.sys.write(
        &format!("{}/driver_override", card.dev()),
        "\n",
        Duration::from_secs(5),
    )?;
    for i in 1..=BIND_TRIES {
        if bind_nvidia(st, card) {
            st.done(format!("bound to nvidia (try {i})"));
            finish_back(st, card);
            return Ok(());
        }
        st.sys
            .say(&format!("  nvidia bind try {i} did not bring the card up"));
        st.sys.sleep(Duration::from_secs(5));
    }
    // Last resort before stranding: a bus reset, then bind once more.
    if let Some(d) = st.sys.driver(&card.bdf) {
        let _ = st.sys.write(
            &format!("/sys/bus/pci/drivers/{d}/unbind"),
            &card.bdf,
            UNBIND_WAIT,
        );
    }
    match st.sys.write(
        &format!("{}/reset", card.dev()),
        "1",
        Duration::from_secs(30),
    ) {
        Ok(()) => st.done("bus reset"),
        Err(e) => st.sys.say(&format!("  bus reset failed: {e}")),
    }
    if bind_nvidia(st, card) {
        st.done("bound to nvidia after the bus reset");
        finish_back(st, card);
        return Ok(());
    }
    Err(strand(
        st.sys,
        card,
        &format!(
            "nvidia bind failed {BIND_TRIES} times and after a bus reset (driver now {})",
            st.sys.driver(&card.bdf).as_deref().unwrap_or("none")
        ),
    ))
}

/// One direct bind (`drivers_probe` gives EINVAL on this host), then up to [`BIND_WAIT`] for
/// `nvidia-smi` to list the card.
fn bind_nvidia<S: Sys + ?Sized>(st: &mut Steps<'_, S>, card: &Card) -> bool {
    if st.sys.driver(&card.bdf).as_deref() != Some(NVIDIA)
        && let Err(e) = st
            .sys
            .write("/sys/bus/pci/drivers/nvidia/bind", &card.bdf, BIND_WAIT)
    {
        // EBUSY can mean the bind raced a probe that got there first: look before giving up.
        st.sys.say(&format!("  nvidia bind: {e}"));
        for _ in 0..3 {
            st.sys.sleep(Duration::from_secs(1));
            if st.sys.driver(&card.bdf).as_deref() == Some(NVIDIA) {
                break;
            }
        }
        if st.sys.driver(&card.bdf).as_deref() != Some(NVIDIA) {
            return false;
        }
    }
    for _ in 0..BIND_WAIT.as_secs() {
        if st.sys.driver(&card.bdf).as_deref() == Some(NVIDIA) && smi_sees(st.sys, &card.uuid) {
            return true;
        }
        st.sys.sleep(Duration::from_secs(1));
    }
    false
}

fn finish_back<S: Sys + ?Sized>(st: &mut Steps<'_, S>, card: &Card) {
    if let Err(e) = st.sys.run(&["nvidia-smi", "-i", &card.uuid, "-pm", "1"]) {
        st.sys.say(&format!("  warning: -pm 1: {e}"));
    }
    match hostd_note(
        st.sys,
        ToHostd::CardBack {
            card: card.label.clone(),
        },
    ) {
        Some(FromHostd::AssertResult(a)) => st.done(format!(
            "hostd: card.back, assert {}: {}",
            if a.ok { "ok" } else { "FAILED" },
            a.summary
        )),
        _ => st.done("hostd: card.back"),
    }
}

/// The real host: sysfs, /proc, `qm`, `nvidia-smi`, hostd's socket.
#[cfg(unix)]
pub struct HostSys {
    pub socket: std::path::PathBuf,
    pub nvidia_smi: Vec<String>,
    next_id: u64,
}

#[cfg(unix)]
impl HostSys {
    pub fn new(socket: std::path::PathBuf, nvidia_smi: Vec<String>) -> HostSys {
        HostSys {
            socket,
            nvidia_smi,
            next_id: 1,
        }
    }

    fn connect(&self, timeout: Duration) -> Result<std::os::unix::net::UnixStream, String> {
        let s = std::os::unix::net::UnixStream::connect(&self.socket)
            .map_err(|e| format!("{}: {e}", self.socket.display()))?;
        s.set_read_timeout(Some(timeout))
            .map_err(|e| e.to_string())?;
        s.set_write_timeout(Some(Duration::from_secs(5)))
            .map_err(|e| e.to_string())?;
        Ok(s)
    }

    fn send(
        &mut self,
        s: &mut std::os::unix::net::UnixStream,
        msg: ToHostd,
    ) -> Result<u64, String> {
        use std::io::Write;
        let id = self.next_id;
        self.next_id += 1;
        let mut line = serde_json::to_vec(&crate::protocol::Envelope::new(Some(id), msg))
            .map_err(|e| e.to_string())?;
        line.push(b'\n');
        s.write_all(&line).map_err(|e| e.to_string())?;
        Ok(id)
    }
}

#[cfg(unix)]
fn container_of(pid: u32) -> Option<String> {
    let cg = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    for part in cg.split(['/', '\n']) {
        let id = part
            .strip_prefix("docker-")
            .and_then(|p| p.strip_suffix(".scope"))
            .unwrap_or(part);
        if id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(id[..12].to_string());
        }
    }
    None
}

#[cfg(unix)]
impl Sys for HostSys {
    fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    fn write(&mut self, path: &str, data: &str, timeout: Duration) -> Result<(), String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let (p, d) = (path.to_string(), data.to_string());
        // A sysfs write can block for as long as the driver waits on a holder: on a thread, so
        // a hang is reported rather than inherited.
        std::thread::spawn(move || {
            let r = std::fs::OpenOptions::new()
                .write(true)
                .open(&p)
                .and_then(|mut f| std::io::Write::write_all(&mut f, d.as_bytes()));
            let _ = tx.send(r);
        });
        match rx.recv_timeout(timeout) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(format!("{path}: {e}")),
            Err(_) => Err(format!(
                "{path}: no answer in {} s (hung)",
                timeout.as_secs()
            )),
        }
    }

    fn driver(&self, bdf: &str) -> Option<String> {
        std::fs::read_link(format!("/sys/bus/pci/devices/{bdf}/driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
    }

    fn iommu_group(&self, bdf: &str) -> Option<String> {
        std::fs::read_link(format!("/sys/bus/pci/devices/{bdf}/iommu_group"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
    }

    fn run(&mut self, argv: &[&str]) -> Result<String, String> {
        let mut argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        if argv[0] == "nvidia-smi" && !self.nvidia_smi.is_empty() {
            argv.splice(0..1, self.nvidia_smi.iter().cloned());
        }
        let out = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .output()
            .map_err(|e| format!("{}: {e}", argv[0]))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            // qm's errors repeat the whole kvm command line: keep the end, where the reason is.
            let err = String::from_utf8_lossy(&out.stderr);
            let err = err.trim();
            let cut = err.char_indices().rev().nth(400).map_or(0, |(i, _)| i);
            Err(format!(
                "{} failed ({}): {}{}",
                argv[..argv.len().min(3)].join(" "),
                out.status,
                if cut > 0 { "…" } else { "" },
                &err[cut..]
            ))
        }
    }

    fn holders(&self, devs: &[String]) -> Vec<Holder> {
        let me = std::process::id();
        let mut out = Vec::new();
        if devs.is_empty() {
            return out;
        }
        let Ok(rd) = std::fs::read_dir("/proc") else {
            return out;
        };
        for e in rd.flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            if pid == me {
                continue;
            }
            let Ok(fds) = std::fs::read_dir(e.path().join("fd")) else {
                continue;
            };
            let holds = fds.flatten().any(|fd| {
                std::fs::read_link(fd.path())
                    .ok()
                    .and_then(|t| t.to_str().map(String::from))
                    .is_some_and(|t| devs.contains(&t))
            });
            if holds {
                out.push(Holder {
                    pid,
                    comm: std::fs::read_to_string(e.path().join("comm"))
                        .unwrap_or_default()
                        .trim()
                        .to_string(),
                    container: container_of(pid),
                });
            }
        }
        out
    }

    fn hostd(&mut self, msg: ToHostd) -> Result<FromHostd, String> {
        use std::io::BufRead;
        let mut s = self.connect(Duration::from_secs(60))?;
        let id = self.send(&mut s, msg)?;
        let mut r = std::io::BufReader::new(s);
        let mut line = String::new();
        loop {
            line.clear();
            if r.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
                return Err("hostd closed the connection".into());
            }
            if let Ok(env) =
                serde_json::from_str::<crate::protocol::Envelope<FromHostd>>(line.trim())
                && env.id == Some(id)
            {
                return Ok(env.msg);
            }
        }
    }

    fn wait_telemetry(&mut self, uuid: &str, timeout: Duration) -> Result<(), String> {
        use std::io::BufRead;
        let deadline = Instant::now() + timeout;
        let mut last_err = String::from("no telemetry batch yet");
        while Instant::now() < deadline {
            let mut s = match self.connect(Duration::from_secs(10)) {
                Ok(s) => s,
                Err(e) => {
                    last_err = e;
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
            };
            self.send(
                &mut s,
                ToHostd::TelemetrySubscribe(crate::protocol::Rates::default()),
            )?;
            let mut r = std::io::BufReader::new(s);
            let mut line = String::new();
            while Instant::now() < deadline {
                line.clear();
                match r.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(e) => {
                        last_err = e.to_string();
                        break;
                    }
                }
                let Ok(env) =
                    serde_json::from_str::<crate::protocol::Envelope<FromHostd>>(line.trim())
                else {
                    continue;
                };
                if let FromHostd::Telemetry(b) = env.msg {
                    let now = orca_sensors::now_ms();
                    if b.gpus.values().any(|g| {
                        g.uuid == uuid
                            && now - g.ts <= crate::vmtele::STALE_MS
                            && (g.core_c.is_some() || g.mem_temp_c.is_some())
                    }) {
                        return Ok(());
                    }
                    last_err = format!("no fresh sample for {uuid} in hostd's telemetry");
                }
            }
        }
        Err(format!("{} s: {last_err}", timeout.as_secs()))
    }

    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }

    fn say(&mut self, line: &str) {
        println!("{line}");
    }
}

#[cfg(test)]
mod tests;
