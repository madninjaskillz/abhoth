//! Keep-in-RAM staging: the config, the plan, the commands and their allowlist export, the
//! eviction choice, and `ensure` against a fake host.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use super::*;
use crate::control::exec::{ExecError, ExecRequest, FakeExecutor, Op};
use crate::control::hostctl::{Allowlist, export, suggested_paths};
use crate::control::validate::tests::SAMPLE;
use crate::control::validate::{Level, validate};

const S1: &str = "Big-00001-of-00002.gguf";
const S2: &str = "Big-00002-of-00002.gguf";

/// The sample config plus a RAM stage area on `gpu` and a split GGUF model kept half in RAM.
fn staged_text() -> String {
    format!(
        "{SAMPLE}\n\
[servers.gpu.ram_stage]\n\
path = \"/srv/ram\"\n\
size_gib = 30\n\
min_free_gib = 8\n\
\n\
[models.big]\n\
title = \"Big split model\"\n\
vision = true\n\
[models.big.artifacts.ninfer]\n\
file = \"/srv/ram/big/{S1}\"\n\
vram_gib = 20.0\n\
options = {{ mmproj = \"mmproj-F16.gguf\" }}\n\
stage = {{ from = \"/srv/ai/models/big\", ram = [\"{S2}\"] }}\n\
\n\
[models.tiny]\n\
title = \"Tiny, all in RAM\"\n\
[models.tiny.artifacts.ninfer]\n\
file = \"/srv/ram/tiny/tiny.gguf\"\n\
stage = {{ from = \"/srv/ai/models/tiny\", ram = [\"*\"] }}\n"
    )
}

fn staged() -> ControlConfig {
    toml::from_str(&staged_text()).expect("staged sample parses")
}

// ── config ───────────────────────────────────────────────────────────────────────────────────

#[test]
fn the_new_fields_parse_round_trip_and_old_files_load_unchanged() {
    let c = staged();
    let rs = c.servers["gpu"].ram_stage.as_ref().unwrap();
    assert_eq!(rs.path, "/srv/ram");
    assert_eq!(rs.size_gib, 30);
    assert_eq!(rs.min_free_gib, 8);
    assert_eq!(rs.copy_streams, 4, "default streams");
    let st = c.models["big"].artifacts["ninfer"].stage.as_ref().unwrap();
    assert_eq!(st.from, "/srv/ai/models/big");
    assert_eq!(st.ram, vec![S2.to_string()]);
    // round trip
    let back: ControlConfig = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
    assert_eq!(back, c);
    // a file without them: no area, no stage, nothing written back
    let old: ControlConfig = toml::from_str(SAMPLE).unwrap();
    assert!(old.servers["gpu"].ram_stage.is_none());
    let text = toml::to_string(&old).unwrap();
    assert!(
        !text.contains("ram_stage") && !text.contains("stage ="),
        "{text}"
    );
    // a typo is an error (and an older router refuses the new keys the same way)
    let typo = staged_text().replace("ram = [", "rams = [");
    assert!(toml::from_str::<ControlConfig>(&typo).is_err());
    let typo = staged_text().replace("min_free_gib = 8", "min_free = 8");
    assert!(toml::from_str::<ControlConfig>(&typo).is_err());
}

