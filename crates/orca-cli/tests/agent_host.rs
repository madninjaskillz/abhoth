//! Port of `LiveAgentTranscriptTests` (the message and transcript parts) and `BuildAgents`: the
//! web UI's agent tabs over the real orchestrator.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use orca_cli::agent_host::{ReplAgentHost, WebAgentHost};
use orca_cli::commands::AgentHost as ReplHost;
use orca_core::client::{
    ChatError, ChatMessage, ChatOptions, ChatResponse, StreamControl, StreamEvent,
};
use orca_core::config::OrcaConfig;
use orca_core::live::LiveEventBus;
use orca_core::orchestration::types::AgentTypeRegistry;
use orca_core::orchestration::{
    AgentChatClient, AgentManager, AgentOrchestrator, DefaultClientProvider,
};
use orca_webui::live::AgentHost;

type Respond = Box<dyn Fn(usize) -> String + Send + Sync>;

/// Replies come from `respond` (by request number, from 1); request `hold` waits for the gate.
struct ScriptedClient {
    calls: AtomicUsize,
    respond: Respond,
    hold: Option<(usize, tokio::sync::watch::Receiver<bool>)>,
}

impl ScriptedClient {
    async fn reply(&self) -> ChatResponse {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some((at, gate)) = &self.hold
            && *at == n
        {
            let mut g = gate.clone();
            let _ = g.wait_for(|v| *v).await;
        }
        ChatResponse {
            text: (self.respond)(n),
            content_items: 1,
            text_parts: 1,
            ..ChatResponse::default()
        }
    }
}

#[async_trait::async_trait]
impl AgentChatClient for ScriptedClient {
    async fn complete(
        &self,
        _: &str,
        _: &[ChatMessage],
        _: &ChatOptions,
    ) -> Result<ChatResponse, ChatError> {
        Ok(self.reply().await)
    }

    async fn stream(
        &self,
        _: &str,
        _: &[ChatMessage],
        _: &ChatOptions,
        on_event: &mut (dyn FnMut(StreamEvent) -> StreamControl + Send),
    ) -> Result<ChatResponse, ChatError> {
        let r = self.reply().await;
        on_event(StreamEvent::Text(r.text.clone()));
        Ok(r)
    }
}

fn create(
    client: ScriptedClient,
    lead_mode: &str,
) -> (Arc<AgentOrchestrator>, Arc<WebAgentHost>, Arc<LiveEventBus>) {
    let mut config = OrcaConfig::default();
    config.lm_studio.models = vec!["m".into()];
    config.lm_studio.native_tool_calling = true;
    config.agent.lead_mode = lead_mode.into();
    let o = AgentOrchestrator::new(
        Arc::new(DefaultClientProvider::new(Arc::new(client))),
        config.clone(),
        AgentTypeRegistry::new(),
        std::env::temp_dir(),
    );
    o.set_use_streaming(true);
    let bus = Arc::new(LiveEventBus::new());
    let host = Arc::new(WebAgentHost::new(o.clone(), config, Arc::new(|| false)));
    host.attach(bus.clone(), None);
    (o, host, bus)
}

