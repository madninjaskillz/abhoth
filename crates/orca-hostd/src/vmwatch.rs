//! The VM health watchdog (phase 1b): guards a GPU passed through to a VM, where the host's
//! own safety nets (clock controller, nvidia-smi on the host) cannot see it.
//!
//! Per watched card, from the VM's telemetry ([`crate::vmtele`]) while the card is away:
//! - **L1 (pause):** core or memory temperature over its limit for `hold_s` → run the
//!   card's `step_down` command: since 2026-12-06 `abhoth-vm-pause` (take the card offline in
//!   the router so its engine stops and it cools, save stock HBM clock for the next VM restart;
//!   no live clock change, no engine restart: those wedged card A three times that day). The
//!   card stays paused until a human clears the latch and brings it online.
//! - **L2 (roll back):** still hot `escalate_s` after L1, or no fresh telemetry for `lost_s`
//!   (`boot_grace_s` after the card went away, before its first sample) → run `rollback`
//!   (the card goes back to the host driver and its engine with it).
//!
//! Each level fires once and **latches** (`vm-watchdog.json` in the state dir, kept across
//! restarts): a latched card is reminded as a Critical `vm.watchdog` event every
//! `remind_s`, so its alert stays open until someone clears the latch
//! (`abhoth-hostd vm-watchdog clear --card B`, which `abhoth-rollback-vm --undo` runs).
//! The config is `vm-watchdog.toml` next to the limits file (root-owned); none = off.
//!
//! **Xid (2026-12-06):** an NVIDIA Xid the guest kernel reports for a watched card (forwarded
//! by the VM's telemetry sender) is an incident: the card latches L1 and its `xid_step_down`
//! command runs (`abhoth-vm-stepdown --save-only`: lower that card's SAVED HBM default a few
//! steps; the live clock and the engine are never touched, since a live HBM change plus an
//! engine restart wedged card A on 2026-12-06); then a Critical `vm.watchdog` event names the
//! card, the Xid code and the new default (taking effect at the next VM restart). Xids of
//! the same card within `xid_debounce_s` of an incident are the same fault: logged, no second
//! step-down. Nothing restarts the VM for an Xid: a card that stays wedged is a human's call.
//!
//! **One shared VM (phase 1c):** with a `[vm]` table, an L2 on any card is a VM-wide fault:
//! every watched card that is away latches L2 with it and `[vm] rollback` runs once (all the
//! cards go home together; a move restarts the VM anyway). L1 stays per card (the HBM
//! overclock is set per card through `v100_hbm_ndiv_map`).
//!
//! **Intended silence (2026-12-08):** a VM stop, start or card move that someone asked for
//! makes the VM's telemetry go quiet on purpose. `vm-quiet.json` in the state dir ([`Quiet`],
//! written by `abhoth-hostd vm start|stop`, `gpu-residence to-vm|to-host` and
//! `vm-watchdog quiet`) says so: while it holds, missing telemetry is not a fault (no L2),
//! and when it ends each card gets `lost_s` again before its silence counts. A hot card is
//! still acted on. Without it, on 2026-12-07 a driver install that stopped the guest's
//! telemetry for 120 s sent every card home.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use orca_sensors::samples::GpuSample;
use serde::{Deserialize, Serialize};

pub use orca_sensors::TimestampMs;

fn d_temp() -> f64 {
    85.0
}
fn d_mem_temp() -> f64 {
    90.0
}
fn d_hold() -> u64 {
    30
}
fn d_escalate() -> u64 {
    180
}
fn d_lost() -> u64 {
    120
}
fn d_boot_grace() -> u64 {
    1800
}
fn d_remind() -> u64 {
    600
}
fn d_true() -> bool {
    true
}
fn d_xid_debounce() -> u64 {
    600
}

/// One watched card.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CardRule {
    /// The card label (as in `card.away`).
    pub card: String,
    pub uuid: String,
    #[serde(default = "d_temp")]
    pub temp_c: f64,
    #[serde(default = "d_mem_temp")]
    pub mem_temp_c: f64,
    #[serde(default = "d_hold")]
    pub hold_s: u64,
    #[serde(default = "d_escalate")]
    pub escalate_s: u64,
    #[serde(default = "d_lost")]
    pub lost_s: u64,
    #[serde(default = "d_boot_grace")]
    pub boot_grace_s: u64,
    /// argv of the L1 command (empty: L1 only alerts).
    #[serde(default)]
    pub step_down: Vec<String>,
    /// argv of the L2 command (empty: L2 only alerts).
    #[serde(default)]
    pub rollback: Vec<String>,
    /// argv run on an Xid incident, with `--xid <code>` appended (empty: an Xid only alerts).
    #[serde(default)]
    pub xid_step_down: Vec<String>,
    /// Xids of this card within this long of an incident belong to it (no second step-down).
    #[serde(default = "d_xid_debounce")]
    pub xid_debounce_s: u64,
}

