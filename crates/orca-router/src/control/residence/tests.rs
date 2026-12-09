//! The residence setting, the plan, the move's order of steps and the auto rule, against a
//! fake router and host.

use std::sync::Mutex;

use super::*;
use crate::control::schema::{Satellite, VmBackend};

/// The sample config with cards A and B able to live in VM server `nvd` (VM 900).
fn cfg(lifecycle: VmLifecycle) -> ControlConfig {
    let mut c = crate::control::validate::tests::sample();
    let mut vm = c.servers["gpu"].clone();
    vm.host = "10.77.0.11".into();
    vm.vm = Some(VmHost {
        backend: VmBackend::Proxmox,
        id: 900,
        host: None,
        hostd: "/mnt/Apps/abhoth/bin/abhoth-hostd".into(),
        apps: "/mnt/Apps".into(),
        lifecycle,
        stop_after_seconds: 600,
        engine_stop_seconds: 5,
        engine_ready_seconds: 5,
    });
    c.servers.insert("nvd".into(), vm);
    for card in ["A", "B"] {
        c.cards.get_mut(card).unwrap().satellite = Some(Satellite {
            server: "nvd".into(),
            cpus: None,
            keep_mems: false,
        });
    }
    c
}

fn status(running: bool, cards: &[&str]) -> VmStatus {
    VmStatus {
        vm: "900".into(),
        running,
        cards: cards.iter().map(|s| s.to_string()).collect(),
        pins: BTreeMap::new(),
    }
}

#[derive(Default)]
struct Fake {
    log: Mutex<Vec<String>>,
    offline: Mutex<Vec<String>>,
    remembered: Mutex<BTreeMap<String, String>>,
    /// Cards whose engine never stops (wedged).
    wedged: Vec<String>,
    /// Cards that refuse the offline change.
    refuses: Vec<String>,
    /// The move command fails.
    move_fails: bool,
    /// What the failed move's error is (default: a stranded card).
    move_error: Option<String>,
    /// The cards in the VM's config when the host is asked after the move (`vm status`).
    after: Vec<String>,
    /// `vm status` fails.
    status_fails: bool,
    /// `vm stop` fails with this.
    stop_error: Option<String>,
    steps: Mutex<Vec<(String, bool, String)>>,
    not_ready: Vec<String>,
}

