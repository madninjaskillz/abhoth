//! Validation (ROUTER-CONFIG.md 4.8). `abhoth router config check` and every UI save run the
//! same rules; each issue carries the TOML path and, once located, the file and line.
//!
//! Rules: references, uniqueness, capacity (VRAM), templates (rendered for every layout card),
//! safety (on-demand only on catalog-model routes, probes can never switch), secrets (values
//! never inline). Drift (what runs vs. the active layout) is reported elsewhere, not here.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::load::Loaded;
use super::schema::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Issue {
    pub level: Level,
    /// TOML path (`layouts.flash-x2.cards.A.profile`).
    pub path: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

impl Issue {
    pub fn err(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            level: Level::Error,
            path: path.into(),
            message: message.into(),
            file: None,
            line: None,
        }
    }
    pub fn warn(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            level: Level::Warning,
            path: path.into(),
            message: message.into(),
            file: None,
            line: None,
        }
    }
}

impl std::fmt::Display for Issue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let lvl = match self.level {
            Level::Error => "error",
            Level::Warning => "warning",
        };
        match (&self.file, self.line) {
            (Some(file), Some(l)) => write!(f, "{lvl}: {file}:{l}: ")?,
            (Some(file), None) => write!(f, "{lvl}: {file}: ")?,
            _ => write!(f, "{lvl}: ")?,
        }
        if !self.path.is_empty() {
            write!(f, "{}: ", self.path)?;
        }
        f.write_str(&self.message)
    }
}

pub fn has_errors(issues: &[Issue]) -> bool {
    issues.iter().any(|i| i.level == Level::Error)
}

/// Quote a key for a TOML path when it contains dots or spaces.
pub fn key(k: &str) -> String {
    if k.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        k.to_string()
    } else {
        format!("\"{k}\"")
    }
}

/// Validate and attach file/line to each issue.
pub fn validate_loaded(l: &Loaded) -> Vec<Issue> {
    let mut out = validate(&l.config);
    for i in out.iter_mut() {
        if i.file.is_none() {
            let (f, line) = l.locate(&i.path);
            i.file = f;
            i.line = line;
        }
    }
    out
}

/// Every rule that needs only the config (no filesystem, no host).
pub fn validate(c: &ControlConfig) -> Vec<Issue> {
    let mut v = Vec::new();
    version(c, &mut v);
    servers(c, &mut v);
    cards(c, &mut v);
    engines(c, &mut v);
    standing(c, &mut v);
    models(c, &mut v);
    layouts(c, &mut v);
    model_aliases(c, "model_aliases", &c.model_aliases, &mut v);
    auto_is_reserved(c, &mut v);
    for (lid, l) in &c.layouts {
        let p = format!("layouts.{}.model_aliases", key(lid));
        model_aliases(c, &p, &l.model_aliases, &mut v);
    }
    label_twins(c, &mut v);
    if let Some(l) = &c.on_demand.return_layout
        && !c.layouts.contains_key(l)
    {
        v.push(Issue::err(
            "on_demand.return_layout",
            format!("no layout {l}"),
        ));
    }
    routes(c, &mut v);
    upstreams(c, &mut v);
    guards(c, &mut v);
    inline_secrets(c, &mut v);
    templates(c, &mut v);
    access(c, &mut v);
    v.sort_by(|a, b| b.level.cmp(&a.level).then(a.path.cmp(&b.path)));
    v
}

/// The model names `router.json` serves that `router.toml` does not list (the Claude and Codex
/// engines' routes, hand-written deployments), as the running router last loaded them.
static SERVED_ELSEWHERE: std::sync::RwLock<BTreeSet<String>> =
    std::sync::RwLock::new(BTreeSet::new());

/// Tell the validator the names `router.json` serves (the router calls it whenever it loads
/// one), so a model alias may name a subscription model such as `claude-opus`. Names are only
/// added: one dropped from `router.json` stays accepted until the router restarts.
pub fn set_served_elsewhere(names: impl IntoIterator<Item = String>) {
    SERVED_ELSEWHERE
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .extend(names);
}

fn served_elsewhere(name: &str) -> bool {
    SERVED_ELSEWHERE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains(name)
}

/// Model aliases (LAYOUTS-V2.md 9.1), the router-wide defaults or a layout's: each names a model
/// the config knows (an unknown one is an error, as for every other model reference).
fn model_aliases(
    c: &ControlConfig,
    p: &str,
    aliases: &indexmap::IndexMap<String, String>,
    v: &mut Vec<Issue>,
) {
    for (a, target) in aliases {
        if c.models.contains_key(a) {
            v.push(Issue::warn(
                p,
                format!("alias `{a}` is also a model's id; the alias wins for agents"),
            ));
        }
        let ap = format!("{p}.{}", key(a));
        if is_auto(target) {
            // reserved: whatever of the alias's kind is loaded now
            continue;
        }
        if target.trim().is_empty() {
            v.push(Issue::err(
                ap,
                "an alias names a model (remove it to use the default)",
            ));
        } else if !c.knows_model(target) && !served_elsewhere(target) {
            v.push(Issue::err(
                ap,
                format!(
                    "no model `{target}` (not a model, a model's alias, a route or an upstream's model)"
                ),
            ));
        }
    }
}

/// `auto` is the alias value "whatever is loaded now" (LAYOUTS-V2.md 9.1): no model, model
/// alias or route may be named so.
fn auto_is_reserved(c: &ControlConfig, v: &mut Vec<Issue>) {
    const WHY: &str = "`auto` is reserved (an alias set to it means whatever is loaded now)";
    for (id, m) in &c.models {
        if is_auto(id) {
            v.push(Issue::err(format!("models.{}", key(id)), WHY));
        } else if m.aliases.iter().any(|a| is_auto(a)) {
            v.push(Issue::err(format!("models.{}.aliases", key(id)), WHY));
        }
    }
    for r in c.routes.keys().filter(|r| is_auto(r)) {
        v.push(Issue::err(format!("routes.{}", key(r)), WHY));
    }
}

/// Two profiles of one engine that render the same label for the same model: a running
/// container reads back as either, so the router prefers the active layout's (0.16.80), but a
/// switch or an on-demand pick between them changes nothing that runs.
fn label_twins(c: &ControlConfig, v: &mut Vec<Issue>) {
    // One warning per profile pair (whatever the card or model), naming the models it hits.
    let mut pairs: indexmap::IndexMap<(String, String, String), Vec<String>> =
        indexmap::IndexMap::new();
    for card in c.cards.keys() {
        for (a, b) in super::resolve::label_twins(c, card) {
            let models = pairs.entry((a.engine, a.profile, b.profile)).or_default();
            if !models.contains(&a.model) {
                models.push(a.model);
            }
        }
    }
    for ((engine, a, b), models) in pairs {
        v.push(Issue::warn(
            format!("engines.{}.profiles.{}", key(&engine), key(&b)),
            format!(
                "renders the same container as profile `{a}` (model {}): a running container \
                 cannot tell them apart (drop one, or make an option differ)",
                models.join(", ")
            ),
        ));
    }
}

/// D153 phase 5: standing engines are packages on servers with a Docker API, and fit.
fn standing(c: &ControlConfig, v: &mut Vec<Issue>) {
    for (id, e) in &c.engines {
        if !e.is_standing() {
            continue;
        }
        let p = format!("engines.{id}.lifecycle");
        if e.driver != DriverKind::Package {
            v.push(Issue::err(
                &p,
                "a standing engine is an engine package (driver = \"package\")",
            ));
        }
        for card_id in e.port.cards() {
            let Some(card) = c.cards.get(card_id) else {
                continue;
            };
            if c.servers
                .get(&card.server)
                .is_none_or(|s| s.docker_api.is_none())
            {
                v.push(Issue::err(
                    &p,
                    format!(
                        "server `{}` (card `{card_id}`) has no docker_api to run it with",
                        card.server
                    ),
                ));
            }
        }
        if e.memory_gib.is_none() {
            v.push(Issue::warn(
                format!("engines.{id}.memory_gib"),
                "a standing engine without memory_gib is counted as using nothing",
            ));
        }
    }
    for (card_id, card) in &c.cards {
        let held = c.standing_gib(card_id, None);
        if let Some(mem) = card.memory_gib()
            && held > mem - card.reserve_gib + 1e-9
        {
            v.push(Issue::err(
                format!("cards.{card_id}"),
                format!(
                    "its standing engines hold {held:.1} GiB but it has {:.1} GiB ({mem:.1} - {:.1} reserve)",
                    mem - card.reserve_gib,
                    card.reserve_gib
                ),
            ));
        }
    }
}

fn version(c: &ControlConfig, v: &mut Vec<Issue>) {
    if c.version == 0 || c.version > SCHEMA_VERSION {
        v.push(Issue::err(
            "version",
            format!("version must be {SCHEMA_VERSION}"),
        ));
    }
}

