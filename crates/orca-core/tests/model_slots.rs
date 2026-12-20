//! Per-model leases in router mode (LAYOUTS-V2.md 9.2): every agent leases a lane of its own
//! model from the router's slot registry, or one of its engine's sessions, and a model that
//! isn't loaded is refused at spawn rather than mid-task.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use orca_core::client::{
    ChatError, ChatMessage, ChatOptions, ChatResponse, StreamControl, StreamEvent,
};
use orca_core::config::OrcaConfig;
use orca_core::orchestration::model_slots::{LaneSource, ModelSlotProvider};
use orca_core::orchestration::types::{AgentStatus, AgentTypeRegistry};
use orca_core::orchestration::*;
use orca_core::router_available::{AvailableModel, AvailableModels};
use orca_core::router_mode::LoadEstimate;
use orca_core::slots::testing::FakeSlotRegistry;
use orca_core::slots::{AllocatorOptions, SlotRegistry};

// ── doubles ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct Call {
    model: Option<String>,
    headers: Vec<(String, String)>,
}

impl Call {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// The router: records each request's model and headers, and holds every reply until opened.
struct Router {
    calls: Mutex<Vec<Call>>,
    open: tokio::sync::watch::Sender<bool>,
}

impl Router {
    fn new(open: bool) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            open: tokio::sync::watch::channel(open).0,
        })
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn open(&self) {
        self.open.send_replace(true);
    }
}

#[async_trait::async_trait]
impl AgentChatClient for Router {
    async fn complete(
        &self,
        _actor: &str,
        _messages: &[ChatMessage],
        options: &ChatOptions,
    ) -> Result<ChatResponse, ChatError> {
        self.calls.lock().unwrap().push(Call {
            model: options.model.clone(),
            headers: orca_core::client::request_headers::current(),
        });
        let mut rx = self.open.subscribe();
        while !*rx.borrow_and_update() {
            if rx.changed().await.is_err() {
                break;
            }
        }
        Ok(ChatResponse {
            text: "Done.".into(),
            content_items: 1,
            text_parts: 1,
            ..ChatResponse::default()
        })
    }

    async fn stream(
        &self,
        actor: &str,
        messages: &[ChatMessage],
        options: &ChatOptions,
        on_event: &mut (dyn FnMut(StreamEvent) -> StreamControl + Send),
    ) -> Result<ChatResponse, ChatError> {
        let r = self.complete(actor, messages, options).await?;
        on_event(StreamEvent::Text(r.text.clone()));
        Ok(r)
    }
}

/// What the router reports: its `/v1/abhoth/available`, its registry's slots, and the registry.
struct Source {
    doc: AvailableModels,
    slots: Vec<String>,
    registry: Arc<FakeSlotRegistry>,
    may_load: bool,
}

#[async_trait::async_trait]
impl LaneSource for Source {
    async fn available(&self) -> Result<AvailableModels, String> {
        Ok(self.doc.clone())
    }

    async fn slot_names(&self) -> Result<Vec<String>, String> {
        Ok(self.slots.clone())
    }

    fn registry(&self) -> Option<Arc<dyn SlotRegistry>> {
        Some(self.registry.clone())
    }

    fn local_registry(&self, _model: &str, slots: Vec<String>) -> Arc<dyn SlotRegistry> {
        let names: Vec<&str> = slots.iter().map(String::as_str).collect();
        Arc::new(FakeSlotRegistry::new(&names))
    }

    fn router_url(&self) -> String {
        "http://router:8010/v1".into()
    }

    fn may_load(&self) -> bool {
        self.may_load
    }

    fn allocator_options(&self) -> AllocatorOptions {
        AllocatorOptions {
            owner: Some("tester@box".into()),
            host: Some("box".into()),
            pid: Some(7),
            ..AllocatorOptions::default()
        }
    }
}

fn model(id: &str, state: &str, cards: &[&str]) -> AvailableModel {
    AvailableModel {
        id: id.into(),
        kind: "llm".into(),
        state: state.into(),
        cards: cards.iter().map(|c| c.to_string()).collect(),
        ..AvailableModel::default()
    }
}