/// The VM the watched cards share.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VmRule {
    /// argv of the VM-wide L2 command (every card home), run in place of the cards' own.
    #[serde(default)]
    pub rollback: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "d_true")]
    pub enabled: bool,
    #[serde(default = "d_remind")]
    pub remind_s: u64,
    #[serde(default)]
    pub vm: Option<VmRule>,
    #[serde(default, rename = "card")]
    pub cards: Vec<CardRule>,
}

/// An L2 on `trigger` with a `[vm]` rule: the cards that latch with it (every watched card
/// away now and not latched at L2 yet, `trigger` first) and the command. `None`: no `[vm]`
/// rule (the card's own L2).
pub fn vm_wide(
    cfg: &Config,
    trigger: &str,
    away: &[String],
    latches: &Latches,
) -> Option<(Vec<String>, Vec<String>)> {
    let vm = cfg.vm.as_ref()?;
    let mut cards = vec![trigger.to_string()];
    for r in &cfg.cards {
        if r.card != trigger
            && away.contains(&r.card)
            && latches.get(&r.card).is_none_or(|l| l.level < 2)
        {
            cards.push(r.card.clone());
        }
    }
    Some((cards, vm.rollback.clone()))
}

impl Config {
    pub fn load(path: &Path) -> Result<Option<Config>, String> {
        match std::fs::read_to_string(path) {
            Ok(t) => toml::from_str(&t)
                .map(Some)
                .map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }
}

/// A latched level (1 = stepped down, 2 = rolled back).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Latch {
    pub level: u8,
    pub since: TimestampMs,
    pub reason: String,
}

pub type Latches = BTreeMap<String, Latch>;

pub fn latch_path(state_dir: &Path) -> PathBuf {
    state_dir.join("vm-watchdog.json")
}

pub fn load_latches(path: &Path) -> Latches {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_latches(path: &Path, l: &Latches) -> std::io::Result<()> {
    let j = serde_json::to_vec_pretty(l).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, j)?;
    std::fs::rename(tmp, path)
}

/// Telemetry silence that was asked for (`vm-quiet.json`): no "lost VM" verdict while it holds.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Quiet {
    /// When it ends (`None`: until it is cleared, e.g. a VM stopped on request).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<TimestampMs>,
    pub since: TimestampMs,
    pub reason: String,
}

impl Quiet {
    pub fn holds(&self, now: TimestampMs) -> bool {
        self.until.is_none_or(|u| now < u)
    }
}

pub fn quiet_path(state_dir: &Path) -> PathBuf {
    state_dir.join("vm-quiet.json")
}

/// The quiet in force now, if any (an expired or unreadable file is none).
pub fn load_quiet(path: &Path, now: TimestampMs) -> Option<Quiet> {
    let q: Quiet = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    q.holds(now).then_some(q)
}

/// Starts (or replaces) the quiet: for `seconds`, or until cleared when `None`.
pub fn set_quiet(
    path: &Path,
    now: TimestampMs,
    seconds: Option<u64>,
    reason: &str,
) -> std::io::Result<()> {
    let q = Quiet {
        until: seconds.map(|s| now + s as i64 * 1000),
        since: now,
        reason: reason.to_string(),
    };
    let j = serde_json::to_vec_pretty(&q).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, j)?;
    std::fs::rename(tmp, path)
}

pub fn clear_quiet(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// A silent card during a quiet: nothing is decided, and its watch starts again from `now`,
/// so once the quiet ends it has `lost_s` (or what is left of its boot grace) to report.
pub fn hush(track: &mut Track, now: TimestampMs) {
    track.hot_since = None;
    track.last_seen = None;
    track.watching = Some(now);
}

/// Per-card memory between ticks.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Track {
    pub hot_since: Option<TimestampMs>,
    pub last_seen: Option<TimestampMs>,
    /// When this hostd began watching the card (a restart starts again: the VM's telemetry
    /// needs a moment to reach the new process).
    pub watching: Option<TimestampMs>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    StepDown { card: String, reason: String },
    Rollback { card: String, reason: String },
}

