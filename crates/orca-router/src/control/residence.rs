//! Where a card lives (ROUTER-CONFIG.md 4.13): on its own server (the host's driver and
//! Docker) or in its satellite VM, as a management setting the router carries out.
//!
//! ```text
//! setting   cards.X.residence (the default)  ◀─ router.db card_residence (a runtime choice wins)
//!                                            ◀─ the host's pin file (a watchdog rollback wins over both)
//! move      plan (who is affected: every card in the VM, it restarts) ─▶ confirm
//!           ─▶ affected cards offline ─▶ engines stopped (a wedged one in the VM ends with it)
//!           ─▶ pin ─▶ hostd `gpu-residence to-host|to-vm` (root, allowlisted)
//!           ─▶ cards back to what they were (the moved card online) ─▶ engines ready
//! the VM    hostd `vm status|start|stop`; `lifecycle = "auto"`: started when a card that
//!           lives in it needs it, stopped `stop_after_seconds` after the last card left
//! ```
//!
//! The privileged half is `abhoth-hostd` on the machine that runs the VM (it also keeps the
//! VM watchdog quiet for a stop, start or move that was asked for). This module is the
//! router's half: the setting, the plan, the order of steps and the auto rule, written
//! against [`Ops`] so the tests drive it without a host.
//!
//! The pin files (`residence-pin.<card>`, read by `abhoth-rollback-vm --boot`) stay the
//! machine's own record of the choice: the router writes them with every move, and reads them
//! back, so a card the VM watchdog sent home (`abhoth-rollback-vm --auto`) is not sent back
//! to the VM by a stale setting, and a system that only has pin files needs no migration.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use super::driver::Cmd;
use super::schema::{ControlConfig, VmHost, VmLifecycle};
use super::template::shell_quote;

/// The word for "on its own server" in the setting.
pub const HOST: &str = "host";

/// What `abhoth-hostd vm status --json` prints.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct VmStatus {
    pub vm: String,
    pub running: bool,
    /// The cards the VM's config holds (hostd's labels, which are the router's card ids).
    #[serde(default)]
    pub cards: Vec<String>,
    /// Cards pinned to the host (`residence-pin.<card>`).
    #[serde(default)]
    pub pins: BTreeMap<String, String>,
}

impl VmStatus {
    pub fn parse(stdout: &str) -> Result<VmStatus, String> {
        let line = stdout
            .lines()
            .rev()
            .find(|l| l.trim_start().starts_with('{'))
            .ok_or("hostd printed no status")?;
        serde_json::from_str(line.trim()).map_err(|e| format!("hostd's vm status: {e}"))
    }
}

/// The VM a server entry stands for, with what the router needs to manage it.
#[derive(Debug, Clone, PartialEq)]
pub struct VmRef {
    /// The satellite server (`[servers.<this>.vm]`).
    pub server: String,
    /// The server whose machine runs the VM (commands go there, as root).
    pub host: String,
    pub vm: VmHost,
}

/// The VM behind `server`, if it has a `[servers.X.vm]` table.
pub fn vm_ref(c: &ControlConfig, server: &str) -> Option<VmRef> {
    let vm = c.servers.get(server)?.vm.clone()?;
    let host = vm.host.clone().or_else(|| {
        c.cards
            .values()
            .find(|x| x.satellite.as_ref().is_some_and(|s| s.server == server))
            .map(|x| x.server.clone())
    })?;
    Some(VmRef {
        server: server.to_string(),
        host,
        vm,
    })
}

/// Every VM the config describes.
pub fn vms(c: &ControlConfig) -> Vec<VmRef> {
    c.servers.keys().filter_map(|s| vm_ref(c, s)).collect()
}

/// The managed cards whose satellite is `vm_server`, in config order.
pub fn cards_of(c: &ControlConfig, vm_server: &str) -> Vec<String> {
    c.cards
        .iter()
        .filter(|(_, x)| x.managed && x.satellite.as_ref().is_some_and(|s| s.server == vm_server))
        .map(|(k, _)| k.clone())
        .collect()
}

