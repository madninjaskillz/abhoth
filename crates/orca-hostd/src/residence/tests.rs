//! The residence state machine against a fake host.

use super::*;

const UUID: &str = "GPU-bc06470a-f862-e844-a068-285503151549";

fn card() -> Card {
    Card::new("B", UUID, "01:00.0")
}

#[derive(Default)]
struct Fake {
    driver: Option<String>,
    override_: String,
    vm: bool,
    /// nvidia binds that fail before one works.
    bind_fails: u32,
    /// A bus reset makes the next bind work.
    reset_fixes: bool,
    unbind_hangs: bool,
    holders: Vec<Holder>,
    tele_ok: bool,
    shutdown_ignored: bool,
    persistenced_stays: bool,
    thp: Option<String>,
    /// `qm config`'s hostpci lines.
    hostpci: Vec<(String, String)>,
    ran: Vec<String>,
    wrote: Vec<(String, String)>,
    told: Vec<ToHostd>,
    said: Vec<String>,
}

impl Fake {
    fn on_host() -> Fake {
        Fake {
            driver: Some(NVIDIA.into()),
            tele_ok: true,
            ..Default::default()
        }
    }
    fn in_vm() -> Fake {
        Fake {
            driver: Some(VFIO.into()),
            override_: VFIO.into(),
            vm: true,
            tele_ok: true,
            hostpci: vec![("hostpci0".into(), "0000:01:00.0,pcie=1".into())],
            ..Default::default()
        }
    }
    fn stranded(&self) -> bool {
        self.told
            .iter()
            .any(|m| matches!(m, ToHostd::CardAway { stranded: true, .. }))
    }
    fn away_then_back(&self) -> (bool, bool) {
        let away = self.told.iter().any(|m| {
            matches!(
                m,
                ToHostd::CardAway {
                    stranded: false,
                    ..
                }
            )
        });
        let back = matches!(self.told.last(), Some(ToHostd::CardBack { .. }));
        (away, back)
    }
}

