//! Per-model leases for agents in router mode (LAYOUTS-V2.md 9.2). Every agent leases for the
//! model it actually runs on (its type's, the spawn's, the Lead's or the default, aliases and
//! `auto` resolved by the router):
//!
//! - **A model on cards** leases a lane of that model: a slot of one of the cards serving it, in
//!   the router's slot registry ([`crate::slots::model_lanes`]). Same allocator, so the same
//!   fair placement across cards, sticky lanes, heavy task and "waiting for slot" as before;
//!   its requests carry the lease key and the router sends them to the leased card.
//! - **A model without lanes** (`claude-*`, `codex-*`, Cloud providers) queues for one of its
//!   engine's sessions at once (the router's `maxSessions`, else [`DEFAULT_SESSIONS_AT_ONCE`]
//!   per model), and shows "waiting for slot" while it does.
//! - **A model that isn't loaded** is checked at spawn: down, or on demand only by switching a
//!   card away from a loaded model, fails the agent before its first request with a message
//!   that names the model and what is loaded. Agents never switch a card on their own (4.4):
//!   their requests carry `x-abhoth-no-switch`. A model the router loads on a free card is
//!   allowed when the session has a router key, and the agent is told it loads and how long
//!   that takes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use async_trait::async_trait;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::client::{AgentChatClient, AgentClientProvider, AgentLease, ProviderRoute};
use super::context::AgentContext;
use super::slot_provider::AgentClientBackend;
use super::types::AgentTypeDefinition;
use crate::client::{
    ChatBackend, ChatError, ChatMessage, ChatOptions, ChatResponse, StreamControl, StreamEvent,
};
use crate::config::OrcaConfig;
use crate::router_available::{AvailableModel, AvailableModels};
use crate::router_mode::NO_SWITCH_HEADER;
use crate::slots::model_lanes::{self, SLOT_KEY_HEADER};
use crate::slots::{AllocatorOptions, SlotAllocator, SlotLease, SlotRegistry, SlotRequest};

/// Sessions at once per model when the router doesn't say (a Cloud provider, an older router).
pub const DEFAULT_SESSIONS_AT_ONCE: usize = 4;

/// Where an agent's model runs and how it queues.
#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    /// Lanes of the cards serving it: (card, lanes) in the router's order.
    Lanes(Vec<(String, i32)>),
    /// A shared limit: `key` (its engine, or the model) with `cap` at once; `what` names it.
    Sessions {
        key: String,
        cap: usize,
        what: String,
    },
}

/// What [`plan_for`] decided for one model.
#[derive(Debug, Clone, PartialEq)]
pub struct Placement {
    /// The model as the router names it.
    pub model: String,
    pub plan: Plan,
    /// A line for the agent's transcript (it loads on demand, and how long that takes).
    pub note: Option<String>,
    /// Its requests may not switch a card (it is loaded: keep it so).
    pub no_switch: bool,
}

/// What the router serves and where (the lane source of [`ModelSlotProvider`]).
#[async_trait]
pub trait LaneSource: Send + Sync {
    /// `/v1/abhoth/available` (cached briefly).
    async fn available(&self) -> Result<AvailableModels, String>;
    /// The slot names in the router's registry now (`/slots/list`).
    async fn slot_names(&self) -> Result<Vec<String>, String>;
    /// The router's registry, shared by every client; None = none to use.
    fn registry(&self) -> Option<Arc<dyn SlotRegistry>>;
    /// Where one model's leases go while the registry can't be reached.
    fn local_registry(&self, model: &str, slots: Vec<String>) -> Arc<dyn SlotRegistry>;
    /// The router's URL (what the lanes' requests go to).
    fn router_url(&self) -> String;
    /// This session may start an on-demand load (it sends a router API key).
    fn may_load(&self) -> bool;
    /// Who the leases are for (tests set the owner and pid).
    fn allocator_options(&self) -> AllocatorOptions {
        AllocatorOptions::default()
    }
}