/// The VM `card` can live in (its satellite, when that server is a managed VM).
pub fn vm_of_card(c: &ControlConfig, card: &str) -> Option<VmRef> {
    let sat = c.cards.get(card)?.satellite.as_ref()?;
    vm_ref(c, &sat.server)
}

/// Is `to` a place `card` can live? `Ok(None)`: the host; `Ok(Some(vm))`: that VM.
pub fn parse_to(c: &ControlConfig, card: &str, to: &str) -> Result<Option<VmRef>, String> {
    let Some(x) = c.cards.get(card) else {
        return Err(format!("unknown card {card}"));
    };
    let Some(vm) = vm_of_card(c, card) else {
        return Err(format!(
            "card {card} has no managed VM: give it a satellite whose server has a [servers.X.vm] table"
        ));
    };
    if !x.managed {
        return Err(format!("card {card} is not managed"));
    }
    if to == HOST || to == x.server {
        Ok(None)
    } else if to == vm.server {
        Ok(Some(vm))
    } else {
        Err(format!(
            "card {card} lives on \"{HOST}\" or in \"{}\", not {to:?}",
            vm.server
        ))
    }
}

/// The setting in force for a card: a runtime choice, else the config's default, else none
/// (the router follows where the card is). A host pin wins over both (see [`reconcile_pins`]).
pub fn desired(c: &ControlConfig, stored: Option<&str>, card: &str) -> Option<String> {
    let valid = |r: &str| parse_to(c, card, r).is_ok();
    stored
        .filter(|r| valid(r))
        .map(String::from)
        .or_else(|| {
            c.cards
                .get(card)
                .and_then(|x| x.residence.clone())
                .filter(|r| valid(r))
        })
        .map(|r| {
            if c.cards.get(card).is_some_and(|x| x.server == r) {
                HOST.to_string()
            } else {
                r
            }
        })
}

/// What the pin files say against the settings: a card pinned to the host whose setting is
/// its VM (or unset) gets the setting `host`. Returns the cards to record so. A pin is only
/// ever written by a move (which records the setting itself) or by the watchdog's rollback,
/// so this is how a rollback, and a system from before this setting, reach the router.
pub fn reconcile_pins(
    c: &ControlConfig,
    vm_server: &str,
    status: &VmStatus,
    stored: &BTreeMap<String, String>,
) -> Vec<String> {
    cards_of(c, vm_server)
        .into_iter()
        .filter(|card| status.pins.get(card).is_some_and(|p| p == HOST))
        .filter(|card| stored.get(card).map(String::as_str) != Some(HOST))
        .collect()
}

// ── the commands (allowlisted per card and per VM: `hostctl export`) ─────────────────────────

const MOVE_TIMEOUT: Duration = Duration::from_secs(3600);

fn hostd(vm: &VmRef) -> String {
    shell_quote(&vm.vm.hostd)
}

fn tail(vm: &VmRef) -> String {
    format!("--apps {}", shell_quote(&vm.vm.apps))
}

pub fn status_cmd(vm: &VmRef) -> Cmd {
    Cmd::shell(
        &format!("vm-status:{}", vm.server),
        format!(
            "{} vm status --vm {} --json {}",
            hostd(vm),
            vm.vm.id,
            tail(vm)
        ),
        true,
        Duration::from_secs(60),
    )
}

pub fn start_cmd(vm: &VmRef) -> Cmd {
    Cmd::shell(
        &format!("vm-start:{}", vm.server),
        format!("{} vm start --vm {} {}", hostd(vm), vm.vm.id, tail(vm)),
        true,
        MOVE_TIMEOUT,
    )
}

pub fn stop_cmd(vm: &VmRef) -> Cmd {
    Cmd::shell(
        &format!("vm-stop:{}", vm.server),
        format!("{} vm stop --vm {} {}", hostd(vm), vm.vm.id, tail(vm)),
        true,
        Duration::from_secs(600),
    )
}

