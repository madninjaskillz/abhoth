//! `abhoth-hostd gpu-residence status|to-vm|to-host --cards X,Y --vm N`: moves GPUs between the
//! host's nvidia driver and a VM (VFIO passthrough), and tells hostd (`card.away` /
//! `card.back`) so clock control pauses and resumes around the move. One shared VM holds
//! every passed-through card (phase 1c, [`to_vm_set`] / [`to_host_set`]): its `hostpciN`
//! lines follow the cards, and a move restarts it.
//!
//! ```text
//! to-vm:   holders? ─▶ card.away ─▶ [persistence lock ─▶ -pm 0 ─▶ unbind nvidia (30 s, hang =
//!          stranded) ─▶ unlock]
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
//! gets a `hostpciN: <bus>,pcie=1` line per card in it, and must carry the telemetry port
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
    /// Takes the GPU persistence lock ([`crate::persistenced::PmLock`]), held while the guard
    /// lives: from a card's `-pm 0` to its nvidia unbind, so hostd does not restart
    /// nvidia-persistenced (which re-opens every card) in between. `None` where there is no
    /// lock to take.
    fn persistence_lock(&mut self) -> Result<Option<crate::persistenced::PmLock>, String> {
        Ok(None)
    }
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

/// Gives the card to VM `vmid` (which must be stopped, or already hold it).
pub fn to_vm<S: Sys + ?Sized>(
    sys: &mut S,
    card: &Card,
    vmid: &str,
    stop_holders: bool,
) -> Result<Report, String> {
    let one = [card.clone()];
    to_vm_set(sys, &one, &one, vmid, stop_holders, false)
}

