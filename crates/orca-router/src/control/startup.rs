//! Starting the control plane inside `abhoth router serve --control router.toml`
//! (ROUTER-CONFIG.md 13.3 step 3). With `control.enabled = false` nothing here runs and the
//! router is the data plane alone, exactly as before.
//!
//! With it on, per server:
//! - `router.db` (jobs, leases, on-demand switch history), unfinished jobs marked interrupted;
//! - the executors, host and hostd client ([`super::host::for_server`]);
//! - 🟩B's orchestrator over the [`RouterPlane`] (slots, guards, routes), on-demand switching
//!   through it ([`InProcess`]) instead of the profiles API;
//! - 🟨C's admin API with [`OrchActions`] (plan, switch) and its `Access` as the caller resolver
//!   for the on-demand gate and the `:8098` shim;
//! - the hostd wake hook on the request path;
//! - the reconcile loop (adopts what runs; in `act` mode starts missing engines, never stops);
//! - a [`ConfigOverlay`](crate::state::ConfigOverlay) over every loaded `router.json`: the
//!   on-demand settings and names from `router.toml`, and what the cards run now.
//!
//! One managed server is supported for switching (DeepThought); further servers are observed.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use indexmap::IndexMap;
use serde_json::Value;

use super::cell::{ConfigCell, Drift};
use super::exec::Cancel;
use super::host::{ExecHost, ServerControl, for_server};
use super::schema::{self, ColdPolicy, ControlConfig, ControlMode};
use super::store::{ActiveLayout, Store};
use crate::access::Access;
use crate::config::{Deployment, OnDemandModel, Relay, RouterConfig};
use crate::control_api::model::{
    Blocker, Check, Job, LeasesView, Plan, PlanCard, PlanRole, PlanStep,
};
use crate::control_api::{ApiError, ApiResult, ControlPlane, live};
use crate::guards::{Action, Caller};
use crate::state::AppState;
use crate::switch::callers::CallerResolver;
use crate::switch::ondemand_switch::{InProcess, PickSpec};
use crate::switch::plane::{RouteSink, RouterPlane};
use crate::switch::shim_backend::{ControlShim, ShimState};
use crate::switch::wiring::{self, StoreJobSink};
use crate::switch::{
    CardSpec, HostOps, Orchestrator, Plane, Spec, SwitchRequest, restart_set, slot_names,
};

type Orch = Orchestrator<Arc<ExecHost>, RouterPlane>;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// What the cards run now, as the last committed switch (or the first observation) left it.
#[derive(Debug, Clone, Default)]
pub struct Running {
    pub layout: Option<String>,
    pub spec: Spec,
    pub ready: Vec<String>,
    /// `spec` came from the host (not a guess): the overlay may rewrite upstreams.
    pub known: bool,
}

/// The data plane's side of a switch: drains withdrawn cards, and on commit records what
/// runs, keeps `router.db`'s active layout, and re-applies the overlay.
pub struct LiveRoutes {
    st: Arc<AppState>,
    store: Arc<Store>,
    server: String,
    running: Arc<Mutex<Running>>,
    /// layoutctl's state dir for the `live.json` / `offline.json` mirror.
    legacy: Option<std::path::PathBuf>,
}

fn iso_now() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Atomic write (temp file + rename in the same directory).
fn write_json(path: &Path, v: &Value) -> std::io::Result<()> {
    let tmp = path.with_extension("json.router-tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(v).unwrap_or_default())?;
    std::fs::rename(&tmp, path)
}

/// layoutctl's `live.json` and `offline.json` for what the router committed. layoutctl's
/// reconcile works from the layout name (it rebuilds the card specs from profiles.json).
pub fn mirror_legacy(dir: &Path, store: &Store, layout: &str, spec: &Spec, slots: &[String]) {
    let live = dir.join("live.json");
    let prev: Value = std::fs::read(&live)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);
    let now = iso_now();
    let cards: serde_json::Map<String, Value> = spec
        .iter()
        .map(|(c, s)| {
            let v = if s.is_off() {
                serde_json::json!({"engine": "off"})
            } else {
                serde_json::json!({"engine": s.engine, "engineProfile": s.profile,
                    "model": s.model})
            };
            (c.clone(), v)
        })
        .collect();
    let offline = store.offline_cards().unwrap_or_default();
    let changed = prev.get("layout").and_then(Value::as_str) != Some(layout);
    let last = if changed {
        serde_json::json!({"job": null, "from": prev.get("layout"), "to": layout, "at": now,
            "by": "abhoth-router"})
    } else {
        prev.get("lastSwitch").cloned().unwrap_or(Value::Null)
    };
    let v = serde_json::json!({
        "layout": layout, "cards": cards,
        "since": if changed { Value::from(now.clone()) } else {
            prev.get("since").cloned().unwrap_or(Value::from(now.clone())) },
        "slots": slots, "offline": offline, "lastSwitch": last, "writer": "abhoth-router"});
    if let Err(e) = write_json(&live, &v) {
        tracing::warn!("legacy mirror {}: {e}", live.display());
    }
    let mut off = serde_json::Map::new();
    for c in &offline {
        let row = store.card_admin(c).ok();
        off.insert(
            c.clone(),
            serde_json::json!({
                "since": row.as_ref().map(|r| r.since / 1000),
                "by": row.as_ref().map(|r| r.by.clone()),
                "reason": row.as_ref().map(|r| r.reason.clone())}),
        );
    }
    let p = dir.join("offline.json");
    if let Err(e) = write_json(&p, &Value::Object(off)) {
        tracing::warn!("legacy mirror {}: {e}", p.display());
    }
}

impl RouteSink for LiveRoutes {
    fn withdraw(&self, cards: &[String]) {
        for c in cards {
            self.st.set_draining(c, true);
        }
    }

    fn commit(&self, layout: Option<&str>, spec: &Spec, ready: &[String]) {
        for c in spec.keys() {
            self.st.set_draining(c, !ready.contains(c));
        }
        {
            let mut r = self.running.lock().unwrap_or_else(|e| e.into_inner());
            if layout.is_some() {
                r.layout = layout.map(String::from);
            }
            r.spec = spec.clone();
            r.ready = ready.to_vec();
            r.known = true;
        }
        if let Some(l) = layout {
            let cards = spec
                .iter()
                .map(|(c, s)| {
                    let v = (!s.is_off()).then(|| s.to_schema());
                    (c.clone(), v)
                })
                .collect();
            let row = ActiveLayout {
                server: self.server.clone(),
                layout: l.to_string(),
                cards,
                since: now_ms(),
                set_by: "router".into(),
                job_id: None,
            };
            if let Err(e) = self.store.set_active_layout(&row) {
                tracing::warn!("router.db: active layout: {e}");
            }
            put_instances(&self.store, &self.server, spec, Some(ready), "switched");
            if let Some(d) = &self.legacy {
                let mut slots = Vec::new();
                for (c, s) in spec {
                    if !s.is_off() && ready.contains(c) {
                        slots.extend((1..=s.lanes).map(|i| format!("{c}{i}")));
                    }
                }
                mirror_legacy(d, &self.store, l, spec, &slots);
            }
        }
        self.st.reapply_overlay();
    }
}