/// The move itself. To the VM it may stop containers that hold the card and restarts the VM
/// (the router has taken every card in it offline first).
pub fn move_cmd(vm: &VmRef, card: &str, to_vm: bool) -> Cmd {
    let text = if to_vm {
        format!(
            "{} gpu-residence to-vm --cards {} --vm {} --stop-holders --restart-vm {}",
            hostd(vm),
            shell_quote(card),
            vm.vm.id,
            tail(vm)
        )
    } else {
        format!(
            "{} gpu-residence to-host --cards {} --vm {} {}",
            hostd(vm),
            shell_quote(card),
            vm.vm.id,
            tail(vm)
        )
    };
    Cmd::shell(
        &format!(
            "residence-{}:{card}",
            if to_vm { "to-vm" } else { "to-host" }
        ),
        text,
        true,
        MOVE_TIMEOUT,
    )
}

pub fn pin_cmd(vm: &VmRef, card: &str, to_vm: bool) -> Cmd {
    Cmd::shell(
        &format!("residence-pin-{}:{card}", if to_vm { "vm" } else { "host" }),
        format!(
            "{} gpu-residence pin --cards {} --to {} {}",
            hostd(vm),
            shell_quote(card),
            if to_vm { "vm" } else { "host" },
            tail(vm)
        ),
        true,
        Duration::from_secs(30),
    )
}

/// Every residence command the config can send to `server` (for `hostctl export`).
pub fn commands_for(c: &ControlConfig, server: &str) -> Vec<Cmd> {
    let mut out = Vec::new();
    for vm in vms(c).into_iter().filter(|v| v.host == server) {
        out.extend([status_cmd(&vm), start_cmd(&vm), stop_cmd(&vm)]);
        for card in cards_of(c, &vm.server) {
            for to_vm in [false, true] {
                out.push(move_cmd(&vm, &card, to_vm));
                out.push(pin_cmd(&vm, &card, to_vm));
            }
        }
    }
    out
}

// ── the plan ─────────────────────────────────────────────────────────────────────────────────

/// What a move will do, told to the caller before anything happens.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MovePlan {
    pub card: String,
    /// `host` or the VM server.
    pub from: String,
    pub to: String,
    /// The VM server and its id.
    pub vm_server: String,
    pub vm_id: u32,
    /// Nothing to move: the card is already there.
    pub already: bool,
    /// The VM is running and restarts for the move.
    pub restarts_vm: bool,
    /// Every card that goes offline for the move (the moved card, and each card in the VM).
    pub affected: Vec<String>,
    /// The cards among them that serve now (their engines stop and start again).
    pub interrupts: Vec<String>,
    /// `auto` lifecycle: the VM is stopped afterwards (no card lives in it any more).
    pub stops_vm_after: bool,
    pub summary: String,
}

