//! Background agents (docs/design/BACKGROUND-AGENTS.md), the core parts: waking the idle Lead
//! (debounce and cap) and the Lead's inbox at its step boundaries. The tools end to end are in
//! orca-tools-agent's `background_agents.rs`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use orca_core::client::{
    ChatError, ChatMessage, ChatOptions, ChatResponse, Role, StreamControl, StreamEvent,
};
use orca_core::config::OrcaConfig;
use orca_core::orchestration::background::{
    self, INBOX_HEADER, LeadWaker, USER_MESSAGE_MARK, WAKE_PREFIX, WakerHooks,
};
use orca_core::orchestration::types::AgentTypeRegistry;
use orca_core::orchestration::{AgentChatClient, AgentOrchestrator, DefaultClientProvider};

// ── the waker ────────────────────────────────────────────────────────────────

struct Host {
    idle: AtomicBool,
    news: Mutex<Option<String>>,
    woken: Mutex<Vec<String>>,
    capped: AtomicUsize,
}

fn waker(max: u32) -> (Arc<LeadWaker>, Arc<Host>) {
    let host = Arc::new(Host {
        idle: AtomicBool::new(true),
        news: Mutex::new(Some("Agent B's question".into())),
        woken: Mutex::new(Vec::new()),
        capped: AtomicUsize::new(0),
    });
    let (a, b, c, d) = (host.clone(), host.clone(), host.clone(), host.clone());
    let w = LeadWaker::new(
        Duration::from_secs(3),
        max,
        None,
        WakerHooks {
            is_idle: Box::new(move || a.idle.load(Ordering::SeqCst)),
            news: Box::new(move || b.news.lock().unwrap().clone()),
            wake: Box::new(move |reason| c.woken.lock().unwrap().push(reason)),
            capped: Box::new(move |_| {
                d.capped.fetch_add(1, Ordering::SeqCst);
            }),
        },
    );
    (w, host)
}

fn woken(h: &Host) -> usize {
    h.woken.lock().unwrap().len()
}

#[tokio::test(start_paused = true)]
async fn arrivals_close_together_wake_the_lead_once_after_the_debounce() {
    let (w, host) = waker(6);
    w.poke();
    tokio::time::sleep(Duration::from_secs(1)).await;
    w.poke();
    w.poke();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(woken(&host), 0, "still inside the debounce");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(*host.woken.lock().unwrap(), ["Agent B's question"]);
    assert_eq!(w.wakes(), 1);
    // news already read (by the wake turn): no second wake
    *host.news.lock().unwrap() = None;
    w.poke();
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(woken(&host), 1);
}

#[tokio::test(start_paused = true)]
async fn the_lead_is_never_woken_mid_turn_and_the_turns_end_checks_again() {
    let (w, host) = waker(6);
    host.idle.store(false, Ordering::SeqCst);
    w.poke();
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(woken(&host), 0, "queued while a turn runs");
    host.idle.store(true, Ordering::SeqCst);
    w.turn_ended();
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(woken(&host), 1);
    // a turn that took the news leaves nothing to wake for
    *host.news.lock().unwrap() = None;
    w.turn_ended();
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(woken(&host), 1);
}

#[tokio::test(start_paused = true)]
async fn wake_turns_are_capped_until_the_user_writes_again() {
    let (w, host) = waker(2);
    for _ in 0..4 {
        w.poke();
        tokio::time::sleep(Duration::from_secs(4)).await;
    }
    assert_eq!(woken(&host), 2, "at most two wake turns");
    assert_eq!(host.capped.load(Ordering::SeqCst), 1, "told once");
    w.user_turn();
    w.poke();
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(woken(&host), 3, "the user's message starts the count again");
}

// ── the Lead's inbox in its turn ─────────────────────────────────────────────

struct Done;

#[async_trait::async_trait]
impl AgentChatClient for Done {
    async fn complete(
        &self,
        _: &str,
        _: &[ChatMessage],
        _: &ChatOptions,
    ) -> Result<ChatResponse, ChatError> {
        Ok(ChatResponse {
            text: "report text".into(),
            content_items: 1,
            text_parts: 1,
            ..ChatResponse::default()
        })
    }

    async fn stream(
        &self,
        a: &str,
        m: &[ChatMessage],
        o: &ChatOptions,
        on_event: &mut (dyn FnMut(StreamEvent) -> StreamControl + Send),
    ) -> Result<ChatResponse, ChatError> {
        let r = self.complete(a, m, o).await?;
        on_event(StreamEvent::Text(r.text.clone()));
        Ok(r)
    }
}

