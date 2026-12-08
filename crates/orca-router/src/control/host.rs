//! The real GPU host for the switch orchestrator: [`crate::switch::HostOps`] over the
//! executors, the drivers and the engines' own HTTP endpoints (ROUTER-CONFIG.md 5).
//!
//! Every host-side step is a driver command or a builtin sent through the server's executor
//! (local, or SSH to `hostctl serve`), so a strict host only ever sees allowlisted commands.
//! Health and the verify chat go straight to the engine's port, never through routes, and the
//! verify chat carries `x-abhoth-no-switch` so it cannot cause an on-demand switch.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde_json::{Value, json};

use super::driver::{Cmd, EngineDriver, Observed as DriverObserved};
use super::exec::{Cancel, ExecError, ExecOutput, Executor, Scrubber};
use super::hostd::HostdClient;
use super::schema::{self, ControlConfig};
use super::telemetry::{self, TelemetryCache};
use super::template::{self, TplValue};
use super::{drivers, resolve};
use crate::switch::{
    CardSpec, Clocks, Health, HostError, HostOps, HostResult, Observed, Spec, wiring,
};

/// The header that marks a request that must never trigger an on-demand switch.
pub const NO_SWITCH_HEADER: &str = "x-abhoth-no-switch";

/// How long a model restore from the archive may run. Never over the host's default limit
/// (hostctl refuses longer requests: "timeout over the host's 7200 s limit"), so a switch that
/// restores a model is not refused before it starts.
pub(crate) const RESTORE_TIMEOUT: Duration =
    Duration::from_secs(super::hostctl::DEFAULT_MAX_TIMEOUT_SECONDS);

pub struct ExecHost {
    cfg: RwLock<Arc<ControlConfig>>,
    pub server: String,
    exec: Arc<dyn Executor>,
    hostd: Arc<dyn HostdClient>,
    http: reqwest::Client,
    /// The engines' API key (health and verify), when they have one.
    engine_key: Option<String>,
    scrubber: Scrubber,
    /// Lock owner id for this router process.
    owner: String,
    pub telemetry: TelemetryCache,
    /// The layout `router.db` says is active (to adopt unlabelled instances by it).
    pub active: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    /// Keep-in-RAM copies: when each was last used (`ram-stage.json`).
    pub stage_book: Arc<super::stage::Book>,
    /// One staging step at a time on this server (a switch's copy, an eviction, the tick).
    stage_lock: tokio::sync::Mutex<()>,
    /// UUIDs (lower case) this server's own nvidia-smi listed at the last poll: a card with a
    /// satellite that is not among them is in its VM (see [`schema::Card::satellite`]).
    on_host: std::sync::Mutex<Option<std::collections::BTreeSet<String>>>,
    /// Called when a satellite card's site changes (re-applies the data plane's overlay).
    pub on_moved: std::sync::OnceLock<Arc<dyn Fn() + Send + Sync>>,
    /// What this router started on each card (`card-defs.json`): the base for drift (4.9).
    pub def_book: Arc<super::cell::DefBook>,
}

/// A container label as observed (JSON, or a string holding it) is the one rendered.
fn same_label(raw: &Value, rendered: &Value) -> bool {
    raw == rendered
        || raw
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .is_some_and(|v| &v == rendered)
}

fn herr(what: &str, e: impl std::fmt::Display) -> HostError {
    HostError(format!("{what}: {e}"))
}

