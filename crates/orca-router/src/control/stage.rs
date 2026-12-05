//! Keep-in-RAM staging (0.16.81, ROUTER-CONFIG.md 4.12).
//!
//! A model artifact with `stage = { from, ram }` loads its `file` from a folder in the server's
//! RAM stage area (`[servers.X.ram_stage]`, a tmpfs). Before its engine starts, the router:
//!
//! 1. mounts the tmpfs at the configured size (or resizes the one there);
//! 2. evicts least-recently-used staged files that no running engine needs, when the new copy
//!    would not fit under the area's cap or would leave less than `min_free_gib` of RAM;
//! 3. copies each file named in `ram` from `from` (several `dd` streams into `<name>.part`,
//!    SHA-256 checked against a `SHA256SUMS` beside the source when there is one, then renamed);
//!    a copy already there with the right size is adopted after its hash is checked;
//! 4. symlinks the other files of the set (the split GGUF's other shards, the mmproj) to `from`.
//!
//! Only then does the engine start. A copy that cannot be made (no room, a hash mismatch, a
//! failed read) leaves a symlink to the disk copy instead, so the engine still starts (slowly),
//! and the job says so.
//!
//! Every host step is a **command with fixed text** rendered from the config (mount, status,
//! copy, link, fall back, evict), so a strict host's allowlist pins each one, with its paths
//! confined to the stage area and the model's own folder (`hostctl export` lists them).
//! The router keeps when each file was last used (`ram-stage.json` in its state folder).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::driver::Cmd;
use super::exec::{Cancel, ExecOutput, Executor};
use super::schema::{ControlConfig, RamStage};

const GIB: u64 = 1 << 30;

/// How long one copy may run (a host's default request limit).
pub const COPY_TIMEOUT: Duration = Duration::from_secs(super::hostctl::DEFAULT_MAX_TIMEOUT_SECONDS);

/// How often a running copy's progress is read.
pub const PROGRESS_EVERY: Duration = Duration::from_secs(5);

// ── the plan (pure) ──────────────────────────────────────────────────────────────────────────

/// What staging one (model, engine) artifact on one server means.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StagePlan {
    pub server: String,
    pub model: String,
    pub engine: String,
    /// The tmpfs (`ram_stage.path`).
    pub area: String,
    pub size_gib: u64,
    pub min_free_gib: u64,
    pub streams: u32,
    /// The folder the engine loads from (the artifact file's folder, inside the area).
    pub dir: String,
    /// The folder on disk the files come from.
    pub from: String,
    /// File names copied into RAM.
    pub copies: Vec<String>,
    /// File names linked to `from` (must exist there).
    pub links: Vec<String>,
    /// File names linked when `from` has them (the engine's default mmproj).
    pub optional: Vec<String>,
}

impl StagePlan {
    /// Host path of a staged copy.
    pub fn path_of(&self, name: &str) -> String {
        format!("{}/{name}", self.dir)
    }
    pub fn source_of(&self, name: &str) -> String {
        format!("{}/{name}", self.from)
    }
}

fn parent(p: &str) -> Option<(&str, &str)> {
    p.rsplit_once('/')
}

/// `X-00001-of-00003.gguf` -> every shard name of the set; anything else -> just itself.
pub fn shard_set(name: &str) -> Vec<String> {
    let Some(stem) = name.strip_suffix(".gguf") else {
        return vec![name.to_string()];
    };
    let b = stem.as_bytes();
    // `<base>-NNNNN-of-NNNNN`
    if b.len() > 16 && &stem[stem.len() - 9..stem.len() - 5] == "-of-" {
        let total = &stem[stem.len() - 5..];
        let idx = &stem[stem.len() - 15..stem.len() - 9];
        if idx.starts_with('-')
            && idx[1..].bytes().all(|c| c.is_ascii_digit())
            && total.bytes().all(|c| c.is_ascii_digit())
            && let Ok(n) = total.parse::<u32>()
            && (1..=999).contains(&n)
        {
            let base = &stem[..stem.len() - 15];
            return (1..=n)
                .map(|i| format!("{base}-{i:05}-of-{total}.gguf"))
                .collect();
        }
    }
    vec![name.to_string()]
}

/// A path or name the stage commands may carry: no spaces, quotes or shell characters.
pub fn plain(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-+/@=,".contains(&c))
        && !s.split('/').any(|x| x == "..")
}

/// The stage plan of `model` run by `engine` on `server`. `Ok(None)`: nothing to stage.
/// `Err`: the artifact stages files but the server has no RAM stage area (or the paths are
/// not usable; validation says the same).
pub fn plan(
    c: &ControlConfig,
    server: &str,
    model: &str,
    engine: &str,
) -> Result<Option<StagePlan>, String> {
    let Some(m) = c.models.get(model) else {
        return Ok(None);
    };
    let Some(a) = super::caps::artifact_for(c, m, engine) else {
        return Ok(None);
    };
    let Some(st) = &a.stage else {
        return Ok(None);
    };
    let area = c
        .servers
        .get(server)
        .and_then(|s| s.ram_stage.as_ref())
        .ok_or_else(|| {
            format!("model {model} keeps files in RAM, but server {server} has no ram_stage area")
        })?;
    plan_of(
        server,
        model,
        engine,
        &a.file,
        st,
        area,
        a.options.get("mmproj"),
        c,
        m.vision,
    )
    .map(Some)
}