impl Sys for Fake {
    fn read(&self, path: &str) -> Option<String> {
        if path == THP_DEFRAG {
            return self.thp.clone();
        }
        (path.contains("/proc/driver/nvidia/gpus/0000:01:00.0/information")
            && self.driver.as_deref() == Some(NVIDIA))
        .then(|| "Model: Tesla V100\nDevice Minor: 1\n".to_string())
    }
    fn write(&mut self, path: &str, data: &str, _t: Duration) -> Result<(), String> {
        self.wrote.push((path.into(), data.into()));
        if path.ends_with("/nvidia/unbind") {
            if self.unbind_hangs {
                return Err("no answer in 30 s (hung)".into());
            }
            self.driver = None;
        } else if path.ends_with("/vfio-pci/unbind") {
            self.driver = None;
        } else if path.ends_with("/driver_override") {
            self.override_ = data.trim().to_string();
        } else if path.ends_with("/vfio-pci/bind") {
            if self.override_ == VFIO {
                self.driver = Some(VFIO.into());
            }
        } else if path.ends_with("/nvidia/bind") {
            if self.bind_fails > 0 {
                self.bind_fails -= 1;
                return Err("No such device".into());
            }
            self.driver = Some(NVIDIA.into());
        } else if path == THP_DEFRAG {
            self.thp = Some(format!("always [{data}] never"));
        } else if path.ends_with("/reset") && self.reset_fixes {
            self.bind_fails = 0;
        }
        Ok(())
    }
    fn driver(&self, _bdf: &str) -> Option<String> {
        self.driver.clone()
    }
    fn iommu_group(&self, _bdf: &str) -> Option<String> {
        Some("12".into())
    }
    fn run(&mut self, argv: &[&str]) -> Result<String, String> {
        let cmd = argv.join(" ");
        self.ran.push(cmd.clone());
        assert!(
            !cmd.contains("reboot") && !cmd.contains("shutdown -r"),
            "never reboots"
        );
        match argv {
            ["qm", "status", _] => Ok(format!(
                "status: {}\n",
                if self.vm { "running" } else { "stopped" }
            )),
            ["qm", "start", _, "--timeout", _] => {
                if self.driver.as_deref() != Some(VFIO) {
                    return Err("hostpci: no vfio device".into());
                }
                self.vm = true;
                Ok(String::new())
            }
            ["qm", "shutdown", ..] => {
                if !self.shutdown_ignored {
                    self.vm = false;
                }
                Ok(String::new())
            }
            ["qm", "stop", _] => {
                self.vm = false;
                Ok(String::new())
            }
            ["qm", "config", _] => Ok(self
                .hostpci
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{k}: {v}
"
                    )
                })
                .collect()),
            ["qm", "set", _, "--delete", k] => {
                assert!(!self.vm, "config changed with the VM stopped");
                self.hostpci.retain(|(x, _)| x != k);
                Ok(String::new())
            }
            ["qm", "set", _, k, v] => {
                assert!(!self.vm, "config changed with the VM stopped");
                self.hostpci
                    .push((k.trim_start_matches("--").into(), v.to_string()));
                Ok(String::new())
            }
            ["nvidia-smi", "--query-gpu=uuid", ..] => {
                Ok(if self.driver.as_deref() == Some(NVIDIA) {
                    format!("GPU-284c4e20\n{UUID}\n")
                } else {
                    "GPU-284c4e20\n".into()
                })
            }
            ["nvidia-smi", "-i", _, "-pm", "0"] => {
                if !self.persistenced_stays {
                    self.holders.retain(|h| !is_persistenced(&h.comm));
                }
                Ok(String::new())
            }
            ["docker", "stop", c] => {
                let c = c.to_string();
                self.holders.retain(|h| h.container.as_deref() != Some(&c));
                Ok(String::new())
            }
            _ => Ok(String::new()),
        }
    }
    fn holders(&self, devs: &[String]) -> Vec<Holder> {
        if devs.iter().any(|d| d == "/dev/nvidia1") {
            self.holders.clone()
        } else if devs.iter().any(|d| d == "/dev/vfio/12") && self.vm {
            vec![Holder {
                pid: 9,
                comm: "kvm".into(),
                container: None,
            }]
        } else {
            Vec::new()
        }
    }
    fn hostd(&mut self, msg: ToHostd) -> Result<FromHostd, String> {
        self.told.push(msg);
        Ok(FromHostd::Ack)
    }
    fn wait_telemetry(&mut self, _uuid: &str, _t: Duration) -> Result<(), String> {
        if self.vm && self.driver.as_deref() == Some(VFIO) && self.tele_ok {
            Ok(())
        } else {
            Err("no fresh sample".into())
        }
    }
    fn sleep(&mut self, _d: Duration) {}
    fn say(&mut self, line: &str) {
        self.said.push(line.into());
    }
    fn persistence_lock(&mut self) -> Result<Option<crate::persistenced::PmLock>, String> {
        self.ran.push("persistence lock".into());
        Ok(None)
    }
}

#[test]
fn persistence_lock_covers_pm0_to_unbind() {
    let mut f = Fake::on_host();
    to_vm(&mut f, &card(), "900", false).unwrap();
    let lock = f.ran.iter().position(|c| c == "persistence lock");
    let pm0 = f.ran.iter().position(|c| c.ends_with("-pm 0"));
    assert!(
        lock.is_some() && lock < pm0,
        "lock taken before -pm 0: {:?}",
        f.ran
    );
    // The real lock: a second taker waits while a move holds it.
    #[cfg(unix)]
    {
        let d = tempfile::tempdir().unwrap();
        let mut sys = HostSys::new(d.path().join("hostd.sock"), Vec::new());
        let held = sys.persistence_lock().unwrap().expect("a real lock");
        assert!(crate::persistenced::PmLock::acquire(d.path(), Duration::ZERO).is_err());
        drop(held);
        assert!(crate::persistenced::PmLock::acquire(d.path(), Duration::ZERO).is_ok());
    }
}

#[test]
fn card_bus_becomes_a_full_address() {
    assert_eq!(card().bdf, "0000:01:00.0");
    assert_eq!(Card::new("C", "x", "0000:E1:00.0").bdf, "0000:e1:00.0");
}

