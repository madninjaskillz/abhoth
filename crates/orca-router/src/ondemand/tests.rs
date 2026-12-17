//! The Decide cases of test_ondemand.py (2026-11-24/25), ported.

use super::*;

const NOW: f64 = 1_800_000_000.0;
const INKLING: &str = "inkling2-mini";
const TARGET: &str = "dense-pi-abl-v3fork";

fn cfg() -> OnDemandConfig {
    OnDemandConfig {
        enabled: true,
        ..OnDemandConfig::default()
    }
}

fn models() -> IndexMap<String, OnDemandModel> {
    let mut m = IndexMap::new();
    m.insert(
        "inkling-2-mini".into(),
        OnDemandModel {
            model: INKLING.into(),
            engine: "ninfer".into(),
            engine_profile: "ninfer-merged-inkling-4lane".into(),
            served_id: String::new(),
            per_card: Default::default(),
        },
    );
    m.insert(
        TARGET.into(),
        OnDemandModel {
            model: TARGET.into(),
            engine: "ninfer".into(),
            engine_profile: "ninfer-merged-4lane".into(),
            served_id: String::new(),
            per_card: Default::default(),
        },
    );
    m
}

fn guards() -> Guards {
    Guards {
        at: NOW - 2.0,
        ..Guards::default()
    }
}

/// cards(a, b) with overrides: (card, field, value).
fn cards(a: &str, b: &str, kw: &[(&str, &str, Option<f64>)]) -> BTreeMap<String, CardIn> {
    let base = |m: &str| CardIn {
        model: Some(m.into()),
        offline: false,
        busy: Some(false),
        last_busy: Some(NOW - 600.0),
        last_change: Some(NOW - 3600.0),
        excluded: false,
    };
    let mut out = BTreeMap::from([("A".to_string(), base(a)), ("B".to_string(), base(b))]);
    for (c, f, v) in kw {
        let e = out.get_mut(*c).unwrap();
        match *f {
            "busy" => e.busy = v.map(|x| x != 0.0),
            "lastBusy" => e.last_busy = *v,
            "lastChange" => e.last_change = *v,
            "offline" => e.offline = v.is_some(),
            _ => panic!("{f}"),
        }
    }
    out
}

struct Call {
    cards: BTreeMap<String, CardIn>,
    guards: Option<Guards>,
    quiet: Option<u64>,
    hold: bool,
    job: Option<Job>,
    leases: Option<Vec<(String, String)>>,
    pending: Option<Pending>,
    cfg: OnDemandConfig,
}

impl Default for Call {
    fn default() -> Self {
        Self {
            cards: cards(INKLING, INKLING, &[]),
            guards: Some(guards()),
            quiet: None,
            hold: false,
            job: None,
            leases: Some(vec![]),
            pending: None,
            cfg: cfg(),
        }
    }
}

fn run(target: &str, c: Call) -> Decision {
    decide(
        target,
        NOW,
        &c.cfg,
        &models(),
        &c.cards,
        c.guards.as_ref(),
        c.quiet,
        c.hold,
        c.job.as_ref(),
        c.leases.as_deref(),
        c.pending.as_ref(),
    )
}

fn card_of(d: &Decision) -> &str {
    match d {
        Decision::Switch { card, .. } => card,
        other => panic!("not a switch: {other:?}"),
    }
}

fn with(kw: &[(&str, &str, Option<f64>)]) -> Call {
    Call {
        cards: cards(INKLING, INKLING, kw),
        ..Call::default()
    }
}

#[test]
fn generic_aliases_are_unknown() {
    for alias in ["qwen3.8-27b", "jarvis-brain", "qwen3.8-flash-next-a"] {
        assert_eq!(run(alias, Call::default()).action(), "unknown");
    }
}

#[test]
fn live_passthrough() {
    assert_eq!(
        run("inkling-2-mini", Call::default()),
        Decision::Live {
            cards: vec!["A".into(), "B".into()]
        }
    );
    let d = run(
        TARGET,
        Call {
            cards: cards(INKLING, TARGET, &[]),
            ..Call::default()
        },
    );
    assert_eq!(
        d,
        Decision::Live {
            cards: vec!["B".into()]
        }
    );
}

#[test]
fn off() {
    let d = run(
        TARGET,
        Call {
            cfg: OnDemandConfig {
                enabled: false,
                ..cfg()
            },
            ..Call::default()
        },
    );
    assert_eq!(d.action(), "block");
}

