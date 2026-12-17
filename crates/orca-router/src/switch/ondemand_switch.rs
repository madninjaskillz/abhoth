//! On-demand switches through the in-process orchestrator (control plane on) instead of the
//! profiles API (ROUTER-CONFIG.md 7.2). `ondemand::start` asks the coordinator's switcher when
//! one is set; it is set only when `control.enabled`, so with the flag off nothing changes.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::{
    CardSpec, Estimate, HostOps, Orchestrator, Plane, Spec, SwitchConfig, SwitchRequest, Waves,
    holder_of, restart_set,
};
use crate::config::OnDemandModel;
use crate::guards::{Action, Caller};

/// What came of asking for a switch.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    /// The target already runs.
    Already(String),
    /// Another switch is running: wait.
    Busy(String),
    /// A job started (`job` is the handle for [`OnDemandSwitcher::job`]).
    Started {
        job: String,
        estimate: Option<f64>,
        layout: String,
    },
    /// Not possible this way (restarts both cards, unknown pick).
    Refused(String),
}

pub type AskFuture<'a> = Pin<Box<dyn Future<Output = Ask> + Send + 'a>>;

/// What loading a model on a card would do, before anyone asks for it (the chat's switch
/// preview, `GET /v1/abhoth/plan`). Computed exactly as [`OnDemandSwitcher::ask`] would switch.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LoadPreview {
    /// The card it takes.
    pub card: String,
    /// What runs now and what would run after.
    pub now: Spec,
    pub to: Spec,
    /// The cards that restart.
    pub moving: Vec<String>,
    pub waves: Waves,
    pub estimate: Estimate,
    /// It already runs there.
    pub already: bool,
    /// Not done on request (it would restart several cards): why.
    pub refused: Option<String>,
    /// What would hold it up now, in plain words (guards, a switch running, held cards). No
    /// names of who holds a card.
    pub waits: Vec<String>,
}

/// `now` with `card` running `want`: an instance spanning the card (tensor parallel) goes for
/// it. Returns the target and the cards the spanning instance used.
pub fn load_target(now: &Spec, card: &str, want: CardSpec) -> (Spec, Vec<String>) {
    let mut to = now.clone();
    let mut replaced: Vec<String> = Vec::new();
    while let Some(h) = holder_of(&to, card) {
        replaced.extend(to[&h].cards_on(&h));
        to.insert(h, CardSpec::off());
    }
    to.insert(card.to_string(), want);
    (to, replaced)
}

/// Why a load of `target` on `card` is not done on request, if it is not: it restarts more
/// than its card (and the cards of an instance it replaces) without `allow_both_cards`.
pub fn refusal(
    cfg: &SwitchConfig,
    now: &Spec,
    to: &Spec,
    card: &str,
    replaced: &[String],
    target: &str,
    allow_both_cards: bool,
) -> (Vec<String>, Option<String>) {
    let moving = restart_set(cfg, now, to);
    let one_instance =
        !replaced.is_empty() && moving.iter().all(|c| c == card || replaced.contains(c));
    let why = (moving.len() > 1 && !allow_both_cards && !one_instance).then(|| {
        format!(
            "bringing up {target} restarts cards {}: switch by hand",
            moving.join(", ")
        )
    });
    (moving, why)
}

pub trait OnDemandSwitcher: Send + Sync {
    /// Switch `card` to `pick` for the client name `target`.
    fn ask<'a>(
        &'a self,
        target: &'a str,
        card: &'a str,
        pick: &'a OnDemandModel,
        who: &'a str,
        caller: Caller,
        allow_both_cards: bool,
    ) -> AskFuture<'a>;
    /// `(state, error)` of a job started here: `running`, then layoutctl's final states.
    fn job(&self, id: &str) -> Option<(String, Option<String>)>;
    /// What [`Self::ask`] would do now, without doing it. `None`: not known here.
    fn preview(
        &self,
        _target: &str,
        _card: &str,
        _pick: &OnDemandModel,
        _caller: &Caller,
        _allow_both_cards: bool,
    ) -> Option<LoadPreview> {
        None
    }
}

/// Job handle -> (state, error).
type JobStates = Arc<Mutex<HashMap<String, (String, Option<String>)>>>;

/// Builds a card spec for an on-demand pick (engine, engine profile, model).
pub type PickSpec = Arc<dyn Fn(&OnDemandModel) -> Option<CardSpec> + Send + Sync>;

/// What runs now (layout name, spec), read fresh for each ask.
pub type RunningNow = Arc<dyn Fn() -> (Option<String>, Spec) + Send + Sync>;

/// The orchestrator as the on-demand switcher.
pub struct InProcess<H: HostOps + 'static, P: Plane + 'static> {
    orch: Arc<Orchestrator<H, P>>,
    pick: PickSpec,
    /// What runs now and its layout name (updated when a job ends).
    current: Arc<Mutex<(Option<String>, Spec)>>,
    /// When set, what runs is read from here (admin switches and reconciles included) instead
    /// of `current`, which only this switcher's own jobs update.
    source: Option<RunningNow>,
    jobs: JobStates,
    n: AtomicU64,
}