#[allow(clippy::too_many_arguments)]
fn plan_of(
    server: &str,
    model: &str,
    engine: &str,
    file: &str,
    st: &super::schema::Stage,
    area: &RamStage,
    mmproj: Option<&Value>,
    c: &ControlConfig,
    vision: bool,
) -> Result<StagePlan, String> {
    let area_path = area.path.trim_end_matches('/');
    let (dir, base) = parent(file)
        .filter(|_| file.starts_with('/'))
        .ok_or_else(|| format!("model {model}: a staged file must be an absolute path ({file})"))?;
    let inside = parent(dir).is_some_and(|(p, n)| p == area_path && !n.is_empty());
    if !inside {
        return Err(format!(
            "model {model}: {file} must sit in a folder directly inside the RAM stage area {area_path} (like {area_path}/{model}/{base})"
        ));
    }
    let from = st.from.trim_end_matches('/');
    for p in [area_path, dir, from] {
        if !p.starts_with('/') || !plain(p) {
            return Err(format!(
                "model {model}: {p} must be an absolute path of plain characters"
            ));
        }
    }
    let mut set = shard_set(base);
    for l in &st.link {
        if !set.contains(l) {
            set.push(l.clone());
        }
    }
    let mut optional = Vec::new();
    match mmproj.and_then(Value::as_str) {
        Some(mm) if !mm.contains('/') => {
            if !set.iter().any(|x| x == mm) {
                set.push(mm.to_string());
            }
        }
        _ => {
            // The engine's default mmproj (its own `defaults`), when the model sees images.
            if vision
                && let Some(mm) = c
                    .engines
                    .get(engine)
                    .and_then(|e| e.defaults.get("mmproj"))
                    .and_then(Value::as_str)
                    .filter(|mm| !mm.contains('/') && !mm.contains('{'))
            {
                optional.push(mm.to_string());
            }
        }
    }
    let copies: Vec<String> = if st.ram.iter().any(|r| r == "*") {
        set.clone()
    } else {
        let mut v: Vec<String> = Vec::new();
        for r in &st.ram {
            if !v.contains(r) {
                v.push(r.clone());
            }
        }
        v
    };
    if copies.is_empty() {
        return Err(format!("model {model}: stage.ram names no file"));
    }
    for n in copies.iter().chain(&set).chain(&optional) {
        if n.contains('/') || !plain(n) || n.starts_with('.') || n.ends_with(".part") {
            return Err(format!(
                "model {model}: `{n}` must be a plain file name (no folders, spaces or quotes)"
            ));
        }
    }
    let links: Vec<String> = set.into_iter().filter(|n| !copies.contains(n)).collect();
    let optional = optional
        .into_iter()
        .filter(|n| !copies.contains(n) && !links.contains(n))
        .collect();
    Ok(StagePlan {
        server: server.into(),
        model: model.into(),
        engine: engine.into(),
        area: area_path.into(),
        size_gib: area.size_gib,
        min_free_gib: area.min_free_gib,
        streams: area.copy_streams.clamp(1, 16),
        dir: dir.into(),
        from: from.into(),
        copies,
        links,
        optional,
    })
}

/// Every staged artifact on `server` (models on the server, engines with a card there).
pub fn plans_for(c: &ControlConfig, server: &str) -> Vec<StagePlan> {
    let mut out = Vec::new();
    for (mid, m) in &c.models {
        if !m.on_server(server) {
            continue;
        }
        for (eid, a) in &m.artifacts {
            if a.stage.is_none() {
                continue;
            }
            let here = c.engines.get(eid).is_some_and(|e| {
                e.port
                    .cards()
                    .into_iter()
                    .any(|card| c.cards.get(card).is_some_and(|cd| cd.server == server))
            });
            if !here {
                continue;
            }
            if let Ok(Some(p)) = plan(c, server, mid, eid) {
                out.push(p);
            }
        }
    }
    out
}

/// Host paths of the staged copies the given (engine, model) pairs need.
pub fn paths_in_use<'a>(
    c: &ControlConfig,
    server: &str,
    running: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (engine, model) in running {
        if engine == "off" || model.is_empty() {
            continue;
        }
        if let Ok(Some(p)) = plan(c, server, model, engine) {
            for n in &p.copies {
                out.insert(p.path_of(n));
            }
        }
    }
    out
}

// ── the commands (fixed text, so a strict host can pin them) ─────────────────────────────────

/// POSIX single quotes.
pub fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn fill(t: &str, vars: &[(&str, String)]) -> String {
    let mut s = t.to_string();
    for (k, v) in vars {
        s = s.replace(k, v);
    }
    s
}

const MOUNT: &str = r#"P=@P@; S=@S@; if mountpoint -q "$P"; then t=$(stat -f -c %T "$P"); [ "$t" = tmpfs ] || { echo "$P is a $t mount, not a tmpfs" >&2; exit 1; }; mount -o remount,size=${S}g "$P" && echo "resized $P to ${S}g"; else mkdir -p "$P" && mount -t tmpfs -o size=${S}g,mode=0755 abhoth-stage "$P" && echo "mounted a ${S}g tmpfs at $P"; fi"#;

const STATUS: &str = r#"P=@P@; echo "mem $(awk '/^MemAvailable:/{a=$2} /^MemTotal:/{t=$2} END{printf "%.0f %.0f", a*1024, t*1024}' /proc/meminfo)"; if mountpoint -q "$P"; then echo "mount $(stat -f -c %T "$P") $(df -B1 --output=size,used "$P" | tail -n 1)"; find "$P" -mindepth 1 -maxdepth 2 \( -type f -o -type l \) ! -name '.*.abhoth' -printf 'f\t%y\t%s\t%b\t%T@\t%P\t%l\n'; find "$P" -mindepth 2 -maxdepth 2 -type f -name '.*.abhoth' -exec sh -c 'for m; do printf "m\t%s\t%s\n" "${m#"$0"/}" "$(head -n 1 "$m")"; done' "$P" {} +; else echo nomount; fi"#;

const STATUS_SOURCES: &str = r#"; for f in @SOURCES@; do printf 's\t%s\t%s\n' "$(stat -L -c %s "$f" 2>/dev/null || echo -)" "$f"; done"#;