impl ExecHost {
    pub fn new(
        cfg: Arc<ControlConfig>,
        server: &str,
        exec: Arc<dyn Executor>,
        hostd: Arc<dyn HostdClient>,
        engine_key: Option<String>,
        scrubber: Scrubber,
    ) -> Self {
        Self {
            cfg: RwLock::new(cfg),
            server: server.into(),
            exec,
            hostd,
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(3))
                .build()
                .expect("http client"),
            engine_key,
            scrubber,
            owner: format!("router-{}", std::process::id()),
            telemetry: TelemetryCache::default(),
            active: Arc::new(|| None),
            stage_book: Arc::new(super::stage::Book::default()),
            stage_lock: tokio::sync::Mutex::new(()),
            on_host: std::sync::Mutex::new(None),
            on_moved: std::sync::OnceLock::new(),
            def_book: Arc::new(super::cell::DefBook::default()),
        }
    }

    /// `card`'s start commands for `spec` as the config renders them now, where the card is
    /// now: (allowlist ids, scrubbed text, the container's spec label).
    pub async fn rendered(
        &self,
        card: &str,
        spec: &CardSpec,
    ) -> HostResult<(Vec<String>, Vec<String>, Value)> {
        let c0 = self.cfg();
        let site = self.site(&c0, card).await;
        let c = Self::cfg_on(&c0, card, &site);
        let s = Self::schema_spec(spec);
        let cmds = resolve::start_commands(&c, card, &s).map_err(|e| herr(card, e))?;
        let label = resolve::flat_spec(&c, &s).unwrap_or(Value::Null);
        Ok((
            cmds.iter().map(|x| x.id.clone()).collect(),
            cmds.iter().map(|x| self.scrubber.scrub(x.text())).collect(),
            label,
        ))
    }

    fn book_start(
        &self,
        card: &str,
        spec: &CardSpec,
        ids: Vec<String>,
        words: Vec<String>,
        label: Value,
    ) {
        self.def_book.set(
            card,
            super::cell::DefEntry {
                spec: spec.clone(),
                label,
                def: super::cell::fingerprint(&ids),
                words,
                at: chrono::Utc::now().timestamp_millis(),
            },
        );
    }

    /// Adopt what runs (at the control plane's start): a running card with no entry, or one
    /// whose entry is not what runs now, is taken to run what the config renders now (as the
    /// router has always adopted running engines). Cards that match their entry keep it, so a
    /// config edited while the router was down still shows as drift.
    pub async fn adopt_defs(&self, running: &Spec) {
        for (card, spec) in running {
            if spec.is_off() || spec.detail.contains_key("unknown") {
                continue;
            }
            if self.def_book.get(card).is_some_and(|b| b.spec == *spec) {
                continue;
            }
            match self.rendered(card, spec).await {
                Ok((ids, words, label)) => self.book_start(card, spec, ids, words, label),
                Err(e) => tracing::warn!("{card}: definition not recorded: {}", e.0),
            }
        }
    }

    /// Drift (4.9): the cards whose running definition differs from what `target` (the
    /// active layout, offline cards off) renders now. Only cards that run what this router
    /// started and still want an engine; nothing is restarted here.
    pub async fn drift(&self, running: &Spec, target: &Spec) -> Vec<super::cell::Drift> {
        let mut out = Vec::new();
        for (card, want) in target {
            let Some(have) = running.get(card) else {
                continue;
            };
            if want.is_off() || have.is_off() || have.detail.contains_key("unknown") {
                continue;
            }
            let Some(b) = self.def_book.get(card).filter(|b| b.spec == *have) else {
                continue;
            };
            let show = |s: &CardSpec| format!("{}/{}/{}", s.engine, s.profile, s.model);
            let reason = if have != want {
                format!("{} -> {}", show(have), show(want))
            } else {
                match self.rendered(card, want).await {
                    Ok((ids, words, _)) if super::cell::fingerprint(&ids) != b.def => {
                        super::cell::word_diff(&b.words, &words, 300)
                    }
                    Ok(_) => continue,
                    Err(e) => format!("does not render now: {}", e.0),
                }
            };
            out.push(super::cell::Drift {
                card: card.clone(),
                before: show(have),
                after: show(want),
                reason,
            });
        }
        out
    }

    /// Where `card`'s engine commands, hooks and telemetry go now: this server, or the card's
    /// satellite VM while the card is observed there (its UUID is missing from this server's
    /// nvidia-smi). Unknown (no telemetry): this server.
    pub async fn site(&self, c: &ControlConfig, card: &str) -> String {
        let Some((uuid, sat)) = c.cards.get(card).and_then(|x| {
            x.satellite
                .as_ref()
                .map(|s| (x.gpu_uuid.clone(), s.server.clone()))
        }) else {
            return self.server.clone();
        };
        let _ = self.poll_telemetry().await;
        match self
            .on_host
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            Some(seen) if !seen.contains(&uuid.to_ascii_lowercase()) => sat,
            _ => self.server.clone(),
        }
    }

    /// The config `card`'s commands are rendered with on `site` (its satellite's CPU numbering,
    /// no host NUMA pinning there).
    fn cfg_on(c: &Arc<ControlConfig>, card: &str, site: &str) -> Arc<ControlConfig> {
        match super::satellite_view(c, card, site) {
            Some(v) => Arc::new(v),
            None => c.clone(),
        }
    }

    /// Copy the files `spec`'s model keeps in RAM (nothing when it keeps none). `keep`: what
    /// runs and what the switch starts (never evicted). Messages are the job's steps.
    pub async fn stage(
        &self,
        spec: &CardSpec,
        keep: &[&CardSpec],
        allow_evict: bool,
        progress: &(dyn Fn(String) + Send + Sync),
    ) -> HostResult<Vec<String>> {
        let c = self.cfg();
        let Some(plan) =
            super::stage::plan(&c, &self.server, &spec.model, &spec.engine).map_err(HostError)?
        else {
            return Ok(Vec::new());
        };
        let keep = super::stage::paths_in_use(
            &c,
            &self.server,
            keep.iter()
                .chain([&spec])
                .map(|s| (s.engine.as_str(), s.model.as_str())),
        );
        let _one = self.stage_lock.lock().await;
        super::stage::ensure(
            self.exec.as_ref(),
            &c,
            &self.server,
            &plan,
            &keep,
            &self.stage_book,
            allow_evict,
            progress,
        )
        .await
        .map_err(HostError)
    }

    fn in_use(
        &self,
        c: &ControlConfig,
        running: &crate::switch::Spec,
    ) -> std::collections::BTreeSet<String> {
        super::stage::paths_in_use(
            c,
            &self.server,
            running
                .values()
                .map(|s| (s.engine.as_str(), s.model.as_str())),
        )
    }

    /// RAM pressure: evict idle copies when RAM available is under the floor (reconcile).
    pub async fn stage_tick(&self, running: &crate::switch::Spec) -> Result<Vec<String>, String> {
        let c = self.cfg();
        let keep = self.in_use(&c, running);
        let Ok(_one) = self.stage_lock.try_lock() else {
            return Ok(Vec::new()); // a switch is staging: it does its own room-making
        };
        super::stage::tick(
            self.exec.as_ref(),
            &c,
            &self.server,
            &keep,
            &self.stage_book,
        )
        .await
    }

    /// The admin view of the stage area.
    pub async fn stage_view(&self, running: &crate::switch::Spec) -> Value {
        let c = self.cfg();
        let keep = self.in_use(&c, running);
        super::stage::view(
            self.exec.as_ref(),
            &c,
            &self.server,
            &keep,
            &self.stage_book,
        )
        .await
    }

    /// Stage a model's files now (the admin's "stage now"; also how a model is warmed before
    /// a switch). Never evicts a copy what runs needs.
    pub async fn stage_now(
        &self,
        model: &str,
        engine: &str,
        running: &crate::switch::Spec,
    ) -> HostResult<Vec<String>> {
        let spec = CardSpec::new(engine, "", model, 0);
        let keep: Vec<&CardSpec> = running.values().collect();
        self.stage(&spec, &keep, true, &|m| tracing::info!("{m}"))
            .await
    }

    /// Evict one copy (refused while an engine needs it).
    pub async fn stage_evict(
        &self,
        path: &str,
        running: &crate::switch::Spec,
    ) -> Result<String, String> {
        let c = self.cfg();
        let keep = self.in_use(&c, running);
        let _one = self.stage_lock.lock().await;
        super::stage::evict(
            self.exec.as_ref(),
            &c,
            &self.server,
            path,
            &keep,
            &self.stage_book,
        )
        .await
    }

    /// Swap in a reloaded config (switches in progress keep the one they started with).
    pub fn set_config(&self, c: Arc<ControlConfig>) {
        *self.cfg.write().unwrap_or_else(|e| e.into_inner()) = c;
    }

    fn cfg(&self) -> Arc<ControlConfig> {
        self.cfg.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn schema_spec(s: &CardSpec) -> schema::CardSpec {
        schema::CardSpec {
            engine: s.engine.clone(),
            profile: s.profile.clone(),
            model: s.model.clone(),
            devices: s.devices.clone(),
        }
    }

    async fn run(&self, cmd: &Cmd) -> HostResult<ExecOutput> {
        let server = self.server.clone();
        self.run_on(&server, cmd).await
    }

    async fn run_on(&self, site: &str, cmd: &Cmd) -> HostResult<ExecOutput> {
        let out = self
            .exec
            .run(cmd.request(site), &Cancel::new())
            .await
            .map_err(|e| herr(&cmd.id, e))?;
        if !out.ok() && !cmd.allow_fail {
            return Err(herr(&cmd.id, out.summary()));
        }
        Ok(out)
    }

    /// A residence command (4.13) on this server, as root: its stdout, or what it printed
    /// and why it failed. These run for minutes (a VM start pins all its RAM first).
    pub async fn run_residence(&self, cmd: &Cmd) -> Result<String, String> {
        match self
            .exec
            .run(cmd.request(&self.server), &Cancel::new())
            .await
        {
            Ok(o) if o.ok() => Ok(o.stdout),
            Ok(o) => Err(self.scrubber.scrub(&format!(
                "{}
{}
{}",
                o.summary(),
                o.stdout.trim_end(),
                o.stderr.trim_end()
            ))),
            Err(e) => Err(e.to_string()),
        }
    }

    async fn builtin(
        &self,
        name: &str,
        args: Value,
        root: bool,
        timeout: Duration,
    ) -> HostResult<ExecOutput> {
        self.run(&Cmd::builtin(name, args, root, timeout)).await
    }

    async fn builtin_on(
        &self,
        site: &str,
        name: &str,
        args: Value,
        root: bool,
        timeout: Duration,
    ) -> HostResult<ExecOutput> {
        self.run_on(site, &Cmd::builtin(name, args, root, timeout))
            .await
    }

    fn driver(
        &self,
        c: &ControlConfig,
        engine: &str,
    ) -> HostResult<(Box<dyn EngineDriver>, schema::Engine)> {
        let e = c
            .engines
            .get(engine)
            .ok_or_else(|| HostError(format!("unknown engine {engine}")))?
            .clone();
        Ok((drivers::for_engine(&e), e))
    }

    fn card_uuid(&self, c: &ControlConfig, card: &str) -> HostResult<String> {
        c.cards
            .get(card)
            .map(|x| x.gpu_uuid.clone())
            .ok_or_else(|| HostError(format!("unknown card {card}")))
    }

    fn engine_base(
        &self,
        c: &ControlConfig,
        site: &str,
        card: &str,
        spec: &CardSpec,
    ) -> HostResult<(String, schema::Engine, resolve_out::R)> {
        let r = resolve::resolve(c, card, &Self::schema_spec(spec)).map_err(|e| herr(card, e))?;
        let host = c
            .servers
            .get(site)
            .map(|s| s.host.clone())
            .unwrap_or_else(|| "127.0.0.1".into());
        let host = if c
            .servers
            .get(site)
            .is_some_and(|s| s.exec == schema::ExecKind::Local)
        {
            "127.0.0.1".to_string()
        } else {
            host
        };
        let e = c.engines[&spec.engine].clone();
        Ok((format!("http://{host}:{}", r.port), e, r))
    }

    /// One status read of `engine`'s instance on `card`.
    async fn status(
        &self,
        c: &ControlConfig,
        card: &str,
        engine: &str,
    ) -> HostResult<(DriverObserved, String)> {
        let (d, _) = self.driver(c, engine)?;
        let iref = resolve::instance_ref(c, card, engine).map_err(|e| herr(card, e))?;
        let cmd = d.status(&iref).map_err(|e| herr(card, e))?;
        let site = self.site(c, card).await;
        let out = self
            .exec
            .run(cmd.request(&site), &Cancel::new())
            .await
            .map_err(|e| herr(&cmd.id, e))?;
        let o = d.parse_status(&iref, &out).map_err(|e| herr(card, e))?;
        Ok((o, iref.name))
    }

    /// GPU telemetry, refreshed when stale.
    pub async fn poll_telemetry(&self) -> HostResult<Vec<telemetry::GpuSample>> {
        if let Some(s) = self.telemetry.fresh(&self.server) {
            return Ok(s);
        }
        self.poll_now().await
    }

    /// A poll now, whatever the cache holds (after a card moved between the host and its VM).
    pub async fn repoll(&self) -> HostResult<()> {
        self.poll_now().await.map(|_| ())
    }

    /// One poll of this server, plus each satellite that holds one of its cards now (those
    /// cards' samples are listed here, as if local: dashboards and clocks follow the card).
    async fn poll_now(&self) -> HostResult<Vec<telemetry::GpuSample>> {
        let out = self
            .builtin("telemetry", json!({}), false, Duration::from_secs(20))
            .await?;
        let mut s = telemetry::parse(&out.stdout);
        let seen: std::collections::BTreeSet<String> =
            s.iter().map(|g| g.uuid.to_ascii_lowercase()).collect();
        let c = self.cfg();
        let mut away: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        for card in c.managed_cards(&self.server) {
            let x = &c.cards[card];
            if let Some(sat) = &x.satellite
                && !seen.contains(&x.gpu_uuid.to_ascii_lowercase())
            {
                away.entry(sat.server.clone())
                    .or_default()
                    .push(x.gpu_uuid.to_ascii_lowercase());
            }
        }
        // Where the data plane reaches each satellite-capable card now (the overlay reads it).
        let mut moved = false;
        for card in c.managed_cards(&self.server) {
            let x = &c.cards[card];
            let Some(sat) = &x.satellite else { continue };
            let host = (!seen.contains(&x.gpu_uuid.to_ascii_lowercase()))
                .then(|| c.servers.get(&sat.server).map(|s| s.host.clone()))
                .flatten();
            if super::set_satellite_site(card, host.clone()) {
                tracing::info!(
                    "card {card}: now {}",
                    host.map(|h| format!("in its satellite {} ({h})", sat.server))
                        .unwrap_or_else(|| format!("on {}", self.server))
                );
                moved = true;
            }
        }
        if moved && let Some(f) = self.on_moved.get() {
            f();
        }
        *self.on_host.lock().unwrap_or_else(|e| e.into_inner()) = Some(seen);
        for (sat, uuids) in away {
            match self
                .builtin_on(&sat, "telemetry", json!({}), false, Duration::from_secs(20))
                .await
            {
                Ok(o) => s.extend(
                    telemetry::parse(&o.stdout)
                        .into_iter()
                        .filter(|g| uuids.contains(&g.uuid.to_ascii_lowercase())),
                ),
                Err(e) => tracing::debug!("telemetry from satellite {sat}: {e}"),
            }
        }
        self.telemetry.put(&self.server, s.clone());
        Ok(s)
    }

    async fn sample(&self, card: &str, fresh: bool) -> HostResult<telemetry::GpuSample> {
        let c = self.cfg();
        let uuid = self.card_uuid(&c, card)?;
        let samples = if fresh {
            self.poll_now().await?
        } else {
            self.poll_telemetry().await?
        };
        samples
            .into_iter()
            .find(|s| s.uuid.eq_ignore_ascii_case(&uuid))
            .ok_or_else(|| HostError(format!("card {card}: {uuid} not in nvidia-smi")))
    }

    /// Variables for hook parameters: the card's base variables plus `lanes`.
    fn hook_vars(
        &self,
        c: &ControlConfig,
        card: &str,
        spec: &CardSpec,
    ) -> HostResult<template::Vars> {
        let mut v = resolve::base_vars(c, card, &spec.engine).map_err(|e| herr(card, e))?;
        v.insert("lanes".into(), TplValue::Word(spec.lanes.to_string()));
        v.insert("profile".into(), TplValue::Word(spec.profile.clone()));
        v.insert("model".into(), TplValue::Word(spec.model.clone()));
        Ok(v)
    }

    fn render_params(
        params: &indexmap::IndexMap<String, Value>,
        vars: &template::Vars,
    ) -> HostResult<Value> {
        let mut m = serde_json::Map::new();
        for (k, v) in params {
            let v = match v {
                Value::String(s) => {
                    Value::String(template::render_word(s, vars).map_err(|e| herr(k, e))?)
                }
                other => other.clone(),
            };
            m.insert(k.clone(), v);
        }
        Ok(Value::Object(m))
    }

    async fn run_hook(
        &self,
        c: &ControlConfig,
        site: &str,
        h: &schema::Hook,
        vars: &template::Vars,
    ) -> HostResult<String> {
        let timeout = Duration::from_secs(h.timeout.unwrap_or(120));
        if let Some(b) = &h.builtin {
            let args = Self::render_params(&h.params, vars)?;
            let root = super::builtins::WRITES.contains(&b.as_str());
            let out = self.builtin_on(site, b, args, root, timeout).await?;
            return Ok(format!("{b}: {}", out.stdout.trim()));
        }
        if let Some(name) = &h.command {
            // Server templates are exported as written (`hostctl export`): no variables.
            let text = c
                .servers
                .get(site)
                .and_then(|s| s.templates.get(name))
                .ok_or_else(|| HostError(format!("no template {name} on {site}")))?;
            let out = self
                .run_on(
                    site,
                    &Cmd::shell(
                        &format!("template:{name}"),
                        text.clone(),
                        false,
                        Duration::from_secs(60),
                    ),
                )
                .await?;
            return Ok(format!("{name}: {}", out.stdout.trim()));
        }
        Ok(String::new())
    }

    fn get(&self, url: &str, timeout: Duration) -> reqwest::RequestBuilder {
        let mut r = self.http.get(url).timeout(timeout);
        if let Some(k) = &self.engine_key {
            r = r.bearer_auth(k);
        }
        r
    }

    /// The last lines of an instance's log, secrets scrubbed.
    async fn log_tail(&self, c: &ControlConfig, card: &str, engine: &str) -> String {
        let Ok((d, _)) = self.driver(c, engine) else {
            return String::new();
        };
        let Ok(iref) = resolve::instance_ref(c, card, engine) else {
            return String::new();
        };
        let Ok(cmd) = d.logs(&iref, super::hostctl::LOG_LINES) else {
            return String::new();
        };
        let site = self.site(c, card).await;
        match self.exec.run(cmd.request(&site), &Cancel::new()).await {
            Ok(o) => {
                let text = format!("{}{}", o.stdout, o.stderr);
                let tail: Vec<&str> = text.lines().rev().take(15).collect();
                self.scrubber
                    .scrub(&tail.into_iter().rev().collect::<Vec<_>>().join("\n"))
            }
            Err(e) => e.to_string(),
        }
    }
}

