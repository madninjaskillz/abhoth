//! The switch job (ROUTER-CONFIG.md 5.4), one per server at a time.

use std::sync::Arc;

use tokio::time::Instant;

use super::job::{JobRecord, JobSink, Step, now_iso};
use super::{
    CardSpec, Estimate, Health, HostOps, LoadHistory, OnMismatch, Plane, Spec, SwitchConfig, Waves,
    estimate_waves, overlaps, plan_waves, restart_set, slot_names,
};
use crate::guards::{Action, Caller};
use crate::leases::SlotView;

/// What to switch to and why.
#[derive(Debug, Clone)]
pub struct SwitchRequest {
    /// Layout name (a catalog layout or a composed one).
    pub layout: String,
    /// The target, already overlaid with offline cards (`engine = "off"`).
    pub target: Spec,
    /// The active layout's name, if the running cards are a named layout.
    pub active: Option<String>,
    pub requested_by: String,
    pub reason: String,
    /// Who asked (event-key grants may lift that event's reservations).
    pub caller: Caller,
    /// `Switch` for admin switches, `OnDemand` for on-demand ones (guards re-read here).
    pub action: Action,
    /// The layout may leave no card serving (its `allow_empty`; admin switches only).
    pub allow_empty: bool,
    /// Cards restarted although their spec is the same: their definition changed since they
    /// started (drift, ROUTER-CONFIG.md 4.9), and an admin applies it.
    pub refresh: Vec<String>,
}

enum Fail {
    /// Nothing was changed.
    Refused(String),
}

struct Run<'a> {
    job: JobRecord,
    t0: Instant,
    sink: &'a dyn JobSink,
    /// The last step is a progress line the next one replaces.
    progress_open: bool,
}

impl Run<'_> {
    fn step(&mut self, msg: impl Into<String>) {
        self.progress_open = false;
        let t = (self.t0.elapsed().as_secs_f64() * 10.0).round() / 10.0;
        let msg = msg.into();
        tracing::info!(job = %self.job.id, "[{t:7.1}s] {msg}");
        self.job.steps.push(Step { t, msg });
        self.sink.save(&self.job);
    }

    /// A progress line ("staging … 12.3 of 21.8 GB"): replaces the previous progress line
    /// rather than adding one every few seconds.
    fn progress(&mut self, msg: String) {
        let t = self.secs();
        match self.job.steps.last_mut() {
            Some(last) if self.progress_open => {
                last.t = t;
                last.msg = msg;
            }
            _ => {
                self.job.steps.push(Step { t, msg });
                self.progress_open = true;
            }
        }
        self.sink.save(&self.job);
    }

    fn secs(&self) -> f64 {
        (self.t0.elapsed().as_secs_f64() * 10.0).round() / 10.0
    }
}

/// The orchestrator of one server.
pub struct Orchestrator<H: HostOps, P: Plane> {
    /// Swapped by a reload once no switch runs ([`Self::set_cfg`]).
    cfg: std::sync::RwLock<Arc<SwitchConfig>>,
    pub host: H,
    pub plane: P,
    pub jobs: Arc<dyn JobSink>,
    one: tokio::sync::Mutex<()>,
    /// Past loads, for estimates (`router.db`; none in tests unless set).
    history: std::sync::RwLock<Option<Arc<dyn LoadHistory>>>,
}

fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

impl<H: HostOps, P: Plane> Orchestrator<H, P> {
    pub fn new(cfg: SwitchConfig, host: H, plane: P, jobs: Arc<dyn JobSink>) -> Self {
        Orchestrator {
            cfg: std::sync::RwLock::new(Arc::new(cfg)),
            host,
            plane,
            jobs,
            one: tokio::sync::Mutex::new(()),
            history: std::sync::RwLock::new(None),
        }
    }

    /// Learn estimates from these past loads.
    pub fn set_history(&self, h: Arc<dyn LoadHistory>) {
        *self.history.write().unwrap_or_else(|e| e.into_inner()) = Some(h);
    }