#[test]
fn validation_wants_an_area_and_a_folder_inside_it() {
    let c = staged();
    let errs: Vec<_> = validate(&c)
        .into_iter()
        .filter(|i| i.level == Level::Error)
        .collect();
    assert!(errs.is_empty(), "{errs:?}");
    // the sample engine mounts no `from` at its own path: a warning naming the mount
    assert!(
        validate(&c)
            .iter()
            .any(|i| i.path == "models.big.artifacts.ninfer.stage.from"
                && i.message
                    .contains("-v /srv/ai/models/big:/srv/ai/models/big:ro")),
        "{:?}",
        validate(&c)
    );
    // no area on the server
    let mut c2 = staged();
    c2.servers.get_mut("gpu").unwrap().ram_stage = None;
    assert!(validate(&c2).iter().any(|i| i.level == Level::Error
        && i.path == "models.big.artifacts.ninfer.stage"
        && i.message.contains("no ram_stage area")));
    // a file outside the area
    let mut c3 = staged();
    c3.models
        .get_mut("big")
        .unwrap()
        .artifacts
        .get_mut("ninfer")
        .unwrap()
        .file = format!("/srv/ai/models/big/{S1}");
    assert!(validate(&c3).iter().any(
        |i| i.level == Level::Error && i.message.contains("directly inside the RAM stage area")
    ));
    // the area itself
    let mut c4 = staged();
    c4.servers
        .get_mut("gpu")
        .unwrap()
        .ram_stage
        .as_mut()
        .unwrap()
        .path = "/ram disk".into();
    assert!(
        validate(&c4)
            .iter()
            .any(|i| i.level == Level::Error && i.path == "servers.gpu.ram_stage.path")
    );
}

// ── the plan ─────────────────────────────────────────────────────────────────────────────────

#[test]
fn split_ggufs_are_one_set() {
    assert_eq!(shard_set(S1), vec![S1.to_string(), S2.to_string()]);
    assert_eq!(shard_set(S2), vec![S1.to_string(), S2.to_string()]);
    assert_eq!(shard_set("one.gguf"), vec!["one.gguf".to_string()]);
    assert_eq!(
        shard_set("x-1-of-2.gguf"),
        vec!["x-1-of-2.gguf".to_string()]
    );
    assert_eq!(
        shard_set("model.safetensors"),
        vec!["model.safetensors".to_string()]
    );
}

#[test]
fn the_plan_copies_what_ram_names_and_links_the_rest() {
    let c = staged();
    let p = plan(&c, "gpu", "big", "ninfer").unwrap().unwrap();
    assert_eq!(p.dir, "/srv/ram/big");
    assert_eq!(p.from, "/srv/ai/models/big");
    assert_eq!(p.copies, vec![S2.to_string()]);
    assert_eq!(p.links, vec![S1.to_string(), "mmproj-F16.gguf".to_string()]);
    assert_eq!(p.path_of(S2), format!("/srv/ram/big/{S2}"));
    assert_eq!(p.source_of(S2), format!("/srv/ai/models/big/{S2}"));
    // `*`: the whole set in RAM, nothing linked
    let t = plan(&c, "gpu", "tiny", "ninfer").unwrap().unwrap();
    assert_eq!(t.copies, vec!["tiny.gguf".to_string()]);
    assert!(t.links.is_empty());
    // a model that stages nothing
    assert!(plan(&c, "gpu", "dense", "ninfer").unwrap().is_none());
    // what runs decides what is in use
    let used = paths_in_use(
        &c,
        "gpu",
        [("ninfer", "big"), ("ninfer", "dense"), ("off", "")],
    );
    assert_eq!(used, BTreeSet::from([format!("/srv/ram/big/{S2}")]));
    assert_eq!(plans_for(&c, "gpu").len(), 2);
}

#[test]
fn a_start_checks_the_disk_copy_not_the_ram_one() {
    // the rendered model file is the RAM path (the engine loads it from there)
    let c = staged();
    let spec = crate::control::schema::CardSpec {
        engine: "ninfer".into(),
        profile: "2lane".into(),
        model: "big".into(),
        devices: vec![],
    };
    let r = crate::control::resolve::resolve(&c, "A", &spec).unwrap();
    assert_eq!(
        r.model_file.as_deref(),
        Some(format!("/srv/ram/big/{S1}").as_str())
    );
}

// ── the commands ─────────────────────────────────────────────────────────────────────────────