/// Gives `cards` to VM `vmid`, beside the cards it already holds (phase 1c: one shared VM
/// holds every nvdriver card). The VM is restarted for it, so with the VM running this needs
/// `restart_vm` (the caller has taken every card in it offline first). `known`: every card in
/// the policy, to name and watch the cards the VM already holds (by bus address).
///
/// Order: check every card can leave → stop the VM → each card off nvidia onto vfio-pci →
/// add the missing `hostpciN` lines → start the VM → telemetry from every card in it. A card
/// that cannot be prepared aborts the move (the cards prepared so far go back, the VM starts
/// again with what it had); a VM that does not start or report sends every card in it home.
pub fn to_vm_set<S: Sys + ?Sized>(
    sys: &mut S,
    cards: &[Card],
    known: &[Card],
    vmid: &str,
    stop_holders: bool,
    restart_vm: bool,
) -> Result<Report, String> {
    let mut st = Steps::new(sys);
    let running = vm_running(st.sys, vmid)?;
    let cfg = vm_hostpci(st.sys, vmid);
    let listed = |c: &Card| cfg.iter().any(|(_, b)| *b == c.bdf);
    let drivers: Vec<Option<String>> = cards.iter().map(|c| st.sys.driver(&c.bdf)).collect();
    st.done(format!(
        "observed: {}; VM {vmid} {} with {}",
        cards
            .iter()
            .zip(&drivers)
            .map(|(c, d)| format!("{} on {}", c.label, d.as_deref().unwrap_or("no driver")))
            .collect::<Vec<_>>()
            .join(", "),
        if running { "running" } else { "stopped" },
        if cfg.is_empty() {
            "no cards".to_string()
        } else {
            cfg.iter()
                .map(|(_, b)| b.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        }
    ));
    let inside = |i: usize| drivers[i].as_deref() == Some(VFIO) && listed(&cards[i]);
    if running && (0..cards.len()).all(inside) {
        for c in cards {
            hostd_note(st.sys, away_msg(c, vmid));
            st.sys.wait_telemetry(&c.uuid, TELE_WAIT).map_err(|e| {
                format!(
                    "card {} is in VM {vmid} but its telemetry is missing: {e}",
                    c.label
                )
            })?;
        }
        st.done("already in the VM; telemetry fresh");
        st.report.already = true;
        return Ok(st.report);
    }
    if running && !restart_vm {
        let out: Vec<String> = (0..cards.len())
            .filter(|i| !inside(*i))
            .map(|i| {
                format!(
                    "{} (on {})",
                    cards[i].label,
                    drivers[i].as_deref().unwrap_or("no driver")
                )
            })
            .collect();
        return Err(format!(
            "VM {vmid} is running without card {}: stop the VM first, or pass --restart-vm \
             (every card in it goes offline while it restarts)",
            out.join(", ")
        ));
    }
    // Every card must be free to go before anything is touched.
    let mut plans: Vec<(&Card, Vec<String>)> = Vec::new();
    for (i, c) in cards.iter().enumerate() {
        if !inside(i) {
            plans.push((c, preflight(st.sys, c, stop_holders)?));
        }
    }
    let before: Vec<Card> = cfg_cards(&cfg, known, cards);
    if running {
        stop_vm(&mut st, vmid)?;
    }
    let mut done: Vec<Card> = Vec::new();
    for (c, containers) in &plans {
        if let Err(e) = onto_vfio(&mut st, c, vmid, containers) {
            for d in &done {
                let _ = to_host_inner(&mut st, d, vmid);
            }
            if running && !before.is_empty() {
                st.sys
                    .say("  the move is off: starting the VM again with the cards it had");
                let _ = start_and_check(&mut st, vmid, &before);
            }
            return Err(e);
        }
        done.push((*c).clone());
    }
    ensure_hostpci(&mut st, vmid, &cfg, cards)?;
    let mut all = before;
    for c in cards {
        if !all.iter().any(|a| a.bdf == c.bdf) {
            all.push(c.clone());
        }
    }
    start_and_check(&mut st, vmid, &all)?;
    Ok(st.report)
}

/// Can the card leave the host? The containers holding it (to stop), or why not.
fn preflight<S: Sys + ?Sized>(
    sys: &mut S,
    card: &Card,
    stop_holders: bool,
) -> Result<Vec<String>, String> {
    if sys.driver(&card.bdf).as_deref() != Some(NVIDIA) {
        return Ok(Vec::new());
    }
    let devs: Vec<String> = nvidia_dev(sys, card).into_iter().collect();
    let holders: Vec<Holder> = sys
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
    let mut containers: Vec<String> = holders.iter().filter_map(|h| h.container.clone()).collect();
    containers.sort();
    containers.dedup();
    if !containers.is_empty() && !stop_holders {
        return Err(format!(
            "card {} is in use by containers {}: move them off first (switch the layout), or \
             pass --stop-holders",
            card.label,
            containers.join(", ")
        ));
    }
    Ok(containers)
}

/// Takes the card off the host driver onto vfio-pci, with the VM stopped.
fn onto_vfio<S: Sys + ?Sized>(
    st: &mut Steps<'_, S>,
    card: &Card,
    vmid: &str,
    containers: &[String],
) -> Result<(), String> {
    if st.sys.driver(&card.bdf).as_deref() == Some(NVIDIA) {
        let devs: Vec<String> = nvidia_dev(st.sys, card).into_iter().collect();
        if !containers.is_empty() {
            for c in containers {
                st.sys.run(&["docker", "stop", c])?;
            }
            st.done(format!(
                "stopped containers {} (left stopped)",
                containers.join(", ")
            ));
        }
        hostd_note(st.sys, away_msg(card, vmid));
        st.done(format!(
            "hostd: card.away {} (clock control paused)",
            card.label
        ));
        // Held to the end of this block: past the unbind, or until the move gives up.
        let _pm_lock = match st.sys.persistence_lock() {
            Ok(l) => l,
            Err(e) => {
                st.sys.say(&format!(
                    "  warning: going on without the persistence lock: {e}"
                ));
                None
            }
        };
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
        st.done(format!("{} unbound from nvidia", card.label));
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
            to_host_inner(st, card, vmid)?;
            return Err(format!("card {}: binding vfio-pci failed", card.label));
        }
        st.done(format!("{} bound to vfio-pci", card.label));
    }
    Ok(())
}

/// `qm start` with a long timeout (VFIO pins all of the VM's RAM first).
fn qm_start<S: Sys + ?Sized>(st: &mut Steps<'_, S>, vmid: &str) -> Result<String, String> {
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
    started
}

