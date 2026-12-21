//! Background agents (docs/design/BACKGROUND-AGENTS.md) end to end: the real tools, wired to a
//! real orchestrator whose agents run their tool calls through the same tools, with scripted
//! models. The Lead's calls are made from the test (no agent in the flow = the Lead).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use orca_abstractions::{Tool, ToolContext, ToolResult};
use orca_core::client::{
    ChatError, ChatMessage, ChatOptions, ChatResponse, Role, StreamControl, StreamEvent, ToolCall,
    ToolDefinition,
};
use orca_core::config::OrcaConfig;
use orca_core::orchestration::types::{AgentStatus, AgentTypeRegistry};
use orca_core::orchestration::{
    AgentChatClient, AgentClientProvider, AgentContext, AgentLease, AgentManager,
    AgentOrchestrator, DefaultClientProvider, SubAgentToolExecutor,
};
use orca_tools_agent::{AgentToolsHandle, all_tools};
use serde_json::{Value, json};

// ── a scripted model ─────────────────────────────────────────────────────────

/// What an agent's model answers: (its task, the step = replies so far, the conversation).
type Script = Box<dyn Fn(&str, usize, &[ChatMessage]) -> ChatResponse + Send + Sync>;

struct Scripted {
    script: Script,
    /// A step that waits for the gate: (task, step).
    hold: Mutex<Option<(String, usize, tokio::sync::watch::Receiver<bool>)>>,
    requests: AtomicUsize,
}

impl Scripted {
    async fn reply(&self, messages: &[ChatMessage]) -> ChatResponse {
        self.requests.fetch_add(1, Ordering::SeqCst);
        let task = task_of(messages);
        let step = messages
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .count();
        let hold = self.hold.lock().unwrap().clone();
        if let Some((t, s, mut gate)) = hold
            && task.contains(&t)
            && s == step
        {
            let _ = gate.wait_for(|v| *v).await;
        }
        (self.script)(&task, step, messages)
    }
}

#[async_trait::async_trait]
impl AgentChatClient for Scripted {
    async fn complete(
        &self,
        _: &str,
        messages: &[ChatMessage],
        _: &ChatOptions,
    ) -> Result<ChatResponse, ChatError> {
        Ok(self.reply(messages).await)
    }

    async fn stream(
        &self,
        _: &str,
        messages: &[ChatMessage],
        _: &ChatOptions,
        on_event: &mut (dyn FnMut(StreamEvent) -> StreamControl + Send),
    ) -> Result<ChatResponse, ChatError> {
        let r = self.reply(messages).await;
        if !r.text.is_empty() {
            on_event(StreamEvent::Text(r.text.clone()));
        }
        on_event(StreamEvent::UpdateEnd {
            tool_call_delta: !r.tool_calls.is_empty(),
        });
        Ok(r)
    }
}

fn task_of(messages: &[ChatMessage]) -> String {
    messages
        .iter()
        .find(|m| m.role == Role::User)
        .and_then(|m| m.content.clone())
        .unwrap_or_default()
}

/// The text of the conversation's last user or tool message.
fn last_input(messages: &[ChatMessage]) -> String {
    messages
        .iter()
        .rev()
        .find(|m| m.role == Role::User || m.role == Role::Tool)
        .and_then(|m| m.content.clone())
        .unwrap_or_default()
}