/// Local alias so the tuple type above stays readable.
mod resolve_out {
    pub type R = crate::control::driver::Resolved;
}

impl HostOps for ExecHost {
    fn started_as(&self, card: &str) -> Option<CardSpec> {
        self.def_book.get(card).map(|b| b.spec)
    }

    async fn observe(&self) -> HostResult<Observed> {
        let c = self.cfg();
        let cards: Vec<String> = c
            .managed_cards(&self.server)
            .into_iter()
            .map(String::from)
            .collect();
        let active = (self.active)().and_then(|l| wiring::target_spec(&c, &self.server, &l, &[]));
        let mut obs = Observed::default();
        let mut ours: Vec<String> = Vec::new();
        for card in &cards {
            let mut found: Option<CardSpec> = None;
            for (engine, e) in &c.engines {
                // D153: only engines that can run on this card (a port here), never external ones
                if e.port.get(card).is_none() || e.driver == schema::DriverKind::External {
                    continue;
                }
                // D153 phase 5: a standing engine is the standing supervisor's, never a layout's
                // (not observed as the card's spec, so no switch stops it), and its GPU use is ours
                if e.is_standing() {
                    if let Ok(i) = resolve::instance_ref(&c, card, engine) {
                        ours.push(i.name);
                    }
                    continue;
                }
                let (o, name) = self.status(&c, card, engine).await?;
                // An engine split off another shares its container name (`ninfer-merged` and
                // `ninfer` both run `ninfer-{card_lc}`): one container, seen once (its label
                // says which engine it is), never a "second engine on the card".
                if ours.contains(&name) {
                    continue;
                }
                ours.push(name.clone());
                if !o.running {
                    continue;
                }
                // Among specs that share the label, the active layout's card wins: a container
                // that runs what the layout wants is in sync (no drift, no restart).
                let want = active.as_ref().and_then(|a| a.get(card));
                // What this router started there, recognised by its label: the spec it was
                // started as, even once the config renders that label no more (an edited
                // definition is drift, never an unknown container).
                let booked = self.def_book.get(card).filter(|b| {
                    !b.label.is_null()
                        && o.spec_raw
                            .as_ref()
                            .is_some_and(|raw| same_label(raw, &b.label))
                        && (b.spec.engine == *engine
                            || resolve::instance_ref(&c, card, &b.spec.engine)
                                .is_ok_and(|i| i.name == name))
                });
                let spec = booked
                    .map(|b| b.spec)
                    .or_else(|| {
                        o.spec_raw
                            .as_ref()
                            .and_then(|raw| {
                                resolve::spec_from_label_preferring(&c, card, raw, |s| {
                                    want.is_some_and(|w| wiring::spec_of(&c, s) == *w)
                                })
                            })
                            .map(|s| wiring::spec_of(&c, &s))
                            .or_else(|| {
                                // No (known) label: adopt the active layout's spec when the engine matches.
                                active
                                    .as_ref()
                                    .and_then(|a| a.get(card))
                                    .filter(|s| {
                                        s.engine == *engine
                                            || resolve::instance_ref(&c, card, &s.engine)
                                                .is_ok_and(|i| i.name == name)
                                    })
                                    .cloned()
                            })
                    })
                    .unwrap_or_else(|| {
                        let mut s = CardSpec::new(engine, "", "", 0);
                        s.detail.insert(
                            "unknown".into(),
                            o.spec_raw
                                .as_ref()
                                .map(|v| v.to_string())
                                .unwrap_or_else(|| "no label".into()),
                        );
                        s
                    });
                if found.is_some() {
                    obs.foreign
                        .entry(card.clone())
                        .or_default()
                        .push(format!("{name} (second engine on the card)"));
                } else {
                    found = Some(spec);
                }
            }
            obs.spec
                .insert(card.clone(), found.unwrap_or_else(CardSpec::off));
        }
        // Compute holders that are not our instances (best effort: an older host without
        // compute-apps just reports none). Cards in a satellite VM are asked there.
        let mut sites: Vec<String> = vec![self.server.clone()];
        for card in &cards {
            let s = self.site(&c, card).await;
            if !sites.contains(&s) {
                sites.push(s);
            }
        }
        let mut apps: Vec<super::builtins::ComputeApp> = Vec::new();
        let mut any = false;
        for site in &sites {
            if let Ok(out) = self
                .builtin_on(
                    site,
                    "compute-apps",
                    json!({}),
                    true,
                    Duration::from_secs(30),
                )
                .await
                && let Ok(a) = serde_json::from_str::<Vec<super::builtins::ComputeApp>>(&out.stdout)
            {
                any = true;
                apps.extend(a);
            }
        }
        if any {
            let ignore = c
                .servers
                .get(&self.server)
                .map(|s| s.ignore_holders.clone())
                .unwrap_or_default();
            for card in &cards {
                let uuid = &c.cards[card].gpu_uuid;
                for a in apps
                    .iter()
                    .filter(|a| a.gpu_uuid.eq_ignore_ascii_case(uuid))
                {
                    let who = a
                        .container
                        .clone()
                        .unwrap_or_else(|| format!("pid {} ({})", a.pid, a.process));
                    if ours.contains(&who) || ignore.contains(&who) {
                        continue;
                    }
                    obs.foreign.entry(card.clone()).or_default().push(who);
                }
            }
        }
        Ok(obs)
    }

