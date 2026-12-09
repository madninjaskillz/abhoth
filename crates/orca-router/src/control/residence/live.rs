//! The residence setting over the running router: the admin API's answers, the jobs, and the
//! 60 s tick (the VM's status, pins, `lifecycle = "auto"`). The decisions are in the parent
//! module; this is its [`Ops`] over the orchestrator, the store and the host's executor.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{Value, json};

use super::{
    Auto, AutoState, HOST, MovePlan, Ops, StepClock, VmRef, VmStatus, auto_decide, cards_of,
    desired, plan_move, plan_vm, reconcile_pins, run_move, run_vm_start, run_vm_stop, status_cmd,
    vm_of_card, vm_ref, vms,
};
use crate::control::driver::Cmd;
use crate::control::schema::ControlConfig;
use crate::control::startup::OrchActions;
use crate::control::store::{CardAdmin, JobRow, JobState};
use crate::control_api::live::Actions;
use crate::control_api::model::{CardResidence, StateView, VmView};
use crate::control_api::{ApiError, ApiResult};
use crate::switch::wiring;

/// How often the VM's status is asked (and the auto rule runs).
pub const TICK: Duration = Duration::from_secs(60);
/// A status older than this is asked again before a plan.
const FRESH: Duration = Duration::from_secs(5);

/// What the router keeps about its VMs between calls.
#[derive(Default)]
pub struct State {
    /// One move, start or stop at a time.
    busy: Arc<tokio::sync::Mutex<()>>,
    /// The VM's status as last seen, per VM server.
    seen: Mutex<BTreeMap<String, Seen>>,
    auto: Mutex<BTreeMap<String, AutoState>>,
    /// The card being moved now.
    moving: Mutex<Option<String>>,
}

impl State {
    /// Why no engine switch may start now: a card move or a VM start/stop is running (the
    /// on-demand loader asks before it takes a card). `None`: nothing is.
    pub fn holding(&self) -> Option<String> {
        if self.busy.try_lock().is_ok() {
            return None;
        }
        Some(match lock(&self.moving).as_deref() {
            Some(card) => format!("card {card} is being moved"),
            None => "a VM start or stop".to_string(),
        })
    }
}

#[derive(Clone)]
struct Seen {
    status: Result<VmStatus, String>,
    at: Instant,
}

