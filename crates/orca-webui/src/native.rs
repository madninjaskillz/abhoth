//! The native agent loop as a [`LiveSession`] (the headless `--hostui` session: C#'s REPL in
//! headless mode behind `LiveSessionAdapter`). Prompts queue in arrival order and run one at a
//! time on a worker thread; the turn streams on the bus (turnStart, user, deltas, tool calls and
//! results, notices, turnEnd, busy); tool approvals go to the browser (`LivePermissionBroker`).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Instant;

use async_trait::async_trait;
use orca_abstractions::ToolResult;
use orca_core::agent::permissions::{PermissionDecision, PermissionPrompter};
use orca_core::agent::session::{AgentError, TurnEnd};
use orca_core::agent::{AgentObserver, AgentSession};
use orca_core::chat::conversation::TEXT_TOOL_RESULTS_PREFIX;
use orca_core::client::{ChatMessage, OpenAiClient, Role, ToolCall};
use orca_core::config::schema::{self, ProfileOverlay};
use orca_core::config::{ConfigManager, OrcaConfig};
use orca_core::engines::session_sink::SessionBridgeSink;
use orca_core::engines::{
    AgentEngines, AgentTurnMode, BridgeTurnRequest, CancelToken, EngineError, EngineHost,
};
use orca_core::live::{
    LiveAgent, LiveEngineResult, LiveEventBus, LivePermission, LiveQuestion, LiveSnapshot,
    LiveStatus, LiveTranscriptItem, reasons, truncate, types,
};
use orca_core::orchestration::background::{self, LeadWaker, WakerHooks};
use orca_core::session::{EngineRef, SessionManager};
use serde_json::json;

use crate::bridge::{EngineView, LiveBridgeView, SharedEngineView, auth_of, decorate_agents};
use crate::live::{
    AgentHost, LiveAgentMessageResult, LiveAgentTranscript, LiveCommandResult, LiveSession,
    SERVER_COMMANDS, SavedSession, SettingChange, engine_result,
};
use crate::util::{group_thousands, utf16_len};

pub const MAX_PROMPT_CHARS: usize = 200_000;

/// Tool-approval requests answered in the browser. Each request is an event the browser shows
/// with Yes / Yes to all / No; the agent loop waits for the answer.
pub struct PermissionBroker {
    bus: Arc<LiveEventBus>,
    pending: Mutex<BTreeMap<String, PendingPermission>>,
    next: Mutex<u32>,
}

/// A request waiting for the browser: what it shows, where the answer goes, and the sub-agent
/// that asked (`None`: the Lead).
type PendingPermission = (
    LivePermission,
    std::sync::mpsc::Sender<PermissionDecision>,
    Option<String>,
);

impl PermissionBroker {
    pub fn new(bus: Arc<LiveEventBus>) -> Self {
        Self {
            bus,
            pending: Mutex::new(BTreeMap::new()),
            next: Mutex::new(0),
        }
    }

    pub fn pending(&self) -> Vec<LivePermission> {
        self.pending
            .lock()
            .unwrap()
            .values()
            .map(|(p, _, _)| p.clone())
            .collect()
    }

    /// Ask the browser and wait for the answer (blocking: called from the agent loop's thread).
    pub fn request(&self, tool: &str, risk: &str) -> PermissionDecision {
        self.request_for(tool, risk, None)
    }

    /// [`Self::request`] for sub-agent `agent` (its id), so stopping that agent denies it.
    pub fn request_for(&self, tool: &str, risk: &str, agent: Option<String>) -> PermissionDecision {
        let id = {
            let mut n = self.next.lock().unwrap();
            *n += 1;
            format!("p{:04}", *n)
        };
        let request = LivePermission {
            id: id.clone(),
            tool: tool.into(),
            risk: risk.into(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        self.pending
            .lock()
            .unwrap()
            .insert(id.clone(), (request.clone(), tx, agent));
        self.bus.publish(
            types::PERMISSION,
            serde_json::to_value(&request).unwrap_or_default(),
        );
        let d = rx.recv().unwrap_or(PermissionDecision::Denied);
        self.pending.lock().unwrap().remove(&id);
        d
    }

    /// Answer a request: "yes", "all" or "no". False when the id isn't pending.
    pub fn resolve(&self, id: &str, decision: &str) -> bool {
        let Some((_, tx, _)) = self.pending.lock().unwrap().remove(id) else {
            return false;
        };
        let d = match decision.trim().to_lowercase().as_str() {
            "yes" | "approve" | "approved" => PermissionDecision::Approved,
            "all" | "approveall" | "always" => PermissionDecision::ApproveAll,
            _ => PermissionDecision::Denied,
        };
        let word = match d {
            PermissionDecision::Approved => "yes",
            PermissionDecision::ApproveAll => "all",
            _ => "no",
        };
        if tx.send(d).is_err() {
            return false;
        }
        self.bus.publish(
            types::PERMISSION_RESOLVED,
            json!({"id": id, "decision": word}),
        );
        true
    }

    /// Deny what sub-agent `agent` is waiting for (it was stopped from its tab). The wait
    /// blocks the thread the Lead's turn runs on, so the agent can't see its cancellation
    /// until the request is answered.
    pub fn deny_agent(&self, agent: &str) -> usize {
        let ids: Vec<String> = self
            .pending
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, (_, _, a))| a.as_deref() == Some(agent))
            .map(|(id, _)| id.clone())
            .collect();
        ids.iter().filter(|id| self.resolve(id, "no")).count()
    }

    /// Deny everything still waiting (cancel, or the web UI stopped).
    pub fn deny_all(&self) {
        let ids: Vec<String> = self.pending.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.resolve(&id, "no");
        }
    }
}

struct BrowserPrompter(Arc<PermissionBroker>);

impl PermissionPrompter for BrowserPrompter {
    fn prompt(&mut self, tool_name: &str, risk: &str) -> PermissionDecision {
        let agent =
            orca_core::orchestration::AgentOrchestrator::current_agent().map(|a| a.id.clone());
        self.0.request_for(tool_name, risk, agent)
    }
}

/// ask_user questions answered in the browser (`LiveQuestionBroker`): the web UI's question
/// picker. The turn waits for the answer; a cancelled turn takes its question back.
pub struct QuestionBroker {
    bus: Arc<LiveEventBus>,
    pending: Mutex<BTreeMap<String, (LiveQuestion, tokio::sync::oneshot::Sender<String>)>>,
    next: AtomicU32,
}

impl QuestionBroker {
    pub fn new(bus: Arc<LiveEventBus>) -> Self {
        Self {
            bus,
            pending: Mutex::new(BTreeMap::new()),
            next: AtomicU32::new(0),
        }
    }

    /// The questions waiting for an answer, by id.
    pub fn pending(&self) -> Vec<LiveQuestion> {
        self.pending
            .lock()
            .unwrap()
            .values()
            .map(|(q, _)| q.clone())
            .collect()
    }

    /// `AskAsync`: ask in the browser and wait for the answer (the chosen option, or the user's
    /// own text). `Err` when the question was withdrawn (the web UI stopped).
    pub async fn ask(&self, question: &str, options: &[String]) -> Result<String, String> {
        self.ask_one(LiveQuestion {
            question: question.to_string(),
            options: options.to_vec(),
            ..Default::default()
        })
        .await
    }

    /// Asks every question at once (each gets its own picker, header, multi-select and
    /// option descriptions) and waits for all the answers, in order. An option picked in an
    /// older web UI comes back as its label; several picks are labels joined with ", ".
    /// `Err` when one was withdrawn (the others are withdrawn too).
    pub async fn ask_all(&self, questions: Vec<LiveQuestion>) -> Result<Vec<String>, String> {
        futures_util::future::try_join_all(questions.into_iter().map(|q| async move {
            let answer = self.ask_one(q.clone()).await?;
            Ok::<_, String>(q.answer_label(&answer))
        }))
        .await
    }

    async fn ask_one(&self, mut q: LiveQuestion) -> Result<String, String> {
        let id = format!("q{:04}", self.next.fetch_add(1, Ordering::SeqCst) + 1);
        q.id = id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending
            .lock()
            .unwrap()
            .insert(id.clone(), (q.clone(), tx));
        self.bus.publish(
            types::QUESTION,
            serde_json::to_value(&q).unwrap_or_default(),
        );
        // Dropped unanswered (the turn was cancelled): the browser closes the picker.
        struct Withdraw<'a>(&'a QuestionBroker, String);
        impl Drop for Withdraw<'_> {
            fn drop(&mut self) {
                if self.0.pending.lock().unwrap().remove(&self.1).is_some() {
                    self.0.bus.publish(
                        types::QUESTION_RESOLVED,
                        json!({"id": self.1, "answer": null}),
                    );
                }
            }
        }
        let _withdraw = Withdraw(self, id);
        rx.await
            .map_err(|_| "The question was cancelled.".to_string())
    }

    /// `Answer`: false when the id isn't pending or the answer is empty.
    pub fn answer(&self, id: &str, answer: &str) -> bool {
        let text = answer.trim();
        if text.is_empty() {
            return false;
        }
        let text: String = if text.encode_utf16().count() > 4000 {
            let mut out = String::new();
            let mut n = 0;
            for c in text.chars() {
                n += c.len_utf16();
                if n > 4000 {
                    break;
                }
                out.push(c);
            }
            out
        } else {
            text.to_string()
        };
        let Some((_, tx)) = self.pending.lock().unwrap().remove(id) else {
            return false;
        };
        if tx.send(text.clone()).is_err() {
            return false;
        }
        self.bus
            .publish(types::QUESTION_RESOLVED, json!({"id": id, "answer": text}));
        true
    }

    /// `CancelAll`: withdraw everything still waiting (the web UI stopped).
    pub fn cancel_all(&self) {
        let all: Vec<String> = self.pending.lock().unwrap().keys().cloned().collect();
        for id in all {
            if self.pending.lock().unwrap().remove(&id).is_some() {
                self.bus
                    .publish(types::QUESTION_RESOLVED, json!({"id": id, "answer": null}));
            }
        }
    }
}

/// A session made again with another profile and/or agent mode (C# restarts the project's
/// worker with `--profile` / `--mode`), and the paths that profile and mode set.
pub struct Rebuilt {
    pub session: AgentSession,
    pub overlay: Option<ProfileOverlay>,
}

