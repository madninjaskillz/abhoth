//! Layout switches (ROUTER-CONFIG.md 5.3-5.5): plans, the orchestrator with rollback, and job
//! records in layoutctl's shape (`state/jobs/<id>.json`, `history.jsonl`) so the dash keeps
//! reading them.
//!
//! The orchestrator does not run commands itself. It drives two ports:
//! - [`HostOps`]: what a GPU host can do (observe, restore model files, stop once, read GPU
//!   memory, start, health, verify chat, clocks, OOM kills, locks, gpu-power hold). The control
//!   plane implements it with its executors and engine drivers; tests use a fake host with
//!   fault injection.
//! - [`Plane`]: the router's side (slot view and leases, guards, routing commit).
//!
//! The behaviours kept from `layoutctl.py switch` are listed on [`Orchestrator::switch`].

pub mod callers;
pub mod gate;
mod job;
pub mod ondemand_switch;
pub mod plane;
pub mod profiles_shim;
mod run;
pub mod shim_backend;
pub mod wiring;

#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::future::Future;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use job::{CardLoad, FileJobSink, JobRecord, JobSink, MemJobSink, Step, parse_loads};
pub use run::{Orchestrator, SwitchRequest};

use crate::guards::{Action, Block, Caller};
use crate::leases::SlotView;

/// What one card runs. `engine = "off"` means nothing. Two specs are the same layout card when
/// they are equal (layoutctl compares its normalised card dicts the same way).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardSpec {
    pub engine: String,
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub lanes: u32,
    /// Anything else that makes it a different instance (build, options hash, NUMA mems).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub detail: BTreeMap<String, String>,
    /// One instance over several cards (tensor parallel): every card it uses, its own first.
    /// The other cards are off in the spec (they run nothing of their own) but their GPUs are
    /// this instance's. Empty = just its own card.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<String>,
}

impl CardSpec {
    pub fn off() -> Self {
        CardSpec {
            engine: "off".into(),
            profile: String::new(),
            model: String::new(),
            lanes: 0,
            detail: BTreeMap::new(),
            devices: Vec::new(),
        }
    }

    pub fn is_off(&self) -> bool {
        self.engine == "off"
    }

    pub fn new(engine: &str, profile: &str, model: &str, lanes: u32) -> Self {
        CardSpec {
            engine: engine.into(),
            profile: profile.into(),
            model: model.into(),
            lanes,
            detail: BTreeMap::new(),
            devices: Vec::new(),
        }
    }

    /// The cards an instance of this spec on `own` uses: its `devices`, or just `own`.
    pub fn cards_on(&self, own: &str) -> Vec<String> {
        if self.is_off() {
            Vec::new()
        } else if self.devices.is_empty() {
            vec![own.to_string()]
        } else {
            self.devices.clone()
        }
    }

    /// The schema's card spec (engine, profile, model, devices).
    pub fn to_schema(&self) -> crate::control::schema::CardSpec {
        crate::control::schema::CardSpec {
            engine: self.engine.clone(),
            profile: self.profile.clone(),
            model: self.model.clone(),
            devices: self.devices.clone(),
        }
    }
}

/// Card id -> what it runs, for every managed card of one server.
pub type Spec = BTreeMap<String, CardSpec>;

/// The card whose instance holds `card` (lists it in its `devices`), if another one does.
pub fn holder_of(spec: &Spec, card: &str) -> Option<String> {
    spec.iter()
        .find(|(c, s)| c.as_str() != card && s.cards_on(c).iter().any(|d| d == card))
        .map(|(c, _)| c.clone())
}

/// Cards a spec gives to two things at once: a card that runs its own instance (or is held
/// twice) while another card's instance spans it. Empty when the spec is consistent.
pub fn overlaps(spec: &Spec) -> Vec<String> {
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    let mut bad = Vec::new();
    for (c, s) in spec {
        for d in s.cards_on(c) {
            if let Some(o) = seen.insert(d.clone(), c.clone()) {
                bad.push(format!("card {d} is used by both {o} and {c}"));
            }
        }
    }
    bad
}