/// The plan for `card` → `to`. `offline`: the cards that are admin-offline now.
pub fn plan_move(
    c: &ControlConfig,
    card: &str,
    to: &str,
    status: &VmStatus,
    offline: &[String],
) -> Result<MovePlan, String> {
    let dest = parse_to(c, card, to)?;
    let vm = vm_of_card(c, card).expect("parse_to checked it");
    let to_vm = dest.is_some();
    let in_vm = status.cards.iter().any(|x| x == card);
    let already = in_vm == to_vm && (!to_vm || status.running);
    let known = cards_of(c, &vm.server);
    let mut affected: Vec<String> = Vec::new();
    if !already {
        // A move restarts the VM, so every card in it goes offline; and the moved card.
        for x in &known {
            if x == card || status.cards.contains(x) {
                affected.push(x.clone());
            }
        }
    }
    let interrupts: Vec<String> = affected
        .iter()
        .filter(|x| !offline.contains(x))
        .cloned()
        .collect();
    let restarts_vm = !already && status.running;
    let left_in_vm = status
        .cards
        .iter()
        .filter(|x| known.contains(x) && (to_vm || *x != card))
        .count()
        + usize::from(to_vm && !in_vm);
    let stops_vm_after = !already && vm.vm.lifecycle == VmLifecycle::Auto && left_in_vm == 0;
    let (from, to_s) = (
        if in_vm {
            vm.server.clone()
        } else {
            HOST.into()
        },
        if to_vm {
            vm.server.clone()
        } else {
            HOST.into()
        },
    );
    let summary = if already {
        format!("card {card} already lives {}", place(&to_s))
    } else {
        let others: Vec<&String> = affected.iter().filter(|x| *x != card).collect();
        format!(
            "card {card} moves from {} to {}{}{}{}",
            place(&from),
            place(&to_s),
            if restarts_vm {
                format!("; VM {} ({}) restarts", vm.vm.id, vm.server)
            } else if to_vm {
                format!("; VM {} ({}) starts", vm.vm.id, vm.server)
            } else {
                String::new()
            },
            if others.is_empty() {
                String::new()
            } else {
                format!(
                    "; card{} {} go{} offline with it and come{} back afterwards",
                    if others.len() == 1 { "" } else { "s" },
                    others
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    if others.len() == 1 { "es" } else { "" },
                    if others.len() == 1 { "s" } else { "" },
                )
            },
            if stops_vm_after {
                "; the VM is then stopped (no card lives in it)"
            } else {
                ""
            },
        )
    };
    Ok(MovePlan {
        card: card.into(),
        from,
        to: to_s,
        vm_server: vm.server.clone(),
        vm_id: vm.vm.id,
        already,
        restarts_vm,
        affected,
        interrupts,
        stops_vm_after,
        summary,
    })
}

fn place(r: &str) -> String {
    if r == HOST {
        "the host".into()
    } else {
        format!("VM server {r}")
    }
}

// ── carrying a move out ──────────────────────────────────────────────────────────────────────

/// What the sequencing needs from the router around it.
#[async_trait]
pub trait Ops: Send + Sync {
    /// A root command on the VM's host; its stdout, or why it failed.
    async fn host(&self, server: &str, cmd: &Cmd) -> Result<String, String>;
    /// Take the card offline / bring it online (the card's engine follows). Returns once the
    /// change is recorded; the engine may still be stopping or starting.
    async fn set_card(&self, card: &str, online: bool, why: &str) -> Result<(), String>;
    /// Is the card admin-online now?
    fn online(&self, card: &str) -> bool;
    /// Wait until no engine runs on the card (`true`), at most `limit`.
    async fn wait_engine_off(&self, card: &str, limit: Duration) -> bool;
    /// Wait until the card's engine serves again (`Ok`), or it has none to start.
    async fn wait_engine_ready(&self, card: &str, limit: Duration) -> Result<(), String>;
    /// After the host moved cards: wait until the router sees each card where it is now, so
    /// the engines start in the right place.
    async fn settle(&self) {}
    /// Record the setting (`router.db`).
    fn remember(&self, card: &str, residence: &str, who: &str, why: &str);
    /// One line of the job's log.
    fn step(&self, title: &str, ok: bool, detail: &str);
}

/// When a job's steps began and ended. [`Ops::step`] is called when a step is over, so a
/// step began when the one before it ended (the first: when the job started); writing "now"
/// for both made every step 0.0 s long.
#[derive(Debug)]
pub struct StepClock {
    last: std::sync::Mutex<i64>,
}

impl StepClock {
    /// `started`: when the job started (the unit `now` will have: seconds in `router.db`).
    pub fn new(started: i64) -> StepClock {
        StepClock {
            last: std::sync::Mutex::new(started),
        }
    }

    /// The step that ends at `now`: `(began, ended)`. Never ends before it began (a clock
    /// set back mid-job).
    pub fn span(&self, now: i64) -> (i64, i64) {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let began = (*last).min(now);
        *last = now;
        (began, now)
    }
}

/// The result of a move that ran.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MoveReport {
    /// Engines that did not stop in time but were in the VM (ended with it).
    pub forced: Vec<String>,
    /// Cards whose engine was not ready again in time (the move itself held).
    pub not_ready: Vec<String>,
}