/// Ask running, idle engines what they are (`/props`, `/v1/models`; never a completion, a
/// load or a switch), when the cache has nothing for their build or it is 6 hours old.
async fn probe_engines(st: Arc<AppState>, c: Arc<ControlConfig>, running: Arc<Mutex<Running>>) {
    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    loop {
        let spec = running.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let snap = st.snapshot();
        let now = chrono::Utc::now().timestamp();
        for (card, s) in &spec.spec {
            if s.is_off() || !spec.ready.contains(card) || st.inflight(card) > 0 {
                continue;
            }
            if !super::caps::needs_probe(&c, &s.engine, now, 6 * 3600) {
                continue;
            }
            let Some(up) = snap.config.upstreams.get(card) else {
                continue;
            };
            let Some(e) = c.engines.get(&s.engine) else {
                continue;
            };
            let how = super::caps::probe_how(&c, &s.engine);
            if let Some(p) = super::caps::probe_engine(
                &st.http,
                &up.url,
                snap.key_for(card),
                how,
                super::caps::stamp(e),
            )
            .await
            {
                tracing::info!(
                    "engine {} on card {card}: probed ({})",
                    s.engine,
                    p.version.as_deref().unwrap_or("no version")
                );
                super::caps::record_probe(&s.engine, p);
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(600)).await;
    }
}

/// Ask media engines (ComfyUI, Stable Audio) what they are and which files they have (D153):
/// static reads only, never a prompt or a load; a busy ComfyUI is skipped until next time.
async fn probe_media_engines(st: Arc<AppState>, c: Arc<ControlConfig>) {
    tokio::time::sleep(std::time::Duration::from_secs(20)).await;
    loop {
        for (engine, server, base) in super::caps::media_targets(&c) {
            let Some(e) = c.engines.get(&engine) else {
                continue;
            };
            let how = super::caps::probe_how(&c, &engine);
            match super::caps::probe_media(&st.http, &base, how, super::caps::stamp(e)).await {
                Some(p) => {
                    tracing::info!(
                        "media engine {engine} on {server}: probed ({}, {} folders)",
                        p.version.as_deref().unwrap_or("no version"),
                        p.files.len()
                    );
                    super::caps::record_media_probe(&engine, &server, p);
                }
                None => tracing::debug!("media engine {engine} on {server}: no answer or busy"),
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(600)).await;
    }
}

/// The effective cold policy of a route.
fn cold_of(c: &ControlConfig, r: &schema::Route) -> ColdPolicy {
    r.cold.unwrap_or(c.route_defaults.cold)
}

/// On-demand names from `router.toml`: route name -> the pick (engine, profile, model), with the
/// router's placement per card (D152). A route with `on_demand.pick` is pinned to that engine
/// (and profile) and its `cards`; `layout_from = "auto"` lets the router choose among the
/// model's engines, primary first.
pub fn on_demand_models(c: &ControlConfig) -> IndexMap<String, OnDemandModel> {
    let mut out = IndexMap::new();
    for (name, r) in &c.routes {
        if cold_of(c, r) != ColdPolicy::OnDemand {
            continue;
        }
        let Some(model) = r.targets.iter().find_map(|t| t.model.clone()) else {
            continue;
        };
        let od = r.on_demand.as_ref();
        let auto = od.is_none_or(|o| o.layout_from == "auto");
        let pick = od.and_then(|o| o.pick.as_ref());
        if pick.is_none() && !auto {
            continue;
        }
        let picks = super::inventory::route_picks(c, &model, od);
        let per_card: IndexMap<String, crate::config::CardPick> = picks
            .iter()
            .map(|(card, (engine, profile, rank))| {
                (
                    card.clone(),
                    crate::config::CardPick {
                        engine: engine.clone(),
                        engine_profile: profile.clone(),
                        rank: *rank,
                    },
                )
            })
            .collect();
        let (engine, profile) = match pick {
            Some(pk) => (
                pk.engine.clone(),
                pk.profile.clone().or_else(|| {
                    c.engines
                        .get(&pk.engine)
                        .and_then(|e| e.profiles.keys().next().cloned())
                }),
            ),
            None => match per_card.values().min_by_key(|p| p.rank) {
                Some(p) => (p.engine.clone(), Some(p.engine_profile.clone())),
                // nowhere to run it: still a name (decide() says why), never a switch
                None => (String::new(), None),
            },
        };
        out.insert(
            name.clone(),
            OnDemandModel {
                model,
                engine,
                engine_profile: profile.unwrap_or_default(),
                served_id: String::new(),
                per_card,
            },
        );
    }
    out
}

/// The overlay: what `router.toml` and the running cards change in a loaded `router.json`.
/// What runs, named as the config names it now: a spec adopted under an engine whose profile
/// has since moved to an engine split off it (`spec_label.engine` = the old id) is that
/// engine's (the control plane keeps its start-up config until the next start; the routes
/// read the saved one).
fn split_engine(c: &ControlConfig, s: &CardSpec) -> CardSpec {
    let has = |e: &str| {
        c.engines
            .get(e)
            .is_some_and(|x| x.profiles.contains_key(&s.profile))
    };
    if s.is_off() || has(&s.engine) {
        return s.clone();
    }
    match c
        .engines
        .iter()
        .find(|(id, e)| e.spec_label.engine.as_deref() == Some(s.engine.as_str()) && has(id))
    {
        Some((id, _)) => {
            let mut n = s.clone();
            n.engine = id.clone();
            n
        }
        None => s.clone(),
    }
}

pub fn overlay(c: &ControlConfig, server: &str, run: &Running, rc: &mut RouterConfig) {
    // Cloud providers are cards of their own (D156), whatever runs on the GPUs.
    super::cloud::expand(c, rc);
    rc.strict_models = c.router.strict_models;
    rc.route_names = c.routes.keys().cloned().collect();
    let od = &mut rc.on_demand;
    wiring::apply_on_demand(c, server, od);
    let models = on_demand_models(c);
    od.enabled = !models.is_empty();
    od.dry_run = false;
    // no profiles API and no layoutctl state after the cutover: the router is the source
    od.profiles_api = String::new();
    od.live_file = None;
    od.models = models.clone();
    // names that run nowhere are on-demand (relay) deployments; the relay is never used
    // while on-demand is on (the router answers them), but validation wants one
    for name in models.keys() {
        if !rc.deployments.iter().any(|d| &d.name == name) {
            rc.deployments.push(Deployment {
                name: name.clone(),
                served_id: name.clone(),
                relay: true,
                ..Deployment::default()
            });
        }
    }
    if rc.relay.is_none() && rc.deployments.iter().any(|d| d.relay) {
        rc.relay = Some(Relay {
            url: "http://127.0.0.1:9/".into(),
            key: None,
        });
    }
    if !run.known {
        return;
    }
    // `/status` and the LB show the layout that runs, not the one the file was written for.
    if run.layout.is_some() {
        rc.layout = run.layout.clone();
    }
    // What each card served before (the file's, or the last overlay's), to move deployments
    // that follow their cards' engine id along with it.
    let served_before: std::collections::HashMap<String, String> = rc
        .upstreams
        .iter()
        .map(|(k, u)| (k.clone(), u.served_id.clone()))
        .collect();
    // The cards an instance spans besides its own (tensor-parallel): held, not down.
    let held: Vec<String> = run
        .spec
        .iter()
        .filter(|(_, s)| !s.is_off())
        .flat_map(|(own, s)| s.cards_on(own).into_iter().filter(move |c| c != own))
        .collect();
    for (card, up) in rc.upstreams.iter_mut() {
        up.held = held.contains(card);
    }
    // What each running card's profile says: its context window and sampling defaults.
    let mut limits: std::collections::HashMap<String, (Option<u64>, IndexMap<String, Value>)> =
        std::collections::HashMap::new();
    // ...and the effort rules of the model it runs (artifact first, then the engine).
    let mut efforts: std::collections::HashMap<String, Efforts> = std::collections::HashMap::new();
    for (card, s) in &run.spec {
        let Some(up) = rc.upstreams.get_mut(card) else {
            continue;
        };
        let s = &split_engine(c, s);
        if s.is_off() {
            up.online = false;
            up.catalog_model = None;
            continue;
        }
        up.online = run.ready.contains(card);
        up.catalog_model = Some(s.model.clone());
        // the profile's lanes (6 under merged-tp-6lane, 4 under merged-x2), not the file's:
        // the balancing weight and the admission limit
        if s.lanes > 0 {
            up.lanes = s.lanes;
        }
        if let Ok(r) = super::resolve::resolve(c, card, &s.to_schema()) {
            if !up.served_id.is_empty() {
                up.served_id = r.served_id.clone();
            }
            up.url = with_port(&up.url, r.port);
            // A card in its satellite VM is reached at the VM (phase 1b).
            if let Some(h) = super::satellite_host(card) {
                up.url = super::with_host(&up.url, &h);
            }
            let sampling = c
                .engines
                .get(&s.engine)
                .and_then(|e| e.profiles.get(&s.profile))
                .map(|p| p.sampling.clone())
                .unwrap_or_default();
            limits.insert(card.clone(), (r.ctx, sampling));
        }
        efforts.insert(card.clone(), running_efforts(c, s));
    }
    // A route to a catalog model that runs now gets a deployment of its own on the cards that
    // run it (below, like every other: the running profile's window, sampling and effort
    // rules). Without one, `qwen4-35b-a3b` (a reject-when-cold route) was "not offered here"
    // and went to `auto`, which picked the file's ninfer live-pool name for the same cards.
    let fresh = running_route_deployments(c, run, rc);
    // An on-demand name that runs now is served like any other route (the profile's window,
    // sampling and effort rules; listed as live): its relay entry is for when it runs nowhere.
    rc.deployments
        .retain(|d| !(d.relay && fresh.iter().any(|f| f.name == d.name)));
    rc.deployments.extend(fresh);
    // Card names follow LiteLLM's: every alias goes to the cards that serve now.
    let serving: Vec<String> = rc
        .upstreams
        .iter()
        .filter(|(_, u)| u.online)
        .map(|(k, _)| k.clone())
        .collect();
    for d in rc.deployments.iter_mut().filter(|d| !d.relay) {
        let keep: Vec<String> = d
            .cards
            .iter()
            .filter(|c| serving.contains(c))
            .cloned()
            .collect();
        if !keep.is_empty() {
            d.cards = keep;
        }
        // A deployment that sends its cards' engine id (it equals what one of them served)
        // follows the id they serve now: a dense layout after an Inkling one must not be asked
        // for `inkling-2-mini`. Ids the cards disagree on, or other ids, are left alone.
        let follows = d.cards.iter().any(|c| {
            served_before
                .get(c)
                .is_some_and(|b| !b.is_empty() && *b == d.served_id)
        });
        let now: std::collections::BTreeSet<&str> = d
            .cards
            .iter()
            .filter(|c| serving.contains(c))
            .filter_map(|c| rc.upstreams.get(c))
            .map(|u| u.served_id.as_str())
            .filter(|x| !x.is_empty())
            .collect();
        if follows && now.len() == 1 {
            d.served_id = now.iter().next().unwrap().to_string();
        }
        // The running profile's limits, not the file's (router.json says 65536 whatever runs):
        // the smallest window of its serving cards, and the sampling defaults they agree on
        // (the file's own params win; the client's win over both, in rewrite).
        if !d.cards.iter().all(|c| serving.contains(c)) {
            continue;
        }
        let on: Vec<&(Option<u64>, IndexMap<String, Value>)> =
            d.cards.iter().filter_map(|c| limits.get(c)).collect();
        if on.len() != d.cards.len() {
            continue;
        }
        if let Some(ctx) = on
            .iter()
            .map(|l| l.0)
            .collect::<Option<Vec<u64>>>()
            .and_then(|v| v.into_iter().min())
        {
            d.model_info
                .insert("max_input_tokens".into(), Value::from(ctx));
            if d.model_info.contains_key("max_output_tokens") {
                d.model_info
                    .insert("max_output_tokens".into(), Value::from(ctx));
            }
        }
        for (k, v) in &on[0].1 {
            if !d.params.contains_key(k) && on.iter().all(|l| l.1.get(k) == Some(v)) {
                d.params.insert(k.clone(), v.clone());
            }
        }
        // The effort rules of what runs, not the file's (a live-pool name the file wrote for
        // ninfer clamped Qwen4's "high" to "medium", which its template refuses): where the
        // serving cards agree; a card whose model and engine say nothing leaves the file's.
        let ef: Vec<&Efforts> = d.cards.iter().filter_map(|c| efforts.get(c)).collect();
        if ef.len() == d.cards.len()
            && let Some(first) = ef.first()
        {
            if let Some(l) = &first.0
                && ef.iter().all(|e| e.0.as_ref() == Some(l))
            {
                d.model_info
                    .insert("effort_levels".into(), Value::from(l.clone()));
            }
            if let Some(o) = &first.1
                && ef.iter().all(|e| e.1.as_ref() == Some(o))
            {
                d.model_info
                    .insert("thinking_off_effort".into(), Value::from(o.clone()));
            }
        }
    }
}

/// Deployments for the routes of `router.toml` whose targets are catalog models running now on
/// a local card that serves (online, not held, not a Cloud provider's), when the file and the
/// on-demand names have none of that name. A route's first targets with such a card win, else
/// its fallback targets'. Pool, card and upstream routes stay the file's.
fn running_route_deployments(
    c: &ControlConfig,
    run: &Running,
    rc: &RouterConfig,
) -> Vec<Deployment> {
    let mut out: Vec<Deployment> = Vec::new();
    for (name, r) in &c.routes {
        if rc.deployments.iter().any(|d| &d.name == name && !d.relay) {
            continue;
        }
        let targets = r
            .same_as
            .as_ref()
            .and_then(|s| c.routes.get(s))
            .map(|b| &b.targets)
            .unwrap_or(&r.targets);
        let only_models = !targets.is_empty()
            && targets.iter().all(|t| {
                t.model.is_some() && t.pool.is_none() && t.card.is_none() && t.upstream.is_none()
            });
        if !only_models {
            continue;
        }
        let mut cards: Vec<String> = Vec::new();
        for fallback in [false, true] {
            for t in targets.iter().filter(|t| t.fallback == fallback) {
                for (id, u) in &rc.upstreams {
                    if u.online
                        && !u.held
                        && !u.cloud
                        && u.catalog_model.as_deref() == t.model.as_deref()
                        && !cards.contains(id)
                    {
                        cards.push(id.clone());
                    }
                }
            }
            if !cards.is_empty() {
                break;
            }
        }
        let Some(first) = cards.first().cloned() else {
            continue;
        };
        let served_id = rc.upstreams[&first].served_id.clone();
        if served_id.is_empty() {
            continue;
        }
        // cards that serve the model under another id would get the wrong name
        cards.retain(|k| rc.upstreams[k].served_id == served_id);
        let mut d = Deployment {
            name: name.clone(),
            served_id,
            cards,
            ..Deployment::default()
        };
        if let Some(s) = run.spec.get(&first) {
            let s = split_engine(c, s);
            d.model_info
                .insert("engine".into(), Value::String(s.engine.clone()));
        }
        out.push(d);
    }
    out
}

/// (effort_levels, thinking_off) of a running spec: its model's artifact params, else its
/// engine's.
type Efforts = (Option<Vec<String>>, Option<String>);

fn running_efforts(c: &ControlConfig, s: &CardSpec) -> Efforts {
    let ap = c
        .models
        .get(&s.model)
        .and_then(|m| super::caps::artifact_for(c, m, &s.engine))
        .and_then(|a| a.params.as_ref());
    let ep = c.engines.get(&s.engine).map(|e| &e.params);
    (
        ap.and_then(|p| p.effort_levels.clone())
            .or_else(|| ep.and_then(|p| p.effort_levels.clone())),
        ap.and_then(|p| p.thinking_off.clone())
            .or_else(|| ep.and_then(|p| p.thinking_off.clone())),
    )
}

/// `url` with its port replaced by `port` (0 = unchanged).
fn with_port(url: &str, port: u16) -> String {
    if port == 0 {
        return url.to_string();
    }
    let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let host = match hostport.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => h,
        _ => hostport,
    };
    format!("{scheme}://{host}:{port}{path}")
}

/// The admin API's actions over the orchestrator.
#[derive(Clone)]
pub struct OrchActions {
    /// The config as last loaded (4.9: read at the moment of use, swapped by a reload).
    pub cell: ConfigCell,
    pub server: String,
    pub orch: Arc<Orch>,
    pub store: Arc<Store>,
    pub running: Arc<Mutex<Running>>,
    pub st: Arc<AppState>,
    /// The active layout's drift as last computed (the state view shows it).
    pub drift: Arc<Mutex<Vec<Drift>>>,
    /// Where cards live and the VMs they can live in (4.13).
    pub res: Arc<super::residence::live::State>,
}

/// The active layout's drift now: running cards whose definition differs from what the
/// layout (offline cards off) renders with the config now. Computes; never restarts.
pub async fn drift_now(
    cell: &ConfigCell,
    server: &str,
    host: &ExecHost,
    store: &Store,
    running: &Mutex<Running>,
) -> Vec<Drift> {
    let now = running.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(layout) = now.layout.clone().filter(|_| now.known) else {
        return Vec::new();
    };
    let offline = store.offline_cards().unwrap_or_default();
    let Some(target) = wiring::target_spec(&cell.get(), server, &layout, &offline) else {
        return Vec::new();
    };
    host.drift(&now.spec, &target).await
}

impl OrchActions {
    fn c(&self) -> Arc<ControlConfig> {
        self.cell.get()
    }

    async fn drift_fresh(&self) -> Vec<Drift> {
        let d = drift_now(
            &self.cell,
            &self.server,
            &self.orch.host,
            &self.store,
            &self.running,
        )
        .await;
        *self.drift.lock().unwrap_or_else(|e| e.into_inner()) = d.clone();
        d
    }

    fn target(&self, server: &str, layout: &str) -> ApiResult<Spec> {
        if server != self.server {
            return Err(ApiError::new(
                404,
                format!("server {server} is not switched here"),
            ));
        }
        let offline = self.store.offline_cards().unwrap_or_default();
        wiring::target_spec(&self.c(), server, layout, &offline)
            .ok_or_else(|| ApiError::new(404, format!("no layout {layout}")))
    }

    fn now(&self) -> Running {
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

fn show(s: Option<&CardSpec>) -> String {
    match s {
        Some(s) if !s.is_off() => format!("{}/{}/{}", s.engine, s.profile, s.model),
        _ => "off".into(),
    }
}

fn show_role(r: &schema::CardRole) -> String {
    match (r.spec.profile.is_empty(), r.spec.model.is_empty()) {
        (_, true) => r.spec.engine.clone(),
        (true, false) => format!("{}/{}", r.spec.engine, r.spec.model),
        (false, false) => format!("{}/{}/{}", r.spec.engine, r.spec.profile, r.spec.model),
    }
}

/// Where a role starts on its card: 0 an engine that starts first (`start_first`), 1 a
/// capped role, 2 one that can't be capped or is marked `start_last`; with its size (the
/// cap, else model + profile) to start the larger first.
fn start_rank(c: &ControlConfig, r: &schema::CardRole) -> (u8, f64) {
    let e = c.engines.get(&r.spec.engine);
    let size = r.vram_gib.unwrap_or_else(|| {
        let art = c
            .models
            .get(&r.spec.model)
            .and_then(|m| super::caps::artifact_for(c, m, &r.spec.engine))
            .map(|a| a.vram_gib)
            .unwrap_or(0.0);
        let prof = e
            .and_then(|e| e.profiles.get(&r.spec.profile))
            .map(|p| p.vram_gib)
            .unwrap_or(0.0);
        art + prof
    });
    let rank = match e {
        _ if r.start_last => 2,
        Some(e) if e.start_first => 0,
        Some(e) if e.capped_by(r.vram_gib) => 1,
        _ => 2,
    };
    (rank, size)
}

/// The plan role by role (LAYOUTS-V2.md 3.1): kept roles and standing engines stay; the
/// running instance on a card is kept, restarted (same engine and role, other settings, or the
/// card restarts), or stopped; a role it does not cover is started. The orchestrator still
/// switches card by card (`restart` is its card list), so this is a view of the same plan.
pub fn plan_roles(
    c: &ControlConfig,
    layout: &str,
    before: &Spec,
    target: &Spec,
    restart: &[String],
    drift: &[Drift],
) -> Vec<PlanRole> {
    let Some(l) = c.layouts.get(layout) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (card, t) in target {
        let roles = c.card_roles(l, card);
        let restarts = restart.contains(card);
        let reason = drift
            .iter()
            .find(|d| &d.card == card)
            .map(|d| format!("definition changed: {}", d.reason))
            .unwrap_or_default();
        let mut running = before
            .get(card)
            .filter(|b| !b.is_off())
            .map(|b| b.to_schema());
        let row = |r: &schema::CardRole, before: String, after: String, action: &str| PlanRole {
            card: card.clone(),
            role: r.role.as_str().into(),
            engine: r.spec.engine.clone(),
            before,
            after,
            action: action.into(),
            keep: r.keep,
            vram_gib: r.vram_gib,
            reason: String::new(),
            order: None,
        };
        let mut starting: Vec<(PlanRole, (u8, f64))> = Vec::new();
        for r in &roles {
            if r.keep {
                let mut p = row(r, show_role(r), show_role(r), "keep");
                p.reason = if r.standing {
                    "standing engine: kept up by the standing supervisor".into()
                } else {
                    "kept role: a switch leaves it alone".into()
                };
                out.push(p);
                continue;
            }
            // an offline card (or an instance over one) runs none of its switchable roles
            if t.is_off() {
                continue;
            }
            let mut p = match running.take() {
                Some(b) if b == r.spec => {
                    let a = if restarts { "restart" } else { "keep" };
                    row(r, show_role(r), show_role(r), a)
                }
                Some(b) if b.engine == r.spec.engine => {
                    let was = schema::CardRole {
                        spec: b,
                        ..r.clone()
                    };
                    row(r, show_role(&was), show_role(r), "restart")
                }
                other => {
                    running = other;
                    row(r, "off".into(), show_role(r), "start")
                }
            };
            if p.action == "restart" {
                p.reason = reason.clone();
            }
            if !r.spec.devices.is_empty() {
                let span = format!("spans {}: one unit", r.spec.devices.join("+"));
                p.reason = if p.reason.is_empty() {
                    span
                } else {
                    format!("{}; {span}", p.reason)
                };
            }
            starting.push((p, start_rank(c, r)));
        }
        // Start order on the card (LAYOUTS-V2-VRAM-SURVEY.md 4.3): engines that must see the
        // room they planned for first, then capped roles largest first, then the one that
        // can't be capped.
        let mut order: Vec<usize> = (0..starting.len())
            .filter(|i| starting[*i].0.action != "keep")
            .collect();
        order.sort_by(|a, b| {
            let (ra, rb) = (&starting[*a].1, &starting[*b].1);
            ra.0.cmp(&rb.0).then(rb.1.total_cmp(&ra.1))
        });
        for (n, i) in order.into_iter().enumerate() {
            starting[i].0.order = Some(n as u32 + 1);
        }
        out.extend(starting.into_iter().map(|(p, _)| p));
        if let Some(b) = running {
            let kind = c.models.get(&b.model).map(|m| m.kind()).unwrap_or_default();
            let was = schema::CardRole {
                role: kind,
                spec: b,
                vram_gib: None,
                keep: false,
                standing: false,
                index: None,
                start_last: false,
            };
            out.push(row(&was, show_role(&was), "off".into(), "stop"));
        }
    }
    out
}

#[async_trait::async_trait]
impl live::Actions for OrchActions {
    fn leases(&self) -> LeasesView {
        LeasesView::default()
    }

    /// What the proxy routes the route to now (as `/v1/abhoth/models` says), so the user view
    /// and the model list agree.
    fn serving(&self, r: &crate::control_api::model::RouteView) -> Option<Vec<String>> {
        let snap = self.st.snapshot();
        Some(
            crate::discovery::serving_cards(&snap, r)
                .into_iter()
                .map(
                    |c| match snap.config.upstreams.get(&c).map(|u| u.engine.as_str()) {
                        Some(e) if !e.is_empty() => format!("card {c} ({e})"),
                        _ => format!("card {c}"),
                    },
                )
                .collect(),
        )
    }

    /// Drift (4.9): the server is flagged, and each drifted card says what changed.
    fn decorate(&self, state: &mut crate::control_api::model::StateView) {
        let drift = self.drift.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for srv in state.servers.iter_mut().filter(|s| s.id == self.server) {
            srv.drift = !drift.is_empty();
            for card in srv.cards.iter_mut() {
                card.drift = drift
                    .iter()
                    .find(|d| d.card == card.id)
                    .map(|d| format!("{} -> {}: {}", d.before, d.after, d.reason));
            }
        }
        self.decorate_residence(state);
    }

    async fn card_residence(&self, card: &str) -> ApiResult<Value> {
        self.residence_get(card).await
    }

    async fn set_card_residence(
        &self,
        card: &str,
        to: &str,
        confirm: bool,
        reason: &str,
        who: &str,
    ) -> ApiResult<Value> {
        self.residence_set(card, to, confirm, reason, who).await
    }

    async fn vm_state(&self, server: &str) -> ApiResult<Value> {
        self.vm_get(server).await
    }

    async fn vm_action(
        &self,
        server: &str,
        action: &str,
        confirm: bool,
        who: &str,
    ) -> ApiResult<Value> {
        self.vm_act(server, action, confirm, who).await
    }

    /// A reload: plans and card targets use the new config at once; the host (start commands,
    /// satellites) and the switch settings take it once no switch runs, so a switch in flight
    /// keeps the config it started with. Nothing is restarted; drift is computed again.
    fn config_reloaded(&self, c: Arc<ControlConfig>) {
        self.cell.set(c.clone());
        let (orch, server, cell, store, running, drift) = (
            self.orch.clone(),
            self.server.clone(),
            self.cell.clone(),
            self.store.clone(),
            self.running.clone(),
            self.drift.clone(),
        );
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            orch.host.set_config(c.clone());
            orch.set_cfg(wiring::switch_config(&c, &server));
            return;
        };
        rt.spawn(async move {
            while orch.busy() {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            // a later reload may have come meanwhile: apply the newest
            let c = cell.get();
            orch.host.set_config(c.clone());
            orch.set_cfg(wiring::switch_config(&c, &server));
            let d = drift_now(&cell, &server, &orch.host, &store, &running).await;
            if !d.is_empty() {
                tracing::info!(
                    "control config reloaded: drift on {} (shown with a plan; nothing restarts)",
                    d.iter()
                        .map(|x| format!("{} ({})", x.card, x.reason))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            *drift.lock().unwrap_or_else(|e| e.into_inner()) = d;
        });
    }

    async fn plan(&self, server: &str, layout: &str) -> ApiResult<Plan> {
        let target = self.target(server, layout)?;
        let now = self.now();
        let cfg = &*self.orch.cfg();
        let mut restart = restart_set(cfg, &now.spec, &target);
        // Applying drift (4.9): the active layout again restarts the cards whose definition
        // changed since they started, and only those.
        let drift = if now.layout.as_deref() == Some(layout) {
            self.drift_fresh().await
        } else {
            Vec::new()
        };
        for d in &drift {
            if !restart.contains(&d.card) {
                restart.push(d.card.clone());
            }
        }
        let (waves, est) = self.orch.waves_and_estimate(&now.spec, &target, &restart);
        let mut blockers: Vec<Blocker> = self
            .orch
            .plane
            .blocks(Action::Switch, &restart, &Caller::default(), layout)
            .into_iter()
            .map(|b| Blocker {
                kind: "guard".into(),
                id: b.source.clone(),
                reason: b.reason.clone(),
                holder: None,
                retry_seconds: b.retry_seconds,
            })
            .collect();
        if let Some(why) = self.c().switch_refusal(layout) {
            blockers.push(Blocker {
                kind: "layout".into(),
                id: layout.into(),
                reason: why,
                holder: None,
                retry_seconds: 0,
            });
        }
        for (k, why) in self.orch.plane.held_on(&restart) {
            blockers.push(Blocker {
                kind: "lease".into(),
                id: k,
                reason: why,
                holder: None,
                retry_seconds: 30,
            });
        }
        if self.orch.busy() {
            blockers.push(Blocker {
                kind: "job".into(),
                id: "running".into(),
                reason: "a switch is running".into(),
                holder: None,
                retry_seconds: 30,
            });
        }
        let pre = if restart.is_empty() {
            Ok(())
        } else {
            self.orch.host.preconditions(&target).await
        };
        let preconditions = vec![Check {
            name: "preconditions".into(),
            status: if pre.is_ok() { "pass" } else { "fail" }.into(),
            reason: pre.as_ref().err().cloned(),
        }];
        let cards: Vec<PlanCard> = target
            .iter()
            .map(|(card, t)| {
                let before = now.spec.get(card);
                let action = if restart.contains(card) {
                    if t.is_off() {
                        "stop"
                    } else if before.is_none_or(|b| b.is_off()) {
                        "start"
                    } else {
                        "restart"
                    }
                } else {
                    "keep"
                };
                PlanCard {
                    card: card.clone(),
                    before: show(before),
                    after: show(Some(t)),
                    action: action.into(),
                    reason: drift
                        .iter()
                        .find(|d| &d.card == card)
                        .map(|d| format!("definition changed: {}", d.reason))
                        .unwrap_or_default(),
                }
            })
            .collect();
        // one step per wave: card by card (the others keep serving), or all at once with why
        let hist = self.orch.history();
        let steps = waves
            .waves
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let one = crate::switch::Waves {
                    waves: vec![w.clone()],
                    together: None,
                };
                let e =
                    crate::switch::estimate_waves(cfg, hist.as_deref(), &now.spec, &target, &one);
                PlanStep {
                    n: i as u32 + 1,
                    title: if w.len() == 1 {
                        format!("restart card {}", w[0])
                    } else {
                        format!("restart cards {} together", w.join(", "))
                    },
                    detail: {
                        let what: Vec<String> = w
                            .iter()
                            .map(|c| format!("{c}: {}", show(target.get(c))))
                            .collect();
                        let mut d = what.join("; ");
                        if let Some(why) = waves.together.as_ref().filter(|_| w.len() > 1) {
                            d.push_str(&format!(" ({why})"));
                        } else if waves.staggered() {
                            d.push_str("; the other cards keep serving");
                        }
                        d
                    },
                    estimate_seconds: e
                        .seconds
                        .saturating_sub(crate::switch::SWITCH_OVERHEAD_SECONDS),
                }
            })
            .collect();
        let runnable = blockers.is_empty() && pre.is_ok();
        let roles = plan_roles(&self.c(), layout, &now.spec, &target, &restart, &drift);
        Ok(Plan {
            server: server.into(),
            from: now.layout.clone(),
            to: layout.into(),
            cards,
            roles,
            steps,
            preconditions,
            blockers,
            slots_before: slot_names(cfg, &now.spec),
            slots_after: slot_names(cfg, &target),
            estimate_seconds: est.seconds,
            runnable,
            note: (restart.is_empty() && now.known).then(|| "already live".to_string()),
            ..Plan::default()
        })
    }

    async fn switch(&self, server: &str, layout: &str, who: &str) -> ApiResult<Job> {
        let target = self.target(server, layout)?;
        if let Some(why) = self.c().switch_refusal(layout) {
            return Err(ApiError::new(409, why));
        }
        if self.orch.busy() {
            return Err(ApiError::new(409, "a switch is already running"));
        }
        let now = self.now();
        let refresh: Vec<String> = if now.layout.as_deref() == Some(layout) {
            self.drift_fresh()
                .await
                .into_iter()
                .map(|d| d.card)
                .collect()
        } else {
            Vec::new()
        };
        let req = SwitchRequest {
            layout: layout.into(),
            target,
            active: now.layout.clone(),
            requested_by: who.chars().take(80).collect(),
            reason: format!("admin switch by {who}"),
            caller: Caller {
                principal: Some(who.to_string()),
                grants: Vec::new(),
            },
            action: Action::Switch,
            allow_empty: self.c().layouts.get(layout).is_some_and(|l| l.allow_empty),
            refresh,
        };
        let orch = self.orch.clone();
        tokio::spawn(async move {
            let r = orch.switch(req).await;
            tracing::info!(job = %r.id, state = %r.state, "admin switch ended");
        });
        Ok(Job {
            id: String::new(),
            server: server.into(),
            kind: "switch".into(),
            from: now.layout,
            target: layout.into(),
            requested_by: who.into(),
            state: "queued".into(),
            started: now_ms(),
            ..Job::default()
        })
    }

    async fn cancel_job(&self, _id: &str, _who: &str) -> ApiResult<Job> {
        Err(ApiError::new(
            501,
            "a running switch is not cancelled; it ends or rolls back on its own",
        ))
    }

    /// A card taken offline (its engine stopped, kept off by every switch and by reconcile) or
    /// back online (the active layout's engine started on it again).
    async fn set_card(&self, card: &str, state: &str, reason: &str, who: &str) -> ApiResult<Job> {
        let want = match state {
            "online" => super::store::CardAdmin::Online,
            "offline" => super::store::CardAdmin::Offline,
            _ => {
                return Err(ApiError::new(
                    400,
                    format!("state {state}: online or offline"),
                ));
            }
        };
        let c = self.c();
        let Some(cd) = c.cards.get(card).filter(|x| x.server == self.server) else {
            return Err(ApiError::new(404, format!("unknown card {card}")));
        };
        if !cd.managed {
            return Err(ApiError::new(409, format!("card {card} is not managed")));
        }
        let now = self.now();
        let job = |st: &str, err: Option<String>| Job {
            id: String::new(),
            server: self.server.clone(),
            kind: format!("card-{state}"),
            from: now.layout.clone(),
            target: card.into(),
            requested_by: who.into(),
            state: st.into(),
            started: now_ms(),
            error: err,
            ..Job::default()
        };
        let current = self
            .store
            .card_admin(card)
            .map(|r| r.state)
            .unwrap_or(super::store::CardAdmin::Online);
        let Some(layout) = now.layout.clone() else {
            return Err(ApiError::new(409, "no active layout yet"));
        };
        if self.orch.busy() {
            return Err(ApiError::new(409, "a switch is already running"));
        }
        if let Some(why) = self.c().switch_refusal(&layout) {
            return Err(ApiError::new(409, why));
        }
        // What the active layout becomes with this card's new state.
        let mut off = self.store.offline_cards().unwrap_or_default();
        off.retain(|c| c != card);
        if want != super::store::CardAdmin::Online {
            off.push(card.into());
        }
        let target = wiring::target_spec(&self.c(), &self.server, &layout, &off)
            .ok_or_else(|| ApiError::new(404, format!("no layout {layout}")))?;
        let restart = restart_set(&self.orch.cfg(), &now.spec, &target);
        if current == want && restart.is_empty() {
            return Ok(job("done", None));
        }
        let action = if want == super::store::CardAdmin::Online {
            Action::Online
        } else {
            Action::Offline
        };
        let caller = Caller {
            principal: Some(who.to_string()),
            grants: Vec::new(),
        };
        let mut why: Vec<String> = self
            .orch
            .plane
            .blocks(action, &restart, &caller, &layout)
            .into_iter()
            .map(|b| format!("{}: {}", b.source, b.reason))
            .collect();
        why.extend(
            self.orch
                .plane
                .held_on(&restart)
                .into_iter()
                .map(|(k, w)| format!("lease {k}: {w}")),
        );
        if !why.is_empty() {
            return Err(ApiError::new(409, why.join("; ")));
        }
        self.store
            .set_card_admin(&super::store::CardAdminRow {
                card: card.into(),
                state: want,
                by: who.chars().take(80).collect(),
                reason: reason.chars().take(200).collect(),
                since: now_ms(),
            })
            .map_err(|e| ApiError::new(500, e.to_string()))?;
        if restart.is_empty() {
            return Ok(job("done", None));
        }
        let req = SwitchRequest {
            layout: layout.clone(),
            target,
            active: Some(layout),
            requested_by: who.chars().take(80).collect(),
            reason: format!("card {card} {state} by {who}"),
            caller,
            action,
            // taking a card offline is an explicit admin act, even for the last serving card
            allow_empty: action == Action::Offline,
            refresh: Vec::new(),
        };
        let orch = self.orch.clone();
        tokio::spawn(async move {
            let r = orch.switch(req).await;
            tracing::info!(job = %r.id, state = %r.state, "card change ended");
        });
        Ok(job("queued", None))
    }

    async fn release_lease(&self, key: &str, _who: &str) -> ApiResult<()> {
        let mut b = serde_json::Map::new();
        b.insert("key".into(), Value::from(key));
        let (status, v) = self.st.ext.registry.release(&self.st.snapshot(), &b);
        if status < 300 {
            Ok(())
        } else {
            Err(ApiError::new(status, v.to_string()))
        }
    }
}

/// Reconcile's `ensure`: one switch to the active layout through the orchestrator.
/// Whether an on-demand layout should go back to `home` now (`Ok(idle seconds)`), or why not.
/// Only a layout an on-demand switch set (`on-demand:...`) goes back: never an admin switch's.
#[allow(clippy::too_many_arguments)]
pub fn return_due(
    layout: Option<&str>,
    home: &str,
    switched_at: f64,
    last_active: Option<f64>,
    busy: bool,
    now: f64,
    idle_seconds: u64,
    min_stay_seconds: u64,
) -> Result<f64, String> {
    let Some(l) = layout else {
        return Err("the running layout is not known".into());
    };
    if l == home {
        return Err(format!("{home} runs"));
    }
    if !l.starts_with("on-demand:") {
        return Err(format!("{l} was not set by an on-demand switch"));
    }
    let stay = now - switched_at;
    if stay < min_stay_seconds as f64 {
        return Err(format!(
            "switched {} s ago (minimum stay {min_stay_seconds} s)",
            stay as i64
        ));
    }
    if busy {
        return Err("busy".into());
    }
    let idle = now - last_active.unwrap_or(switched_at).max(switched_at);
    if idle < idle_seconds as f64 {
        return Err(format!("idle {} s of {idle_seconds}", idle as i64));
    }
    Ok(idle)
}

/// After an on-demand switch, back to `on_demand.return_layout` once the cards have been idle
/// `return_idle_seconds` (checked every 15 s; not in the 06:45-07:30 UK quiet time). An admin
/// switch in the meantime names its own layout, so nothing goes back after it.
fn spawn_return(
    cell: ConfigCell,
    server: String,
    orch: Arc<Orch>,
    store: Arc<Store>,
    running: Arc<Mutex<Running>>,
    st: Arc<AppState>,
) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(15)).await;
            let c = cell.get();
            let Some(home) = c.on_demand.return_layout.clone() else {
                continue;
            };
            if orch.busy() {
                continue;
            }
            let r = running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if !r.known {
                continue;
            }
            let now = now_ms() as f64 / 1000.0;
            if st.snapshot().config.on_demand.quiet(now).is_some() {
                continue;
            }
            let switched = store
                .active_layout(&server)
                .ok()
                .flatten()
                .filter(|a| Some(&a.layout) == r.layout.as_ref())
                .map_or(now, |a| a.since as f64 / 1000.0);
            let mut busy = false;
            let mut last: Option<f64> = None;
            for (card, s) in &r.spec {
                if s.is_off() {
                    continue;
                }
                let rt = st.card(card);
                busy |= rt.inflight > 0;
                let own = rt.last_busy.map(|t| now - t.elapsed().as_secs_f64());
                let (polled_busy, polled_last) = st.ext.ondemand.polled(card);
                busy |= polled_busy == Some(true);
                for t in [own, polled_last].into_iter().flatten() {
                    last = Some(last.map_or(t, |x: f64| x.max(t)));
                }
            }
            let min_stay = st.snapshot().config.on_demand.min_stay_seconds;
            let Ok(idle) = return_due(
                r.layout.as_deref(),
                &home,
                switched,
                last,
                busy,
                now,
                c.on_demand.return_idle_seconds,
                min_stay,
            ) else {
                continue;
            };
            if let Some(why) = c.switch_refusal(&home) {
                tracing::warn!("on-demand return: {why}");
                tokio::time::sleep(Duration::from_secs(120)).await;
                continue;
            }
            let offline = store.offline_cards().unwrap_or_default();
            let Some(target) = wiring::target_spec(&c, &server, &home, &offline) else {
                tracing::warn!("on-demand return: no layout {home}");
                tokio::time::sleep(Duration::from_secs(120)).await;
                continue;
            };
            st.ext
                .ondemand
                .event(serde_json::json!({"event": "return-started",
                "layout": home, "from": r.layout, "idleSeconds": idle as i64}));
            let j = orch
                .switch(SwitchRequest {
                    layout: home.clone(),
                    target,
                    active: r.layout.clone(),
                    requested_by: "router-ondemand:return".into(),
                    reason: format!("on demand: back to {home} after {} s idle", idle as i64),
                    caller: Caller::default(),
                    action: Action::OnDemand,
                    allow_empty: false,
                    refresh: Vec::new(),
                })
                .await;
            st.ext
                .ondemand
                .event(serde_json::json!({"event": "return-ended",
                "layout": home, "job": j.id, "state": j.state, "error": j.error}));
            if j.state != "done" {
                // refused (a guard, a lease) or failed: try again later, not every 15 s
                tokio::time::sleep(Duration::from_secs(120)).await;
            }
        }
    });
}