/// A chosen team (docs/design/TEAMS.md).
pub type TeamRef = Arc<orca_core::orchestration::teams::Team>;

/// Makes the session again for (profile, mode, team); the conversation is carried over.
pub type RebuildFn = Arc<
    dyn Fn(
            Option<String>,
            Option<String>,
            Option<TeamRef>,
        ) -> futures_util::future::BoxFuture<'static, Result<Rebuilt, String>>
        + Send
        + Sync,
>;

/// Makes the chat client for a config (`ServiceRegistration`'s client): a session started
/// without a model gets a new one once the settings page sets a model (D116).
pub type ClientFactory = Arc<dyn Fn(&OrcaConfig) -> OpenAiClient + Send + Sync>;

/// Puts the custom tools of a config into a session's registry again (TOOLS.md 3.4), after the
/// Tools tab changed them.
pub type ToolSyncFn = Arc<dyn Fn(&mut orca_core::agent::ToolRegistry, &OrcaConfig) + Send + Sync>;

/// What a turn says when no model is configured (D116).
pub const NO_MODEL_NOTICE: &str = "No model is configured yet. Open Settings, LLM Server: set the Base URL of your model server and its Models, then send the prompt again.";

/// What a native session can do beyond running turns.
#[derive(Default)]
pub struct NativeOptions {
    /// The OpenOrca home whose config.json settings changes are saved to (`None`: the default).
    pub config_home: Option<PathBuf>,
    /// The paths the session's profile and mode set (the settings page marks and refuses them).
    pub overlay: Option<ProfileOverlay>,
    /// ask_user questions go to the browser.
    pub questions: Option<Arc<QuestionBroker>>,
    /// Profile and mode switching (`None`: the C# primary session's answer, set where started).
    pub rebuild: Option<RebuildFn>,
    /// The session's sub-agents (agent tabs and bars).
    pub agents: Option<Arc<dyn AgentHost>>,
    /// Runs bridge turns (`None`: a new [`EngineHost`]; tests pass one with fakes).
    pub engines: Option<EngineHost>,
    /// Makes the client again when the session has no model and the settings now name one.
    pub client_factory: Option<ClientFactory>,
    /// Re-registers custom tools when the Tools tab changes them.
    pub tool_sync: Option<ToolSyncFn>,
}

#[derive(Default)]
struct Choice {
    profile: Option<String>,
    mode: Option<String>,
    team: Option<TeamRef>,
    /// Make the session again before the next turn.
    pending: bool,
}

/// Streams one turn onto the bus.
struct LiveObserver {
    bus: Arc<LiveEventBus>,
    started: HashMap<String, Instant>,
    status: Arc<Mutex<Option<LiveStatus>>>,
    /// What the turn is doing now: a `phase` event goes out whenever it changes.
    phase: orca_core::live::phase::PhaseTracker,
    /// The model the current request runs on, as its phases named it (the served one once the
    /// headers or the router said): it goes on each thinking block's first chunk.
    model: Option<String>,
}

impl LiveObserver {
    /// Tell the browser the phase when `changed` (before the event that caused it).
    fn phase_changed(&self, changed: bool) {
        if changed {
            self.bus.publish(types::PHASE, self.phase.to_json());
        }
    }
}

#[cfg(test)]
mod phase_tests {
    use super::*;
    use orca_core::live::phase::TurnPhase;

    /// The observer's callbacks as the browser sees them: a `phase` event at each change (and
    /// only then), ahead of the text or tool event that caused it.
    #[test]
    fn the_turn_is_published_as_phases() {
        let bus = Arc::new(LiveEventBus::new());
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let log = seen.clone();
        let _sub = bus.subscribe(move |ev| {
            let what = match ev.kind.as_str() {
                types::PHASE => format!("phase:{}", ev.data["label"].as_str().unwrap_or("?")),
                other => other.to_string(),
            };
            log.lock().unwrap().push(what);
        });
        let mut o = LiveObserver {
            bus: bus.clone(),
            started: HashMap::new(),
            status: Arc::new(Mutex::new(None)),
            phase: orca_core::live::phase::PhaseTracker::new(),
            model: None,
        };
        let call = ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            arguments: r#"{"command":"cargo test"}"#.into(),
        };
        o.on_phase(&TurnPhase::Sending {
            model: Some("qwen".into()),
        });
        o.on_phase(&TurnPhase::Loading {
            model: "flash".into(),
            card: Some("A".into()),
        });
        o.on_reasoning("hm");
        o.on_reasoning("mm");
        o.on_text("Hello");
        o.on_text(" there");
        o.on_tool_start(&call);
        o.on_tool_end(&call, &ToolResult::success("ok"));
        let seen = seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            [
                "phase:Sending to qwen",
                "phase:Loading flash onto card A",
                "phase:Thinking",
                types::THINKING_DELTA,
                types::THINKING_DELTA,
                "phase:Writing the reply",
                types::ASSISTANT_DELTA,
                types::ASSISTANT_DELTA,
                "phase:Running bash \u{b7} cargo test",
                types::TOOL_CALL,
                types::TOOL_RESULT,
                "phase:Working",
            ]
        );
        // A browser that connects now is replayed the current phase only.
        let phases = bus
            .current_turn_events()
            .into_iter()
            .filter(|e| e.kind == types::PHASE)
            .count();
        assert!(phases <= 1, "{phases}");
    }

    /// Each thinking block names the model its request runs on (the served one when the
    /// headers or the router said), on its first chunk only.
    #[test]
    fn a_thinking_block_names_its_model() {
        let bus = Arc::new(LiveEventBus::new());
        let seen = Arc::new(Mutex::new(Vec::<orca_core::live::LiveEvent>::new()));
        let log = seen.clone();
        let _sub = bus.subscribe(move |ev| {
            if ev.kind == types::THINKING_DELTA {
                log.lock().unwrap().push(ev.clone());
            }
        });
        let mut o = LiveObserver {
            bus: bus.clone(),
            started: HashMap::new(),
            status: Arc::new(Mutex::new(None)),
            phase: orca_core::live::phase::PhaseTracker::new(),
            model: None,
        };
        o.on_phase(&TurnPhase::Sending {
            model: Some("auto".into()),
        });
        o.on_phase(&TurnPhase::ReadingPrompt {
            model: Some("caveling2-mini".into()),
            prompt_tokens: None,
        });
        o.on_reasoning("hm");
        o.on_reasoning("mm");
        o.on_text("Hi");
        // The next request, after a switch.
        o.on_phase(&TurnPhase::Sending {
            model: Some("claude-opus-5-5".into()),
        });
        o.on_reasoning("again");
        let seen = seen.lock().unwrap().clone();
        let models: Vec<Option<&str>> = seen.iter().map(|e| e.data["model"].as_str()).collect();
        assert_eq!(
            models,
            [Some("caveling2-mini"), None, Some("claude-opus-5-5")]
        );
    }
}

/// Keep the status line for snapshots and send it to the browser.
fn publish_status(bus: &LiveEventBus, keep: &Mutex<Option<LiveStatus>>, status: LiveStatus) {
    let changed = keep.lock().unwrap().as_ref() != Some(&status);
    if changed {
        bus.publish(
            types::STATUS,
            serde_json::to_value(&status).unwrap_or_default(),
        );
        *keep.lock().unwrap() = Some(status);
    }
}

impl AgentObserver for LiveObserver {
    fn on_phase(&mut self, phase: &orca_core::live::phase::TurnPhase) {
        if let Some(m) = phase.model() {
            self.model = Some(m.to_string());
        }
        let changed = self.phase.set(phase.clone());
        self.phase_changed(changed);
    }

    fn on_text(&mut self, text: &str) {
        if !text.is_empty() {
            let changed = self.phase.text();
            self.phase_changed(changed);
            self.bus.publish_text(types::ASSISTANT_DELTA, text);
        }
    }

    fn on_reasoning(&mut self, text: &str) {
        if !text.is_empty() {
            let changed = self.phase.reasoning();
            self.phase_changed(changed);
            // A new thinking block names its model (once: the replay keeps it).
            let model = if changed { self.model.as_deref() } else { None };
            self.bus.publish_thinking(text, model);
        }
    }

    fn on_tool_start(&mut self, call: &ToolCall) {
        self.started.insert(call.id.clone(), Instant::now());
        let changed = self
            .phase
            .tool_started(&call.id, &call.name, &call.arguments);
        self.phase_changed(changed);
        self.bus.publish_tool_call(&call.name, &call.arguments);
    }

    fn on_tool_end(&mut self, call: &ToolCall, result: &ToolResult) {
        let ms = self
            .started
            .remove(&call.id)
            .map(|t| t.elapsed().as_millis() as i64);
        self.bus
            .publish_tool_result(&call.name, &result.content, result.is_error, ms);
        let changed = self.phase.tool_ended(&call.id);
        self.phase_changed(changed);
    }

    fn on_notice(&mut self, message: &str) {
        self.bus
            .publish(types::NOTICE, json!({"level": "warning", "text": message}));
    }

    fn on_reconnecting(&mut self, status: &str) {
        // A quiet line: the request is being sent again, nothing failed (yet).
        self.bus
            .publish(types::NOTICE, json!({"level": "info", "text": status}));
    }

    fn on_retract(&mut self, assistant: usize, reasoning: usize) {
        self.bus.publish_retract(assistant, reasoning);
    }

    fn on_status(&mut self, status: &LiveStatus) {
        publish_status(&self.bus, &self.status, status.clone());
    }
}

/// What the worker runs next, in arrival order.
enum Work {
    /// A prompt: its text and where it came from.
    Prompt(String, String),
    /// A chat slash command (`/clear`, `/compact`), run between turns; the result goes back
    /// to the caller.
    Command {
        name: String,
        args: String,
        reply: tokio::sync::oneshot::Sender<LiveCommandResult>,
    },
}

struct Queue {
    items: Mutex<(VecDeque<Work>, bool)>,
    ready: Condvar,
}

impl Queue {
    fn len(&self) -> usize {
        self.items.lock().unwrap().0.len()
    }

    /// The next prompt or command; `None` once closed.
    fn wait(&self) -> Option<Work> {
        let mut g = self.items.lock().unwrap();
        loop {
            if g.1 {
                return None;
            }
            if let Some(item) = g.0.pop_front() {
                return Some(item);
            }
            g = self.ready.wait(g).unwrap();
        }
    }
}