/// What the host runs now.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Observed {
    pub spec: Spec,
    /// Card -> compute holders on its GPU UUID that are not layout instances (refuse a switch
    /// that changes the card).
    pub foreign: BTreeMap<String, Vec<String>>,
}

/// Engine health while starting.
#[derive(Debug, Clone, PartialEq)]
pub enum Health {
    Ok,
    NotYet(String),
    /// The process is gone; the log tail (secrets scrubbed) says why.
    Exited(String),
}

/// A host operation that failed (command error, timeout, SSH down).
#[derive(Debug, Clone, PartialEq)]
pub struct HostError(pub String);

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub type HostResult<T> = Result<T, HostError>;

/// Clock reading of one card (6.6).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clocks {
    /// `clocks.max.sm`: what the card may boost to now (capped or locked cards report less).
    pub max_sm_mhz: u32,
}

/// The GPU host, as the orchestrator needs it.
pub trait HostOps: Send + Sync {
    fn observe(&self) -> impl Future<Output = HostResult<Observed>> + Send;
    /// The spec this router last started on `card` (its definition book), if it knows one.
    /// A card that still runs it while the active layout now wants something else changed
    /// by a config edit: that is drift, applied only by an admin (ROUTER-CONFIG.md 4.9).
    fn started_as(&self, _card: &str) -> Option<CardSpec> {
        None
    }
    /// Build present, image present, model files present or restorable, templates render.
    /// `Err` is a refusal text.
    fn preconditions(&self, target: &Spec) -> impl Future<Output = Result<(), String>> + Send;
    /// Copy model files back from the archive (sha256 checked). Returns step messages.
    fn restore_models(
        &self,
        card: &str,
        spec: &CardSpec,
    ) -> impl Future<Output = HostResult<Vec<String>>> + Send;
    /// Copy the files the model keeps in RAM (`stage`, 0.16.81) into the server's RAM stage
    /// area, evicting idle copies that are not in `keep` when room is short; progress lines
    /// ("staging … 12.3 of 21.8 GB") go to `progress`. Returns step messages. Default: nothing
    /// to stage.
    fn stage_models(
        &self,
        _card: &str,
        _spec: &CardSpec,
        _keep: &Spec,
        _progress: tokio::sync::mpsc::UnboundedSender<String>,
    ) -> impl Future<Output = HostResult<Vec<String>>> + Send {
        async { Ok(Vec::new()) }
    }
    /// Take the server's host-wide locks (the old watchdog's) for the job.
    fn lock(&self) -> impl Future<Output = HostResult<()>> + Send;
    fn unlock(&self) -> impl Future<Output = ()> + Send;
    /// One stop attempt (`docker rm -f`, `docker stop -t`, ...): `true` when the instance is
    /// gone. A dying container that is still there (a zombie unpinning memory) answers `false`.
    fn stop_once(
        &self,
        card: &str,
        spec: &CardSpec,
    ) -> impl Future<Output = HostResult<bool>> + Send;
    fn gpu_used_mib(&self, card: &str) -> impl Future<Output = HostResult<u64>> + Send;
    /// `before_start` hooks (NUMA room, json-set). Returns step messages.
    fn before_start(
        &self,
        card: &str,
        spec: &CardSpec,
    ) -> impl Future<Output = HostResult<Vec<String>>> + Send;
    fn start(&self, card: &str, spec: &CardSpec) -> impl Future<Output = HostResult<()>> + Send;
    fn health(&self, card: &str, spec: &CardSpec) -> impl Future<Output = Health> + Send;
    /// The one-token chat, straight to the engine (never through routes).
    fn verify_chat(
        &self,
        card: &str,
        spec: &CardSpec,
    ) -> impl Future<Output = Result<(), String>> + Send;
    fn clocks(&self, card: &str) -> impl Future<Output = HostResult<Clocks>> + Send;
    /// Kernel OOM-kill lines seen so far (`dmesg`).
    fn oom_kills(&self) -> impl Future<Output = HostResult<Vec<String>>> + Send;
    fn gpu_power_hold(&self, secs: u64) -> impl Future<Output = HostResult<()>> + Send;
    fn gpu_power_release(&self) -> impl Future<Output = ()> + Send;
}