    async fn preconditions(&self, target: &Spec) -> Result<(), String> {
        let c0 = self.cfg();
        for (card, spec) in target {
            if spec.is_off() {
                continue;
            }
            let site = self.site(&c0, card).await;
            let c = Self::cfg_on(&c0, card, &site);
            let s = Self::schema_spec(spec);
            let r = resolve::resolve(&c, card, &s).map_err(|e| format!("card {card}: {e}"))?;
            let e = &c.engines[&spec.engine];
            drivers::for_engine(e)
                .start(&r)
                .map_err(|e| format!("card {card}: {e}"))?;
            // A model kept in RAM: its disk copy must be there (the RAM copy is made later).
            // A satellite VM keeps nothing in RAM for it (the host's stage is not there).
            let staged = if site == self.server {
                super::stage::plan(&c, &self.server, &spec.model, &spec.engine)
                    .map_err(|e| format!("card {card}: {e}"))?
            } else {
                None
            };
            let disk = staged.as_ref().and_then(|p| {
                r.model_file
                    .as_deref()
                    .and_then(|f| f.rsplit_once('/'))
                    .map(|(_, b)| p.source_of(b))
            });
            if let Some(path) = disk.as_ref().or(r.model_file.as_ref()) {
                let present = self
                    .builtin_on(
                        &site,
                        "file-exists",
                        json!({"path": path}),
                        false,
                        Duration::from_secs(20),
                    )
                    .await
                    .map_err(|e| e.to_string());
                let present = match present {
                    Ok(_) => true,
                    Err(e) if e.contains("does not exist") => false,
                    Err(e) => return Err(format!("card {card}: {e}")),
                };
                let restorable = c
                    .models
                    .get(&spec.model)
                    .and_then(|m| super::caps::artifact_for(&c, m, &spec.engine))
                    .is_some_and(|a| a.restore.is_some());
                if !present && !restorable {
                    return Err(format!(
                        "card {card}: model file {path} is missing and has no archive copy"
                    ));
                }
            }
        }
        Ok(())
    }