/// One decision for one card. `away_since`: when the card went to its VM (`None`: it is on
/// the host, nothing to watch). `sample`: its fresh VM sample, if any.
pub fn decide(
    rule: &CardRule,
    track: &mut Track,
    latch: Option<&Latch>,
    away_since: Option<TimestampMs>,
    sample: Option<&GpuSample>,
    now: TimestampMs,
) -> Option<Action> {
    let Some(since) = away_since else {
        *track = Track::default();
        return None;
    };
    let watching = *track.watching.get_or_insert(now);
    let level = latch.map(|l| l.level).unwrap_or(0);
    if level >= 2 {
        return None;
    }
    let card = rule.card.clone();
    match sample {
        Some(s) => {
            track.last_seen = Some(now);
            let core = s.core_c.filter(|t| *t > rule.temp_c);
            let mem = s.mem_temp_c.filter(|t| *t > rule.mem_temp_c);
            if core.is_none() && mem.is_none() {
                track.hot_since = None;
                return None;
            }
            let hot = *track.hot_since.get_or_insert(now);
            let what = match (core, mem) {
                (Some(c), _) => format!("core {c:.0} °C > {:.0}", rule.temp_c),
                (_, Some(m)) => format!("memory {m:.0} °C > {:.0}", rule.mem_temp_c),
                _ => unreachable!(),
            };
            let secs = |ms: i64| ms / 1000;
            if level == 0 && secs(now - hot) >= rule.hold_s as i64 {
                return Some(Action::StepDown {
                    card,
                    reason: format!("{what} for {}s", secs(now - hot)),
                });
            }
            if level == 1
                && let Some(l) = latch
                && secs(now - l.since.max(hot)) >= rule.escalate_s as i64
            {
                return Some(Action::Rollback {
                    card,
                    reason: format!("{what} {}s after the step-down", secs(now - l.since)),
                });
            }
            None
        }
        None => {
            track.hot_since = None;
            // Seen before: `lost_s` since then. Never seen by this process: the boot grace
            // from when the card went away, but never less than `lost_s` from when this
            // hostd started watching (a hostd restart long after the move is not a lost VM).
            let (from, deadline) = match track.last_seen {
                Some(t) => (t, t + rule.lost_s as i64 * 1000),
                None => (
                    since.min(watching),
                    (since + rule.boot_grace_s as i64 * 1000)
                        .max(watching + rule.lost_s as i64 * 1000),
                ),
            };
            if now >= deadline {
                return Some(Action::Rollback {
                    card,
                    reason: format!("no telemetry from the VM for {}s", (now - from) / 1000),
                });
            }
            None
        }
    }
}

/// What a level's action is called in its alert.
pub fn action_text(level: u8) -> &'static str {
    if level == 1 {
        "pausing the card (taken offline; stock HBM clock saved for the next VM restart)"
    } else {
        "rolling back"
    }
}

/// What an Xid report means for its card's watch.
#[derive(Debug, Clone, PartialEq)]
pub enum XidVerdict {
    /// No watched card has this UUID.
    Unwatched,
    /// Part of the incident that began at the given time (no action).
    SameIncident(TimestampMs),
    /// A new incident: latch, step down, alert.
    Incident,
}

/// One Xid against the last incident of its card (`last`: when that began).
pub fn xid_verdict(
    rule: Option<&CardRule>,
    last: Option<TimestampMs>,
    now: TimestampMs,
) -> XidVerdict {
    let Some(rule) = rule else {
        return XidVerdict::Unwatched;
    };
    match last {
        Some(t) if now - t < rule.xid_debounce_s as i64 * 1000 => XidVerdict::SameIncident(t),
        _ => XidVerdict::Incident,
    }
}

/// The alert text of an Xid incident, from the step-down command's result (its last line
/// says what it did, e.g. `saved HBM default 1026 MHz -> 972 MHz (NDIV 76 -> 72) …`).
pub fn xid_message(card: &str, x: &crate::vmtele::Xid, result: &Result<String, String>) -> String {
    let what = match result {
        Ok(s) if s.is_empty() => "no step-down configured".to_string(),
        Ok(s) => s.clone(),
        Err(e) => format!("step-down FAILED: {e}"),
    };
    let detail: String = x.detail.chars().take(120).collect();
    format!("card {card}: Xid {} ({detail}): {what}", x.code)
}

