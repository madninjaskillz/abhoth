//! The admin API over the real control plane: `router.toml` ([`crate::control::load`],
//! [`crate::control::validate`]) and `router.db` ([`crate::control::store`]).
//!
//! Reads (state, config, jobs, audit, routes) and config saves (check, backup, atomic write,
//! audit) are here. Switches, plans, leases and card offline/online belong to the orchestrator
//! and slots (C5-C7); until those are plugged in with [`ConfigBackend::with_actions`] those
//! calls answer 501 and change nothing. Telemetry is filled by the same hook.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::sync::broadcast;

use super::model::*;
use super::{ApiError, ApiResult, ControlBackend, Event};
use crate::control::lifecycle::{Instance, InstanceState};
use crate::control::load::{self, Loaded};
use crate::control::schema::{ColdPolicy, ControlConfig, LayoutCard, Target};
use crate::control::store::Store;
use crate::control::validate::{self, Issue, Level};

/// What the orchestrator, slots and telemetry add (plugged in by their owners).
#[async_trait::async_trait]
pub trait Actions: Send + Sync {
    /// Fill live data into a state built from config + store (telemetry, in-flight, leases).
    fn decorate(&self, _state: &mut StateView) {}
    fn leases(&self) -> LeasesView {
        LeasesView::default()
    }
    async fn plan(&self, server: &str, layout: &str) -> ApiResult<Plan>;
    async fn switch(&self, server: &str, layout: &str, who: &str) -> ApiResult<Job>;
    async fn cancel_job(&self, id: &str, who: &str) -> ApiResult<Job>;
    async fn set_card(&self, card: &str, state: &str, reason: &str, who: &str) -> ApiResult<Job>;
    async fn card_residence(&self, _card: &str) -> ApiResult<serde_json::Value> {
        Err(not_built())
    }
    async fn set_card_residence(
        &self,
        _card: &str,
        _to: &str,
        _confirm: bool,
        _reason: &str,
        _who: &str,
    ) -> ApiResult<serde_json::Value> {
        Err(not_built())
    }
    async fn vm_state(&self, _server: &str) -> ApiResult<serde_json::Value> {
        Err(not_built())
    }
    async fn vm_action(
        &self,
        _server: &str,
        _action: &str,
        _confirm: bool,
        _who: &str,
    ) -> ApiResult<serde_json::Value> {
        Err(not_built())
    }
    async fn release_lease(&self, key: &str, who: &str) -> ApiResult<()>;
    /// What serves route `r` now, as the data plane sees it (`card A (ninfer)`): the same
    /// answer as `/v1/abhoth/models`. `None`: not known here (the cards' instances are used).
    fn serving(&self, _r: &RouteView) -> Option<Vec<String>> {
        None
    }
    /// A reload (a hand edit or a save) loaded a valid config: the orchestrator, the host and
    /// its satellites use it from now on (4.9). Nothing is restarted.
    fn config_reloaded(&self, _c: Arc<ControlConfig>) {}
}

pub struct ConfigBackend {
    main: PathBuf,
    backups: PathBuf,
    store: Arc<Store>,
    loaded: Mutex<Option<Loaded>>,
    error: Mutex<Option<String>>,
    tx: broadcast::Sender<Event>,
    actions: Option<Arc<dyn Actions>>,
    /// Serialises saves (check + write + audit as one step).
    save_lock: tokio::sync::Mutex<()>,
    /// This router's bridges, told of each saved config ([`Self::set_hub`]).
    hub: std::sync::OnceLock<Arc<crate::bridges::Hub>>,
}

fn not_built() -> ApiError {
    ApiError::new(
        501,
        "the orchestrator is not plugged in yet; nothing was changed",
    )
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn problem(i: &Issue) -> Problem {
    Problem {
        path: i.path.clone(),
        line: i.line.map(|l| l as u32),
        message: i.message.clone(),
        severity: match i.level {
            Level::Error => "error",
            Level::Warning => "warning",
        }
        .into(),
    }
}

/// A line diff (`-old`/`+new`), enough for the audit and the save dialog.
pub fn line_diff(old: &str, new: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    // LCS table (config files are small).
    let (n, m) = (a.len(), b.len());
    let mut t = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[i][j] = if a[i] == b[j] {
                t[i + 1][j + 1] + 1
            } else {
                t[i + 1][j].max(t[i][j + 1])
            };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, String::new());
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            i += 1;
            j += 1;
        } else if j < m && (i == n || t[i][j + 1] > t[i + 1][j]) {
            out.push_str(&format!("+{}\n", b[j]));
            j += 1;
        } else {
            out.push_str(&format!("-{}\n", a[i]));
            i += 1;
        }
    }
    out
}

fn target_text(t: &Target) -> String {
    let base = if let Some(p) = &t.pool {
        match &t.engine {
            Some(e) => format!("pool:{p} ({e})"),
            None => format!("pool:{p}"),
        }
    } else if let Some(c) = &t.card {
        format!("card:{c}")
    } else if let Some(u) = &t.upstream {
        format!("upstream:{u}/{}", t.model.clone().unwrap_or_default())
    } else {
        format!("model:{}", t.model.clone().unwrap_or_default())
    };
    if t.fallback {
        format!("{base} (fallback)")
    } else {
        base
    }
}

fn cold_text(c: &ColdPolicy) -> &'static str {
    match c {
        ColdPolicy::Reject => "reject",
        ColdPolicy::Fallback => "fallback",
        ColdPolicy::OnDemand => "on_demand",
    }
}

fn spec_text(c: &LayoutCard) -> String {
    match c {
        LayoutCard::Word(w) => w.clone(),
        LayoutCard::Spec(s) if !s.devices.is_empty() => format!(
            "{} / {} / {} (over {})",
            s.engine,
            s.profile,
            s.model,
            s.devices.join("+")
        ),
        LayoutCard::Spec(s) => format!("{} / {} / {}", s.engine, s.profile, s.model),
        LayoutCard::Roles(r) => r
            .iter()
            .map(|r| {
                let mut t = format!("{}: {}", r.role.as_str(), r.engine);
                if let Some(p) = &r.profile {
                    t.push_str(&format!(" / {p}"));
                }
                if !r.model.is_empty() {
                    t.push_str(&format!(" / {}", r.model));
                }
                if let Some(g) = r.vram_gib {
                    t.push_str(&format!(" ({g} GiB)"));
                }
                if r.keep {
                    t.push_str(" (kept)");
                }
                t
            })
            .collect::<Vec<_>>()
            .join(" + "),
    }
}