fn secret_ref(c: &ControlConfig, path: &str, r: &str, v: &mut Vec<Issue>) {
    match ControlConfig::secret_id(r) {
        None => v.push(Issue::err(
            path,
            format!("must be a secret reference \"secret:<id>\", not {r:?}"),
        )),
        Some(id) if !c.secrets.contains_key(id) => v.push(Issue::err(
            path,
            format!("secret `{id}` is not defined in [secrets]"),
        )),
        Some(_) => {}
    }
}

fn servers(c: &ControlConfig, v: &mut Vec<Issue>) {
    for (id, s) in &c.servers {
        if let Some(vm) = &s.vm {
            let p = format!("servers.{}.vm", key(id));
            let abs = |x: &str| x.starts_with('/') && !x.split('/').any(|y| y == "..");
            if !c
                .cards
                .values()
                .any(|x| x.satellite.as_ref().is_some_and(|sat| sat.server == *id))
            {
                v.push(Issue::err(
                    p.clone(),
                    "no card has this server as its satellite: there is nothing to move into this VM",
                ));
            }
            if vm.id == 0 {
                v.push(Issue::err(format!("{p}.id"), "the Proxmox VM id"));
            }
            if !abs(&vm.hostd) {
                v.push(Issue::err(
                    format!("{p}.hostd"),
                    "the absolute path of abhoth-hostd on the machine that runs the VM",
                ));
            }
            if !abs(&vm.apps) {
                v.push(Issue::err(
                    format!("{p}.apps"),
                    "the absolute path of hostd's --apps folder",
                ));
            }
            match &vm.host {
                Some(h) if h == id => v.push(Issue::err(
                    format!("{p}.host"),
                    "the machine that runs the VM, not the VM itself",
                )),
                Some(h) if !c.servers.contains_key(h) => {
                    v.push(Issue::err(format!("{p}.host"), format!("no server `{h}`")))
                }
                _ => {}
            }
            let homes: std::collections::BTreeSet<&str> = c
                .cards
                .values()
                .filter(|x| x.satellite.as_ref().is_some_and(|sat| sat.server == *id))
                .map(|x| x.server.as_str())
                .collect();
            if vm.host.is_none() && homes.len() > 1 {
                v.push(Issue::err(
                    format!("{p}.host"),
                    "cards of several servers use this VM: name the server that runs it",
                ));
            }
            if let Some(h) = &vm.host
                && homes.iter().any(|x| x != h)
            {
                v.push(Issue::err(
                    format!("{p}.host"),
                    format!("a card of another server has this VM as its satellite; they must all be on `{h}`"),
                ));
            }
            if vm.lifecycle == super::schema::VmLifecycle::Auto && vm.stop_after_seconds < 60 {
                v.push(Issue::warn(
                    format!("{p}.stop_after_seconds"),
                    "under a minute: a card that is moved straight back finds the VM stopping",
                ));
            }
        }
        if let Some(md) = &s.model_dir
            && (!(md.starts_with('/') || md.as_bytes().get(1) == Some(&b':'))
                || md.split(['/', '\\']).any(|x| x == ".."))
        {
            v.push(Issue::err(
                format!("servers.{}.model_dir", key(id)),
                "the model folder must be an absolute path (no `..`)",
            ));
        }
        if let Some(cr) = &s.comfy_root
            && (!(cr.starts_with('/') || cr.as_bytes().get(1) == Some(&b':'))
                || cr.split(['/', '\\']).any(|x| x == ".."))
        {
            v.push(Issue::err(
                format!("servers.{}.comfy_root", key(id)),
                "the ComfyUI model folder must be an absolute path (no `..`)",
            ));
        }
        for (i, r) in s.browse_roots.iter().enumerate() {
            if !r.starts_with('/') || super::browse::clean(r).is_err() {
                v.push(Issue::err(
                    format!("servers.{}.browse_roots[{i}]", key(id)),
                    "a folder to browse must be an absolute path (no `..`)",
                ));
            }
        }
    }
    for (id, s) in &c.secrets {
        let p = format!("secrets.{}", key(id));
        match (&s.file, &s.env) {
            (Some(_), Some(_)) => v.push(Issue::err(&p, "give `file` or `env`, not both")),
            (None, None) => v.push(Issue::err(
                &p,
                "give `file = \"/path\"` or `env = \"NAME\"`",
            )),
            _ => {}
        }
    }
    for (id, s) in &c.servers {
        let p = format!("servers.{}", key(id));
        if s.host.trim().is_empty() {
            v.push(Issue::err(format!("{p}.host"), "host is empty"));
        }
        match (s.exec, &s.ssh) {
            (ExecKind::Ssh, None) => v.push(Issue::err(
                &p,
                "exec = \"ssh\" needs an `ssh = { user, key, host_key }` table",
            )),
            (ExecKind::Ssh, Some(ssh)) => {
                secret_ref(c, &format!("{p}.ssh.key"), &ssh.key, v);
                if !(ssh.host_key.starts_with("SHA256:") || ssh.host_key.starts_with("ssh-")) {
                    v.push(Issue::err(
                        format!("{p}.ssh.host_key"),
                        "pin the host key: a `SHA256:…` fingerprint or an `ssh-ed25519 AAAA…` line (never trust on first use)",
                    ));
                }
                if ssh.user == "root" {
                    v.push(Issue::warn(
                        format!("{p}.ssh.user"),
                        "use a dedicated user (abhoth-exec) with the forced command, not root",
                    ));
                }
            }
            (ExecKind::Local, Some(_)) => {
                v.push(Issue::warn(format!("{p}.ssh"), "ignored: exec = \"local\""))
            }
            (ExecKind::Bridge, _) if s.origin.is_none() => v.push(Issue::err(
                format!("{p}.exec"),
                "exec = \"bridge\" is for servers a bridge describes itself; a bridge joins by dialling /bridge/ws with its token",
            )),
            _ => {}
        }
        if s.hostctl == HostctlMode::Trusted {
            v.push(Issue::warn(
                format!("{p}.hostctl"),
                "TRUSTED mode: the router sends command text to this host; use only for development hosts",
            ));
        }
        if let Some(st) = &s.state
            && let Some(l) = &st.initial_layout
            && !c.layouts.contains_key(l)
        {
            v.push(Issue::err(
                format!("{p}.state.initial_layout"),
                format!("no layout `{l}`"),
            ));
        }
        if let Some(pc) = &s.post_check
            && !c.routes.contains_key(&pc.route)
        {
            v.push(Issue::err(
                format!("{p}.post_check.route"),
                format!("no route `{}`", pc.route),
            ));
        }
        for (i, h) in s.ready.iter().enumerate() {
            hook(c, &format!("{p}.ready.{i}"), h, Some(s), None, v);
        }
        if let Some(rs) = &s.ram_stage {
            let path = rs.path.trim_end_matches('/');
            if !path.starts_with('/') || !super::stage::plain(path) || path.matches('/').count() < 2
            {
                v.push(Issue::err(
                    format!("{p}.ram_stage.path"),
                    "the RAM stage area must be an absolute folder of plain characters, at least two levels deep (/mnt/ramdisk)",
                ));
            }
            if rs.size_gib == 0 {
                v.push(Issue::err(
                    format!("{p}.ram_stage.size_gib"),
                    "give the tmpfs a size in GiB",
                ));
            }
            if rs.copy_streams == 0 || rs.copy_streams > 16 {
                v.push(Issue::warn(
                    format!("{p}.ram_stage.copy_streams"),
                    "between 1 and 16 (used clamped)",
                ));
            }
        }
    }
}

/// `stage` on an artifact (0.16.81): the server has a RAM stage area, the file sits in a folder
/// directly inside it, and the engine's container can follow the links to `from`.
fn stage(
    c: &ControlConfig,
    mid: &str,
    m: &Model,
    eid: &str,
    e: &Engine,
    p: &str,
    v: &mut Vec<Issue>,
) {
    let servers: Vec<&String> = c
        .servers
        .keys()
        .filter(|s| m.on_server(s))
        .filter(|s| {
            e.port
                .cards()
                .into_iter()
                .any(|card| c.cards.get(card).is_some_and(|cd| &cd.server == *s))
        })
        .collect();
    for s in servers {
        match super::stage::plan(c, s, mid, eid) {
            Err(msg) => v.push(Issue::err(format!("{p}.stage"), msg)),
            Ok(Some(plan)) => {
                if plan.links.is_empty() && plan.optional.is_empty() {
                    continue;
                }
                // `-v X:X[:ro]` with `from` under X: the links resolve in the container
                let mounted = e.run.as_ref().is_some_and(|r| {
                    r.docker.iter().any(|w| {
                        let mut it = w.split(':');
                        let (Some(h), Some(ct)) = (it.next(), it.next()) else {
                            return false;
                        };
                        h == ct
                            && (plan.from == h.trim_end_matches('/')
                                || plan
                                    .from
                                    .starts_with(&format!("{}/", h.trim_end_matches('/'))))
                    })
                });
                if !mounted && e.driver == DriverKind::Docker {
                    v.push(Issue::warn(
                        format!("{p}.stage.from"),
                        format!(
                            "the files not kept in RAM are symlinks to {}: mount it (or a folder above it) in the engine's container at the same path (`-v {}:{}:ro`)",
                            plan.from, plan.from, plan.from
                        ),
                    ));
                }
            }
            Ok(None) => {}
        }
    }
}