#[test]
fn pick_idle_longest() {
    let c = |a: Option<f64>, b: Option<f64>| with(&[("A", "lastBusy", a), ("B", "lastBusy", b)]);
    assert_eq!(
        card_of(&run(TARGET, c(Some(NOW - 100.0), Some(NOW - 50.0)))),
        "A"
    );
    assert_eq!(
        card_of(&run(TARGET, c(Some(NOW - 50.0), Some(NOW - 100.0)))),
        "B"
    );
    assert_eq!(card_of(&run(TARGET, c(None, Some(NOW - 900.0)))), "A"); // never busy
    assert_eq!(card_of(&run(TARGET, c(None, None))), "B"); // tie: B
}

#[test]
fn busy_card_skipped() {
    let d = run(
        TARGET,
        with(&[
            ("A", "lastBusy", Some(NOW - 900.0)),
            ("A", "busy", Some(1.0)),
            ("B", "lastBusy", Some(NOW - 100.0)),
        ]),
    );
    assert_eq!(card_of(&d), "B");
    // B busy 3 s ago: within the grace
    let d = run(
        TARGET,
        with(&[
            ("A", "lastBusy", Some(NOW - 900.0)),
            ("B", "lastBusy", Some(NOW - 3.0)),
        ]),
    );
    assert_eq!(card_of(&d), "A");
}

#[test]
fn both_busy_queues() {
    let d = run(
        TARGET,
        with(&[("A", "busy", Some(1.0)), ("B", "busy", Some(1.0))]),
    );
    assert_eq!(d.action(), "wait");
    assert!(d.reason().contains("busy"));
    let d = run(
        TARGET,
        with(&[("A", "busy", None), ("B", "busy", Some(1.0))]),
    );
    assert_eq!(d.action(), "wait");
}

#[test]
fn min_stay() {
    let d = run(
        TARGET,
        with(&[
            ("A", "lastChange", Some(NOW - 60.0)),
            ("B", "lastChange", Some(NOW - 120.0)),
        ]),
    );
    assert_eq!(d.action(), "wait");
    assert!(d.reason().contains("minimum stay"));
    let d = run(
        TARGET,
        with(&[
            ("A", "lastChange", Some(NOW - 60.0)),
            ("A", "lastBusy", None),
            ("B", "lastChange", Some(NOW - 301.0)),
        ]),
    );
    assert_eq!(card_of(&d), "B");
}

#[test]
fn pending_shares_one_switch() {
    let p = Pending {
        job: "j1".into(),
        card: "B".into(),
        started: NOW,
        estimate: None,
        layout: "x".into(),
    };
    let d = run(
        TARGET,
        Call {
            pending: Some(p),
            ..Call::default()
        },
    );
    assert_eq!(
        d,
        Decision::Wait {
            reason: format!("switching card B to {TARGET}"),
            switching: true,
            card: Some("B".into())
        }
    );
}

#[test]
fn other_job_waits() {
    let d = run(
        TARGET,
        Call {
            job: Some(Job {
                state: "running".into(),
                layout: "x".into(),
            }),
            ..Call::default()
        },
    );
    assert_eq!(d.action(), "wait");
}

#[test]
fn leases_wait() {
    let d = run(
        TARGET,
        Call {
            leases: Some(vec![("A1".into(), "orca".into())]),
            ..with(&[
                ("A", "lastBusy", None),
                ("B", "lastBusy", Some(NOW - 100.0)),
            ])
        },
    );
    assert_eq!(card_of(&d), "B"); // a lease on A: B can still switch
    let d = run(
        TARGET,
        Call {
            leases: Some(vec![
                ("A1".into(), "orca".into()),
                ("B2".into(), "orca".into()),
            ]),
            ..Call::default()
        },
    );
    assert_eq!(d.action(), "wait");
    assert!(d.reason().contains("leases"));
    let d = run(
        TARGET,
        Call {
            leases: None,
            ..Call::default()
        },
    );
    assert_eq!(d.action(), "wait");
}