/// The production [`LaneSource`]: the session's router.
pub struct RouterLaneSource {
    config: OrcaConfig,
    http: reqwest::Client,
    registry: Arc<dyn SlotRegistry>,
}

impl RouterLaneSource {
    pub fn new(config: &OrcaConfig) -> Self {
        let root = crate::router_mode::root_of(&config.lm_studio.base_url);
        Self {
            config: config.clone(),
            http: crate::router_mode::probe_client(),
            registry: Arc::new(crate::slots::HttpSlotRegistry::new(
                &format!("{root}{}", model_lanes::SLOTS_PATH),
                model_lanes::REGISTRY_TIMEOUT,
            )),
        }
    }
}

#[async_trait]
impl LaneSource for RouterLaneSource {
    async fn available(&self) -> Result<AvailableModels, String> {
        crate::router_available::for_config(&self.config).await
    }

    async fn slot_names(&self) -> Result<Vec<String>, String> {
        model_lanes::fetch_slot_names(&self.config.lm_studio.base_url, &self.http).await
    }

    fn registry(&self) -> Option<Arc<dyn SlotRegistry>> {
        Some(self.registry.clone())
    }

    fn local_registry(&self, model: &str, slots: Vec<String>) -> Arc<dyn SlotRegistry> {
        let name: String = model
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let file = std::env::temp_dir()
            .join(format!(
                "{}-lanes",
                crate::brand::PRODUCT_NAME.to_lowercase()
            ))
            .join(format!("{name}.json"));
        Arc::new(crate::slots::LocalSlotRegistry::new(file, slots))
    }

    fn router_url(&self) -> String {
        self.config.lm_studio.base_url.clone()
    }

    fn may_load(&self) -> bool {
        crate::router_mode::is_router_key(&self.config.lm_studio.resolve_api_key())
    }
}

fn find<'a>(doc: &'a AvailableModels, model: &str) -> Option<&'a AvailableModel> {
    doc.models.iter().find(|m| m.id.eq_ignore_ascii_case(model))
}

/// `model` with an alias (or `auto`) resolved by the router's document.
pub fn resolve(doc: &AvailableModels, model: &str) -> Result<String, String> {
    let model = model.trim();
    if model.eq_ignore_ascii_case("auto") {
        return doc.auto_chat.clone().ok_or_else(|| {
            format!(
                "model auto: no chat model is loaded now. {}",
                loaded_line(doc)
            )
        });
    }
    if find(doc, model).is_some() {
        return Ok(model.to_string());
    }
    Ok(doc
        .aliases
        .iter()
        .find(|(a, _)| a.eq_ignore_ascii_case(model))
        .map(|(_, t)| t.clone())
        .unwrap_or_else(|| model.to_string()))
}

/// "Loaded now: muse-glimmer-1.5-30b (cards A, B), claude-opus, claude-haiku."
pub fn loaded_line(doc: &AvailableModels) -> String {
    let loaded: Vec<String> = doc
        .models
        .iter()
        .filter(|m| m.state == "loaded" && m.kind == "llm")
        .map(|m| match m.cards.len() {
            0 => m.id.clone(),
            1 => format!("{} (card {})", m.id, m.cards[0]),
            _ => format!("{} (cards {})", m.id, m.cards.join(", ")),
        })
        .collect();
    if loaded.is_empty() {
        "No chat model is loaded now.".into()
    } else {
        format!("Loaded now: {}.", loaded.join(", "))
    }
}

fn eta(m: &AvailableModel) -> String {
    m.load_estimate
        .as_ref()
        .filter(|e| e.seconds > 0)
        .map(|e| format!(", about {} s", e.seconds))
        .unwrap_or_default()
}