/// The router's side of a switch.
pub trait Plane: Send + Sync {
    /// Set the slot view claims see (freeze, withdraw, commit).
    fn set_slots(&self, view: SlotView);
    /// Live leases that refuse a switch of `cards` (incl. leases on unknown cards).
    fn held_on(&self, cards: &[String]) -> Vec<(String, String)>;
    /// What blocks `action` on `cards` now, with fresh guard data.
    fn blocks(&self, action: Action, cards: &[String], caller: &Caller, layout: &str)
    -> Vec<Block>;
    /// Routing: these cards serve nothing new from now on (in-flight requests finish).
    fn withdraw_routes(&self, cards: &[String]);
    /// Routing follows what runs now: `ready` cards are routable, the rest are not.
    fn commit_routes(&self, layout: Option<&str>, spec: &Spec, ready: &[String]);
}

/// Restart rules of one engine kind (5.5).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EngineRules {
    /// Start before the others, one card at a time, each healthy before the next (Strata).
    pub sequential: bool,
    /// Share group: a member that stays restarts after an earlier card of the group restarts
    /// (Strata B maps the arena Strata A fills).
    pub share: Option<String>,
    /// Restart when a peer of these engines (re)starts on the server (ninfer: its pinned host
    /// memory must not take NUMA node 0 before the arena fill).
    pub restart_if_peer_starts: Vec<String>,
    pub start_estimate_seconds: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnMismatch {
    #[default]
    Warn,
    Fail,
}

/// Switch settings of one server.
#[derive(Debug, Clone)]
pub struct SwitchConfig {
    pub server: String,
    /// Managed cards in card order (A, B).
    pub cards: Vec<String>,
    pub engines: BTreeMap<String, EngineRules>,
    /// Slots per card are `{card}{n}` over the lanes.
    pub lease_settle: Duration,
    pub stop_timeout: Duration,
    pub stop_retry_every: Duration,
    pub gpu_free_below_mib: u64,
    pub gpu_free_timeout: Duration,
    pub health_timeout: Duration,
    pub health_every: Duration,
    pub verify_timeout: Duration,
    /// Card -> the SM clock it must be able to reach after a start (A: 1597).
    pub max_sm_mhz: BTreeMap<String, u32>,
    pub clock_mismatch: OnMismatch,
    /// gpu-power hold = the estimate plus this.
    pub hold_extra_seconds: u64,
}

impl SwitchConfig {
    /// layoutctl's timings for `cards`.
    pub fn deepthought_like(cards: &[&str]) -> Self {
        let mut engines = BTreeMap::new();
        engines.insert(
            "strata".to_string(),
            EngineRules {
                sequential: true,
                share: Some("expert-arena".into()),
                restart_if_peer_starts: vec![],
                start_estimate_seconds: 60,
            },
        );
        for e in ["ninfer", "llamacpp"] {
            engines.insert(
                e.to_string(),
                EngineRules {
                    sequential: false,
                    share: None,
                    restart_if_peer_starts: if e == "ninfer" {
                        vec!["strata".into()]
                    } else {
                        vec![]
                    },
                    start_estimate_seconds: 75,
                },
            );
        }
        SwitchConfig {
            server: "deepthought".into(),
            cards: cards.iter().map(|c| c.to_string()).collect(),
            engines,
            lease_settle: Duration::from_millis(1500),
            stop_timeout: Duration::from_secs(120),
            stop_retry_every: Duration::from_secs(3),
            gpu_free_below_mib: 1024,
            gpu_free_timeout: Duration::from_secs(90),
            health_timeout: Duration::from_secs(900),
            health_every: Duration::from_secs(3),
            verify_timeout: Duration::from_secs(180),
            max_sm_mhz: BTreeMap::new(),
            clock_mismatch: OnMismatch::Warn,
            hold_extra_seconds: 120,
        }
    }

    fn rules(&self, engine: &str) -> EngineRules {
        self.engines.get(engine).cloned().unwrap_or_default()
    }
}