const COPY: &str = r#"SRC=@SRC@; D=@D@; N=@N@; J=@J@; F="$D/$N"; M="$D/.$N.abhoth"; SUMS="${SRC%/*}/SHA256SUMS"
[ -f "$SRC" ] || { echo "no source file $SRC" >&2; exit 2; }
size=$(stat -L -c %s "$SRC"); want=""
[ -f "$SUMS" ] && want=$(awk -v f="$N" '{n=$2; sub(/^\*/, "", n)} n == f {print $1; exit}' "$SUMS")
v=unverified; [ -n "$want" ] && v=verified
mkdir -p "$D"
if [ -f "$F" ] && [ ! -L "$F" ] && [ "$(stat -c %s "$F")" = "$size" ]; then
  if [ -f "$M" ]; then echo "present $(head -n 1 "$M")"; exit 0; fi
  got=$(nice -n 10 sha256sum "$F" | cut -d' ' -f1)
  if [ -z "$want" ] || [ "$got" = "$want" ]; then echo "$got $size $v" > "$M"; echo "adopted $got $size $v"; exit 0; fi
  echo "the copy in RAM does not match SHA256SUMS ($got): copying again" >&2
fi
rm -f "$F" "$F.part" "$M"; t0=$(date +%s)
bs=67108864; n=$(( (size + bs - 1) / bs )); per=$(( (n + J - 1) / J )); [ "$per" -gt 0 ] || per=1
: > "$F.part"; pids=""; i=0
while [ $((i * per)) -lt "$n" ]; do dd if="$SRC" of="$F.part" bs=$bs skip=$((i * per)) seek=$((i * per)) count=$per iflag=fullblock conv=notrunc status=none & pids="$pids $!"; i=$((i + 1)); done
ok=1; for p in $pids; do wait "$p" || ok=0; done
[ "$ok" = 1 ] && [ "$(stat -c %s "$F.part")" = "$size" ] || { rm -f "$F.part"; echo "the copy of $SRC failed" >&2; exit 3; }
t1=$(date +%s); got=$(sha256sum "$F.part" | cut -d' ' -f1)
if [ -n "$want" ] && [ "$got" != "$want" ]; then rm -f "$F.part"; echo "SHA-256 mismatch: the copy is $got, SHA256SUMS says $want" >&2; exit 4; fi
mv -f "$F.part" "$F"; echo "$got $size $v" > "$M"
echo "copied $got $size $v $((t1 - t0)) $(( $(date +%s) - t1 ))""#;

const LINK_HEAD: &str = r#"D=@D@; S=@FROM@; mkdir -p "$D"; "#;
const LINK_NEED: &str = r#"for n in @NEED@; do [ -e "$S/$n" ] || { echo "missing $S/$n" >&2; exit 2; }; [ "$(readlink "$D/$n")" = "$S/$n" ] || ln -sfn "$S/$n" "$D/$n"; done; "#;
const LINK_MAYBE: &str = r#"for n in @MAYBE@; do [ -e "$S/$n" ] || continue; [ "$(readlink "$D/$n")" = "$S/$n" ] || ln -sfn "$S/$n" "$D/$n"; done; "#;

/// Check a copy already in RAM (put there by hand, or a marker lost) and record it; never
/// deletes anything (the copy may be in use).
const ADOPT: &str = r#"SRC=@SRC@; D=@D@; N=@N@; F="$D/$N"; M="$D/.$N.abhoth"; SUMS="${SRC%/*}/SHA256SUMS"
[ -f "$F" ] && [ ! -L "$F" ] || { echo "no copy in RAM at $F" >&2; exit 2; }
size=$(stat -L -c %s "$SRC"); [ "$(stat -c %s "$F")" = "$size" ] || { echo "$F is not the size of $SRC" >&2; exit 3; }
want=""; [ -f "$SUMS" ] && want=$(awk -v f="$N" '{n=$2; sub(/^\*/, "", n)} n == f {print $1; exit}' "$SUMS")
got=$(nice -n 10 sha256sum "$F" | cut -d' ' -f1)
if [ -n "$want" ] && [ "$got" != "$want" ]; then echo "SHA-256 mismatch: the copy is $got, SHA256SUMS says $want" >&2; exit 4; fi
v=unverified; [ -n "$want" ] && v=verified; echo "$got $size $v" > "$M"; echo "adopted $got $size $v""#;

const FALLBACK: &str = r#"D=@D@; N=@N@; S=@SRC@; [ -e "$S" ] || { echo "missing $S" >&2; exit 2; }; mkdir -p "$D"; rm -f "$D/$N.part" "$D/.$N.abhoth"; ln -sfn "$S" "$D/$N"; echo "linked $D/$N to $S""#;

const EVICT: &str =
    r#"D=@D@; N=@N@; rm -f "$D/$N" "$D/$N.part" "$D/.$N.abhoth"; echo "evicted $D/$N""#;

fn words(v: &[String]) -> String {
    v.iter().map(|x| sq(x)).collect::<Vec<_>>().join(" ")
}

pub fn mount_cmd(server: &str, area: &RamStage) -> Cmd {
    let text = fill(
        MOUNT,
        &[
            ("@P@", sq(area.path.trim_end_matches('/'))),
            ("@S@", area.size_gib.to_string()),
        ],
    );
    Cmd::shell(
        &format!("stage-mount:{server}"),
        text,
        true,
        Duration::from_secs(60),
    )
}