    async fn restore_models(&self, card: &str, spec: &CardSpec) -> HostResult<Vec<String>> {
        let c = self.cfg();
        if self.site(&c, card).await != self.server {
            return Ok(vec![]);
        }
        let r = resolve::resolve(&c, card, &Self::schema_spec(spec)).map_err(|e| herr(card, e))?;
        let Some(path) = r.model_file else {
            return Ok(vec![]);
        };
        let Some(restore) = c
            .models
            .get(&spec.model)
            .and_then(|m| super::caps::artifact_for(&c, m, &spec.engine))
            .and_then(|a| a.restore.clone())
        else {
            return Ok(vec![]);
        };
        let manifest = template::render_word(&restore.from_manifest, &r.iref.vars)
            .map_err(|e| herr(card, e))?;
        let out = self
            .builtin(
                "restore-file",
                json!({"path": path, "manifest": manifest}),
                true,
                RESTORE_TIMEOUT,
            )
            .await?;
        Ok(match out.stdout.trim() {
            "present" => vec![],
            rec => vec![format!(
                "restored {} from the archive (sha256 verified): {rec}",
                spec.model
            )],
        })
    }

    async fn stage_models(
        &self,
        card: &str,
        spec: &CardSpec,
        keep: &crate::switch::Spec,
        progress: tokio::sync::mpsc::UnboundedSender<String>,
    ) -> HostResult<Vec<String>> {
        if self.site(&self.cfg(), card).await != self.server {
            return Ok(vec![]);
        }
        let keep: Vec<&CardSpec> = keep.values().collect();
        self.stage(spec, &keep, true, &move |m| {
            let _ = progress.send(m);
        })
        .await
    }