#[test]
fn blocked_windows() {
    let g = |f: fn(&mut Guards)| {
        let mut x = guards();
        f(&mut x);
        Call {
            guards: Some(x),
            ..Call::default()
        }
    };
    let cases: Vec<(Call, &str)> = vec![
        (
            Call {
                quiet: Some(1200),
                ..Call::default()
            },
            "06:45",
        ),
        (g(|x| x.video = Some("ai-news".into())), "video"),
        (g(|x| x.bench = Some("item-3".into())), "bench"),
        (g(|x| x.music = true), "music"),
        (
            Call {
                hold: true,
                ..Call::default()
            },
            "hold",
        ),
        (with(&[("B", "offline", Some(1.0))]), "offline"),
    ];
    for (c, word) in cases {
        match run(TARGET, c) {
            Decision::Block { reason, retry } => {
                assert!(reason.contains(word), "{reason}");
                assert!(retry > 0);
            }
            other => panic!("{word}: {other:?}"),
        }
    }
    let d = run(
        TARGET,
        Call {
            quiet: Some(1200),
            ..Call::default()
        },
    );
    assert!(matches!(d, Decision::Block { retry: 1200, .. }));
}

#[test]
fn live_is_served_whatever_the_guards_say() {
    let d = run(
        "inkling-2-mini",
        Call {
            quiet: Some(1200),
            ..Call::default()
        },
    );
    assert_eq!(d.action(), "live");
}

#[test]
fn stale_guards_wait() {
    let d = run(
        TARGET,
        Call {
            guards: Some(Guards {
                at: NOW - 120.0,
                ..guards()
            }),
            ..Call::default()
        },
    );
    assert_eq!(d.action(), "wait");
    let d = run(
        TARGET,
        Call {
            guards: None,
            ..Call::default()
        },
    );
    assert_eq!(d.action(), "wait");
    // the control plane: no guards file (the switch checks the guard board itself)
    let mut cfg = cfg();
    cfg.control_gate = true;
    let d = run(
        TARGET,
        Call {
            guards: None,
            cfg,
            ..Call::default()
        },
    );
    assert_ne!(d.action(), "wait", "{d:?}");
}

fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(y, mo, d, h, mi, s).unwrap()
}

#[test]
fn quiet_window_in_uk_time() {
    let ep = |t: chrono::DateTime<Utc>| t.timestamp() as f64;
    // 2026-11-25 07:00 UK (GMT) = 07:00 UTC: 1800 s left (test_quiet_retry)
    assert_eq!(quiet(ep(utc(2026, 11, 25, 7, 0, 0))), Some(1800));
    // summer: 07:00 BST = 06:00 UTC
    assert_eq!(quiet(ep(utc(2026, 7, 1, 6, 0, 0))), Some(1800));
    // at least 60
    assert_eq!(quiet(ep(utc(2026, 11, 25, 7, 29, 30))), Some(60));
    assert_eq!(quiet(ep(utc(2026, 11, 25, 7, 30, 0))), None);
    assert_eq!(quiet(ep(utc(2026, 11, 25, 6, 44, 59))), None);
    // DST edges 2026: 29 March and 25 October at 01:00 UTC
    assert!(!is_bst(utc(2026, 3, 29, 0, 59, 0)));
    assert!(is_bst(utc(2026, 3, 29, 1, 0, 0)));
    assert!(is_bst(utc(2026, 10, 25, 0, 59, 0)));
    assert!(!is_bst(utc(2026, 10, 25, 1, 0, 0)));
}

#[test]
fn the_quiet_window_is_always_on_in_a_real_config() {
    let at_7 = utc(2026, 11, 25, 7, 0, 0).timestamp() as f64;
    let mut c = cfg();
    assert_eq!(c.quiet(at_7), Some(1800));
    // router.json cannot turn it off (only tests do, in code)
    let read: OnDemandConfig = serde_json::from_value(json!({"quietWindow": false})).unwrap();
    assert!(read.quiet_window);
    assert!(
        serde_json::to_value(&c)
            .unwrap()
            .get("quietWindow")
            .is_none()
    );
    c.quiet_window = false;
    assert_eq!(c.quiet(at_7), None);
}

#[test]
fn last_changes_from_live_json() {
    let live = json!({"lastSwitch": {"job": "j-ondemand", "at": "2026-11-24T10:00:00Z"}});
    let t = utc(2026, 11, 24, 10, 0, 0).timestamp() as f64;
    let cards = vec!["A".to_string(), "B".to_string()];
    let mine = HashMap::from([("j-ondemand".to_string(), "B".to_string())]);
    let got = last_changes(&live, &mine, &HashMap::new(), &cards);
    assert_eq!(got.get("B"), Some(&t));
    assert_eq!(got.get("A"), None);
    // any other switch: both cards
    let both = last_changes(&live, &HashMap::new(), &HashMap::new(), &cards);
    assert_eq!((both["A"], both["B"]), (t, t));
}