fn claude(id: &str, sessions: u32) -> AvailableModel {
    AvailableModel {
        engines: vec!["claude-cli".into()],
        max_sessions: Some(sessions),
        ..model(id, "loaded", &[])
    }
}

/// glimmer on A and B (one lane each), swift on C, claude-haiku, an on-demand model that would
/// replace glimmer on B, one that loads on the free card D, and one that is down.
fn doc(haiku_sessions: u32) -> AvailableModels {
    AvailableModels {
        layout: Some("glimmer-vx-ab".into()),
        aliases: [("big".to_string(), "glimmer".to_string())].into(),
        auto_chat: Some("glimmer".into()),
        models: vec![
            model("glimmer", "loaded", &["A", "B"]),
            model("swift", "loaded", &["C"]),
            claude("claude-haiku", haiku_sessions),
            AvailableModel {
                replaces: Some("glimmer".into()),
                load_estimate: Some(LoadEstimate {
                    seconds: 94,
                    ..LoadEstimate::default()
                }),
                ..model("qwen4", "on_demand", &["B"])
            },
            AvailableModel {
                load_estimate: Some(LoadEstimate {
                    seconds: 40,
                    ..LoadEstimate::default()
                }),
                ..model("inkling", "on_demand", &["D"])
            },
            AvailableModel {
                why_not: Some("its card is offline.".into()),
                ..model("dense", "down", &[])
            },
        ],
        ..AvailableModels::default()
    }
}

struct Rig {
    o: Arc<AgentOrchestrator>,
    router: Arc<Router>,
    registry: Arc<FakeSlotRegistry>,
}

fn rig(slots: &[&str], doc: AvailableModels, may_load: bool, open: bool) -> Rig {
    let router = Router::new(open);
    let registry = Arc::new(FakeSlotRegistry::new(slots));
    let source = Source {
        doc,
        slots: slots.iter().map(|s| s.to_string()).collect(),
        registry: registry.clone(),
        may_load,
    };
    let inner = DefaultClientProvider::new(router.clone());
    let provider = ModelSlotProvider::new(Arc::new(inner), Arc::new(source));
    let mut config = OrcaConfig::default();
    config.agent.max_agents = 10;
    config.agent.max_concurrent = 10;
    config.lm_studio.models = vec!["glimmer".into()];
    let o = AgentOrchestrator::new(
        Arc::new(provider),
        config,
        AgentTypeRegistry::new(),
        std::env::temp_dir(),
    );
    Rig {
        o,
        router,
        registry,
    }
}

fn spec(task: &str, model: Option<&str>) -> ParallelAgentSpec {
    ParallelAgentSpec {
        model: model.map(str::to_string),
        ..ParallelAgentSpec::new(task, "general")
    }
}

fn has(a: &AgentContext, text: &str) -> bool {
    a.transcript
        .snapshot()
        .iter()
        .any(|e| e.text.contains(text))
}