/// The cards to stop and start for `cur` -> `target`, in card order (layoutctl `restart_set`,
/// written with the engine rules instead of engine names).
pub fn restart_set(cfg: &SwitchConfig, cur: &Spec, target: &Spec) -> Vec<String> {
    let off = CardSpec::off();
    let get = |s: &'_ Spec, c: &str| s.get(c).cloned().unwrap_or_else(|| off.clone());
    let mut changed: Vec<String> = cfg
        .cards
        .iter()
        .filter(|c| get(cur, c) != get(target, c))
        .cloned()
        .collect();
    // share groups: a stayer restarts when an earlier card of its group restarts
    for (i, c) in cfg.cards.iter().enumerate() {
        if changed.contains(c) {
            continue;
        }
        let t = get(target, c);
        let Some(g) = cfg.rules(&t.engine).share else {
            continue;
        };
        let earlier = cfg.cards[..i].iter().any(|e| {
            changed.contains(e) && cfg.rules(&get(target, e).engine).share.as_ref() == Some(&g)
        });
        if earlier {
            changed.push(c.clone());
        }
    }
    // peers: a stayer restarts when a listed engine (re)starts on the server
    let starting: Vec<String> = changed
        .iter()
        .map(|c| get(target, c).engine)
        .filter(|e| e != "off")
        .collect();
    for c in &cfg.cards {
        if changed.contains(c) {
            continue;
        }
        let t = get(target, c);
        if cfg
            .rules(&t.engine)
            .restart_if_peer_starts
            .iter()
            .any(|p| starting.contains(p))
        {
            changed.push(c.clone());
        }
    }
    let mut out: Vec<String> = cfg
        .cards
        .iter()
        .filter(|c| changed.contains(c))
        .cloned()
        .collect();
    out.dedup();
    out
}

/// Slot names for a spec (`{card}{n}` over each serving card's lanes, card order).
pub fn slot_names(cfg: &SwitchConfig, spec: &Spec) -> Vec<String> {
    let lanes: Vec<(String, u32)> = cfg
        .cards
        .iter()
        .filter_map(|c| {
            spec.get(c)
                .filter(|s| !s.is_off())
                .map(|s| (c.clone(), s.lanes))
        })
        .collect();
    SlotView::from_lanes(&lanes)
}

/// The config's estimate in seconds (no history): sequential starts add up, parallel ones
/// overlap, plus stops. [`estimate_waves`] is the one switches and plans use.
pub fn estimate(cfg: &SwitchConfig, target: &Spec, restart: &[String]) -> u64 {
    let mut seq = 0;
    let mut par = 0;
    for c in restart {
        let Some(t) = target.get(c).filter(|t| !t.is_off()) else {
            continue;
        };
        let r = cfg.rules(&t.engine);
        if r.sequential {
            seq += r.start_estimate_seconds;
        } else {
            par = par.max(r.start_estimate_seconds);
        }
    }
    if restart.is_empty() {
        0
    } else {
        15 + seq + par
    }
}

/// The order a switch restarts its cards in: waves, each a set of cards restarted together,
/// each healthy and answering its test reply before the next wave starts.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Waves {
    pub waves: Vec<Vec<String>>,
    /// Why the moving cards restart all at once when more than one moves (one server spans
    /// them, they share memory, one restarts when the other starts). `None`: one card moves,
    /// or the switch goes card by card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub together: Option<String>,
}

impl Waves {
    /// More than one wave: one card switches while the others keep serving.
    pub fn staggered(&self) -> bool {
        self.waves.len() > 1
    }
}