impl<H: HostOps + 'static, P: Plane + 'static> InProcess<H, P> {
    pub fn new(
        orch: Arc<Orchestrator<H, P>>,
        pick: PickSpec,
        active: Option<String>,
        running: Spec,
    ) -> Self {
        InProcess {
            orch,
            pick,
            current: Arc::new(Mutex::new((active, running))),
            source: None,
            jobs: Arc::default(),
            n: AtomicU64::new(0),
        }
    }

    /// Read what runs from `source` on each ask.
    pub fn with_source(mut self, source: RunningNow) -> Self {
        self.source = Some(source);
        self
    }
}

impl<H: HostOps + 'static, P: Plane + 'static> OnDemandSwitcher for InProcess<H, P> {
    fn ask<'a>(
        &'a self,
        target: &'a str,
        card: &'a str,
        pick: &'a OnDemandModel,
        who: &'a str,
        caller: Caller,
        allow_both_cards: bool,
    ) -> AskFuture<'a> {
        Box::pin(async move {
            let Some(want) = (self.pick)(pick) else {
                return Ask::Refused(format!(
                    "{target}: {} / {} / {} is not a known engine profile",
                    pick.engine, pick.engine_profile, pick.model
                ));
            };
            let (active, now) = self.now();
            // An instance that spans this card (tensor parallel) has to go for it: the cards it
            // spans move together, which counts as one move below.
            let (to, replaced) = load_target(&now, card, want);
            let layout = format!("on-demand:{card}={target}");
            if to == now {
                return Ask::Already(format!("{target} already runs on card {card}"));
            }
            let (moving, why) = refusal(
                &self.orch.cfg(),
                &now,
                &to,
                card,
                &replaced,
                target,
                allow_both_cards,
            );
            if let Some(why) = why {
                return Ask::Refused(why);
            }
            if self.orch.busy() {
                return Ask::Busy("a switch is already running".into());
            }
            let id = format!("od-{}", self.n.fetch_add(1, Ordering::SeqCst) + 1);
            self.jobs
                .lock()
                .unwrap()
                .insert(id.clone(), ("running".into(), None));
            let req = SwitchRequest {
                layout: layout.clone(),
                target: to.clone(),
                active,
                requested_by: format!("router-ondemand:{target}")
                    .chars()
                    .take(80)
                    .collect(),
                reason: format!(
                    "on demand: card {card} -> {target} (requested by {who}; card {card} idle longest)"
                ),
                caller,
                action: Action::OnDemand,
                allow_empty: false,
                refresh: Vec::new(),
            };
            let estimate = Some(self.orch.waves_and_estimate(&now, &to, &moving).1.seconds as f64);
            let (orch, jobs, current, jid, lay) = (
                self.orch.clone(),
                self.jobs.clone(),
                self.current.clone(),
                id.clone(),
                layout.clone(),
            );
            tokio::spawn(async move {
                let r = orch.switch(req).await;
                if r.state == "done" {
                    *current.lock().unwrap() = (Some(lay), to);
                }
                jobs.lock()
                    .unwrap()
                    .insert(jid, (r.state.clone(), r.error.clone()));
            });
            Ask::Started {
                job: id,
                estimate,
                layout,
            }
        })
    }

    fn job(&self, id: &str) -> Option<(String, Option<String>)> {
        self.jobs.lock().unwrap().get(id).cloned()
    }

    fn preview(
        &self,
        target: &str,
        card: &str,
        pick: &OnDemandModel,
        caller: &Caller,
        allow_both_cards: bool,
    ) -> Option<LoadPreview> {
        let want = (self.pick)(pick)?;
        let (_, now) = self.now();
        let (to, replaced) = load_target(&now, card, want);
        let cfg = self.orch.cfg();
        let (moving, refused) = refusal(&cfg, &now, &to, card, &replaced, target, allow_both_cards);
        let (waves, estimate) = self.orch.waves_and_estimate(&now, &to, &moving);
        let mut waits: Vec<String> = Vec::new();
        if !moving.is_empty() {
            let layout = format!("on-demand:{card}={target}");
            for b in self
                .orch
                .plane
                .blocks(Action::OnDemand, &moving, caller, &layout)
            {
                if !waits.contains(&b.reason) {
                    waits.push(b.reason);
                }
            }
            let held = self.orch.plane.held_on(&moving);
            if !held.is_empty() {
                waits.push(format!(
                    "card {} is held for a job ({} slot{})",
                    moving.join(", "),
                    held.len(),
                    if held.len() == 1 { "" } else { "s" }
                ));
            }
            if self.orch.busy() {
                waits.push("another switch is running".into());
            }
        }
        Some(LoadPreview {
            card: card.to_string(),
            already: to == now,
            now,
            to,
            moving,
            waves,
            estimate,
            refused,
            waits,
        })
    }
}

impl<H: HostOps + 'static, P: Plane + 'static> InProcess<H, P> {
    /// What runs now and its layout name.
    fn now(&self) -> (Option<String>, Spec) {
        match &self.source {
            Some(f) => f(),
            None => self.current.lock().unwrap().clone(),
        }
    }
}