#[test]
fn commands_carry_fixed_paths_and_run_as_root_where_they_write() {
    let c = staged();
    let p = plan(&c, "gpu", "big", "ninfer").unwrap().unwrap();
    let cp = copy_cmd(&p, S2);
    assert!(cp.root);
    assert!(cp.id.starts_with(&format!("stage-copy:big:ninfer:{S2}:")));
    assert!(
        cp.timeout <= Duration::from_secs(crate::control::hostctl::DEFAULT_MAX_TIMEOUT_SECONDS)
    );
    let t = cp.text();
    assert!(t.contains(&format!("SRC='/srv/ai/models/big/{S2}'")), "{t}");
    assert!(t.contains("D='/srv/ram/big'") && t.contains("J=4"));
    assert!(t.contains("SHA256SUMS") && t.contains("mv -f \"$F.part\" \"$F\""));
    let ln = link_cmd(&p);
    assert!(
        ln.text()
            .contains(&format!("for n in '{S1}' 'mmproj-F16.gguf'"))
    );
    assert!(!ln.text().contains("for n in ;") && !ln.text().contains("''"));
    let m = mount_cmd("gpu", c.servers["gpu"].ram_stage.as_ref().unwrap());
    assert!(m.root && m.text().contains("P='/srv/ram'; S=30;"));
    let st = status_cmd(&c, "gpu", c.servers["gpu"].ram_stage.as_ref().unwrap());
    assert!(!st.root, "reading the area needs no root");
    assert!(st.text().contains(&format!(
        "'/srv/ai/models/big/{S2}' '/srv/ai/models/tiny/tiny.gguf'"
    )));
    assert!(
        evict_cmd(&p, S2)
            .text()
            .starts_with("D='/srv/ram/big'; N='")
    );
    assert_eq!(sq("it's"), "'it'\\''s'");
    // every command, once
    let all = commands_for(&c, "gpu");
    let ids: Vec<&str> = all
        .iter()
        .map(|c| c.id.split(':').next().unwrap())
        .collect();
    for want in [
        "stage-mount",
        "stage-status",
        "stage-link",
        "stage-copy",
        "stage-adopt",
        "stage-fallback",
        "stage-evict",
    ] {
        assert!(ids.contains(&want), "{want} in {ids:?}");
    }
    // a server without an area has none
    let plain_cfg: ControlConfig = toml::from_str(SAMPLE).unwrap();
    assert!(commands_for(&plain_cfg, "gpu").is_empty());
}

#[test]
fn the_allowlist_export_pins_the_stage_commands_and_reads_the_area() {
    let c = staged();
    let paths = suggested_paths(&c, "gpu");
    assert!(
        paths.read.contains(&"/srv/ram".to_string()),
        "{:?}",
        paths.read
    );
    assert!(
        paths.read.contains(&"/srv/ai/models/big".to_string()),
        "{:?}",
        paths.read
    );
    let al = Allowlist::parse(&export(&c, "gpu", paths).unwrap()).unwrap();
    let p = plan(&c, "gpu", "big", "ninfer").unwrap().unwrap();
    let cp = copy_cmd(&p, S2);
    let entry = al
        .commands
        .iter()
        .find(|e| e.id == cp.id)
        .expect("copy exported");
    assert!(entry.root && entry.text == cp.text());
    // the host runs exactly that text, as root
    assert!(al.check(&cp.request("gpu")).is_ok());
    // and refuses any other path
    let mut evil = cp.request("gpu");
    if let Op::Command { text, .. } = &mut evil.op {
        *text = text.replace("/srv/ram/big", "/etc");
    }
    assert!(al.check(&evil).is_err());
    // the read-only status runs without root
    let st = status_cmd(&c, "gpu", c.servers["gpu"].ram_stage.as_ref().unwrap());
    assert!(al.commands.iter().any(|e| e.id == st.id && !e.root));
    // file-exists on the RAM copy and on the disk copy passes the path rules
    for path in [
        format!("/srv/ram/big/{S1}"),
        format!("/srv/ai/models/big/{S1}"),
    ] {
        let req = crate::control::exec::ExecRequest::builtin(
            "gpu",
            "file-exists",
            serde_json::json!({"path": path}),
            Duration::from_secs(5),
        );
        assert!(al.check(&req).is_ok(), "{path}");
    }
}

// ── the host's answer ────────────────────────────────────────────────────────────────────────