#[test]
fn excluded_cards_are_never_picked() {
    // A idles longest but is excluded (dense-pi's card): B is picked
    let mut c = with(&[("A", "lastBusy", Some(NOW - 900.0))]);
    c.cards.get_mut("A").unwrap().excluded = true;
    assert_eq!(card_of(&run(TARGET, c)), "B");
    // both excluded: never a switch
    let mut c = with(&[]);
    for v in c.cards.values_mut() {
        v.excluded = true;
    }
    let d = run(TARGET, c);
    assert_ne!(d.action(), "switch", "{d:?}");
}

#[test]
fn guard_data_is_fresh_for_45_seconds() {
    let at = |age: f64| Call {
        guards: Some(Guards {
            at: NOW - age,
            ..guards()
        }),
        ..Call::default()
    };
    assert_eq!(run(TARGET, at(45.0)).action(), "switch");
    assert_eq!(run(TARGET, at(46.0)).action(), "wait");
}

#[test]
fn gate_off_is_todays_behaviour() {
    use crate::guards::Caller;
    use crate::switch::gate::{ChatAdmission, RateLimiter};
    let anon = Caller {
        principal: None,
        grants: vec![],
    };
    // no-switch header, no key, and a limiter far past its limits
    let adm = ChatAdmission::for_test(TARGET, anon, true);
    let lim = RateLimiter::default();
    for i in 0..50 {
        lim.record(None, NOW - i as f64);
    }
    let mut od = cfg();
    assert!(!od.control_gate, "off by default");
    assert_eq!(crate::ondemand::gate(&od, &adm, &lim, NOW), Ok(None));
    od.control_gate = true;
    assert!(crate::ondemand::gate(&od, &adm, &lim, NOW).is_err());
}

// ── 0.16.85: strict names, load on demand ────────────────────────────────────────────────────

fn gated() -> OnDemandConfig {
    OnDemandConfig {
        control_gate: true,
        ..cfg()
    }
}

#[test]
fn with_the_control_plane_an_offline_card_is_skipped_not_a_blocker() {
    // B is offline (an admin took it offline, or it is being moved): A, idle, switches
    let c = Call {
        cfg: gated(),
        ..with(&[("B", "offline", Some(1.0))])
    };
    assert_eq!(card_of(&run(TARGET, c)), "A");
    // ...and never B, even when A is busy
    let c = Call {
        cfg: gated(),
        ..with(&[("B", "offline", Some(1.0)), ("A", "busy", Some(1.0))])
    };
    let d = run(TARGET, c);
    assert!(
        matches!(&d, Decision::Wait { switching: false, reason, .. }
            if reason.contains("card B is offline") && reason.contains("card A is busy")),
        "{d:?}"
    );
    // without the control plane (layoutctl) an offline card still stops every switch
    let d = run(TARGET, with(&[("B", "offline", Some(1.0))]));
    assert_eq!(d.action(), "block", "{d:?}");
}

#[test]
fn an_offline_card_that_runs_the_model_is_not_live() {
    let mut c = Call {
        cfg: gated(),
        cards: cards(INKLING, TARGET, &[("B", "offline", Some(1.0))]),
        ..Call::default()
    };
    assert_eq!(card_of(&run(TARGET, c)), "A");
    c = Call {
        cfg: gated(),
        cards: cards(INKLING, TARGET, &[]),
        ..Call::default()
    };
    assert_eq!(
        run(TARGET, c),
        Decision::Live {
            cards: vec!["B".into()]
        }
    );
}

#[test]
fn loading_turned_off_refuses_a_cold_model_and_serves_a_live_one() {
    let off = || OnDemandConfig {
        load_off: true,
        ..gated()
    };
    let d = run(
        TARGET,
        Call {
            cfg: off(),
            ..Call::default()
        },
    );
    assert!(
        matches!(&d, Decision::Block { reason, .. } if reason.contains("enabled = false")),
        "{d:?}"
    );
    let d = run(
        TARGET,
        Call {
            cfg: off(),
            cards: cards(TARGET, INKLING, &[]),
            ..Call::default()
        },
    );
    assert_eq!(d.action(), "live");
}

#[test]
fn a_running_move_or_switch_is_never_joined_by_another() {
    // what the hold hook reports (a card move, a VM start/stop) is a running job to decide()
    let d = run(
        TARGET,
        Call {
            cfg: gated(),
            job: Some(Job {
                state: "running".into(),
                layout: "card B is being moved".into(),
            }),
            ..Call::default()
        },
    );
    assert!(
        matches!(&d, Decision::Wait { switching: false, reason, .. }
            if reason.contains("card B is being moved")),
        "{d:?}"
    );
}