/// Where `model` runs for an agent, from the router's document and registry (`slots`: None
/// when the registry could not be read). Err: it can't run now, and why.
pub fn plan_for(
    doc: &AvailableModels,
    model: &str,
    slots: Option<&[String]>,
    may_load: bool,
    default_cap: usize,
) -> Result<Placement, String> {
    let model = resolve(doc, model)?;
    let Some(m) = find(doc, &model) else {
        // Not listed (a name only the data plane knows): the router answers for it.
        return Ok(Placement {
            plan: Plan::Sessions {
                key: format!("model:{}", model.to_lowercase()),
                cap: default_cap,
                what: model.clone(),
            },
            model,
            note: None,
            no_switch: true,
        });
    };
    let card = m.cards.first().cloned().unwrap_or_else(|| "?".into());
    match m.state.as_str() {
        "loaded" => {}
        "on_demand" => {
            if let Some(replaces) = m.replaces.as_deref().filter(|r| !r.is_empty()) {
                return Err(format!(
                    "model {} is not loaded. Loading it would switch card {card}, stopping {replaces}{}. \
                     Agents never switch a card on their own: report the cost to the Lead, which can ask \
                     the user (or Ops) to change the layout, or run this agent on a loaded model. {}",
                    m.id,
                    eta(m),
                    loaded_line(doc)
                ));
            }
            if !may_load {
                return Err(format!(
                    "model {} is not loaded, and loading it on card {card} needs a router API key with \
                     the switch permission, which this session doesn't send. {}",
                    m.id,
                    loaded_line(doc)
                ));
            }
            return Ok(Placement {
                model: m.id.clone(),
                plan: Plan::Sessions {
                    key: format!("model:{}", m.id.to_lowercase()),
                    cap: default_cap,
                    what: m.id.clone(),
                },
                note: Some(format!(
                    "model {} is not loaded: the router loads it on card {card} with this agent's first \
                     request{}",
                    m.id,
                    eta(m)
                )),
                no_switch: false,
            });
        }
        _ => {
            return Err(format!(
                "model {} is not available now{}. {}",
                m.id,
                m.why_not
                    .as_deref()
                    .map(|w| format!(": {}", w.trim_end_matches('.')))
                    .unwrap_or_default(),
                loaded_line(doc)
            ));
        }
    }
    let lanes = slots
        .map(|s| model_lanes::model_lanes(&m.cards, s))
        .unwrap_or_default();
    let plan = if !lanes.is_empty() {
        Plan::Lanes(lanes)
    } else if let Some(n) = m.max_sessions.filter(|n| *n > 0) {
        let engine = m.engines.first().cloned().unwrap_or_else(|| m.id.clone());
        Plan::Sessions {
            key: format!("engine:{}", engine.to_lowercase()),
            cap: n as usize,
            what: format!("{engine} engine"),
        }
    } else {
        Plan::Sessions {
            key: format!("model:{}", m.id.to_lowercase()),
            cap: default_cap,
            what: m.id.clone(),
        }
    };
    Ok(Placement {
        model: m.id.clone(),
        plan,
        note: None,
        no_switch: true,
    })
}

/// An agent's client on its leased model: every request names the model and carries the lease
/// key (the router places it on the leased card) and, for a loaded model, `x-abhoth-no-switch`.
pub struct LaneClient {
    inner: Arc<dyn AgentChatClient>,
    model: String,
    lease: Option<Arc<SlotLease>>,
    no_switch: bool,
}

impl LaneClient {
    pub fn new(
        inner: Arc<dyn AgentChatClient>,
        model: &str,
        lease: Option<Arc<SlotLease>>,
        no_switch: bool,
    ) -> Self {
        Self {
            inner,
            model: model.to_string(),
            lease,
            no_switch,
        }
    }

    /// The headers its requests carry now.
    pub fn headers(&self) -> Vec<(String, String)> {
        let mut h = Vec::new();
        if let Some(l) = self.lease.as_ref().filter(|l| l.slot().is_some()) {
            h.push((SLOT_KEY_HEADER.to_string(), l.key().to_string()));
        }
        if self.no_switch {
            h.push((NO_SWITCH_HEADER.to_string(), "1".to_string()));
        }
        h
    }

    fn pin(&self, options: &ChatOptions) -> ChatOptions {
        let mut o = options.clone();
        o.model = Some(self.model.clone());
        o.model_from_client = false;
        o
    }
}