/// What a media kind's always-on engine does, for a card whose `engines` table does not say.
fn media_kind(api: Option<crate::control::schema::MediaApi>) -> Option<&'static str> {
    use crate::control::schema::MediaApi as M;
    Some(match api? {
        M::Comfyui | M::OpenaiImages => "image",
        M::OpenaiSpeech | M::Synth => "tts",
        M::Wyoming | M::OpenaiStt => "stt",
        M::Sa3 => "music",
    })
}

/// One card for the chat's card strip ([`ControlBackend::chat_cards`]): its letter, what it
/// is, the engine and model that run there and their lanes and context (from the engine
/// profile), its always-on services and a state word. The data plane fills in what only it
/// knows (online, replies running, the served context).
pub(crate) fn chat_card(
    c: &ControlConfig,
    srv: &ServerView,
    cv: &CardView,
    card: &crate::control::schema::Card,
) -> orca_core::router_mode::RouterCard {
    let services: Vec<(&String, &crate::control::schema::Engine)> = c
        .engines
        .iter()
        .filter(|(_, e)| e.is_standing() && e.port.get(&cv.id).is_some())
        .collect();
    let mut kinds: Vec<String> = Vec::new();
    for (id, e) in &services {
        let listed: Vec<String> = card
            .engines
            .as_ref()
            .map(|m| {
                m.iter()
                    .filter(|(k, list)| k.as_str() != "llm" && list.iter().any(|x| x == *id))
                    .map(|(k, _)| k.clone())
                    .collect()
            })
            .unwrap_or_default();
        let found = if listed.is_empty() {
            media_kind(e.media_api)
                .map(|k| vec![k.to_string()])
                .unwrap_or_default()
        } else {
            listed
        };
        for k in found {
            if !kinds.contains(&k) {
                kinds.push(k);
            }
        }
    }
    let e = cv.engine.as_ref();
    let held_by = e
        .and_then(|e| e.state.strip_prefix("held by "))
        .map(str::to_string);
    let offline_admin = matches!(cv.admin_state.as_str(), "offline" | "excluded" | "missing");
    let state = if offline_admin {
        "offline"
    } else {
        match e.map(|e| (e.state.as_str(), e.healthy)) {
            Some((_, _)) if held_by.is_some() => "serving",
            Some(("ready", true)) => "serving",
            Some(("ready", false)) | Some(("failed", _)) => "offline",
            Some(("preparing" | "starting" | "warming" | "draining" | "stopping", _)) => {
                "switching"
            }
            Some(("unknown", _)) => "",
            _ if !services.is_empty() => "service",
            _ => "off",
        }
    };
    let profile = e.and_then(|e| {
        c.engines
            .get(&e.engine)
            .and_then(|en| en.profiles.get(&e.profile).map(|p| (en, p)))
    });
    orca_core::router_mode::RouterCard {
        id: cv.id.clone(),
        engine: e.map(|e| e.engine.clone()).filter(|s| !s.is_empty()),
        model: e.map(|e| e.model.clone()).filter(|s| !s.is_empty()),
        online: state == "serving",
        server: Some(srv.title.clone()).filter(|s| !s.is_empty()),
        label: Some(card.label.trim().to_string()).filter(|s| !s.is_empty()),
        device: if card.is_cpu() { "cpu" } else { "gpu" }.into(),
        memory_gib: card.memory_gib(),
        engine_title: e.map(|e| e.title.clone()).filter(|s| !s.is_empty()),
        model_title: e
            .and_then(|e| c.models.get(&e.model))
            .map(|m| m.title.trim().to_string())
            .filter(|t| !t.is_empty()),
        state: state.into(),
        busy: 0,
        lanes: profile.map(|(_, p)| p.lanes).filter(|n| *n > 0),
        context: profile
            .and_then(|(en, p)| p.ctx.or(en.max_context))
            .and_then(|n| i64::try_from(n).ok()),
        held_by,
        services: services
            .iter()
            .map(|(id, e)| {
                let t = e.title.trim();
                if t.is_empty() {
                    (*id).clone()
                } else {
                    t.to_string()
                }
            })
            .collect(),
        service_kinds: kinds,
        note: cv.admin_note.clone(),
    }
}