    async fn lock(&self) -> HostResult<()> {
        let c = self.cfg();
        let locks = c
            .servers
            .get(&self.server)
            .map(|s| s.locks.clone())
            .unwrap_or_default();
        for l in locks {
            self.builtin("flock", json!({"path": l, "op": "acquire", "owner": self.owner, "wait_seconds": 120, "ttl_seconds": 3600}), true, Duration::from_secs(150))
                .await?;
        }
        Ok(())
    }

    async fn unlock(&self) {
        let c = self.cfg();
        let locks = c
            .servers
            .get(&self.server)
            .map(|s| s.locks.clone())
            .unwrap_or_default();
        for l in locks.iter().rev() {
            let _ = self
                .builtin(
                    "flock",
                    json!({"path": l, "op": "release", "owner": self.owner}),
                    true,
                    Duration::from_secs(30),
                )
                .await;
        }
    }

    async fn stop_once(&self, card: &str, spec: &CardSpec) -> HostResult<bool> {
        let c = self.cfg();
        let (d, e) = self.driver(&c, &spec.engine)?;
        let iref = resolve::instance_ref(&c, card, &spec.engine).map_err(|x| herr(card, x))?;
        let site = self.site(&c, card).await;
        for cmd in d
            .stop(&iref, Duration::from_secs(e.stop.timeout_seconds))
            .map_err(|x| herr(card, x))?
        {
            // A stop that fails is judged by the status read below, not by its exit code.
            let _ = self
                .exec
                .run(cmd.request(&site), &Cancel::new())
                .await
                .map_err(|x| herr(&cmd.id, x))?;
        }
        let (o, _) = self.status(&c, card, &spec.engine).await?;
        Ok(match e.stop.mode {
            schema::StopMode::Remove => !o.exists,
            schema::StopMode::Stop => !o.running,
        })
    }

    async fn gpu_used_mib(&self, card: &str) -> HostResult<u64> {
        self.sample(card, true)
            .await?
            .mem_used_mib
            .ok_or_else(|| HostError(format!("card {card}: memory.used not reported")))
    }