/// Carry out `plan`. The order is `abhoth-rollback-vm`'s: affected cards offline, engines
/// stopped, the pin, the move, cards back, engines ready. On a failed move the cards come
/// back online wherever hostd left them (it puts a card it could not move back where it
/// was, or marks it stranded; a VM that does not come back sends every card in it home), and
/// the host is asked where each card is now: the settings and pins follow that (see
/// [`after_failed_move`]), so a reboot leaves every card where it is.
pub async fn run_move(
    ops: &dyn Ops,
    c: &ControlConfig,
    plan: &MovePlan,
    status: &VmStatus,
    who: &str,
) -> Result<MoveReport, String> {
    let vm = vm_ref(c, &plan.vm_server).ok_or("the VM is no longer in the config")?;
    let to_vm = plan.to != HOST;
    let mut report = MoveReport::default();
    if plan.already {
        ops.remember(&plan.card, &plan.to, who, "already there");
        let _ = ops.host(&vm.host, &pin_cmd(&vm, &plan.card, to_vm)).await;
        ops.step("nothing to move", true, &plan.summary);
        return Ok(report);
    }
    // What each affected card was, to put it back: the moved card always comes online.
    let was_online: BTreeMap<String, bool> = plan
        .affected
        .iter()
        .map(|x| (x.clone(), ops.online(x)))
        .collect();
    let why = format!("card {} moves to {} (by {who})", plan.card, place(&plan.to));
    for card in &plan.affected {
        if !was_online[card] {
            continue;
        }
        let in_vm = status.cards.contains(card);
        match ops.set_card(card, false, &why).await {
            Ok(()) => ops.step(&format!("card {card} offline"), true, ""),
            // A card in the VM that will not take the change (a wedged engine holds the
            // switch) ends with the VM; a card on the host has to stop properly.
            Err(e) if in_vm && status.running => {
                ops.step(&format!("card {card} offline"), false, &e);
            }
            Err(e) => {
                restore(ops, &was_online, &plan.card, false, &why).await;
                return Err(format!(
                    "card {card} would not go offline ({e}); nothing moved"
                ));
            }
        }
    }
    let limit = Duration::from_secs(vm.vm.engine_stop_seconds);
    for card in &plan.affected {
        if ops.wait_engine_off(card, limit).await {
            ops.step(&format!("card {card}: engine stopped"), true, "");
            continue;
        }
        if status.cards.contains(card) && status.running {
            // Twice (2026-12-07, 12-08) card A hung in the VM and its engine would not stop:
            // the VM's stop ends it, and that must not block the way out.
            ops.step(
                &format!("card {card}: engine did not stop"),
                false,
                "it is in the VM, which stops for the move: going on",
            );
            report.forced.push(card.clone());
        } else {
            restore(ops, &was_online, &plan.card, false, &why).await;
            return Err(format!(
                "the engine on card {card} did not stop in {} s; nothing moved",
                limit.as_secs()
            ));
        }
    }
    // The pin first (as the script does): a reboot in the middle then leaves the card where
    // it was asked to be.
    if let Err(e) = ops.host(&vm.host, &pin_cmd(&vm, &plan.card, to_vm)).await {
        ops.step("pin", false, &cause(&e));
    }
    let moved = ops.host(&vm.host, &move_cmd(&vm, &plan.card, to_vm)).await;
    match &moved {
        Ok(out) => {
            ops.remember(&plan.card, &plan.to, who, "moved");
            ops.step(
                &format!("card {} moved to {}", plan.card, place(&plan.to)),
                true,
                last_lines(out, 12).as_str(),
            );
        }
        Err(e) => {
            ops.step(
                &format!("card {} move to {}", plan.card, place(&plan.to)),
                false,
                e,
            );
        }
    }
    let ok = moved.is_ok();
    let left = match &moved {
        Ok(_) => String::new(),
        Err(_) => after_failed_move(ops, &vm, plan, status, who).await,
    };
    ops.settle().await;
    ops.step("the router sees the cards where they are", true, "");
    restore(ops, &was_online, &plan.card, ok, &why).await;
    let ready = Duration::from_secs(vm.vm.engine_ready_seconds);
    for card in &plan.affected {
        if !(was_online[card] || (ok && *card == plan.card)) {
            continue;
        }
        match ops.wait_engine_ready(card, ready).await {
            Ok(()) => ops.step(&format!("card {card}: engine ready"), true, ""),
            Err(e) => {
                ops.step(&format!("card {card}: engine not ready"), false, &e);
                report.not_ready.push(card.clone());
            }
        }
    }
    match moved {
        Ok(_) => Ok(report),
        Err(e) => Err(format!(
            "the move of card {} to {} failed: {}. {left}; the cards that were online are \
             back online where they are",
            plan.card,
            place(&plan.to),
            cause(&e)
        )),
    }
}