/// Starts the VM and waits for every card in it to report. Either failing is a VM-wide
/// fault: every card in it goes home (and out of its config), the VM stays stopped.
fn start_and_check<S: Sys + ?Sized>(
    st: &mut Steps<'_, S>,
    vmid: &str,
    cards: &[Card],
) -> Result<(), String> {
    let started = qm_start(st, vmid);
    if let Err(e) = started {
        st.sys.say(&format!(
            "  qm start failed ({e}): every card in it goes home"
        ));
        all_home(st, vmid, cards);
        return Err(format!("VM {vmid} did not start: {e}"));
    }
    st.done(format!("VM {vmid} started"));
    for c in cards {
        if let Err(e) = st.sys.wait_telemetry(&c.uuid, TELE_WAIT) {
            st.sys.say(&format!(
                "  no telemetry for card {} from the VM ({e}): stopping it, every card in it \
                 goes home",
                c.label
            ));
            all_home(st, vmid, cards);
            return Err(format!(
                "VM {vmid} never reported card {}'s telemetry; the card is back on the host{}",
                c.label,
                if cards.len() > 1 {
                    ", and every other card in the VM with it"
                } else {
                    ""
                }
            ));
        }
    }
    st.done(format!(
        "VM telemetry fresh for {} (fans follow the VM)",
        cards
            .iter()
            .map(|c| c.label.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    ));
    Ok(())
}

/// A VM-wide fault: the VM stops and every card in it goes back to the host driver and out
/// of the VM's config (so a later `qm start` cannot take it again). Best effort per card.
fn all_home<S: Sys + ?Sized>(st: &mut Steps<'_, S>, vmid: &str, cards: &[Card]) {
    for c in cards {
        if let Err(e) = to_host_inner(st, c, vmid) {
            st.sys.say(&format!("  card {}: {e}", c.label));
        }
    }
    let cfg = vm_hostpci(st.sys, vmid);
    let _ = drop_hostpci(st, vmid, &cfg, cards);
}

fn stop_vm<S: Sys + ?Sized>(st: &mut Steps<'_, S>, vmid: &str) -> Result<(), String> {
    let _ = st.sys.run(&["qm", "shutdown", vmid, "--timeout", "120"]);
    if vm_running(st.sys, vmid)? {
        st.sys.say("  shutdown timed out: qm stop");
        st.sys.run(&["qm", "stop", vmid])?;
    }
    st.done(format!("VM {vmid} stopped"));
    Ok(())
}

/// The VM's passed-through devices from `qm config`: (`hostpciN`, full bus address).
fn vm_hostpci<S: Sys + ?Sized>(sys: &mut S, vmid: &str) -> Vec<(String, String)> {
    let out = sys.run(&["qm", "config", vmid]).unwrap_or_default();
    parse_hostpci(&out)
}

pub fn parse_hostpci(qm_config: &str) -> Vec<(String, String)> {
    qm_config
        .lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            let k = k.trim();
            let n = k.strip_prefix("hostpci")?;
            if n.is_empty() || !n.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let dev = v.trim().split(',').next()?.trim();
            if dev.is_empty() || dev.contains('=') {
                return None;
            }
            Some((k.to_string(), Card::new("", "", dev).bdf))
        })
        .collect()
}

/// The cards the VM's config holds, named from `known` (and `extra`), in config order.
fn cfg_cards(cfg: &[(String, String)], known: &[Card], extra: &[Card]) -> Vec<Card> {
    cfg.iter()
        .filter_map(|(_, b)| known.iter().chain(extra).find(|c| c.bdf == *b).cloned())
        .collect()
}

/// Adds a `hostpciN` line for each card the config lacks (first free N, PCIe).
fn ensure_hostpci<S: Sys + ?Sized>(
    st: &mut Steps<'_, S>,
    vmid: &str,
    cfg: &[(String, String)],
    cards: &[Card],
) -> Result<(), String> {
    let mut used: Vec<String> = cfg.iter().map(|(k, _)| k.clone()).collect();
    for c in cards {
        if cfg.iter().any(|(_, b)| *b == c.bdf) {
            continue;
        }
        let key = (0..16)
            .map(|n| format!("hostpci{n}"))
            .find(|k| !used.contains(k))
            .ok_or("no free hostpci slot")?;
        let val = format!("{},pcie=1", c.bdf);
        st.sys
            .run(&["qm", "set", vmid, &format!("--{key}"), &val])?;
        st.done(format!("VM {vmid}: {key} = card {} ({val})", c.label));
        used.push(key);
    }
    Ok(())
}

/// Removes the cards' `hostpciN` lines (the VM must be stopped).
fn drop_hostpci<S: Sys + ?Sized>(
    st: &mut Steps<'_, S>,
    vmid: &str,
    cfg: &[(String, String)],
    cards: &[Card],
) -> Result<(), String> {
    for (k, b) in cfg {
        if let Some(c) = cards.iter().find(|c| c.bdf == *b) {
            st.sys.run(&["qm", "set", vmid, "--delete", k])?;
            st.done(format!("VM {vmid}: {k} (card {}) removed", c.label));
        }
    }
    Ok(())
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
    let one = [card.clone()];
    to_host_set(sys, &one, &one, vmid)
}