    async fn before_start(&self, card: &str, spec: &CardSpec) -> HostResult<Vec<String>> {
        let c0 = self.cfg();
        let site = self.site(&c0, card).await;
        let c = Self::cfg_on(&c0, card, &site);
        let (_, e) = self.driver(&c, &spec.engine)?;
        let vars = self.hook_vars(&c, card, spec)?;
        let mut notes = Vec::new();
        for h in e.prepare.iter().chain(&e.before_start) {
            let n = self.run_hook(&c, &site, h, &vars).await?;
            if !n.is_empty() {
                notes.push(n);
            }
        }
        Ok(notes)
    }

    async fn start(&self, card: &str, spec: &CardSpec) -> HostResult<()> {
        let c0 = self.cfg();
        let site = self.site(&c0, card).await;
        // Files kept in RAM are staged before the start (the switch did it already with
        // progress; a rollback's start lands here with nothing to copy, or copies without
        // evicting anything). Not for a card in its satellite VM.
        if site == self.server {
            for m in self.stage(spec, &[], false, &|_| {}).await? {
                tracing::info!("{card}: {m}");
            }
        } else {
            tracing::info!("{card}: in its satellite {site}: starting there");
        }
        let c = Self::cfg_on(&c0, card, &site);
        let s = Self::schema_spec(spec);
        let cmds = resolve::start_commands(&c, card, &s).map_err(|e| herr(card, e))?;
        for cmd in &cmds {
            self.run_on(&site, cmd).await?;
        }
        // The definition this card runs from now on (the base for drift).
        self.book_start(
            card,
            spec,
            cmds.iter().map(|x| x.id.clone()).collect(),
            cmds.iter().map(|x| self.scrubber.scrub(x.text())).collect(),
            resolve::flat_spec(&c, &s).unwrap_or(Value::Null),
        );
        Ok(())
    }

    async fn health(&self, card: &str, spec: &CardSpec) -> Health {
        let c = self.cfg();
        let site = self.site(&c, card).await;
        let (base, e, _) = match self.engine_base(&c, &site, card, spec) {
            Ok(x) => x,
            Err(err) => return Health::NotYet(err.0),
        };
        let url = format!("{base}{}", e.health.path);
        match self.get(&url, Duration::from_secs(5)).send().await {
            Ok(r) => {
                let status = r.status();
                let body = r.text().await.unwrap_or_default();
                let body_ok = e
                    .health
                    .expect_body
                    .as_ref()
                    .is_none_or(|want| body.contains(want.as_str()));
                if status.is_success() && body_ok {
                    Health::Ok
                } else {
                    Health::NotYet(format!(
                        "HTTP {}: {}",
                        status.as_u16(),
                        body.chars().take(120).collect::<String>()
                    ))
                }
            }
            Err(err) => {
                // Not answering: still starting, or gone (then fail fast with its log tail).
                match self.status(&c, card, &spec.engine).await {
                    Ok((o, _)) if !o.running => {
                        let mut why = self.log_tail(&c, card, &spec.engine).await;
                        if o.oom_killed {
                            why = format!("OOM-killed\n{why}");
                        }
                        Health::Exited(why)
                    }
                    _ => Health::NotYet(format!(
                        "not answering yet ({})",
                        if err.is_connect() {
                            "connect"
                        } else {
                            "timeout"
                        }
                    )),
                }
            }
        }
    }

    async fn verify_chat(&self, card: &str, spec: &CardSpec) -> Result<(), String> {
        let c = self.cfg();
        let site = self.site(&c, card).await;
        let (base, e, r) = self.engine_base(&c, &site, card, spec).map_err(|x| x.0)?;
        let body = json!({
            "model": r.served_id,
            "messages": [{"role": "user", "content": e.verify.prompt}],
            "max_tokens": e.verify.max_tokens,
            "stream": false,
        });
        let mut req = self
            .http
            .post(format!("{base}/v1/chat/completions"))
            .timeout(Duration::from_secs(e.verify.timeout_seconds))
            .header(NO_SWITCH_HEADER, "1")
            .json(&body);
        if let Some(k) = &self.engine_key {
            req = req.bearer_auth(k);
        }
        let resp = req
            .send()
            .await
            .map_err(|x| format!("verify chat on {card}: {x}"))?;
        let status = resp.status();
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() || v["choices"].as_array().is_none_or(|a| a.is_empty()) {
            return Err(format!(
                "verify chat on {card}: HTTP {} {}",
                status.as_u16(),
                self.scrubber
                    .scrub(&v.to_string())
                    .chars()
                    .take(200)
                    .collect::<String>()
            ));
        }
        // The engine is Ready: the clock controller re-asserts clocks and power now.
        if let Err(err) = self.hostd.engine_ready(&self.server, card).await {
            tracing::warn!("{err}");
        }
        Ok(())
    }

    async fn clocks(&self, card: &str) -> HostResult<Clocks> {
        let s = self.sample(card, true).await?;
        Ok(Clocks {
            max_sm_mhz: s
                .max_sm_mhz
                .ok_or_else(|| HostError(format!("card {card}: clocks.max.sm not reported")))?,
        })
    }

    async fn oom_kills(&self) -> HostResult<Vec<String>> {
        let out = self
            .builtin("oom-kills", json!({}), true, Duration::from_secs(30))
            .await?;
        serde_json::from_str(&out.stdout).map_err(|e| herr("oom-kills", e))
    }

    async fn gpu_power_hold(&self, secs: u64) -> HostResult<()> {
        let Some(gp) = self
            .cfg()
            .servers
            .get(&self.server)
            .and_then(|s| s.gpu_power.clone())
        else {
            return Ok(());
        };
        let url = format!("{}/hold?secs={secs}", gp.url.trim_end_matches('/'));
        self.http
            .get(&url)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|e| herr("gpu-power hold", e))?;
        Ok(())
    }

    async fn gpu_power_release(&self) {
        if let Some(gp) = self
            .cfg()
            .servers
            .get(&self.server)
            .and_then(|s| s.gpu_power.clone())
        {
            let url = format!("{}/hold?secs=0", gp.url.trim_end_matches('/'));
            let _ = self
                .http
                .get(&url)
                .timeout(Duration::from_secs(5))
                .send()
                .await;
        }
    }
}