struct Shared {
    bus: Arc<LiveEventBus>,
    queue: Queue,
    /// The conversation as of the last turn boundary (the snapshot's history).
    history: Mutex<Vec<ChatMessage>>,
    permissions: Arc<PermissionBroker>,
    /// Set while a turn runs: sending on it cancels the turn.
    cancel: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    /// The session's config as the settings page sees and changes it; copied into the
    /// session before the next turn when `config_dirty`.
    config: Mutex<OrcaConfig>,
    config_dirty: AtomicBool,
    overlay: Mutex<Option<ProfileOverlay>>,
    /// The project's overridden settings (D157), applied over the global config and kept out
    /// of config.json.
    overrides: Mutex<std::collections::BTreeMap<String, serde_json::Value>>,
    config_home: Option<PathBuf>,
    settings_gate: tokio::sync::Mutex<()>,
    questions: Option<Arc<QuestionBroker>>,
    rebuild: Option<RebuildFn>,
    client_factory: Option<ClientFactory>,
    /// The Tools tab changed tool sets or custom tools: read them from config.json before the
    /// next turn.
    tools_dirty: AtomicBool,
    tool_sync: Option<ToolSyncFn>,
    choice: Mutex<Choice>,
    /// The bridge engines (`AttachEngines`): switched from the browser, held while a bridge
    /// turn runs.
    engines: tokio::sync::Mutex<EngineHost>,
    engine_view: SharedEngineView,
    /// The conversation's bridge engine and its CLI session (resumed on the next bridge turn).
    engine_ref: Mutex<EngineRef>,
    agents: Option<Arc<dyn AgentHost>>,
    /// Where the conversation is saved after each turn (restore tabs on launch).
    saved: Mutex<Option<Keep>>,
    /// The status line as last sent (context use, model, mode).
    status: Arc<Mutex<Option<LiveStatus>>>,
    /// The model picked in the chat for this session (`set_model`, as `/model <name>` in the
    /// CLI): applied before the next turn, never saved; `None` = the config's default.
    model_choice: Mutex<Option<String>>,
    /// Wakes the idle Lead when its background agents ask or finish (BACKGROUND-AGENTS.md).
    waker: Mutex<Option<Arc<LeadWaker>>>,
}

/// A kept conversation: its file, the restored messages the worker takes before the next
/// turn, and the chat notice where the restored part ends.
struct Keep {
    dir: PathBuf,
    id: String,
    pending: Option<Vec<ChatMessage>>,
    /// The notice, its level, and how many messages the restored part had.
    notice: Option<(String, bool, usize)>,
}

/// The Tools tab's settings (tool sets, model assignments, custom tools, the old lists) from
/// config.json into the session, its custom tools registered again (TOOLS.md).
fn reload_tools(session: &mut AgentSession, shared: &Shared) {
    let mut file = ConfigManager::new(shared.config_home.as_deref());
    if file.load().is_err() {
        return;
    }
    let f = &file.config;
    let copy = |c: &mut OrcaConfig| {
        c.tools.sets = f.tools.sets.clone();
        c.tools.default_set = f.tools.default_set.clone();
        c.tools.model_sets = f.tools.model_sets.clone();
        c.tools.custom = f.tools.custom.clone();
        c.permissions.disabled_tools = f.permissions.disabled_tools.clone();
        c.permissions.always_approve = f.permissions.always_approve.clone();
    };
    copy(&mut session.config);
    copy(&mut shared.config.lock().unwrap());
    if let Some(sync) = &shared.tool_sync {
        sync(&mut session.registry, &session.config);
    }
    // A system prompt this session built lists the tools: build it again (a custom one stays).
    let built = session
        .messages
        .first()
        .filter(|m| m.role == orca_core::client::Role::System)
        .and_then(|m| {
            session
                .prompt_builder
                .get_prompt_tool_mode(m.content.as_deref())
        })
        .is_some();
    if built {
        let prompt = session.default_system_prompt();
        session.set_system_prompt(prompt);
    }
}

impl Shared {
    /// The agent bars as the browser shows them (the engine's Lead bar and CLI bars added).
    fn agents(&self) -> Vec<LiveAgent> {
        let view = self.engine_view.lock().unwrap().clone();
        decorate_agents(
            self.agents.as_ref().map(|a| a.agents()),
            &view,
            self.bus.in_turn(),
        )
    }

    fn publish_agents(&self) {
        if self.bus.is_active() {
            self.bus
                .publish(types::AGENTS, json!({ "agents": self.agents() }));
        }
    }

    fn engine_id(&self) -> &'static str {
        self.engine_view.lock().unwrap().id
    }

    /// `SetEngineAsync`.
    async fn set_engine(&self, engine: &str) -> LiveEngineResult {
        let current = self.engine_id();
        let Some(id) = AgentEngines::normalize(Some(engine)) else {
            return engine_result(false, current, Some(&format!("Unknown engine '{engine}'.")));
        };
        if id == current {
            return engine_result(true, id, None);
        }
        if self.bus.in_turn() || self.queue.len() > 0 {
            return engine_result(
                false,
                current,
                Some("Wait for the current turn to finish, then switch engines."),
            );
        }
        let mut config = self.config.lock().unwrap().clone();
        let result = self.engines.lock().await.switch(id, &mut config).await;
        if !result.switched {
            let mut r = engine_result(
                false,
                current,
                Some(
                    result
                        .error
                        .as_deref()
                        .unwrap_or("The engine isn't available."),
                ),
            );
            r.auth = auth_of(id, result.readiness.as_ref());
            return r;
        }
        self.config.lock().unwrap().agent.engine = id.to_string();
        self.config_dirty.store(true, Ordering::SeqCst);
        *self.engine_ref.lock().unwrap() = EngineRef::default();
        self.engine_view.lock().unwrap().id = id;
        self.bus.publish(types::ENGINE, json!({ "engine": id }));
        self.publish_agents();
        engine_result(true, id, None)
    }

    fn publish_busy(&self) {
        self.bus.publish(
            types::BUSY,
            json!({"busy": self.bus.in_turn(), "queued": self.queue.len()}),
        );
    }
}