/// Brings `cards` back from VM `vmid` to the host's nvidia driver and out of its config. The
/// VM stops for it; if it holds other cards it starts again with those (their engines were
/// taken offline by the caller), and a fault there sends them home too. Every card is tried
/// even when one fails; the errors come back together.
pub fn to_host_set<S: Sys + ?Sized>(
    sys: &mut S,
    cards: &[Card],
    known: &[Card],
    vmid: &str,
) -> Result<Report, String> {
    let mut st = Steps::new(sys);
    let running = vm_running(st.sys, vmid)?;
    let cfg = vm_hostpci(st.sys, vmid);
    let listed = |c: &Card| cfg.iter().any(|(_, b)| *b == c.bdf);
    let home: Vec<bool> = cards
        .iter()
        .map(|c| st.sys.driver(&c.bdf).as_deref() == Some(NVIDIA) && smi_sees(st.sys, &c.uuid))
        .collect();
    if home.iter().all(|h| *h) && !cards.iter().any(listed) {
        for c in cards {
            finish_back(&mut st, c);
        }
        st.report.already = true;
        return Ok(st.report);
    }
    let staying: Vec<Card> = cfg_cards(&cfg, known, &[])
        .into_iter()
        .filter(|k| !cards.iter().any(|c| c.bdf == k.bdf))
        .collect();
    let mut errs: Vec<String> = Vec::new();
    if running {
        stop_vm(&mut st, vmid)?;
    }
    for c in cards {
        if let Err(e) = to_host_inner(&mut st, c, vmid) {
            errs.push(e);
        }
    }
    drop_hostpci(&mut st, vmid, &cfg, cards)?;
    if running
        && !staying.is_empty()
        && let Err(e) = start_and_check(&mut st, vmid, &staying)
    {
        errs.push(e);
    }
    if errs.is_empty() {
        Ok(st.report)
    } else {
        Err(errs.join("; "))
    }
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
        stop_vm(st, vmid)?;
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

// ── the VM itself (asked for by the router: `abhoth-hostd vm status|start|stop`) ──────────────

/// What `vm status` reports.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct VmStatus {
    pub vm: String,
    pub running: bool,
    /// The policy's cards the VM's config holds (their labels), in config order.
    pub cards: Vec<String>,
    /// Passed-through devices that are no card of the policy (bus addresses).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other: Vec<String>,
}

pub fn vm_status<S: Sys + ?Sized>(
    sys: &mut S,
    vmid: &str,
    known: &[Card],
) -> Result<VmStatus, String> {
    let running = vm_running(sys, vmid)?;
    let (mut cards, mut other) = (Vec::new(), Vec::new());
    for (_, bdf) in vm_hostpci(sys, vmid) {
        match known.iter().find(|c| c.bdf == bdf) {
            Some(c) => cards.push(c.label.clone()),
            None => other.push(bdf),
        }
    }
    Ok(VmStatus {
        vm: vmid.to_string(),
        running,
        cards,
        other,
    })
}

/// Stops the VM (`qm shutdown`, then `qm stop`). Its cards stay where they are (on vfio-pci,
/// in its config): this is a stop someone asked for, not a fault. The caller tells the
/// watchdog ([`crate::vmwatch::set_quiet`]).
pub fn vm_stop<S: Sys + ?Sized>(sys: &mut S, vmid: &str) -> Result<Report, String> {
    let mut st = Steps::new(sys);
    if !vm_running(st.sys, vmid)? {
        st.done(format!("VM {vmid} already stopped"));
        st.report.already = true;
        return Ok(st.report);
    }
    stop_vm(&mut st, vmid)?;
    Ok(st.report)
}

/// Starts the VM with the cards its config holds and waits for their telemetry. Unlike a move
/// ([`to_vm_set`]), a failure here moves nothing: the VM and its cards are left as they are
/// for whoever asked to look at.
pub fn vm_start<S: Sys + ?Sized>(
    sys: &mut S,
    vmid: &str,
    known: &[Card],
) -> Result<Report, String> {
    let mut st = Steps::new(sys);
    let cfg = vm_hostpci(st.sys, vmid);
    let cards = cfg_cards(&cfg, known, &[]);
    for c in &cards {
        let d = st.sys.driver(&c.bdf);
        if d.as_deref() != Some(VFIO) {
            return Err(format!(
                "card {} is in VM {vmid}'s config but on {} (not vfio-pci): move it with                  `gpu-residence to-vm` or `to-host` first",
                c.label,
                d.as_deref().unwrap_or("no driver")
            ));
        }
    }
    if vm_running(st.sys, vmid)? {
        st.done(format!("VM {vmid} already running"));
        st.report.already = true;
    } else {
        qm_start(&mut st, vmid).map_err(|e| format!("VM {vmid} did not start: {e}"))?;
        st.done(format!("VM {vmid} started"));
    }
    for c in &cards {
        hostd_note(st.sys, away_msg(c, vmid));
        st.sys.wait_telemetry(&c.uuid, TELE_WAIT).map_err(|e| {
            format!(
                "VM {vmid} runs but card {}'s telemetry is missing: {e}",
                c.label
            )
        })?;
    }
    if !cards.is_empty() {
        st.done("VM telemetry fresh");
    }
    Ok(st.report)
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

    fn persistence_lock(&mut self) -> Result<Option<crate::persistenced::PmLock>, String> {
        let dir = self
            .socket
            .parent()
            .ok_or_else(|| "hostd's socket has no run dir".to_string())?;
        crate::persistenced::PmLock::acquire(dir, crate::persistenced::MOVE_LOCK_WAIT).map(Some)
    }
}

#[cfg(test)]
mod tests;