fn hook(
    c: &ControlConfig,
    p: &str,
    h: &Hook,
    server: Option<&Server>,
    engine: Option<&Engine>,
    v: &mut Vec<Issue>,
) {
    let _ = c;
    match (&h.builtin, &h.command) {
        (Some(_), Some(_)) => v.push(Issue::err(p, "a hook is `builtin` or `command`, not both")),
        (None, None) => v.push(Issue::err(
            p,
            "a hook needs `builtin = \"…\"` or `command = \"…\"`",
        )),
        (Some(b), None) => {
            if !super::builtins::known(b) {
                v.push(Issue::err(
                    format!("{p}.builtin"),
                    format!(
                        "unknown builtin `{b}` (known: {})",
                        super::builtins::NAMES.join(", ")
                    ),
                ));
            }
            let need: &[&str] = match b.as_str() {
                "numa-room" => &["node", "need_gib"],
                "json-set" => &["file", "key", "value"],
                "mounted" | "file-exists" => &["path"],
                _ => &[],
            };
            for k in need {
                if !h.params.contains_key(*k) {
                    v.push(Issue::err(p, format!("builtin `{b}` needs `{k}`")));
                }
            }
        }
        (None, Some(cmd)) => {
            let named = server.is_some_and(|s| s.templates.contains_key(cmd))
                || engine.and_then(|e| e.templates.as_ref()).is_some();
            // Anything that is not a named template is template text; check it parses.
            if !named && let Err(e) = super::template::variables(cmd) {
                v.push(Issue::err(format!("{p}.command"), e.to_string()));
            }
        }
    }
}

fn is_uuid(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("GPU-") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('-').collect();
    parts.len() == 5
        && [8, 4, 4, 4, 12]
            .iter()
            .zip(&parts)
            .all(|(n, p)| p.len() == *n && p.chars().all(|c| c.is_ascii_hexdigit()))
}

fn cards(c: &ControlConfig, v: &mut Vec<Issue>) {
    let mut uuids: HashMap<String, &str> = HashMap::new();
    for (id, card) in &c.cards {
        let p = format!("cards.{}", key(id));
        for (kind, list) in card.engines.iter().flatten() {
            if super::schema::ModelKind::parse(kind).is_none() {
                v.push(Issue::err(
                    format!("{p}.engines.{}", key(kind)),
                    format!(
                        "`{kind}` is not a model type (llm, tts, stt, image, music, embedding, video)"
                    ),
                ));
            }
            for e in list {
                if e != "*" && !c.engines.contains_key(e) {
                    v.push(Issue::warn(
                        format!("{p}.engines.{}", key(kind)),
                        format!("engine `{e}` is not set up yet (it is skipped until it is)"),
                    ));
                }
            }
        }

        if !c.servers.contains_key(&card.server) {
            v.push(Issue::err(
                format!("{p}.server"),
                format!("no server `{}`", card.server),
            ));
        }
        if card.is_cpu() {
            if !card.gpu_uuid.is_empty() {
                v.push(Issue::err(
                    format!("{p}.gpu_uuid"),
                    "a CPU card has no GPU UUID (device = \"cpu\")",
                ));
            }
            if card.ram_gib.is_none_or(|r| r <= 0.0) {
                v.push(Issue::warn(
                    format!("{p}.ram_gib"),
                    "set the RAM engines on this CPU card may use (nothing fits until it is set)",
                ));
            }
            if card.on_demand {
                v.push(Issue::err(
                    format!("{p}.on_demand"),
                    "a CPU card is never part of a layout switch (on_demand = false)",
                ));
            }
            continue;
        }
        if card.ram_gib.is_some() || card.cores.is_some() {
            v.push(Issue::warn(
                format!("{p}.ram_gib"),
                "ram_gib and cores are for CPU cards (device = \"cpu\"); a GPU card uses vram_gib",
            ));
        }
        if !is_uuid(&card.gpu_uuid) {
            v.push(Issue::err(format!("{p}.gpu_uuid"), format!("{:?} is not a GPU UUID (GPU-xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx; see nvidia-smi -L)", card.gpu_uuid)));
        }
        if let Some(sat) = &card.satellite {
            match c.servers.get(&sat.server) {
                None => v.push(Issue::err(
                    format!("{p}.satellite.server"),
                    format!("no server {}", sat.server),
                )),
                Some(s) if s.exec != super::schema::ExecKind::Ssh => v.push(Issue::err(
                    format!("{p}.satellite.server"),
                    "a satellite is a VM reached over ssh (exec = \"ssh\")",
                )),
                Some(_) if sat.server == card.server => v.push(Issue::err(
                    format!("{p}.satellite.server"),
                    "the satellite must be another server than the card's",
                )),
                Some(_) => {}
            }
        }
        if let Some(r) = &card.residence {
            let sat = card.satellite.as_ref().map(|s| s.server.as_str());
            if r != super::residence::HOST && *r != card.server && Some(r.as_str()) != sat {
                v.push(Issue::err(
                    format!("{p}.residence"),
                    match sat {
                        Some(s) => format!("\"host\" or the card's satellite \"{s}\""),
                        None => "\"host\" (the card has no satellite to live in)".to_string(),
                    },
                ));
            } else if Some(r.as_str()) == sat && c.servers.get(r).is_some_and(|s| s.vm.is_none()) {
                v.push(Issue::err(
                    format!("{p}.residence"),
                    format!("server `{r}` has no [servers.{r}.vm] table: the router cannot move a card into it"),
                ));
            }
        }
        if let Some(other) = uuids.insert(card.gpu_uuid.to_ascii_lowercase(), id) {
            v.push(Issue::err(
                format!("{p}.gpu_uuid"),
                format!("same GPU as card `{other}`"),
            ));
        }
        if card.managed && card.vram_gib.is_none() {
            v.push(Issue::err(
                format!("{p}.vram_gib"),
                "a managed card needs vram_gib (for the VRAM check)",
            ));
        }
        if !card.managed && card.on_demand {
            v.push(Issue::err(
                format!("{p}.on_demand"),
                "an unmanaged card can never be switched",
            ));
        }
    }
}