#[test]
fn round_trip() {
    let mut f = Fake::on_host();
    f.holders = vec![Holder {
        pid: 1,
        comm: "nvidia-persiste".into(),
        container: None,
    }];
    let r = to_vm(&mut f, &card(), "900", false).unwrap();
    assert!(!r.already);
    assert_eq!(f.driver.as_deref(), Some(VFIO));
    assert!(f.vm);
    assert!(matches!(
        f.told[0],
        ToHostd::CardAway {
            stranded: false,
            ..
        }
    ));
    assert!(
        f.ran
            .iter()
            .any(|c| c == &format!("nvidia-smi -i {UUID} -pm 0"))
    );
    assert!(
        f.wrote
            .iter()
            .any(|(p, d)| p.ends_with("/nvidia/unbind") && d == "0000:01:00.0")
    );
    let r = to_host(&mut f, &card(), "900").unwrap();
    assert!(!r.already);
    assert_eq!(f.driver.as_deref(), Some(NVIDIA));
    assert!(!f.vm);
    assert_eq!(f.override_, "", "driver_override cleared");
    assert_eq!(f.away_then_back(), (true, true));
    assert!(
        f.ran
            .iter()
            .any(|c| c == &format!("nvidia-smi -i {UUID} -pm 1"))
    );
    assert!(
        !f.wrote.iter().any(|(p, _)| p.ends_with("/reset")),
        "no reset needed"
    );
    assert!(!f.stranded());
}

#[test]
fn both_directions_are_idempotent() {
    let mut f = Fake::in_vm();
    assert!(to_vm(&mut f, &card(), "900", false).unwrap().already);
    assert!(f.wrote.is_empty(), "nothing written");
    assert!(!f.ran.iter().any(|c| c.starts_with("qm start")));
    let mut f = Fake::on_host();
    assert!(to_host(&mut f, &card(), "900").unwrap().already);
    assert!(f.wrote.is_empty());
    assert!(matches!(f.told.last(), Some(ToHostd::CardBack { .. })));
}

#[test]
fn half_done_moves_carry_on() {
    // Interrupted after the unbind: no driver, VM stopped.
    let mut f = Fake::on_host();
    f.driver = None;
    to_vm(&mut f, &card(), "900", false).unwrap();
    assert_eq!(f.driver.as_deref(), Some(VFIO));
    assert!(f.vm);
    // VM stopped by hand with the card on vfio-pci: to-host carries on.
    f.vm = false;
    to_host(&mut f, &card(), "900").unwrap();
    assert_eq!(f.driver.as_deref(), Some(NVIDIA));
}

#[test]
fn holders_refuse_unless_told() {
    let mut f = Fake::on_host();
    f.holders = vec![Holder {
        pid: 42,
        comm: "python3".into(),
        container: None,
    }];
    let e = to_vm(&mut f, &card(), "900", true).unwrap_err();
    assert!(e.contains("42 (python3)"), "{e}");
    assert_eq!(f.driver.as_deref(), Some(NVIDIA));
    assert!(f.told.is_empty(), "hostd not told: nothing moved");

    let mut f = Fake::on_host();
    f.holders = vec![Holder {
        pid: 7,
        comm: "ninfer".into(),
        container: Some("abc123".into()),
    }];
    let e = to_vm(&mut f, &card(), "900", false).unwrap_err();
    assert!(e.contains("abc123") && e.contains("--stop-holders"), "{e}");
    assert_eq!(f.driver.as_deref(), Some(NVIDIA));
    to_vm(&mut f, &card(), "900", true).unwrap();
    assert!(f.ran.iter().any(|c| c == "docker stop abc123"));
    assert!(f.vm);
}

#[test]
fn a_running_vm_without_the_card_is_refused() {
    let mut f = Fake::on_host();
    f.vm = true;
    let e = to_vm(&mut f, &card(), "900", false).unwrap_err();
    assert!(e.contains("stop the VM first"), "{e}");
    assert_eq!(f.driver.as_deref(), Some(NVIDIA));
}