/// The area's state, plus the sizes of every configured source (one command per server).
pub fn status_cmd(c: &ControlConfig, server: &str, area: &RamStage) -> Cmd {
    let mut sources: BTreeSet<String> = BTreeSet::new();
    for p in plans_for(c, server) {
        for n in &p.copies {
            sources.insert(p.source_of(n));
        }
    }
    let sources: Vec<String> = sources.into_iter().collect();
    let mut t = STATUS.to_string();
    if !sources.is_empty() {
        t.push_str(STATUS_SOURCES);
    }
    let text = fill(
        &t,
        &[
            ("@P@", sq(area.path.trim_end_matches('/'))),
            ("@SOURCES@", words(&sources)),
        ],
    );
    Cmd::shell(
        &format!("stage-status:{server}"),
        text,
        false,
        Duration::from_secs(60),
    )
}

pub fn copy_cmd(p: &StagePlan, name: &str) -> Cmd {
    let text = fill(
        COPY,
        &[
            ("@SRC@", sq(&p.source_of(name))),
            ("@D@", sq(&p.dir)),
            ("@N@", sq(name)),
            ("@J@", p.streams.to_string()),
        ],
    );
    Cmd::shell(
        &format!("stage-copy:{}:{}:{name}", p.model, p.engine),
        text,
        true,
        COPY_TIMEOUT,
    )
}

pub fn link_cmd(p: &StagePlan) -> Cmd {
    let mut t = LINK_HEAD.to_string();
    if !p.links.is_empty() {
        t.push_str(LINK_NEED);
    }
    if !p.optional.is_empty() {
        t.push_str(LINK_MAYBE);
    }
    t.push_str("echo linked");
    let text = fill(
        &t,
        &[
            ("@D@", sq(&p.dir)),
            ("@FROM@", sq(&p.from)),
            ("@NEED@", words(&p.links)),
            ("@MAYBE@", words(&p.optional)),
        ],
    );
    Cmd::shell(
        &format!("stage-link:{}:{}", p.model, p.engine),
        text,
        true,
        Duration::from_secs(60),
    )
}

pub fn fallback_cmd(p: &StagePlan, name: &str) -> Cmd {
    let text = fill(
        FALLBACK,
        &[
            ("@D@", sq(&p.dir)),
            ("@N@", sq(name)),
            ("@SRC@", sq(&p.source_of(name))),
        ],
    );
    Cmd::shell(
        &format!("stage-fallback:{}:{}:{name}", p.model, p.engine),
        text,
        true,
        Duration::from_secs(60),
    )
}

pub fn adopt_cmd(p: &StagePlan, name: &str) -> Cmd {
    let text = fill(
        ADOPT,
        &[
            ("@SRC@", sq(&p.source_of(name))),
            ("@D@", sq(&p.dir)),
            ("@N@", sq(name)),
        ],
    );
    Cmd::shell(
        &format!("stage-adopt:{}:{}:{name}", p.model, p.engine),
        text,
        true,
        Duration::from_secs(1800),
    )
}

pub fn evict_cmd(p: &StagePlan, name: &str) -> Cmd {
    let text = fill(EVICT, &[("@D@", sq(&p.dir)), ("@N@", sq(name))]);
    Cmd::shell(
        &format!("stage-evict:{}:{}:{name}", p.model, p.engine),
        text,
        true,
        Duration::from_secs(60),
    )
}

/// Every stage command the config can send to `server` (for `hostctl export`).
pub fn commands_for(c: &ControlConfig, server: &str) -> Vec<Cmd> {
    let Some(area) = c.servers.get(server).and_then(|s| s.ram_stage.as_ref()) else {
        return Vec::new();
    };
    let mut out = vec![mount_cmd(server, area), status_cmd(c, server, area)];
    for p in plans_for(c, server) {
        out.push(link_cmd(&p));
        for n in &p.copies {
            out.push(copy_cmd(&p, n));
            out.push(adopt_cmd(&p, n));
            out.push(fallback_cmd(&p, n));
            out.push(evict_cmd(&p, n));
        }
    }
    out
}

/// Read paths a strict host needs for staging (the area, every `from`): `file-exists` checks.
pub fn read_paths(c: &ControlConfig, server: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    if let Some(a) = c.servers.get(server).and_then(|s| s.ram_stage.as_ref()) {
        out.insert(a.path.trim_end_matches('/').to_string());
    }
    for p in plans_for(c, server) {
        out.insert(p.from.clone());
    }
    out.into_iter().collect()
}