struct OrchEnsure {
    cell: ConfigCell,
    orch: Arc<Orch>,
    store: Arc<Store>,
}

#[async_trait::async_trait]
impl super::reconcile::Ensure for OrchEnsure {
    async fn ensure(&self, server: &str, layout: &str) -> Result<(), String> {
        // The reconcile looked at the cards a while ago: a switch that ran (or runs) since is
        // what the admin asked for, so it is never undone from that stale look.
        if self.orch.busy() {
            return Err("skipped: a switch is running".into());
        }
        if let Some(now) = self.store.active_layout(server).ok().flatten()
            && now.layout != layout
        {
            return Err(format!(
                "skipped: the active layout is {} now (switched meanwhile)",
                now.layout
            ));
        }
        if let Some(why) = self.cell.get().switch_refusal(layout) {
            return Err(format!("skipped: {why}"));
        }
        let offline = self.store.offline_cards().unwrap_or_default();
        let target = wiring::target_spec(&self.cell.get(), server, layout, &offline)
            .ok_or_else(|| format!("no layout {layout}"))?;
        let r = self
            .orch
            .switch(SwitchRequest {
                layout: layout.into(),
                target,
                active: Some(layout.into()),
                requested_by: "router-reconcile".into(),
                reason: "reconcile: an engine of the active layout is missing".into(),
                caller: Caller::default(),
                action: Action::Ensure,
                allow_empty: false,
                refresh: Vec::new(),
            })
            .await;
        if r.state == "done" {
            Ok(())
        } else {
            Err(format!(
                "ensure ended {}: {}",
                r.state,
                r.error.unwrap_or_default()
            ))
        }
    }
}