#[async_trait]
impl AgentChatClient for LaneClient {
    async fn complete(
        &self,
        actor: &str,
        messages: &[ChatMessage],
        options: &ChatOptions,
    ) -> Result<ChatResponse, ChatError> {
        crate::client::request_headers::with_headers(
            self.headers(),
            self.inner.complete(actor, messages, &self.pin(options)),
        )
        .await
    }

    async fn stream(
        &self,
        actor: &str,
        messages: &[ChatMessage],
        options: &ChatOptions,
        on_event: &mut (dyn FnMut(StreamEvent) -> StreamControl + Send),
    ) -> Result<ChatResponse, ChatError> {
        crate::client::request_headers::with_headers(
            self.headers(),
            self.inner
                .stream(actor, messages, &self.pin(options), on_event),
        )
        .await
    }
}

enum Hold {
    Lane(Arc<SlotAllocator>, Arc<SlotLease>),
    Session(#[allow(dead_code)] OwnedSemaphorePermit),
    Borrowed,
}

struct Held {
    hold: Hold,
    client: Arc<dyn AgentChatClient>,
}

struct ModelLanes {
    lanes: Vec<(String, i32)>,
    allocator: Arc<SlotAllocator>,
}

/// An [`AgentClientProvider`] that leases per model (router mode); everything else goes to
/// `inner` (the session's client, named providers).
pub struct ModelSlotProvider {
    inner: Arc<dyn AgentClientProvider>,
    source: Arc<dyn LaneSource>,
    default_cap: usize,
    lanes: Mutex<HashMap<String, ModelLanes>>,
    gates: Mutex<HashMap<String, (usize, Arc<Semaphore>)>>,
    held: Mutex<HashMap<String, Held>>,
}

impl ModelSlotProvider {
    pub fn new(inner: Arc<dyn AgentClientProvider>, source: Arc<dyn LaneSource>) -> Self {
        Self {
            inner,
            source,
            default_cap: DEFAULT_SESSIONS_AT_ONCE,
            lanes: Mutex::new(HashMap::new()),
            gates: Mutex::new(HashMap::new()),
            held: Mutex::new(HashMap::new()),
        }
    }

    /// The production provider over the session's router.
    pub fn for_router(inner: Arc<dyn AgentClientProvider>, config: &OrcaConfig) -> Self {
        Self::new(inner, Arc::new(RouterLaneSource::new(config)))
    }

    pub fn with_default_cap(mut self, cap: usize) -> Self {
        self.default_cap = cap.max(1);
        self
    }

    /// The allocator of `model`'s lanes, made again when its cards or lanes changed (a layout
    /// switch); running leases keep the one they came from.
    fn allocator(
        &self,
        model: &str,
        lanes: &[(String, i32)],
        slots: &[String],
    ) -> Arc<SlotAllocator> {
        let key = model.to_lowercase();
        let mut all = self.lanes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = all.get(&key)
            && m.lanes == lanes
        {
            return m.allocator.clone();
        }
        let names: Vec<String> = slots
            .iter()
            .filter(|s| {
                lanes
                    .iter()
                    .any(|(c, _)| s.to_uppercase().starts_with(c.as_str()))
            })
            .cloned()
            .collect();
        let config = model_lanes::lanes_config(model, lanes, &self.source.router_url(), None);
        let allocator = model_lanes::model_allocator(
            config,
            self.source.registry(),
            self.source.local_registry(model, names),
            self.source.allocator_options(),
        );
        all.insert(
            key,
            ModelLanes {
                lanes: lanes.to_vec(),
                allocator: allocator.clone(),
            },
        );
        allocator
    }

    fn gate(&self, key: &str, cap: usize) -> Arc<Semaphore> {
        let mut gates = self.gates.lock().unwrap_or_else(|e| e.into_inner());
        match gates.get(key) {
            Some((c, s)) if *c == cap => s.clone(),
            _ => {
                let s = Arc::new(Semaphore::new(cap.max(1)));
                gates.insert(key.to_string(), (cap, s.clone()));
                s
            }
        }
    }