/// Wait until `f` holds (or fail after a few seconds).
async fn until(what: &str, f: impl Fn() -> bool) {
    for _ in 0..400 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

fn by_task(o: &AgentOrchestrator, task: &str) -> Arc<AgentContext> {
    o.get_all_agents()
        .into_iter()
        .find(|a| a.task == task)
        .unwrap_or_else(|| panic!("no agent for {task}"))
}

// ── tests ────────────────────────────────────────────────────────────────────

/// Three members on a model with one lane per card: the first two run on A and B, the third
/// waits for a lane and runs when one frees.
#[tokio::test]
async fn members_on_a_one_lane_per_card_model_take_a_and_b_and_the_third_waits() {
    let r = rig(&["A1", "B1"], doc(32), false, false);
    let specs = vec![
        spec("one", Some("big")),
        spec("two", Some("glimmer")),
        spec("three", Some("glimmer")),
    ];
    let o = r.o.clone();
    let run = tokio::spawn(async move { o.spawn_parallel(&specs, 0, &CancelToken::new()).await });

    until("two requests", || r.router.calls().len() == 2).await;
    until("the third to wait", || {
        r.o.get_all_agents().iter().any(|a| {
            a.status() == AgentStatus::Pending
                && a.current_activity().as_deref() == Some(WAITING_FOR_SLOT)
        })
    })
    .await;
    let held = r.registry.snapshot();
    assert_eq!(held.keys().cloned().collect::<Vec<_>>(), ["A1", "B1"]);
    let waiting =
        r.o.get_all_agents()
            .into_iter()
            .find(|a| a.status() == AgentStatus::Pending)
            .unwrap();
    assert!(has(&waiting, "every lane of glimmer is busy (cards A, B)"));
    // Each request names glimmer, carries its lease key and may not switch a card.
    let keys: Vec<String> = held.values().cloned().collect();
    for c in r.router.calls() {
        assert_eq!(c.model.as_deref(), Some("glimmer"));
        assert!(
            keys.iter()
                .any(|k| Some(k.as_str()) == c.header("x-abhoth-slot-key"))
        );
        assert_eq!(c.header("x-abhoth-no-switch"), Some("1"));
    }

    r.router.open();
    let results = run.await.unwrap().unwrap();
    assert!(results.iter().all(|a| a.status() == AgentStatus::Completed));
    assert_eq!(r.router.calls().len(), 3);
    // The alias resolved: "big" is glimmer; the first (heavy) task took card A.
    assert!(has(&results[0], "leased glimmer · card A (lane A1)"));
    assert!(has(&results[1], "leased glimmer · card B (lane B1)"));
    assert!(has(&results[2], "leased glimmer · card"));
    assert!(r.registry.snapshot().is_empty(), "every lane is given back");
}

/// Members on different models each lease their own: glimmer a lane on A or B, swift its
/// lane on C (never one of glimmer's), claude-haiku an engine session with no lane.
#[tokio::test]
async fn mixed_models_each_lease_their_own() {
    let r = rig(&["A1", "B1", "C1"], doc(32), false, false);
    let specs = vec![
        spec("g", Some("glimmer")),
        spec("s", Some("swift")),
        spec("h", Some("claude-haiku")),
    ];
    let o = r.o.clone();
    let run = tokio::spawn(async move { o.spawn_parallel(&specs, 0, &CancelToken::new()).await });
    until("three requests", || r.router.calls().len() == 3).await;

    let held = r.registry.snapshot();
    assert_eq!(held.len(), 2, "{held:?}");
    assert!(
        held.contains_key("C1"),
        "swift is on its own card: {held:?}"
    );
    let swift_key = held["C1"].clone();
    let calls = r.router.calls();
    let of = |m: &str| {
        calls
            .iter()
            .find(|c| c.model.as_deref() == Some(m))
            .unwrap()
    };
    assert_eq!(
        of("swift").header("x-abhoth-slot-key"),
        Some(swift_key.as_str())
    );
    assert!(of("glimmer").header("x-abhoth-slot-key").is_some());
    assert_eq!(of("claude-haiku").header("x-abhoth-slot-key"), None);
    assert_eq!(of("claude-haiku").header("x-abhoth-no-switch"), Some("1"));
    assert_eq!(by_task(&r.o, "s").state().slot.as_deref(), Some("C1"));
    assert!(has(
        &by_task(&r.o, "h"),
        "running on claude-haiku (claude-cli engine: up to 32 at once)"
    ));

    r.router.open();
    let results = run.await.unwrap().unwrap();
    assert!(results.iter().all(|a| a.status() == AgentStatus::Completed));
}

/// A Claude member queues at its engine's "sessions at once" and runs when one frees.
#[tokio::test]
async fn a_claude_member_queues_at_the_engines_cap() {
    let r = rig(&["A1", "B1"], doc(1), false, false);
    let specs = vec![
        spec("h1", Some("claude-haiku")),
        spec("h2", Some("claude-haiku")),
    ];
    let o = r.o.clone();
    let run = tokio::spawn(async move { o.spawn_parallel(&specs, 0, &CancelToken::new()).await });
    until("one request", || r.router.calls().len() == 1).await;
    until("the other to wait", || {
        r.o.get_all_agents()
            .iter()
            .any(|a| a.current_activity().as_deref() == Some(WAITING_FOR_SLOT))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        r.router.calls().len(),
        1,
        "the second waits for the session"
    );
    let waiting =
        r.o.get_all_agents()
            .into_iter()
            .find(|a| a.status() == AgentStatus::Pending)
            .unwrap();
    assert!(has(
        &waiting,
        "claude-cli engine runs 1 at once and all are busy"
    ));
    r.router.open();
    let results = run.await.unwrap().unwrap();
    assert!(results.iter().all(|a| a.status() == AgentStatus::Completed));
    assert_eq!(r.router.calls().len(), 2);
    assert!(
        r.registry.snapshot().is_empty(),
        "no lane for an engine model"
    );
}

/// Not loaded: down, or on demand only by switching a card away from a loaded model, fails the
/// agent before its first request, naming the model and what is loaded. A model the router
/// loads on a free card needs the switch permission (a router key); with one it runs and is
/// told it loads.
#[tokio::test]
async fn a_model_that_is_not_loaded_is_refused_at_spawn_or_said_to_load() {
    let r = rig(&["A1", "B1"], doc(32), false, true);
    let specs = vec![
        spec("switch", Some("qwen4")),
        spec("down", Some("dense")),
        spec("keyless", Some("inkling")),
    ];
    let results =
        r.o.spawn_parallel(&specs, 0, &CancelToken::new())
            .await
            .unwrap();
    assert!(results.iter().all(|a| a.status() == AgentStatus::Failed));
    assert!(r.router.calls().is_empty(), "nothing was sent");
    let err = |i: usize| results[i].error().unwrap_or_default();
    let loaded = "Loaded now: glimmer (cards A, B), swift (card C), claude-haiku.";
    assert!(err(0).contains("model qwen4 is not loaded"), "{}", err(0));
    assert!(
        err(0).contains("switch card B, stopping glimmer, about 94 s"),
        "{}",
        err(0)
    );
    assert!(
        err(0).contains("never switch a card on their own"),
        "{}",
        err(0)
    );
    assert!(err(0).contains(loaded), "{}", err(0));
    assert!(
        err(1).contains("model dense is not available now: its card is offline"),
        "{}",
        err(1)
    );
    assert!(err(1).contains(loaded), "{}", err(1));
    assert!(
        err(2).contains("needs a router API key with the switch permission"),
        "{}",
        err(2)
    );

    // With a key, a model loaded on a free card runs, and may switch that card.
    let r = rig(&["A1", "B1"], doc(32), true, true);
    let results =
        r.o.spawn_parallel(&[spec("loads", Some("inkling"))], 0, &CancelToken::new())
            .await
            .unwrap();
    assert_eq!(results[0].status(), AgentStatus::Completed);
    assert!(has(
        &results[0],
        "the router loads it on card D with this agent's first request, about 40 s"
    ));
    let calls = r.router.calls();
    assert_eq!(calls[0].model.as_deref(), Some("inkling"));
    assert_eq!(calls[0].header("x-abhoth-no-switch"), None);
}

/// Agents on the session's own model (no model of their own) lease its lanes the same way:
/// the heavy first task counts twice on its card, so the next goes to the other card even with
/// a second lane free there.
#[tokio::test]
async fn agents_on_the_session_model_lease_its_lanes_as_before() {
    let r = rig(&["A1", "A2", "B1", "B2"], doc(32), false, false);
    let specs = vec![spec("x", None), spec("y", None)];
    let o = r.o.clone();
    let run = tokio::spawn(async move { o.spawn_parallel(&specs, 0, &CancelToken::new()).await });
    until("two requests", || r.router.calls().len() == 2).await;
    let held: Vec<String> = r.registry.snapshot().keys().cloned().collect();
    assert_eq!(held, ["A1", "B1"]);
    assert!(by_task(&r.o, "x").heavy);
    assert_eq!(by_task(&r.o, "x").state().slot.as_deref(), Some("A1"));
    for c in r.router.calls() {
        assert_eq!(c.model.as_deref(), Some("glimmer"));
    }
    r.router.open();
    let results = run.await.unwrap().unwrap();
    assert!(results.iter().all(|a| a.status() == AgentStatus::Completed));
}