/// Delegates to the installed control plane's `Access` (the shim's caller resolver).
struct ViaControl(Arc<ControlPlane>);

impl CallerResolver for ViaControl {
    fn resolve<'a>(
        &'a self,
        headers: &'a axum::http::HeaderMap,
        peer: Option<std::net::IpAddr>,
        method: &'a str,
        path: &'a str,
    ) -> crate::switch::callers::ResolveFuture<'a> {
        self.0.access.resolve(headers, peer, method, path)
    }
}

/// `router.db` as found at startup: the active layout (when none is recorded yet) and an
/// adopted instance per card, so the admin API and the `:8098` shim show what runs.
fn seed_store(store: &Store, server: &str, run: &Running) {
    let schema_of = |s: &CardSpec| s.to_schema();
    if store.active_layout(server).ok().flatten().is_none()
        && let Some(l) = &run.layout
    {
        let cards = run
            .spec
            .iter()
            .map(|(c, s)| (c.clone(), (!s.is_off()).then(|| schema_of(s))))
            .collect();
        let row = ActiveLayout {
            server: server.into(),
            layout: l.clone(),
            cards,
            since: now_ms(),
            set_by: "router (adopted at start)".into(),
            job_id: None,
        };
        if let Err(e) = store.set_active_layout(&row) {
            tracing::warn!("router.db: active layout: {e}");
        }
    }
    put_instances(store, server, &run.spec, None, "adopted");
}