const STATUS_OUT: &str = "mem 50000000000 400000000000\n\
mount tmpfs 32212254720 22000000000\n\
f\tf\t21800000000\t42578125\t1733400000.5\tbig/Big-00002-of-00002.gguf\t\n\
f\tl\t40\t0\t1733400000.0\tbig/Big-00001-of-00002.gguf\t/srv/ai/models/big/Big-00001-of-00002.gguf\n\
f\tf\t100\t8\t1733400000.0\ttiny/tiny.gguf.part\t\n\
m\tbig/.Big-00002-of-00002.gguf.abhoth\tabc123 21800000000 verified\n\
s\t21800000000\t/srv/ai/models/big/Big-00002-of-00002.gguf\n\
s\t-\t/srv/ai/models/tiny/tiny.gguf\n";

#[test]
fn the_status_reads_back() {
    let st = parse_status(STATUS_OUT);
    assert_eq!(st.mem_available, 50_000_000_000);
    assert_eq!(st.mounted.as_deref(), Some("tmpfs"));
    assert_eq!(st.size, 32_212_254_720);
    assert_eq!(st.area_free(30 * GIB), 30 * GIB - 22_000_000_000);
    assert_eq!(file_state(&st, &format!("big/{S2}")), FileState::InRam);
    assert_eq!(file_state(&st, &format!("big/{S1}")), FileState::OnDisk);
    assert_eq!(file_state(&st, "tiny/tiny.gguf"), FileState::Copying);
    assert_eq!(file_state(&st, "nope/x.gguf"), FileState::Missing);
    assert_eq!(st.entries["tiny/tiny.gguf.part"].held, 8 * 512);
    assert!(st.markers[&format!("big/{S2}")].verified);
    assert_eq!(
        st.sources[&format!("/srv/ai/models/big/{S2}")],
        Some(21_800_000_000)
    );
    assert_eq!(st.sources["/srv/ai/models/tiny/tiny.gguf"], None);
    // a file in RAM whose marker is missing or says another size is not trusted yet
    let st2 = parse_status(&STATUS_OUT.replace(" 21800000000 verified", " 5 verified"));
    assert_eq!(file_state(&st2, &format!("big/{S2}")), FileState::Unchecked);
    assert_eq!(parse_status("mem 1 2\nnomount\n").mounted, None);
}

// ── eviction ─────────────────────────────────────────────────────────────────────────────────

fn cand(path: &str, gib: u64, last: i64, in_use: bool) -> Candidate {
    Candidate {
        path: path.into(),
        size: gib * GIB,
        last_used: last,
        in_use,
    }
}

#[test]
fn eviction_takes_the_least_recently_used_idle_copies_only_as_needed() {
    let c = vec![
        cand("/r/new", 10, 300, false),
        cand("/r/old", 10, 100, false),
        cand("/r/mid", 10, 200, false),
        cand("/r/run", 10, 50, true),
    ];
    // fits already
    assert_eq!(
        choose_evictions(&c, 30 * GIB, 100 * GIB, 8 * GIB, 20 * GIB),
        Some(vec![])
    );
    // the area is short by 5 GiB: the oldest idle one goes (never the running one)
    assert_eq!(
        choose_evictions(&c, 15 * GIB, 100 * GIB, 8 * GIB, 20 * GIB),
        Some(vec!["/r/old".to_string()])
    );
    // short by 15: the two oldest
    assert_eq!(
        choose_evictions(&c, 5 * GIB, 100 * GIB, 8 * GIB, 20 * GIB),
        Some(vec!["/r/old".to_string(), "/r/mid".to_string()])
    );
    // RAM would fall under the floor: room in the area is not enough
    assert_eq!(
        choose_evictions(&c, 100 * GIB, 25 * GIB, 8 * GIB, 20 * GIB),
        Some(vec!["/r/old".to_string()])
    );
    // even every idle copy is not enough (the running one stays)
    assert_eq!(choose_evictions(&c, 0, 100 * GIB, 8 * GIB, 35 * GIB), None);
    // pressure without a copy: back over the floor
    assert_eq!(
        choose_evictions(&c, u64::MAX, 2 * GIB, 8 * GIB, 0),
        Some(vec!["/r/old".to_string()])
    );
    // ties: by path, so the choice is stable
    let tie = vec![cand("/r/b", 10, 1, false), cand("/r/a", 10, 1, false)];
    assert_eq!(
        choose_evictions(&tie, 0, 100 * GIB, 0, 5 * GIB),
        Some(vec!["/r/a".to_string()])
    );
}