/// The headless session over the native agent loop.
pub struct AgentLiveSession {
    shared: Arc<Shared>,
    working_directory: String,
    mode: String,
    session_id: Option<String>,
    agents: Option<Arc<dyn AgentHost>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl AgentLiveSession {
    /// What the agent host's own `agents` events go through, so a bridge's Lead bar and CLI
    /// bars stay on them.
    pub fn agents_decorator(&self) -> crate::bridge::AgentsDecorator {
        crate::bridge::decorator(self.shared.engine_view.clone(), self.shared.bus.clone())
    }

    /// Start the worker for `session`; its approvals go to the browser.
    pub fn start(session: AgentSession, bus: Arc<LiveEventBus>, mode: &str) -> Arc<Self> {
        Self::start_with(session, bus, mode, NativeOptions::default())
    }

    /// [`Self::start`] with the session's sub-agents (agent tabs and bars).
    pub fn start_with_agents(
        session: AgentSession,
        bus: Arc<LiveEventBus>,
        mode: &str,
        agents: Option<Arc<dyn AgentHost>>,
    ) -> Arc<Self> {
        Self::start_with(
            session,
            bus,
            mode,
            NativeOptions {
                agents,
                ..Default::default()
            },
        )
    }

    /// [`Self::start`] with settings, questions and profile / mode switching.
    pub fn start_with(
        mut session: AgentSession,
        bus: Arc<LiveEventBus>,
        mode: &str,
        options: NativeOptions,
    ) -> Arc<Self> {
        let permissions = Arc::new(PermissionBroker::new(bus.clone()));
        // The browser answers the Lead's and foreground sub-agents' approvals.
        session.set_prompter(Box::new(BrowserPrompter(permissions.clone())));
        let engine_view: SharedEngineView = Arc::new(Mutex::new(EngineView {
            id: EngineHost::engine_id(&session.config),
            bars: Vec::new(),
        }));
        let mut engines = options.engines.unwrap_or_default();
        // A bridge that needs a login: the browser offers it (`AuthRequired`).
        let auth_bus = bus.clone();
        engines.on_auth_required(Arc::new(move |a| {
            auth_bus.publish(
                types::ENGINE_AUTH,
                json!({"engine": a.engine_id, "message": a.message, "loginCommand": a.login_command_line()}),
            );
        }));
        let agents = options.agents.clone();
        let shared = Arc::new(Shared {
            bus,
            queue: Queue {
                items: Mutex::new((VecDeque::new(), false)),
                ready: Condvar::new(),
            },
            history: Mutex::new(session.messages.clone()),
            permissions,
            cancel: Mutex::new(None),
            config: Mutex::new(session.config.clone()),
            config_dirty: AtomicBool::new(false),
            overlay: Mutex::new(options.overlay),
            overrides: Mutex::new(Default::default()),
            config_home: options.config_home,
            settings_gate: tokio::sync::Mutex::new(()),
            questions: options.questions,
            rebuild: options.rebuild,
            client_factory: options.client_factory,
            tools_dirty: AtomicBool::new(false),
            tool_sync: options.tool_sync,
            choice: Mutex::new(Choice::default()),
            engines: tokio::sync::Mutex::new(engines),
            engine_view,
            engine_ref: Mutex::new(EngineRef::default()),
            agents,
            saved: Mutex::new(None),
            status: Arc::new(Mutex::new(Some(session.live_status()))),
            model_choice: Mutex::new(None),
            waker: Mutex::new(None),
        });
        wire_lead_waker(&shared);
        // The bridge CLI's progress.js bars show with the agents.
        let weak = Arc::downgrade(&shared);
        if let Ok(engines) = shared.engines.try_lock() {
            engines.on_progress_changed(Arc::new(move |bars| {
                if let Some(shared) = weak.upgrade() {
                    shared.engine_view.lock().unwrap().bars = bars.to_vec();
                    shared.publish_agents();
                }
            }));
        }
        let working_directory = session.ctx.cwd.to_string_lossy().to_string();
        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("orca-webui-session".into())
            .spawn(move || worker_loop(session, worker))
            .expect("spawning the session thread");
        Arc::new(Self {
            shared,
            working_directory,
            mode: mode.into(),
            session_id: None,
            agents: options.agents,
            thread: Mutex::new(Some(thread)),
        })
    }

    /// The broker (the CLI denies everything still waiting when it stops).
    pub fn permissions(&self) -> &Arc<PermissionBroker> {
        &self.shared.permissions
    }

    /// The session's config as it is now (settings page changes included).
    pub fn config(&self) -> OrcaConfig {
        self.shared.config.lock().unwrap().clone()
    }
}

fn worker_loop(mut session: AgentSession, shared: Arc<Shared>) {
    // Background sub-agents (/agent, a message from an agent tab) keep running between turns.
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!("web UI session: no runtime: {e}");
            return;
        }
    };
    // A bridge selected at startup is checked first (`PrepareEngineAsync`): not usable, native
    // for now.
    rt.block_on(verify_engine(&mut session, &shared));
    // Router mode: the router's metadata for the model, once the router answers.
    rt.spawn(refresh_router_metadata(shared.clone()));
    let mut prepared = false;
    // Team mode (LAYOUTS-V2.md 9.1): entering it moves the session to the Lead's model.
    let mut team = TeamEntry::default();
    // The chosen team the session was last made with: (id, updated).
    let mut applied_team: Option<(String, i64)> = None;
    while let Some(work) = shared.queue.wait() {
        // A restored conversation (restore tabs on launch) becomes the model's context.
        let restored = shared
            .saved
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|k| k.pending.take());
        if let Some(messages) = restored {
            session.messages = messages;
            prepared = false;
        }
        // /clear needs no model: the rest of the preparation waits for the next turn.
        let work = match work {
            Work::Command { name, reply, .. } if name == "clear" => {
                let _ = reply.send(rt.block_on(clear_conversation(&mut session, &shared)));
                continue;
            }
            other => other,
        };
        let choice = {
            let mut c = shared.choice.lock().unwrap();
            let pending = std::mem::take(&mut c.pending);
            pending.then(|| (c.profile.clone(), c.mode.clone(), c.team.clone()))
        };
        if let (Some((profile, mode, chosen_team)), Some(rebuild)) =
            (choice, shared.rebuild.as_ref())
        {
            let team_key = chosen_team.as_ref().map(|t| (t.id.clone(), t.updated));
            match rt.block_on(rebuild(profile, mode, chosen_team)) {
                Ok(r) => {
                    // Another team (or the team saved again): Team mode moves to its Lead's
                    // model again.
                    if team_key != applied_team {
                        if applied_team.is_some() || team_key.is_some() {
                            team.reenter();
                        }
                        applied_team = team_key;
                    }
                    let mut next = r.session;
                    next.messages = std::mem::take(&mut session.messages);
                    next.prompter = session.prompter.take();
                    next.shared_prompter = session.shared_prompter.take();
                    session = next;
                    // The engine is the project's, not the profile's; so is its tool set.
                    session.config.agent.engine = shared.engine_id().to_string();
                    apply_overrides(&mut session.config, &shared.overrides.lock().unwrap());
                    session.config.project = shared.config.lock().unwrap().project.clone();
                    *shared.config.lock().unwrap() = session.config.clone();
                    *shared.overlay.lock().unwrap() = r.overlay;
                    shared.config_dirty.store(false, Ordering::SeqCst);
                    prepared = false;
                }
                Err(e) => shared
                    .bus
                    .publish(types::NOTICE, json!({"level": "error", "text": e})),
            }
        }
        if shared.config_dirty.swap(false, Ordering::SeqCst) {
            session.config = shared.config.lock().unwrap().clone();
        }
        if shared.tools_dirty.swap(false, Ordering::SeqCst) {
            reload_tools(&mut session, &shared);
        }
        // An Abhoth key saved after this session started (Settings > Connection, a key request
        // approved) goes with this turn: the session's client keeps the key it was made with.
        if let Some(factory) = &shared.client_factory {
            refresh_router_key(&mut session, &shared, factory);
        }
        // Started without a model (D116): the LLM Server settings apply once a model is set,
        // on this session's settings or in config.json (the settings page without a project).
        if session.active_model().is_none()
            && let Some(factory) = &shared.client_factory
        {
            if session.config.lm_studio.primary_model().is_none() {
                let mut file = ConfigManager::new(shared.config_home.as_deref());
                if file.load().is_ok() && file.config.lm_studio.primary_model().is_some() {
                    session.config.lm_studio = file.config.lm_studio.clone();
                    shared.config.lock().unwrap().lm_studio = file.config.lm_studio;
                }
            }
            // Router mode names the model; a session made while the router could not be asked
            // (the web host starts before the router in one container) asks it again.
            if !session.config.demo_mode
                && let Some((config, paths)) = rt.block_on(orca_core::router_mode::resolve_model(
                    &session.config,
                    &orca_core::router_mode::probe_client(),
                ))
            {
                session.config = config;
                {
                    let mut shared_config = shared.config.lock().unwrap();
                    let project = shared_config.project.clone();
                    *shared_config = session.config.clone();
                    shared_config.project = project.clone();
                    session.config.project = project;
                }
                // its values stay out of config.json when the session's settings are saved
                keep_out_of_config_json(&shared, paths);
            }
            if session.config.lm_studio.primary_model().is_some() {
                session.client = factory(&session.config);
            }
        }
        if !prepared {
            session.native_tools = session.resolve_native_tools();
            let system = session.default_system_prompt();
            session.set_system_prompt(system);
            prepared = true;
        }
        let picked = shared.model_choice.lock().unwrap().is_some();
        if team.enters(
            orca_core::agent::policies::is_team_lead(&session.config),
            picked,
        ) {
            enter_team_mode(&session, &shared, &rt);
        }
        apply_model_choice(&mut session, &shared, &rt);
        // The agents were wired with the client and settings the session started with; it may
        // have made a new client above (the router's model, a new key) or taken new settings.
        session.sync_agents();
        match work {
            Work::Prompt(text, source) => {
                rt.block_on(run_one(&mut session, &shared, &text, &source));
            }
            Work::Command { args, reply, .. } => {
                let _ = reply.send(rt.block_on(compact_conversation(&mut session, &shared, &args)));
                shared.publish_busy();
            }
        }
    }
}

/// `/clear`: a new conversation in this tab, as the CLI's `/clear` (history, the bridge's CLI
/// session and the system prompt start over). The old conversation stays saved under its id;
/// the tab saves to a new one from now on (returned, so the hub links the tab to it).
async fn clear_conversation(session: &mut AgentSession, shared: &Shared) -> LiveCommandResult {
    session.messages.clear();
    session.context_usage = Default::default();
    session.last_prompt_tokens = None;
    session.compactions = 0;
    session.last_compaction = None;
    session.compaction_notices.clear();
    let system = session.default_system_prompt();
    session.set_system_prompt(system);
    shared.engines.lock().await.reset().await;
    *shared.engine_ref.lock().unwrap() = EngineRef::default();
    *shared.history.lock().unwrap() = session.messages.clone();
    let id = shared.saved.lock().unwrap().as_mut().map(|k| {
        k.id = orca_core::session::new_session_id();
        k.pending = None;
        k.notice = None;
        k.id.clone()
    });
    shared
        .bus
        .publish(types::CLEARED, json!({ "sessionId": id }));
    publish_status(&shared.bus, &shared.status, session.live_status());
    LiveCommandResult::done(id)
}

/// A compaction notice's level, as the CLI colours them (`compaction_notice_markup`).
fn compaction_notice_level(notice: &str) -> &'static str {
    if notice.starts_with("Compacted") || notice.starts_with("Not enough") {
        "info"
    } else if notice.starts_with("Failed") {
        "error"
    } else {
        "warning"
    }
}

/// `/compact [instructions]`: summarise now with the CLI's and auto-compaction's compactor
/// ([`AgentSession::compact_now`]); its notices go to the chat and the context meter follows.
async fn compact_conversation(
    session: &mut AgentSession,
    shared: &Shared,
    args: &str,
) -> LiveCommandResult {
    let bus = &shared.bus;
    if session.active_model().is_none() {
        bus.publish(
            types::NOTICE,
            json!({"level": "error", "text": NO_MODEL_NOTICE}),
        );
        return LiveCommandResult::refused(NO_MODEL_NOTICE);
    }
    let extra = Some(args.trim()).filter(|a| !a.is_empty());
    let mut report = session.compact_now(extra).await;
    if report.notices.is_empty() {
        report.notices.push("Nothing to compact.".into());
    }
    for n in &report.notices {
        bus.publish(
            types::NOTICE,
            json!({"level": compaction_notice_level(n), "text": n}),
        );
    }
    *shared.history.lock().unwrap() = session.messages.clone();
    save_conversation(session, shared);
    publish_status(bus, &shared.status, session.live_status());
    LiveCommandResult::done(None)
}

/// Router paths over the session's config that config.json must not get when its settings are
/// saved (the router overlay).
fn keep_out_of_config_json(shared: &Shared, paths: Vec<String>) {
    let mut overlay = shared.overlay.lock().unwrap();
    match overlay.as_mut() {
        Some(o) => {
            for p in paths {
                if !o.paths.contains(&p) {
                    o.paths.push(p);
                }
            }
        }
        None => *overlay = Some(schema::ProfileOverlay::new(schema::ROUTER_OVERLAY, paths)),
    }
}

/// How often, and how many times, a session made while the router could not be asked asks
/// again for the model's metadata.
const ROUTER_RETRY: std::time::Duration = std::time::Duration::from_secs(10);
const ROUTER_TRIES: u32 = 90;

/// Router mode, a model named: the router's metadata for it (its context window above all) over
/// the session's settings, asked again until the router answers. The web host starts before the
/// router in the same process, so the first ask at start fails and the session kept
/// config.json's window (131072 where inkling2-mini serves 65536): the meter, the near-limit
/// colours and auto-compaction all read that, and a long conversation got the router's 400
/// `context_length_exceeded` before compacting. Applied to the session's config (the worker
/// copies it before the next turn), kept out of config.json, and the meter is updated now.
async fn refresh_router_metadata(shared: Arc<Shared>) {
    let http = orca_core::router_mode::probe_client();
    let mut tries = 0;
    while tries < ROUTER_TRIES {
        tries += 1;
        let config = shared.config.lock().unwrap().clone();
        if config.demo_mode
            || !config.lm_studio.is_router()
            || config.lm_studio.primary_model().is_none()
        {
            // (no model yet: the worker asks the router before the first turn)
            return;
        }
        let Some((next, paths)) = orca_core::router_mode::refresh(&config, &http).await else {
            // 1 s, 2 s, ... then every 10 s
            tokio::time::sleep(ROUTER_RETRY.min(std::time::Duration::from_secs(tries.into())))
                .await;
            continue;
        };
        if next == config {
            return;
        }
        {
            let mut current = shared.config.lock().unwrap();
            if *current != config {
                // changed meanwhile (a setting saved): ask again over the new one
                continue;
            }
            *current = next.clone();
        }
        keep_out_of_config_json(&shared, paths);
        shared.config_dirty.store(true, Ordering::SeqCst);
        let window = i64::from(next.context.context_window_size.max(0));
        let status = shared.status.lock().unwrap().clone();
        if let Some(mut status) = status
            && status.context_window > 0
            && status.context_window != window
        {
            tracing::info!(
                "router metadata for {}: context window {} -> {window}",
                next.lm_studio.primary_model().unwrap_or_default(),
                status.context_window
            );
            status.context_window = window;
            publish_status(&shared.bus, &shared.status, status);
        }
        return;
    }
}