/// After a failed move: the host says where each affected card is now (in the VM's config,
/// or on the host), and the settings and pins are made to say the same. A move can fail
/// with the card moved (2026-12-09: card A reached the host, then the VM did not come back
/// with card B and hostd sent B home too); a pin or setting that still said "VM" would take
/// such a card back into the VM at the next boot. The moved card's setting is always
/// written; another card's only when the failure moved it. Returns the sentence for the
/// job's error.
async fn after_failed_move(
    ops: &dyn Ops,
    vm: &VmRef,
    plan: &MovePlan,
    before: &VmStatus,
    who: &str,
) -> String {
    let to_vm = plan.to != HOST;
    let now = match ops.host(&vm.host, &status_cmd(vm)).await {
        Ok(out) => VmStatus::parse(&out),
        Err(e) => Err(cause(&e)),
    };
    let now = match now {
        Ok(now) => now,
        Err(e) => {
            // Not known where the cards are: the pin goes back to what the plan started from
            // and the setting stays; the next status (every minute) reads the pins again.
            ops.step("where the cards are now", false, &e);
            let _ = ops.host(&vm.host, &pin_cmd(vm, &plan.card, !to_vm)).await;
            return format!(
                "The host did not say where the cards are now ({e}): the setting of card {} \
                 is unchanged",
                plan.card
            );
        }
    };
    let mut said = Vec::new();
    for card in &plan.affected {
        let in_vm = now.cards.contains(card);
        let here = if in_vm { vm.server.as_str() } else { HOST };
        said.push(format!("card {card} is on {}", place_at(here)));
        if *card != plan.card && in_vm == before.cards.contains(card) {
            continue;
        }
        ops.remember(
            card,
            here,
            who,
            &format!(
                "the move of card {} to {} failed; card {card} is on {}",
                plan.card,
                place(&plan.to),
                place_at(here)
            ),
        );
        if let Err(e) = ops.host(&vm.host, &pin_cmd(vm, card, in_vm)).await {
            ops.step(&format!("card {card}: pin"), false, &cause(&e));
        }
    }
    let said = format!("Now {}: the settings and pins say so", said.join(", "));
    ops.step("where the cards are now", true, &said);
    said
}

fn place_at(r: &str) -> String {
    if r == HOST {
        "the host".into()
    } else {
        format!("the VM ({r})")
    }
}

/// Why a host command failed, in one line. The executor's error starts with its summary,
/// `exit 1: <the last lines of stderr>`, and hostd's last word on stderr is the reason
/// (`abhoth hostd gpu-residence: VM 900 never reported card B's telemetry; ...`). The
/// lines before it are what it did meanwhile, clean-up included: the tail of those is not
/// the reason (2026-12-09: the job's error was `nvidia bind ... busy`, a retry that worked).
pub fn cause(e: &str) -> String {
    let first = e
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let (status, text) = match first.split_once(": ") {
        Some((s, t)) if is_exit_status(s) => (s, t),
        _ if is_exit_status(first) => (first, ""),
        _ => ("", first),
    };
    // stderr's last lines are joined with " | ": hostd's own word is the last of them
    let own = text
        .rsplit(" | ")
        .find(|p| p.starts_with("abhoth hostd "))
        .and_then(|p| p.split_once(": ").map(|x| x.1.trim()));
    let reason = match own {
        Some(r) if !r.is_empty() => r.to_string(),
        _ if !text.is_empty() => text.to_string(),
        // nothing on stderr: what it printed last is all there is
        _ => last_lines(e.split_once('\n').map(|x| x.1).unwrap_or(""), 3)
            .lines()
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(" | "),
    };
    match (reason.is_empty(), status) {
        (true, "") => "the host command failed without a message".into(),
        (true, s) => format!("the host command failed ({s}) without a message"),
        (false, s) if s.is_empty() || s.starts_with("exit ") => reason,
        (false, s) => format!("{reason} ({s})"),
    }
}