impl Fake {
    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
    fn pos(&self, needle: &str) -> usize {
        self.log()
            .iter()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no {needle:?} in {:#?}", self.log()))
    }
    fn has(&self, needle: &str) -> bool {
        self.log().iter().any(|l| l.contains(needle))
    }
}

#[async_trait]
impl Ops for Fake {
    async fn host(&self, server: &str, cmd: &Cmd) -> Result<String, String> {
        assert!(cmd.root, "{} runs as root", cmd.id);
        self.log
            .lock()
            .unwrap()
            .push(format!("host {server}: {}", cmd.text()));
        if self.move_fails && cmd.text().contains(" gpu-residence to-") {
            return Err(self
                .move_error
                .clone()
                .unwrap_or_else(|| "card A is STRANDED: nvidia bind failed".into()));
        }
        if cmd.text().contains(" vm status ") {
            if self.status_fails {
                return Err("exit 255: ssh: connect to host deepthought: timed out".into());
            }
            return Ok(
                serde_json::json!({"vm": "900", "running": true, "cards": self.after,
                "pins": {}})
                .to_string(),
            );
        }
        if let Some(e) = &self.stop_error
            && cmd.text().contains(" vm stop ")
        {
            return Err(e.clone());
        }
        Ok("done in 1.0s".into())
    }
    async fn set_card(&self, card: &str, online: bool, _why: &str) -> Result<(), String> {
        if !online && self.refuses.iter().any(|c| c == card) {
            return Err("a switch is already running".into());
        }
        self.log.lock().unwrap().push(format!(
            "card {card} {}",
            if online { "online" } else { "offline" }
        ));
        let mut off = self.offline.lock().unwrap();
        off.retain(|c| c != card);
        if !online {
            off.push(card.into());
        }
        Ok(())
    }
    fn online(&self, card: &str) -> bool {
        !self.offline.lock().unwrap().iter().any(|c| c == card)
    }
    async fn wait_engine_off(&self, card: &str, _limit: Duration) -> bool {
        self.log.lock().unwrap().push(format!("wait off {card}"));
        !self.wedged.iter().any(|c| c == card)
    }
    async fn wait_engine_ready(&self, card: &str, _limit: Duration) -> Result<(), String> {
        self.log.lock().unwrap().push(format!("wait ready {card}"));
        if self.not_ready.iter().any(|c| c == card) {
            return Err("still warming".into());
        }
        Ok(())
    }
    fn remember(&self, card: &str, residence: &str, _who: &str, _why: &str) {
        self.remembered
            .lock()
            .unwrap()
            .insert(card.into(), residence.into());
    }
    fn step(&self, title: &str, ok: bool, detail: &str) {
        self.steps
            .lock()
            .unwrap()
            .push((title.into(), ok, detail.into()));
    }
}

/// What the executor returned for the move of 2026-12-09 (card A to the host; the VM then
/// did not come back with card B): its summary, then stdout, then stderr.
const LIVE_FAILURE: &str = "exit 1: abhoth hostd gpu-residence: VM 900 never reported card B's telemetry; the card is back on the host
gpu-residence: cards A <- VM 900
  [  18.5s] VM 900 stopped (18.5s)
  [  75.0s] bound to nvidia after the bus reset (1.1s)
  [  79.2s] VM 900: hostpci0 (card A) removed (0.8s)
  [ 111.1s] VM 900 started (31.9s)
  no telemetry for card B from the VM (180 s: no fresh sample): stopping it, every card in it goes home
  [ 420.8s] VM 900 stopped (128.2s)
  nvidia bind: /sys/bus/pci/drivers/nvidia/bind: Device or resource busy (os error 16)
  nvidia bind try 2 did not bring the card up
  [ 439.1s] bound to nvidia (try 3) (17.6s)
  [ 445.7s] hostd: card.back, assert ok: B unlocked (boost to 1380), PL 250 W (6.6s)
  [ 447.4s] VM 900: hostpci1 (card B) removed (1.6s)
abhoth hostd gpu-residence: VM 900 never reported card B's telemetry; the card is back on the host";

// ── the setting ──────────────────────────────────────────────────────────────────────────────

#[test]
fn the_config_keys_validate() {
    let mut c = cfg(VmLifecycle::Auto);
    c.cards.get_mut("A").unwrap().residence = Some("nvd".into());
    c.cards.get_mut("B").unwrap().residence = Some("host".into());
    let errs = |c: &ControlConfig| -> Vec<String> {
        crate::control::validate::validate(c)
            .into_iter()
            .filter(|i| i.level == crate::control::validate::Level::Error)
            .map(|i| format!("{}: {}", i.path, i.message))
            .collect()
    };
    assert!(errs(&c).is_empty(), "{:#?}", errs(&c));
    // a residence that is neither the host nor the card's VM
    c.cards.get_mut("A").unwrap().residence = Some("moon".into());
    assert!(errs(&c).iter().any(|e| e.starts_with("cards.A.residence")));
    c.cards.get_mut("A").unwrap().residence = Some("nvd".into());
    // a VM table on a server no card can be passed through to
    let mut d = c.clone();
    for card in ["A", "B"] {
        let x = d.cards.get_mut(card).unwrap();
        x.satellite = None;
        x.residence = None;
    }
    assert!(errs(&d).iter().any(|e| e.starts_with("servers.nvd.vm")));
    // a relative hostd path
    let mut d = c.clone();
    d.servers.get_mut("nvd").unwrap().vm.as_mut().unwrap().hostd = "abhoth-hostd".into();
    assert!(
        errs(&d)
            .iter()
            .any(|e| e.starts_with("servers.nvd.vm.hostd"))
    );
    // the key round-trips through TOML, and `lifecycle` defaults to manual
    let t: VmHost =
        toml::from_str("id = 900\nhostd = \"/x/abhoth-hostd\"\napps = \"/mnt/Apps\"\n").unwrap();
    assert_eq!(t.lifecycle, VmLifecycle::Manual);
    assert_eq!((t.stop_after_seconds, t.backend), (600, VmBackend::Proxmox));
    assert!(
        toml::from_str::<VmHost>("id = 900\nhostd = \"/x\"\napps = \"/a\"\nbogus = 1\n").is_err()
    );
}

#[test]
fn a_runtime_choice_wins_over_the_config_and_a_pin_wins_over_both() {
    let mut c = cfg(VmLifecycle::Manual);
    assert_eq!(
        desired(&c, None, "A"),
        None,
        "unset: the router only follows"
    );
    c.cards.get_mut("A").unwrap().residence = Some("nvd".into());
    assert_eq!(desired(&c, None, "A").as_deref(), Some("nvd"));
    assert_eq!(desired(&c, Some("host"), "A").as_deref(), Some("host"));
    // the card's own server name means the host
    assert_eq!(desired(&c, Some("gpu"), "A").as_deref(), Some("host"));
    // a stored value that is no longer a place for the card falls back to the config
    assert_eq!(desired(&c, Some("gone-vm"), "A").as_deref(), Some("nvd"));
    // pins: the watchdog's rollback (or a system from before the setting) pinned A and B
    let mut st = status(false, &[]);
    st.pins.insert("A".into(), "host".into());
    st.pins.insert("B".into(), "host".into());
    let mut stored = BTreeMap::new();
    stored.insert("A".to_string(), "nvd".to_string());
    assert_eq!(reconcile_pins(&c, "nvd", &st, &stored), vec!["A", "B"]);
    stored.insert("A".into(), "host".into());
    stored.insert("B".into(), "host".into());
    assert!(
        reconcile_pins(&c, "nvd", &st, &stored).is_empty(),
        "settled"
    );
    // no pin: nothing is forced (a card in the VM keeps its setting)
    assert!(reconcile_pins(&c, "nvd", &status(true, &["A"]), &BTreeMap::new()).is_empty());
}

#[test]
fn only_places_the_card_can_live_are_accepted() {
    let c = cfg(VmLifecycle::Manual);
    assert_eq!(parse_to(&c, "A", "host").unwrap(), None);
    assert_eq!(parse_to(&c, "A", "nvd").unwrap().unwrap().vm.id, 900);
    assert!(parse_to(&c, "A", "elsewhere").is_err());
    assert!(parse_to(&c, "Z", "host").is_err());
    let mut d = c.clone();
    d.cards.get_mut("A").unwrap().satellite = None;
    assert!(
        parse_to(&d, "A", "host")
            .unwrap_err()
            .contains("no managed VM")
    );
    // the VM's host is the cards' server unless named
    assert_eq!(vm_ref(&c, "nvd").unwrap().host, "gpu");
    assert_eq!(cards_of(&c, "nvd"), vec!["A", "B"]);
}

// ── the allowlist ────────────────────────────────────────────────────────────────────────────

#[test]
fn the_commands_are_fixed_texts_for_the_hosts_allowlist() {
    let c = cfg(VmLifecycle::Manual);
    let cmds = commands_for(&c, "gpu");
    // status, start, stop; and per card: to-host, to-vm, pin host, pin vm
    assert_eq!(cmds.len(), 3 + 2 * 4);
    assert!(cmds.iter().all(|x| x.root));
    assert!(
        commands_for(&c, "nvd").is_empty(),
        "nothing privileged runs in the VM"
    );
    let text = |id: &str| -> String {
        cmds.iter()
            .find(|x| x.id.starts_with(id))
            .unwrap_or_else(|| panic!("{id}"))
            .text()
            .to_string()
    };
    assert_eq!(
        text("residence-to-host:A:"),
        "/mnt/Apps/abhoth/bin/abhoth-hostd gpu-residence to-host --cards A --vm 900 --apps /mnt/Apps"
    );
    assert_eq!(
        text("residence-to-vm:B:"),
        "/mnt/Apps/abhoth/bin/abhoth-hostd gpu-residence to-vm --cards B --vm 900 --stop-holders --restart-vm --apps /mnt/Apps"
    );
    assert_eq!(
        text("vm-status:nvd:"),
        "/mnt/Apps/abhoth/bin/abhoth-hostd vm status --vm 900 --json --apps /mnt/Apps"
    );
    assert!(
        text("residence-pin-host:A:")
            .ends_with("gpu-residence pin --cards A --to host --apps /mnt/Apps")
    );
    // the same commands reach `hostctl export` for the host
    let exported = crate::control::hostctl::commands_for(&c, "gpu").unwrap();
    for x in &cmds {
        assert!(
            exported.iter().any(|e| e.id == x.id),
            "{} not exported",
            x.id
        );
    }
    let s = VmStatus::parse(
        "note\n{\"vm\":\"900\",\"running\":true,\"cards\":[\"A\",\"B\"],\"other\":[],\"pins\":{\"B\":\"host\"},\"quiet\":null}\n",
    )
    .unwrap();
    assert!(s.running && s.cards == vec!["A", "B"] && s.pins["B"] == "host");
    assert!(VmStatus::parse("qm: not found").is_err());
}

// ── the plan: who is affected, told before anything happens ──────────────────────────────────

#[test]
fn the_plan_names_every_card_the_vm_restart_takes_down() {
    let c = cfg(VmLifecycle::Manual);
    // A and B both in the running VM; A goes to the host: the VM restarts, B blips
    let p = plan_move(&c, "A", "host", &status(true, &["A", "B"]), &[]).unwrap();
    assert_eq!((p.from.as_str(), p.to.as_str()), ("nvd", "host"));
    assert!(p.restarts_vm && !p.already && !p.stops_vm_after);
    assert_eq!(p.affected, vec!["A", "B"]);
    assert_eq!(p.interrupts, vec!["A", "B"]);
    assert!(
        p.summary.contains("card B goes offline with it"),
        "{}",
        p.summary
    );
    // A is already offline (wedged): only B's service is interrupted
    let p = plan_move(&c, "A", "host", &status(true, &["A", "B"]), &["A".into()]).unwrap();
    assert_eq!(p.interrupts, vec!["B"]);
    // A on the host goes to the VM that holds B
    let p = plan_move(&c, "A", "nvd", &status(true, &["B"]), &[]).unwrap();
    assert!(p.restarts_vm);
    assert_eq!(p.affected, vec!["A", "B"]);
    // nothing to do
    let p = plan_move(&c, "A", "host", &status(true, &["B"]), &[]).unwrap();
    assert!(p.already && p.affected.is_empty() && !p.restarts_vm);
    let p = plan_move(&c, "A", "nvd", &status(true, &["A"]), &[]).unwrap();
    assert!(p.already);
    // in the VM's config but the VM is stopped: going "to the VM" starts it
    let p = plan_move(&c, "A", "nvd", &status(false, &["A"]), &[]).unwrap();
    assert!(!p.already && !p.restarts_vm);
    assert!(p.summary.contains("starts"), "{}", p.summary);
    // auto: the last card leaving stops the VM afterwards
    let auto = cfg(VmLifecycle::Auto);
    let p = plan_move(&auto, "A", "host", &status(true, &["A"]), &[]).unwrap();
    assert!(p.stops_vm_after);
    let p = plan_move(&auto, "A", "host", &status(true, &["A", "B"]), &[]).unwrap();
    assert!(!p.stops_vm_after, "B still lives in it");
}

// ── the move ─────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_move_follows_the_scripts_order_and_puts_every_card_back() {
    let c = cfg(VmLifecycle::Manual);
    let st = status(true, &["A", "B"]);
    let plan = plan_move(&c, "A", "host", &st, &[]).unwrap();
    let f = Fake::default();
    let r = run_move(&f, &c, &plan, &st, "james").await.unwrap();
    assert_eq!(r, MoveReport::default());
    // offline, engines off, pin, move, online, ready
    assert!(f.pos("card A offline") < f.pos("wait off A"));
    assert!(f.pos("card B offline") < f.pos("wait off B"));
    assert!(f.pos("wait off B") < f.pos("pin --cards A --to host"));
    assert!(f.pos("pin --cards A --to host") < f.pos("gpu-residence to-host --cards A"));
    assert!(f.pos("gpu-residence to-host --cards A") < f.pos("card A online"));
    assert!(f.pos("card B online") < f.pos("wait ready B"));
    assert!(
        f.log().iter().all(|l| !l.starts_with("host nvd")),
        "privileged steps run on the host"
    );
    assert_eq!(f.remembered.lock().unwrap()["A"], "host");
    assert!(f.online("A") && f.online("B"));
}