/// When a session enters Team mode (LAYOUTS-V2.md 9.1): on each turn, whether its mode just
/// became Team. A session that starts in Team mode enters it on its first turn, unless a model
/// was already picked for it (a restored tab keeps its pick). A pick made in Team mode wins
/// until the session leaves Team mode; entering it again moves to the Lead's model again.
#[derive(Debug, Default)]
struct TeamEntry {
    /// None before the first turn.
    was_team: Option<bool>,
}

impl TeamEntry {
    /// The team changed: if the session is in Team mode, it enters it again on the next turn
    /// (the new Lead's model).
    fn reenter(&mut self) {
        if self.was_team == Some(true) {
            self.was_team = Some(false);
        }
    }

    fn enters(&mut self, is_team: bool, picked: bool) -> bool {
        let before = self.was_team.replace(is_team);
        is_team
            && match before {
                None => !picked,
                Some(was) => !was,
            }
    }
}

/// Move the session to the Lead's model (its alias resolved by the router) as a pick in the
/// chat would, and say so: "Team mode: Lead runs on claude-opus (default)". Nothing changes
/// outside router mode or when the router can't resolve it.
fn enter_team_mode(session: &AgentSession, shared: &Shared, rt: &tokio::runtime::Runtime) {
    if EngineHost::is_bridge(&session.config) {
        return;
    }
    let dir = shared
        .config_home
        .clone()
        .unwrap_or_else(orca_core::config::manager::default_config_dir);
    let name = orca_core::orchestration::team::lead_model_name(&session.config, &dir);
    let Some(lead) = rt.block_on(orca_core::router_mode::team_lead_model(
        &session.config,
        &name,
    )) else {
        return;
    };
    *shared.model_choice.lock().unwrap() = Some(lead.model.clone());
    let mut status = shared.status.lock().unwrap().clone().unwrap_or_default();
    status.model = Some(lead.model.clone());
    publish_status(&shared.bus, &shared.status, status);
    shared.bus.publish(
        types::NOTICE,
        json!({"level": "info", "text": lead.notice()}),
    );
}

/// The model picked in the chat (`set_model`) onto the session, as `/model <name>` does in the
/// CLI: `lmStudio.models` and the request's model for this session only (config.json keeps the
/// default). In router mode the router's metadata for that model (its context window, ...) is
/// read again (a cached read-only GET: nothing is loaded; the next request does that). `None`
/// after a pick goes back to the session's own settings.
fn apply_model_choice(session: &mut AgentSession, shared: &Shared, rt: &tokio::runtime::Runtime) {
    let chosen = shared.model_choice.lock().unwrap().clone();
    let Some(model) = chosen else {
        if session.primary_model_override.take().is_some() {
            session.config = shared.config.lock().unwrap().clone();
            session.client.settings_mut().default_model =
                session.config.lm_studio.primary_model().map(str::to_string);
        }
        return;
    };
    if session.primary_model_override.as_deref() == Some(model.as_str())
        && session.config.lm_studio.primary_model() == Some(model.as_str())
    {
        return;
    }
    session.config.lm_studio.models = vec![model.clone()];
    if !session.config.demo_mode && session.config.lm_studio.is_router() {
        let mut manager = ConfigManager::new(None);
        manager.config = session.config.clone();
        for n in rt.block_on(orca_core::router_mode::apply(
            &mut manager,
            &orca_core::router_mode::probe_client(),
        )) {
            tracing::info!("{n}");
        }
        let project = session.config.project.clone();
        session.config = manager.config;
        session.config.project = project;
    }
    session.primary_model_override = Some(model.clone());
    session.client.settings_mut().default_model = Some(model);
}

/// The model the status line names for `choice` before the next turn runs: the pick, else the
/// config's default.
fn chosen_or_default(choice: Option<&str>, config: &OrcaConfig) -> Option<String> {
    choice
        .map(str::to_string)
        .or_else(|| config.lm_studio.primary_model().map(str::to_string))
}

/// Router mode: the key in config.json when it is not the session's (saved since the session
/// started) and the project does not set its own, and a client made again when its key is not
/// the session's. A key that is not an Abhoth key stays out, as router mode keeps it out at start.
fn refresh_router_key(session: &mut AgentSession, shared: &Shared, factory: &ClientFactory) {
    if session.config.demo_mode || !session.config.lm_studio.is_router() {
        return;
    }
    let pinned = shared
        .overrides
        .lock()
        .unwrap()
        .keys()
        .any(|k| k == "lmStudio.apiKey" || k == "lmStudio.apiKeyEnv");
    if !pinned {
        let mut file = ConfigManager::new(shared.config_home.as_deref());
        if file.load().is_ok()
            && let Some((key, env)) =
                saved_router_key(&session.config.lm_studio, &file.config.lm_studio)
        {
            tracing::info!("router key changed in the settings: this session uses the new one");
            session.config.lm_studio.api_key = key.clone();
            session.config.lm_studio.api_key_env = env.clone();
            let mut c = shared.config.lock().unwrap();
            c.lm_studio.api_key = key;
            c.lm_studio.api_key_env = env;
        }
    }
    if session.config.lm_studio.primary_model().is_some()
        && session.client.settings().api_key != session.config.lm_studio.resolve_api_key()
    {
        session.client = factory(&session.config);
    }
}

/// The key (and key variable) `file` has for the router `session` uses, when it differs from
/// the session's and may go to the router (an Abhoth key, or none).
pub fn saved_router_key(
    session: &orca_core::config::LmStudioConfig,
    file: &orca_core::config::LmStudioConfig,
) -> Option<(String, Option<String>)> {
    let same_router = file.is_router()
        && orca_core::router_mode::root_of(&file.base_url)
            == orca_core::router_mode::root_of(&session.base_url);
    if !same_router || (file.api_key == session.api_key && file.api_key_env == session.api_key_env)
    {
        return None;
    }
    let key = file.resolve_api_key();
    if !key.trim().is_empty() && !orca_core::router_mode::is_router_key(&key) {
        return None;
    }
    Some((file.api_key.clone(), file.api_key_env.clone()))
}

/// A project's overridden settings (D157) over a session's config; a value the schema refuses
/// is skipped (the page shows the stored value and the error when it is set).
fn apply_overrides(
    config: &mut OrcaConfig,
    overrides: &std::collections::BTreeMap<String, serde_json::Value>,
) {
    for (k, v) in overrides {
        let c = schema::apply(config, k, Some(v), false, None);
        if !c.ok {
            tracing::warn!("project override {k}: {}", c.error.unwrap_or_default());
        }
    }
}

async fn verify_engine(session: &mut AgentSession, shared: &Shared) {
    let wanted = EngineHost::engine_id(&session.config);
    let readiness = shared
        .engines
        .lock()
        .await
        .verify_selected(&mut session.config)
        .await;
    let Some(r) = readiness.filter(|r| !r.is_ready()) else {
        return;
    };
    tracing::warn!("{} (using the native engine for now)", r.message);
    shared.config.lock().unwrap().agent.engine = session.config.agent.engine.clone();
    shared.engine_view.lock().unwrap().id = EngineHost::engine_id(&session.config);
    shared.bus.publish(
        types::NOTICE,
        json!({"level": "warning", "text": format!("{} Using the native engine for now; pick {} again to retry.", r.message, AgentEngines::display_name_of(wanted))}),
    );
}

/// A turn on the bridge (`EngineHost.RunTurnAsync`): the user's message joins the session, the
/// CLI runs the turn, its events go on the bus. Cancelling interrupts the CLI and waits for it.
async fn run_bridge(
    session: &mut AgentSession,
    shared: &Shared,
    text: &str,
    rx: tokio::sync::oneshot::Receiver<()>,
) -> (&'static str, Option<&'static str>) {
    session.messages.push(ChatMessage::user(text));
    let mut conversation = session.conversation();
    {
        let r = shared.engine_ref.lock().unwrap();
        conversation.engine_id = r.engine.clone();
        conversation.engine_session_id = r.engine_session_id.clone();
    }
    let host_tools = orca_core::engines::print::host_tools(Some(&session.registry));
    let config = session.config.clone();
    let cwd = session.ctx.cwd.clone();
    let cancel = CancelToken::new();
    let mut view = LiveBridgeView::new(shared.bus.clone(), EngineHost::footer_label(&config));
    let result = {
        let mut engines = shared.engines.lock().await;
        let mut sink = SessionBridgeSink::new(session, &mut view);
        let mut turn = Box::pin(engines.run_bridge_turn(
            BridgeTurnRequest {
                config: &config,
                cwd: &cwd,
                conversation: &mut conversation,
                session_id: None,
                host_tools,
                sink: &mut sink,
                mode: AgentTurnMode::Normal,
            },
            &cancel,
        ));
        let r = tokio::select! {
            r = &mut turn => r,
            _ = rx => { cancel.cancel(); (&mut turn).await }
        };
        drop(turn);
        r
    };
    *shared.engine_ref.lock().unwrap() = EngineRef {
        engine: conversation.engine_id.clone(),
        engine_session_id: conversation.engine_session_id.clone(),
    };
    session.set_conversation(conversation);
    match result {
        Ok(()) => ("done", None),
        // C# prints this in its console only; the browser is told too (D103).
        Err(EngineError::Unavailable(m)) => {
            shared.bus.publish(
                types::NOTICE,
                json!({"level": "error", "text": format!("\u{2717} {m}")}),
            );
            ("done", Some(reasons::UNAVAILABLE))
        }
        Err(EngineError::Cancelled) => ("cancelled", None),
        Err(EngineError::Failed(m)) => {
            shared.bus.publish(
                types::NOTICE,
                json!({"level": "error", "text": format!("Error: {m}")}),
            );
            ("error", Some(reasons::FAILED))
        }
    }
}