// ── what the host says (pure) ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// `f` file, `l` symlink.
    pub kind: char,
    pub size: u64,
    /// Bytes really held (a `.part` grows in it while copying).
    pub held: u64,
    pub mtime: f64,
    pub target: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Marker {
    pub sha256: String,
    pub size: u64,
    pub verified: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AreaStatus {
    pub mem_available: u64,
    pub mem_total: u64,
    /// The file system type when something is mounted there.
    pub mounted: Option<String>,
    pub size: u64,
    pub used: u64,
    /// Path inside the area -> entry.
    pub entries: BTreeMap<String, Entry>,
    /// Path inside the area of the staged file -> its marker (hash and size).
    pub markers: BTreeMap<String, Marker>,
    /// Source path -> size (None: missing).
    pub sources: BTreeMap<String, Option<u64>>,
}

impl AreaStatus {
    /// Room left under the cap.
    pub fn area_free(&self, cap: u64) -> u64 {
        cap.saturating_sub(self.used)
    }
}

pub fn parse_status(text: &str) -> AreaStatus {
    let mut s = AreaStatus::default();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if let Some(rest) = line.strip_prefix("mem ") {
            let mut it = rest
                .split_whitespace()
                .map(|x| x.parse::<u64>().unwrap_or(0));
            s.mem_available = it.next().unwrap_or(0);
            s.mem_total = it.next().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("mount ") {
            let w: Vec<&str> = rest.split_whitespace().collect();
            s.mounted = w.first().map(|x| x.to_string());
            s.size = w.get(1).and_then(|x| x.parse().ok()).unwrap_or(0);
            s.used = w.get(2).and_then(|x| x.parse().ok()).unwrap_or(0);
        } else if f.first() == Some(&"f") && f.len() >= 6 {
            s.entries.insert(
                f[5].to_string(),
                Entry {
                    kind: f[1].chars().next().unwrap_or('f'),
                    size: f[2].parse().unwrap_or(0),
                    held: f[3].parse::<u64>().unwrap_or(0) * 512,
                    mtime: f[4].parse().unwrap_or(0.0),
                    target: f.get(6).filter(|t| !t.is_empty()).map(|t| t.to_string()),
                },
            );
        } else if f.first() == Some(&"m") && f.len() >= 3 {
            // `<dir>/.<name>.abhoth` -> `<dir>/<name>`
            let Some((d, m)) = f[1].rsplit_once('/') else {
                continue;
            };
            let Some(name) = m.strip_prefix('.').and_then(|x| x.strip_suffix(".abhoth")) else {
                continue;
            };
            let w: Vec<&str> = f[2].split_whitespace().collect();
            s.markers.insert(
                format!("{d}/{name}"),
                Marker {
                    sha256: w.first().unwrap_or(&"").to_string(),
                    size: w.get(1).and_then(|x| x.parse().ok()).unwrap_or(0),
                    verified: w.get(2) == Some(&"verified"),
                },
            );
        } else if f.first() == Some(&"s") && f.len() >= 3 {
            s.sources.insert(f[2].to_string(), f[1].parse().ok());
        }
    }
    s
}

/// The state of one staged copy as the host shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FileState {
    /// In RAM, its hash checked (or no SHA256SUMS to check against) and recorded.
    InRam,
    /// A `.part` is growing.
    Copying,
    /// A symlink to the disk copy (staging failed; the engine reads from disk).
    OnDisk,
    /// In RAM but not checked yet (the next start checks and adopts it).
    Unchecked,
    Missing,
}

pub fn file_state(st: &AreaStatus, rel: &str) -> FileState {
    match st.entries.get(rel) {
        Some(e) if e.kind == 'l' => FileState::OnDisk,
        Some(e) if st.markers.get(rel).is_some_and(|m| m.size == e.size) => FileState::InRam,
        Some(_) => FileState::Unchecked,
        None if st.entries.contains_key(&format!("{rel}.part")) => FileState::Copying,
        None => FileState::Missing,
    }
}

// ── eviction (pure) ──────────────────────────────────────────────────────────────────────────

/// A staged copy that could go.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub path: String,
    pub size: u64,
    /// Epoch ms (0: never recorded).
    pub last_used: i64,
    pub in_use: bool,
}

/// The copies to evict, least recently used first and never one in use, so that `need` more
/// bytes fit under the area's free room and RAM stays at or above `floor` after the copy.
/// `Some(vec![])`: it fits already. `None`: it cannot fit even after evicting everything idle.
pub fn choose_evictions(
    cands: &[Candidate],
    area_free: u64,
    ram_available: u64,
    floor: u64,
    need: u64,
) -> Option<Vec<String>> {
    let fits = |freed: u64| {
        area_free.saturating_add(freed) >= need
            && ram_available.saturating_add(freed) >= need.saturating_add(floor)
    };
    let mut idle: Vec<&Candidate> = cands.iter().filter(|c| !c.in_use).collect();
    idle.sort_by(|a, b| a.last_used.cmp(&b.last_used).then(a.path.cmp(&b.path)));
    let mut freed = 0u64;
    let mut out = Vec::new();
    for c in idle {
        if fits(freed) {
            break;
        }
        freed = freed.saturating_add(c.size);
        out.push(c.path.clone());
    }
    fits(freed).then_some(out)
}

// ── the router's own record (last use) ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookEntry {
    pub server: String,
    pub model: String,
    pub engine: String,
    /// Epoch ms.
    pub last_used: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_at: Option<i64>,
    /// Seconds the last copy took (read, then hash).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_seconds: Option<u64>,
}

/// `ram-stage.json`: host path of each staged copy -> when it was last used.
#[derive(Default)]
pub struct Book {
    file: Option<PathBuf>,
    entries: Mutex<BTreeMap<String, BookEntry>>,
}

impl Book {
    pub fn open(file: Option<PathBuf>) -> Self {
        let entries = file
            .as_ref()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        Book {
            file,
            entries: Mutex::new(entries),
        }
    }

    pub fn get(&self, path: &str) -> Option<BookEntry> {
        self.lock().get(path).cloned()
    }