/// One instance row per card for what runs (`ready` = the cards that answer; `None` = all of
/// them), so the admin state, the `:8098` shim and the user view show it, a card another card's
/// instance spans included.
fn put_instances(store: &Store, server: &str, spec: &Spec, ready: Option<&[String]>, why: &str) {
    let now = chrono::Utc::now().timestamp();
    for (card, s) in spec {
        let i = if s.is_off() {
            super::lifecycle::Instance::off(server, card)
        } else {
            let up = ready.is_none_or(|r| r.contains(card));
            super::lifecycle::Instance {
                server: server.into(),
                card: card.clone(),
                engine: s.engine.clone(),
                spec: Some(s.to_schema()),
                state: if up {
                    super::lifecycle::InstanceState::Ready
                } else {
                    super::lifecycle::InstanceState::Failed
                },
                since: now,
                detail: if up {
                    why.into()
                } else {
                    "not answering".into()
                },
                ..Default::default()
            }
        };
        if let Err(e) = store.put_instance(&i) {
            tracing::warn!("router.db: instance {card}: {e}");
        }
    }
}

/// `{var:x}` from the server's vars.
fn expand_vars(c: &ControlConfig, server: &str, t: &str) -> String {
    let mut s = t.to_string();
    if let Some(sv) = c.servers.get(server) {
        for (k, v) in &sv.vars {
            s = s.replace(&format!("{{var:{k}}}"), v);
        }
    }
    s
}

fn truthy(x: &Value) -> bool {
    match x {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.0),
    }
}

/// One reading of a detector guard (`process`, `json_file`, `file_exists`) through the
/// host's builtins: `Some(detail)` when active; `Err` = no reading (the guard goes stale and
/// counts as active).
async fn read_guard(
    c: &ControlConfig,
    server: &str,
    exec: &dyn super::exec::Executor,
    g: &schema::Guard,
) -> Result<Option<String>, String> {
    let t = Duration::from_secs(10);
    let req = |name: &str, args: Value| super::exec::ExecRequest {
        server: server.into(),
        op: super::exec::Op::Builtin {
            name: name.into(),
            args,
        },
        timeout: t,
        root: false,
        stdin: None,
    };
    let cancel = Cancel::new();
    let path = expand_vars(c, server, g.path.as_deref().unwrap_or_default());
    match g.kind {
        schema::GuardKind::FileExists => {
            let o = exec
                .run(
                    req("file-exists", serde_json::json!({"path": path})),
                    &cancel,
                )
                .await
                .map_err(|e| e.to_string())?;
            Ok(o.ok().then(|| format!("{path} exists")))
        }
        schema::GuardKind::JsonFile => {
            let o = exec
                .run(req("read-json", serde_json::json!({"path": path})), &cancel)
                .await
                .map_err(|e| e.to_string())?;
            if o.exit_code == Some(1) {
                return Ok(None); // no file: nothing queued
            }
            if !o.ok() {
                return Err(o.summary());
            }
            let v: Value = serde_json::from_str(&o.stdout).map_err(|e| e.to_string())?;
            Ok(g.active_when
                .iter()
                .find(|k| v.get(k.as_str()).is_some_and(truthy))
                .map(|k| format!("{path}: {k}")))
        }
        schema::GuardKind::Process => {
            let Some(m) = &g.matcher else {
                return Ok(None);
            };
            let args = serde_json::to_value(m).map_err(|e| e.to_string())?;
            let o = exec
                .run(req("proc-scan", args), &cancel)
                .await
                .map_err(|e| e.to_string())?;
            if !o.ok() {
                return Err(o.summary());
            }
            let found: Vec<(u32, String)> =
                serde_json::from_str(&o.stdout).map_err(|e| e.to_string())?;
            Ok((!found.is_empty()).then(|| {
                let labels: Vec<&str> = found.iter().map(|(_, l)| l.as_str()).collect();
                format!("running: {}", labels.join(", "))
            }))
        }
        _ => Ok(None),
    }
}