fn is_exit_status(s: &str) -> bool {
    matches!(s, "timed out" | "cancelled" | "killed")
        || s.strip_prefix("exit ")
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit() || c == '-'))
}

/// Bring the affected cards back: each to what it was, and the moved card online when the
/// move held (that is what the move was for, even if it was offline because it was wedged).
async fn restore(
    ops: &dyn Ops,
    was_online: &BTreeMap<String, bool>,
    moved: &str,
    moved_ok: bool,
    why: &str,
) {
    for (card, was) in was_online {
        let want = *was || (moved_ok && card == moved);
        if want && !ops.online(card) {
            match ops.set_card(card, true, why).await {
                Ok(()) => ops.step(&format!("card {card} online"), true, ""),
                Err(e) => ops.step(&format!("card {card} online"), false, &e),
            }
        }
    }
}

fn last_lines(s: &str, n: usize) -> String {
    let l: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    l[l.len().saturating_sub(n)..].join("\n")
}

// ── the VM's own lifecycle ───────────────────────────────────────────────────────────────────

/// What a stop of the VM does to the cards in it, told before it happens.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VmPlan {
    pub server: String,
    pub vm_id: u32,
    pub action: String,
    pub already: bool,
    /// Cards in the VM (offline for as long as it is stopped; back online on a start).
    pub affected: Vec<String>,
    pub interrupts: Vec<String>,
    pub summary: String,
}

pub fn plan_vm(
    c: &ControlConfig,
    vm: &VmRef,
    start: bool,
    status: &VmStatus,
    offline: &[String],
) -> VmPlan {
    let known = cards_of(c, &vm.server);
    let affected: Vec<String> = status
        .cards
        .iter()
        .filter(|x| known.contains(x))
        .cloned()
        .collect();
    let already = status.running == start;
    let interrupts: Vec<String> = if start || already {
        Vec::new()
    } else {
        affected
            .iter()
            .filter(|x| !offline.contains(x))
            .cloned()
            .collect()
    };
    let list = if affected.is_empty() {
        "no card".to_string()
    } else {
        format!("card(s) {}", affected.join(", "))
    };
    let summary = match (start, already) {
        (true, true) => format!("VM {} is already running", vm.vm.id),
        (false, true) => format!("VM {} is already stopped", vm.vm.id),
        (true, false) => format!("VM {} starts with {list}", vm.vm.id),
        (false, false) => format!(
            "VM {} stops; {list} in it {} offline until it is started again",
            vm.vm.id,
            if affected.len() == 1 { "goes" } else { "go" }
        ),
    };
    VmPlan {
        server: vm.server.clone(),
        vm_id: vm.vm.id,
        action: if start { "start" } else { "stop" }.into(),
        already,
        affected,
        interrupts,
        summary,
    }
}

/// "VM 900 did not stop: <why>", without saying it twice when hostd's reason starts so.
fn vm_failure(vm: &VmRef, what: &str, e: &str) -> String {
    let head = format!("VM {} {what}", vm.vm.id);
    let why = cause(e);
    if why.starts_with(&head) {
        why
    } else {
        format!("{head}: {why}")
    }
}