    pub fn all(&self) -> BTreeMap<String, BookEntry> {
        self.lock().clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, BookEntry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn update(&self, path: &str, f: impl FnOnce(&mut BookEntry)) {
        let snapshot = {
            let mut g = self.lock();
            f(g.entry(path.to_string()).or_default());
            g.clone()
        };
        self.save(&snapshot);
    }

    pub fn remove(&self, path: &str) {
        let snapshot = {
            let mut g = self.lock();
            g.remove(path);
            g.clone()
        };
        self.save(&snapshot);
    }

    fn save(&self, m: &BTreeMap<String, BookEntry>) {
        let Some(f) = &self.file else {
            return;
        };
        let tmp = f.with_extension("json.tmp");
        let ok = serde_json::to_vec_pretty(m)
            .map_err(|e| e.to_string())
            .and_then(|b| std::fs::write(&tmp, b).map_err(|e| e.to_string()))
            .and_then(|_| std::fs::rename(&tmp, f).map_err(|e| e.to_string()));
        if let Err(e) = ok {
            tracing::warn!("{}: {e}", f.display());
        }
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn gb(b: u64) -> String {
    format!("{:.1} GB", b as f64 / 1e9)
}

// ── doing it ─────────────────────────────────────────────────────────────────────────────────

async fn run(exec: &dyn Executor, server: &str, cmd: &Cmd) -> Result<ExecOutput, String> {
    let out = exec
        .run(cmd.request(server), &Cancel::new())
        .await
        .map_err(|e| format!("{}: {e}", cmd.id))?;
    if !out.ok() {
        return Err(out
            .stderr
            .trim()
            .lines()
            .last()
            .map(str::to_string)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| out.summary()));
    }
    Ok(out)
}

/// The area's state now.
pub async fn status(
    exec: &dyn Executor,
    c: &ControlConfig,
    server: &str,
) -> Result<AreaStatus, String> {
    let area = c
        .servers
        .get(server)
        .and_then(|s| s.ram_stage.as_ref())
        .ok_or_else(|| format!("server {server} has no ram_stage area"))?;
    let out = run(exec, server, &status_cmd(c, server, area)).await?;
    Ok(parse_status(&out.stdout))
}

fn rel(area: &str, path: &str) -> String {
    path.strip_prefix(area)
        .map(|x| x.trim_start_matches('/').to_string())
        .unwrap_or_else(|| path.to_string())
}

/// Candidates for eviction: every configured copy in RAM on the server.
fn candidates(
    c: &ControlConfig,
    server: &str,
    st: &AreaStatus,
    keep: &BTreeSet<String>,
    book: &Book,
) -> Vec<(Candidate, StagePlan, String)> {
    let mut out = Vec::new();
    for p in plans_for(c, server) {
        for n in &p.copies {
            let path = p.path_of(n);
            let r = rel(&p.area, &path);
            let Some(e) = st.entries.get(&r).filter(|e| e.kind == 'f') else {
                continue;
            };
            out.push((
                Candidate {
                    path: path.clone(),
                    size: e.held.max(e.size),
                    last_used: book.get(&path).map(|b| b.last_used).unwrap_or(0),
                    in_use: keep.contains(&path),
                },
                p.clone(),
                n.clone(),
            ));
        }
    }
    out
}

/// Stage `plan` now. `keep`: host paths of copies running engines (and this switch's target)
/// need. `allow_evict = false` (a rollback's start) never evicts. Returns step messages.
/// `Err` only when the host cannot be reached or the area cannot be read; a copy that fails
/// leaves the engine reading from disk (said in the messages).
#[allow(clippy::too_many_arguments)]
pub async fn ensure(
    exec: &dyn Executor,
    c: &ControlConfig,
    server: &str,
    plan: &StagePlan,
    keep: &BTreeSet<String>,
    book: &Book,
    allow_evict: bool,
    progress: &(dyn Fn(String) + Send + Sync),
) -> Result<Vec<String>, String> {
    let area = c
        .servers
        .get(server)
        .and_then(|s| s.ram_stage.clone())
        .ok_or_else(|| format!("server {server} has no ram_stage area"))?;
    let cap = area.size_gib * GIB;
    let floor = area.min_free_gib * GIB;
    let mut msgs = Vec::new();
    let mut st = status(exec, c, server).await?;
    // 1. the tmpfs, at its size
    let want_size_ok = st.mounted.as_deref() == Some("tmpfs") && st.size == cap;
    if !want_size_ok {
        match run(exec, server, &mount_cmd(server, &area)).await {
            Ok(o) => {
                msgs.push(format!("RAM stage: {}", o.stdout.trim()));
                st = status(exec, c, server).await?;
            }
            Err(e) => {
                msgs.push(format!("RAM stage {}: {e}", area.path));
                for n in &plan.copies {
                    let why = fall_back(exec, server, plan, n).await;
                    msgs.push(why);
                }
                link(exec, server, plan, &mut msgs).await;
                return Ok(msgs);
            }
        }
    }
    // 2. what is missing, and the room it needs
    let mut todo: Vec<(String, u64)> = Vec::new();
    for n in &plan.copies {
        let r = rel(&plan.area, &plan.path_of(n));
        let src = st
            .sources
            .get(&plan.source_of(n))
            .copied()
            .flatten()
            .unwrap_or(0);
        match file_state(&st, &r) {
            FileState::InRam => {}
            FileState::Unchecked => {
                // checked and adopted by the copy step (no room needed if the size matches)
                let same = st.entries.get(&r).is_some_and(|e| e.size == src);
                todo.push((n.clone(), if same { 0 } else { src }));
            }
            _ => todo.push((n.clone(), src)),
        }
    }
    let need: u64 = todo.iter().map(|(_, b)| *b).sum();
    let mut no_room: BTreeSet<String> = BTreeSet::new();
    if need > 0 {
        let free = st.area_free(cap);
        let cands = candidates(c, server, &st, keep, book);
        let only: Vec<Candidate> = cands.iter().map(|x| x.0.clone()).collect();
        match choose_evictions(&only, free, st.mem_available, floor, need) {
            Some(v) if v.is_empty() => {}
            Some(v) if allow_evict => {
                for path in v {
                    if let Some((cand, p, n)) = cands.iter().find(|x| x.0.path == path) {
                        match run(exec, server, &evict_cmd(p, n)).await {
                            Ok(_) => {
                                book.remove(&path);
                                msgs.push(format!(
                                    "RAM stage: evicted {path} ({}, model {}, the least recently used)",
                                    gb(cand.size),
                                    p.model
                                ));
                            }
                            Err(e) => msgs.push(format!("RAM stage: could not evict {path}: {e}")),
                        }
                    }
                }
            }
            _ => {
                // no room even after evicting every idle copy: what fits is copied, in order
                let mut room = st
                    .area_free(cap)
                    .min(st.mem_available.saturating_sub(floor));
                for (n, b) in &todo {
                    if *b <= room {
                        room -= b;
                    } else {
                        no_room.insert(n.clone());
                    }
                }
            }
        }
    }
    // 3. the copies
    for (n, bytes) in &todo {
        let path = plan.path_of(n);
        if no_room.contains(n) {
            msgs.push(format!(
                "RAM stage: no room for {path} ({}): {} free in the {} GiB area, {} of RAM available over the {} GiB floor",
                gb(*bytes),
                gb(st.area_free(cap)),
                area.size_gib,
                gb(st.mem_available.saturating_sub(floor)),
                area.min_free_gib
            ));
            msgs.push(fall_back(exec, server, plan, n).await);
            continue;
        }
        let r = rel(&plan.area, &path);
        let cmd = copy_cmd(plan, n);
        let fut = run(exec, server, &cmd);
        tokio::pin!(fut);
        let t0 = std::time::Instant::now();
        let res = loop {
            tokio::select! {
                r = &mut fut => break r,
                _ = tokio::time::sleep(PROGRESS_EVERY) => {
                    if let Ok(s) = status(exec, c, server).await {
                        let part = s.entries.get(&format!("{r}.part"));
                        let msg = match part {
                            Some(e) => format!("staging {} in RAM: {n} {} of {}", plan.model, gb(e.held.min(*bytes)), gb(*bytes)),
                            None => format!("staging {} in RAM: {n} checking SHA-256 ({}s)", plan.model, t0.elapsed().as_secs()),
                        };
                        progress(msg);
                    }
                }
            }
        };
        match res {
            Ok(o) => {
                let w: Vec<&str> = o.stdout.split_whitespace().collect();
                let verified = w.get(3) == Some(&"verified");
                let check = if verified {
                    "SHA-256 matches SHA256SUMS"
                } else {
                    "no SHA256SUMS to check against"
                };
                let msg = match w.first().copied() {
                    Some("present") => format!("RAM stage: {path} already in RAM"),
                    Some("adopted") => format!(
                        "RAM stage: adopted the copy already in RAM at {path} ({}, {check})",
                        gb(w.get(2).and_then(|x| x.parse().ok()).unwrap_or(0))
                    ),
                    _ => {
                        let copy_s: u64 = w.get(4).and_then(|x| x.parse().ok()).unwrap_or(0);
                        let hash_s: u64 = w.get(5).and_then(|x| x.parse().ok()).unwrap_or(0);
                        let size: u64 = w.get(2).and_then(|x| x.parse().ok()).unwrap_or(*bytes);
                        book.update(&path, |b| {
                            b.copy_seconds = Some(copy_s);
                            b.verify_seconds = Some(hash_s);
                            b.staged_at = Some(now_ms());
                        });
                        format!(
                            "RAM stage: copied {n} to {} ({} in {copy_s}s, {:.0} MB/s over {} streams; {check} in {hash_s}s)",
                            plan.dir,
                            gb(size),
                            size as f64 / 1e6 / (copy_s.max(1) as f64),
                            plan.streams
                        )
                    }
                };
                book.update(&path, |b| {
                    b.server = server.into();
                    b.model = plan.model.clone();
                    b.engine = plan.engine.clone();
                    b.last_used = now_ms();
                    b.staged_at.get_or_insert(now_ms());
                });
                msgs.push(msg);
            }
            Err(e) => {
                msgs.push(format!("RAM stage: could not copy {n}: {e}"));
                msgs.push(fall_back(exec, server, plan, n).await);
            }
        }
    }
    // files already in RAM count as used now
    for n in &plan.copies {
        let path = plan.path_of(n);
        if !todo.iter().any(|(x, _)| x == n) {
            book.update(&path, |b| {
                b.server = server.into();
                b.model = plan.model.clone();
                b.engine = plan.engine.clone();
                b.last_used = now_ms();
            });
        }
    }
    // 4. the other files, linked
    link(exec, server, plan, &mut msgs).await;
    Ok(msgs)
}

async fn link(exec: &dyn Executor, server: &str, plan: &StagePlan, msgs: &mut Vec<String>) {
    if plan.links.is_empty() && plan.optional.is_empty() {
        return;
    }
    if let Err(e) = run(exec, server, &link_cmd(plan)).await {
        msgs.push(format!("RAM stage: linking {} failed: {e}", plan.dir));
    }
}

async fn fall_back(exec: &dyn Executor, server: &str, plan: &StagePlan, n: &str) -> String {
    match run(exec, server, &fallback_cmd(plan, n)).await {
        Ok(_) => format!(
            "RAM stage: {} reads {n} from disk ({}) until it can be staged: slower",
            plan.model,
            plan.source_of(n)
        ),
        Err(e) => format!("RAM stage: {n} is neither in RAM nor linked to disk: {e}"),
    }
}

/// Under RAM pressure (available below the floor): evict idle copies, least recently used
/// first. Also marks copies in use as used now. Returns what it did.
pub async fn tick(
    exec: &dyn Executor,
    c: &ControlConfig,
    server: &str,
    keep: &BTreeSet<String>,
    book: &Book,
) -> Result<Vec<String>, String> {
    let Some(area) = c.servers.get(server).and_then(|s| s.ram_stage.clone()) else {
        return Ok(Vec::new());
    };
    if plans_for(c, server).is_empty() {
        return Ok(Vec::new());
    }
    let st = status(exec, c, server).await?;
    let mut done = Vec::new();
    // copies in RAM nobody has checked (made by hand before the router managed the area, or a
    // marker lost): checked against SHA256SUMS and recorded, in place, even while in use
    for p in plans_for(c, server) {
        for n in &p.copies {
            let path = p.path_of(n);
            if file_state(&st, &rel(&p.area, &path)) != FileState::Unchecked {
                continue;
            }
            match run(exec, server, &adopt_cmd(&p, n)).await {
                Ok(o) => {
                    book.update(&path, |b| {
                        b.server = server.into();
                        b.model = p.model.clone();
                        b.engine = p.engine.clone();
                        b.staged_at.get_or_insert(now_ms());
                        if b.last_used == 0 || keep.contains(&path) {
                            b.last_used = now_ms();
                        }
                    });
                    done.push(format!("{path}: {}", o.stdout.trim()));
                }
                Err(e) => done.push(format!("{path} was not adopted: {e}")),
            }
        }
    }
    for p in keep {
        if book.get(p).is_some() {
            book.update(p, |b| b.last_used = now_ms());
        }
    }
    let floor = area.min_free_gib * GIB;
    if st.mem_available >= floor {
        return Ok(done);
    }
    let cands = candidates(c, server, &st, keep, book);
    let only: Vec<Candidate> = cands.iter().map(|x| x.0.clone()).collect();
    // evict until available is back over the floor, or nothing idle is left
    let pick = choose_evictions(&only, u64::MAX, st.mem_available, floor, 0).unwrap_or_else(|| {
        let mut idle: Vec<&Candidate> = only.iter().filter(|c| !c.in_use).collect();
        idle.sort_by_key(|c| c.last_used);
        idle.into_iter().map(|c| c.path.clone()).collect()
    });
    for path in pick {
        if let Some((cand, p, n)) = cands.iter().find(|x| x.0.path == path) {
            run(exec, server, &evict_cmd(p, n)).await?;
            book.remove(&path);
            done.push(format!(
                "evicted {path} ({}, model {}): RAM available {} is under the {} GiB floor",
                gb(cand.size),
                p.model,
                gb(st.mem_available),
                area.min_free_gib
            ));
        }
    }
    Ok(done)
}

/// Evict one configured copy (the admin's button). Refused while an engine needs it.
pub async fn evict(
    exec: &dyn Executor,
    c: &ControlConfig,
    server: &str,
    path: &str,
    keep: &BTreeSet<String>,
    book: &Book,
) -> Result<String, String> {
    if keep.contains(path) {
        return Err(format!("{path} is in use by a running engine"));
    }
    for p in plans_for(c, server) {
        for n in &p.copies {
            if p.path_of(n) == path {
                run(exec, server, &evict_cmd(&p, n)).await?;
                book.remove(path);
                return Ok(format!("evicted {path} (model {})", p.model));
            }
        }
    }
    Err(format!("{path} is not a file any model stages on {server}"))
}

/// The admin view of one server's stage area.
pub async fn view(
    exec: &dyn Executor,
    c: &ControlConfig,
    server: &str,
    keep: &BTreeSet<String>,
    book: &Book,
) -> Value {
    let Some(area) = c.servers.get(server).and_then(|s| s.ram_stage.clone()) else {
        return serde_json::json!({"server": server, "configured": false});
    };
    let plans = plans_for(c, server);
    let st = match status(exec, c, server).await {
        Ok(s) => s,
        Err(e) => {
            return serde_json::json!({"server": server, "configured": true, "area": area, "error": e, "plans": plans});
        }
    };
    let mut files = Vec::new();
    let mut known: BTreeSet<String> = BTreeSet::new();
    for p in &plans {
        for n in &p.copies {
            let path = p.path_of(n);
            let r = rel(&p.area, &path);
            known.insert(r.clone());
            known.insert(format!("{r}.part"));
            let e = st.entries.get(&r);
            let part = st.entries.get(&format!("{r}.part"));
            let mk = st.markers.get(&r);
            let b = book.get(&path);
            let in_use = keep.contains(&path);
            files.push(serde_json::json!({
                "path": path, "dir": p.dir, "name": n, "model": p.model, "engine": p.engine,
                "source": p.source_of(n),
                "sourceBytes": st.sources.get(&p.source_of(n)).copied().flatten(),
                "state": file_state(&st, &r),
                "bytes": e.filter(|e| e.kind == 'f').map(|e| e.size),
                "copiedBytes": part.map(|e| e.held),
                "sha256": mk.map(|m| m.sha256.clone()),
                "verified": mk.map(|m| m.verified),
                "lastUsed": if in_use { Some(now_ms()) } else { b.as_ref().map(|b| b.last_used).filter(|x| *x > 0) },
                "stagedAt": b.as_ref().and_then(|b| b.staged_at),
                "copySeconds": b.as_ref().and_then(|b| b.copy_seconds),
                "verifySeconds": b.as_ref().and_then(|b| b.verify_seconds),
                "inUse": in_use,
            }));
        }
        for n in p.links.iter().chain(&p.optional) {
            known.insert(rel(&p.area, &p.path_of(n)));
        }
    }
    // anything else in the area (put there by hand): shown, never touched
    let other: Vec<Value> = st
        .entries
        .iter()
        .filter(|(r, _)| !known.contains(*r))
        .map(|(r, e)| serde_json::json!({"path": format!("{}/{r}", area.path.trim_end_matches('/')), "kind": e.kind.to_string(), "bytes": e.size, "target": e.target}))
        .collect();
    serde_json::json!({
        "server": server,
        "configured": true,
        "area": area,
        "mounted": st.mounted,
        "sizeBytes": st.size,
        "usedBytes": st.used,
        "memAvailable": st.mem_available,
        "memTotal": st.mem_total,
        "files": files,
        "other": other,
        "plans": plans,
    })
}

// ── the admin pages' handle ──────────────────────────────────────────────────────────────────

/// What `/admin/api/stage` needs: the switching server's host and what runs on it.
pub struct Admin {
    pub host: std::sync::Arc<super::host::ExecHost>,
    pub running: std::sync::Arc<dyn Fn() -> crate::switch::Spec + Send + Sync>,
}

static ADMIN: std::sync::OnceLock<Admin> = std::sync::OnceLock::new();

pub fn install(a: Admin) {
    let _ = ADMIN.set(a);
}

pub fn installed() -> Option<&'static Admin> {
    ADMIN.get()
}

#[cfg(test)]
mod tests;