fn now_s() -> i64 {
    chrono::Utc::now().timestamp()
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// [`Ops`] for one job.
struct LiveOps {
    a: OrchActions,
    job: String,
    who: String,
    /// When the step before the next one ended (the job's start, for the first).
    clock: StepClock,
}

#[async_trait]
impl Ops for LiveOps {
    async fn host(&self, server: &str, cmd: &Cmd) -> Result<String, String> {
        if server != self.a.server {
            return Err(format!(
                "the VM runs on server {server}, which this router does not switch"
            ));
        }
        self.a.orch.host.run_residence(cmd).await
    }

    async fn set_card(&self, card: &str, online: bool, why: &str) -> Result<(), String> {
        let state = if online { "online" } else { "offline" };
        let t0 = Instant::now();
        loop {
            match Actions::set_card(&self.a, card, state, why, &self.who).await {
                Ok(_) => break,
                // another switch holds the cards: it ends on its own
                Err(e) if e.status == 409 && e.message.contains("already running") => {
                    if t0.elapsed() > Duration::from_secs(300) {
                        return Err("a switch has been running for 5 minutes".into());
                    }
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
                Err(e) => return Err(e.message),
            }
        }
        // the change is queued as a switch: let it take the cards before anyone looks
        tokio::time::sleep(Duration::from_secs(1)).await;
        Ok(())
    }

    fn online(&self, card: &str) -> bool {
        self.a
            .store
            .card_admin(card)
            .map(|r| r.state == CardAdmin::Online)
            .unwrap_or(true)
    }

    async fn wait_engine_off(&self, card: &str, limit: Duration) -> bool {
        let t0 = Instant::now();
        loop {
            if !self.a.orch.busy() && self.a.engine_off(card) {
                return true;
            }
            if t0.elapsed() >= limit {
                return false;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    async fn wait_engine_ready(&self, card: &str, limit: Duration) -> Result<(), String> {
        let t0 = Instant::now();
        loop {
            if !self.online(card) {
                return Ok(());
            }
            if !self.a.orch.busy() {
                if self.a.engine_ready(card) {
                    return Ok(());
                }
                if !self.a.layout_wants(card) {
                    return Ok(());
                }
            }
            if t0.elapsed() >= limit {
                return Err(format!("not ready after {} s", limit.as_secs()));
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }

    /// As `abhoth-rollback-vm` does (`sleep 20`): the router's next telemetry poll sees the
    /// cards where they are now, and the engines' commands go there.
    async fn settle(&self) {
        tokio::time::sleep(Duration::from_secs(20)).await;
        if let Err(e) = self.a.orch.host.repoll().await {
            tracing::warn!(job = %self.job, "telemetry after the move: {e}");
        }
    }

    fn remember(&self, card: &str, residence: &str, who: &str, why: &str) {
        if let Err(e) = self
            .a
            .store
            .set_card_residence(card, residence, who, why, now_ms())
        {
            tracing::warn!("router.db: residence of {card}: {e}");
        }
    }

    fn step(&self, title: &str, ok: bool, detail: &str) {
        let (began, now) = self.clock.span(now_s());
        if let Ok(seq) = self.a.store.step_begin(&self.job, title, "", began) {
            let _ = self.a.store.step_end(
                &self.job,
                seq,
                if ok { "ok" } else { "failed" },
                now,
                &detail.chars().take(4000).collect::<String>(),
            );
        }
        if ok {
            tracing::info!(job = %self.job, "{title}");
        } else {
            tracing::warn!(job = %self.job, "{title}: {detail}");
        }
    }
}

impl OrchActions {
    fn engine_off(&self, card: &str) -> bool {
        lock(&self.running)
            .spec
            .get(card)
            .is_none_or(|s| s.is_off())
    }

    fn engine_ready(&self, card: &str) -> bool {
        let r = lock(&self.running);
        r.spec.get(card).is_some_and(|s| !s.is_off()) && r.ready.iter().any(|c| c == card)
    }

    /// Does the active layout put an engine on the card (with the cards that are offline off)?
    fn layout_wants(&self, card: &str) -> bool {
        let Some(layout) = lock(&self.running).layout.clone() else {
            return false;
        };
        let offline = self.store.offline_cards().unwrap_or_default();
        wiring::target_spec(&self.cell.get(), &self.server, &layout, &offline)
            .and_then(|t| t.get(card).map(|s| !s.is_off()))
            .unwrap_or(false)
    }

    fn stored(&self) -> BTreeMap<String, String> {
        self.store.card_residences().unwrap_or_default()
    }

    /// The VM's status from its host (asked now unless seen within [`FRESH`]); the pin files
    /// it reports are taken into the settings.
    async fn vm_status(&self, vm: &VmRef, max_age: Duration) -> Result<VmStatus, String> {
        if let Some(s) = lock(&self.res.seen).get(&vm.server)
            && s.at.elapsed() <= max_age
            && let Ok(st) = &s.status
        {
            return Ok(st.clone());
        }
        let status = if vm.host != self.server {
            Err(format!(
                "the VM runs on server {}, which this router does not switch",
                vm.host
            ))
        } else {
            self.orch
                .host
                .run_residence(&status_cmd(vm))
                .await
                .and_then(|out| VmStatus::parse(&out))
        };
        lock(&self.res.seen).insert(
            vm.server.clone(),
            Seen {
                status: status.clone(),
                at: Instant::now(),
            },
        );
        if let Ok(st) = &status {
            for card in reconcile_pins(&self.cell.get(), &vm.server, st, &self.stored()) {
                tracing::info!(
                    "card {card}: pinned to the host on {} (a rollback, or from before the setting): its residence is now host",
                    vm.host
                );
                let _ = self.store.set_card_residence(
                    &card,
                    HOST,
                    "pin",
                    "the host's residence-pin file",
                    now_ms(),
                );
            }
        }
        status
    }

    fn residence_of(&self, c: &ControlConfig, card: &str) -> Option<CardResidence> {
        let vm = vm_of_card(c, card)?;
        if !c.cards.get(card)?.managed {
            return None;
        }
        let seen = lock(&self.res.seen)
            .get(&vm.server)
            .and_then(|s| s.status.clone().ok());
        // In the VM's config is where it lives; before the first status, where it is seen.
        let in_vm = match &seen {
            Some(st) => st.cards.iter().any(|x| x == card),
            None => crate::control::satellite_host(card).is_some(),
        };
        Some(CardResidence {
            desired: desired(c, self.stored().get(card).map(String::as_str), card),
            observed: if in_vm {
                vm.server.clone()
            } else {
                HOST.into()
            },
            options: vec![HOST.into(), vm.server.clone()],
            moving: lock(&self.res.moving).as_deref() == Some(card),
        })
    }

    fn vm_view(&self, vm: &VmRef) -> VmView {
        let seen = lock(&self.res.seen).get(&vm.server).cloned();
        let (status, cards, error) = match seen.map(|s| s.status) {
            Some(Ok(st)) => (
                if st.running { "running" } else { "stopped" },
                st.cards,
                None,
            ),
            Some(Err(e)) => ("unknown", Vec::new(), Some(e)),
            None => ("unknown", Vec::new(), None),
        };
        let stops_at = lock(&self.res.auto)
            .get(&vm.server)
            .and_then(|a| a.empty_since)
            .map(|t| t + vm.vm.stop_after_seconds as i64 * 1000);
        VmView {
            id: vm.vm.id,
            host: vm.host.clone(),
            status: status.into(),
            lifecycle: vm.vm.lifecycle.as_str().into(),
            stop_after_seconds: vm.vm.stop_after_seconds,
            cards,
            stops_at,
            error,
        }
    }

    /// The state view's residence fields (from what was last seen: this never asks the host).
    pub fn decorate_residence(&self, state: &mut StateView) {
        let c = self.cell.get();
        for srv in state.servers.iter_mut() {
            if let Some(vm) = vm_ref(&c, &srv.id) {
                srv.vm = Some(self.vm_view(&vm));
            }
            for card in srv.cards.iter_mut() {
                card.residence = self.residence_of(&c, &card.id);
            }
        }
    }

    fn new_job(&self, kind: &str, target: &str, who: &str, plan: &Value) -> String {
        let id = format!(
            "{}-{kind}-{}",
            chrono::Utc::now().format("%Y%m%dT%H%M%SZ"),
            target.replace([' ', '>', '/'], "")
        );
        let now = now_s();
        if let Err(e) = self.store.insert_job(&JobRow {
            id: id.clone(),
            server: self.server.clone(),
            kind: kind.into(),
            target: target.into(),
            from_layout: String::new(),
            requested_by: who.chars().take(80).collect(),
            state: JobState::Running,
            created: now,
            started: Some(now),
            ended: None,
            plan_json: Some(plan.to_string()),
            error: None,
        }) {
            tracing::warn!("router.db: job {id}: {e}");
        }
        id
    }

    fn end_job(&self, id: &str, r: &Result<(), String>) {
        let (state, err) = match r {
            Ok(()) => (JobState::Done, None),
            Err(e) => (JobState::Failed, Some(e.as_str())),
        };
        let _ = self.store.update_job_state(id, state, now_s(), err);
    }

    fn job_json(&self, id: &str, kind: &str, target: &str, who: &str) -> Value {
        json!({"id": id, "server": self.server, "kind": kind, "target": target,
               "requestedBy": who, "state": "running", "started": now_ms(), "steps": []})
    }

    fn offline_now(&self) -> Vec<String> {
        self.store.offline_cards().unwrap_or_default()
    }

    pub async fn residence_get(&self, card: &str) -> ApiResult<Value> {
        let c = self.cell.get();
        if !c.cards.contains_key(card) {
            return Err(ApiError::new(404, format!("unknown card {card}")));
        }
        let Some(vm) = vm_of_card(&c, card) else {
            return Err(ApiError::new(
                409,
                format!("card {card} has no managed VM to live in (its residence is fixed)"),
            ));
        };
        let status = self.vm_status(&vm, FRESH).await;
        let r = self.residence_of(&c, card);
        Ok(json!({
            "card": card,
            "residence": r,
            "vm": {"server": vm.server, "view": self.vm_view(&vm)},
            "error": status.err(),
        }))
    }

    pub async fn residence_set(
        &self,
        card: &str,
        to: &str,
        confirm: bool,
        reason: &str,
        who: &str,
    ) -> ApiResult<Value> {
        let c = self.cell.get();
        if !c.cards.contains_key(card) {
            return Err(ApiError::new(404, format!("unknown card {card}")));
        }
        let vm = vm_of_card(&c, card).ok_or_else(|| {
            ApiError::new(409, format!("card {card} has no managed VM to live in"))
        })?;
        let status = self
            .vm_status(&vm, Duration::ZERO)
            .await
            .map_err(|e| ApiError::new(502, format!("the VM's host did not answer: {e}")))?;
        let plan: MovePlan = plan_move(&c, card, to, &status, &self.offline_now())
            .map_err(|e| ApiError::new(400, e))?;
        if !confirm {
            return Ok(json!({"confirmed": false, "plan": plan,
                "note": "nothing was changed; send the same request with \"confirm\": true to carry it out"}));
        }
        let Ok(guard) = self.res.busy.clone().try_lock_owned() else {
            return Err(ApiError::new(
                409,
                "a card move or a VM start/stop is already running",
            ));
        };
        let target = format!("{card} -> {}", plan.to);
        let who_s = if reason.is_empty() {
            who.to_string()
        } else {
            format!("{who}: {}", reason.chars().take(120).collect::<String>())
        };
        let job = self.new_job("residence", &target, who, &json!(plan));
        let _ = self.store.audit(
            now_ms(),
            who,
            "card.residence",
            &plan.from,
            &plan.to,
            &plan.summary,
            reason,
        );
        let ops = LiveOps {
            a: self.clone(),
            job: job.clone(),
            who: who_s,
            clock: StepClock::new(now_s()),
        };
        *lock(&self.res.moving) = Some(card.to_string());
        let (a, plan2, who2) = (self.clone(), plan.clone(), who.to_string());
        tokio::spawn(async move {
            let _guard = guard;
            let r = run_move(&ops, &c, &plan2, &status, &who2).await;
            *lock(&a.res.moving) = None;
            // where everything is now (the state view and the auto rule read it)
            let _ = a.vm_status(&vm, Duration::ZERO).await;
            let r = r.map(|rep| {
                if !rep.not_ready.is_empty() {
                    ops.step(
                        "engines not ready in time",
                        false,
                        &rep.not_ready.join(", "),
                    );
                }
            });
            a.end_job(&ops.job, &r);
            match &r {
                Ok(()) => tracing::info!(job = %ops.job, "{}", plan2.summary),
                Err(e) => tracing::error!(job = %ops.job, "card {} move: {e}", plan2.card),
            }
        });
        Ok(json!({"confirmed": true, "plan": plan,
                  "job": self.job_json(&job, "residence", &target, who)}))
    }

    pub async fn vm_get(&self, server: &str) -> ApiResult<Value> {
        let c = self.cell.get();
        let vm = vm_ref(&c, server).ok_or_else(|| {
            ApiError::new(
                404,
                format!("server {server} has no [servers.{server}.vm] table"),
            )
        })?;
        let status = self.vm_status(&vm, FRESH).await;
        Ok(json!({"server": server, "vm": self.vm_view(&vm),
                  "assignable": cards_of(&c, server), "error": status.err()}))
    }

    pub async fn vm_act(
        &self,
        server: &str,
        action: &str,
        confirm: bool,
        who: &str,
    ) -> ApiResult<Value> {
        let c = self.cell.get();
        let vm = vm_ref(&c, server).ok_or_else(|| {
            ApiError::new(
                404,
                format!("server {server} has no [servers.{server}.vm] table"),
            )
        })?;
        let start = action == "start";
        let status = self
            .vm_status(&vm, Duration::ZERO)
            .await
            .map_err(|e| ApiError::new(502, format!("the VM's host did not answer: {e}")))?;
        let plan = plan_vm(&c, &vm, start, &status, &self.offline_now());
        if !confirm {
            return Ok(json!({"confirmed": false, "plan": plan,
                "note": "nothing was changed; send the same request with \"confirm\": true to carry it out"}));
        }
        if plan.already {
            return Ok(json!({"confirmed": true, "plan": plan}));
        }
        let Ok(guard) = self.res.busy.clone().try_lock_owned() else {
            return Err(ApiError::new(
                409,
                "a card move or a VM start/stop is already running",
            ));
        };
        let kind = if start { "vm-start" } else { "vm-stop" };
        let job = self.new_job(kind, server, who, &json!(plan));
        let _ = self.store.audit(
            now_ms(),
            who,
            if start { "vm.start" } else { "vm.stop" },
            "",
            "",
            &plan.summary,
            "",
        );
        let ops = LiveOps {
            a: self.clone(),
            job: job.clone(),
            who: who.to_string(),
            clock: StepClock::new(now_s()),
        };
        // A start brings back the cards the stop took offline (its reason is on the card).
        let back: Vec<String> = if start {
            let mark = stop_mark(vm.vm.id);
            plan.affected
                .iter()
                .filter(|card| {
                    self.store
                        .card_admin(card)
                        .is_ok_and(|r| r.state == CardAdmin::Offline && r.reason.starts_with(&mark))
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let (a, plan2, who2, vm2) = (self.clone(), plan.clone(), who.to_string(), vm.clone());
        tokio::spawn(async move {
            let _guard = guard;
            let r = if start {
                run_vm_start(&ops, &vm2, &back, &who2).await
            } else {
                run_vm_stop(&ops, &vm2, &plan2, &who2).await
            };
            let _ = a.vm_status(&vm2, Duration::ZERO).await;
            a.end_job(&ops.job, &r);
            if let Err(e) = &r {
                tracing::error!(job = %ops.job, "{e}");
            }
        });
        Ok(json!({"confirmed": true, "plan": plan,
                  "job": self.job_json(&job, kind, server, who)}))
    }

    /// One tick: every VM's status (and pins), then the auto rule. Never during a switch, a
    /// move or a start/stop someone asked for.
    pub async fn residence_tick(&self) {
        let c = self.cell.get();
        for vm in vms(&c).into_iter().filter(|v| v.host == self.server) {
            if self.orch.busy() {
                return;
            }
            let Ok(guard) = self.res.busy.clone().try_lock_owned() else {
                return;
            };
            let Ok(status) = self.vm_status(&vm, Duration::ZERO).await else {
                continue;
            };
            let known = cards_of(&c, &vm.server);
            let offline = self.offline_now();
            let wanting: Vec<String> = status
                .cards
                .iter()
                .filter(|x| known.contains(x) && !offline.contains(x))
                .cloned()
                .collect();
            let act = {
                let mut all = lock(&self.res.auto);
                let st = all.entry(vm.server.clone()).or_default();
                auto_decide(&vm.vm, &status, &known, &wanting, st, now_ms())
            };
            let (kind, start) = match act {
                Auto::Nothing => continue,
                Auto::Start => ("vm-start", true),
                Auto::Stop => ("vm-stop", false),
            };
            let plan = plan_vm(&c, &vm, start, &status, &offline);
            let job = self.new_job(kind, &vm.server, "auto", &json!(plan));
            let ops = LiveOps {
                a: self.clone(),
                job: job.clone(),
                who: "auto".into(),
                clock: StepClock::new(now_s()),
            };
            tracing::info!(job = %job, "lifecycle auto: {}", plan.summary);
            let r = if start {
                // the cards that live in it are online already: nothing to bring back
                run_vm_start(&ops, &vm, &[], "auto").await
            } else {
                run_vm_stop(&ops, &vm, &plan, "auto").await
            };
            let _ = self.vm_status(&vm, Duration::ZERO).await;
            self.end_job(&job, &r);
            drop(guard);
        }
    }
}

/// How a stop marks the cards it takes offline (the start looks for it).
fn stop_mark(vm_id: u32) -> String {
    format!("VM {vm_id} stopped")
}