// ── ensure, against a fake host ──────────────────────────────────────────────────────────────

/// A host with a tmpfs (maybe), the source files, and what the copy command answers.
#[derive(Default)]
struct Host {
    mounted: bool,
    /// rel path -> (size, marker)
    files: BTreeMap<String, (u64, Option<String>)>,
    links: BTreeSet<String>,
    copy_fails: bool,
    ran: Vec<String>,
}

fn fake(h: Arc<Mutex<Host>>) -> FakeExecutor {
    let f = FakeExecutor::new();
    f.with_handler(move |r: &ExecRequest| {
        let Op::Command { id, .. } = &r.op else {
            return None;
        };
        let mut h = h.lock().unwrap();
        let kind = id.split(':').next().unwrap_or("").to_string();
        h.ran.push(id.rsplit_once(':').map(|x| x.0.to_string()).unwrap_or_default());
        let out = match kind.as_str() {
            "stage-status" => {
                let mut s = String::from("mem 100000000000 400000000000\n");
                if h.mounted {
                    let used: u64 = h.files.values().map(|f| f.0).sum();
                    s += &format!("mount tmpfs {} {used}\n", 30 * GIB);
                    for (p, (size, mk)) in &h.files {
                        s += &format!("f\tf\t{size}\t{}\t1.0\t{p}\t\n", size / 512);
                        if let Some(m) = mk {
                            let (d, n) = p.rsplit_once('/').unwrap();
                            s += &format!("m\t{d}/.{n}.abhoth\t{m}\n");
                        }
                    }
                    for l in &h.links {
                        s += &format!("f\tl\t10\t0\t1.0\t{l}\t/x\n");
                    }
                } else {
                    s += "nomount\n";
                }
                s += &format!("s\t2000000000\t/srv/ai/models/big/{S2}\ns\t1000\t/srv/ai/models/tiny/tiny.gguf\n");
                Ok(ExecOutput::ok_with(&s))
            }
            "stage-mount" => {
                h.mounted = true;
                Ok(ExecOutput::ok_with("mounted a 30g tmpfs at /srv/ram"))
            }
            "stage-copy" => {
                if h.copy_fails {
                    Ok(ExecOutput::fail(4, "SHA-256 mismatch: the copy is x, SHA256SUMS says y"))
                } else {
                    let rel = format!("big/{S2}");
                    let prev = h.files.get(&rel).cloned();
                    match prev {
                        Some((_, Some(m))) => Ok(ExecOutput::ok_with(&format!("present {m}"))),
                        Some((size, None)) => {
                            h.files.insert(rel, (size, Some(format!("abc {size} verified"))));
                            Ok(ExecOutput::ok_with(&format!("adopted abc {size} verified")))
                        }
                        None => {
                            h.files.insert(rel, (2_000_000_000, Some("abc 2000000000 verified".into())));
                            Ok(ExecOutput::ok_with("copied abc 2000000000 verified 20 4"))
                        }
                    }
                }
            }
            "stage-link" => {
                h.links.insert(format!("big/{S1}"));
                Ok(ExecOutput::ok_with("linked"))
            }
            "stage-fallback" => {
                h.links.insert(format!("big/{S2}"));
                Ok(ExecOutput::ok_with("linked"))
            }
            "stage-adopt" => {
                let rel = format!("big/{S2}");
                let size = h.files.get(&rel).map(|f| f.0).unwrap_or(0);
                h.files.insert(rel, (size, Some(format!("abc {size} verified"))));
                Ok(ExecOutput::ok_with(&format!("adopted abc {size} verified")))
            }
            "stage-evict" => {
                h.files.remove("tiny/tiny.gguf");
                Ok(ExecOutput::ok_with("evicted"))
            }
            _ => return None,
        };
        Some(out)
    });
    f
}