/// Everything a server's control needs, built from the config: its executor (local or SSH),
/// the hostd client, the real host for the orchestrator, and the data plane's wake hook.
pub struct ServerControl {
    pub exec: Arc<dyn Executor>,
    pub hostd: Arc<dyn HostdClient>,
    pub host: Arc<ExecHost>,
    pub wake: Arc<dyn super::hostd::CardWake>,
}

/// Build [`ServerControl`] for `server`. Secrets come from `[secrets]` (files or env) and
/// feed the scrubber; `with_hostd` = the host runs `abhoth hostd`; `active` = the layout
/// `router.db` says is active (to adopt unlabelled instances by it).
pub fn for_server(
    c: Arc<ControlConfig>,
    server: &str,
    state_dir: &std::path::Path,
    with_hostd: bool,
    active: Arc<dyn Fn() -> Option<String> + Send + Sync>,
) -> Result<ServerControl, String> {
    use crate::control_api::resolve_secret;
    let values: Vec<String> = c
        .secrets
        .keys()
        .filter_map(|id| resolve_secret(&c, &format!("secret:{id}")))
        .filter_map(|b| String::from_utf8(b).ok())
        .collect();
    let scrubber = Scrubber::new(values);
    let execs = super::ssh::Executors::from_config(&c, state_dir, scrubber.clone(), |id| {
        c.secrets
            .get(id)
            .and_then(|s| s.file.clone())
            .map(std::path::PathBuf::from)
    })?;
    let exec: Arc<dyn Executor> = Arc::new(execs);
    let hostd: Arc<dyn HostdClient> = if with_hostd {
        Arc::new(super::hostd::ExecHostd::new(exec.clone()))
    } else {
        Arc::new(super::hostd::NoHostd)
    };
    // The engines' key (they all share one today); the first engine with a key decides.
    let engine_key = c
        .engines
        .values()
        .find_map(|e| e.key.as_deref())
        .and_then(|k| resolve_secret(&c, k))
        .and_then(|b| String::from_utf8(b).ok())
        .map(|s| s.trim().to_string());
    let server_of = c
        .cards
        .iter()
        .filter(|(_, x)| x.server == server)
        .map(|(id, _)| (id.clone(), server.to_string()))
        .collect();
    let mut host = ExecHost::new(
        c.clone(),
        server,
        exec.clone(),
        hostd.clone(),
        engine_key,
        scrubber,
    );
    host.active = active;
    host.stage_book = Arc::new(super::stage::Book::open(Some(
        state_dir.join("ram-stage.json"),
    )));
    host.def_book = Arc::new(super::cell::DefBook::open(Some(
        state_dir.join("card-defs.json"),
    )));
    let host = Arc::new(host);
    let wake = Arc::new(super::hostd::WakeByCard {
        hostd: hostd.clone(),
        server_of,
    });
    Ok(ServerControl {
        exec,
        hostd,
        host,
        wake,
    })
}

impl From<ExecError> for HostError {
    fn from(e: ExecError) -> Self {
        HostError(e.to_string())
    }
}

#[cfg(test)]
mod tests;

/// The orchestrator owns its host by value; the reconcile loop and the admin actions share
/// the same one through the `Arc`.
impl HostOps for Arc<ExecHost> {
    fn started_as(&self, card: &str) -> Option<CardSpec> {
        (**self).started_as(card)
    }
    async fn observe(&self) -> HostResult<Observed> {
        (**self).observe().await
    }
    async fn preconditions(&self, target: &Spec) -> Result<(), String> {
        (**self).preconditions(target).await
    }
    async fn restore_models(&self, card: &str, spec: &CardSpec) -> HostResult<Vec<String>> {
        (**self).restore_models(card, spec).await
    }
    async fn stage_models(
        &self,
        card: &str,
        spec: &CardSpec,
        keep: &crate::switch::Spec,
        progress: tokio::sync::mpsc::UnboundedSender<String>,
    ) -> HostResult<Vec<String>> {
        (**self).stage_models(card, spec, keep, progress).await
    }
    async fn lock(&self) -> HostResult<()> {
        (**self).lock().await
    }
    async fn unlock(&self) {
        (**self).unlock().await
    }
    async fn stop_once(&self, card: &str, spec: &CardSpec) -> HostResult<bool> {
        (**self).stop_once(card, spec).await
    }
    async fn gpu_used_mib(&self, card: &str) -> HostResult<u64> {
        (**self).gpu_used_mib(card).await
    }
    async fn before_start(&self, card: &str, spec: &CardSpec) -> HostResult<Vec<String>> {
        (**self).before_start(card, spec).await
    }
    async fn start(&self, card: &str, spec: &CardSpec) -> HostResult<()> {
        (**self).start(card, spec).await
    }
    async fn health(&self, card: &str, spec: &CardSpec) -> Health {
        (**self).health(card, spec).await
    }
    async fn verify_chat(&self, card: &str, spec: &CardSpec) -> Result<(), String> {
        (**self).verify_chat(card, spec).await
    }
    async fn clocks(&self, card: &str) -> HostResult<Clocks> {
        (**self).clocks(card).await
    }
    async fn oom_kills(&self) -> HostResult<Vec<String>> {
        (**self).oom_kills().await
    }
    async fn gpu_power_hold(&self, secs: u64) -> HostResult<()> {
        (**self).gpu_power_hold(secs).await
    }
    async fn gpu_power_release(&self) {
        (**self).gpu_power_release().await
    }
}