/// Save the conversation where [`LiveSession::keep_saved`] said (when `session.autoSave` is on
/// and there is more than the system prompt). A failure is logged; the turn goes on.
fn save_conversation(session: &AgentSession, shared: &Shared) {
    let target = shared
        .saved
        .lock()
        .unwrap()
        .as_ref()
        .map(|k| (k.dir.clone(), k.id.clone()));
    let Some((dir, id)) = target else { return };
    if !session.config.session.auto_save || !session.messages.iter().any(|m| m.role != Role::System)
    {
        return;
    }
    let engine = shared.engine_ref.lock().unwrap().clone();
    if let Err(e) =
        SessionManager::with_dir(dir).save_in(&session.messages, &id, &engine, &session.ctx.cwd)
    {
        tracing::warn!("web UI session: could not save session {id}: {e}");
    }
}

/// A native turn's `turnEnd` outcome and reason (`orca_core::live::reasons`).
fn native_turn_end(r: &Result<TurnEnd, AgentError>) -> (&'static str, Option<&'static str>) {
    match r {
        Ok(TurnEnd::Done) => ("done", None),
        Ok(TurnEnd::IterationLimit) => ("done", Some(reasons::ITERATION_LIMIT)),
        Err(AgentError::Chat(e)) => ("error", Some(e.turn_reason())),
    }
}

/// The idle Lead is woken when its background agents ask a question or finish: a short turn
/// of its own (source "wake"), debounced and capped ([`LeadWaker`]).
fn wire_lead_waker(shared: &Arc<Shared>) {
    let Some(agents) = shared.agents.clone() else {
        return;
    };
    let idle = Arc::downgrade(shared);
    let news = Arc::downgrade(shared);
    let wake = Arc::downgrade(shared);
    let capped = Arc::downgrade(shared);
    let waker = LeadWaker::new(
        background::WAKE_DEBOUNCE,
        background::MAX_LEAD_WAKES,
        None,
        WakerHooks {
            is_idle: Box::new(move || {
                idle.upgrade()
                    .is_some_and(|s| !s.bus.in_turn() && s.queue.len() == 0)
            }),
            news: Box::new(move || {
                news.upgrade()
                    .and_then(|s| s.agents.as_ref().and_then(|a| a.lead_wake_reason()))
            }),
            wake: Box::new(move |reason: String| {
                let Some(s) = wake.upgrade() else { return };
                {
                    let mut g = s.queue.items.lock().unwrap();
                    if g.1 {
                        return;
                    }
                    g.0.push_back(Work::Prompt(reason, WAKE_SOURCE.into()));
                }
                s.queue.ready.notify_one();
                s.publish_busy();
            }),
            capped: Box::new(move |max: u32| {
                if let Some(s) = capped.upgrade() {
                    s.bus.publish(
                        types::NOTICE,
                        json!({"level": "info", "text": format!("Background agents have news for the Lead. It was woken {max} times since your last message, so it reads the rest with your next one.")}),
                    );
                }
            }),
        },
    );
    let poke = Arc::downgrade(&waker);
    agents.set_lead_wake(Some(Arc::new(move || {
        if let Some(w) = poke.upgrade() {
            w.poke();
        }
    })));
    *shared.waker.lock().unwrap() = Some(waker);
}

/// The source of a wake turn's prompt (the chat shows it as the Lead's own turn).
pub const WAKE_SOURCE: &str = "wake";

async fn run_one(session: &mut AgentSession, shared: &Shared, text: &str, source: &str) {
    let waker = shared.waker.lock().unwrap().clone();
    // A wake turn runs only while there is still news for it (a user turn may have taken it).
    let (text, shown) = if source == WAKE_SOURCE {
        let Some(reason) = shared.agents.as_ref().and_then(|a| a.lead_wake_reason()) else {
            shared.publish_busy();
            return;
        };
        let _ = text;
        (
            background::wake_message(&reason),
            background::wake_label(&reason),
        )
    } else {
        if let Some(w) = &waker {
            w.user_turn();
        }
        (text.to_string(), text.to_string())
    };
    run_turn_of(session, shared, &text, &shown, source).await;
    if let Some(w) = &waker {
        w.turn_ended();
    }
}

/// One turn: `text` goes to the model, `shown` is the chat's line for it.
async fn run_turn_of(
    session: &mut AgentSession,
    shared: &Shared,
    text: &str,
    shown: &str,
    source: &str,
) {
    let bus = shared.bus.clone();
    if crate::drain::is_draining() {
        // A prompt queued before the restart began: not started (drain.rs).
        bus.publish(
            types::NOTICE,
            json!({"level": "warning", "text": crate::drain::REFUSED}),
        );
        shared.publish_busy();
        return;
    }
    let _running = crate::drain::turn_started(bus.clone());
    *shared.history.lock().unwrap() = session.messages.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    *shared.cancel.lock().unwrap() = Some(tx);
    // The web UI: a turn starts here, history before it is complete.
    bus.publish_turn_start(session.messages.len() as i64, source);
    bus.publish(types::USER, json!({"text": shown, "source": source}));
    shared.publish_busy();
    let tokens_before = session.total_output_tokens;
    let started = Instant::now();
    let mut observer = LiveObserver {
        bus: bus.clone(),
        started: HashMap::new(),
        status: shared.status.clone(),
        phase: orca_core::live::phase::PhaseTracker::new(),
        model: None,
    };
    // The model, mode and window this turn runs with (a profile or mode change applies now).
    publish_status(&bus, &shared.status, session.live_status());
    let bridge = EngineHost::is_bridge(&session.config);
    let (outcome, reason) = if bridge {
        // The bridge's CLI runs the turn: the Lead's agent inbox goes before the prompt.
        let text = match session
            .orchestrator
            .as_ref()
            .and_then(|o| o.take_lead_inbox_block())
        {
            Some(block) if text.starts_with(background::WAKE_PREFIX) => {
                format!("{block}\n\n{text}")
            }
            Some(block) => format!("{block}\n\n{}\n{text}", background::USER_MESSAGE_MARK),
            None => text.to_string(),
        };
        run_bridge(session, shared, &text, rx).await
    } else if session.active_model().is_none() {
        bus.publish(
            types::NOTICE,
            json!({"level": "error", "text": NO_MODEL_NOTICE}),
        );
        ("error", Some(reasons::NO_MODEL))
    } else {
        tokio::select! {
        r = session.run_turn(text, &mut observer) => {
            if let Err(e) = &r {
                bus.publish(types::NOTICE, json!({"level": "error", "text": format!("Error: {e}")}));
            }
            native_turn_end(&r)
        },
        _ = rx => ("cancelled", None),
        }
    };
    if outcome == "cancelled" && !bridge {
        session.close_dangling_tool_calls();
    }
    shared.cancel.lock().unwrap().take();
    *shared.history.lock().unwrap() = session.messages.clone();
    save_conversation(session, shared);
    publish_status(&bus, &shared.status, session.live_status());
    bus.publish_turn_end_with(
        started.elapsed().as_millis() as i64,
        session.total_output_tokens - tokens_before,
        outcome,
        reason,
    );
    shared.publish_busy();
}

#[async_trait]
impl LiveSession for AgentLiveSession {
    fn bus(&self) -> Arc<LiveEventBus> {
        self.shared.bus.clone()
    }

    fn working_directory(&self) -> String {
        self.working_directory.clone()
    }

    fn mode(&self) -> String {
        self.mode.clone()
    }

    async fn get_snapshot(&self) -> Result<LiveSnapshot, String> {
        let bus = &self.shared.bus;
        let (turn, seq, base, in_turn) = bus.capture_turn();
        let messages = self.shared.history.lock().unwrap().clone();
        let up_to = if in_turn && base >= 0 {
            (base as usize).min(messages.len())
        } else {
            messages.len()
        };
        let (session_id, notice) = match self.shared.saved.lock().unwrap().as_ref() {
            Some(k) => (Some(k.id.clone()), k.notice.clone()),
            None => (self.session_id.clone(), None),
        };
        let model = {
            let config = self.shared.config.lock().unwrap();
            let choice = self.shared.model_choice.lock().unwrap().clone();
            chosen_or_default(choice.as_deref(), &config)
        };
        Ok(LiveSnapshot {
            session_id,
            title: None,
            working_directory: self.working_directory.clone(),
            mode: self.mode.clone(),
            model,
            busy: in_turn,
            queued: self.shared.queue.len() as i32,
            last_seq: seq,
            history: with_notice(&messages[..up_to], notice),
            current_turn: if in_turn { turn } else { Vec::new() },
            agents: self.shared.agents(),
            slots: None,
            pending_permissions: self.shared.permissions.pending(),
            engine: Some(self.shared.engine_id().into()),
            pending_questions: Some(
                self.shared
                    .questions
                    .as_ref()
                    .map(|q| q.pending())
                    .unwrap_or_default(),
            ),
            status: self.shared.status.lock().unwrap().clone(),
        })
    }

    async fn submit_prompt(&self, text: &str, source: &str) -> Option<String> {
        if text.trim().is_empty() {
            return Some("Empty prompt.".into());
        }
        if crate::drain::is_draining() {
            return Some(crate::drain::REFUSED.into());
        }
        let n = utf16_len(text);
        if n > MAX_PROMPT_CHARS {
            return Some(format!(
                "Prompt too long ({} characters; the limit is {}).",
                group_thousands(n),
                group_thousands(MAX_PROMPT_CHARS)
            ));
        }
        {
            let mut g = self.shared.queue.items.lock().unwrap();
            if g.1 {
                return Some("This session has stopped.".into());
            }
            g.0.push_back(Work::Prompt(text.trim().to_string(), source.to_string()));
        }
        self.shared.queue.ready.notify_one();
        self.shared.publish_busy();
        None
    }

    async fn cancel(&self) -> bool {
        let tx = self.shared.cancel.lock().unwrap().take();
        match tx {
            Some(tx) => {
                // The agents the Lead started stop with it (their runs end with its turn).
                if let Some(a) = &self.agents {
                    let n = a.cancel_lead_agents();
                    if n > 0 {
                        tracing::info!("Stopping the Lead's turn cancelled {n} agent(s)");
                    }
                }
                // A turn waiting for an approval is blocked in it: deny, then stop the turn.
                self.shared.permissions.deny_all();
                if let Some(q) = &self.shared.questions {
                    q.cancel_all();
                }
                tx.send(()).is_ok()
            }
            None => false,
        }
    }