fn engines(c: &ControlConfig, v: &mut Vec<Issue>) {
    for (id, e) in &c.engines {
        let p = format!("engines.{}", key(id));
        if let Some(k) = &e.key {
            secret_ref(c, &format!("{p}.key"), k, v);
        }
        if e.key_delivery.mode == KeyMode::Argv {
            v.push(Issue::warn(
                format!("{p}.key_delivery.mode"),
                "argv: the engine key is visible in `ps` and `docker inspect`; use file_flag (or wrapper until the engine has a key-file flag)",
            ));
        }
        if e.key.is_some() && e.key_delivery.mode == KeyMode::None {
            v.push(Issue::warn(
                format!("{p}.key_delivery.mode"),
                "a key is set but never delivered to the engine",
            ));
        }
        for card in e.port.cards() {
            if !c.cards.contains_key(card) {
                v.push(Issue::err(
                    format!("{p}.port.{card}"),
                    format!("no card `{card}`"),
                ));
            }
        }
        match e.driver {
            DriverKind::Docker => {
                if e.image.is_none() {
                    v.push(Issue::err(
                        format!("{p}.image"),
                        "driver = \"docker\" needs an image",
                    ));
                }
                if e.container.is_none() {
                    v.push(Issue::err(
                        format!("{p}.container"),
                        "driver = \"docker\" needs a container name template",
                    ));
                }
                if e.run.is_none() {
                    v.push(Issue::err(
                        format!("{p}.run"),
                        "driver = \"docker\" needs [engines.x.run] with the docker words",
                    ));
                }
            }
            DriverKind::Compose if e.compose.is_none() => v.push(Issue::err(
                format!("{p}.compose"),
                "driver = \"compose\" needs compose = { project, file, service, container }",
            )),
            DriverKind::Systemd if e.systemd.is_none() => v.push(Issue::err(
                format!("{p}.systemd"),
                "driver = \"systemd\" needs systemd = { unit }",
            )),
            DriverKind::Process if e.process.is_none() => v.push(Issue::err(
                format!("{p}.process"),
                "driver = \"process\" needs process = { command }",
            )),
            DriverKind::External => {
                for card in e.port.cards() {
                    if c.cards
                        .get(card)
                        .is_some_and(|cd| cd.managed && !cd.is_cpu())
                    {
                        v.push(Issue::warn(
                            format!("{p}.port.{card}"),
                            format!("an external engine on managed card `{card}`: the router never observes it, so keep other engines off this card (engines = {{ llm = [] }})"),
                        ));
                    }
                }
            }
            DriverKind::Package => match &e.package {
                None => v.push(Issue::err(
                    format!("{p}.package"),
                    "driver = \"package\" needs package = { id, version } (an installed package)",
                )),
                Some(pr) if pr.id.is_empty() || pr.version.is_empty() => v.push(Issue::err(
                    format!("{p}.package"),
                    "package needs an id and a version",
                )),
                _ => {}
            },
            DriverKind::Template if e.templates.is_none() => v.push(Issue::err(
                format!("{p}.templates"),
                "driver = \"template\" needs templates = { start, stop, status }",
            )),
            _ => {}
        }
        if let Some(b) = &e.default_build
            && !e.builds.contains_key(b)
        {
            v.push(Issue::err(
                format!("{p}.default_build"),
                format!("no build `{b}`"),
            ));
        }
        for peer in &e.restart_if_peer_starts {
            if !c.engines.contains_key(peer) {
                v.push(Issue::err(
                    format!("{p}.restart_if_peer_starts"),
                    format!("no engine `{peer}`"),
                ));
            }
        }
        for (i, h) in e.before_start.iter().enumerate() {
            hook(c, &format!("{p}.before_start.{i}"), h, None, Some(e), v);
        }
        for (i, h) in e.prepare.iter().enumerate() {
            hook(c, &format!("{p}.prepare.{i}"), h, None, Some(e), v);
        }
        let fixed: BTreeSet<&str> = e
            .run
            .as_ref()
            .map(|r| r.fixed.iter().map(String::as_str).collect())
            .unwrap_or_default();
        for (pid, prof) in &e.profiles {
            let pp = format!("{p}.profiles.{}", key(pid));
            if prof.lanes == 0 {
                v.push(Issue::err(
                    format!("{pp}.lanes"),
                    "lanes must be at least 1",
                ));
            }
            if let (Some(ctx), Some(max)) = (prof.ctx, e.max_context)
                && ctx > max
            {
                v.push(Issue::err(
                    format!("{pp}.ctx"),
                    format!("ctx {ctx} is over the engine's max_context {max}"),
                ));
            }
            if let Some(b) = &prof.build
                && !e.builds.contains_key(b)
            {
                v.push(Issue::err(
                    format!("{pp}.build"),
                    format!("engine `{id}` has no build `{b}`"),
                ));
            }
            for k in prof.options.keys() {
                if fixed.contains(k.as_str()) {
                    v.push(Issue::err(
                        format!("{pp}.options.{}", key(k)),
                        format!("`{k}` is fixed by the engine and cannot be set by a profile"),
                    ));
                }
            }
        }
    }
}