/// Feed the detector guards every 15 s (a guard not read for `stale_seconds` counts as
/// active, so a broken channel blocks switches rather than allowing them).
async fn poll_guards(
    c: Arc<ControlConfig>,
    server: String,
    exec: Arc<dyn super::exec::Executor>,
    board: Arc<crate::guards::GuardBoard>,
) {
    loop {
        for (id, g) in &c.guards {
            if g.server.as_deref().is_some_and(|s| s != server)
                || !matches!(
                    g.kind,
                    schema::GuardKind::FileExists
                        | schema::GuardKind::JsonFile
                        | schema::GuardKind::Process
                )
            {
                continue;
            }
            match read_guard(&c, &server, exec.as_ref(), g).await {
                Ok(active) => board.report(id, crate::proxy::now_epoch(), active),
                Err(e) => tracing::warn!("guard {id}: no reading: {e}"),
            }
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

/// What [`start`] set up.
pub struct Started {
    pub message: String,
    /// The `:8098` profiles shim (served when the router is given `--profiles-port`).
    pub shim: Option<Arc<ShimState>>,
    /// The router's state folder (Nyarlathotep keeps its avatars in `avatars/` there).
    pub state_dir: std::path::PathBuf,
}

fn active_of(store: &Store, c: &ControlConfig, server: &str) -> Option<String> {
    store
        .active_layout(server)
        .ok()
        .flatten()
        .map(|a| a.layout)
        .or_else(|| {
            c.servers
                .get(server)
                .and_then(|s| s.state.as_ref())
                .and_then(|s| s.initial_layout.clone())
        })
}

/// Start the control plane from `main` (router.toml). Off: says so and changes nothing.
pub async fn start(st: &Arc<AppState>, main: &Path) -> Result<Started, String> {
    // D152: write the inventory defaults explicitly (backup first; a failure changes nothing).
    let migrated = super::inventory::migrate_file(main);
    if !migrated.is_empty() {
        eprintln!("abhoth router: {migrated}");
    }
    let l = super::load::load(main).map_err(|issues| {
        issues
            .iter()
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    let c = Arc::new(l.config);
    // 4.9: every part below reads the config through this cell; a reload swaps it.
    let cell = ConfigCell::new(c.clone());
    // Bridges (ROUTER-MEDIA-PLAN.md 13): `/bridge/ws` and `/admin/api/bridges`, with the control
    // plane on or off. Its base is the config as last loaded (saved or edited by hand).
    // The process's hub (placement, `bridge` exec) is a control plane's; a router without one
    // (this machine's admin pages) only fills the gap.
    let hub = crate::bridges::Hub::new(std::path::Path::new(&c.router.state_dir), c.clone());
    if c.control.enabled {
        crate::bridges::install(hub.clone());
    } else {
        crate::bridges::install_if_none(hub.clone());
    }
    let _ = st.bridges.set(hub.clone());
    if !c.control.enabled {
        // The admin pages still work (D151): config forms, admin keys; nothing switches.
        let message = match crate::control_api::install_admin_only(st, main, &c) {
            Ok(m) => m,
            Err(e) => format!("control plane off; admin pages off ({e})"),
        };
        return Ok(Started {
            message,
            shim: None,
            state_dir: std::path::PathBuf::from(&c.router.state_dir),
        });
    }
    let state_dir = std::path::PathBuf::from(&c.router.state_dir);
    std::fs::create_dir_all(&state_dir).map_err(|e| format!("{}: {e}", state_dir.display()))?;
    let store = Arc::new(Store::open(&state_dir.join("router.db"))?);
    let local_keys = crate::access::LocalKeys::open(store.clone())?;
    match super::reconcile::recover_jobs(&store) {
        Ok(ids) if !ids.is_empty() => {
            tracing::warn!("router.db: jobs left running by the last process: {ids:?}")
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("router.db: recovering jobs: {e}"),
    }
    st.ext.registry.attach_store(store.clone())?;
    st.ext
        .ondemand
        .limiter
        .attach_store(store.clone(), crate::proxy::now_epoch())?;

    // Access (keys) and the admin API come first: the gate and the shim resolve callers by it.
    let token = c
        .access
        .accounts_token
        .as_deref()
        .and_then(|r| crate::control_api::resolve_secret(&c, r));
    if c.access.accounts_token.is_some() && token.is_none() {
        return Err("access.accounts_token: the secret could not be read".into());
    }

    // The switching server: the first one with managed cards.
    let server = c
        .servers
        .keys()
        .find(|s| !c.managed_cards(s).is_empty())
        .cloned()
        .ok_or("no server with managed cards")?;
    let active = {
        let (store, c, server) = (store.clone(), c.clone(), server.clone());
        Arc::new(move || active_of(&store, &c, &server))
    };
    let ServerControl {
        exec, host, wake, ..
    } = for_server(c.clone(), &server, &state_dir, false, active)?;
    st.wake.set(wake).ok();

    // What runs now, from the host (adopted as is: nothing is restarted here).
    let mut running = Running {
        layout: active_of(&store, &c, &server),
        ..Running::default()
    };
    match host.observe().await {
        Ok(o) => {
            running.ready = o
                .spec
                .iter()
                .filter(|(_, s)| !s.is_off())
                .map(|(k, _)| k.clone())
                .collect();
            running.spec = o.spec;
            running.known = true;
            seed_store(&store, &server, &running);
            // 4.9: what runs is taken to run its definition as rendered now, unless the
            // definition book already knows it (then an edit made meanwhile shows as drift).
            host.adopt_defs(&running.spec).await;
        }
        Err(e) => tracing::warn!("control: first look at {server} failed: {}", e.0),
    }
    let running = Arc::new(Mutex::new(running));

    // The overlay reads the config as last loaded, so a saved or hand-edited router.toml
    // changes the routes and cloud providers without a restart (`reload::watch_control`
    // applies it again).
    let ov = {
        let (hub, server, running) = (hub.clone(), server.clone(), running.clone());
        Arc::new(move |rc: &mut RouterConfig| {
            let r = running.lock().unwrap_or_else(|e| e.into_inner()).clone();
            overlay(&hub.base(), &server, &r, rc);
        })
    };
    st.overlay.set(ov).ok();
    st.reapply_overlay();
    // A card that moves between its server and its satellite VM is reached elsewhere.
    {
        let st = st.clone();
        host.on_moved
            .set(Arc::new(move || st.reapply_overlay()))
            .ok();
    }

    let routes = Arc::new(LiveRoutes {
        st: st.clone(),
        store: store.clone(),
        server: server.clone(),
        running: running.clone(),
        legacy: c
            .router
            .legacy_state_dir
            .as_ref()
            .map(std::path::PathBuf::from),
    });
    // The Supervisor's calendar (flag off by default): installed before the board, which adds it.
    let calendar = crate::calendar::start(&c, main, &l.origin, store.clone())?;
    let (board, _cal) = wiring::guard_board(&c, &server);
    let board = Arc::new(board);
    tokio::spawn(poll_guards(
        c.clone(),
        server.clone(),
        exec.clone(),
        board.clone(),
    ));
    let plane = RouterPlane::new(st.clone(), board, routes);
    let jobs = Arc::new(StoreJobSink::new(store.clone(), &server, None));
    let orch = Arc::new(Orchestrator::new(
        wiring::switch_config(&c, &server),
        host.clone(),
        plane,
        jobs,
    ));
    // Estimates learned from past loads (0.16.93); a router that kept none yet learns once
    // from the switch jobs already in router.db.
    if store.load_count().unwrap_or(0) == 0 {
        match store.learn_from_jobs(500) {
            Ok(n) if n > 0 => {
                tracing::info!("router.db: learned {n} load times from past switches")
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("router.db: learning load times from past switches: {e}"),
        }
    }
    orch.set_history(Arc::new(wiring::StoreHistory(store.clone())));
    {
        let r = running.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if r.known {
            orch.publish_slots(&r.spec, r.layout.as_deref());
        }
    }

    let actions = Arc::new(OrchActions {
        cell: cell.clone(),
        server: server.clone(),
        orch: orch.clone(),
        store: store.clone(),
        running: running.clone(),
        st: st.clone(),
        drift: Arc::new(Mutex::new(Vec::new())),
        res: Arc::default(),
    });
    // No on-demand switch while a card moves or its VM starts or stops.
    {
        let res = actions.res.clone();
        st.ext
            .ondemand
            .hold
            .set(Arc::new(move || res.holding()))
            .ok();
    }
    // Where cards live (4.13): the VMs' status and pins, and `lifecycle = "auto"`.
    {
        let a = actions.clone();
        tokio::spawn(async move {
            loop {
                a.residence_tick().await;
                tokio::time::sleep(super::residence::live::TICK).await;
            }
        });
    }
    // Drift is computed again every 30 s (and after each reload): it shows, it never acts.
    {
        let a = actions.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                if !a.orch.busy() {
                    a.drift_fresh().await;
                }
            }
        });
    }
    let backend = live::ConfigBackend::with_actions(main, &state_dir, store.clone(), actions);
    backend.set_hub(hub.clone());
    // D152: inventory, Hugging Face, downloads; engine probes (static reads of idle engines).
    let inv = crate::control::downloads::install(main, &state_dir, backend.clone());
    inv.note_started(&c);
    tokio::spawn(probe_engines(st.clone(), c.clone(), running.clone()));
    tokio::spawn(probe_media_engines(st.clone(), c.clone()));
    // D153 phase 5: standing engines, kept up through each server's docker_api
    // (it does nothing until router.toml has one; a reload that adds one is picked up)
    tokio::spawn(super::standing::run(
        st.clone(),
        c.clone(),
        state_dir.clone(),
    ));
    crate::control_api::bootstrap_hint(&local_keys, &c, main);
    let cp = Arc::new(ControlPlane {
        access: Access::new(c.access.clone(), token)
            .with_local_keys(local_keys)
            .with_sso(&state_dir),
        backend: backend.clone(),
    });
    st.control
        .set(cp.clone())
        .map_err(|_| "the control plane is already installed".to_string())?;

    // On-demand through the orchestrator.
    let pick: PickSpec = {
        let cell = cell.clone();
        Arc::new(move |m: &OnDemandModel| {
            let c = cell.get();
            let e = c.engines.get(&m.engine)?;
            let profile = if m.engine_profile.is_empty() {
                e.profiles.keys().next()?.clone()
            } else {
                m.engine_profile.clone()
            };
            if !e.profiles.contains_key(&profile) || !c.models.contains_key(&m.model) {
                return None;
            }
            Some(wiring::spec_of(
                &c,
                &schema::CardSpec {
                    engine: m.engine.clone(),
                    profile,
                    model: m.model.clone(),
                    devices: Vec::new(),
                },
            ))
        })
    };
    let (now_layout, now_spec) = {
        let r = running.lock().unwrap_or_else(|e| e.into_inner());
        (r.layout.clone(), r.spec.clone())
    };
    let source: crate::switch::ondemand_switch::RunningNow = {
        let running = running.clone();
        Arc::new(move || {
            let r = running.lock().unwrap_or_else(|e| e.into_inner());
            (r.layout.clone(), r.spec.clone())
        })
    };
    let switcher =
        Arc::new(InProcess::new(orch.clone(), pick, now_layout, now_spec).with_source(source));
    st.ext.ondemand.switcher.set(switcher).ok();
    spawn_return(
        cell.clone(),
        server.clone(),
        orch.clone(),
        store.clone(),
        running.clone(),
        st.clone(),
    );

    // Keep-in-RAM staging (0.16.81): the admin pages' view and evict button.
    {
        let running = running.clone();
        super::stage::install(super::stage::Admin {
            host: host.clone(),
            running: Arc::new(move || {
                running
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .spec
                    .clone()
            }),
        });
    }

    // Reconcile: wait for the host, then every interval (adopt; ensure only in act mode).
    {
        let (cell, server, host, store, exec, orch, running) = (
            cell.clone(),
            server.clone(),
            host.clone(),
            store.clone(),
            exec.clone(),
            orch.clone(),
            running.clone(),
        );
        let ensure = OrchEnsure {
            cell: cell.clone(),
            orch: orch.clone(),
            store: store.clone(),
        };
        tokio::spawn(async move {
            let cancel = Cancel::new();
            if let Err(e) = super::reconcile::wait_ready(
                &cell.get(),
                &server,
                exec.as_ref(),
                Duration::from_secs(10),
                &cancel,
            )
            .await
            {
                tracing::warn!("control: {server} not ready: {e}");
            }
            let boot = format!("boot-{}", now_ms());
            loop {
                let c = cell.get();
                let every = Duration::from_secs(c.control.reconcile.interval_seconds.max(10));
                let ens: Option<&dyn super::reconcile::Ensure> =
                    (c.control.mode == ControlMode::Act).then_some(&ensure as _);
                match super::reconcile::reconcile_once(&c, &server, &host, &store, ens, &boot).await
                {
                    Ok(r) if !r.actions.is_empty() => {
                        tracing::info!("reconcile {server}: {}", r.actions.join("; "))
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!("reconcile {server}: {e}"),
                }
                // RAM pressure on the stage area: evict idle copies (never during a switch).
                if !orch.busy() {
                    let spec = running
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .spec
                        .clone();
                    match host.stage_tick(&spec).await {
                        Ok(done) if !done.is_empty() => {
                            tracing::warn!("RAM stage {server}: {}", done.join("; "))
                        }
                        Ok(_) => {}
                        Err(e) => tracing::warn!("RAM stage {server}: {e}"),
                    }
                }
                tokio::time::sleep(every).await;
            }
        });
    }

    let shim = Arc::new(ShimState {
        backend: Arc::new(ControlShim {
            backend,
            server: server.clone(),
            config: Some(cell.clone()),
        }),
        callers: Arc::new(ViaControl(cp)),
    });
    let n = running.lock().unwrap_or_else(|e| e.into_inner()).spec.len();
    Ok(Started {
        message: format!(
            "control plane on (rev {}, server {server}, {n} cards seen, mode {:?}){calendar}",
            l.rev, c.control.mode
        ),
        shim: Some(shim),
        state_dir,
    })
}

/// Same cards and models as at `known` start (tests).
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_running_spec_follows_its_profile_to_the_engine_split_off() {
        let mut c = crate::control::validate::tests::sample();
        let mut m = c.engines["ninfer"].clone();
        m.spec_label.engine = Some("ninfer".into());
        let p = c
            .engines
            .get_mut("ninfer")
            .unwrap()
            .profiles
            .shift_remove("4lane")
            .unwrap();
        m.profiles.clear();
        m.profiles.insert("4lane".into(), p);
        c.engines.insert("ninfer-merged".into(), m);
        // adopted at start under the old id, read with the saved (split) config
        let s = split_engine(&c, &CardSpec::new("ninfer", "4lane", "dense", 4));
        assert_eq!(
            (s.engine.as_str(), s.profile.as_str()),
            ("ninfer-merged", "4lane")
        );
        // a profile the engine still has, and off, stay as they are
        assert_eq!(
            split_engine(&c, &CardSpec::new("ninfer", "2lane", "dense", 2)).engine,
            "ninfer"
        );
        assert!(split_engine(&c, &CardSpec::off()).is_off());
    }

    #[test]
    fn ports_are_replaced() {
        assert_eq!(with_port("http://h:8094", 8096), "http://h:8096");
        assert_eq!(with_port("http://h:8094/v1", 9), "http://h:9/v1");
        assert_eq!(with_port("http://h", 80), "http://h:80");
        assert_eq!(with_port("http://h:1", 0), "http://h:1");
    }

    #[test]
    fn on_demand_layouts_go_back_home_when_idle() {
        let due = |l: Option<&str>, last: Option<f64>, busy: bool, now: f64| {
            return_due(l, "merged-dense-tp", 1000.0, last, busy, now, 600, 300)
        };
        let od = Some("on-demand:B=inkling2-mini");
        // idle 10 minutes after the switch (never busy): back
        assert!(due(od, None, false, 1600.0).is_ok());
        assert!(
            due(od, None, false, 1599.0)
                .unwrap_err()
                .contains("idle 599")
        );
        // the last request counts from when it ended
        assert!(due(od, Some(1500.0), false, 2099.0).is_err());
        assert!(due(od, Some(1500.0), false, 2100.0).is_ok());
        // busy now, or still in the minimum stay
        assert_eq!(due(od, None, true, 5000.0).unwrap_err(), "busy");
        assert!(
            return_due(od, "merged-dense-tp", 1000.0, None, false, 1200.0, 60, 300)
                .unwrap_err()
                .contains("minimum stay")
        );
        // never after an admin switch, nor at home, nor without a known layout
        assert!(due(Some("merged-x2"), None, false, 9999.0).is_err());
        assert!(due(Some("merged-dense-tp"), None, false, 9999.0).is_err());
        assert!(due(None, None, false, 9999.0).is_err());
    }

    #[test]
    fn a_card_that_comes_up_later_gets_its_aliases_back() {
        // A switch to two cards: the overlay runs when A is ready (B still starting) and again
        // when B is: B must be back in every alias, not left out from the first look.
        let c = crate::control::validate::tests::sample();
        let server = c.servers.keys().next().unwrap().clone();
        let mut rc = RouterConfig::default();
        for (card, port) in [("A", 8094), ("B", 8096)] {
            rc.upstreams.insert(
                card.into(),
                serde_json::from_value(serde_json::json!({
                    "url": format!("http://h:{port}"), "engine": "ninfer", "lanes": 4,
                    "servedId": "m"
                }))
                .unwrap(),
            );
        }
        rc.deployments.push(Deployment {
            name: "main".into(),
            served_id: "m".into(),
            cards: vec!["A".into(), "B".into()],
            ..Deployment::default()
        });
        let st =
            crate::state::AppState::new(crate::config::Snapshot::build(rc, None).unwrap(), None);
        let mut spec = Spec::new();
        spec.insert("A".into(), CardSpec::new("ninfer", "4lane", "dense", 4));
        spec.insert("B".into(), CardSpec::new("ninfer", "4lane", "dense", 4));
        let running = Arc::new(Mutex::new(Running {
            layout: Some("L".into()),
            spec,
            ready: vec!["A".into()],
            known: true,
        }));
        let (c2, srv, r2) = (Arc::new(c), server.clone(), running.clone());
        st.overlay
            .set(Arc::new(move |rc: &mut RouterConfig| {
                let r = r2.lock().unwrap().clone();
                overlay(&c2, &srv, &r, rc);
            }))
            .ok();
        st.reapply_overlay();
        assert_eq!(st.snapshot().config.deployments[0].cards, ["A"]);
        running.lock().unwrap().ready = vec!["A".into(), "B".into()];
        st.reapply_overlay();
        assert_eq!(st.snapshot().config.deployments[0].cards, ["A", "B"]);
    }

    #[test]
    fn effort_rules_follow_the_running_model() {
        let mut c = crate::control::validate::tests::sample();
        let server = c.servers.keys().next().unwrap().clone();
        let art = c
            .models
            .get_mut("dense")
            .unwrap()
            .artifacts
            .get_mut("ninfer")
            .unwrap();
        art.params = Some(crate::control::schema::RequestParams {
            effort_levels: Some(["none", "low", "high", "xhigh"].map(String::from).to_vec()),
            ..Default::default()
        });
        let mut rc = RouterConfig::default();
        for (card, port) in [("A", 8094), ("B", 8096)] {
            rc.upstreams.insert(
                card.into(),
                serde_json::from_value(serde_json::json!({
                    "url": format!("http://h:{port}"), "engine": "ninfer", "lanes": 4,
                    "servedId": "m"
                }))
                .unwrap(),
            );
        }
        // the file wrote this live-pool name for another engine's levels
        let mut live = Deployment {
            name: "live".into(),
            served_id: "m".into(),
            cards: vec!["A".into()],
            ..Deployment::default()
        };
        live.model_info.insert(
            "effort_levels".into(),
            serde_json::json!(["none", "low", "medium", "xhigh"]),
        );
        live.model_info
            .insert("thinking_off_effort".into(), serde_json::json!("none"));
        rc.deployments.push(live);
        let mut spec = Spec::new();
        spec.insert("A".into(), CardSpec::new("ninfer", "4lane", "dense", 4));
        spec.insert("B".into(), CardSpec::off());
        let run = Running {
            layout: Some("L".into()),
            spec: spec.clone(),
            ready: vec!["A".into()],
            known: true,
        };
        let mut rc1 = rc.clone();
        overlay(&c, &server, &run, &mut rc1);
        let d = &rc1.deployments[0];
        assert_eq!(d.effort_levels().unwrap(), ["none", "low", "high", "xhigh"]);
        // what runs says nothing about thinking off: the file's rule stays
        assert_eq!(
            d.model_info["thinking_off_effort"],
            serde_json::json!("none")
        );
        // "high" now passes instead of becoming "medium"
        let mut body = serde_json::json!({"reasoning_effort": "high"})
            .as_object()
            .unwrap()
            .clone();
        crate::effort::apply(&mut body, d.effort_levels().as_deref(), None);
        assert_eq!(body["reasoning_effort"], "high");
        // a model and engine with no rules leave the file's levels alone
        c.models
            .get_mut("dense")
            .unwrap()
            .artifacts
            .get_mut("ninfer")
            .unwrap()
            .params = None;
        c.engines.get_mut("ninfer").unwrap().params.effort_levels = None;
        let mut rc2 = rc.clone();
        overlay(&c, &server, &run, &mut rc2);
        assert_eq!(
            rc2.deployments[0].effort_levels().unwrap(),
            ["none", "low", "medium", "xhigh"]
        );
    }

    #[test]
    fn a_route_to_a_running_model_gets_its_own_deployment() {
        // Qwen4's case: a reject-when-cold route to a catalog model that runs on a card the
        // file wrote a ninfer live-pool name for. The route must be served as itself, with
        // the running artifact's effort rules, not "not offered here" and `auto`.
        let mut c = crate::control::validate::tests::sample();
        let server = c.servers.keys().next().unwrap().clone();
        c.routes.insert(
            "dense-direct".into(),
            crate::control::schema::Route {
                targets: vec![crate::control::schema::Target {
                    model: Some("dense".into()),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        c.models
            .get_mut("dense")
            .unwrap()
            .artifacts
            .get_mut("ninfer")
            .unwrap()
            .params = Some(crate::control::schema::RequestParams {
            effort_levels: Some(["none", "low", "high", "xhigh"].map(String::from).to_vec()),
            thinking_off: Some("enable_thinking".into()),
            ..Default::default()
        });
        let mut rc = RouterConfig::default();
        for (card, port) in [("A", 8094), ("B", 8096)] {
            rc.upstreams.insert(
                card.into(),
                serde_json::from_value(serde_json::json!({
                    "url": format!("http://h:{port}"), "engine": "ninfer", "lanes": 4,
                    "servedId": "inkling-2-mini"
                }))
                .unwrap(),
            );
        }
        rc.deployments.push(Deployment {
            name: "live".into(),
            served_id: "inkling-2-mini".into(),
            cards: vec!["A".into(), "B".into()],
            ..Deployment::default()
        });
        let mut spec = Spec::new();
        spec.insert("A".into(), CardSpec::new("ninfer", "4lane", "dense", 4));
        spec.insert("B".into(), CardSpec::off());
        let mut run = Running {
            layout: Some("L".into()),
            spec,
            ready: vec!["A".into()],
            known: true,
        };
        let mut rc1 = rc.clone();
        overlay(&c, &server, &run, &mut rc1);
        let d = rc1
            .deployments
            .iter()
            .find(|d| d.name == "dense-direct")
            .expect("a deployment for the route");
        assert!(!d.relay);
        assert_eq!(d.cards, ["A"]);
        assert_eq!(d.served_id, rc1.upstreams["A"].served_id);
        assert_ne!(d.served_id, "inkling-2-mini");
        assert_eq!(d.model_info["engine"], "ninfer");
        assert_eq!(d.effort_levels().unwrap(), ["none", "low", "high", "xhigh"]);
        assert_eq!(d.thinking_off_effort().as_deref(), Some("enable_thinking"));
        assert!(d.model_info.contains_key("max_input_tokens"));
        // the on-demand route keeps its relay name; pool and card routes stay the file's
        assert!(
            rc1.deployments
                .iter()
                .any(|d| d.name == "small-model" && d.relay)
        );
        assert!(!rc1.deployments.iter().any(|d| d.name == "dense-27b"));
        // nothing runs the model (or its card is not ready): no deployment
        run.ready.clear();
        let mut rc2 = rc.clone();
        overlay(&c, &server, &run, &mut rc2);
        assert!(!rc2.deployments.iter().any(|d| d.name == "dense-direct"));
        // a file deployment of that name wins
        run.ready = vec!["A".into()];
        let mut rc3 = rc.clone();
        rc3.deployments.push(Deployment {
            name: "dense-direct".into(),
            served_id: "x".into(),
            cards: vec!["B".into()],
            ..Deployment::default()
        });
        overlay(&c, &server, &run, &mut rc3);
        let n: Vec<_> = rc3
            .deployments
            .iter()
            .filter(|d| d.name == "dense-direct")
            .collect();
        assert_eq!(n.len(), 1);
        assert_eq!(n[0].cards, ["B"]);
    }

    #[test]
    fn an_on_demand_name_that_runs_is_a_deployment_of_its_own_and_strict_names_are_copied() {
        // 0.16.85: an on-demand route is the relay's name only while its model runs nowhere;
        // once a card runs it, the name is served like any other (window, effort rules, live).
        let mut c = crate::control::validate::tests::sample();
        let server = c.servers.keys().next().unwrap().clone();
        c.router.strict_models = true;
        let model = c.routes["small-model"]
            .targets
            .iter()
            .find_map(|t| t.model.clone())
            .unwrap();
        let mut rc = RouterConfig::default();
        for (card, port) in [("A", 8094), ("B", 8096)] {
            rc.upstreams.insert(
                card.into(),
                serde_json::from_value(serde_json::json!({
                    "url": format!("http://h:{port}"), "engine": "ninfer", "lanes": 4,
                    "servedId": "x"
                }))
                .unwrap(),
            );
        }
        let pick = on_demand_models(&c)["small-model"].clone();
        let mut spec = Spec::new();
        spec.insert("A".into(), CardSpec::new("ninfer", "4lane", "dense", 4));
        spec.insert(
            "B".into(),
            CardSpec::new(&pick.engine, &pick.engine_profile, &model, 2),
        );
        let mut run = Running {
            layout: Some("L".into()),
            spec,
            ready: vec!["A".into()],
            known: true,
        };
        // B is not ready yet: still the relay's name
        let mut rc1 = rc.clone();
        overlay(&c, &server, &run, &mut rc1);
        assert!(rc1.strict_models);
        assert!(rc1.route_names.iter().any(|n| n == "small-model"));
        let n: Vec<_> = rc1
            .deployments
            .iter()
            .filter(|d| d.name == "small-model")
            .collect();
        assert_eq!(n.len(), 1);
        assert!(n[0].relay);
        // B serves it: one deployment, on B, not the relay's
        run.ready.push("B".into());
        let mut rc2 = rc.clone();
        overlay(&c, &server, &run, &mut rc2);
        let n: Vec<_> = rc2
            .deployments
            .iter()
            .filter(|d| d.name == "small-model")
            .collect();
        assert_eq!(n.len(), 1, "{n:?}");
        assert!(!n[0].relay);
        assert_eq!(n[0].cards, ["B"]);
        assert_eq!(n[0].served_id, rc2.upstreams["B"].served_id);
    }

    #[test]
    fn running_cards_drive_upstreams_and_aliases() {
        let mut c = crate::control::validate::tests::sample();
        // the running profile's window and sampling defaults (the file says 65536)
        let prof = c
            .engines
            .get_mut("ninfer")
            .unwrap()
            .profiles
            .get_mut("4lane")
            .unwrap();
        prof.ctx = Some(94208);
        prof.sampling
            .insert("temperature".into(), serde_json::json!(0.6));
        prof.sampling.insert("top_k".into(), serde_json::json!(20));
        let server = c.servers.keys().next().unwrap().clone();
        let mut rc = RouterConfig::default();
        for (card, port) in [("A", 8094), ("B", 8096)] {
            rc.upstreams.insert(
                card.into(),
                serde_json::from_value(serde_json::json!({
                    "url": format!("http://h:{port}"), "engine": "ninfer", "lanes": 4,
                    "servedId": "m"
                }))
                .unwrap(),
            );
        }
        let mut main = Deployment {
            name: "main".into(),
            served_id: "m".into(),
            cards: vec!["A".into(), "B".into()],
            ..Deployment::default()
        };
        main.model_info
            .insert("max_input_tokens".into(), serde_json::json!(65536));
        main.model_info
            .insert("max_output_tokens".into(), serde_json::json!(65536));
        // the file's own default wins over the profile's
        main.params.insert("top_k".into(), serde_json::json!(40));
        rc.deployments.push(main);
        rc.deployments.push(Deployment {
            name: "pinned".into(),
            served_id: "other".into(),
            cards: vec!["A".into()],
            ..Deployment::default()
        });
        let mut spec = Spec::new();
        spec.insert("A".into(), CardSpec::new("ninfer", "4lane", "dense", 4));
        spec.insert("B".into(), CardSpec::off());
        let run = Running {
            layout: Some("L".into()),
            spec,
            ready: vec!["A".into()],
            known: true,
        };
        overlay(&c, &server, &run, &mut rc);
        assert!(!rc.upstreams["B"].online);
        assert!(
            !rc.upstreams["B"].held,
            "off, not held: A's instance does not span it"
        );
        // tensor-parallel: A's instance spans B, which is held (not down: on-demand may switch it)
        assert_eq!(rc.upstreams["A"].lanes, 4);
        // limits follow the running profile; sampling fills what the file leaves out
        let main = &rc.deployments[0];
        assert_eq!(main.max_input_tokens(), Some(94208));
        assert_eq!(
            main.model_info["max_output_tokens"],
            serde_json::json!(94208)
        );
        assert_eq!(main.params["temperature"], serde_json::json!(0.6));
        assert_eq!(main.params["top_k"], serde_json::json!(40));
        // /v1/models names the window the way clients read it
        let snap = crate::config::Snapshot::build(rc.clone(), None).unwrap();
        let listed = crate::server::models(&snap);
        let m = listed["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == "main")
            .unwrap()
            .clone();
        assert_eq!(m["max_model_len"], serde_json::json!(94208));
        assert_eq!(m["context_length"], serde_json::json!(94208));
        let info = crate::server::model_info(&snap);
        let mi = info["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["model_name"] == "main")
            .unwrap()
            .clone();
        assert_eq!(mi["model_info"]["max_model_len"], serde_json::json!(94208));
        assert_eq!(mi["litellm_params"]["temperature"], serde_json::json!(0.6));
        let mut tp = run.clone();
        tp.spec.get_mut("A").unwrap().devices = vec!["A".into(), "B".into()];
        tp.spec.get_mut("A").unwrap().lanes = 6;
        let mut rc2 = rc.clone();
        overlay(&c, &server, &tp, &mut rc2);
        assert!(rc2.upstreams["B"].held && !rc2.upstreams["B"].online);
        assert!(!rc2.upstreams["A"].held);
        assert_eq!(
            rc2.upstreams["A"].lanes, 6,
            "the running profile's lanes, not the file's"
        );
        // and back to a 4-lane layout: 4 again
        overlay(&c, &server, &run, &mut rc2);
        assert_eq!(rc2.upstreams["A"].lanes, 4);
        assert_eq!(rc.upstreams["A"].catalog_model.as_deref(), Some("dense"));
        assert_eq!(rc.deployments[0].cards, ["A"]);
        assert_eq!(
            rc.layout.as_deref(),
            Some("L"),
            "the running layout, not the file's"
        );
        // the engine id ("m" in the file) became the card's: the sample's served id
        assert_eq!(rc.upstreams["A"].served_id, "dense-27b");
        assert_eq!(rc.deployments[0].served_id, "dense-27b");
        assert_eq!(
            rc.deployments[1].served_id, "other",
            "not the cards' id: left alone"
        );
        assert!(!rc.on_demand.dry_run);
        assert!(rc.on_demand.profiles_api.is_empty());
        crate::config::validate(&rc).unwrap();
    }
}