/// How `cur` -> `target` restarts `moving` (0.16.93). A switch that moves several cards goes
/// **card by card** so chat never goes fully dark: the cards that start something go first,
/// the last card first (B before A: the fast card A keeps serving longest), then the cards
/// that are only stopped. Each card is drained, restarted and answers its test reply before
/// the next one is touched; the others keep serving what they ran.
///
/// All at once (one wave, `together` says why), as before 0.16.93, when the cards can't be
/// apart: one server spans them (tensor parallel), an engine shares memory between cards or
/// starts them in order (Strata's expert arena), or a card restarts because a peer starts.
pub fn plan_waves(cfg: &SwitchConfig, cur: &Spec, target: &Spec, moving: &[String]) -> Waves {
    let one = |why: Option<String>| Waves {
        waves: if moving.is_empty() {
            Vec::new()
        } else {
            vec![moving.to_vec()]
        },
        together: why,
    };
    if moving.len() < 2 {
        return one(None);
    }
    let off = CardSpec::off();
    let get = |s: &'_ Spec, c: &str| s.get(c).cloned().unwrap_or_else(|| off.clone());
    let list = moving.join(" and ");
    // one server over several cards
    for c in moving {
        for s in [cur, target] {
            let x = get(s, c);
            if !x.devices.is_empty() || holder_of(s, c).is_some() {
                return one(Some(format!(
                    "one server spans cards {list} (tensor parallel), so they restart together"
                )));
            }
        }
    }
    // engines that share memory between cards or start them in order
    for c in moving {
        for s in [cur, target] {
            let x = get(s, c);
            if x.is_off() {
                continue;
            }
            let r = cfg.rules(&x.engine);
            if r.share.is_some() || r.sequential {
                return one(Some(format!(
                    "{} shares memory between cards {list} (they start in order), so they restart together",
                    x.engine
                )));
            }
        }
    }
    // a card that restarts when a peer starts
    let starting: Vec<String> = moving
        .iter()
        .map(|c| get(target, c).engine)
        .filter(|e| e != "off")
        .collect();
    for c in moving {
        let x = get(target, c);
        if let Some(p) = cfg
            .rules(&x.engine)
            .restart_if_peer_starts
            .iter()
            .find(|p| starting.contains(p))
        {
            return one(Some(format!(
                "{} restarts when {p} starts, so cards {list} restart together",
                x.engine
            )));
        }
    }
    let order = |starts: bool| -> Vec<Vec<String>> {
        cfg.cards
            .iter()
            .rev()
            .filter(|c| moving.contains(c) && get(target, c).is_off() != starts)
            .map(|c| vec![c.clone()])
            .collect()
    };
    let mut waves = order(true);
    waves.extend(order(false));
    // cards outside the config's card list (none in practice) go last, together
    let rest: Vec<String> = moving
        .iter()
        .filter(|c| !cfg.cards.contains(c))
        .cloned()
        .collect();
    if !rest.is_empty() {
        waves.push(rest);
    }
    Waves {
        waves,
        together: None,
    }
}

/// Where an estimate comes from, best first.
pub const SOURCES: [&str; 4] = ["history", "similar", "engine", "config"];

/// A switch's time, learned from past loads where there are any (0.16.93). Always a guess:
/// the chat says so.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Estimate {
    /// The typical time (the median of the loads it is learned from).
    pub seconds: u64,
    pub low: u64,
    pub high: u64,
    /// Past loads it is learned from (the fewest of any card it restarts); 0 for the config's.
    pub samples: u32,
    /// `history` (these loads on these cards), `similar` (the same model and engine profile on
    /// another card), `engine` (this engine's loads on the card, any model) or `config` (the
    /// engine's `start_estimate_seconds`: nothing timed yet). The weakest of its cards'.
    pub source: String,
    /// The switch goes card by card (longer in all, but some card serves throughout).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub staggered: bool,
}

/// The time of past loads (a card's stop through its test reply), kept by `router.db`.
pub trait LoadHistory: Send + Sync {
    /// The last `n` loads of `spec` on `card`, newest first, in seconds.
    fn recent(&self, card: &str, spec: &CardSpec, n: usize) -> Vec<f64>;
    /// The last `n` loads of `spec` (engine, profile, model) on any other card.
    fn similar(&self, _card: &str, _spec: &CardSpec, _n: usize) -> Vec<f64> {
        Vec::new()
    }
    /// What loads of `engine` on `card` take, whatever the model (a moving average).
    fn engine(&self, _card: &str, _engine: &str) -> Option<f64> {
        None
    }
}