fn models(c: &ControlConfig, v: &mut Vec<Issue>) {
    for (mid, m) in &c.models {
        let mp = format!("models.{}", key(mid));
        let order = super::caps::engine_order(c, m);
        if let Some(pr) = &m.primary
            && !order.contains(pr)
        {
            v.push(Issue::warn(
                format!("{mp}.primary"),
                format!(
                    "`{pr}` can't run it now (it can: {}); the router falls back to the others",
                    if order.is_empty() {
                        "none".to_string()
                    } else {
                        order.join(", ")
                    }
                ),
            ));
        }
        for (f, list) in [
            ("prefer", &m.prefer),
            ("allow", &m.allow),
            ("deny", &m.deny),
        ] {
            for e in list {
                if !c.engines.contains_key(e) {
                    v.push(Issue::warn(
                        format!("{mp}.{f}"),
                        format!("no engine `{e}` (yet)"),
                    ));
                }
            }
        }
        // D153: components, what a model needs, other names
        if let Some(r) = &m.role {
            if super::schema::component_role(r).is_none() {
                v.push(Issue::err(
                    format!("{mp}.role"),
                    format!(
                        "`{r}` is not a component role ({})",
                        super::schema::COMPONENT_ROLES
                            .iter()
                            .map(|x| x.id)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                ));
            }
            if !matches!(
                m.kind(),
                super::schema::ModelKind::Image | super::schema::ModelKind::Video
            ) {
                v.push(Issue::err(
                    format!("{mp}.role"),
                    "only image and video models are components (kind = \"image\" or \"video\")",
                ));
            }
        }
        for n in &m.needs {
            match c.models.get(n) {
                None => v.push(Issue::err(format!("{mp}.needs"), format!("no model `{n}`"))),
                Some(x) if x.role.is_none() => v.push(Issue::err(
                    format!("{mp}.needs"),
                    format!("`{n}` is not a component (give it a role)"),
                )),
                _ if n == mid => v.push(Issue::err(
                    format!("{mp}.needs"),
                    "a model cannot need itself",
                )),
                _ => {}
            }
        }
        for a in &m.aliases {
            if c.models.contains_key(a) || c.routes.contains_key(a) {
                v.push(Issue::err(
                    format!("{mp}.aliases"),
                    format!("`{a}` is already a model or route name"),
                ));
            }
            if let Some((other, _)) = c
                .models
                .iter()
                .find(|(o, x)| *o != mid && x.aliases.contains(a))
            {
                v.push(Issue::err(
                    format!("{mp}.aliases"),
                    format!("`{a}` is also an alias of `{other}`"),
                ));
            }
        }
        for sv in m.servers.iter().flatten() {
            if !c.servers.contains_key(sv) {
                v.push(Issue::err(
                    format!("{mp}.servers"),
                    format!("no server `{sv}`"),
                ));
            }
        }

        for (eid, a) in &m.artifacts {
            let p = format!("models.{}.artifacts.{}", key(mid), key(eid));
            let Some(e) = c.engines.get(eid) else {
                // D152: a file named for an engine not set up (yet); other engines may run it
                v.push(Issue::warn(
                    &p,
                    format!("no engine `{eid}` (its launch settings are kept)"),
                ));
                continue;
            };
            if a.stage.is_some() {
                stage(c, mid, m, eid, e, &p, v);
            }
            for prof in &a.profiles {
                if !e.profiles.contains_key(prof) {
                    v.push(Issue::err(
                        format!("{p}.profiles"),
                        format!("engine `{eid}` has no profile `{prof}`"),
                    ));
                }
            }
            let fixed: BTreeSet<&str> = e
                .run
                .as_ref()
                .map(|r| r.fixed.iter().map(String::as_str).collect())
                .unwrap_or_default();
            for k in a.options.keys() {
                if fixed.contains(k.as_str()) {
                    v.push(Issue::err(
                        format!("{p}.options.{}", key(k)),
                        format!("`{k}` is fixed by the engine"),
                    ));
                }
            }
        }
    }
}

fn layouts(c: &ControlConfig, v: &mut Vec<Issue>) {
    let mut alias_owner: HashMap<&str, &str> = HashMap::new();
    for (lid, l) in &c.layouts {
        let p = format!("layouts.{}", key(lid));
        let mut first = true;
        let mut ports: BTreeMap<(String, u16), String> = BTreeMap::new();
        let mut servers_seen = BTreeSet::new();
        for (card_id, lc) in &l.cards {
            let cp = format!("{p}.cards.{}", key(card_id));
            let Some(card) = c.cards.get(card_id) else {
                v.push(Issue::err(&cp, format!("no card `{card_id}`")));
                continue;
            };
            servers_seen.insert(card.server.clone());
            if !card.managed && !matches!(lc, LayoutCard::Word(w) if w == "off") {
                v.push(Issue::err(
                    &cp,
                    format!("card `{card_id}` is not managed (managed = false)"),
                ));
            }
            match lc {
                LayoutCard::Word(w) if w == "off" => {}
                LayoutCard::Word(w) if w == "same" => {
                    if first {
                        v.push(Issue::err(&cp, "\"same\" needs an earlier card to copy"));
                    }
                }
                LayoutCard::Word(w) if w == "held" => {
                    let holder = c.resolve_cards(l).into_iter().find(|(k, s)| {
                        k != card_id
                            && s.as_ref()
                                .is_some_and(|s| s.devices.iter().any(|d| d == card_id))
                    });
                    if holder.is_none() {
                        v.push(Issue::err(
                            &cp,
                            "\"held\": no other card of the layout lists this card in its `devices`",
                        ));
                    }
                }
                LayoutCard::Word(w) => v.push(Issue::err(
                    &cp,
                    format!(
                        "{w:?}: use \"off\", \"same\", \"held\" or {{ engine, profile, model }}"
                    ),
                )),
                LayoutCard::Roles(r) if r.is_empty() => {
                    v.push(Issue::err(&cp, "no roles: use \"off\" for an empty card"))
                }
                LayoutCard::Spec(_) | LayoutCard::Roles(_) => {}
            }
            first = false;
        }
        // One instance over several cards: its own card first, then cards of the same server
        // that are "held" in this layout (and nothing else's).
        for (card_id, spec) in c.resolve_cards(l) {
            let Some(s) = spec.filter(|s| !s.devices.is_empty()) else {
                continue;
            };
            let cp = format!("{p}.cards.{}.devices", key(&card_id));
            if s.devices.first() != Some(&card_id) {
                v.push(Issue::err(
                    &cp,
                    format!("must start with its own card `{card_id}`"),
                ));
            }
            let server = c.cards.get(&card_id).map(|x| x.server.clone());
            let mut seen = BTreeSet::new();
            for d in &s.devices {
                if !seen.insert(d.clone()) {
                    v.push(Issue::err(&cp, format!("card `{d}` is listed twice")));
                    continue;
                }
                let Some(dc) = c.cards.get(d) else {
                    v.push(Issue::err(&cp, format!("no card `{d}`")));
                    continue;
                };
                if Some(&dc.server) != server.as_ref() {
                    v.push(Issue::err(&cp, format!("card `{d}` is on another server")));
                }
                if !dc.managed || dc.is_cpu() {
                    v.push(Issue::err(
                        &cp,
                        format!("card `{d}` is not a managed GPU card"),
                    ));
                }
                if *d != card_id
                    && !matches!(l.cards.get(d), Some(LayoutCard::Word(w)) if w == "held")
                {
                    v.push(Issue::err(
                        &cp,
                        format!("card `{d}` must be \"held\" in this layout"),
                    ));
                }
            }
        }
        for (card_id, spec) in c.resolve_cards(l) {
            let Some(card) = c.cards.get(&card_id) else {
                continue;
            };
            let cp = format!("{p}.cards.{}", key(&card_id));
            // A list of roles is checked role by role (LAYOUTS-V2.md 3).
            if matches!(written_card(l, &card_id), Some(LayoutCard::Roles(_))) {
                check_roles(c, l, &card_id, card, &cp, &mut ports, v);
                continue;
            }
            let Some(s) = spec else { continue };
            let Some(e) = c.engines.get(&s.engine) else {
                v.push(Issue::err(
                    format!("{cp}.engine"),
                    format!("no engine `{}`", s.engine),
                ));
                continue;
            };
            let prof = e.profiles.get(&s.profile);
            if prof.is_none() {
                v.push(Issue::err(
                    format!("{cp}.profile"),
                    format!("engine `{}` has no profile `{}`", s.engine, s.profile),
                ));
            }
            let art = c
                .models
                .get(&s.model)
                .and_then(|m| super::caps::artifact_for(c, m, &s.engine));
            match (c.models.get(&s.model), art) {
                (None, _) => v.push(Issue::err(
                    format!("{cp}.model"),
                    format!("no model `{}`", s.model),
                )),
                (Some(_), None) => v.push(Issue::err(
                    format!("{cp}.model"),
                    format!(
                        "model `{}` has no artifact for engine `{}`",
                        s.model, s.engine
                    ),
                )),
                (Some(_), Some(a)) => {
                    // (a spanning profile is never a one-card pick, so artifacts leave it out)
                    if !a.profiles.is_empty()
                        && !a.profiles.contains(&s.profile)
                        && s.devices.is_empty()
                    {
                        v.push(Issue::warn(
                            format!("{cp}.profile"),
                            format!(
                                "model `{}` does not list profile `{}` as fitting",
                                s.model, s.profile
                            ),
                        ));
                    }
                }
            }
            match e.port.get(&card_id) {
                None => v.push(Issue::err(
                    format!("{cp}.engine"),
                    format!("engine `{}` has no port for card `{card_id}`", s.engine),
                )),
                Some(port) => {
                    if let Some(other) = ports.insert((card.server.clone(), *port), card_id.clone())
                    {
                        v.push(Issue::err(
                            &cp,
                            format!(
                                "port {port} on server `{}` is also used by card `{other}`",
                                card.server
                            ),
                        ));
                    }
                }
            }
            fit_one(c, l, &card_id, &s, prof, art, None, &cp, v);
        }
        for a in &l.aliases {
            if let Some(o) = alias_owner.insert(a, lid) {
                v.push(Issue::err(
                    format!("{p}.aliases"),
                    format!("alias `{a}` is also used by layout `{o}`"),
                ));
            }
            if c.layouts.contains_key(a) {
                v.push(Issue::err(
                    format!("{p}.aliases"),
                    format!("alias `{a}` is the name of a layout"),
                ));
            }
        }
    }
    // Container names unique per server across engines (a name template that does not include
    // the card would make two cards fight over one container).
    for (eid, e) in &c.engines {
        if let Some(t) = &e.container
            && !t.contains("{card")
            && e.driver == DriverKind::Docker
        {
            v.push(Issue::err(
                format!("engines.{}.container", key(eid)),
                "the container name must include {card} or {card_lc} (one container per card)",
            ));
        }
    }
}

/// Does one instance of `engine` serve several models side by side (ComfyUI loads what each
/// workflow asks for)? Only such an engine may appear twice on one card: any other runs once
/// per card, on the card's one port.
fn one_instance_serves_many(c: &ControlConfig, engine: &str) -> bool {
    super::caps::caps(c, engine).base.as_deref() == Some("comfyui")
}

/// What a process holds outside its cap (CUDA context, cuBLAS), counted once per role on a
/// shared card; the card's `reserve_gib` is counted once per card (LAYOUTS-V2-VRAM-SURVEY.md
/// 4.3). A standing engine's `memory_gib` is measured, so it already includes it.
pub const CUDA_CONTEXT_GIB: f64 = 0.5;

/// A card written as a list of roles (LAYOUTS-V2.md 3): each role on its own, then the card.
/// Over budget only warns (decided): the switch tries, and a role that fails to start rolls
/// back like any failed switch.
fn check_roles(
    c: &ControlConfig,
    l: &Layout,
    card_id: &str,
    card: &Card,
    cp: &str,
    ports: &mut BTreeMap<(String, u16), String>,
    v: &mut Vec<Issue>,
) {
    let roles = c.card_roles(l, card_id);
    let listed: Vec<&CardRole> = roles.iter().filter(|r| r.index.is_some()).collect();
    let several = listed.len() > 1;
    let switchable = listed.iter().filter(|r| !r.keep).count();
    // (role, need in GiB when it can be told)
    let mut needs: Vec<(String, Option<f64>)> = Vec::new();
    let mut engines_seen: Vec<(&str, usize)> = Vec::new();
    for r in &listed {
        let i = r.index.unwrap_or_default();
        let rp = format!("{cp}.{i}");
        let s = &r.spec;
        let what = format!("{} ({})", r.role.as_str(), s.engine);
        let Some(e) = c.engines.get(&s.engine) else {
            v.push(Issue::err(
                format!("{rp}.engine"),
                format!("no engine `{}`", s.engine),
            ));
            needs.push((what, r.vram_gib));
            continue;
        };
        if let Some((_, j)) = engines_seen.iter().find(|(x, _)| *x == s.engine)
            && !one_instance_serves_many(c, &s.engine)
        {
            v.push(Issue::err(
                format!("{rp}.engine"),
                format!(
                    "engine `{}` is already role {j} of this card: an engine runs once per card \
                     (only one that serves several models from one instance, such as ComfyUI, \
                     may take two roles)",
                    s.engine
                ),
            ));
        }
        engines_seen.push((&s.engine, i));
        if r.keep && !s.devices.is_empty() {
            v.push(Issue::err(
                format!("{rp}.devices"),
                "a kept role runs on its own card",
            ));
        }
        if several && !s.devices.is_empty() {
            v.push(Issue::err(
                format!("{rp}.devices"),
                "an instance over several cards is the only role on its card",
            ));
        }
        if r.keep && !e.is_standing() {
            v.push(Issue::warn(
                &rp,
                format!(
                    "engine `{}` is not standing, so nothing starts this kept role yet: a switch \
                     leaves it alone (role-by-role switching arrives in phase 2)",
                    s.engine
                ),
            ));
        }
        // the profile: needed by a role a switch starts
        let prof = e.profiles.get(&s.profile);
        // (an engine with no profiles at all, such as ComfyUI, gets its settings elsewhere;
        // on a card a switch refuses until phase 2 it needs none here)
        let profileless_ok = e.profiles.is_empty() && switchable > 1;
        if !r.keep && !profileless_ok {
            if s.profile.is_empty() {
                v.push(Issue::err(
                    format!("{rp}.profile"),
                    format!(
                        "no profile named, and none to default to (the model names no \
                         default_profile and engine `{}` has {} profiles)",
                        s.engine,
                        e.profiles.len()
                    ),
                ));
            } else if prof.is_none() {
                v.push(Issue::err(
                    format!("{rp}.profile"),
                    format!("engine `{}` has no profile `{}`", s.engine, s.profile),
                ));
            }
        }
        // the model
        let mut art = None;
        if s.model.is_empty() {
            if !(r.keep && e.is_standing()) {
                v.push(Issue::err(
                    format!("{rp}.model"),
                    "a role names its model (only a kept role on a standing engine may leave it out)",
                ));
            }
        } else {
            match c.models.get(&s.model) {
                None => v.push(Issue::err(
                    format!("{rp}.model"),
                    format!("no model `{}`", s.model),
                )),
                Some(m) => {
                    if m.kind() != r.role {
                        v.push(Issue::err(
                            format!("{rp}.role"),
                            format!(
                                "model `{}` is {}, not {}",
                                s.model,
                                m.kind().as_str(),
                                r.role.as_str()
                            ),
                        ));
                    }
                    art = super::caps::artifact_for(c, m, &s.engine);
                    if art.is_none() {
                        v.push(Issue::err(
                            format!("{rp}.model"),
                            format!(
                                "model `{}` has no artifact for engine `{}`",
                                s.model, s.engine
                            ),
                        ));
                    }
                }
            }
        }
        if !super::caps::runs_kind(c, &s.engine, r.role) {
            v.push(Issue::warn(
                format!("{rp}.role"),
                format!(
                    "engine `{}` is not known to run {} models",
                    s.engine,
                    r.role.as_str()
                ),
            ));
        }
        if card.engines.is_some() && !super::inventory::card_allows(c, card_id, r.role, &s.engine) {
            v.push(Issue::warn(
                format!("{rp}.engine"),
                format!(
                    "card `{card_id}` does not allow engine `{}` for {} (cards.{card_id}.allowed)",
                    s.engine,
                    r.role.as_str()
                ),
            ));
        }
        match e.port.get(card_id) {
            None => v.push(Issue::err(
                format!("{rp}.engine"),
                format!("engine `{}` has no port for card `{card_id}`", s.engine),
            )),
            Some(port) if !r.keep => {
                let first_on_card =
                    engines_seen.iter().filter(|(x, _)| *x == s.engine).count() == 1;
                if first_on_card
                    && let Some(other) =
                        ports.insert((card.server.clone(), *port), card_id.to_string())
                {
                    v.push(Issue::err(
                        &rp,
                        format!(
                            "port {port} on server `{}` is also used by card `{other}`",
                            card.server
                        ),
                    ));
                }
            }
            Some(_) => {}
        }
        // what it needs: its cap, else model + profile
        let need = r
            .vram_gib
            .or_else(|| art.map(|a| a.vram_gib + prof.map(|p| p.vram_gib).unwrap_or(0.0)));
        if !several && !r.keep {
            // one role: as a one-role spec (an error unless the layout says force)
            fit_one(c, l, card_id, s, prof, art, r.vram_gib, cp, v);
        }
        // + the CUDA context and libraries each process carries beside its cap
        needs.push((what, need.map(|n| n + CUDA_CONTEXT_GIB)));
    }
    if !several {
        return;
    }
    let open: Vec<&str> = listed
        .iter()
        .filter(|r| r.vram_gib.is_none())
        .map(|r| r.role.as_str())
        .collect();
    if open.len() > 1 {
        v.push(Issue::warn(
            cp,
            format!(
                "roles {} set no vram_gib: the card's memory can't be split between them",
                open.join(", ")
            ),
        ));
    }
    // Engines that can't be held to a cap (LAYOUTS-V2-VRAM-SURVEY.md 4.3): one such role per
    // card at most, and it starts last.
    let uncapped: Vec<&CardRole> = roles
        .iter()
        .filter(|r| {
            c.engines
                .get(&r.spec.engine)
                .is_some_and(|e| !e.capped_by(r.vram_gib))
        })
        .collect();
    let name = |r: &CardRole| format!("{} ({})", r.role.as_str(), r.spec.engine);
    // (decided: an error, as two such engines OOM each other; `force = true` lets it through)
    if uncapped.len() > 1 {
        let msg = format!(
            "{} can't be capped (engine vram_cap none or unset, or fills-free with no \
             vram_gib): on one card they take each other's room",
            uncapped
                .iter()
                .map(|r| name(r))
                .collect::<Vec<_>>()
                .join(", ")
        );
        v.push(if l.force {
            Issue::warn(cp, format!("{msg}; allowed by force = true"))
        } else {
            Issue::err(cp, msg)
        });
    }
    for r in &uncapped {
        if !r.start_last {
            let p = match r.index {
                Some(i) => format!("{cp}.{i}"),
                None => cp.to_string(),
            };
            v.push(Issue::warn(
                p,
                format!(
                    "{} can't be capped and shares the card: mark it start_last = true so it \
                     takes what the others leave",
                    name(r)
                ),
            ));
        }
    }
    if listed.iter().filter(|r| r.start_last).count() > 1 {
        v.push(Issue::warn(cp, "more than one role is marked start_last"));
    }
    for r in roles.iter().filter(|r| r.standing) {
        needs.push((
            format!("{} (standing {})", r.role.as_str(), r.spec.engine),
            r.vram_gib,
        ));
    }
    let Some(have) = card.memory_gib().map(|m| m - card.reserve_gib) else {
        return;
    };
    let total: f64 = needs.iter().filter_map(|(_, n)| *n).sum();
    if total > have + 1e-9 {
        let parts: Vec<String> = needs
            .iter()
            .filter_map(|(w, n)| n.map(|n| format!("{w} {n:.1}")))
            .collect();
        v.push(Issue::warn(
            cp,
            format!(
                "the roles need {total:.1} GiB together ({}) but card `{card_id}` has {have:.1} GiB \
                 ({:.1} - {:.1} reserve); allowed: a switch tries, and a role that fails to start \
                 rolls back",
                parts.join(" + "),
                card.memory_gib().unwrap_or_default(),
                card.reserve_gib
            ),
        ));
    }
}

/// One instance's fit: artifact + profile (or the role's `cap`) <= the memory of every card it
/// runs over (its `devices`, held cards included), each less its reserve and its standing
/// engines. Over is an error unless the layout says `force = true`. An instance over several
/// cards that fits their sum but not an even share on one of them only warns: an engine that
/// splits by layer (sFNX, llama.cpp) puts more on the roomier card; one that splits evenly
/// (tensor parallel) would not fit.
#[allow(clippy::too_many_arguments)]
fn fit_one(
    c: &ControlConfig,
    l: &Layout,
    card_id: &str,
    s: &CardSpec,
    prof: Option<&EngineProfile>,
    art: Option<&Artifact>,
    cap: Option<f64>,
    cp: &str,
    v: &mut Vec<Issue>,
) {
    let (Some(prof), Some(a)) = (prof, art) else {
        return;
    };
    let Some(room) = c.span_room(card_id, s, None) else {
        return;
    };
    let need = cap.unwrap_or(a.vram_gib + prof.vram_gib);
    let what = match cap {
        Some(_) => "its vram_gib".to_string(),
        None => format!("model {:.1} + profile {:.1}", a.vram_gib, prof.vram_gib),
    };
    if need > room.have + 1e-9 {
        let msg = if room.spans() {
            let parts: Vec<String> = room
                .cards
                .iter()
                .map(|d| {
                    let standing = if d.standing > 0.0 {
                        format!(" - {:.1} standing", d.standing)
                    } else {
                        String::new()
                    };
                    format!(
                        "{} {:.1} ({:.1} - {:.1} reserve{standing})",
                        d.id, d.have, d.size, d.reserve
                    )
                })
                .collect();
            format!(
                "needs {need:.1} GiB ({what}) but cards {} have {:.1} GiB together ({})",
                room.label(),
                room.have,
                parts.join(" + ")
            )
        } else {
            let d = &room.cards[0];
            format!(
                "needs {need:.1} GiB ({what}) but card `{}` has {:.1} GiB ({:.1} - {:.1} reserve)",
                d.id, d.have, d.size, d.reserve
            )
        };
        v.push(if l.force {
            Issue::warn(cp, format!("{msg}; allowed by force = true"))
        } else {
            Issue::err(cp, msg)
        });
        return;
    }
    if room.spans() {
        let share = need / room.cards.len() as f64;
        for d in room.cards.iter().filter(|d| share > d.have + 1e-9) {
            v.push(Issue::warn(
                cp,
                format!(
                    "fits over {} ({need:.1} of {:.1} GiB), but an even share ({share:.1} GiB) is \
                     more than card `{}` has ({:.1} GiB): fine for an engine that splits by layer, \
                     too much for one that splits evenly (tensor parallel)",
                    room.label(),
                    room.have,
                    d.id,
                    d.have
                ),
            ));
        }
    }
}

fn principal_access_ok(a: &str) -> bool {
    matches!(a, "users" | "admins" | "anonymous")
        || a.strip_prefix("keys:").is_some_and(|k| !k.is_empty())
}

fn routes(c: &ControlConfig, v: &mut Vec<Issue>) {
    if !principal_access_ok(&c.route_defaults.access) {
        v.push(Issue::err(
            "route_defaults.access",
            "users | admins | anonymous | keys:<list>",
        ));
    }
    let mut lower: HashMap<String, &str> = HashMap::new();
    let mut reachable = false;
    for (name, r) in &c.routes {
        let p = format!("routes.{}", key(name));
        if let Some(o) = lower.insert(name.to_lowercase(), name) {
            v.push(Issue::err(
                &p,
                format!("route names are case-insensitive: clashes with `{o}`"),
            ));
        }
        if let Some(a) = &r.access
            && !principal_access_ok(a)
        {
            v.push(Issue::err(
                format!("{p}.access"),
                "users | admins | anonymous | keys:<list>",
            ));
        }
        let access = r.access.as_deref().unwrap_or(&c.route_defaults.access);
        if !r.hidden && matches!(access, "users" | "anonymous") {
            reachable = true;
        }
        match (&r.same_as, r.targets.is_empty()) {
            (Some(s), _) => {
                if !r.targets.is_empty() {
                    v.push(Issue::err(&p, "`same_as` and `targets` exclude each other"));
                }
                // Follow the chain; refuse cycles and dangling names.
                let mut seen = BTreeSet::from([name.as_str()]);
                let mut cur = s.as_str();
                loop {
                    let Some(next) = c.routes.get(cur) else {
                        v.push(Issue::err(
                            format!("{p}.same_as"),
                            format!("no route `{cur}`"),
                        ));
                        break;
                    };
                    if !seen.insert(cur) {
                        v.push(Issue::err(
                            format!("{p}.same_as"),
                            format!("`same_as` cycle through `{cur}`"),
                        ));
                        break;
                    }
                    match &next.same_as {
                        Some(n) => cur = n,
                        None => break,
                    }
                }
            }
            (None, true) => v.push(Issue::err(&p, "a route needs `targets` or `same_as`")),
            (None, false) => {}
        }
        let mut only_models = !r.targets.is_empty();
        for (i, t) in r.targets.iter().enumerate() {
            let tp = format!("{p}.targets.{i}");
            let kinds = [
                t.pool.is_some(),
                t.card.is_some(),
                t.upstream.is_some(),
                t.model.is_some() && t.upstream.is_none(),
            ];
            if kinds.iter().filter(|x| **x).count() != 1 {
                v.push(Issue::err(&tp, "a target is exactly one of { pool }, { card }, { model } or { upstream, model }"));
                continue;
            }
            if t.model.is_none() || t.upstream.is_some() {
                only_models = false;
            }
            if let Some(pool) = &t.pool
                && pool != "live"
            {
                v.push(Issue::err(
                    format!("{tp}.pool"),
                    "the only pool is \"live\"",
                ));
            }
            if let Some(e) = &t.engine
                && !c.engines.contains_key(e)
            {
                v.push(Issue::err(
                    format!("{tp}.engine"),
                    format!("no engine `{e}`"),
                ));
            }
            if let Some(card) = &t.card
                && !c.cards.contains_key(card)
            {
                v.push(Issue::err(
                    format!("{tp}.card"),
                    format!("no card `{card}`"),
                ));
            }
            match (&t.upstream, &t.model) {
                (Some(u), m) => {
                    if !c.upstreams.contains_key(u) {
                        v.push(Issue::err(
                            format!("{tp}.upstream"),
                            format!("no upstream `{u}`"),
                        ));
                    }
                    if m.is_none() {
                        v.push(Issue::err(
                            &tp,
                            "an upstream target needs the `model` id the upstream expects",
                        ));
                    }
                }
                (None, Some(m)) if !c.models.contains_key(m) => v.push(Issue::err(
                    format!("{tp}.model"),
                    format!("no catalog model `{m}`"),
                )),
                _ => {}
            }
        }
        if r.targets.first().is_some_and(|t| t.fallback) {
            v.push(Issue::warn(
                format!("{p}.targets.0.fallback"),
                "the first target is never a fallback",
            ));
        }
        let cold = r.cold.unwrap_or(c.route_defaults.cold);
        for f in &r.fallback {
            if !c.routes.contains_key(f) {
                v.push(Issue::err(
                    format!("{p}.fallback"),
                    format!("no route `{f}`"),
                ));
            } else if f == name {
                v.push(Issue::err(
                    format!("{p}.fallback"),
                    "a route cannot fall back to itself",
                ));
            }
        }
        if cold == ColdPolicy::Fallback && r.fallback.is_empty() {
            v.push(Issue::err(
                format!("{p}.cold"),
                "cold = \"fallback\" needs `fallback = [routes…]`",
            ));
        }
        // Safety: generic and pinned names never switch (7.2, 7.4).
        if cold == ColdPolicy::OnDemand {
            if !only_models {
                v.push(Issue::err(
                    format!("{p}.cold"),
                    "on_demand is only allowed on routes whose targets are all catalog models (never pool, card or upstream targets)",
                ));
            }
            let od = r.on_demand.clone().unwrap_or_default();
            // D152: `layout_from = "auto"` lets the router place it (any allowed card, the
            // model's engines); `pick` and `cards` are then optional pins.
            let auto = od.layout_from == "auto";
            if !auto && od.layout_from != "pick" {
                v.push(Issue::err(
                    format!("{p}.on_demand.layout_from"),
                    "layout_from is \"pick\" (a fixed engine) or \"auto\" (the router places it)",
                ));
            }
            if auto
                && let Some(m) = r.targets.iter().find_map(|t| t.model.as_deref())
                && c.models.contains_key(m)
                && !super::inventory::place(c, m, &super::inventory::Pin::of(Some(&od)))
                    .iter()
                    .any(|o| o.ok)
            {
                v.push(Issue::warn(
                    format!("{p}.on_demand"),
                    format!("no card can run `{m}` now (its engines, the cards' allowed engines, files or VRAM): requests for it will be refused"),
                ));
            }
            if od.cards.is_empty() && !auto {
                v.push(Issue::err(
                    format!("{p}.on_demand.cards"),
                    "list the cards an on-demand switch may use",
                ));
            }
            for card in &od.cards {
                match c.cards.get(card) {
                    None => v.push(Issue::err(
                        format!("{p}.on_demand.cards"),
                        format!("no card `{card}`"),
                    )),
                    Some(cd) if !cd.managed || !cd.on_demand => v.push(Issue::err(
                        format!("{p}.on_demand.cards"),
                        format!("card `{card}` must be managed with on_demand = true"),
                    )),
                    _ => {}
                }
            }
            match &od.pick {
                None if auto => {}
                None => v.push(Issue::err(
                    format!("{p}.on_demand.pick"),
                    "on-demand needs pick = { engine, profile }",
                )),
                Some(pk) => {
                    let e = c.engines.get(&pk.engine);
                    if e.is_none() {
                        v.push(Issue::err(
                            format!("{p}.on_demand.pick.engine"),
                            format!("no engine `{}`", pk.engine),
                        ));
                    }
                    if let (Some(e), Some(pr)) = (e, &pk.profile)
                        && !e.profiles.contains_key(pr)
                    {
                        v.push(Issue::err(
                            format!("{p}.on_demand.pick.profile"),
                            format!("engine `{}` has no profile `{pr}`", pk.engine),
                        ));
                    }
                }
            }
            let sw = od.access.as_deref().unwrap_or("admins");
            if matches!(sw, "users" | "anonymous") && !r.allow_user_switch {
                v.push(Issue::err(
                    format!("{p}.on_demand.access"),
                    "users may only cause switches when the route sets allow_user_switch = true; anonymous callers never switch",
                ));
            }
            if sw == "anonymous" {
                v.push(Issue::err(
                    format!("{p}.on_demand.access"),
                    "anonymous callers never switch",
                ));
            }
        } else if r.on_demand.is_some() {
            v.push(Issue::warn(
                format!("{p}.on_demand"),
                "ignored unless cold = \"on_demand\"",
            ));
        }
    }
    // Route names may not collide with other models' served ids unless same_as says so.
    let routes_lc: HashMap<String, &String> =
        c.routes.keys().map(|k| (k.to_lowercase(), k)).collect();
    for (mid, m) in &c.models {
        for a in m.artifacts.values() {
            if let Some(sid) = &a.served_id
                && let Some(rn) = routes_lc.get(&sid.to_lowercase())
            {
                let r = &c.routes[*rn];
                let points_here = r
                    .targets
                    .iter()
                    .any(|t| t.model.as_deref() == Some(mid.as_str()) && t.upstream.is_none())
                    || r.same_as.is_some()
                    || r.targets
                        .iter()
                        .any(|t| t.pool.is_some() || t.card.is_some());
                if !points_here {
                    v.push(Issue::err(
                        format!("routes.{}", key(rn)),
                        format!(
                            "route name is model `{mid}`'s served id but targets something else"
                        ),
                    ));
                }
            }
        }
    }
    if !c.routes.is_empty() && !reachable {
        v.push(Issue::err(
            "routes",
            "no route is reachable by users (access = \"users\" and not hidden)",
        ));
    }
}

fn upstreams(c: &ControlConfig, v: &mut Vec<Issue>) {
    for (id, u) in &c.upstreams {
        let p = format!("upstreams.{}", key(id));
        if u.kind == UpstreamKind::Bridge {
            if u.enabled {
                v.push(Issue::err(
                    format!("{p}.enabled"),
                    "bridge upstreams are reserved (BRIDGE.md 10.3): set enabled = false",
                ));
            }
            continue;
        }
        if !(u.base_url.starts_with("http://") || u.base_url.starts_with("https://")) {
            v.push(Issue::err(
                format!("{p}.base_url"),
                "base_url must be http(s)://…",
            ));
        }
        for (i, k) in u.key.iter().chain(u.keys.iter()).enumerate() {
            secret_ref(
                c,
                &format!(
                    "{p}.key{}",
                    if i == 0 {
                        String::new()
                    } else {
                        format!("s.{}", i - 1)
                    }
                ),
                k,
                v,
            );
        }
        if u.kind == UpstreamKind::Router {
            let fl = u.flavour.as_deref().unwrap_or("abhoth");
            if !matches!(fl, "abhoth" | "litellm") {
                v.push(Issue::err(format!("{p}.flavour"), "abhoth | litellm"));
            }
            if fl == "litellm"
                && u.health_path
                    .as_deref()
                    .is_some_and(|h| h.trim_end_matches('/') == "/health")
            {
                v.push(Issue::err(
                    format!("{p}.health_path"),
                    "never probe LiteLLM's /health: it sends real chats to every deployment (use /health/liveliness)",
                ));
            }
        }
    }
    for (i, b) in c.budgets.iter().enumerate() {
        let p = format!("budgets.{i}");
        let ok = b.scope == "global"
            || ["user:", "key:", "route:"]
                .iter()
                .any(|pre| b.scope.strip_prefix(pre).is_some_and(|r| !r.is_empty()));
        if !ok {
            v.push(Issue::err(
                format!("{p}.scope"),
                "user:<name> | user:* | key:<id> | route:<name> | global",
            ));
        }
        if b.usd.is_some() && !matches!(b.period.as_deref(), Some("day" | "week" | "month")) {
            v.push(Issue::err(
                format!("{p}.period"),
                "a usd budget needs period = day | week | month",
            ));
        }
    }
}

fn hhmm(s: &str) -> bool {
    if s.len() != 5 {
        return false;
    }
    let Some((h, m)) = s.split_once(':') else {
        return false;
    };
    matches!((h.parse::<u32>(), m.parse::<u32>()), (Ok(h), Ok(m)) if h < 24 && m < 60)
}

fn guards(c: &ControlConfig, v: &mut Vec<Issue>) {
    for (id, g) in &c.guards {
        let p = format!("guards.{}", key(id));
        if g.blocks.is_empty() {
            v.push(Issue::warn(format!("{p}.blocks"), "blocks nothing"));
        }
        if let Some(s) = &g.server
            && !c.servers.contains_key(s)
        {
            v.push(Issue::err(
                format!("{p}.server"),
                format!("no server `{s}`"),
            ));
        }
        let host_kind = matches!(
            g.kind,
            GuardKind::Process | GuardKind::JsonFile | GuardKind::FileExists
        );
        if host_kind && g.server.is_none() {
            v.push(Issue::err(
                format!("{p}.server"),
                "this guard kind reads a host: name its server",
            ));
        }
        match g.kind {
            GuardKind::Schedule => {
                if g.windows.is_empty() {
                    v.push(Issue::err(
                        format!("{p}.windows"),
                        "give windows = [\"HH:MM-HH:MM\"]",
                    ));
                }
                for w in &g.windows {
                    let ok = w.split_once('-').is_some_and(|(a, b)| hhmm(a) && hhmm(b));
                    if !ok {
                        v.push(Issue::err(
                            format!("{p}.windows"),
                            format!("{w:?} is not HH:MM-HH:MM"),
                        ));
                    }
                }
            }
            GuardKind::Process if g.matcher.is_none() => v.push(Issue::err(
                format!("{p}.match"),
                "a process guard needs match = { argv_any, … }",
            )),
            GuardKind::JsonFile | GuardKind::FileExists if g.path.is_none() => {
                v.push(Issue::err(format!("{p}.path"), "give the path"))
            }
            GuardKind::Http if g.url.is_none() => {
                v.push(Issue::err(format!("{p}.url"), "give the url"))
            }
            GuardKind::Lease if g.reason.is_none() => v.push(Issue::err(
                format!("{p}.reason"),
                "a lease guard needs the lease reason (bench, video, …)",
            )),
            _ => {}
        }
    }
}

/// Does a string look like a credential rather than a reference? (4.7)
pub fn looks_like_secret(s: &str) -> bool {
    let t = s.trim();
    if t.starts_with("secret:") {
        return false;
    }
    if t.starts_with("sk-") && t.len() >= 20
        || t.starts_with("abk_")
        || t.starts_with("Bearer ")
        || t.starts_with("sk-ant-")
    {
        return true;
    }
    if t.contains("-----BEGIN") {
        return true;
    }
    // A long unbroken base64/hex run (40+), not a path, URL, UUID or hash-pinned host key.
    let long_run = t
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '+' || c == '=' || c == '_'))
        .any(|w| {
            w.len() >= 40
                && w.chars().any(|c| c.is_ascii_digit())
                && w.chars().any(|c| c.is_ascii_alphabetic())
        });
    long_run
        && !t.starts_with("SHA256:")
        && !t.starts_with("ssh-")
        && !t.contains("://")
        && !t.starts_with('/')
}