    fn hold(&self, agent: &AgentContext, hold: Hold, client: Arc<dyn AgentChatClient>) {
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(agent.id.clone(), Held { hold, client });
    }

    /// The spawner's lane client when it holds a lane of `allocator` (a nested spawn of the
    /// same model borrows it instead of waiting on its own spawner).
    fn spawners_lane(
        &self,
        spawner: &AgentContext,
        allocator: &Arc<SlotAllocator>,
    ) -> Option<Arc<dyn AgentChatClient>> {
        let held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        let h = held.get(&spawner.id)?;
        match &h.hold {
            Hold::Lane(a, _) if Arc::ptr_eq(a, allocator) => Some(h.client.clone()),
            _ => None,
        }
    }

    async fn lease_lane(
        &self,
        agent: &Arc<AgentContext>,
        placement: &Placement,
        lanes: &[(String, i32)],
        slots: &[String],
        spawner: Option<&Arc<AgentContext>>,
        waiting: &(dyn Fn() + Send + Sync),
    ) -> AgentLease {
        let model = &placement.model;
        let allocator = self.allocator(model, lanes, slots);
        // Sticky: a follow-up asks for its last lane when that card still serves the model.
        let last = agent.state().last_slot.clone().filter(|s| {
            lanes
                .iter()
                .any(|(c, _)| s.to_uppercase().starts_with(c.as_str()))
        });
        let request = SlotRequest::agent(
            &agent.id,
            &format!(
                "{} {}: {} ({model})",
                crate::brand::PRODUCT_NAME,
                agent.tag(),
                agent.label()
            ),
        )
        .with_prefer_slot(last.as_deref())
        .with_heavy(agent.heavy);
        let mut lease = allocator.try_acquire(&request).await;
        if lease.is_none()
            && let Some(spawner) = spawner
            && let Some(borrowed) = self.spawners_lane(spawner, &allocator)
        {
            // The spawner is blocked on this call, so its lane is idle; waiting could deadlock.
            let slot = spawner
                .state()
                .slot
                .clone()
                .map(|s| format!("{}*", s.trim_end_matches('*')));
            self.hold(agent, Hold::Borrowed, borrowed.clone());
            return AgentLease {
                client: borrowed,
                note: Some(format!(
                    "no free lane of {model}; sharing {}'s lane {}",
                    spawner.tag(),
                    slot.clone().unwrap_or_default()
                )),
                slot,
            };
        }
        if lease.is_none() {
            let cards: Vec<&str> = lanes.iter().map(|(c, _)| c.as_str()).collect();
            agent.transcript.add(
                super::transcript::AgentTranscriptKind::Status,
                &format!(
                    "every lane of {model} is busy (card{} {}); waiting for one",
                    if cards.len() == 1 { "" } else { "s" },
                    cards.join(", ")
                ),
                false,
            );
            waiting();
            lease = Some(allocator.acquire(&request, None).await);
        }
        let lease = lease.expect("acquire always ends with a lease");
        let weak: Weak<AgentContext> = Arc::downgrade(agent);
        let key = Arc::as_ptr(&lease) as usize;
        lease.on_changed(move |l| {
            let Some(ctx) = weak.upgrade() else { return };
            let mut s = ctx.state();
            if s.lease_key != Some(key) {
                return;
            }
            s.slot = l.slot();
            if let Some(slot) = l.slot() {
                s.last_slot = Some(slot);
            }
        });
        agent.state().lease_key = Some(key);
        let slot = lease.slot();
        let client: Arc<dyn AgentChatClient> = Arc::new(LaneClient::new(
            self.inner.default_client(),
            model,
            Some(lease.clone()),
            placement.no_switch,
        ));
        self.hold(agent, Hold::Lane(allocator, lease.clone()), client.clone());
        let note = match (&slot, lease.copy()) {
            (Some(s), Some(card)) => format!("leased {model} · card {card} (lane {s})"),
            _ => format!("no lane of {model} could be leased; the router places its requests"),
        };
        AgentLease {
            client,
            slot,
            note: Some(note),
        }
    }