/// How many past loads an estimate looks at.
pub const RECENT_LOADS: usize = 5;
/// Seconds a switch spends before the first stop (lease settle, locks).
pub const SWITCH_OVERHEAD_SECONDS: u64 = 5;
/// Seconds the config's estimate adds for stopping what a card ran.
pub const STOP_SECONDS: u64 = 10;

fn spread(v: &[f64]) -> (u64, u64, u64) {
    let mut s: Vec<f64> = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = if s.len() % 2 == 1 {
        s[s.len() / 2]
    } else {
        (s[s.len() / 2 - 1] + s[s.len() / 2]) / 2.0
    };
    (
        mid.round() as u64,
        s[0].floor() as u64,
        s[s.len() - 1].ceil() as u64,
    )
}

/// One card's load: (typical, low, high, samples, source).
fn card_estimate(
    cfg: &SwitchConfig,
    history: Option<&dyn LoadHistory>,
    card: &str,
    was: &CardSpec,
    t: &CardSpec,
) -> (u64, u64, u64, u32, &'static str) {
    if t.is_off() {
        return (STOP_SECONDS, STOP_SECONDS, STOP_SECONDS, 0, "config");
    }
    if let Some(h) = history {
        let v = h.recent(card, t, RECENT_LOADS);
        if !v.is_empty() {
            let (m, lo, hi) = spread(&v);
            return (m, lo, hi, v.len() as u32, "history");
        }
        let v = h.similar(card, t, RECENT_LOADS);
        if !v.is_empty() {
            let (m, lo, hi) = spread(&v);
            return (m, lo, hi, v.len() as u32, "similar");
        }
        if let Some(e) = h.engine(card, &t.engine) {
            let m = e.round() as u64;
            return (
                m,
                (e * 0.85).floor() as u64,
                (e * 1.2).ceil() as u64,
                1,
                "engine",
            );
        }
    }
    let m =
        cfg.rules(&t.engine).start_estimate_seconds + if was.is_off() { 0 } else { STOP_SECONDS };
    (m, m, m, 0, "config")
}

/// The switch's time: each wave takes its slowest card (an engine that starts its cards in
/// order adds them up), the waves add up, plus the overhead. Learned from `history` where it
/// has loads of the same thing; else the config's estimate.
pub fn estimate_waves(
    cfg: &SwitchConfig,
    history: Option<&dyn LoadHistory>,
    cur: &Spec,
    target: &Spec,
    waves: &Waves,
) -> Estimate {
    if waves.waves.is_empty() {
        return Estimate {
            source: "config".into(),
            ..Estimate::default()
        };
    }
    let off = CardSpec::off();
    let (mut sum, mut lo, mut hi) = (
        SWITCH_OVERHEAD_SECONDS,
        SWITCH_OVERHEAD_SECONDS,
        SWITCH_OVERHEAD_SECONDS,
    );
    let mut samples: Option<u32> = None;
    let mut worst = 0usize;
    for w in &waves.waves {
        let (mut pm, mut pl, mut ph) = (0u64, 0u64, 0u64);
        let (mut sm, mut sl, mut sh) = (0u64, 0u64, 0u64);
        for c in w {
            let was = cur.get(c).unwrap_or(&off);
            let t = target.get(c).unwrap_or(&off);
            let (m, l, h, n, src) = card_estimate(cfg, history, c, was, t);
            if !t.is_off() {
                samples = Some(samples.map_or(n, |s| s.min(n)));
                worst = worst.max(SOURCES.iter().position(|s| *s == src).unwrap_or(3));
            }
            if !t.is_off() && cfg.rules(&t.engine).sequential {
                (sm, sl, sh) = (sm + m, sl + l, sh + h);
            } else {
                (pm, pl, ph) = (pm.max(m), pl.max(l), ph.max(h));
            }
        }
        sum += sm + pm;
        lo += sl + pl;
        hi += sh + ph;
    }
    Estimate {
        seconds: sum,
        low: lo.min(sum),
        high: hi.max(sum),
        samples: samples.unwrap_or(0),
        source: SOURCES[worst].into(),
        staggered: waves.staggered(),
    }
}