/// Run an Xid step-down: `Ok(last line of its output)`, or `Err` with the failure.
async fn xid_step_down(argv: &[String], code: u32) -> Result<String, String> {
    let Some((prog, args)) = argv.split_first() else {
        return Ok(String::new());
    };
    let out = tokio::process::Command::new(prog)
        .args(args)
        .arg("--xid")
        .arg(code.to_string())
        .kill_on_drop(false)
        .output()
        .await
        .map_err(|e| format!("{prog}: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let last = |t: &str| {
        t.lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim()
            .chars()
            .take(200)
            .collect::<String>()
    };
    if out.status.success() {
        Ok(last(&text))
    } else {
        Err(format!(
            "{}: {}",
            out.status,
            last(&format!("{text}\n{err}"))
        ))
    }
}

/// The running watchdog: reads the VM telemetry and residence every 2 s.
pub fn spawn(
    shared: Arc<crate::daemon::Shared>,
    vm: Arc<crate::vmtele::VmTele>,
    config: PathBuf,
    latches: PathBuf,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tracks: BTreeMap<String, Track> = BTreeMap::new();
        let mut reminded: BTreeMap<String, TimestampMs> = BTreeMap::new();
        let mut warned = String::new();
        let mut xid_last: BTreeMap<String, TimestampMs> = BTreeMap::new();
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
        loop {
            tick.tick().await;
            // Taken every tick, so a paused watchdog does not act on old reports later.
            let xids = vm.take_xids();
            let cfg = match Config::load(&config) {
                Ok(Some(c)) if c.enabled => c,
                Ok(_) => {
                    for x in &xids {
                        eprintln!(
                            "hostd: vm-watchdog off: Xid {} on {} ({}) not acted on",
                            x.code, x.uuid, x.detail
                        );
                    }
                    continue;
                }
                Err(e) => {
                    if e != warned {
                        eprintln!("hostd: vm-watchdog: {e}");
                        warned = e;
                    }
                    continue;
                }
            };
            let now = orca_sensors::now_ms();
            let mut l = load_latches(&latches);
            for x in xids {
                let rule = cfg
                    .cards
                    .iter()
                    .find(|r| r.uuid.eq_ignore_ascii_case(&x.uuid));
                let card = rule
                    .map(|r| r.card.clone())
                    .unwrap_or_else(|| x.uuid.clone());
                match xid_verdict(rule, xid_last.get(&card).copied(), now) {
                    XidVerdict::Unwatched => {
                        shared.event(
                            "vm.watchdog",
                            orca_sensors::feed::Severity::Critical,
                            format!("unwatched GPU {}: Xid {} ({})", x.uuid, x.code, x.detail),
                            serde_json::json!({"card": card, "xid": x.code, "action": "xid"}),
                        );
                    }
                    XidVerdict::SameIncident(t) => {
                        eprintln!(
                            "hostd: vm-watchdog: card {card}: Xid {} ({}) is part of the incident from {}s ago",
                            x.code,
                            x.detail,
                            (now - t) / 1000
                        );
                    }
                    XidVerdict::Incident => {
                        let rule = rule.expect("watched");
                        xid_last.insert(card.clone(), now);
                        if l.get(&card).is_none_or(|x| x.level < 1) {
                            l.insert(
                                card.clone(),
                                Latch {
                                    level: 1,
                                    since: now,
                                    reason: format!("Xid {}", x.code),
                                },
                            );
                            if let Err(e) = save_latches(&latches, &l) {
                                eprintln!("hostd: vm-watchdog: {}: {e}", latches.display());
                            }
                        }
                        reminded.insert(card.clone(), now);
                        let shared = shared.clone();
                        let argv = rule.xid_step_down.clone();
                        let incident = now;
                        tokio::spawn(async move {
                            let r = xid_step_down(&argv, x.code).await;
                            let msg = xid_message(&card, &x, &r);
                            eprintln!("hostd: vm-watchdog: {msg}");
                            shared.event(
                                "vm.watchdog",
                                orca_sensors::feed::Severity::Critical,
                                msg,
                                serde_json::json!({
                                    "card": card, "level": 1, "xid": x.code, "bus": x.bus,
                                    "incident": incident,
                                    "action": "xid step-down", "ok": r.is_ok(),
                                    "result": match &r { Ok(s) | Err(s) => s.clone() },
                                }),
                            );
                        });
                    }
                }
            }
            let fresh = vm.fresh(now);
            let away = shared.away_cards();
            let quiet = load_quiet(&quiet_path(latches.parent().unwrap_or(Path::new("."))), now);
            for rule in &cfg.cards {
                let away_since = away
                    .get(&rule.card)
                    .filter(|a| !a.stranded)
                    .map(|a| a.since);
                let sample = fresh
                    .iter()
                    .find(|s| s.uuid.eq_ignore_ascii_case(&rule.uuid));
                let track = tracks.entry(rule.card.clone()).or_default();
                if quiet.is_some() && sample.is_none() && away_since.is_some() {
                    hush(track, now);
                    continue;
                }
                if let Some(a) = decide(rule, track, l.get(&rule.card), away_since, sample, now) {
                    let (level, reason, argv) = match &a {
                        Action::StepDown { reason, .. } => (1u8, reason.clone(), &rule.step_down),
                        Action::Rollback { reason, .. } => (2u8, reason.clone(), &rule.rollback),
                    };
                    let away_now: Vec<String> = away
                        .iter()
                        .filter(|(_, a)| !a.stranded)
                        .map(|(c, _)| c.clone())
                        .collect();
                    let wide = if level == 2 {
                        vm_wide(&cfg, &rule.card, &away_now, &l)
                    } else {
                        None
                    };
                    let (cards, argv, reason) = match wide {
                        Some((cards, argv)) => {
                            let r = format!("VM-wide, from card {}: {reason}", rule.card);
                            (cards, argv, r)
                        }
                        None => (vec![rule.card.clone()], argv.clone(), reason),
                    };
                    for c in &cards {
                        l.insert(
                            c.clone(),
                            Latch {
                                level,
                                since: now,
                                reason: reason.clone(),
                            },
                        );
                        reminded.insert(c.clone(), now);
                    }
                    if let Err(e) = save_latches(&latches, &l) {
                        eprintln!("hostd: vm-watchdog: {}: {e}", latches.display());
                    }
                    let what = action_text(level);
                    let who = cards.join(", ");
                    shared.event(
                        "vm.watchdog",
                        orca_sensors::feed::Severity::Critical,
                        format!("card {who}: L{level} {what}: {reason}"),
                        serde_json::json!({"card": rule.card, "cards": cards, "level": level, "reason": reason, "action": what}),
                    );
                    run(shared.clone(), who, level, argv);
                }
            }
            // Latched cards stay alerted until the latch is cleared.
            for (card, latch) in &l {
                let due = reminded
                    .get(card)
                    .is_none_or(|t| now - t >= cfg.remind_s as i64 * 1000);
                if due {
                    reminded.insert(card.clone(), now);
                    shared.event(
                        "vm.watchdog",
                        orca_sensors::feed::Severity::Critical,
                        format!("card {card}: L{} latched: {}", latch.level, latch.reason),
                        serde_json::json!({"card": card, "level": latch.level, "reason": latch.reason, "action": "latched"}),
                    );
                }
            }
            reminded.retain(|c, _| l.contains_key(c));
        }
    })
}