/// What serves a route whose targets are `targets` (as [`target_text`] writes them), by what
/// the cards' instances run: `card A (ninfer)` for each ready, healthy card its first targets
/// reach, else its fallback targets'. `upstream:` targets are not counted (no card).
pub(crate) fn serving_from_instances(targets: &[String], instances: &[Instance]) -> Vec<String> {
    let ready: Vec<&Instance> = instances
        .iter()
        .filter(|i| !i.engine.is_empty() && i.state == InstanceState::Ready && !i.unhealthy)
        .collect();
    let hit = |t: &str| -> Vec<&Instance> {
        if let Some(rest) = t.strip_prefix("pool:") {
            let engine = rest
                .split_once(" (")
                .map(|(_, e)| e.trim_end_matches(')').to_string());
            ready
                .iter()
                .filter(|i| engine.as_deref().is_none_or(|e| i.engine == e))
                .copied()
                .collect()
        } else if let Some(c) = t.strip_prefix("card:") {
            ready.iter().filter(|i| i.card == c).copied().collect()
        } else if let Some(m) = t.strip_prefix("model:") {
            ready
                .iter()
                .filter(|i| i.spec.as_ref().is_some_and(|s| s.model == m))
                .copied()
                .collect()
        } else {
            Vec::new()
        }
    };
    let mut out: Vec<String> = Vec::new();
    for fallback in [false, true] {
        for t in targets {
            let (t, fb) = match t.strip_suffix(" (fallback)") {
                Some(t) => (t, true),
                None => (t.as_str(), false),
            };
            if fb != fallback {
                continue;
            }
            for i in hit(t) {
                let s = format!("card {} ({})", i.card, i.engine);
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

impl ConfigBackend {
    /// `main`: router.toml; `state_dir`: where `backups/` goes.
    pub fn new(main: &Path, state_dir: &Path, store: Arc<Store>) -> Arc<Self> {
        let (tx, _) = broadcast::channel(256);
        let me = Arc::new(Self {
            main: main.to_path_buf(),
            backups: state_dir.join("backups"),
            store,
            loaded: Mutex::new(None),
            error: Mutex::new(None),
            tx,
            actions: None,
            save_lock: tokio::sync::Mutex::new(()),
            hub: Default::default(),
        });
        me.reload();
        me
    }

    /// The bridges of the router this backend belongs to: a save sets their base. Without it
    /// the process's hub is used.
    pub fn set_hub(&self, hub: Arc<crate::bridges::Hub>) {
        let _ = self.hub.set(hub);
    }

    pub fn with_actions(
        main: &Path,
        state_dir: &Path,
        store: Arc<Store>,
        actions: Arc<dyn Actions>,
    ) -> Arc<Self> {
        let (tx, _) = broadcast::channel(256);
        let me = Arc::new(Self {
            main: main.to_path_buf(),
            backups: state_dir.join("backups"),
            store,
            loaded: Mutex::new(None),
            error: Mutex::new(None),
            tx,
            actions: Some(actions),
            save_lock: tokio::sync::Mutex::new(()),
            hub: Default::default(),
        });
        me.reload();
        me
    }

    /// Publish an event (the orchestrator's job steps, telemetry ticks).
    pub fn publish(&self, e: Event) {
        let _ = self.tx.send(e);
    }

    /// Re-read the file (watcher, SIGHUP); an invalid file keeps the old config.
    pub fn reload(&self) {
        match load::load(&self.main) {
            Ok(l) => {
                let errs: Vec<String> = validate::validate_loaded(&l)
                    .iter()
                    .filter(|i| i.level == Level::Error)
                    .map(|i| i.to_string())
                    .collect();
                if errs.is_empty() {
                    let rev = l.rev.clone();
                    // The bridges' overlay and the media routes read the saved file too.
                    if let Some(h) = self.hub.get().cloned().or_else(crate::bridges::installed) {
                        h.set_base(Arc::new(l.config.clone()));
                    }
                    if let Some(a) = &self.actions {
                        a.config_reloaded(Arc::new(l.config.clone()));
                    }
                    *self.loaded.lock().unwrap() = Some(l);
                    *self.error.lock().unwrap() = None;
                    self.publish(Event {
                        kind: "config",
                        data: json!({"rev": rev}),
                    });
                } else {
                    *self.error.lock().unwrap() = Some(errs.join("\n"));
                }
            }
            Err(issues) => {
                *self.error.lock().unwrap() = Some(
                    issues
                        .iter()
                        .map(|i| i.to_string())
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
            }
        }
    }

    fn config_of(&self) -> Option<(ControlConfig, String)> {
        self.loaded
            .lock()
            .unwrap()
            .as_ref()
            .map(|l| (l.config.clone(), l.rev.clone()))
    }

    fn main_text(&self) -> String {
        std::fs::read_to_string(&self.main).unwrap_or_default()
    }

    fn backup(&self, old_text: &str, old_rev: &str) -> Result<(), String> {
        std::fs::create_dir_all(&self.backups).map_err(|e| format!("backups: {e}"))?;
        let name = format!(
            "router.toml.bak-{}-{old_rev}",
            chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
        );
        std::fs::write(self.backups.join(name), old_text).map_err(|e| format!("backup: {e}"))?;
        // keep the last 100
        if let Ok(rd) = std::fs::read_dir(&self.backups) {
            let mut v: Vec<PathBuf> = rd
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with("router.toml.bak-"))
                })
                .collect();
            v.sort();
            if v.len() > 100 {
                for p in &v[..v.len() - 100] {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl ControlBackend for ConfigBackend {
    fn state(&self) -> StateView {
        let mut st = StateView {
            config_error: self.error.lock().unwrap().clone(),
            updated: now_ms(),
            ..Default::default()
        };
        let Some((c, rev)) = self.config_of() else {
            return st;
        };
        st.rev = rev;
        st.mode = format!("{:?}", c.control.mode).to_lowercase();
        let instances = self.store.instances(None).unwrap_or_default();
        for (sid, s) in &c.servers {
            let active = self.store.active_layout(sid).ok().flatten();
            let cards = c
                .cards
                .iter()
                .filter(|(_, card)| &card.server == sid)
                .map(|(cid, card)| {
                    let admin = self.store.card_admin(cid).ok();
                    let inst = instances
                        .iter()
                        .find(|i| &i.card == cid && &i.server == sid);
                    let own = inst.filter(|i| !i.engine.is_empty());
                    // A card another card's instance spans (tensor parallel) shows that one.
                    let holder = instances.iter().find(|i| {
                        &i.server == sid
                            && &i.card != cid
                            && !i.engine.is_empty()
                            && i.spec
                                .as_ref()
                                .is_some_and(|s| s.devices.iter().any(|d| d == cid))
                    });
                    let held_by = own.is_none().then_some(holder).flatten();
                    CardView {
                        id: cid.clone(),
                        server: sid.clone(),
                        gpu_uuid: card.gpu_uuid.clone(),
                        label: card.label.clone(),
                        managed: card.managed,
                        admin_state: if card.managed {
                            admin
                                .as_ref()
                                .map(|a| a.state.as_str().to_string())
                                .unwrap_or_else(|| "online".into())
                        } else {
                            "unmanaged".into()
                        },
                        admin_note: admin
                            .as_ref()
                            .filter(|a| !a.reason.is_empty())
                            .map(|a| format!("{} ({})", a.reason, a.by))
                            .or_else(|| {
                                held_by.map(|h| {
                                    format!("held by card {} (one server over both)", h.card)
                                })
                            }),
                        engine: own.or(held_by).map(|i| EngineView {
                            engine: i.engine.clone(),
                            title: c
                                .engines
                                .get(&i.engine)
                                .map(|e| e.title.trim().to_string())
                                .unwrap_or_default(),
                            profile: i
                                .spec
                                .as_ref()
                                .map(|s| s.profile.clone())
                                .unwrap_or_default(),
                            model: i.spec.as_ref().map(|s| s.model.clone()).unwrap_or_default(),
                            served_id: String::new(),
                            state: if held_by.is_some_and(|h| std::ptr::eq(h, i)) {
                                format!("held by {}", i.card)
                            } else {
                                i.state.as_str().to_string()
                            },
                            since: i.since * 1000,
                            healthy: !i.unhealthy,
                        }),
                        telemetry: None,
                        lanes: 0,
                        inflight: 0,
                        queued: 0,
                        leases: 0,
                        on_demand: card.on_demand,
                        foreign: vec![],
                        device: if card.is_cpu() { "cpu" } else { "gpu" }.into(),
                        ram_gib: card.ram_gib,
                        cores: card.cores,
                        drift: None,
                        residence: None,
                    }
                })
                .collect();
            st.servers.push(ServerView {
                id: sid.clone(),
                title: if s.title.is_empty() {
                    sid.clone()
                } else {
                    s.title.clone()
                },
                reachability: "unknown".into(),
                exec: format!("{:?}", s.exec).to_lowercase(),
                active_layout: active.as_ref().map(|a| a.layout.clone()),
                drift: false,
                hostctl_ok: true,
                cards,
                vm: None,
            });
            for (lid, l) in &c.layouts {
                if l.hidden {
                    continue;
                }
                let on_server = l
                    .cards
                    .keys()
                    .any(|k| c.cards.get(k).is_some_and(|cd| &cd.server == sid));
                if !on_server {
                    continue;
                }
                st.layouts.push(LayoutView {
                    id: lid.clone(),
                    title: l.title.clone(),
                    server: sid.clone(),
                    mode: l.mode.clone().unwrap_or_default(),
                    cards: l
                        .cards
                        .iter()
                        .map(|(k, v)| (k.clone(), spec_text(v)))
                        .collect::<BTreeMap<_, _>>(),
                    active: active.as_ref().is_some_and(|a| &a.layout == lid),
                    source: l.source.clone().unwrap_or_else(|| "config".into()),
                });
            }
        }
        for (gid, g) in &c.guards {
            st.guards.push(GuardView {
                id: gid.clone(),
                kind: serde_json::to_value(g.kind)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default(),
                active: false,
                stale: false,
                blocks: g
                    .blocks
                    .iter()
                    .filter_map(|b| serde_json::to_value(b).ok()?.as_str().map(str::to_string))
                    .collect(),
                reason: None,
                retry_seconds: g.retry_seconds,
            });
        }
        if let Ok(jobs) = self.store.jobs(None, 20)
            && let Some(j) = jobs.iter().find(|j| !j.state.finished())
        {
            let steps = self.store.steps(&j.id).unwrap_or_default();
            st.job = Some(JobSummary {
                id: j.id.clone(),
                server: j.server.clone(),
                kind: j.kind.clone(),
                target: j.target.clone(),
                state: j.state.as_str().into(),
                step: steps.len() as u32,
                steps: 12,
                title: steps.last().map(|s| s.name.clone()).unwrap_or_default(),
                started: j.started.unwrap_or(j.created) * 1000,
                estimate_seconds: 0,
            });
        }
        if let Some(a) = &self.actions {
            a.decorate(&mut st);
        }
        st
    }

    fn config(&self) -> ConfigDoc {
        let rev = self
            .loaded
            .lock()
            .unwrap()
            .as_ref()
            .map(|l| l.rev.clone())
            .unwrap_or_default();
        ConfigDoc {
            rev,
            path: self.main.display().to_string(),
            text: self.main_text(),
            error: self.error.lock().unwrap().clone(),
        }
    }

    fn jobs(&self, limit: usize) -> Vec<Job> {
        self.store
            .jobs(None, limit)
            .unwrap_or_default()
            .into_iter()
            .map(|j| self.job(&j.id).unwrap_or_default())
            .collect()
    }

    fn job(&self, id: &str) -> Option<Job> {
        let j = self.store.job(id).ok()??;
        let steps = self.store.steps(id).unwrap_or_default();
        Some(Job {
            id: j.id.clone(),
            server: j.server.clone(),
            kind: j.kind.clone(),
            from: (!j.from_layout.is_empty()).then(|| j.from_layout.clone()),
            target: j.target.clone(),
            requested_by: j.requested_by.clone(),
            state: j.state.as_str().into(),
            started: j.started.unwrap_or(j.created) * 1000,
            ended: j.ended.map(|e| e * 1000),
            error: j.error.clone(),
            steps: steps
                .iter()
                .enumerate()
                .map(|(i, s)| JobStep {
                    n: i as u32 + 1,
                    title: if s.card.is_empty() {
                        s.name.clone()
                    } else {
                        format!("{} ({})", s.name, s.card)
                    },
                    state: s.state.clone(),
                    seconds: s.ended.map(|e| (e - s.started) as f64).unwrap_or(0.0),
                    output: (!s.detail.is_empty()).then(|| s.detail.clone()),
                })
                .collect(),
        })
    }

    fn audit(&self, limit: usize, before: Option<i64>) -> Vec<AuditRow> {
        self.store
            .audit_rows(limit + before.map_or(0, |_| 1000))
            .unwrap_or_default()
            .into_iter()
            .filter(|a| before.is_none_or(|b| a.id < b))
            .take(limit)
            .map(|a| AuditRow {
                id: a.id,
                time: a.ts * 1000,
                who: a.who,
                target: if a.action.starts_with("config") {
                    "router.toml".into()
                } else {
                    String::new()
                },
                action: a.action,
                rev_from: (!a.old_rev.is_empty()).then_some(a.old_rev),
                rev_to: (!a.new_rev.is_empty()).then_some(a.new_rev),
                diff: (!a.diff.is_empty()).then_some(a.diff),
                reason: (!a.reason.is_empty()).then_some(a.reason),
            })
            .collect()
    }

    fn leases(&self) -> LeasesView {
        self.actions
            .as_ref()
            .map(|a| a.leases())
            .unwrap_or_default()
    }

    fn routes(&self) -> Vec<RouteView> {
        let Some((c, _)) = self.config_of() else {
            return vec![];
        };
        let instances = self.store.instances(None).unwrap_or_default();
        c.routes
            .iter()
            .map(|(name, r)| {
                let base = r
                    .same_as
                    .as_ref()
                    .and_then(|s| c.routes.get(s))
                    .unwrap_or(r);
                let model = base
                    .targets
                    .iter()
                    .find(|t| t.upstream.is_none() && t.pool.is_none() && t.card.is_none())
                    .and_then(|t| t.model.clone());
                let mut v = RouteView {
                    name: name.clone(),
                    targets: base.targets.iter().map(target_text).collect(),
                    cold: cold_text(r.cold.as_ref().unwrap_or(&c.route_defaults.cold)).into(),
                    fallback: r.fallback.clone(),
                    access: r
                        .access
                        .clone()
                        .unwrap_or_else(|| c.route_defaults.access.clone()),
                    adapters: r
                        .adapters
                        .clone()
                        .unwrap_or_else(|| c.route_defaults.adapters.clone()),
                    hidden: r.hidden,
                    same_as: r.same_as.clone(),
                    serving_now: vec![],
                    allow_user_switch: r.allow_user_switch,
                    title: model
                        .as_ref()
                        .and_then(|m| c.models.get(m))
                        .map(|m| m.title.trim().to_string())
                        .filter(|t| !t.is_empty()),
                    model,
                    vision: crate::control::resolve::route_vision(&c, r),
                };
                // What serves it now: the data plane's view when the orchestrator runs (the
                // same as /v1/abhoth/models), else what the cards' instances run.
                v.serving_now = self
                    .actions
                    .as_ref()
                    .and_then(|a| a.serving(&v))
                    .unwrap_or_else(|| serving_from_instances(&v.targets, &instances));
                v
            })
            .collect()
    }

    fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.tx.subscribe()
    }

    fn reload_from_disk(&self) {
        self.reload();
    }

    fn chat_cards(&self) -> Vec<orca_core::router_mode::RouterCard> {
        let Some((c, _)) = self.config_of() else {
            return vec![];
        };
        let st = self.state();
        let mut out = Vec::new();
        for srv in &st.servers {
            for cv in &srv.cards {
                let Some(card) = c.cards.get(&cv.id) else {
                    continue;
                };
                out.push(chat_card(&c, srv, cv, card));
            }
        }
        out
    }

    async fn check_config(&self, text: &str) -> CheckResult {
        let current = self.main_text();
        let diff = line_diff(&current, text);
        match load::load_with(&self.main, text.to_string()) {
            Err(issues) => CheckResult {
                ok: false,
                problems: issues.iter().map(problem).collect(),
                diff,
                ..Default::default()
            },
            Ok(l) => {
                let issues = validate::validate_loaded(&l);
                let ok = !validate::has_errors(&issues);
                let mut consequences = Vec::new();
                if let Some((old, _)) = self.config_of() {
                    let changed_routes: Vec<&String> = l
                        .config
                        .routes
                        .iter()
                        .filter(|(k, v)| old.routes.get(*k) != Some(*v))
                        .map(|(k, _)| k)
                        .chain(
                            old.routes
                                .keys()
                                .filter(|k| !l.config.routes.contains_key(*k)),
                        )
                        .collect();
                    if !changed_routes.is_empty() {
                        consequences.push(format!(
                            "routes changed for new requests: {}",
                            changed_routes
                                .iter()
                                .map(|s| s.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                    }
                    for (sid, _) in &l.config.servers {
                        if let Ok(Some(a)) = self.store.active_layout(sid)
                            && old.layouts.get(&a.layout) != l.config.layouts.get(&a.layout)
                        {
                            consequences.push(format!(
                                "the active layout {} of {sid} changed: it shows as drift with a plan; nothing restarts",
                                a.layout
                            ));
                        }
                    }
                }
                CheckResult {
                    ok,
                    problems: issues.iter().map(problem).collect(),
                    diff,
                    consequences,
                    plan: None,
                    rev: Some(l.rev),
                }
            }
        }
    }

    async fn save_config(
        &self,
        text: &str,
        if_match: &str,
        reason: &str,
        who: &str,
    ) -> ApiResult<CheckResult> {
        let _g = self.save_lock.lock().await;
        // The file may have been edited by hand since the last load: compare with disk.
        let disk = self.main_text();
        let disk_rev = load::load_with(&self.main, disk.clone())
            .map(|l| l.rev)
            .unwrap_or_default();
        if if_match != disk_rev {
            return Err(ApiError {
                status: 412,
                message: "the file changed since you loaded it; reload and merge".into(),
                extra: Some(json!({"currentRev": disk_rev})),
            });
        }
        let check = self.check_config(text).await;
        if !check.ok {
            return Err(ApiError {
                status: 422,
                message: "the config has errors; nothing was saved".into(),
                extra: Some(json!({"problems": check.problems})),
            });
        }
        self.backup(&disk, &disk_rev)
            .map_err(|e| ApiError::new(500, format!("{e}; nothing was saved")))?;
        let tmp = self.main.with_extension("toml.tmp");
        std::fs::write(&tmp, text)
            .and_then(|_| std::fs::rename(&tmp, &self.main))
            .map_err(|e| ApiError::new(500, format!("could not write the config: {e}")))?;
        let new_rev = check.rev.clone().unwrap_or_default();
        let _ = self.store.audit(
            chrono::Utc::now().timestamp(),
            who,
            "config.save",
            &disk_rev,
            &new_rev,
            &check.diff,
            reason,
        );
        self.reload();
        Ok(check)
    }

    async fn plan(&self, server: &str, layout: &str) -> ApiResult<Plan> {
        match &self.actions {
            Some(a) => a.plan(server, layout).await,
            None => Err(not_built()),
        }
    }
    async fn switch(&self, server: &str, layout: &str, who: &str) -> ApiResult<Job> {
        match &self.actions {
            Some(a) => a.switch(server, layout, who).await,
            None => Err(not_built()),
        }
    }
    async fn cancel_job(&self, id: &str, who: &str) -> ApiResult<Job> {
        match &self.actions {
            Some(a) => a.cancel_job(id, who).await,
            None => Err(not_built()),
        }
    }
    async fn set_card(&self, card: &str, state: &str, reason: &str, who: &str) -> ApiResult<Job> {
        match &self.actions {
            Some(a) => a.set_card(card, state, reason, who).await,
            None => Err(not_built()),
        }
    }

    async fn card_residence(&self, card: &str) -> ApiResult<serde_json::Value> {
        match &self.actions {
            Some(a) => a.card_residence(card).await,
            None => Err(not_built()),
        }
    }

    async fn set_card_residence(
        &self,
        card: &str,
        to: &str,
        confirm: bool,
        reason: &str,
        who: &str,
    ) -> ApiResult<serde_json::Value> {
        match &self.actions {
            Some(a) => a.set_card_residence(card, to, confirm, reason, who).await,
            None => Err(not_built()),
        }
    }

    async fn vm_state(&self, server: &str) -> ApiResult<serde_json::Value> {
        match &self.actions {
            Some(a) => a.vm_state(server).await,
            None => Err(not_built()),
        }
    }

    async fn vm_action(
        &self,
        server: &str,
        action: &str,
        confirm: bool,
        who: &str,
    ) -> ApiResult<serde_json::Value> {
        match &self.actions {
            Some(a) => a.vm_action(server, action, confirm, who).await,
            None => Err(not_built()),
        }
    }
    async fn release_lease(&self, key: &str, who: &str) -> ApiResult<()> {
        match &self.actions {
            Some(a) => a.release_lease(key, who).await,
            None => Err(not_built()),
        }
    }

    fn record(
        &self,
        who: &str,
        action: &str,
        target: &str,
        old_rev: &str,
        new_rev: &str,
        diff: &str,
        reason: &str,
    ) {
        let reason = if target.is_empty() {
            reason.to_string()
        } else if reason.is_empty() {
            target.to_string()
        } else {
            format!("{target}: {reason}")
        };
        let _ = self.store.audit(
            chrono::Utc::now().timestamp(),
            who,
            action,
            old_rev,
            new_rev,
            diff,
            &reason,
        );
        self.publish(Event {
            kind: "audit",
            data: json!({"who": who, "action": action}),
        });
    }

    /// Edits one route in the file with `toml_edit` (comments and order kept), through the same
    /// check, backup and audit as a full save.
    async fn edit_route(&self, name: &str, edit: &RouteEdit, who: &str) -> ApiResult<RouteView> {
        let text = self.main_text();
        let mut doc: toml_edit::DocumentMut = text
            .parse()
            .map_err(|e| ApiError::new(500, format!("router.toml does not parse: {e}")))?;
        let routes = doc
            .get_mut("routes")
            .and_then(|r| r.as_table_like_mut())
            .ok_or_else(|| {
                ApiError::new(
                    404,
                    "no routes in the main file (included files are edited in the Config page)",
                )
            })?;
        let route = routes
            .get_mut(name)
            .and_then(|r| r.as_table_like_mut())
            .ok_or_else(|| ApiError::new(404, "no such route in the main file"))?;
        if let Some(c) = &edit.cold {
            if !["reject", "fallback", "on_demand"].contains(&c.as_str()) {
                return Err(ApiError::new(
                    422,
                    "cold must be reject, fallback or on_demand",
                ));
            }
            route.insert("cold", toml_edit::value(c.as_str()));
        }
        if let Some(f) = &edit.fallback {
            if f.is_empty() {
                route.remove("fallback");
            } else {
                let mut a = toml_edit::Array::new();
                for x in f {
                    a.push(x.as_str());
                }
                route.insert("fallback", toml_edit::value(a));
            }
        }
        if let Some(a) = &edit.access {
            route.insert("access", toml_edit::value(a.as_str()));
        }
        if let Some(h) = edit.hidden {
            if h {
                route.insert("hidden", toml_edit::value(true));
            } else {
                route.remove("hidden");
            }
        }
        if let Some(u) = edit.allow_user_switch {
            if u {
                route.insert("allow_user_switch", toml_edit::value(true));
            } else {
                route.remove("allow_user_switch");
            }
        }
        let new_text = doc.to_string();
        let rev = self.config().rev;
        let disk_rev = load::load_with(&self.main, text.clone())
            .map(|l| l.rev)
            .unwrap_or(rev);
        match self
            .save_config(&new_text, &disk_rev, &format!("route {name}"), who)
            .await
        {
            Ok(_) => self
                .routes()
                .into_iter()
                .find(|r| r.name == name)
                .ok_or_else(|| ApiError::new(500, "route vanished after save")),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../tests/fixtures/control/sample.toml");

    fn setup() -> (tempfile::TempDir, Arc<ConfigBackend>) {
        let d = tempfile::tempdir().unwrap();
        let main = d.path().join("router.toml");
        std::fs::write(&main, FIXTURE).unwrap();
        let store = Arc::new(Store::memory().unwrap());
        let b = ConfigBackend::new(&main, d.path(), store);
        (d, b)
    }

    /// Records what a reload hands the orchestrator (4.9).
    #[derive(Default)]
    struct Reloads(Mutex<Vec<Arc<ControlConfig>>>);

    #[async_trait::async_trait]
    impl Actions for Reloads {
        async fn plan(&self, _: &str, _: &str) -> ApiResult<Plan> {
            Err(not_built())
        }
        async fn switch(&self, _: &str, _: &str, _: &str) -> ApiResult<Job> {
            Err(not_built())
        }
        async fn cancel_job(&self, _: &str, _: &str) -> ApiResult<Job> {
            Err(not_built())
        }
        async fn set_card(&self, _: &str, _: &str, _: &str, _: &str) -> ApiResult<Job> {
            Err(not_built())
        }
        async fn release_lease(&self, _: &str, _: &str) -> ApiResult<()> {
            Err(not_built())
        }
        fn config_reloaded(&self, c: Arc<ControlConfig>) {
            self.0.lock().unwrap().push(c);
        }
    }

    #[tokio::test]
    async fn a_reload_hands_the_new_config_on_and_an_invalid_one_keeps_the_old() {
        let d = tempfile::tempdir().unwrap();
        let main = d.path().join("router.toml");
        std::fs::write(&main, FIXTURE).unwrap();
        let rec = Arc::new(Reloads::default());
        let b = ConfigBackend::with_actions(
            &main,
            d.path(),
            Arc::new(Store::memory().unwrap()),
            rec.clone(),
        );
        assert_eq!(rec.0.lock().unwrap().len(), 1, "the start-up load");
        let rev0 = b.config().rev;
        // A hand edit: a new layout. The orchestrator gets the new definitions.
        std::fs::write(
            &main,
            format!("{FIXTURE}\n[layouts.edited]\ntitle = \"Edited\"\ncards = {{ A = {{ engine = \"ninfer\", profile = \"4lane\", model = \"dense\" }} }}\n"),
        )
        .unwrap();
        b.reload();
        let rev1 = b.config().rev;
        assert_ne!(rev1, rev0);
        assert!(b.state().config_error.is_none());
        {
            let got = rec.0.lock().unwrap();
            assert_eq!(got.len(), 2);
            assert!(got[1].layouts.contains_key("edited"));
        }
        // An invalid file: the old config stays, with the error shown, and nothing is handed on.
        std::fs::write(&main, "this is = = not toml [").unwrap();
        b.reload();
        assert_eq!(b.config().rev, rev1, "the last good config is kept");
        let st = b.state();
        assert!(st.config_error.is_some(), "the error is shown");
        assert_eq!(st.rev, rev1);
        assert_eq!(rec.0.lock().unwrap().len(), 2);
        // A valid file again clears the error.
        std::fs::write(&main, FIXTURE).unwrap();
        b.reload();
        assert!(b.state().config_error.is_none());
        assert_eq!(rec.0.lock().unwrap().len(), 3);
    }

    #[test]
    fn diffs_are_minimal() {
        assert_eq!(line_diff("a\nb\nc\n", "a\nx\nc\n"), "-b\n+x\n");
        assert_eq!(line_diff("a\n", "a\nb\n"), "+b\n");
    }

    #[tokio::test]
    async fn a_held_card_shows_the_instance_that_spans_it() {
        let d = tempfile::tempdir().unwrap();
        let main = d.path().join("router.toml");
        let text = format!(
            "{FIXTURE}
[layouts.dense-tp]
title = \"Dense over both\"
             cards = {{ A = {{ engine = \"ninfer\", profile = \"4lane\", model = \"dense\", devices = [\"A\", \"B\"] }}, B = \"held\" }}
"
        );
        std::fs::write(&main, text).unwrap();
        let store = Arc::new(Store::memory().unwrap());
        let spec = crate::control::schema::CardSpec {
            engine: "ninfer".into(),
            profile: "4lane".into(),
            model: "dense".into(),
            devices: vec!["A".into(), "B".into()],
        };
        store
            .put_instance(&crate::control::lifecycle::Instance {
                server: "gpu".into(),
                card: "A".into(),
                engine: "ninfer".into(),
                spec: Some(spec),
                state: crate::control::lifecycle::InstanceState::Ready,
                ..Default::default()
            })
            .unwrap();
        store
            .put_instance(&crate::control::lifecycle::Instance::off("gpu", "B"))
            .unwrap();
        let b = ConfigBackend::new(&main, d.path(), store);
        let st = b.state();
        assert!(st.config_error.is_none(), "{:?}", st.config_error);
        let card = |id: &str| {
            st.servers[0]
                .cards
                .iter()
                .find(|c| c.id == id)
                .cloned()
                .unwrap()
        };
        let a = card("A").engine.unwrap();
        assert_eq!((a.model.as_str(), a.state.as_str()), ("dense", "ready"));
        let bv = card("B");
        let be = bv.engine.unwrap();
        assert_eq!(
            (be.model.as_str(), be.state.as_str()),
            ("dense", "held by A")
        );
        assert!(bv.admin_note.unwrap().contains("held by card A"));
        let l = st.layouts.iter().find(|l| l.id == "dense-tp").unwrap();
        assert_eq!(l.cards["A"], "ninfer / 4lane / dense (over A+B)");
        assert_eq!(l.cards["B"], "held");
    }

    fn ready(card: &str, model: &str, devices: &[&str]) -> Instance {
        Instance {
            server: "gpu".into(),
            card: card.into(),
            engine: "ninfer".into(),
            spec: Some(crate::control::schema::CardSpec {
                engine: "ninfer".into(),
                profile: "4lane".into(),
                model: model.into(),
                devices: devices.iter().map(|s| s.to_string()).collect(),
            }),
            state: InstanceState::Ready,
            ..Default::default()
        }
    }

    #[test]
    fn serving_follows_what_the_cards_run() {
        let t = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut b = ready("B", "small", &[]);
        b.unhealthy = true;
        let inst = vec![ready("A", "dense", &[]), b];
        assert_eq!(
            serving_from_instances(&t(&["pool:live"]), &inst),
            ["card A (ninfer)"],
            "an unhealthy card is not routable"
        );
        assert_eq!(
            serving_from_instances(&t(&["model:dense"]), &inst),
            ["card A (ninfer)"]
        );
        assert!(serving_from_instances(&t(&["model:small"]), &inst).is_empty());
        assert!(serving_from_instances(&t(&["pool:live (strata)"]), &inst).is_empty());
        // the fallback targets only when the first have nothing
        assert_eq!(
            serving_from_instances(&t(&["card:B", "card:A (fallback)"]), &inst),
            ["card A (ninfer)"]
        );
        assert!(serving_from_instances(&t(&["upstream:x/y"]), &inst).is_empty());
    }

    #[tokio::test]
    async fn routes_say_what_serves_them_and_their_titles() {
        let d = tempfile::tempdir().unwrap();
        let main = d.path().join("router.toml");
        std::fs::write(&main, FIXTURE).unwrap();
        let store = Arc::new(Store::memory().unwrap());
        store.put_instance(&ready("A", "dense", &[])).unwrap();
        store
            .put_instance(&crate::control::lifecycle::Instance::off("gpu", "B"))
            .unwrap();
        let b = ConfigBackend::new(&main, d.path(), store);
        let routes = b.routes();
        let r = |n: &str| routes.iter().find(|r| r.name == n).cloned().unwrap();
        // the bug in 0.16.88: every route said `serving_now: []`, so the view said cold
        assert_eq!(r("dense-27b").serving_now, ["card A (ninfer)"]);
        assert_eq!(r("dense-27b-a").serving_now, ["card A (ninfer)"]);
        assert!(r("small-model").serving_now.is_empty());
        assert_eq!(r("small-model").title.as_deref(), Some("Small model"));
        assert!(
            r("dense-27b").title.is_none(),
            "a pool names no catalog model"
        );
    }

    #[tokio::test]
    async fn the_chat_cards_say_what_runs_where() {
        let d = tempfile::tempdir().unwrap();
        let main = d.path().join("router.toml");
        std::fs::write(&main, FIXTURE).unwrap();
        let store = Arc::new(Store::memory().unwrap());
        store
            .put_instance(&ready("A", "dense", &["A", "B"]))
            .unwrap();
        store
            .put_instance(&crate::control::lifecycle::Instance::off("gpu", "B"))
            .unwrap();
        let b = ConfigBackend::new(&main, d.path(), store.clone());
        assert!(
            b.state().config_error.is_none(),
            "{:?}",
            b.state().config_error
        );
        let cards = b.chat_cards();
        let c = |id: &str| cards.iter().find(|c| c.id == id).cloned().unwrap();
        let a = c("A");
        assert_eq!(
            (a.state.as_str(), a.engine.as_deref(), a.model.as_deref()),
            ("serving", Some("ninfer"), Some("dense"))
        );
        assert_eq!((a.lanes, a.context), (Some(4), Some(131072)));
        assert_eq!(a.engine_title.as_deref(), Some("ninfer"));
        assert_eq!(a.device, "gpu");
        // B is held by A's instance (tensor parallel)
        let bc = c("B");
        assert_eq!(bc.state, "serving");
        assert_eq!(bc.held_by.as_deref(), Some("A"));
        assert_eq!(bc.model.as_deref(), Some("dense"));
        // C runs nothing the router knows of
        assert_eq!(c("C").state, "off");
        // a card an admin took offline says so, with the admin's note
        store
            .set_card_admin(&crate::control::store::CardAdminRow {
                card: "A".into(),
                state: crate::control::store::CardAdmin::Offline,
                by: "admin".into(),
                reason: "new fans".into(),
                since: 0,
            })
            .unwrap();
        let a = b.chat_cards().into_iter().find(|c| c.id == "A").unwrap();
        assert_eq!(a.state, "offline");
        assert!(a.note.unwrap().contains("new fans"));
    }

    #[test]
    fn always_on_services_show_on_their_cards() {
        let c: ControlConfig = toml::from_str(
            r#"
            version = 1
            [servers.dt]
            host = "127.0.0.1"
            [cards.X1]
            server = "dt"
            label = "Quadro M4000"
            vram_gib = 8.0
            managed = false
            engines = { llm = [], tts = ["cb"], image = ["cf"] }
            [cards.CPU]
            server = "dt"
            device = "cpu"
            cores = 24
            ram_gib = 64.0
            [engines.cb]
            title = "Chatterbox"
            driver = "package"
            lifecycle = "standing"
            port = { X1 = 11204 }
            [engines.cf]
            driver = "package"
            lifecycle = "standing"
            port = { X1 = 18188 }
            [engines.sa3]
            title = "Stable Audio 3"
            driver = "package"
            lifecycle = "standing"
            media_api = "sa3"
            port = { CPU = 18095 }
            "#,
        )
        .unwrap();
        let srv = ServerView {
            id: "dt".into(),
            title: "DeepThought".into(),
            ..Default::default()
        };
        let view = |id: &str| CardView {
            id: id.into(),
            server: "dt".into(),
            admin_state: "unmanaged".into(),
            ..Default::default()
        };
        let x1 = chat_card(&c, &srv, &view("X1"), &c.cards["X1"]);
        assert_eq!(x1.state, "service");
        assert_eq!(x1.services, ["Chatterbox", "cf"]);
        // what they do, from the card's engines table
        assert_eq!(x1.service_kinds, ["tts", "image"]);
        assert_eq!(x1.label.as_deref(), Some("Quadro M4000"));
        assert_eq!(x1.memory_gib, Some(8.0));
        assert!(!x1.online && x1.engine.is_none());
        // ... else from the engine's media API
        let cpu = chat_card(&c, &srv, &view("CPU"), &c.cards["CPU"]);
        assert_eq!((cpu.device.as_str(), cpu.memory_gib), ("cpu", Some(64.0)));
        assert_eq!(cpu.services, ["Stable Audio 3"]);
        assert_eq!(cpu.service_kinds, ["music"]);
        assert_eq!(cpu.server.as_deref(), Some("DeepThought"));
    }

    #[tokio::test]
    async fn the_sample_loads_into_state_and_routes() {
        let (_d, b) = setup();
        let st = b.state();
        assert!(st.config_error.is_none(), "{:?}", st.config_error);
        assert!(!st.servers.is_empty() && !st.servers[0].cards.is_empty());
        assert!(!st.layouts.is_empty());
        assert!(!b.routes().is_empty());
        assert_eq!(b.config().rev, st.rev);
    }

    #[tokio::test]
    async fn saves_check_back_up_write_and_audit() {
        let (d, b) = setup();
        let doc = b.config();
        let bad = format!(
            "{}\n[upstreams.zz]\nkind = \"openai\"\nbase_url = \"https://x\"\nkey = \"sk-abc123456789\"\n",
            doc.text
        );
        let chk = b.check_config(&bad).await;
        assert!(!chk.ok);
        assert!(
            chk.problems
                .iter()
                .any(|p| p.path.starts_with("upstreams.zz") && p.severity == "error"),
            "{:?}",
            chk.problems
        );
        assert_eq!(
            b.save_config(&bad, &doc.rev, "", "t")
                .await
                .unwrap_err()
                .status,
            422
        );
        assert_eq!(
            b.save_config(&doc.text, "nope", "", "t")
                .await
                .unwrap_err()
                .status,
            412
        );
        let edited = doc.text.replacen("version = 1", "version = 1\n# edited", 1);
        let r = b
            .save_config(&edited, &doc.rev, "why", "web:admin#1")
            .await
            .unwrap();
        assert!(r.diff.contains("+# edited"));
        assert!(
            std::fs::read_to_string(d.path().join("router.toml"))
                .unwrap()
                .contains("# edited")
        );
        assert_eq!(
            std::fs::read_dir(d.path().join("backups")).unwrap().count(),
            1
        );
        let a = b.audit(5, None);
        assert_eq!(
            (
                a[0].action.as_str(),
                a[0].who.as_str(),
                a[0].reason.as_deref()
            ),
            ("config.save", "web:admin#1", Some("why"))
        );
    }

    #[tokio::test]
    async fn route_edits_keep_comments_and_are_validated() {
        let (d, b) = setup();
        let r = b.routes();
        let name = r[0].name.clone();
        let before = std::fs::read_to_string(d.path().join("router.toml")).unwrap();
        let comments = before
            .lines()
            .filter(|l| l.trim_start().starts_with('#'))
            .count();
        let out = b
            .edit_route(
                &name,
                &RouteEdit {
                    access: Some("admins".into()),
                    ..Default::default()
                },
                "t",
            )
            .await
            .unwrap();
        assert_eq!(out.access, "admins");
        let after = std::fs::read_to_string(d.path().join("router.toml")).unwrap();
        assert_eq!(
            after
                .lines()
                .filter(|l| l.trim_start().starts_with('#'))
                .count(),
            comments
        );
        // on_demand on a pool route: the validator refuses, nothing written
        let pool = b
            .routes()
            .into_iter()
            .find(|r| r.targets.iter().any(|t| t.starts_with("pool:")));
        if let Some(p) = pool {
            let e = b
                .edit_route(
                    &p.name,
                    &RouteEdit {
                        cold: Some("on_demand".into()),
                        ..Default::default()
                    },
                    "t",
                )
                .await
                .unwrap_err();
            assert_eq!(e.status, 422);
        }
    }

    #[tokio::test]
    async fn orchestrator_calls_are_refused_until_plugged_in() {
        let (_d, b) = setup();
        assert_eq!(b.plan("x", "y").await.unwrap_err().status, 501);
    }
}