#[test]
fn bind_is_retried_then_bus_reset() {
    let mut f = Fake::in_vm();
    f.bind_fails = 2;
    to_host(&mut f, &card(), "900").unwrap();
    assert_eq!(f.driver.as_deref(), Some(NVIDIA));
    assert!(!f.wrote.iter().any(|(p, _)| p.ends_with("/reset")));

    let mut f = Fake::in_vm();
    f.bind_fails = 99;
    f.reset_fixes = true;
    to_host(&mut f, &card(), "900").unwrap();
    assert_eq!(f.driver.as_deref(), Some(NVIDIA));
    assert!(
        f.wrote
            .iter()
            .any(|(p, d)| p == "/sys/bus/pci/devices/0000:01:00.0/reset" && d == "1")
    );
    assert!(!f.stranded());
}

#[test]
fn total_failure_strands_and_never_reboots() {
    let mut f = Fake::in_vm();
    f.bind_fails = 99;
    let e = to_host(&mut f, &card(), "900").unwrap_err();
    assert!(e.contains("STRANDED") && e.contains("Not rebooting"), "{e}");
    assert!(f.stranded());
    assert_eq!(
        f.wrote
            .iter()
            .filter(|(p, _)| p.ends_with("/nvidia/bind"))
            .count(),
        BIND_TRIES as usize + 1
    );
    // Re-runnable once the cause is fixed.
    f.bind_fails = 0;
    to_host(&mut f, &card(), "900").unwrap();
    assert_eq!(f.driver.as_deref(), Some(NVIDIA));
    assert!(matches!(f.told.last(), Some(ToHostd::CardBack { .. })));
}

#[test]
fn a_hung_unbind_strands() {
    let mut f = Fake::on_host();
    f.unbind_hangs = true;
    let e = to_vm(&mut f, &card(), "900", false).unwrap_err();
    assert!(e.contains("STRANDED"), "{e}");
    assert!(f.stranded());
    assert!(!f.vm);
}

#[test]
fn no_vm_telemetry_puts_the_card_back() {
    let mut f = Fake::on_host();
    f.tele_ok = false;
    let e = to_vm(&mut f, &card(), "900", false).unwrap_err();
    assert!(e.contains("never reported"), "{e}");
    assert!(!f.vm, "the VM is stopped");
    assert_eq!(f.driver.as_deref(), Some(NVIDIA));
    assert_eq!(f.away_then_back(), (true, true));
}

#[test]
fn a_vm_ignoring_shutdown_is_stopped() {
    let mut f = Fake::in_vm();
    f.shutdown_ignored = true;
    to_host(&mut f, &card(), "900").unwrap();
    assert!(f.ran.iter().any(|c| c == "qm stop 900"));
    assert_eq!(f.driver.as_deref(), Some(NVIDIA));
}

#[test]
fn persistenced_must_let_go() {
    let mut f = Fake::on_host();
    f.persistenced_stays = true;
    f.holders = vec![Holder {
        pid: 3294,
        comm: "nvidia-persiste".into(),
        container: None,
    }];
    let e = to_vm(&mut f, &card(), "900", false).unwrap_err();
    assert!(e.contains("still held by 3294"), "{e}");
    assert_eq!(f.driver.as_deref(), Some(NVIDIA));
    assert!(
        !f.wrote.iter().any(|(p, _)| p.ends_with("/nvidia/unbind")),
        "never unbinds a held card"
    );
    assert_eq!(f.away_then_back(), (true, true));
}

#[test]
fn thp_defrag_is_deferred_for_the_start_and_put_back() {
    let mut f = Fake::on_host();
    f.thp = Some("always defer defer+madvise [madvise] never".into());
    to_vm(&mut f, &card(), "900", false).unwrap();
    let thp: Vec<&str> = f
        .wrote
        .iter()
        .filter(|(p, _)| p == THP_DEFRAG)
        .map(|(_, d)| d.as_str())
        .collect();
    assert_eq!(thp, ["defer", "madvise"]);
    assert_eq!(thp_mode("always [never]").as_deref(), Some("never"));
    // Already `never`/`defer`: left alone.
    let mut f = Fake::on_host();
    f.thp = Some("always defer defer+madvise madvise [never]".into());
    to_vm(&mut f, &card(), "900", false).unwrap();
    assert!(!f.wrote.iter().any(|(p, _)| p == THP_DEFRAG));
}