fn session_with(o: &Arc<AgentOrchestrator>) -> orca_core::agent::AgentSession {
    use orca_core::agent::{AgentSession, ToolRegistry};
    use orca_core::client::{ClientSettings, OpenAiClient, served_models::ServedModels};
    let client = OpenAiClient::new(
        ClientSettings::new("http://127.0.0.1:9/v1", "k", Some("m".into())),
        Arc::new(ServedModels::default()),
    );
    let mut session = AgentSession::new(
        OrcaConfig::default(),
        client,
        ToolRegistry::new(),
        orca_abstractions::ToolContext::new(std::env::temp_dir()),
    );
    session.orchestrator = Some(o.clone());
    session
}

async fn finished_agent(o: &Arc<AgentOrchestrator>, task: &str) {
    let c = o.start_background(task, "general", Some("Report"), None);
    tokio::time::timeout(Duration::from_secs(30), c.wait())
        .await
        .unwrap();
}

#[tokio::test]
async fn the_leads_inbox_goes_before_the_users_message_then_as_a_message_of_its_own() {
    let o = AgentOrchestrator::new(
        Arc::new(DefaultClientProvider::new(Arc::new(Done))),
        OrcaConfig::default(),
        AgentTypeRegistry::new(),
        std::env::temp_dir(),
    );
    let mut session = session_with(&o);
    // nothing waiting: nothing changes
    session.messages.push(ChatMessage::user("hello"));
    session.inject_agent_inbox(0);
    assert_eq!(
        session.messages.last().unwrap().content.as_deref(),
        Some("hello")
    );

    finished_agent(&o, "write the report").await;
    assert_eq!(o.lead_wake_reason().as_deref(), Some("Agent A finishing"));
    session.inject_agent_inbox(0);
    let first = session.messages.last().unwrap().content.clone().unwrap();
    assert!(first.starts_with(INBOX_HEADER), "{first}");
    assert!(
        first.contains("Agent A (Report) finished (completed):\nreport text"),
        "{first}"
    );
    assert!(
        first.ends_with(&format!("\n\n{USER_MESSAGE_MARK}\nhello")),
        "{first}"
    );
    assert_eq!(background::split_user_message(&first), Ok(Some("hello")));
    assert!(!o.has_lead_news(), "read once");

    // later in the turn (after a step's tool results): a message of its own
    finished_agent(&o, "second report").await;
    let before = session.messages.len();
    session.inject_agent_inbox(1);
    assert_eq!(session.messages.len(), before + 1);
    let own = session.messages.last().unwrap();
    assert_eq!(own.role, Role::User);
    assert_eq!(
        background::split_user_message(own.content.as_deref().unwrap()),
        Ok(None),
        "hidden in the chat's history"
    );

    // a wake turn: the inbox, then the wake message (no user message mark)
    finished_agent(&o, "third report").await;
    let reason = o.lead_wake_reason().unwrap();
    session
        .messages
        .push(ChatMessage::user(background::wake_message(&reason)));
    session.inject_agent_inbox(0);
    let wake = session.messages.last().unwrap().content.clone().unwrap();
    assert!(
        wake.contains(&format!("\n\n{WAKE_PREFIX}Agent C finishing.")),
        "{wake}"
    );
    assert!(!wake.contains(USER_MESSAGE_MARK), "{wake}");
    assert_eq!(
        background::split_user_message(&wake),
        Err("Lead (woken by Agent C finishing)".to_string())
    );
}

/// Stopping the Lead's turn leaves its background agents running.
#[tokio::test]
async fn background_agents_are_not_cancelled_with_the_leads_turn() {
    let o = AgentOrchestrator::new(
        Arc::new(DefaultClientProvider::new(Arc::new(Done))),
        OrcaConfig::default(),
        AgentTypeRegistry::new(),
        std::env::temp_dir(),
    );
    let c = o.start_background("job", "general", None, None);
    assert!(background::in_background_tree(&c));
    assert_eq!(o.cancel_lead_agents(), 0);
    tokio::time::timeout(Duration::from_secs(30), c.wait())
        .await
        .unwrap();
    assert_eq!(
        c.status(),
        orca_core::orchestration::types::AgentStatus::Completed
    );
}