fn all_text(messages: &[ChatMessage]) -> String {
    messages
        .iter()
        .filter_map(|m| m.content.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

fn text(t: &str) -> ChatResponse {
    ChatResponse {
        text: t.to_string(),
        content_items: 1,
        text_parts: 1,
        ..ChatResponse::default()
    }
}

static IDS: AtomicUsize = AtomicUsize::new(0);

fn call(tool: &str, args: Value) -> ChatResponse {
    ChatResponse {
        tool_calls: vec![ToolCall {
            id: format!("t{}", IDS.fetch_add(1, Ordering::SeqCst)),
            name: tool.to_string(),
            arguments: args.to_string(),
        }],
        content_items: 1,
        ..ChatResponse::default()
    }
}

// ── the wiring ───────────────────────────────────────────────────────────────

/// Sub-agents run their calls through the real agent tools (plus a slow tool for tests).
struct ToolsExecutor {
    tools: Vec<Arc<dyn Tool>>,
    slow_gate: tokio::sync::watch::Receiver<bool>,
}

#[async_trait::async_trait]
impl SubAgentToolExecutor for ToolsExecutor {
    async fn execute(&self, tool_name: &str, args_json: &str) -> ToolResult {
        if tool_name == "slow_tool" {
            let mut g = self.slow_gate.clone();
            let _ = g.wait_for(|v| *v).await;
            return ToolResult::success("slow tool done");
        }
        let Some(tool) = self.tools.iter().find(|t| t.name() == tool_name) else {
            return ToolResult::error(format!("no tool {tool_name}"));
        };
        let args: Value = serde_json::from_str(args_json).unwrap_or(json!({}));
        tool.execute(&args, &ToolContext::new(std::env::temp_dir()))
            .await
    }
}

struct Wired {
    handle: AgentToolsHandle,
    o: Arc<AgentOrchestrator>,
    client: Arc<Scripted>,
    slow: tokio::sync::watch::Sender<bool>,
}

fn team_config() -> OrcaConfig {
    let mut config = OrcaConfig::default();
    config.lm_studio.native_tool_calling = true;
    config.agent.lead_mode = "team".into();
    config
}

fn wire_with(
    script: impl Fn(&str, usize, &[ChatMessage]) -> ChatResponse + Send + Sync + 'static,
    provider: Option<Arc<dyn AgentClientProvider>>,
) -> Wired {
    let client = Arc::new(Scripted {
        script: Box::new(script),
        hold: Mutex::new(None),
        requests: AtomicUsize::new(0),
    });
    let provider = provider.unwrap_or_else(|| Arc::new(DefaultClientProvider::new(client.clone())));
    let o = AgentOrchestrator::new(
        provider,
        team_config(),
        AgentTypeRegistry::new(),
        std::env::temp_dir(),
    );
    let handle = wire_tools(&o);
    let (slow, slow_rx) = tokio::sync::watch::channel(false);
    o.set_executor(Some(Arc::new(ToolsExecutor {
        tools: all_tools(&handle),
        slow_gate: slow_rx,
    })));
    Wired {
        handle,
        o,
        client,
        slow,
    }
}

/// A handle with `o`'s manager, and `o`'s agents offered the tools.
fn wire_tools(o: &Arc<AgentOrchestrator>) -> AgentToolsHandle {
    let handle = AgentToolsHandle::new();
    handle.set(Some(AgentManager::new(o.clone())));
    let mut defs: Vec<ToolDefinition> = all_tools(&handle)
        .iter()
        .map(|t| ToolDefinition {
            name: t.name().to_string(),
            description: t.description().to_string(),
            parameters: t.parameter_schema(),
        })
        .collect();
    defs.push(ToolDefinition {
        name: "slow_tool".into(),
        description: "waits".into(),
        parameters: json!({"type": "object", "properties": {}}),
    });
    o.set_tools(defs);
    handle
}

fn wire(
    script: impl Fn(&str, usize, &[ChatMessage]) -> ChatResponse + Send + Sync + 'static,
) -> Wired {
    wire_with(script, None)
}

impl Wired {
    /// The Lead calls a tool.
    async fn lead(&self, name: &str, args: Value) -> ToolResult {
        lead_call(&self.handle, name, args).await
    }

    fn agent(&self, letter: char) -> Arc<AgentContext> {
        self.o
            .get_all_agents()
            .into_iter()
            .find(|a| a.letter() == letter)
            .unwrap_or_else(|| panic!("no agent {letter}"))
    }

    fn hold(&self, task: &str, step: usize) -> tokio::sync::watch::Sender<bool> {
        let (tx, rx) = tokio::sync::watch::channel(false);
        *self.client.hold.lock().unwrap() = Some((task.into(), step, rx));
        tx
    }
}

async fn lead_call(handle: &AgentToolsHandle, name: &str, args: Value) -> ToolResult {
    let tool = all_tools(handle)
        .into_iter()
        .find(|t| t.name() == name)
        .unwrap();
    tool.execute(&args, &ToolContext::new(std::env::temp_dir()))
        .await
}

async fn wait_until(what: &str, cond: impl Fn() -> bool) {
    for _ in 0..2000 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn finished(a: &AgentContext) {
    tokio::time::timeout(Duration::from_secs(60), a.wait())
        .await
        .expect("agent finished");
}

// ── tests ────────────────────────────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn start_agent_returns_at_once_and_the_report_reaches_the_leads_inbox() {
    let w = wire(|task, _, _| text(&format!("done: {task}")));
    let gate = w.hold("slow job", 0);
    let r = tokio::time::timeout(
        Duration::from_secs(1),
        w.lead(
            "start_agent",
            json!({"task": "slow job", "label": "Slow job"}),
        ),
    )
    .await
    .expect("start_agent returns at once");
    assert!(!r.is_error, "{}", r.content);
    assert!(
        r.content.starts_with("Started Agent A (Slow job"),
        "{}",
        r.content
    );
    let a = w.agent('A');
    assert!(a.is_background());
    assert!(a.is_active());
    assert_eq!(w.o.lead_wake_reason(), None);
    gate.send_replace(true);
    finished(&a).await;
    assert_eq!(a.status(), AgentStatus::Completed);
    assert_eq!(w.o.lead_wake_reason().as_deref(), Some("Agent A finishing"));
    let block = w.o.take_lead_inbox_block().unwrap();
    assert!(
        block.contains("Agent A (Slow job) finished (completed)"),
        "{block}"
    );
    assert!(block.contains("done: slow job"), "{block}");
    assert_eq!(w.o.take_lead_inbox_block(), None, "read once");
}

#[tokio::test(start_paused = true)]
async fn a_message_reaches_a_running_agent_at_its_next_step() {
    let w = wire(|_, step, m| match step {
        0 => call("slow_tool", json!({})),
        _ => {
            let all = all_text(m);
            if all.contains("[Message from the Lead while you work]\nuse b.cs") {
                text("got it: b.cs")
            } else {
                text("no message")
            }
        }
    });
    w.lead("start_agent", json!({"task": "edit a.cs"})).await;
    let a = w.agent('A');
    wait_until("the slow tool", || {
        a.current_activity()
            .is_some_and(|x| x.contains("slow_tool"))
    })
    .await;
    let r = w
        .lead("message_agent", json!({"to": "A", "text": "use b.cs"}))
        .await;
    assert!(r.content.starts_with("Queued for Agent A"), "{}", r.content);
    w.slow.send_replace(true);
    finished(&a).await;
    assert_eq!(a.result().as_deref(), Some("got it: b.cs"));
}

#[tokio::test(start_paused = true)]
async fn a_question_waits_for_the_leads_answer() {
    let w = wire(|_, step, m| match step {
        0 => call("ask_lead", json!({"question": "Which colour?"})),
        _ => text(&format!("went with: {}", last_input(m))),
    });
    w.lead("start_agent", json!({"task": "paint", "label": "Paint"}))
        .await;
    let a = w.agent('A');
    wait_until("the question", || w.o.lead_wake_reason().is_some()).await;
    assert_eq!(
        w.o.lead_wake_reason().as_deref(),
        Some("Agent A's question")
    );
    assert_eq!(a.pending_question().as_deref(), Some("Which colour?"));
    assert!(
        a.current_activity()
            .unwrap()
            .starts_with("? waiting for Lead")
    );
    let check = w.lead("check_agents", json!({})).await.content;
    assert!(
        check.contains("? waiting on an answer: Which colour?"),
        "{check}"
    );
    assert!(
        check.contains("Agent A (Paint) asks: Which colour?"),
        "{check}"
    );
    // answering a question that isn't there fails
    assert!(
        w.lead("answer_agent", json!({"to": "Q", "answer": "x"}))
            .await
            .is_error
    );
    let r = w
        .lead("answer_agent", json!({"to": "A", "answer": "blue"}))
        .await;
    assert!(!r.is_error, "{}", r.content);
    finished(&a).await;
    assert_eq!(
        a.result().as_deref(),
        Some("went with: Answer from the Lead: blue")
    );
    assert_eq!(a.pending_question(), None);
    // only the report is left in the inbox (the question went with its answer)
    let block = w.o.take_lead_inbox_block().unwrap();
    assert!(!block.contains("asks"), "{block}");
    assert!(block.contains("finished (completed)"), "{block}");
    // a second answer finds nothing to answer
    assert!(
        w.lead("answer_agent", json!({"to": "A", "answer": "red"}))
            .await
            .is_error
    );
}

#[tokio::test(start_paused = true)]
async fn an_unanswered_question_times_out_and_the_agent_goes_on() {
    let w = wire(|_, step, m| match step {
        0 => call(
            "ask_lead",
            json!({"question": "Tabs or spaces?", "timeout_seconds": 5}),
        ),
        _ => text(&last_input(m)),
    });
    w.lead("start_agent", json!({"task": "format"})).await;
    let a = w.agent('A');
    finished(&a).await;
    assert!(a.result().unwrap().starts_with("No answer within 5 s"));
    let block = w.o.take_lead_inbox_block().unwrap();
    assert!(
        block.contains("its question timed out after 5 s"),
        "{block}"
    );
    assert!(!block.contains("asks:"), "{block}");
}

#[tokio::test(start_paused = true)]
async fn notes_and_progress_reach_the_lead_without_waking_it() {
    let w = wire(|_, step, _| match step {
        0 => call("tell_lead", json!({"text": "the API changed"})),
        1 => call(
            "report_progress",
            json!({"percent": 40, "label": "reading tests"}),
        ),
        2 => call(
            "report_progress",
            json!({"percent": 60, "label": "writing"}),
        ),
        3 => call("slow_tool", json!({})),
        _ => text("done"),
    });
    w.lead("start_agent", json!({"task": "port it"})).await;
    let a = w.agent('A');
    wait_until("its notes", || {
        a.current_activity()
            .is_some_and(|x| x.contains("slow_tool"))
    })
    .await;
    assert!(w.o.has_lead_news());
    assert_eq!(w.o.lead_wake_reason(), None, "notes never wake the Lead");
    let block = w.o.take_lead_inbox_block().unwrap();
    assert!(block.contains(": the API changed"), "{block}");
    assert!(block.contains("progress: 60% (writing)"), "{block}");
    assert!(!block.contains("40%"), "only the latest progress: {block}");
    w.slow.send_replace(true);
    finished(&a).await;
    assert_eq!(w.o.lead_wake_reason().as_deref(), Some("Agent A finishing"));
}

#[tokio::test(start_paused = true)]
async fn the_leads_tools_are_refused_where_they_make_no_sense() {
    let w = wire(|_, _, _| text("ok"));
    // the Lead has no lead to tell or ask
    let r = w.lead("tell_lead", json!({"text": "hi"})).await;
    assert!(
        r.is_error && r.content.contains("you are the Lead"),
        "{}",
        r.content
    );
    assert!(w.lead("ask_lead", json!({"question": "?"})).await.is_error);
    assert!(
        w.lead("message_agent", json!({"to": "Z", "text": "x"}))
            .await
            .is_error
    );
    assert!(w.lead("stop_agent", json!({"to": "Z"})).await.is_error);
    assert!(w.lead("start_agent", json!({})).await.is_error);
    let none = w.lead("check_agents", json!({})).await.content;
    assert_eq!(none, "You have no background agents.");
}

/// Pixel Artist (B) asks Art Lead (A), which asks the Lead; the answer comes back down, B
/// finishes, A (waiting for its agent) wakes, reports, and the Lead hears of A's report.
#[tokio::test(start_paused = true)]
async fn a_question_bubbles_up_through_a_sub_lead_and_the_answer_comes_back_down() {
    let w = wire(|task, step, m| {
        let last = last_input(m);
        if task.contains("lead the art") {
            match step {
                0 => call(
                    "start_agent",
                    json!({"task": "draw the sprite", "label": "Sprite"}),
                ),
                1 => text("Started the artist."),
                2 if last.contains("asks: Which palette?") => call(
                    "ask_lead",
                    json!({"question": "The artist asks: warm or cool palette?"}),
                ),
                3 => call(
                    "answer_agent",
                    json!({"to": "B", "answer": format!("{last} palette")}),
                ),
                4 => text("Waiting for the artist."),
                _ if last.contains("finished") => text("Art done."),
                _ => text(&format!("unexpected: {last}")),
            }
        } else {
            match step {
                0 => call("ask_lead", json!({"question": "Which palette?"})),
                _ => text(&format!("sprite done ({last})")),
            }
        }
    });
    w.lead(
        "start_agent",
        json!({"task": "lead the art", "label": "Art"}),
    )
    .await;
    let art = w.agent('A');
    wait_until("the art lead's question", || {
        w.o.lead_wake_reason().is_some()
    })
    .await;
    assert_eq!(
        w.o.lead_wake_reason().as_deref(),
        Some("Agent A's question")
    );
    let sprite = w.agent('B');
    assert!(sprite.is_background());
    assert_eq!(sprite.caller().unwrap().id, art.id);
    assert_eq!(sprite.pending_question().as_deref(), Some("Which palette?"));
    // the Lead sees only its own agent's question, not the artist's
    let block = w.o.take_lead_inbox_block().unwrap();
    assert!(
        block.contains("Agent A (Art) asks: The artist asks: warm or cool palette?"),
        "{block}"
    );
    assert!(!block.contains("Which palette?"), "{block}");
    // the art lead's own agents are its business: the Lead may still address them
    let r = w
        .lead("answer_agent", json!({"to": "A", "answer": "warm"}))
        .await;
    assert!(!r.is_error, "{}", r.content);
    finished(&sprite).await;
    assert_eq!(
        sprite.result().as_deref(),
        Some("sprite done (Answer from Agent A (your lead): Answer from the Lead: warm palette)")
    );
    finished(&art).await;
    assert_eq!(art.result().as_deref(), Some("Art done."));
    let block = w.o.take_lead_inbox_block().unwrap();
    assert!(
        block.contains("Agent A (Art) finished (completed):\nArt done."),
        "{block}"
    );
    assert!(
        !block.contains("Sprite"),
        "the artist reported to the art lead: {block}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_agent_may_address_only_the_agents_it_started() {
    let w = wire(|task, step, m| {
        if task.contains("first") {
            match step {
                0 => call("slow_tool", json!({})),
                _ => text("first done"),
            }
        } else {
            match step {
                0 => call("message_agent", json!({"to": "A", "text": "hi"})),
                _ => text(&last_input(m)),
            }
        }
    });
    w.lead("start_agent", json!({"task": "first"})).await;
    w.lead("start_agent", json!({"task": "second"})).await;
    let second = w.agent('B');
    finished(&second).await;
    assert!(
        second.result().unwrap().contains("not one of your agents"),
        "{:?}",
        second.result()
    );
    w.slow.send_replace(true);
}

#[tokio::test(start_paused = true)]
async fn stop_agent_stops_it_and_the_agents_it_started_quietly() {
    let w = wire(|task, step, _| {
        if task.contains("lead") {
            match step {
                0 => call("start_agent", json!({"task": "helper work"})),
                _ => text("waiting"),
            }
        } else {
            call("slow_tool", json!({}))
        }
    });
    w.lead("start_agent", json!({"task": "lead it"})).await;
    let lead_agent = w.agent('A');
    wait_until("the helper", || {
        w.o.get_all_agents().len() == 2
            && w.agent('B')
                .current_activity()
                .is_some_and(|x| x.contains("slow_tool"))
    })
    .await;
    let helper = w.agent('B');
    let r = w.lead("stop_agent", json!({"to": "A"})).await;
    assert_eq!(
        r.content,
        "Stopped Agent A and the agents it had started (B)."
    );
    finished(&lead_agent).await;
    finished(&helper).await;
    assert_eq!(lead_agent.status(), AgentStatus::Cancelled);
    assert_eq!(helper.status(), AgentStatus::Cancelled);
    assert_eq!(w.o.lead_wake_reason(), None, "the Lead stopped it: no news");
    assert!(w.lead("stop_agent", json!({"to": "A"})).await.is_error);
}

#[tokio::test(start_paused = true)]
async fn stopping_the_leads_turn_leaves_background_agents_running() {
    let w = wire(|_, step, _| match step {
        0 => call("slow_tool", json!({})),
        _ => text("still here"),
    });
    w.lead("start_agent", json!({"task": "long job"})).await;
    let a = w.agent('A');
    wait_until("it runs", || {
        a.current_activity()
            .is_some_and(|x| x.contains("slow_tool"))
    })
    .await;
    assert_eq!(w.o.cancel_lead_agents(), 0);
    let manager = w.handle.get().unwrap();
    assert_eq!(manager.cancel_lead_work(), 0);
    assert!(a.is_active());
    w.slow.send_replace(true);
    finished(&a).await;
    assert_eq!(a.status(), AgentStatus::Completed);
}

/// A mode switch makes the session (and its orchestrator) again: a background agent of the
/// earlier one still reaches the Lead, and the Lead's new tools still reach it.
#[tokio::test(start_paused = true)]
async fn a_rebuilt_session_keeps_its_background_agents_wiring() {
    let w = wire(|_, step, m| match step {
        0 => call("ask_lead", json!({"question": "Ship it?"})),
        _ => text(&last_input(m)),
    });
    let gate = w.hold("survive", 0);
    w.lead("start_agent", json!({"task": "survive the switch"}))
        .await;
    let a = w.agent('A');
    // the session is made again: a new orchestrator follows the old one
    let next = AgentOrchestrator::new(
        Arc::new(DefaultClientProvider::new(w.client.clone())),
        team_config(),
        AgentTypeRegistry::new(),
        std::env::temp_dir(),
    );
    next.continue_from(&w.o);
    let next_handle = wire_tools(&next);
    let woken = Arc::new(AtomicUsize::new(0));
    let count = woken.clone();
    next.set_lead_wake(Some(Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
    })));
    gate.send_replace(true);
    wait_until("the question", || next.lead_wake_reason().is_some()).await;
    assert_eq!(
        woken.load(Ordering::SeqCst),
        1,
        "the new session's Lead is woken"
    );
    assert_eq!(
        next.lead_wake_reason().as_deref(),
        Some("Agent A's question")
    );
    assert_eq!(
        w.o.lead_wake_reason().as_deref(),
        Some("Agent A's question")
    );
    let check = lead_call(&next_handle, "check_agents", json!({}))
        .await
        .content;
    assert!(check.contains("Agent A ("), "{check}");
    let r = lead_call(
        &next_handle,
        "answer_agent",
        json!({"to": "A", "answer": "yes"}),
    )
    .await;
    assert!(!r.is_error, "{}", r.content);
    finished(&a).await;
    assert_eq!(a.result().as_deref(), Some("Answer from the Lead: yes"));
    let block = next.take_lead_inbox_block().unwrap();
    assert!(block.contains("Agent A ("), "{block}");
    assert!(block.contains("finished (completed)"), "{block}");
}

#[tokio::test(start_paused = true)]
async fn wait_for_agents_returns_on_a_question_or_when_they_finish() {
    let w = wire(|task, step, m| {
        if task.contains("asker") {
            match step {
                0 => call("ask_lead", json!({"question": "A or B?"})),
                _ => text(&last_input(m)),
            }
        } else {
            match step {
                0 => call("slow_tool", json!({})),
                _ => text("built"),
            }
        }
    });
    w.lead("start_agent", json!({"task": "builder"})).await;
    w.lead("start_agent", json!({"task": "asker"})).await;
    let r = w.lead("wait_for_agents", json!({})).await.content;
    assert!(r.starts_with("A question came in"), "{r}");
    assert!(
        r.contains("Agent B (asker") || r.contains("asks: A or B?"),
        "{r}"
    );
    w.lead("answer_agent", json!({"to": "B", "answer": "A"}))
        .await;
    let r = w
        .lead(
            "wait_for_agents",
            json!({"letters": ["A"], "timeout_seconds": 3}),
        )
        .await
        .content;
    assert!(
        r.starts_with("Timed out after 3 s; still running: A."),
        "{r}"
    );
    w.slow.send_replace(true);
    let r = w.lead("wait_for_agents", json!({})).await.content;
    assert!(
        r.starts_with("They have all finished.") || r.starts_with("None of your background"),
        "{r}"
    );
    finished(&w.agent('A')).await;
    finished(&w.agent('B')).await;
}

#[tokio::test(start_paused = true)]
async fn a_follow_up_resumes_a_finished_agent_in_the_background() {
    let w = wire(|_, step, m| match step {
        0 => text("first pass"),
        _ => text(&format!("again: {}", last_input(m))),
    });
    w.lead("start_agent", json!({"task": "draft"})).await;
    let a = w.agent('A');
    finished(&a).await;
    w.o.take_lead_inbox_block();
    let r = w
        .lead("start_agent", json!({"task": "tighten it", "to": "A"}))
        .await;
    assert!(
        r.content.contains("resumed in the background"),
        "{}",
        r.content
    );
    wait_until("the follow-up", || {
        !a.is_active() && a.result().is_some_and(|r| r.starts_with("again"))
    })
    .await;
    assert!(a.result().unwrap().contains("tighten it"));
    assert!(w.o.take_lead_inbox_block().unwrap().contains("again:"));
}

// ── slots ────────────────────────────────────────────────────────────────────

/// One slot: an agent waits for it, and says so, as spawned agents do.
struct OneSlot {
    client: Arc<dyn AgentChatClient>,
    free: tokio::sync::Semaphore,
    leased: AtomicUsize,
}

#[async_trait::async_trait]
impl AgentClientProvider for OneSlot {
    fn default_client(&self) -> Arc<dyn AgentChatClient> {
        self.client.clone()
    }

    async fn acquire(
        &self,
        _agent: &Arc<AgentContext>,
        _spawner: Option<&Arc<AgentContext>>,
        waiting: &(dyn Fn() + Send + Sync),
    ) -> Option<AgentLease> {
        if self.free.available_permits() == 0 {
            waiting();
        }
        self.free.acquire().await.unwrap().forget();
        self.leased.fetch_add(1, Ordering::SeqCst);
        Some(AgentLease {
            client: self.client.clone(),
            slot: Some("A1".into()),
            note: None,
        })
    }

    fn uses_slots(&self) -> bool {
        true
    }

    async fn release(&self, _agent: &AgentContext) {
        self.free.add_permits(1);
    }
}

#[tokio::test(start_paused = true)]
async fn background_agents_lease_slots_and_wait_for_one_like_spawned_agents() {
    let client = Arc::new(Scripted {
        script: Box::new(|_, step, _| match step {
            0 => call("slow_tool", json!({})),
            _ => text("done"),
        }),
        hold: Mutex::new(None),
        requests: AtomicUsize::new(0),
    });
    let slots = Arc::new(OneSlot {
        client: client.clone(),
        free: tokio::sync::Semaphore::new(1),
        leased: AtomicUsize::new(0),
    });
    let w = wire_with(|_, _, _| text("unused"), Some(slots.clone()));
    w.lead("start_agent", json!({"task": "first"})).await;
    w.lead("start_agent", json!({"task": "second"})).await;
    let (a, b) = (w.agent('A'), w.agent('B'));
    wait_until("the second waits for the slot", || {
        b.current_activity().as_deref() == Some("waiting for slot")
    })
    .await;
    assert_eq!(b.status(), AgentStatus::Pending);
    assert_eq!(a.state().slot.as_deref(), Some("A1"));
    w.slow.send_replace(true);
    finished(&a).await;
    finished(&b).await;
    assert_eq!(slots.leased.load(Ordering::SeqCst), 2);
    assert_eq!(b.status(), AgentStatus::Completed);
}