/// A telemetry poll's nvidia-smi is not refused up front: the move waits for it after
/// `-pm 0` (and, if it never lets go, puts the card back as with any holder).
#[test]
fn a_transient_nvidia_smi_is_waited_for_not_refused() {
    let mut f = Fake::on_host();
    f.holders = vec![Holder {
        pid: 5,
        comm: "nvidia-smi".into(),
        container: None,
    }];
    let e = to_vm(&mut f, &card(), "900", true).unwrap_err();
    assert!(!e.contains("outside containers"), "{e}");
    assert_eq!(f.driver.as_deref(), Some(NVIDIA));
}

#[test]
fn the_vm_config_follows_the_card() {
    let mut f = Fake::on_host();
    to_vm(&mut f, &card(), "900", false).unwrap();
    assert_eq!(
        f.hostpci,
        [("hostpci0".into(), "0000:01:00.0,pcie=1".into())]
    );
    to_host(&mut f, &card(), "900").unwrap();
    assert!(
        f.hostpci.is_empty(),
        "a card on the host is not in the VM's config"
    );
    assert_eq!(
        parse_hostpci(
            "cores: 24\nhostpci0: 0000:01:00.0,pcie=1\nhostpci1: 21:00.0\nhostpci2: mapping=x\n"
        ),
        [
            ("hostpci0".to_string(), "0000:01:00.0".to_string()),
            ("hostpci1".to_string(), "0000:21:00.0".to_string())
        ]
    );
}

/// Several cards, one shared VM (phase 1c).
mod sets {
    use super::*;
    use std::collections::BTreeMap;

    const A: &str = "0000:21:00.0";
    const B: &str = "0000:01:00.0";

    fn a() -> Card {
        Card::new("A", "GPU-a", "21:00.0")
    }
    fn b() -> Card {
        Card::new("B", "GPU-b", "01:00.0")
    }

    #[derive(Default)]
    struct Multi {
        drivers: BTreeMap<String, String>,
        hostpci: Vec<(String, String)>,
        vm: bool,
        /// cards (UUIDs) whose telemetry never arrives
        silent: Vec<String>,
        waited: Vec<String>,
        ran: Vec<String>,
        told: Vec<ToHostd>,
    }

    impl Multi {
        /// B in the running VM, A on the host.
        fn b_in_vm() -> Multi {
            Multi {
                drivers: [(A.into(), NVIDIA.into()), (B.into(), VFIO.into())].into(),
                hostpci: vec![("hostpci0".into(), format!("{B},pcie=1"))],
                vm: true,
                ..Default::default()
            }
        }
        fn in_cfg(&self, bdf: &str) -> bool {
            self.hostpci.iter().any(|(_, v)| v.starts_with(bdf))
        }
    }