    async fn lease_session(
        &self,
        agent: &Arc<AgentContext>,
        placement: &Placement,
        key: &str,
        cap: usize,
        what: &str,
        waiting: &(dyn Fn() + Send + Sync),
    ) -> AgentLease {
        let model = &placement.model;
        let gate = self.gate(key, cap);
        let permit = match gate.clone().try_acquire_owned() {
            Ok(p) => p,
            Err(_) => {
                agent.transcript.add(
                    super::transcript::AgentTranscriptKind::Status,
                    &format!("{what} runs {cap} at once and all are busy; waiting for one"),
                    false,
                );
                waiting();
                gate.acquire_owned()
                    .await
                    .expect("the gate is never closed")
            }
        };
        let client: Arc<dyn AgentChatClient> = Arc::new(LaneClient::new(
            self.inner.default_client(),
            model,
            None,
            placement.no_switch,
        ));
        self.hold(agent, Hold::Session(permit), client.clone());
        let mut note = format!("running on {model} ({what}: up to {cap} at once)");
        if let Some(n) = &placement.note {
            note = format!("{n}; {note}");
        }
        AgentLease {
            client,
            slot: None,
            note: Some(note),
        }
    }
}

#[async_trait]
impl AgentClientProvider for ModelSlotProvider {
    fn default_client(&self) -> Arc<dyn AgentChatClient> {
        self.inner.default_client()
    }

    fn client_for_model(&self, model_ref: &str) -> Option<Arc<dyn AgentChatClient>> {
        self.inner.client_for_model(model_ref)
    }

    fn provider_route(&self, name: &str) -> Option<ProviderRoute> {
        self.inner.provider_route(name)
    }

    fn uses_slots(&self) -> bool {
        true
    }

    fn leases_per_model(&self) -> bool {
        true
    }

    async fn acquire_model(
        &self,
        agent: &Arc<AgentContext>,
        model: &str,
        spawner: Option<&Arc<AgentContext>>,
        waiting: &(dyn Fn() + Send + Sync),
    ) -> Result<Option<AgentLease>, String> {
        let doc = match self.source.available().await {
            Ok(d) => d,
            Err(e) => {
                // Can't tell what is loaded: run as before (the router decides per request).
                tracing::warn!("Agent {}: no lane for {model}: {e}", agent.id);
                return Ok(None);
            }
        };
        let slots = match self.source.slot_names().await {
            Ok(s) => Some(s),
            Err(e) => {
                tracing::debug!("The router's slot registry could not be read: {e}");
                None
            }
        };
        let placement = plan_for(
            &doc,
            model,
            slots.as_deref(),
            self.source.may_load(),
            self.default_cap,
        )?;
        let lease = match &placement.plan {
            Plan::Lanes(lanes) => {
                self.lease_lane(
                    agent,
                    &placement,
                    lanes,
                    slots.as_deref().unwrap_or_default(),
                    spawner,
                    waiting,
                )
                .await
            }
            Plan::Sessions { key, cap, what } => {
                self.lease_session(agent, &placement, key, *cap, what, waiting)
                    .await
            }
        };
        Ok(Some(lease))
    }

    fn ambient_backend(
        &self,
        client: Option<&Arc<dyn AgentChatClient>>,
    ) -> Option<Arc<dyn ChatBackend>> {
        match client {
            Some(c) => Some(Arc::new(AgentClientBackend(c.clone()))),
            None => self.inner.ambient_backend(None),
        }
    }

    async fn release(&self, agent: &AgentContext) {
        agent.state().lease_key = None;
        let held = self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&agent.id);
        if let Some(Held {
            hold: Hold::Lane(allocator, lease),
            ..
        }) = held
        {
            allocator.release(&lease).await;
        }
        // A session permit goes back when it is dropped here.
    }

    fn note_type(&self, agent: &AgentContext, type_def: &AgentTypeDefinition) {
        self.inner.note_type(agent, type_def);
    }

    fn usage_ledger(&self) -> Option<Arc<crate::client::usage::ProviderUsageLedger>> {
        self.inner.usage_ledger()
    }
}