fn scripted(respond: impl Fn(usize) -> String + Send + Sync + 'static) -> ScriptedClient {
    ScriptedClient {
        calls: AtomicUsize::new(0),
        respond: Box::new(respond),
        hold: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn continued_agent_runs_again_takes_queued_messages_and_refuses_bad_requests() {
    let (gate_tx, gate_rx) = tokio::sync::watch::channel(false);
    let mut client = scripted(|_| "working on it".into());
    client.hold = Some((2, gate_rx));
    let (o, host, _bus) = create(client, "auto");
    // The first reply ends the run: continue it from its tab, and fetch while it runs.
    let agent = o.spawn_agent("t", "general").await;
    let sent = host.send_message(&agent.id, "and then?").await;
    assert!(sent.ok);
    assert_eq!(sent.outcome, "resumed");
    let mut running = None;
    for _ in 0..200 {
        let t = host.transcript(&agent.id).await.unwrap();
        if t.entries.iter().any(|e| e.kind == "message") {
            running = Some(t);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let running = running.expect("the message shows in the transcript");
    assert!(running.can_cancel);
    assert!(running.can_message);
    assert!(running.entries.iter().any(|e| e.kind == "message"
        && e.from.as_deref() == Some("user")
        && e.text == "and then?"));

    // A message while it runs is queued for its next turn.
    let queued = host.send_message(&agent.id, "also this").await;
    assert_eq!(queued.outcome, "queued");
    gate_tx.send_replace(true);
    agent.wait().await;
    assert!(host.transcript("nope").await.is_none());
    assert_eq!(host.send_message("nope", "x").await.outcome, "notFound");
    assert_eq!(host.send_message(&agent.id, "  ").await.outcome, "empty");
    assert!(!host.cancel(&agent.id).await); // finished
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn continued_agents_reply_shows_in_the_main_chat_and_goes_to_the_lead_once() {
    let (o, host, bus) = create(
        scripted(|n| {
            if n == 1 {
                "first report".into()
            } else {
                "the follow-up answer".into()
            }
        }),
        "auto",
    );
    let notices: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let n2 = notices.clone();
    let _sub = bus.subscribe(move |ev| {
        if ev.kind == orca_core::live::types::NOTICE {
            n2.lock()
                .unwrap()
                .push(ev.data["text"].as_str().unwrap_or("").to_string());
        }
    });
    let agent = o.spawn_agent("t", "general").await;

    assert_eq!(
        host.send_message(&agent.id, "one more thing").await.outcome,
        "resumed"
    );
    for _ in 0..200 {
        if !agent.is_active() && !notices.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let tag = agent.tag();
    assert!(
        notices
            .lock()
            .unwrap()
            .iter()
            .any(|n| n.contains(&format!("You messaged {tag}"))
                && n.contains("the follow-up answer"))
    );
    let note = o.drain_user_agent_notes().unwrap();
    assert!(note.contains("one more thing"));
    assert!(note.contains("the follow-up answer"));
}

#[tokio::test]
async fn hands_on_agent_cannot_be_continued_from_its_tab() {
    let (o, host, _bus) = create(scripted(|_| "done".into()), "hands-on");
    let agent = o.spawn_agent("t", "general").await;

    let t = host.transcript(&agent.id).await.unwrap();
    assert!(!t.can_message);
    let r = host.send_message(&agent.id, "more").await;
    assert!(!r.ok);
    assert_eq!(r.outcome, "notAccepting");
}

#[tokio::test]
async fn agent_bars_list_the_lead_then_the_agents() {
    let (o, host, _bus) = create(scripted(|_| "done".into()), "hands-on");
    let agent = o.spawn_agent("t", "general").await;
    let bars = host.agents();
    assert_eq!(bars.len(), 2);
    assert!(bars[0].is_lead);
    assert_eq!(bars[0].letter, "L");
    assert_eq!(bars[0].kind, "main");
    assert_eq!(bars[0].status, "idle");
    assert_eq!(bars[1].id, agent.id);
    assert_eq!(bars[1].letter, "A");
    assert_eq!(bars[1].status, "completed");
    assert_eq!(bars[1].progress, Some(1.0));
    assert_eq!(bars[1].model.as_deref(), Some("m"));
}

#[tokio::test]
async fn repl_host_runs_review_agents_through_the_orchestrator() {
    let (o, _host, _bus) = create(scripted(|_| "Looks fine.".into()), "hands-on");
    let host = ReplAgentHost::new(AgentManager::new(o));
    let outcome = host.spawn_agent("review it", "review").await.unwrap();
    assert!(outcome.completed);
    assert_eq!(outcome.status, "Completed");
    assert_eq!(outcome.result.as_deref(), Some("Looks fine."));
    assert!(host.manager().is_some());
}

#[tokio::test]
async fn wired_sub_agents_get_the_advertised_tools_and_the_session_compactor() {
    let work = tempfile::tempdir().unwrap();
    let mut config = OrcaConfig::default();
    config.lm_studio.base_url = "http://127.0.0.1:9".into();
    config.lm_studio.models = vec!["m".into()];
    let (registry, services) = orca_cli::build_registry_in(&config, work.path());
    let client = orca_core::client::client_from_config(
        &config,
        Arc::new(orca_core::client::ServedModels::new()),
    )
    .unwrap();
    let mut session = orca_core::agent::AgentSession::new(
        config,
        client,
        registry,
        orca_abstractions::ToolContext::new(work.path()),
    );
    orca_cli::wire_agents(&mut session, &services.agent_tools, None, true, None).unwrap();

    let o = session.orchestrator.clone().unwrap();
    let names: Vec<String> = o.tools().into_iter().map(|t| t.name).collect();
    let advertised: Vec<String> = session
        .registry
        .definitions()
        .into_iter()
        .map(|d| d.name)
        .filter(|n| n != "lead_mode")
        .collect();
    // ToolExposure.FilterAdvertised: the Lead's advertised list, in its order, then the two
    // tools the orchestrator offers background agents only.
    assert_eq!(names[..advertised.len()], advertised[..]);
    assert_eq!(names[advertised.len()..], ["tell_lead", "ask_lead"]);
    assert!(session.registry.names().len() > names.len());
    // The built-in types' `think` resolves to the registered tool.
    assert!(names.iter().any(|n| n == "think"));
    assert!(o.has_compactor());
}

/// A web project session made before the router answered: no model, so its client has none.
/// The Lead makes a new client once the model is known (native.rs); the agents wired with the
/// old one must follow it.
fn modelless_router_session(
    work: &std::path::Path,
    base_url: String,
) -> (orca_core::agent::AgentSession, orca_cli::ToolServices) {
    let mut config = OrcaConfig::default();
    config.lm_studio.base_url = base_url;
    config.lm_studio.connection = Some("router".into());
    config.lm_studio.models = Vec::new();
    let (registry, services) = orca_cli::build_registry_in(&config, work);
    let client = orca_core::client::client_from_config_or_unset(
        &config,
        Arc::new(orca_core::client::ServedModels::new()),
    );
    let session = orca_core::agent::AgentSession::new(
        config,
        client,
        registry,
        orca_abstractions::ToolContext::new(work),
    );
    (session, services)
}

#[tokio::test]
async fn agents_spawned_after_the_session_makes_a_new_client_use_it() {
    let server = orca_testkit::FakeOpenAi::start(vec![orca_testkit::Reply::text("done")]).await;
    let work = tempfile::tempdir().unwrap();
    let (mut session, services) = modelless_router_session(work.path(), server.base_url());
    orca_cli::wire_agents(&mut session, &services.agent_tools, None, true, None).unwrap();

    // The Lead's first turn: the router's model is resolved and the client made again.
    session.config.lm_studio.models = vec!["routed-model".into()];
    session.config.context.context_window_size = 61_440;
    session.client = orca_core::client::client_from_config(
        &session.config,
        Arc::new(orca_core::client::ServedModels::new()),
    )
    .unwrap();
    session.sync_agents();

    let o = session.orchestrator.clone().unwrap();
    assert_eq!(o.config().lm_studio.primary_model(), Some("routed-model"));
    assert_eq!(o.config().context.context_window_size, 61_440);
    let agent = o.spawn_agent("say done", "general").await;
    assert_eq!(agent.error(), None);
    let requests = server.requests();
    assert!(!requests.is_empty());
    assert!(
        requests.iter().all(|r| r.body["model"] == "routed-model"),
        "{:?}",
        requests
            .iter()
            .map(|r| r.body["model"].clone())
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn an_agent_with_no_model_on_a_router_gets_the_routers_pick() {
    // Never synced (the Lead has not had a turn): the model-less client asks for "auto"
    // instead of failing with "no model configured".
    let server = orca_testkit::FakeOpenAi::start(vec![orca_testkit::Reply::text("done")]).await;
    let work = tempfile::tempdir().unwrap();
    let (mut session, services) = modelless_router_session(work.path(), server.base_url());
    orca_cli::wire_agents(&mut session, &services.agent_tools, None, true, None).unwrap();

    let o = session.orchestrator.clone().unwrap();
    let agent = o.spawn_agent("say done", "general").await;
    assert_eq!(agent.error(), None);
    let requests = server.requests();
    assert!(!requests.is_empty());
    assert!(requests.iter().all(|r| r.body["model"] == "auto"));
}

/// A profile or mode change (entering Team mode) makes the session again with a new
/// orchestrator for its agent tools: the tabs follow it, so agents the new Lead spawns get a
/// tab and a bar, with letters that carry on from the earlier ones.
#[tokio::test]
async fn tabs_follow_the_orchestrator_of_a_session_made_again() {
    let (o1, host, bus) = create(scripted(|_| "done".into()), "hands-on");
    let first = o1.spawn_agent("before", "general").await;

    let mut config = OrcaConfig::default();
    config.lm_studio.models = vec!["m2".into()];
    config.lm_studio.native_tool_calling = true;
    config.agent.lead_mode = "hands-on".into();
    let o2 = AgentOrchestrator::new(
        Arc::new(DefaultClientProvider::new(Arc::new(scripted(|_| {
            "done".into()
        })))),
        config.clone(),
        AgentTypeRegistry::new(),
        std::env::temp_dir(),
    );
    o2.set_use_streaming(true);
    let published: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let p2 = published.clone();
    let _sub = bus.subscribe(move |ev| {
        if ev.kind == orca_core::live::types::AGENTS {
            p2.lock().unwrap().push(ev.data.clone());
        }
    });
    host.adopt(AgentManager::new(o2.clone()), config);
    assert!(Arc::ptr_eq(&host.orchestrator(), &o2));

    let second = o2.spawn_agent("after", "general").await;
    assert_eq!(second.number, first.number + 1);
    assert_ne!(second.letter(), first.letter());

    // The bars list both agents, and the new one's events reached the browser.
    let bars = host.agents();
    let ids: Vec<_> = bars.iter().map(|b| b.id.clone()).collect();
    assert!(
        ids.contains(&first.id) && ids.contains(&second.id),
        "{ids:?}"
    );
    assert_eq!(bars.iter().filter(|b| b.is_lead).count(), 1);
    assert_eq!(bars[0].model.as_deref(), Some("m2"));
    let seen = published.lock().unwrap().iter().any(|d| {
        d["agents"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x["id"] == second.id.as_str()))
    });
    assert!(seen, "an agents event lists the new session's agent");

    // Both tabs open, whichever orchestrator ran the agent.
    assert_eq!(
        host.transcript(&second.id).await.unwrap().agent_id,
        second.id
    );
    assert_eq!(host.transcript(&first.id).await.unwrap().agent_id, first.id);
    assert_eq!(
        host.send_message(&second.id, "more").await.outcome,
        "notAccepting"
    );

    // Adopting the same orchestrator again changes nothing.
    host.adopt(AgentManager::new(o2.clone()), OrcaConfig::default());
    assert_eq!(host.agents().len(), 3);
}

// ── background agents (BACKGROUND-AGENTS.md): direct chat from the agent's tab ──

/// Asks its Lead at its first step, runs a slow tool at its second, then reports what it got.
struct Asker;

#[async_trait::async_trait]
impl AgentChatClient for Asker {
    async fn complete(
        &self,
        _: &str,
        messages: &[ChatMessage],
        _: &ChatOptions,
    ) -> Result<ChatResponse, ChatError> {
        use orca_core::client::{Role, ToolCall};
        let step = messages
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .count();
        let call = |name: &str, args: serde_json::Value| ChatResponse {
            tool_calls: vec![ToolCall {
                id: format!("c{step}"),
                name: name.into(),
                arguments: args.to_string(),
            }],
            content_items: 1,
            ..ChatResponse::default()
        };
        Ok(match step {
            0 => call("ask_lead", serde_json::json!({"question": "Pick one?"})),
            1 => call("wait_tool", serde_json::json!({})),
            _ => {
                let all: Vec<String> = messages.iter().filter_map(|m| m.content.clone()).collect();
                ChatResponse {
                    text: format!("report: {}", all.join(" | ")),
                    content_items: 1,
                    text_parts: 1,
                    ..ChatResponse::default()
                }
            }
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
        on_event(StreamEvent::UpdateEnd {
            tool_call_delta: !r.tool_calls.is_empty(),
        });
        Ok(r)
    }
}

struct ToolsExec {
    tools: Vec<Arc<dyn orca_abstractions::Tool>>,
    slow: tokio::sync::watch::Receiver<bool>,
}

#[async_trait::async_trait]
impl orca_core::orchestration::SubAgentToolExecutor for ToolsExec {
    async fn execute(&self, name: &str, args: &str) -> orca_abstractions::ToolResult {
        if name == "wait_tool" {
            let mut g = self.slow.clone();
            let _ = g.wait_for(|v| *v).await;
            return orca_abstractions::ToolResult::success("waited");
        }
        let tool = self.tools.iter().find(|t| t.name() == name).unwrap();
        let args: serde_json::Value = serde_json::from_str(args).unwrap();
        tool.execute(
            &args,
            &orca_abstractions::ToolContext::new(std::env::temp_dir()),
        )
        .await
    }
}

async fn until(what: &str, cond: impl Fn() -> bool) {
    for _ in 0..500 {
        if cond() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

/// A Team mode orchestrator whose agents run their calls through the real agent tools, and
/// its web host.
fn team_host(
    slow: tokio::sync::watch::Receiver<bool>,
) -> (
    Arc<AgentOrchestrator>,
    Arc<WebAgentHost>,
    Vec<Arc<dyn orca_abstractions::Tool>>,
) {
    let mut config = OrcaConfig::default();
    config.lm_studio.models = vec!["m".into()];
    config.lm_studio.native_tool_calling = true;
    config.agent.lead_mode = "team".into();
    let o = AgentOrchestrator::new(
        Arc::new(DefaultClientProvider::new(Arc::new(Asker))),
        config.clone(),
        AgentTypeRegistry::new(),
        std::env::temp_dir(),
    );
    let handle = orca_tools_agent::AgentToolsHandle::new();
    handle.set(Some(AgentManager::new(o.clone())));
    let tools = orca_tools_agent::all_tools(&handle);
    let mut defs: Vec<orca_core::client::ToolDefinition> = tools
        .iter()
        .map(|t| orca_core::client::ToolDefinition {
            name: t.name().into(),
            description: t.description().into(),
            parameters: t.parameter_schema(),
        })
        .collect();
    defs.push(orca_core::client::ToolDefinition {
        name: "wait_tool".into(),
        description: String::new(),
        parameters: serde_json::json!({"type": "object", "properties": {}}),
    });
    o.set_tools(defs);
    o.set_executor(Some(Arc::new(ToolsExec {
        tools: tools.clone(),
        slow,
    })));
    let host = Arc::new(WebAgentHost::new(o.clone(), config, Arc::new(|| false)));
    host.attach(Arc::new(LiveEventBus::new()), None);
    (o, host, tools)
}

async fn start_one(tools: &[Arc<dyn orca_abstractions::Tool>], task: &str) {
    let start = tools.iter().find(|t| t.name() == "start_agent").unwrap();
    let r = start
        .execute(
            &serde_json::json!({"task": task, "label": "Chooser"}),
            &orca_abstractions::ToolContext::new(std::env::temp_dir()),
        )
        .await;
    assert!(!r.is_error, "{}", r.content);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_user_answers_and_messages_a_background_agent_from_its_tab_and_the_lead_hears_of_it() {
    let (slow_tx, slow_rx) = tokio::sync::watch::channel(false);
    let (o, host, tools) = team_host(slow_rx);
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    host.set_lead_wake(Some(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    })));
    start_one(&tools, "choose").await;
    let agent = o.get_all_agents()[0].clone();
    until("its question", || agent.pending_question().is_some()).await;
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        1,
        "the question wakes the idle Lead"
    );
    // its bar and tab say it waits, and for whom
    let bar = host
        .agents()
        .into_iter()
        .find(|a| a.id == agent.id)
        .unwrap();
    assert_eq!(bar.question.as_deref(), Some("Pick one?"));
    assert_eq!(bar.waiting_on.as_deref(), Some("Lead"));
    assert!(bar.background);
    let tab = host.transcript(&agent.id).await.unwrap();
    assert_eq!(tab.question.as_deref(), Some("Pick one?"));
    assert!(tab.can_message);

    // the user answers in its tab
    let answered = host.send_message(&agent.id, "the red one").await;
    assert!(answered.ok);
    assert_eq!(answered.outcome, "answered");
    assert!(answered.message.unwrap().contains("the Lead gets a note"));
    until("the slow tool", || {
        agent
            .current_activity()
            .is_some_and(|a| a.contains("wait_tool"))
    })
    .await;
    // then messages it while it runs
    let queued = host.send_message(&agent.id, "make it bigger").await;
    assert_eq!(queued.outcome, "queued");
    assert!(queued.message.unwrap().contains("the Lead gets a note"));
    let block = o.take_lead_inbox_block().unwrap();
    assert!(
        block.contains("the user answered its question directly in its tab: the red one"),
        "{block}"
    );
    assert!(
        block.contains("the user told it directly in its tab: make it bigger"),
        "{block}"
    );
    assert!(
        !block.contains("asks"),
        "the answered question is gone: {block}"
    );
    assert_eq!(wakes.load(Ordering::SeqCst), 1, "notes never wake the Lead");

    slow_tx.send_replace(true);
    agent.wait().await;
    let report = agent.result().unwrap();
    assert!(
        report.contains("Answer from the user: the red one"),
        "{report}"
    );
    assert!(
        report.contains("[Message from the user while you work]\nmake it bigger"),
        "{report}"
    );
    assert_eq!(wakes.load(Ordering::SeqCst), 2, "its report wakes the Lead");
    assert!(o.lead_wake_reason().unwrap().contains("finishing"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_a_background_agent_from_its_tab_tells_its_lead() {
    let (_slow_tx, slow_rx) = tokio::sync::watch::channel(false);
    let (o, host, tools) = team_host(slow_rx);
    start_one(&tools, "choose").await;
    let agent = o.get_all_agents()[0].clone();
    until("its question", || agent.pending_question().is_some()).await;
    assert!(host.cancel(&agent.id).await);
    agent.wait().await;
    assert_eq!(agent.pending_question(), None);
    let block = o.take_lead_inbox_block().unwrap();
    assert!(block.contains("was stopped by the user"), "{block}");
    assert!(
        !block.contains("asks"),
        "its question went with it: {block}"
    );
    assert_eq!(
        o.lead_wake_reason(),
        None,
        "a stop by the user wakes no one"
    );
}

/// Team mode on a chosen team (docs/design/TEAMS.md): the Lead's prompt and roster and each
/// member's prompt, model and effort come from the team, not the starter team or team files.
#[tokio::test]
async fn team_mode_runs_on_the_chosen_teams_lead_and_members() {
    use orca_core::orchestration::teams::{Team, TeamMember};
    let server = orca_testkit::FakeOpenAi::start(vec![orca_testkit::Reply::text("built")]).await;
    let work = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    // a legacy team file: ignored while a team is chosen
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::write(
        home.path().join("agents/engineer.md"),
        "---\nname: engineer\ndescription: legacy\nmodel: legacy-model\ntools: all\nteam: true\n---\nLEGACY",
    )
    .unwrap();
    let team = Team {
        id: "game-dev-1".into(),
        name: "Game dev".into(),
        lead: "boss".into(),
        members: vec![
            TeamMember {
                name: "boss".into(),
                prompt: "LEAD-PROMPT-X. Your team:\n{{TEAM}}".into(),
                model: "lead-model-x".into(),
                ..Default::default()
            },
            TeamMember {
                name: "engineer".into(),
                description: "Builds the game.".into(),
                prompt: "ENGINEER-PROMPT-X {{TASK}}".into(),
                model: "member-model-x".into(),
                effort: "low".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let mut config = OrcaConfig::default();
    config.lm_studio.base_url = server.base_url();
    // router mode: the router serves every model by name (a member's model)
    config.lm_studio.connection = Some("router".into());
    config.lm_studio.models = vec!["m".into()];
    config.lm_studio.native_tool_calling = true;
    config.agent.lead_mode = "team".into();
    config.agent.verification_mode = "off".into();
    config.permissions.auto_approve_all = true;
    config.agent.selected_team = Some(Arc::new(team));
    assert_eq!(
        orca_core::orchestration::team::lead_model_name(&config, home.path()),
        "lead-model-x"
    );
    let (registry, services) = orca_cli::build_registry_in(&config, work.path());
    let client = orca_core::client::client_from_config(
        &config,
        Arc::new(orca_core::client::ServedModels::new()),
    )
    .unwrap();
    let mut session = orca_core::agent::AgentSession::new(
        config,
        client,
        registry,
        orca_abstractions::ToolContext::new(work.path()),
    );
    orca_cli::wire_agents(
        &mut session,
        &services.agent_tools,
        Some(home.path()),
        true,
        None,
    )
    .unwrap();
    let prompt = session.default_system_prompt();
    assert!(prompt.contains("LEAD-PROMPT-X"), "{prompt}");
    assert!(
        prompt.contains("- **engineer** (member-model-x): Builds the game."),
        "{prompt}"
    );
    assert!(
        !prompt.contains("art-lead"),
        "the starter team is not offered"
    );
    let o = session.orchestrator.clone().unwrap();
    let agent = o.spawn_agent("make the level", "engineer").await;
    assert_eq!(agent.error(), None);
    let requests = server.requests();
    assert!(!requests.is_empty());
    let body = &requests[0].body;
    assert_eq!(body["model"], "member-model-x");
    let system = body["messages"][0]["content"].as_str().unwrap_or_default();
    assert!(system.contains("ENGINEER-PROMPT-X"), "{system}");
    assert!(!system.contains("LEGACY"));
    assert!(o.type_registry().resolve("art-lead").is_none());
}