/// 2026-12-07 and 12-08: card A hung in the VM (GPU at 100 %, nothing loaded) and its engine
/// would not stop. The way out to the host must not wait on it: the VM's stop ends it.
#[tokio::test]
async fn a_wedged_card_in_the_vm_does_not_block_its_move_to_the_host() {
    let c = cfg(VmLifecycle::Manual);
    let st = status(true, &["A", "B"]);
    // A was taken offline by hand when it wedged
    let f = Fake {
        wedged: vec!["A".into()],
        ..Default::default()
    };
    f.offline.lock().unwrap().push("A".into());
    let plan = plan_move(&c, "A", "host", &st, &["A".into()]).unwrap();
    let r = run_move(&f, &c, &plan, &st, "james").await.unwrap();
    assert_eq!(r.forced, vec!["A"]);
    assert!(f.has("gpu-residence to-host --cards A"), "the move ran");
    assert!(
        f.online("A"),
        "the moved card comes online: that is what the move was for"
    );
    // B was serving in the same VM: told beforehand, taken offline cleanly before the VM
    // stops, and back online and ready after it
    assert_eq!(plan.interrupts, vec!["B"]);
    assert!(f.pos("card B offline") < f.pos("gpu-residence to-host --cards A"));
    assert!(f.pos("gpu-residence to-host --cards A") < f.pos("card B online"));
    assert!(f.pos("card B online") < f.pos("wait ready B"));
    assert!(f.has("wait ready A"));
    assert!(
        !f.has("card A offline"),
        "A was offline already: not touched before the move"
    );
    assert!(f.online("B"));
    assert!(r.not_ready.is_empty());
    assert_eq!(f.remembered.lock().unwrap()["A"], "host");
    assert!(
        f.has("pin --cards A --to host"),
        "pinned: a reboot leaves A on the host"
    );
    // and when the wedged engine also holds the switch (offline is refused)
    let f = Fake {
        wedged: vec!["A".into()],
        refuses: vec!["A".into()],
        ..Default::default()
    };
    let plan = plan_move(&c, "A", "host", &st, &[]).unwrap();
    run_move(&f, &c, &plan, &st, "james").await.unwrap();
    assert!(f.has("gpu-residence to-host --cards A"));
}