/// Stop the VM: the cards in it go offline first (their engines stop cleanly when they can),
/// then hostd stops it (and keeps the watchdog quiet about it).
pub async fn run_vm_stop(
    ops: &dyn Ops,
    vm: &VmRef,
    plan: &VmPlan,
    who: &str,
) -> Result<(), String> {
    let why = format!("VM {} stopped (by {who})", vm.vm.id);
    for card in &plan.interrupts {
        match ops.set_card(card, false, &why).await {
            Ok(()) => ops.step(&format!("card {card} offline"), true, ""),
            Err(e) => ops.step(&format!("card {card} offline"), false, &e),
        }
    }
    let limit = Duration::from_secs(vm.vm.engine_stop_seconds);
    for card in &plan.affected {
        if !ops.wait_engine_off(card, limit).await {
            ops.step(
                &format!("card {card}: engine did not stop"),
                false,
                "it ends with the VM",
            );
        }
    }
    match ops.host(&vm.host, &stop_cmd(vm)).await {
        Ok(out) => {
            ops.step(
                &format!("VM {} stopped", vm.vm.id),
                true,
                &last_lines(&out, 6),
            );
            Ok(())
        }
        Err(e) => {
            ops.step(&format!("VM {} stop", vm.vm.id), false, &e);
            Err(vm_failure(vm, "did not stop", &e))
        }
    }
}

/// Start the VM with the cards its config holds. `online`: the cards to bring online once
/// it is up (those a stop took offline; on an auto start, none: they already are).
pub async fn run_vm_start(
    ops: &dyn Ops,
    vm: &VmRef,
    online: &[String],
    who: &str,
) -> Result<(), String> {
    match ops.host(&vm.host, &start_cmd(vm)).await {
        Ok(out) => ops.step(
            &format!("VM {} started", vm.vm.id),
            true,
            &last_lines(&out, 6),
        ),
        Err(e) => {
            ops.step(&format!("VM {} start", vm.vm.id), false, &e);
            return Err(vm_failure(vm, "did not start", &e));
        }
    }
    ops.settle().await;
    let why = format!("VM {} started (by {who})", vm.vm.id);
    for card in online {
        if !ops.online(card) {
            match ops.set_card(card, true, &why).await {
                Ok(()) => ops.step(&format!("card {card} online"), true, ""),
                Err(e) => ops.step(&format!("card {card} online"), false, &e),
            }
        }
    }
    Ok(())
}

// ── lifecycle = "auto" ───────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Auto {
    Nothing,
    /// A card that lives in the VM needs it.
    Start,
    /// No card lives in it, and has not for the grace period.
    Stop,
}

/// What the auto rule keeps between ticks for one VM.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AutoState {
    /// Since when the running VM has had no card (ms).
    pub empty_since: Option<i64>,
    /// When a start was last tried (ms): a VM that will not start is not tried every tick.
    pub last_start: Option<i64>,
}

/// How long after a failed (or any) auto start the next one may be tried.
pub const START_RETRY_MS: i64 = 15 * 60 * 1000;

/// One tick of the auto rule for one VM. "In use" is a card **living** in it (in its
/// config), never how busy its engines are: an idle VM with a card stays up. `wanting`: the
/// cards in the VM's config that are admin-online (they need it running).
pub fn auto_decide(
    vm: &VmHost,
    status: &VmStatus,
    known: &[String],
    wanting: &[String],
    st: &mut AutoState,
    now_ms: i64,
) -> Auto {
    if vm.lifecycle != VmLifecycle::Auto {
        *st = AutoState::default();
        return Auto::Nothing;
    }
    let in_vm = status.cards.iter().filter(|x| known.contains(x)).count();
    if status.running {
        st.last_start = None;
        if in_vm > 0 {
            st.empty_since = None;
            return Auto::Nothing;
        }
        let since = *st.empty_since.get_or_insert(now_ms);
        if now_ms - since >= vm.stop_after_seconds as i64 * 1000 {
            st.empty_since = None;
            return Auto::Stop;
        }
        return Auto::Nothing;
    }
    st.empty_since = None;
    if wanting.is_empty() {
        return Auto::Nothing;
    }
    if st.last_start.is_some_and(|t| now_ms - t < START_RETRY_MS) {
        return Auto::Nothing;
    }
    st.last_start = Some(now_ms);
    Auto::Start
}

pub mod live;

#[cfg(test)]
mod tests;