    async fn resolve_permission(&self, id: &str, decision: &str) -> bool {
        self.shared.permissions.resolve(id, decision)
    }

    async fn run_command(&self, name: &str, args: &str) -> LiveCommandResult {
        let name = name.trim().trim_start_matches('/').to_lowercase();
        if !SERVER_COMMANDS.contains(&name.as_str()) {
            return LiveCommandResult::refused(&format!("Unknown command /{name}."));
        }
        if crate::drain::is_draining() {
            return LiveCommandResult::refused(crate::drain::REFUSED);
        }
        if name == "compact" && EngineHost::is_bridge(&self.shared.config.lock().unwrap()) {
            return LiveCommandResult::refused(
                "Turns run on a bridge engine (Claude Code, Codex), which keeps its own context: /compact works on the native engine.",
            );
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        {
            let mut g = self.shared.queue.items.lock().unwrap();
            if g.1 {
                return LiveCommandResult::refused("This session has stopped.");
            }
            if self.shared.bus.in_turn() || !g.0.is_empty() {
                return LiveCommandResult::refused(&format!(
                    "A turn is running: /{name} when it has finished (or stop it first)."
                ));
            }
            g.0.push_back(Work::Command {
                name,
                args: args.to_string(),
                reply: tx,
            });
        }
        self.shared.queue.ready.notify_one();
        rx.await
            .unwrap_or_else(|_| LiveCommandResult::refused("This session has stopped."))
    }

    async fn set_engine(&self, engine: &str) -> LiveEngineResult {
        self.shared.set_engine(engine).await
    }

    /// `SetPreferredEngine`: the project's saved engine, switched to as soon as the session is
    /// idle (a failed login check stays native).
    fn set_preferred_engine(&self, engine: Option<&str>) {
        let Some(id) = engine.and_then(|e| AgentEngines::normalize(Some(e))) else {
            return;
        };
        if id == self.shared.engine_id() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let shared = self.shared.clone();
        handle.spawn(async move {
            for _ in 0..600 {
                if !shared.bus.in_turn() && shared.queue.len() == 0 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
            shared.set_engine(id).await;
        });
    }

    async fn answer_question(&self, id: &str, answer: &str) -> bool {
        self.shared
            .questions
            .as_ref()
            .is_some_and(|q| q.answer(id, answer))
    }

    async fn get_settings(&self) -> Option<serde_json::Value> {
        let config = self.shared.config.lock().unwrap().clone();
        let overlay = self.shared.overlay.lock().unwrap().clone();
        let mut d = schema::describe(&config, overlay.as_ref());
        d["configFile"] = json!(
            ConfigManager::new(self.shared.config_home.as_deref())
                .file_path()
                .to_string_lossy()
        );
        Some(d)
    }

    async fn lm_studio(&self) -> Option<orca_core::config::LmStudioConfig> {
        Some(self.shared.config.lock().unwrap().lm_studio.clone())
    }

    /// `SetSettingAsync`: applied to the session's config (live settings take effect with the
    /// next turn) and saved to config.json as /config saves it.
    async fn set_setting(
        &self,
        key: &str,
        value: Option<serde_json::Value>,
        reset: bool,
    ) -> SettingChange {
        let _gate = self.shared.settings_gate.lock().await;
        let overlay = self.shared.overlay.lock().unwrap().clone();
        let (change, config) = {
            let mut config = self.shared.config.lock().unwrap();
            let c = schema::apply(&mut config, key, value.as_ref(), reset, overlay.as_ref());
            (c, config.clone())
        };
        let mut change = crate::settings::from_core(change);
        if change.ok {
            self.shared.config_dirty.store(true, Ordering::SeqCst);
            let mut manager = ConfigManager::new(self.shared.config_home.as_deref());
            // The file as it is (what the overridden paths are restored from).
            let _ = manager.load();
            let mut keep = overlay.map(|o| o.paths).unwrap_or_default();
            keep.extend(self.shared.overrides.lock().unwrap().keys().cloned());
            manager.adopt(config, keep);
            if let Err(e) = manager.save() {
                change = SettingChange::failed(key, &e.to_string());
            }
        }
        change
    }

    async fn set_profile(&self, profile: Option<&str>) -> LiveEngineResult {
        if self.shared.rebuild.is_none() {
            return engine_result(
                false,
                "",
                Some(
                    "This session's profile is set where it was started (--profile, or /profile in its terminal).",
                ),
            );
        }
        let mut c = self.shared.choice.lock().unwrap();
        if self.shared.bus.in_turn() || self.shared.queue.len() > 0 {
            return engine_result(
                false,
                c.profile.as_deref().unwrap_or(""),
                Some("A turn is running: switch the profile when it ends."),
            );
        }
        c.profile = profile.map(str::to_string);
        c.pending = true;
        engine_result(true, profile.unwrap_or(""), None)
    }

    fn set_preferred_profile(&self, profile: Option<&str>) {
        let mut c = self.shared.choice.lock().unwrap();
        if c.profile.as_deref() != profile {
            c.profile = profile.map(str::to_string);
            c.pending = self.shared.rebuild.is_some();
        }
    }

    async fn set_mode(&self, mode: Option<&str>) -> LiveEngineResult {
        if self.shared.rebuild.is_none() {
            return engine_result(
                false,
                "",
                Some("This session's mode is set where it was started (--mode)."),
            );
        }
        let mut c = self.shared.choice.lock().unwrap();
        if self.shared.bus.in_turn() || self.shared.queue.len() > 0 {
            return engine_result(
                false,
                c.mode.as_deref().unwrap_or(""),
                Some("A turn is running: change the mode when it ends."),
            );
        }
        c.mode = mode.map(str::to_string);
        c.pending = true;
        engine_result(true, mode.unwrap_or(""), None)
    }

    async fn set_model(&self, model: Option<&str>) -> LiveEngineResult {
        let model = model.map(str::trim).filter(|m| !m.is_empty());
        let config = self.shared.config.lock().unwrap().clone();
        if EngineHost::is_bridge(&config) {
            return engine_result(
                false,
                "",
                Some(
                    "Turns run on a bridge engine (Claude Code, Codex), which uses its own model.",
                ),
            );
        }
        *self.shared.model_choice.lock().unwrap() = model.map(str::to_string);
        // The strip names it now; the next turn's status says what answered.
        let mut status = self
            .shared
            .status
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_default();
        status.model = chosen_or_default(model, &config);
        publish_status(&self.shared.bus, &self.shared.status, status);
        engine_result(true, model.unwrap_or(""), None)
    }

    fn reload_tools(&self) {
        self.shared.tools_dirty.store(true, Ordering::SeqCst);
    }

    fn set_project_tool_set(&self, set: Option<&str>) {
        self.shared.config.lock().unwrap().project.tool_set =
            set.filter(|s| !s.is_empty()).map(str::to_string);
        self.shared.config_dirty.store(true, Ordering::SeqCst);
    }

    fn set_preferred_mode(&self, mode: Option<&str>) {
        let mut c = self.shared.choice.lock().unwrap();
        if c.mode.as_deref() != mode {
            c.mode = mode.map(str::to_string);
            c.pending = self.shared.rebuild.is_some();
        }
    }

    async fn set_team(&self, team: Option<TeamRef>) -> LiveEngineResult {
        let id = team.as_ref().map(|t| t.id.clone()).unwrap_or_default();
        if self.shared.rebuild.is_none() {
            return engine_result(
                false,
                "",
                Some("This session's team is set where it was started."),
            );
        }
        let mut c = self.shared.choice.lock().unwrap();
        if self.shared.bus.in_turn() || self.shared.queue.len() > 0 {
            return engine_result(
                false,
                c.team.as_ref().map(|t| t.id.as_str()).unwrap_or(""),
                Some("A turn is running: change the team when it ends."),
            );
        }
        if c.team != team {
            c.team = team;
            c.pending = true;
        }
        engine_result(true, &id, None)
    }

    fn set_preferred_team(&self, team: Option<TeamRef>) {
        let mut c = self.shared.choice.lock().unwrap();
        if c.team != team {
            c.team = team;
            c.pending = self.shared.rebuild.is_some();
        }
    }

    fn set_overrides(&self, next: std::collections::BTreeMap<String, serde_json::Value>) {
        let prev = std::mem::replace(&mut *self.shared.overrides.lock().unwrap(), next.clone());
        let mut file = ConfigManager::new(self.shared.config_home.as_deref());
        let _ = file.load();
        let overlay = self.shared.overlay.lock().unwrap().clone();
        let mut rebuild = false;
        {
            let mut config = self.shared.config.lock().unwrap();
            for k in prev.keys().filter(|k| !next.contains_key(*k)) {
                // A key the profile sets gets the profile's value back when the session is
                // made again; the rest take config.json's.
                if overlay.as_ref().is_some_and(|o| o.covers(k)) {
                    rebuild = true;
                } else if let Some(v) = schema::value_of(&file.config, k) {
                    let _ = schema::apply(&mut config, k, Some(&v), false, None);
                }
            }
            apply_overrides(&mut config, &next);
        }
        if rebuild && self.shared.rebuild.is_some() {
            self.shared.choice.lock().unwrap().pending = true;
        }
        self.shared.config_dirty.store(true, Ordering::SeqCst);
    }

    fn keep_saved(&self, saved: SavedSession) {
        let mut pending = None;
        let mut restored_len = 0;
        if let Some(data) = &saved.restored {
            let messages = orca_core::session::session_to_messages(data);
            restored_len = messages.iter().filter(|m| m.role != Role::System).count();
            *self.shared.history.lock().unwrap() = messages.clone();
            *self.shared.engine_ref.lock().unwrap() = EngineRef::of(data);
            pending = Some(messages);
        }
        *self.shared.saved.lock().unwrap() = Some(Keep {
            dir: saved.dir,
            id: saved.id,
            pending,
            notice: saved.notice.map(|n| (n, saved.warn, restored_len)),
        });
    }

    async fn get_agent_transcript(&self, agent_id: &str) -> Option<LiveAgentTranscript> {
        self.agents.as_ref()?.transcript(agent_id).await
    }

    async fn send_agent_message(&self, agent_id: &str, text: &str) -> LiveAgentMessageResult {
        match &self.agents {
            Some(a) => a.send_message(agent_id, text).await,
            None => LiveAgentMessageResult::new(
                false,
                "notFound",
                Some("This session has no sub-agents."),
            ),
        }
    }

    async fn cancel_agent(&self, agent_id: &str) -> bool {
        match &self.agents {
            Some(a) => {
                let cancelled = a.cancel(agent_id).await;
                // An agent waiting for an approval is blocked in it: deny, so it sees the stop.
                if cancelled {
                    self.shared.permissions.deny_agent(agent_id);
                }
                cancelled
            }
            None => false,
        }
    }

    async fn shutdown(&self) {
        {
            let mut g = self.shared.queue.items.lock().unwrap();
            g.1 = true;
            g.0.clear();
        }
        self.shared.queue.ready.notify_all();
        self.cancel().await;
        self.shared.permissions.deny_all();
        if let Some(q) = &self.shared.questions {
            q.cancel_all();
        }
        let handle = self.thread.lock().unwrap().take();
        if let Some(h) = handle {
            let _ = tokio::task::spawn_blocking(move || h.join()).await;
        }
    }
}

/// [`to_transcript`] with the restore notice (`text`, warning, restored messages after the
/// system prompt) after the restored part, as a "notice" item (`isError`: a warning).
fn with_notice(
    messages: &[ChatMessage],
    notice: Option<(String, bool, usize)>,
) -> Vec<LiveTranscriptItem> {
    let Some((text, warn, at)) = notice else {
        return to_transcript(messages);
    };
    // Counted without the system prompt, which the worker may add in front.
    let lead = messages
        .iter()
        .take_while(|m| m.role == Role::System)
        .count();
    let at = (lead + at).min(messages.len());
    let mut items = to_transcript(&messages[..at]);
    items.push(LiveTranscriptItem {
        kind: "notice".into(),
        text: Some(text),
        tool_id: None,
        tool_name: None,
        args: None,
        result: None,
        is_error: warn,
    });
    items.extend(to_transcript(&messages[at..]));
    items
}

/// The finished conversation as transcript items (tool calls paired with their results).
pub fn to_transcript(messages: &[ChatMessage]) -> Vec<LiveTranscriptItem> {
    let item = |kind: &str, text: Option<String>| LiveTranscriptItem {
        kind: kind.into(),
        text,
        tool_id: None,
        tool_name: None,
        args: None,
        result: None,
        is_error: false,
    };
    let mut items: Vec<LiveTranscriptItem> = Vec::new();
    let mut tool_index: HashMap<String, usize> = HashMap::new();
    for m in messages {
        let text = m.content.clone().unwrap_or_default();
        match m.role {
            Role::System => {}
            Role::User => {
                if text.trim().is_empty() {
                    continue;
                }
                // Text-mode tool results travel as user messages; they belong to the tool calls.
                if text.starts_with(TEXT_TOOL_RESULTS_PREFIX) {
                    items.push(item("system", Some(truncate(&text, 4000))));
                } else {
                    // A background agents' inbox block is the Lead's, not the user's; a wake
                    // turn shows as its label.
                    match background::split_user_message(&text) {
                        Ok(None) => {}
                        Ok(Some(user)) => items.push(item("user", Some(user.to_string()))),
                        Err(label) => items.push(item("wake", Some(label))),
                    }
                }
            }
            Role::Assistant => {
                let clean = clean_assistant(&text);
                if !clean.trim().is_empty() {
                    items.push(item("assistant", Some(clean)));
                }
                for call in &m.tool_calls {
                    let args = serde_json::from_str::<serde_json::Value>(&call.arguments)
                        .map(|v| v.to_string())
                        .unwrap_or_else(|_| call.arguments.clone());
                    tool_index.insert(call.id.clone(), items.len());
                    items.push(LiveTranscriptItem {
                        tool_id: Some(call.id.clone()),
                        tool_name: Some(call.name.clone()),
                        args: Some(truncate(&args, 4000)),
                        ..item("tool", None)
                    });
                }
            }
            Role::Tool => {
                let result = truncate(&text, 20000);
                let id = m.tool_call_id.clone().unwrap_or_default();
                let is_error = result.to_lowercase().starts_with("error");
                match tool_index.get(&id) {
                    Some(&at) => {
                        items[at].result = Some(result);
                        items[at].is_error = is_error;
                    }
                    None => items.push(LiveTranscriptItem {
                        tool_id: Some(id),
                        tool_name: Some("tool".into()),
                        result: Some(result),
                        ..item("tool", None)
                    }),
                }
            }
        }
    }
    items
}

/// Drop reasoning and text-mode tool-call markup from a stored assistant message.
pub fn clean_assistant(text: &str) -> String {
    static PATTERNS: OnceLock<Vec<regex::Regex>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        let mut v: Vec<regex::Regex> = ["think", "thinking", "reasoning", "thought"]
            .iter()
            .map(|t| regex::Regex::new(&format!(r"(?is)<{t}>.*?(</{t}>|$)")).unwrap())
            .collect();
        v.push(regex::Regex::new(r"(?s)<tool_call>.*?(</tool_call>|$)").unwrap());
        v.push(regex::Regex::new(r"(?s)<next-prompt>.*?(</next-prompt>|$)").unwrap());
        v
    });
    let mut t = text.to_string();
    for p in patterns {
        t = p.replace_all(&t, "").into_owned();
    }
    t.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_mode_moves_to_the_lead_on_entry_only() {
        // started in Team mode with nothing picked: entered on the first turn, once
        let mut t = TeamEntry::default();
        assert!(t.enters(true, false));
        // a pick by hand afterwards wins while it stays in Team mode
        assert!(!t.enters(true, true));
        // leaving and coming back applies the Lead's model again, pick or not
        assert!(!t.enters(false, true));
        assert!(t.enters(true, true));
        // a restored tab already in Team mode with a pick keeps it
        let mut r = TeamEntry::default();
        assert!(!r.enters(true, true));
        assert!(!r.enters(true, true));
        // never in Team mode: never
        let mut n = TeamEntry::default();
        assert!(!n.enters(false, false));
        assert!(!n.enters(false, true));
    }