#[test]
fn two_models_asked_at_once_never_take_a_busy_card() {
    // A serves requests for X, B has just been switched to Y for the request that asked
    // (min stay, and its waiters make it busy): a request for a third model gets no card
    let c = Call {
        cfg: gated(),
        cards: cards(
            INKLING,
            "other-model",
            &[("A", "busy", Some(1.0)), ("B", "busy", Some(1.0))],
        ),
        ..Call::default()
    };
    let d = run(TARGET, c);
    assert!(
        matches!(
            &d,
            Decision::Wait {
                switching: false,
                card: None,
                ..
            }
        ),
        "{d:?}"
    );
}

// ── the chat's preview of a load (0.16.89) ─────────────────────────────────────────────────

#[test]
fn the_preview_names_the_card_a_load_would_take() {
    let q = "qwen4";
    // idle longest: A was busy 10 s ago, B 600 s ago
    let c = cards(q, q, &[("A", "lastBusy", Some(NOW - 10.0))]);
    assert_eq!(preview_card(TARGET, &cfg(), &models(), &c), Ok("B".into()));
    let c = cards(q, q, &[("B", "lastBusy", Some(NOW - 10.0))]);
    assert_eq!(preview_card(TARGET, &cfg(), &models(), &c), Ok("A".into()));
    // a tie goes to B (the fast card A stays)
    let c = cards(q, q, &[]);
    assert_eq!(preview_card(TARGET, &cfg(), &models(), &c), Ok("B".into()));
    // passing reasons don't count: a busy card or one switched a minute ago may still be the
    // one (the request then waits or is refused when it comes)
    let c = cards(
        q,
        q,
        &[
            ("B", "busy", Some(1.0)),
            ("B", "lastChange", Some(NOW - 60.0)),
        ],
    );
    assert_eq!(preview_card(TARGET, &cfg(), &models(), &c), Ok("B".into()));
    // the primary engine's card first (D152 placement)
    let mut m = models();
    let md = m.get_mut(TARGET).unwrap();
    for (card, rank) in [("A", 0), ("B", 1)] {
        md.per_card.insert(
            card.into(),
            crate::config::CardPick {
                engine: "ninfer".into(),
                engine_profile: "p".into(),
                rank,
            },
        );
    }
    assert_eq!(
        preview_card(TARGET, &cfg(), &m, &cards(q, q, &[])),
        Ok("A".into())
    );
}

#[test]
fn the_preview_says_why_a_model_cant_be_loaded() {
    let q = "qwen4";
    let c = cards(q, q, &[]);
    // loading turned off
    let off = OnDemandConfig {
        load_off: true,
        ..cfg()
    };
    assert!(
        preview_card(TARGET, &off, &models(), &c)
            .unwrap_err()
            .contains("turned off")
    );
    // not a model the router loads on request
    assert!(preview_card("nope", &cfg(), &models(), &c).is_err());
    // no engine that runs it fits a card
    let mut m = models();
    m.get_mut(TARGET).unwrap().engine.clear();
    assert!(
        preview_card(TARGET, &cfg(), &m, &c)
            .unwrap_err()
            .contains("No card can run it")
    );
    // every card that could run it is offline
    let both = cards(
        q,
        q,
        &[("A", "offline", Some(1.0)), ("B", "offline", Some(1.0))],
    );
    assert_eq!(
        preview_card(TARGET, &cfg(), &models(), &both),
        Err("Cards A, B are offline, and no other card can run it.".into())
    );
    // only A can run it, and A is offline
    let mut m = models();
    m.get_mut(TARGET).unwrap().per_card.insert(
        "A".into(),
        crate::config::CardPick {
            engine: "ninfer".into(),
            engine_profile: "p".into(),
            rank: 0,
        },
    );
    let a_off = cards(q, q, &[("A", "offline", Some(1.0))]);
    assert_eq!(
        preview_card(TARGET, &cfg(), &m, &a_off),
        Err("Card A is offline, and no other card can run it.".into())
    );
    // the cards that could run it are excluded from on-demand switches
    let mut ex = cards(q, q, &[]);
    for v in ex.values_mut() {
        v.excluded = true;
    }
    assert!(
        preview_card(TARGET, &cfg(), &models(), &ex)
            .unwrap_err()
            .contains("may be switched")
    );
}