    /// The past loads estimates learn from, if any are kept.
    pub fn history(&self) -> Option<Arc<dyn LoadHistory>> {
        self.history
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The order `cur` -> `target` restarts `moving` in, and how long it should take.
    pub fn waves_and_estimate(
        &self,
        cur: &Spec,
        target: &Spec,
        moving: &[String],
    ) -> (Waves, Estimate) {
        let cfg = self.cfg();
        let w = plan_waves(&cfg, cur, target, moving);
        let h = self.history();
        let e = estimate_waves(&cfg, h.as_deref(), cur, target, &w);
        (w, e)
    }

    /// The switch settings now.
    pub fn cfg(&self) -> Arc<SwitchConfig> {
        self.cfg.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Swap in the settings of a reloaded config.
    pub fn set_cfg(&self, cfg: SwitchConfig) {
        *self.cfg.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(cfg);
    }

    /// Publish the slots of what runs (at start, adopted): without it the slot registry offers
    /// the layout file's slots until the first switch, cards that are off or held included.
    pub fn publish_slots(&self, spec: &Spec, layout: Option<&str>) {
        self.plane.set_slots(self.view(spec, false, layout, None));
    }

    /// Is a job running now?
    pub fn busy(&self) -> bool {
        self.one.try_lock().is_err()
    }

    fn view(
        &self,
        spec: &Spec,
        frozen: bool,
        layout: Option<&str>,
        reason: Option<String>,
    ) -> SlotView {
        SlotView {
            slots: slot_names(&self.cfg(), spec),
            frozen,
            layout: layout.map(str::to_string),
            reason,
            cards: self.cfg().cards.clone(),
        }
    }

    fn serving(&self, spec: &Spec) -> Vec<String> {
        self.cfg()
            .cards
            .iter()
            .filter(|c| spec.get(*c).is_some_and(|s| !s.is_off()))
            .cloned()
            .collect()
    }

    /// Run one switch to the end. Behaviours kept from `layoutctl.py switch`:
    /// - refused (nothing touched) on failed preconditions, guards (re-read for on-demand),
    ///   foreign GPU holders on a changing card, a failed model restore, held leases, the lock;
    /// - model files are restored from the archive **before** anything stops;
    /// - all cards moving: claims are frozen first; some: only their slots are withdrawn and
    ///   the other cards keep serving and leasing; leases are checked after the settle time;
    /// - gpu-power is held for the estimate + 120 s; the host locks are held while applying;
    /// - stop: retried until the instance is gone (a zombie container that takes a while to
    ///   die), then GPU memory under 1 GiB; sequential engines start first, one card at a
    ///   time, each healthy; health fails fast when the process exits (its log tail kept);
    /// - verify: a chat only on the cards that restarted, `/health` on the others; the clocks
    ///   of restarted cards (A must still reach 1597 MHz);
    /// - any failure rolls back to the previous spec with the same steps; OOM kills during
    ///   the job are recorded; a failed rollback ends `failed` with what the host shows, and
    ///   only healthy cards stay routable.
    pub async fn switch(&self, req: SwitchRequest) -> JobRecord {
        let _one = self.one.lock().await;
        let mut r = Run {
            job: JobRecord::new(&req.layout, &req.requested_by, &req.reason),
            t0: Instant::now(),
            sink: self.jobs.as_ref(),
            progress_open: false,
        };
        r.sink.save(&r.job);
        match self.run(&mut r, &req).await {
            Ok(()) => {}
            Err(Fail::Refused(e)) => {
                r.job.state = "refused".into();
                r.job.error = Some(e.clone());
                r.job.ended = Some(now_iso());
                r.step(format!("refused: {e}"));
            }
        }
        self.jobs.finish(&r.job);
        r.job
    }

    async fn run(&self, r: &mut Run<'_>, req: &SwitchRequest) -> Result<(), Fail> {
        // 1. plan from what runs now
        let obs = self
            .host
            .observe()
            .await
            .map_err(|e| Fail::Refused(format!("cannot read the host's state: {e}")))?;
        let prev = obs.spec.clone();
        let prev_name = req.active.clone().filter(|_| !prev.is_empty());
        r.job.from = prev_name.clone();
        let clash = overlaps(&req.target);
        if !clash.is_empty() {
            return Err(Fail::Refused(format!(
                "{}: {}",
                req.layout,
                clash.join("; ")
            )));
        }
        let mut moving = restart_set(&self.cfg(), &prev, &req.target);
        for c in &req.refresh {
            let runs = |s: &Spec| s.get(c).is_some_and(|x| !x.is_off());
            if runs(&prev) && runs(&req.target) && !moving.contains(c) {
                moving.push(c.clone());
            }
        }
        let (waves, est) = self.waves_and_estimate(&prev, &req.target, &moving);
        r.job.estimate_seconds = Some(est.seconds);
        r.job.waves = (!moving.is_empty()).then(|| waves.clone());
        for c in &moving {
            if let Some(f) = obs.foreign.get(c).filter(|f| !f.is_empty()) {
                return Err(Fail::Refused(format!(
                    "card {c} is held by {} (not a layout instance)",
                    f.join(", ")
                )));
            }
        }
        self.host
            .preconditions(&req.target)
            .await
            .map_err(Fail::Refused)?;
        // An admin switch to an `allow_empty` layout, or an admin taking a card offline (the
        // last serving one included: abhoth-rollback-vm offlines every card of the VM it moves).
        let empty_ok = req.allow_empty && matches!(req.action, Action::Switch | Action::Offline);
        if !empty_ok && self.serving(&req.target).is_empty() && !self.serving(&prev).is_empty() {
            return Err(Fail::Refused(format!(
                "{} would leave no card serving",
                req.layout
            )));
        }
        // 2. guards, with fresh data
        let blocks = self
            .plane
            .blocks(req.action, &moving, &req.caller, &req.layout);
        if !blocks.is_empty() {
            let why: Vec<String> = blocks.iter().map(|b| b.reason.clone()).collect();
            return Err(Fail::Refused(why.join("; ")));
        }
        // 3. model files first: nothing is stopped or frozen while they copy
        for c in &moving {
            if let Some(t) = req.target.get(c).filter(|t| !t.is_off()) {
                let msgs = self.host.restore_models(c, t).await.map_err(|e| {
                    Fail::Refused(format!("card {c}: model files could not be restored: {e}"))
                })?;
                for m in msgs {
                    r.step(m);
                }
            }
        }
        // 3b. files kept in RAM (0.16.81): copied (and checked) before anything stops, so
        // the engine starts only once they are there; what runs keeps serving meanwhile.
        let mut keep = prev.clone();
        for (c, t) in &req.target {
            keep.insert(format!("{c} (target)"), t.clone());
        }
        for c in &moving {
            if let Some(t) = req.target.get(c).filter(|t| !t.is_off()) {
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
                let fut = self.host.stage_models(c, t, &keep, tx);
                tokio::pin!(fut);
                let res = loop {
                    tokio::select! {
                        res = &mut fut => break res,
                        Some(m) = rx.recv() => r.progress(m),
                    }
                };
                while let Ok(m) = rx.try_recv() {
                    r.progress(m);
                }
                let msgs = res.map_err(|e| {
                    Fail::Refused(format!(
                        "card {c}: files kept in RAM could not be staged: {e}"
                    ))
                })?;
                for m in msgs {
                    r.step(m);
                }
            }
        }
        if moving.is_empty() {
            r.step(format!(
                "{} is already live: nothing to restart",
                req.layout
            ));
            self.plane
                .set_slots(self.view(&req.target, false, Some(&req.layout), None));
            self.plane
                .commit_routes(Some(&req.layout), &req.target, &self.serving(&req.target));
            r.job.state = "done".into();
            r.job.already = Some(true);
            r.job.seconds = Some(0.0);
            r.job.ended = Some(now_iso());
            r.job.live = Some(req.layout.clone());
            return Ok(());
        }
        // 4. withdraw or freeze, 5. then look at leases (race-free)
        // Every card moving at once freezes claims; card by card, the moving cards' slots are
        // withdrawn for the whole job while the others serve (and the moving ones too, each
        // until its turn).
        let all = self.cfg().cards.iter().all(|c| moving.contains(c)) && !waves.staggered();
        let undo_view = self.view(&prev, false, prev_name.as_deref(), None);
        if all {
            self.plane.set_slots(self.view(
                &prev,
                true,
                prev_name.as_deref(),
                Some(format!("switching to {}", req.layout)),
            ));
        } else {
            let mut partial = prev.clone();
            for c in &moving {
                partial.insert(c.clone(), CardSpec::off());
            }
            self.plane.set_slots(self.view(
                &partial,
                false,
                prev_name.as_deref(),
                Some(format!(
                    "switching card(s) {} to {}",
                    moving.join(", "),
                    req.layout
                )),
            ));
        }
        tokio::time::sleep(self.cfg().lease_settle).await;
        let held = self.plane.held_on(&moving);
        if !held.is_empty() {
            self.plane.set_slots(undo_view);
            let h: Vec<String> = held.iter().map(|(s, w)| format!("{s} ({w})")).collect();
            return Err(Fail::Refused(format!(
                "pig-slots leases held: {}",
                h.join(", ")
            )));
        }
        let stay: Vec<String> = self
            .cfg()
            .cards
            .iter()
            .filter(|c| !moving.contains(c))
            .cloned()
            .collect();
        r.step(format!(
            "pig-slots: no leases on card(s) {}{}; switching {} -> {} (estimate {}s)",
            moving.join(", "),
            if all {
                " (frozen)".to_string()
            } else {
                format!(
                    " (their slots withdrawn; {} keeps serving)",
                    stay.join(", ")
                )
            },
            prev_name.as_deref().unwrap_or("custom"),
            req.layout,
            r.job.estimate_seconds.unwrap_or(0)
        ));
        if waves.staggered() {
            let order: Vec<String> = waves.waves.iter().map(|w| w.join("+")).collect();
            r.step(format!(
                "card by card: {} (each healthy and answering before the next; the others keep serving)",
                order.join(", then ")
            ));
        } else if let Some(why) = &waves.together {
            r.step(format!("all at once: {why}"));
        }
        // gpu-power: full clocks for the verify chat and the first requests
        let hold = est.high.max(est.seconds) + self.cfg().hold_extra_seconds;
        if let Err(e) = self.host.gpu_power_hold(hold).await {
            r.step(format!("gpu-power: could not hold ({e}); going on"));
        }
        // 7. lock
        if let Err(e) = self.host.lock().await {
            self.host.gpu_power_release().await;
            self.plane.set_slots(undo_view);
            self.plane
                .commit_routes(prev_name.as_deref(), &prev, &self.serving(&prev));
            return Err(Fail::Refused(format!("the host locks are held: {e}")));
        }
        r.step("holding the host locks (watchdog)");
        let k0 = self.host.oom_kills().await.unwrap_or_default();
        // 6, 8-10. drain, apply and verify, wave by wave; any failure rolls back
        let outcome = self.apply_waves(r, &prev, &req.target, &waves.waves).await;
        let outcome = match outcome {
            Ok(()) => self.verify_staying(r, &req.target, &moving).await,
            Err(e) => Err(e),
        };
        let (state, final_name, final_spec): (&str, Option<String>, Option<Spec>) = match outcome {
            Ok(()) => ("done", Some(req.layout.clone()), Some(req.target.clone())),
            Err(e) => {
                r.job.error = Some(cut(&e, 800));
                r.step(format!("FAILED: {}", cut(&e, 300)));
                r.step(format!(
                    "rolling back to {}",
                    prev_name.as_deref().unwrap_or("the previous cards")
                ));
                match self.rollback(r, &prev, &req.target).await {
                    Ok(()) => ("rolled-back", prev_name.clone(), Some(prev.clone())),
                    Err(e2) => {
                        r.job.rollback_error = Some(cut(&e2, 800));
                        r.step(format!("ROLLBACK FAILED: {}", cut(&e2, 300)));
                        let now = self.host.observe().await.ok().map(|o| o.spec);
                        let name = now.as_ref().and_then(|s| {
                            if *s == req.target {
                                Some(req.layout.clone())
                            } else if *s == prev {
                                prev_name.clone()
                            } else {
                                None
                            }
                        });
                        ("failed", name, now)
                    }
                }
            }
        };
        // 11. commit what runs
        match &final_spec {
            Some(spec) => {
                let ready = if state == "failed" {
                    let mut ok = Vec::new();
                    for c in self.serving(spec) {
                        if self.host.health(&c, &spec[&c]).await == Health::Ok {
                            ok.push(c);
                        }
                    }
                    ok
                } else {
                    self.serving(spec)
                };
                let mut routable = spec.clone();
                for c in self.cfg().cards.iter() {
                    if !ready.contains(c) {
                        routable.insert(c.clone(), CardSpec::off());
                    }
                }
                self.plane
                    .set_slots(self.view(&routable, false, final_name.as_deref(), None));
                self.plane
                    .commit_routes(final_name.as_deref(), spec, &ready);
            }
            None => {
                // the host cannot be read (SSH down): moving cards stay out, the rest serve
                let mut keep = prev.clone();
                for c in &moving {
                    keep.insert(c.clone(), CardSpec::off());
                }
                self.plane.set_slots(self.view(&keep, false, None, None));
                self.plane.commit_routes(None, &keep, &self.serving(&keep));
            }
        }
        // 12. post
        let kills = self.host.oom_kills().await.unwrap_or_default();
        let new: Vec<String> = kills.into_iter().filter(|k| !k0.contains(k)).collect();
        self.host.unlock().await;
        self.host.gpu_power_release().await;
        let secs = r.secs();
        r.job.state = state.into();
        r.job.seconds = Some(secs);
        r.job.ended = Some(now_iso());
        r.job.live = final_name.clone();
        let n = new.len();
        r.job.new_oom_kills = Some(new.into_iter().rev().take(5).rev().collect());
        r.step(format!(
            "{state}: live layout {} after {secs}s{}",
            final_name.as_deref().unwrap_or("custom"),
            if n > 0 {
                format!("; NEW OOM KILLS: {n}")
            } else {
                String::new()
            }
        ));
        Ok(())
    }

    /// Back to `prev`, card by card where the switch could go card by card: the cards that are
    /// not serving now (the one that failed) first, so a card that switched fine keeps serving
    /// until the others are back.
    async fn rollback(&self, r: &mut Run<'_>, prev: &Spec, target: &Spec) -> Result<(), String> {
        let now = self
            .host
            .observe()
            .await
            .map_err(|e| format!("cannot read the host's state: {e}"))?;
        let back = restart_set(&self.cfg(), &now.spec, prev);
        let mut waves = plan_waves(&self.cfg(), &now.spec, prev, &back).waves;
        // a card already serving what the switch wanted (it switched fine) goes last
        let fine = |w: &Vec<String>| {
            w.iter().all(|c| {
                now.spec
                    .get(c)
                    .is_some_and(|s| !s.is_off() && target.get(c) == Some(s))
            })
        };
        waves.sort_by_key(|w| fine(w));
        self.apply_waves(r, &now.spec, prev, &waves).await?;
        self.verify_staying(r, prev, &back).await
    }

    /// Each wave in turn: its cards leave routing (requests in flight finish), stop, start and
    /// answer the test reply; then, card by card, they serve again before the next wave.
    async fn apply_waves(
        &self,
        r: &mut Run<'_>,
        from: &Spec,
        target: &Spec,
        waves: &[Vec<String>],
    ) -> Result<(), String> {
        let mut cur = from.clone();
        let staggered = waves.len() > 1;
        for (i, wave) in waves.iter().enumerate() {
            let mut next = cur.clone();
            for c in wave {
                next.insert(
                    c.clone(),
                    target.get(c).cloned().unwrap_or_else(CardSpec::off),
                );
            }
            if staggered {
                let serving: Vec<String> = self
                    .serving(&cur)
                    .into_iter()
                    .filter(|c| !wave.contains(c))
                    .collect();
                r.step(format!(
                    "card {}: its turn ({}/{}){}",
                    wave.join("+"),
                    i + 1,
                    waves.len(),
                    if serving.is_empty() {
                        String::new()
                    } else {
                        format!("; {} keeps serving", serving.join(", "))
                    }
                ));
            }
            self.plane.withdraw_routes(wave);
            let restarted = self.apply(r, &cur, &next, wave).await?;
            self.verify_cards(r, &next, &restarted, wave).await?;
            cur = next;
            if staggered && i + 1 < waves.len() {
                // back in routing at once: it serves while the next card switches
                self.plane.commit_routes(None, &cur, &self.serving(&cur));
            }
        }
        Ok(())
    }

    /// `/health` on the serving cards that did not restart (they kept serving throughout).
    async fn verify_staying(
        &self,
        r: &mut Run<'_>,
        spec: &Spec,
        moved: &[String],
    ) -> Result<(), String> {
        let staying: Vec<String> = self
            .serving(spec)
            .into_iter()
            .filter(|c| !moved.contains(c))
            .collect();
        self.verify_cards(r, spec, &[], &staying).await
    }

    /// Stop the moving cards, wait for their GPU memory, start them. Returns the started cards.
    async fn apply(
        &self,
        r: &mut Run<'_>,
        cur: &Spec,
        target: &Spec,
        moving: &[String],
    ) -> Result<Vec<String>, String> {
        let off = CardSpec::off();
        for c in moving {
            let was = cur.get(c).unwrap_or(&off);
            if was.is_off() {
                continue;
            }
            r.step(format!("card {c}: stopping {} ({})", was.engine, was.model));
            let end = Instant::now() + self.cfg().stop_timeout;
            let mut tries = 0;
            loop {
                tries += 1;
                match self.host.stop_once(c, was).await {
                    Ok(true) => break,
                    Ok(false) if Instant::now() < end => {
                        tokio::time::sleep(self.cfg().stop_retry_every).await;
                    }
                    Ok(false) => {
                        return Err(format!(
                            "card {c}: the {} instance is still there after {} tries",
                            was.engine, tries
                        ));
                    }
                    Err(e) => return Err(format!("card {c}: stop failed: {e}")),
                }
            }
            if tries > 1 {
                r.step(format!("card {c}: gone after {tries} tries"));
            }
        }
        // Every GPU a starting instance uses must be free (a tensor-parallel one spans cards).
        let mut need_free: Vec<String> = Vec::new();
        for c in moving {
            for d in target.get(c).map(|t| t.cards_on(c)).unwrap_or_default() {
                if !need_free.contains(&d) {
                    need_free.push(d);
                }
            }
        }
        for c in &need_free {
            let end = Instant::now() + self.cfg().gpu_free_timeout;
            loop {
                let used = self
                    .host
                    .gpu_used_mib(c)
                    .await
                    .map_err(|e| format!("card {c}: cannot read GPU memory: {e}"))?;
                if used < self.cfg().gpu_free_below_mib {
                    break;
                }
                if Instant::now() >= end {
                    return Err(format!(
                        "card {c} still has {used} MiB in use after stopping its server"
                    ));
                }
                tokio::time::sleep(self.cfg().stop_retry_every).await;
            }
        }
        let starts: Vec<String> = moving
            .iter()
            .filter(|c| target.get(*c).is_some_and(|t| !t.is_off()))
            .cloned()
            .collect();
        let (seq, par): (Vec<String>, Vec<String>) = starts
            .iter()
            .cloned()
            .partition(|c| self.cfg().rules(&target[c].engine).sequential);
        for c in &seq {
            self.start_one(r, c, &target[c]).await?;
            self.wait_healthy(r, std::slice::from_ref(c), target)
                .await?;
        }
        for c in &par {
            self.start_one(r, c, &target[c]).await?;
        }
        self.wait_healthy(r, &par, target).await?;
        Ok(starts)
    }

    async fn start_one(&self, r: &mut Run<'_>, c: &str, t: &CardSpec) -> Result<(), String> {
        for m in self
            .host
            .before_start(c, t)
            .await
            .map_err(|e| format!("card {c}: before-start hook failed: {e}"))?
        {
            r.step(m);
        }
        r.step(format!(
            "card {c}: starting {} ({}, {} lanes, {})",
            t.engine, t.model, t.lanes, t.profile
        ));
        self.host
            .start(c, t)
            .await
            .map_err(|e| format!("card {c}: start failed: {e}"))
    }

    async fn wait_healthy(
        &self,
        r: &mut Run<'_>,
        cards: &[String],
        spec: &Spec,
    ) -> Result<(), String> {
        let t0 = Instant::now();
        let end = t0 + self.cfg().health_timeout;
        let mut pending: Vec<String> = cards.to_vec();
        while !pending.is_empty() {
            let mut left = Vec::new();
            for c in &pending {
                match self.host.health(c, &spec[c]).await {
                    Health::Ok => r.step(format!(
                        "card {c}: healthy after {:.0}s",
                        t0.elapsed().as_secs_f64()
                    )),
                    Health::Exited(tail) => {
                        return Err(format!(
                            "card {c}: exited while starting: {}",
                            cut(&tail, 600)
                        ));
                    }
                    Health::NotYet(_) => left.push(c.clone()),
                }
            }
            pending = left;
            if pending.is_empty() {
                break;
            }
            if Instant::now() >= end {
                return Err(format!(
                    "not healthy after {}s: cards {}",
                    self.cfg().health_timeout.as_secs(),
                    pending.join(", ")
                ));
            }
            tokio::time::sleep(self.cfg().health_every).await;
        }
        Ok(())
    }

    /// Of the serving cards in `scope`: the chat only on restarted cards (a busy card that kept
    /// running would queue it behind long generations), `/health` on the others; then clocks
    /// of the restarted cards.
    async fn verify_cards(
        &self,
        r: &mut Run<'_>,
        spec: &Spec,
        restarted: &[String],
        scope: &[String],
    ) -> Result<(), String> {
        let mut bad = Vec::new();
        for c in self.serving(spec).into_iter().filter(|c| scope.contains(c)) {
            let s = &spec[&c];
            if restarted.contains(&c) {
                let t0 = Instant::now();
                match tokio::time::timeout(self.cfg().verify_timeout, self.host.verify_chat(&c, s))
                    .await
                {
                    Ok(Ok(())) => r.step(format!(
                        "card {c}: healthy, chat ok in {:.1}s",
                        t0.elapsed().as_secs_f64()
                    )),
                    Ok(Err(e)) => {
                        r.step(format!("card {c}: chat: {e}"));
                        bad.push(format!("{c}: chat: {e}"));
                    }
                    Err(_) => {
                        let e = format!(
                            "chat timed out after {}s",
                            self.cfg().verify_timeout.as_secs()
                        );
                        r.step(format!("card {c}: {e}"));
                        bad.push(format!("{c}: {e}"));
                    }
                }
            } else {
                match self.host.health(&c, s).await {
                    Health::Ok => r.step(format!("card {c}: healthy")),
                    h => {
                        let d = format!("{h:?}");
                        r.step(format!("card {c}: {d}"));
                        bad.push(format!("{c}: {d}"));
                    }
                }
            }
        }
        for c in restarted {
            let Some(want) = self.cfg().max_sm_mhz.get(c).copied() else {
                continue;
            };
            match self.host.clocks(c).await {
                Ok(k) if k.max_sm_mhz >= want => {
                    r.step(format!("card {c}: clocks ok (max {} MHz)", k.max_sm_mhz));
                }
                Ok(k) => {
                    let m = format!(
                        "card {c}: clocks capped at {} MHz (expected {want})",
                        k.max_sm_mhz
                    );
                    match self.cfg().clock_mismatch {
                        OnMismatch::Warn => r.step(format!("{m}; warning only")),
                        OnMismatch::Fail => {
                            r.step(m.clone());
                            bad.push(m);
                        }
                    }
                }
                Err(e) => r.step(format!("card {c}: clocks unreadable ({e})")),
            }
        }
        if bad.is_empty() {
            Ok(())
        } else {
            Err(format!("verify failed: {}", bad.join("; ")))
        }
    }
}