fn inline_secrets(c: &ControlConfig, v: &mut Vec<Issue>) {
    fn walk(path: &str, val: &Value, v: &mut Vec<Issue>) {
        match val {
            Value::String(s) if s.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\t')) => {
                v.push(Issue::err(path, "control characters are not allowed in config values"))
            }
            Value::String(s) if looks_like_secret(s) => v.push(Issue::err(
                path,
                "this looks like a key or token; put it in a file or env var and reference it as \"secret:<id>\"",
            )),
            Value::Object(m) => {
                for (k, x) in m {
                    walk(&if path.is_empty() { key(k) } else { format!("{path}.{}", key(k)) }, x, v);
                }
            }
            Value::Array(a) => {
                for (i, x) in a.iter().enumerate() {
                    walk(&format!("{path}.{i}"), x, v);
                }
            }
            _ => {}
        }
    }
    if let Ok(val) = serde_json::to_value(c) {
        walk("", &val, v);
    }
}

/// Render every start/stop/status command for every (layout, card): unknown variables,
/// unbalanced braces and bad option values fail here, not at run time.
fn templates(c: &ControlConfig, v: &mut Vec<Issue>) {
    for (sid, s) in &c.servers {
        for (tid, t) in &s.templates {
            if let Err(e) = super::template::variables(t) {
                v.push(Issue::err(
                    format!("servers.{}.templates.{}", key(sid), key(tid)),
                    e.to_string(),
                ));
            }
        }
    }
    if v.iter().any(|i| i.level == Level::Error) {
        return; // references are broken; rendering would only repeat them
    }
    for (lid, l) in &c.layouts {
        for card in l.cards.keys() {
            for r in c.card_roles(l, card).into_iter().filter(|r| {
                // a profile-less engine's role has no start command of its own to render
                !r.keep
                    && !(r.spec.profile.is_empty()
                        && c.engines
                            .get(&r.spec.engine)
                            .is_some_and(|e| e.profiles.is_empty()))
            }) {
                let mut p = format!("layouts.{}.cards.{}", key(lid), key(card));
                if let Some(i) = r.index {
                    p.push_str(&format!(".{i}"));
                }
                if let Err(e) = super::resolve::start_commands_capped(c, card, &r.spec, r.vram_gib)
                {
                    v.push(Issue::err(&p, format!("does not render: {e}")));
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;

/// `[access]` (11.1): CIDRs, the token as a reference to a defined secret.
fn access(c: &ControlConfig, v: &mut Vec<Issue>) {
    for (path, msg) in c.access.problems() {
        v.push(Issue::err(path, msg));
    }
    if let Some(id) = c
        .access
        .accounts_token
        .as_deref()
        .and_then(|t| t.strip_prefix("secret:"))
        && !c.secrets.contains_key(id)
    {
        v.push(Issue::err(
            "access.accounts_token",
            format!("no [secrets] entry named {id}"),
        ));
    }
    if c.control.enabled && c.access.accounts_url.is_none() {
        v.push(Issue::warn(
            "access.accounts_url",
            "no accounts server: every abk_ key is refused and only loopback can administer",
        ));
    }
}