async fn run_ensure(h: &Arc<Mutex<Host>>, keep: &BTreeSet<String>, book: &Book) -> Vec<String> {
    let c = staged();
    let p = plan(&c, "gpu", "big", "ninfer").unwrap().unwrap();
    let ex = fake(h.clone());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    ensure(&ex, &c, "gpu", &p, keep, book, true, &move |m| {
        s2.lock().unwrap().push(m)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn a_first_start_mounts_copies_checks_and_links_before_anything_else() {
    let h = Arc::new(Mutex::new(Host::default()));
    let book = Book::default();
    let msgs = run_ensure(&h, &BTreeSet::new(), &book).await;
    let ran = h.lock().unwrap().ran.clone();
    assert_eq!(
        ran,
        vec![
            "stage-status:gpu".to_string(),
            "stage-mount:gpu".into(),
            "stage-status:gpu".into(),
            format!("stage-copy:big:ninfer:{S2}"),
            "stage-link:big:ninfer".into(),
        ]
    );
    assert!(
        msgs.iter().any(|m| m.contains("mounted a 30g tmpfs")),
        "{msgs:?}"
    );
    assert!(
        msgs.iter().any(
            |m| m.contains(&format!("copied {S2} to /srv/ram/big (2.0 GB in 20s"))
                && m.contains("SHA-256 matches SHA256SUMS in 4s")
        ),
        "{msgs:?}"
    );
    let b = book.get(&format!("/srv/ram/big/{S2}")).unwrap();
    assert_eq!((b.model.as_str(), b.copy_seconds), ("big", Some(20)));
    assert!(b.last_used > 0);
    // the second start finds it in RAM: no copy, just the links
    h.lock().unwrap().ran.clear();
    let msgs = run_ensure(&h, &BTreeSet::new(), &book).await;
    assert_eq!(
        h.lock().unwrap().ran,
        vec![
            "stage-status:gpu".to_string(),
            "stage-link:big:ninfer".into()
        ]
    );
    assert!(msgs.is_empty(), "{msgs:?}");
}

#[tokio::test]
async fn a_copy_made_by_hand_is_checked_and_adopted() {
    let h = Arc::new(Mutex::new(Host {
        mounted: true,
        files: BTreeMap::from([(format!("big/{S2}"), (2_000_000_000, None))]),
        ..Default::default()
    }));
    let msgs = run_ensure(&h, &BTreeSet::new(), &Book::default()).await;
    assert!(
        msgs.iter()
            .any(|m| m.contains("adopted the copy already in RAM")),
        "{msgs:?}"
    );
    let ran = h.lock().unwrap().ran.clone();
    assert!(
        !ran.contains(&"stage-mount:gpu".to_string()),
        "already a tmpfs of the size"
    );
}

#[tokio::test]
async fn a_failed_copy_leaves_the_engine_reading_from_disk() {
    let h = Arc::new(Mutex::new(Host {
        copy_fails: true,
        ..Default::default()
    }));
    let msgs = run_ensure(&h, &BTreeSet::new(), &Book::default()).await;
    assert!(
        msgs.iter()
            .any(|m| m.contains("could not copy") && m.contains("SHA-256 mismatch")),
        "{msgs:?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("reads") && m.contains("from disk")),
        "{msgs:?}"
    );
    let ran = h.lock().unwrap().ran.clone();
    assert!(ran.contains(&format!("stage-fallback:big:ninfer:{S2}")));
    assert_eq!(ran.last().unwrap(), "stage-link:big:ninfer");
}

#[tokio::test]
async fn room_is_made_by_evicting_idle_copies_but_never_one_in_use() {
    // 30 GiB area, tiny holds 29.5 GiB: big's 2 GB copy needs tiny gone
    let full = 30 * GIB - GIB / 2;
    let mk = || {
        Arc::new(Mutex::new(Host {
            mounted: true,
            files: BTreeMap::from([(
                "tiny/tiny.gguf".to_string(),
                (full, Some(format!("t {full} verified"))),
            )]),
            ..Default::default()
        }))
    };
    let h = mk();
    let msgs = run_ensure(&h, &BTreeSet::new(), &Book::default()).await;
    assert!(
        msgs.iter()
            .any(|m| m.contains("evicted /srv/ram/tiny/tiny.gguf")),
        "{msgs:?}"
    );
    assert!(msgs.iter().any(|m| m.contains("copied")), "{msgs:?}");
    // the same, with tiny running: no eviction, big reads from disk
    let h = mk();
    let keep = BTreeSet::from(["/srv/ram/tiny/tiny.gguf".to_string()]);
    let msgs = run_ensure(&h, &keep, &Book::default()).await;
    assert!(!msgs.iter().any(|m| m.contains("evicted")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.contains("no room for")), "{msgs:?}");
    assert!(
        h.lock()
            .unwrap()
            .ran
            .contains(&format!("stage-fallback:big:ninfer:{S2}"))
    );
    // the admin's evict refuses a copy in use
    let c = staged();
    let ex = fake(mk());
    let e = evict(
        &ex,
        &c,
        "gpu",
        "/srv/ram/tiny/tiny.gguf",
        &keep,
        &Book::default(),
    )
    .await;
    assert!(e.unwrap_err().contains("in use"));
    let e = evict(
        &ex,
        &c,
        "gpu",
        "/etc/passwd",
        &BTreeSet::new(),
        &Book::default(),
    )
    .await;
    assert!(e.unwrap_err().contains("not a file any model stages"));
}

#[tokio::test]
async fn an_unreachable_host_is_an_error_not_a_silent_start() {
    let c = staged();
    let p = plan(&c, "gpu", "big", "ninfer").unwrap().unwrap();
    let ex = FakeExecutor::new();
    ex.on(
        "stage-status",
        vec![Err(ExecError::Io("ssh: connection reset".into()))],
    );
    let r = ensure(
        &ex,
        &c,
        "gpu",
        &p,
        &BTreeSet::new(),
        &Book::default(),
        true,
        &|_| {},
    )
    .await;
    assert!(r.unwrap_err().contains("connection reset"));
}

#[test]
fn the_book_keeps_last_use_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("ram-stage.json");
    let b = Book::open(Some(f.clone()));
    b.update("/srv/ram/big/x", |e| {
        e.model = "big".into();
        e.last_used = 42;
    });
    let again = Book::open(Some(f));
    assert_eq!(again.get("/srv/ram/big/x").unwrap().last_used, 42);
    again.remove("/srv/ram/big/x");
    assert!(again.all().is_empty());
}

#[tokio::test]
async fn the_tick_adopts_a_hand_made_copy_in_place_even_while_it_runs() {
    let h = Arc::new(Mutex::new(Host {
        mounted: true,
        files: BTreeMap::from([(format!("big/{S2}"), (2_000_000_000, None))]),
        ..Default::default()
    }));
    let c = staged();
    let ex = fake(h.clone());
    let book = Book::default();
    let keep = BTreeSet::from([format!("/srv/ram/big/{S2}")]);
    let done = tick(&ex, &c, "gpu", &keep, &book).await.unwrap();
    assert_eq!(done.len(), 1, "{done:?}");
    assert!(done[0].contains("adopted abc 2000000000 verified"));
    let ran = h.lock().unwrap().ran.clone();
    assert_eq!(
        ran,
        vec![
            "stage-status:gpu".to_string(),
            format!("stage-adopt:big:ninfer:{S2}")
        ]
    );
    assert!(book.get(&format!("/srv/ram/big/{S2}")).unwrap().last_used > 0);
    // checked now: the next tick does nothing (RAM is over the floor)
    h.lock().unwrap().ran.clear();
    assert!(tick(&ex, &c, "gpu", &keep, &book).await.unwrap().is_empty());
    assert_eq!(h.lock().unwrap().ran, vec!["stage-status:gpu".to_string()]);
    // the adopt command never deletes (the copy may be mapped by a running engine)
    let p = plan(&c, "gpu", "big", "ninfer").unwrap().unwrap();
    let t = adopt_cmd(&p, S2);
    assert!(t.root && !t.text().contains("rm "), "{}", t.text());
}