fn run(shared: Arc<crate::daemon::Shared>, card: String, level: u8, argv: Vec<String>) {
    let Some((prog, args)) = argv.split_first() else {
        return;
    };
    let (prog, args) = (prog.clone(), args.to_vec());
    tokio::spawn(async move {
        let out = tokio::process::Command::new(&prog)
            .args(&args)
            .kill_on_drop(false)
            .output()
            .await;
        let (ok, detail) = match out {
            Ok(o) => {
                let mut t = String::from_utf8_lossy(&o.stdout).to_string();
                t.push_str(&String::from_utf8_lossy(&o.stderr));
                let n = t.chars().count();
                let tail: String = t.chars().skip(n.saturating_sub(400)).collect();
                (o.status.success(), format!("{}: {}", o.status, tail.trim()))
            }
            Err(e) => (false, format!("{prog}: {e}")),
        };
        shared.event(
            "vm.watchdog.action",
            if ok {
                orca_sensors::feed::Severity::Info
            } else {
                orca_sensors::feed::Severity::Critical
            },
            format!(
                "card {card}: L{level} action {}: {detail}",
                if ok { "done" } else { "FAILED" }
            ),
            serde_json::json!({"card": card, "level": level, "ok": ok}),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule() -> CardRule {
        toml::from_str::<Config>(
            r#"
            [[card]]
            card = "B"
            uuid = "GPU-b"
            step_down = ["/bin/true"]
            rollback = ["/bin/true"]
            "#,
        )
        .unwrap()
        .cards
        .remove(0)
    }

    fn s(core: f64) -> GpuSample {
        GpuSample {
            uuid: "GPU-b".into(),
            core_c: Some(core),
            ..Default::default()
        }
    }

    fn xid(code: u32, detail: &str) -> crate::vmtele::Xid {
        crate::vmtele::Xid {
            uuid: "GPU-b".into(),
            code,
            bus: "0000:02:00.0".into(),
            detail: detail.into(),
            at: 0,
            source: "900".into(),
        }
    }

    #[test]
    fn an_xid_is_one_incident_until_the_debounce_ends() {
        let r = rule();
        assert_eq!(r.xid_debounce_s, 600, "the default");
        assert_eq!(xid_verdict(None, None, 5), XidVerdict::Unwatched);
        assert_eq!(xid_verdict(Some(&r), None, 1_000), XidVerdict::Incident);
        // the same fault reports again a second later and ten minutes less a second later
        assert_eq!(
            xid_verdict(Some(&r), Some(1_000), 2_000),
            XidVerdict::SameIncident(1_000)
        );
        assert_eq!(
            xid_verdict(Some(&r), Some(1_000), 600_999),
            XidVerdict::SameIncident(1_000)
        );
        assert_eq!(
            xid_verdict(Some(&r), Some(1_000), 601_000),
            XidVerdict::Incident
        );
    }

    #[test]
    fn the_xid_alert_names_the_card_the_code_and_the_new_clock() {
        let x = xid(31, "FaultVA 0x7fdffa0e9000");
        let m = xid_message(
            "A",
            &x,
            &Ok("saved HBM default 1026 MHz -> 972 MHz (NDIV 76 -> 72) in /etc/abhoth/hbm-oc.conf; live clock (NDIV 76) and engine untouched: takes effect at the next VM restart".into()),
        );
        assert_eq!(
            m,
            "card A: Xid 31 (FaultVA 0x7fdffa0e9000): saved HBM default 1026 MHz -> 972 MHz (NDIV 76 -> 72) in /etc/abhoth/hbm-oc.conf; live clock (NDIV 76) and engine untouched: takes effect at the next VM restart"
        );
        assert!(
            xid_message("A", &x, &Err("exit 1: no ssh".into()))
                .contains("step-down FAILED: exit 1")
        );
        assert!(xid_message("A", &x, &Ok(String::new())).contains("no step-down configured"));
    }

    #[test]
    fn the_temperature_step_one_pauses_the_card_without_a_live_change() {
        assert!(action_text(1).contains("pausing the card"));
        assert!(action_text(1).contains("stock HBM clock saved for the next VM restart"));
        let cfg: Config =
            toml::from_str(include_str!("../deploy/vm/vm-watchdog.example.toml")).unwrap();
        for c in &cfg.cards {
            assert!(
                c.step_down
                    .first()
                    .is_some_and(|p| p.ends_with("/abhoth-vm-pause")),
                "{:?}",
                c.step_down
            );
            assert!(
                c.step_down
                    .windows(2)
                    .any(|w| w[0] == "--card" && w[1] == c.card)
            );
        }
        let script = include_str!("../deploy/vm/abhoth-vm-pause");
        assert!(script.contains("/cards/$CARD/offline"));
        for live in [
            "v100_hbm_ndiv_map",
            "docker stop",
            "docker start",
            "docker restart",
        ] {
            assert!(!script.contains(live), "abhoth-vm-pause touches {live}");
        }
    }

    #[test]
    fn the_example_xid_step_down_never_changes_the_live_clock() {
        // 2026-12-06: a live HBM change plus an engine restart wedged card A three times.
        let cfg: Config =
            toml::from_str(include_str!("../deploy/vm/vm-watchdog.example.toml")).unwrap();
        let xs: Vec<&Vec<String>> = cfg
            .cards
            .iter()
            .map(|c| &c.xid_step_down)
            .filter(|v| !v.is_empty())
            .collect();
        assert!(!xs.is_empty());
        for v in xs {
            assert!(v.iter().any(|a| a == "--save-only"), "{v:?}");
            assert!(!v.iter().any(|a| a == "--persist"), "{v:?}");
        }
        let script = include_str!("../deploy/vm/abhoth-vm-stepdown");
        let save_only = script
            .split("if [ \"$save_only\" = 1 ]; then")
            .nth(1)
            .and_then(|t| {
                t.split(
                    "
fi
",
                )
                .next()
            })
            .expect("the save-only branch");
        assert!(save_only.contains("exit 0"));
        for live in [
            "v100_hbm_ndiv_map",
            "> \"$m\"",
            "docker stop",
            "docker start",
        ] {
            assert!(!save_only.contains(live), "save-only touches {live}");
        }
    }

    #[tokio::test]
    async fn the_xid_step_down_gets_the_code_and_reports_its_last_line() {
        let argv = vec![
            "/bin/sh".to_string(),
            "-c".into(),
            "echo working; echo \"done $1 $2\"".into(),
            "sh".into(),
        ];
        assert_eq!(xid_step_down(&argv, 31).await, Ok("done --xid 31".into()));
        let bad = vec![
            "/bin/sh".to_string(),
            "-c".into(),
            "echo nope >&2; exit 3".into(),
        ];
        let e = xid_step_down(&bad, 31).await.unwrap_err();
        assert!(e.contains("nope"), "{e}");
        assert_eq!(xid_step_down(&[], 31).await, Ok(String::new()));
    }

    /// 2026-12-07: a driver install stopped the guest's telemetry for 120 s and L2 sent every
    /// card home. A quiet that was asked for is not a lost VM, and its end is not one either.
    #[test]
    fn asked_for_silence_is_not_a_lost_vm() {
        let r = rule();
        // long after the card went to the VM (its boot grace is over)
        const T: i64 = 10_000_000;
        let mut t = Track::default();
        // seen, then silent: without a quiet, L2 after lost_s
        assert_eq!(decide(&r, &mut t, None, Some(0), Some(&s(50.0)), T), None);
        let mut plain = t.clone();
        assert!(matches!(
            decide(&r, &mut plain, None, Some(0), None, T + 121_000),
            Some(Action::Rollback { .. })
        ));
        // with a quiet, the loop hushes the card every tick instead of deciding
        for now in (T + 2_000..=T + 600_000).step_by(2_000) {
            hush(&mut t, now);
        }
        // the quiet ends at T + 600 s: the card has lost_s again, then it is a lost VM
        assert_eq!(decide(&r, &mut t, None, Some(0), None, T + 602_000), None);
        assert_eq!(decide(&r, &mut t, None, Some(0), None, T + 719_000), None);
        assert!(matches!(
            decide(&r, &mut t, None, Some(0), None, T + 721_000),
            Some(Action::Rollback { .. })
        ));
        // and a sample in between is a normal watch again
        let mut back = Track::default();
        hush(&mut back, T + 600_000);
        assert_eq!(
            decide(&r, &mut back, None, Some(0), Some(&s(50.0)), T + 610_000),
            None
        );
        assert_eq!(back.last_seen, Some(T + 610_000));
    }

    #[test]
    fn a_quiet_holds_until_its_time_or_until_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let p = quiet_path(dir.path());
        assert_eq!(load_quiet(&p, 1_000), None);
        set_quiet(&p, 1_000, Some(60), "vm 900 restart").unwrap();
        let q = load_quiet(&p, 30_000).unwrap();
        assert_eq!(
            (q.until, q.reason.as_str()),
            (Some(61_000), "vm 900 restart")
        );
        assert_eq!(load_quiet(&p, 61_000), None, "expired");
        set_quiet(&p, 1_000, None, "vm 900 stopped on request").unwrap();
        assert!(load_quiet(&p, 10_000_000_000).is_some(), "until cleared");
        clear_quiet(&p).unwrap();
        clear_quiet(&p).unwrap();
        assert_eq!(load_quiet(&p, 2_000), None);
        std::fs::write(&p, b"{").unwrap();
        assert_eq!(load_quiet(&p, 2_000), None, "unreadable is no quiet");
    }

    #[test]
    fn on_the_host_nothing_is_watched() {
        let mut t = Track::default();
        assert_eq!(decide(&rule(), &mut t, None, None, None, 1_000_000), None);
    }

    #[test]
    fn hot_for_hold_steps_down_then_escalates() {
        let r = rule();
        let mut t = Track::default();
        assert_eq!(
            decide(&r, &mut t, None, Some(0), Some(&s(90.0)), 10_000),
            None
        );
        assert_eq!(
            decide(&r, &mut t, None, Some(0), Some(&s(90.0)), 30_000),
            None
        );
        let a = decide(&r, &mut t, None, Some(0), Some(&s(90.0)), 40_000);
        assert!(matches!(a, Some(Action::StepDown { .. })), "{a:?}");
        let l1 = Latch {
            level: 1,
            since: 40_000,
            reason: String::new(),
        };
        // cooled down: hot_since resets, no escalation
        assert_eq!(
            decide(&r, &mut t, Some(&l1), Some(0), Some(&s(70.0)), 60_000),
            None
        );
        assert_eq!(
            decide(&r, &mut t, Some(&l1), Some(0), Some(&s(90.0)), 100_000),
            None
        );
        assert_eq!(
            decide(&r, &mut t, Some(&l1), Some(0), Some(&s(90.0)), 279_000),
            None
        );
        let a = decide(&r, &mut t, Some(&l1), Some(0), Some(&s(90.0)), 281_000);
        assert!(matches!(a, Some(Action::Rollback { .. })), "{a:?}");
        let l2 = Latch {
            level: 2,
            since: 281_000,
            reason: String::new(),
        };
        assert_eq!(
            decide(&r, &mut t, Some(&l2), Some(0), Some(&s(99.0)), 900_000),
            None
        );
    }

    #[test]
    fn short_spikes_do_not_step_down() {
        let r = rule();
        let mut t = Track::default();
        for i in 0..20 {
            let temp = if i % 5 == 4 { 70.0 } else { 90.0 };
            assert_eq!(
                decide(&r, &mut t, None, Some(0), Some(&s(temp)), i * 8_000),
                None
            );
        }
    }

    #[test]
    fn lost_telemetry_rolls_back_after_grace() {
        let r = rule();
        let mut t = Track::default();
        // before the first sample: the boot grace
        assert_eq!(decide(&r, &mut t, None, Some(0), None, 600_000), None);
        let a = decide(&r, &mut t, None, Some(0), None, 1_800_000);
        assert!(matches!(a, Some(Action::Rollback { .. })), "{a:?}");
        // after samples: lost_s
        let mut t = Track::default();
        assert_eq!(
            decide(&r, &mut t, None, Some(0), Some(&s(50.0)), 10_000),
            None
        );
        assert_eq!(decide(&r, &mut t, None, Some(0), None, 100_000), None);
        let a = decide(&r, &mut t, None, Some(0), None, 131_000);
        assert!(matches!(a, Some(Action::Rollback { .. })), "{a:?}");
        // hostd restarted long after the move (2026-12-06: an instant L2 "no telemetry for
        // 4418s"): lost_s from the restart, not the boot grace from the move
        let mut t = Track::default();
        assert_eq!(decide(&r, &mut t, None, Some(0), None, 4_418_000), None);
        assert_eq!(decide(&r, &mut t, None, Some(0), None, 4_500_000), None);
        let a = decide(&r, &mut t, None, Some(0), None, 4_538_000);
        assert!(matches!(a, Some(Action::Rollback { .. })), "{a:?}");
        let mut t = Track::default();
        decide(&r, &mut t, None, Some(0), None, 4_418_000);
        assert_eq!(
            decide(&r, &mut t, None, Some(0), Some(&s(40.0)), 4_420_000),
            None
        );
    }

    #[test]
    fn latches_round_trip() {
        let d = std::env::temp_dir().join(format!("vmwatch-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = latch_path(&d);
        assert!(load_latches(&p).is_empty());
        let mut l = Latches::new();
        l.insert(
            "B".into(),
            Latch {
                level: 2,
                since: 5,
                reason: "x".into(),
            },
        );
        save_latches(&p, &l).unwrap();
        assert_eq!(load_latches(&p), l);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_vm_wide_rule_latches_every_away_card() {
        let mut cfg: Config = toml::from_str(
            "[vm]
rollback = [\"rb\", \"--all\"]
             [[card]]
card = \"A\"
uuid = \"GPU-a\"
             [[card]]
card = \"B\"
uuid = \"GPU-b\"
             [[card]]
card = \"C\"
uuid = \"GPU-c\"
",
        )
        .unwrap();
        let mut l = Latches::new();
        l.insert(
            "C".into(),
            Latch {
                level: 2,
                since: 0,
                reason: "x".into(),
            },
        );
        let away = vec!["A".to_string(), "B".to_string(), "C".to_string()];
        let (cards, argv) = vm_wide(&cfg, "B", &away, &l).unwrap();
        assert_eq!(cards, ["B", "A"], "C is latched already");
        assert_eq!(argv, ["rb", "--all"]);
        // a card on the host is not part of it
        let (cards, _) = vm_wide(&cfg, "B", &["B".to_string()], &l).unwrap();
        assert_eq!(cards, ["B"]);
        cfg.vm = None;
        assert!(vm_wide(&cfg, "B", &away, &l).is_none());
    }
}