    impl Sys for Multi {
        fn read(&self, path: &str) -> Option<String> {
            let bdf = path.strip_prefix("/proc/driver/nvidia/gpus/")?.get(..12)?;
            (self.drivers.get(bdf).map(String::as_str) == Some(NVIDIA))
                .then(|| "Device Minor: 1\n".to_string())
        }
        fn write(&mut self, path: &str, data: &str, _t: Duration) -> Result<(), String> {
            if path.ends_with("/unbind") {
                self.drivers.remove(data);
            } else if path.ends_with("/vfio-pci/bind") {
                self.drivers.insert(data.into(), VFIO.into());
            } else if path.ends_with("/nvidia/bind") {
                self.drivers.insert(data.into(), NVIDIA.into());
            }
            Ok(())
        }
        fn driver(&self, bdf: &str) -> Option<String> {
            self.drivers.get(bdf).cloned()
        }
        fn iommu_group(&self, bdf: &str) -> Option<String> {
            Some(bdf.into())
        }
        fn run(&mut self, argv: &[&str]) -> Result<String, String> {
            self.ran.push(argv.join(" "));
            match argv {
                ["qm", "status", _] => Ok(format!(
                    "status: {}\n",
                    if self.vm { "running" } else { "stopped" }
                )),
                ["qm", "config", _] => Ok(self
                    .hostpci
                    .iter()
                    .map(|(k, v)| format!("{k}: {v}\n"))
                    .collect()),
                ["qm", "set", _, "--delete", k] => {
                    assert!(!self.vm);
                    self.hostpci.retain(|(x, _)| x != k);
                    Ok(String::new())
                }
                ["qm", "set", _, k, v] => {
                    assert!(!self.vm);
                    self.hostpci
                        .push((k.trim_start_matches("--").into(), v.to_string()));
                    Ok(String::new())
                }
                ["qm", "start", ..] => {
                    for (_, v) in &self.hostpci {
                        let bdf = &v[..12];
                        assert_eq!(
                            self.drivers.get(bdf).map(String::as_str),
                            Some(VFIO),
                            "every card in the config is on vfio-pci at start"
                        );
                    }
                    self.vm = true;
                    Ok(String::new())
                }
                ["qm", "shutdown" | "stop", ..] => {
                    self.vm = false;
                    Ok(String::new())
                }
                ["nvidia-smi", "--query-gpu=uuid", ..] => Ok([(A, "GPU-a"), (B, "GPU-b")]
                    .iter()
                    .filter(|(bdf, _)| self.drivers.get(*bdf).map(String::as_str) == Some(NVIDIA))
                    .map(|(_, u)| format!("{u}\n"))
                    .collect()),
                _ => Ok(String::new()),
            }
        }
        fn holders(&self, _devs: &[String]) -> Vec<Holder> {
            Vec::new()
        }
        fn hostd(&mut self, msg: ToHostd) -> Result<FromHostd, String> {
            self.told.push(msg);
            Ok(FromHostd::Ack)
        }
        fn wait_telemetry(&mut self, uuid: &str, _t: Duration) -> Result<(), String> {
            self.waited.push(uuid.into());
            let bdf = if uuid == "GPU-a" { A } else { B };
            if self.vm && self.in_cfg(bdf) && !self.silent.iter().any(|s| s == uuid) {
                Ok(())
            } else {
                Err("no fresh sample".into())
            }
        }
        fn sleep(&mut self, _d: Duration) {}
        fn say(&mut self, _line: &str) {}
    }

    #[test]
    fn adding_a_card_restarts_the_vm_only_when_allowed() {
        let mut f = Multi::b_in_vm();
        let e = to_vm_set(&mut f, &[a()], &[a(), b()], "900", false, false).unwrap_err();
        assert!(
            e.contains("--restart-vm") && e.contains("A (on nvidia)"),
            "{e}"
        );
        assert!(f.vm && f.told.is_empty(), "nothing touched");

        to_vm_set(&mut f, &[a()], &[a(), b()], "900", false, true).unwrap();
        assert!(f.vm);
        assert_eq!(f.driver(A).as_deref(), Some(VFIO));
        assert!(f.in_cfg(A) && f.in_cfg(B));
        assert_eq!(f.hostpci[1].0, "hostpci1");
        assert!(f.waited.contains(&"GPU-a".into()) && f.waited.contains(&"GPU-b".into()));
        // again: nothing to do
        f.ran.clear();
        assert!(
            to_vm_set(&mut f, &[a(), b()], &[a(), b()], "900", false, false)
                .unwrap()
                .already
        );
        assert!(!f.ran.iter().any(|c| c.starts_with("qm start")));
    }

    #[test]
    fn one_card_home_restarts_the_vm_with_the_rest() {
        let mut f = Multi::b_in_vm();
        to_vm_set(&mut f, &[a()], &[a(), b()], "900", false, true).unwrap();
        f.waited.clear();
        to_host_set(&mut f, &[a()], &[a(), b()], "900").unwrap();
        assert_eq!(f.driver(A).as_deref(), Some(NVIDIA));
        assert!(!f.in_cfg(A) && f.in_cfg(B));
        assert!(f.vm, "B's VM runs again");
        assert_eq!(f.waited, ["GPU-b"]);
        // all home: the VM stays stopped
        to_host_set(&mut f, &[a(), b()], &[a(), b()], "900").unwrap();
        assert!(!f.vm && f.hostpci.is_empty());
        assert_eq!(f.driver(B).as_deref(), Some(NVIDIA));
        assert!(
            f.told
                .iter()
                .any(|m| matches!(m, ToHostd::CardBack { card } if card == "B"))
        );
    }