    #[test]
    fn turn_end_reasons_come_from_the_error_kind() {
        use orca_core::client::ChatError;
        let http = |status| {
            Err(AgentError::Chat(ChatError::Http {
                status,
                url: "u".into(),
                body: "b".into(),
            }))
        };
        assert_eq!(native_turn_end(&Ok(TurnEnd::Done)), ("done", None));
        assert_eq!(
            native_turn_end(&Ok(TurnEnd::IterationLimit)),
            ("done", Some("iterationLimit"))
        );
        assert_eq!(native_turn_end(&http(401)), ("error", Some("auth")));
        assert_eq!(native_turn_end(&http(403)), ("error", Some("auth")));
        assert_eq!(native_turn_end(&http(429)), ("error", Some("rateLimited")));
        assert_eq!(native_turn_end(&http(402)), ("error", Some("quota")));
        assert_eq!(native_turn_end(&http(500)), ("error", Some("server")));
        assert_eq!(
            native_turn_end(&Err(AgentError::Chat(ChatError::NoModel))),
            ("error", Some("noModel"))
        );
        assert_eq!(
            native_turn_end(&Err(AgentError::Chat(ChatError::Protocol("x".into())))),
            ("error", Some("server"))
        );
    }

    #[test]
    fn clean_assistant_strips_markup() {
        assert_eq!(
            clean_assistant("<think>hmm</think>Hello <tool_call>{}</tool_call>"),
            "Hello"
        );
        assert_eq!(clean_assistant("A<THINKING>open"), "A");
    }

    #[test]
    fn transcript_pairs_tool_calls_with_results() {
        let mut a = ChatMessage::assistant("Let me look.");
        a.tool_calls.push(ToolCall {
            id: "c1".into(),
            name: "read_file".into(),
            arguments: "{ \"path\": \"a\" }".into(),
        });
        let msgs = vec![
            ChatMessage::system("sys"),
            ChatMessage::user("hi"),
            a,
            ChatMessage::tool_result("c1", "Error: nope"),
        ];
        let t = to_transcript(&msgs);
        assert_eq!(t.len(), 3);
        assert_eq!(t[0].kind, "user");
        assert_eq!(t[2].args.as_deref(), Some("{\"path\":\"a\"}"));
        assert!(t[2].is_error);
    }

    #[test]
    fn stopping_an_agent_denies_only_its_approvals() {
        let broker = Arc::new(PermissionBroker::new(Arc::new(LiveEventBus::new())));
        let (b1, b2) = (broker.clone(), broker.clone());
        let a =
            std::thread::spawn(move || b1.request_for("bash", "Dangerous", Some("agent-a".into())));
        let lead = std::thread::spawn(move || b2.request("write", "Moderate"));
        while broker.pending().len() < 2 {
            std::thread::yield_now();
        }
        assert_eq!(broker.deny_agent("agent-b"), 0);
        assert_eq!(broker.deny_agent("agent-a"), 1);
        assert_eq!(a.join().unwrap(), PermissionDecision::Denied);
        assert_eq!(broker.pending().len(), 1, "the Lead's request still waits");
        broker.deny_all();
        assert_eq!(lead.join().unwrap(), PermissionDecision::Denied);
    }

    #[test]
    fn broker_resolves_and_denies() {
        let bus = Arc::new(LiveEventBus::new());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let _sub = bus.subscribe(move |e| s2.lock().unwrap().push(e.data.clone()));
        let broker = Arc::new(PermissionBroker::new(bus));
        let b2 = broker.clone();
        let h = std::thread::spawn(move || b2.request("bash", "Dangerous"));
        while broker.pending().is_empty() {
            std::thread::yield_now();
        }
        assert_eq!(broker.pending()[0].id, "p0001");
        assert!(broker.resolve("p0001", "Always"));
        assert_eq!(h.join().unwrap(), PermissionDecision::ApproveAll);
        assert!(!broker.resolve("p0001", "yes"));
        // The request thread may publish its event after `resolve` already has (pending is
        // filled first), so look the resolution up rather than counting on the order.
        let events = seen.lock().unwrap();
        assert!(
            events
                .iter()
                .any(|e| e["id"] == "p0001" && e["decision"] == "all")
        );
    }
}