/// The same excuse is not made for a card on the host: its engine has to stop first.
#[tokio::test]
async fn an_engine_on_the_host_that_will_not_stop_fails_the_move_before_anything_moves() {
    let c = cfg(VmLifecycle::Manual);
    let st = status(true, &["B"]);
    let f = Fake {
        wedged: vec!["A".into()],
        ..Default::default()
    };
    let plan = plan_move(&c, "A", "nvd", &st, &[]).unwrap();
    let e = run_move(&f, &c, &plan, &st, "james").await.unwrap_err();
    assert!(
        e.contains("did not stop") && e.contains("nothing moved"),
        "{e}"
    );
    assert!(!f.has("gpu-residence to-vm"), "{:#?}", f.log());
    assert!(f.online("A") && f.online("B"), "both back online");
    assert!(f.remembered.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_move_that_moved_nothing_puts_the_pin_and_the_setting_back() {
    let c = cfg(VmLifecycle::Manual);
    let st = status(true, &["A", "B"]);
    let f = Fake {
        move_fails: true,
        // the host says both cards are still in the VM
        after: vec!["A".into(), "B".into()],
        ..Default::default()
    };
    // A was offline before the move: a failed move leaves it offline, B comes back
    f.offline.lock().unwrap().push("A".into());
    let plan = plan_move(&c, "A", "host", &st, &["A".into()]).unwrap();
    let e = run_move(&f, &c, &plan, &st, "james").await.unwrap_err();
    assert!(e.contains("STRANDED"), "{e}");
    assert!(
        e.contains("card A is on the VM (nvd)") && e.contains("card B is on the VM (nvd)"),
        "{e}"
    );
    assert_eq!(
        *f.remembered.lock().unwrap(),
        BTreeMap::from([("A".to_string(), "nvd".to_string())]),
        "A's setting says where it is; B, which did not move, is not written"
    );
    assert!(
        f.pos("pin --cards A --to host") < f.pos("gpu-residence to-host")
            && f.pos("gpu-residence to-host") < f.pos("vm status")
            && f.pos("vm status") < f.pos("pin --cards A --to vm"),
        "the host is asked, then the pin is put back: {:#?}",
        f.log()
    );
    assert!(!f.has("pin --cards B"), "{:#?}", f.log());
    assert!(!f.online("A") && f.online("B"));
    assert!(f.has("wait ready B") && !f.has("wait ready A"));
}

/// 2026-12-09, the first move through the setting: card A reached the host, the VM did not
/// come back with card B, hostd sent B home, and the command failed. The router then removed
/// A's pin and kept its setting "VM": the next boot would have taken A back into the VM.
#[tokio::test]
async fn a_failed_move_leaves_pin_and_setting_where_the_cards_are() {
    let c = cfg(VmLifecycle::Manual);
    let st = status(true, &["A", "B"]);
    let f = Fake {
        move_fails: true,
        move_error: Some(LIVE_FAILURE.into()),
        after: vec![], // both cards are out of the VM's config
        ..Default::default()
    };
    f.offline.lock().unwrap().push("A".into());
    let plan = plan_move(&c, "A", "host", &st, &["A".into()]).unwrap();
    let e = run_move(&f, &c, &plan, &st, "james").await.unwrap_err();
    assert_eq!(
        *f.remembered.lock().unwrap(),
        BTreeMap::from([
            ("A".to_string(), "host".to_string()),
            ("B".to_string(), "host".to_string())
        ]),
        "both settings say host"
    );
    assert!(
        !f.has("--to vm"),
        "no pin is taken away from a card that is on the host: {:#?}",
        f.log()
    );
    assert!(
        f.pos("vm status") < f.pos("pin --cards B --to host"),
        "B, sent home by the failure, is pinned there: {:#?}",
        f.log()
    );
    let last_a = f
        .log()
        .iter()
        .rposition(|l| l.contains("pin --cards A --to host"))
        .unwrap();
    assert!(
        last_a > f.pos("vm status"),
        "A's pin is written again after the failure"
    );
    // the job's error is the reason, not the tail of what hostd printed while cleaning up
    assert!(
        e.starts_with(
            "the move of card A to the host failed: VM 900 never reported card B's telemetry; \
             the card is back on the host. Now card A is on the host, card B is on the host"
        ),
        "{e}"
    );
    assert!(
        !e.contains("nvidia bind") && !e.contains("hostpci1") && !e.contains("exit 1"),
        "{e}"
    );
    // the failed step keeps all of hostd's output, and where the cards are is a step
    let steps = f.steps.lock().unwrap().clone();
    let failed = steps
        .iter()
        .find(|(t, ..)| t == "card A move to the host")
        .unwrap();
    assert!(!failed.1 && failed.2.contains("nvidia bind try 2"));
    let now = steps
        .iter()
        .find(|(t, ..)| t == "where the cards are now")
        .unwrap();
    assert!(now.1 && now.2.contains("card B is on the host"), "{now:?}");
    // B was online: it comes back online on the host; A stays as it was
    assert!(!f.online("A") && f.online("B"));
}

#[tokio::test]
async fn a_failed_move_to_the_vm_that_left_the_card_on_the_host_keeps_it_pinned_there() {
    let c = cfg(VmLifecycle::Manual);
    let st = status(true, &["B"]);
    let f = Fake {
        move_fails: true,
        move_error: Some(
            "exit 1: abhoth hostd gpu-residence: VM 900 did not start: timeout waiting on systemd"
                .into(),
        ),
        after: vec![], // the VM did not start: hostd sent A and B home
        ..Default::default()
    };
    let plan = plan_move(&c, "A", "nvd", &st, &[]).unwrap();
    let e = run_move(&f, &c, &plan, &st, "james").await.unwrap_err();
    assert_eq!(f.remembered.lock().unwrap()["A"], "host");
    assert_eq!(f.remembered.lock().unwrap()["B"], "host");
    assert!(
        f.pos("pin --cards A --to vm") < f.pos("gpu-residence to-vm")
            && f.pos("gpu-residence to-vm") < f.pos("pin --cards A --to host"),
        "{:#?}",
        f.log()
    );
    assert!(f.has("pin --cards B --to host"));
    assert!(
        e.contains("failed: VM 900 did not start: timeout waiting on systemd."),
        "{e}"
    );
}

#[tokio::test]
async fn a_failed_move_with_a_silent_host_puts_the_pin_back_and_says_so() {
    let c = cfg(VmLifecycle::Manual);
    let st = status(true, &["A", "B"]);
    let f = Fake {
        move_fails: true,
        status_fails: true,
        ..Default::default()
    };
    let plan = plan_move(&c, "A", "host", &st, &[]).unwrap();
    let e = run_move(&f, &c, &plan, &st, "james").await.unwrap_err();
    assert!(f.remembered.lock().unwrap().is_empty());
    assert!(f.pos("vm status") < f.pos("pin --cards A --to vm"));
    assert!(
        e.contains("did not say where the cards are now")
            && e.contains("ssh: connect to host deepthought: timed out"),
        "{e}"
    );
}

#[test]
fn the_cause_of_a_failed_host_command_is_hostds_last_word() {
    assert_eq!(
        cause(LIVE_FAILURE),
        "VM 900 never reported card B's telemetry; the card is back on the host"
    );
    // stderr's last three lines, joined: hostd's own line wins
    assert_eq!(
        cause("exit 1: warning: x | abhoth hostd vm: VM 900 did not stop: qm stop timed out\nout"),
        "VM 900 did not stop: qm stop timed out"
    );
    // not hostd (ssh, the allowlist): all of the summary's text
    assert_eq!(
        cause("exit 255: ssh: connect to host deepthought: timed out"),
        "ssh: connect to host deepthought: timed out"
    );
    // a time-out is said
    assert_eq!(
        cause("timed out: abhoth hostd gpu-residence: still waiting\n  [ 3600.0s] x"),
        "still waiting (timed out)"
    );
    // nothing on stderr: the last of what it printed
    assert_eq!(cause("exit 3\n  one\n  two\n"), "one | two");
    assert_eq!(
        cause("exit 3"),
        "the host command failed (exit 3) without a message"
    );
    // an error that is not the executor's (the fake's, a refused request)
    assert_eq!(
        cause("the VM runs on server x, which this router does not switch"),
        "the VM runs on server x, which this router does not switch"
    );
    assert_eq!(cause(""), "the host command failed without a message");
}

#[tokio::test]
async fn a_vm_that_does_not_stop_says_why() {
    let c = cfg(VmLifecycle::Manual);
    let vm = vm_ref(&c, "nvd").unwrap();
    let st = status(true, &["B"]);
    let plan = plan_vm(&c, &vm, false, &st, &[]);
    let f = Fake {
        stop_error: Some(
            "exit 1: abhoth hostd vm: VM 900 did not stop: qm shutdown timed out\n  [  1.0s] asked\n  noise\n  more noise"
                .into(),
        ),
        ..Default::default()
    };
    let e = run_vm_stop(&f, &vm, &plan, "james").await.unwrap_err();
    assert_eq!(e, "VM 900 did not stop: qm shutdown timed out");
    let f = Fake {
        stop_error: Some("exit 1: abhoth hostd vm: qm: VM is locked (backup)".into()),
        ..Default::default()
    };
    let e = run_vm_stop(&f, &vm, &plan, "james").await.unwrap_err();
    assert_eq!(e, "VM 900 did not stop: qm: VM is locked (backup)");
}

#[test]
fn a_step_lasts_from_the_end_of_the_one_before() {
    let clock = StepClock::new(1_000);
    // the first step: from the job's start
    assert_eq!(clock.span(1_004), (1_000, 1_004));
    assert_eq!(clock.span(1_004), (1_004, 1_004), "nothing in between");
    assert_eq!(clock.span(1_451), (1_004, 1_451), "the move itself: 447 s");
    // a clock set back never gives a negative length
    assert_eq!(clock.span(1_400), (1_400, 1_400));
    assert_eq!(clock.span(1_420), (1_400, 1_420));
}

#[tokio::test]
async fn a_slow_engine_after_the_move_is_reported_not_failed() {
    let c = cfg(VmLifecycle::Manual);
    let st = status(true, &["A", "B"]);
    let f = Fake {
        not_ready: vec!["B".into()],
        ..Default::default()
    };
    let plan = plan_move(&c, "A", "host", &st, &[]).unwrap();
    let r = run_move(&f, &c, &plan, &st, "james").await.unwrap();
    assert_eq!(r.not_ready, vec!["B"]);
    // already there: only the setting and the pin are written
    let f = Fake::default();
    let st = status(true, &["B"]);
    let plan = plan_move(&c, "A", "host", &st, &[]).unwrap();
    run_move(&f, &c, &plan, &st, "james").await.unwrap();
    assert_eq!(
        f.log(),
        vec![
            "host gpu: /mnt/Apps/abhoth/bin/abhoth-hostd gpu-residence pin --cards A --to host --apps /mnt/Apps"
        ]
    );
    assert_eq!(f.remembered.lock().unwrap()["A"], "host");
}

// ── the VM itself ────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_stop_takes_the_cards_offline_first_and_a_start_brings_them_back() {
    let c = cfg(VmLifecycle::Manual);
    let vm = vm_ref(&c, "nvd").unwrap();
    let st = status(true, &["A", "B"]);
    let plan = plan_vm(&c, &vm, false, &st, &["A".into()]);
    assert_eq!(plan.affected, vec!["A", "B"]);
    assert_eq!(plan.interrupts, vec!["B"], "A was offline already");
    assert!(plan.summary.contains("offline until it is started again"));
    let f = Fake {
        wedged: vec!["A".into()],
        ..Default::default()
    };
    f.offline.lock().unwrap().push("A".into());
    run_vm_stop(&f, &vm, &plan, "james").await.unwrap();
    assert!(f.pos("card B offline") < f.pos("vm stop --vm 900"));
    assert!(
        f.has("vm stop --vm 900"),
        "a wedged engine does not hold the stop up"
    );
    // the start brings back the cards the stop took offline, not the one that was off before
    run_vm_start(&f, &vm, &plan.interrupts, "james")
        .await
        .unwrap();
    assert!(f.pos("vm start --vm 900") < f.pos("card B online"));
    assert!(f.online("B") && !f.online("A"));
    assert!(plan_vm(&c, &vm, true, &st, &[]).already);
    assert!(plan_vm(&c, &vm, false, &status(false, &["A"]), &[]).already);
}

// ── lifecycle = "auto" ───────────────────────────────────────────────────────────────────────

#[test]
fn auto_stops_an_empty_vm_after_the_grace_period_and_never_an_idle_one() {
    let c = cfg(VmLifecycle::Auto);
    let vm = vm_ref(&c, "nvd").unwrap().vm;
    let known = cards_of(&c, "nvd");
    let mut st = AutoState::default();
    let t0 = 1_000_000;
    // a card lives in it: it stays up however idle its engines are
    for i in 0..100 {
        assert_eq!(
            auto_decide(
                &vm,
                &status(true, &["B"]),
                &known,
                &["B".into()],
                &mut st,
                t0 + i * 60_000
            ),
            Auto::Nothing
        );
    }
    // the last card left: the grace period (600 s) runs from the first empty tick
    let t1 = t0 + 10_000_000;
    assert_eq!(
        auto_decide(&vm, &status(true, &[]), &known, &[], &mut st, t1),
        Auto::Nothing
    );
    assert_eq!(
        auto_decide(&vm, &status(true, &[]), &known, &[], &mut st, t1 + 599_000),
        Auto::Nothing
    );
    // a card came back in between: the clock starts again
    assert_eq!(
        auto_decide(
            &vm,
            &status(true, &["A"]),
            &known,
            &[],
            &mut st,
            t1 + 599_500
        ),
        Auto::Nothing
    );
    assert_eq!(
        auto_decide(&vm, &status(true, &[]), &known, &[], &mut st, t1 + 600_000),
        Auto::Nothing
    );
    assert_eq!(
        auto_decide(
            &vm,
            &status(true, &[]),
            &known,
            &[],
            &mut st,
            t1 + 1_199_000
        ),
        Auto::Nothing
    );
    assert_eq!(
        auto_decide(
            &vm,
            &status(true, &[]),
            &known,
            &[],
            &mut st,
            t1 + 1_200_000
        ),
        Auto::Stop
    );
    // a device that is no card of ours does not keep it up, nor count as one
    let mut st = AutoState::default();
    let other = status(true, &["X"]);
    assert_eq!(
        auto_decide(&vm, &other, &known, &[], &mut st, 0),
        Auto::Nothing
    );
    assert_eq!(
        auto_decide(&vm, &other, &known, &[], &mut st, 600_000),
        Auto::Stop
    );
}

#[test]
fn auto_starts_the_vm_when_a_card_that_lives_in_it_needs_it() {
    let c = cfg(VmLifecycle::Auto);
    let vm = vm_ref(&c, "nvd").unwrap().vm;
    let known = cards_of(&c, "nvd");
    let mut st = AutoState::default();
    // stopped, and no online card lives in it: stays stopped
    assert_eq!(
        auto_decide(&vm, &status(false, &[]), &known, &[], &mut st, 0),
        Auto::Nothing
    );
    assert_eq!(
        auto_decide(&vm, &status(false, &["A"]), &known, &[], &mut st, 0),
        Auto::Nothing,
        "A is offline"
    );
    // an online card lives in it: start, and not again every tick if it does not come up
    let down = status(false, &["A"]);
    let want = vec!["A".to_string()];
    assert_eq!(
        auto_decide(&vm, &down, &known, &want, &mut st, 1_000),
        Auto::Start
    );
    assert_eq!(
        auto_decide(&vm, &down, &known, &want, &mut st, 31_000),
        Auto::Nothing
    );
    assert_eq!(
        auto_decide(&vm, &down, &known, &want, &mut st, 1_000 + START_RETRY_MS),
        Auto::Start
    );
    // it came up: nothing more
    assert_eq!(
        auto_decide(
            &vm,
            &status(true, &["A"]),
            &known,
            &want,
            &mut st,
            2_000_000
        ),
        Auto::Nothing
    );
    assert_eq!(st, AutoState::default());
}

#[test]
fn manual_never_starts_or_stops_anything() {
    let c = cfg(VmLifecycle::Manual);
    let vm = vm_ref(&c, "nvd").unwrap().vm;
    let known = cards_of(&c, "nvd");
    let mut st = AutoState::default();
    for (s, want) in [
        (status(true, &[]), vec![]),
        (status(false, &["A"]), vec!["A".to_string()]),
    ] {
        for t in [0, 10_000_000] {
            assert_eq!(
                auto_decide(&vm, &s, &known, &want, &mut st, t),
                Auto::Nothing
            );
        }
    }
}