    #[test]
    fn a_vm_wide_fault_sends_every_card_home() {
        let mut f = Multi::b_in_vm();
        f.silent = vec!["GPU-b".into()];
        let e = to_vm_set(&mut f, &[a()], &[a(), b()], "900", false, true).unwrap_err();
        assert!(
            e.contains("never reported card B") && e.contains("every other card"),
            "{e}"
        );
        assert!(!f.vm);
        assert_eq!(f.driver(A).as_deref(), Some(NVIDIA));
        assert_eq!(f.driver(B).as_deref(), Some(NVIDIA));
        assert!(f.hostpci.is_empty(), "a later qm start cannot take them");
    }
}

// ── the VM itself: status, a stop and a start someone asked for ─────────────────────────────

#[test]
fn vm_status_names_the_cards_its_config_holds() {
    let mut f = Fake::in_vm();
    f.hostpci
        .push(("hostpci1".into(), "0000:44:00.0,pcie=1".into()));
    let s = vm_status(&mut f, "900", &[card()]).unwrap();
    assert!(s.running);
    assert_eq!(s.cards, vec!["B"]);
    assert_eq!(s.other, vec!["0000:44:00.0"]);
    let mut f = Fake::on_host();
    let s = vm_status(&mut f, "900", &[card()]).unwrap();
    assert!(!s.running && s.cards.is_empty());
}

#[test]
fn a_requested_stop_leaves_the_cards_in_the_vm() {
    let mut f = Fake::in_vm();
    let r = vm_stop(&mut f, "900").unwrap();
    assert!(!r.already && !f.vm);
    assert_eq!(f.driver.as_deref(), Some(VFIO), "the card is not moved");
    assert_eq!(f.hostpci.len(), 1, "nor taken out of the config");
    assert!(f.told.is_empty(), "no card.back, no stranding");
    assert!(vm_stop(&mut f, "900").unwrap().already);
}

/// A wedged guest ignores the shutdown: the stop still ends (qm stop).
#[test]
fn a_requested_stop_of_a_wedged_vm_is_forced() {
    let mut f = Fake::in_vm();
    f.shutdown_ignored = true;
    vm_stop(&mut f, "900").unwrap();
    assert!(!f.vm);
    assert!(f.ran.iter().any(|c| c == "qm stop 900"), "{:?}", f.ran);
}

#[test]
fn a_requested_start_waits_for_the_cards_and_moves_nothing_on_failure() {
    let mut f = Fake::in_vm();
    f.vm = false;
    let r = vm_start(&mut f, "900", &[card()]).unwrap();
    assert!(f.vm && !r.already);
    assert!(vm_start(&mut f, "900", &[card()]).unwrap().already);
    // no telemetry: an error, but the card stays in the VM (not a rollback)
    let mut f = Fake::in_vm();
    f.vm = false;
    f.tele_ok = false;
    let e = vm_start(&mut f, "900", &[card()]).unwrap_err();
    assert!(e.contains("telemetry is missing"), "{e}");
    assert!(f.vm, "left running for a person to look at");
    assert_eq!(f.driver.as_deref(), Some(VFIO));
    assert_eq!(f.hostpci.len(), 1);
    assert!(!f.stranded());
    // a card in the config but on the host driver: refused before anything starts
    let mut f = Fake::on_host();
    f.hostpci = vec![("hostpci0".into(), "0000:01:00.0,pcie=1".into())];
    let e = vm_start(&mut f, "900", &[card()]).unwrap_err();
    assert!(e.contains("not vfio-pci"), "{e}");
    assert!(!f.vm && !f.ran.iter().any(|c| c.starts_with("qm start")));
}
