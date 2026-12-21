//! The sub-agent orchestrator (`AgentOrchestrator`): creates agents (letters, labels, the
//! spawn-depth and agent caps), runs each one's own model/tool loop to a final state (step
//! budget, time limit, cancellation, the partial report), runs batches in parallel with
//! dependencies, and handles follow-ups and messages to agents.
//!
//! The spawn depth travels with the async flow like C#'s `AsyncLocal`: a task-local set around
//! each agent's run, so a spawn tool called from inside a sub-agent's tool call sees the depth of
//! that agent plus one, and `report_progress` knows whose bar to move.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use super::activity;
use super::brief_files;
use super::cancel::CancelToken;
use super::client::{AgentChatClient, AgentClientProvider, ProviderRoute, SubAgentToolExecutor};
use super::context::{AgentContext, AgentSpec};
use super::events::AgentEvent;
use super::labels;
use super::palette;
use super::prompt_loader::AgentPromptLoader;
use super::read_only_command;
use super::repetition::RepetitionDetector;
use super::step_budget::{self, StepBudget};
use super::types::{AgentOrigin, AgentStatus, AgentTypeDefinition, AgentTypeRegistry};
use crate::agent::tool_call_parser;
use crate::chat::adaptive_reasoning::AdaptiveReasoning;
use crate::chat::{
    CompactionAction, CompactionSettings, Conversation, ConversationCompactor, ReasoningCap,
    planner,
};
use crate::client::{
    ChatError, ChatMessage, ChatOptions, ChatResponse, Role, StreamControl, StreamEvent, ToolCall,
    ToolDefinition, request_parameters,
};
use crate::config::OrcaConfig;
use crate::config::dotnet_json::NEWLINE;

#[path = "background.rs"]
pub mod background;

/// Results longer than this are cut before they reach the parent's context.
pub const MAX_RESULT_CHARS: usize = 16_000;
const MAX_RETAINED_AGENTS: usize = 32;
const ARGS_PREVIEW_MAX_CHARS: usize = 80;
const TOOL_RESULT_PREVIEW_LINES: usize = 12;
/// Most of a dependency's report that a task waiting for it gets.
pub const MAX_DEPENDENCY_REPORT_CHARS: usize = 3000;
/// Longest start of a stopped or cut-off reply kept in a helper's history.
pub const CUT_OFF_STUB_CHARS: usize = 600;

/// One line appended to every sub-agent prompt: the optional progress marker.
pub const PROGRESS_HINT: &str = "Optional: when you know how far along you are, start a message with a marker like \"[progress 40%] reading tests\" so the user can see your progress.";

/// The progress tool every agent (and the Lead) may call; always allowed.
pub const REPORT_PROGRESS_TOOL_NAME: &str = "report_progress";
/// The Pi profile's progress tool; always allowed too.
pub const PI_PROGRESS_TOOL_NAME: &str = "progress";

/// Appended instead of [`PROGRESS_HINT`] when the agent has the report_progress tool.
pub const PROGRESS_TOOL_HINT: &str = "Your progress is shown to the user as a bar. At real milestones call report_progress with percent (0-100) and an optional label of at most 4 words (e.g. percent 40, label \"reading tests\") \u{2014} ideally alongside another tool call so it costs no extra turn. A message starting with \"[progress 40%] reading tests\" works too.";

/// Id used in progress events for the Lead (the main agent).
pub const LEAD_ID: &str = "lead";

/// Status text of an agent queued for a free slot.
pub const WAITING_FOR_SLOT: &str = "waiting for slot";

/// Appended to every sub-agent prompt in swarm mode.
pub const SWARM_WORKER_HINT: &str = "You are one of many agents working in parallel on small pieces. Keep your context small: read only the files your brief names and the ones you change (large files in ranges), do not explore the rest of the repository, do not re-read a file you just wrote, and keep command output short (e.g. pipe long build or test logs through a filter for errors). Stay inside the files your brief gives you. A parser or test fixture for a file format follows a real sample: read one real input file on this machine (or the official docs) before writing it, never an invented format; tests that only use invented fixtures do not verify anything. End with a short report (at most 10 lines): what you did, the check you ran and its result, the files you changed.";

/// A read-only agent's wrap-up notice ({0} steps left, step {1} of {2}).
pub fn read_only_wrap_up_notice(left: i32, step: i32, max: i32) -> String {
    format!(
        "[Step budget] {left} steps left (this is step {step} of {max}), and there are no extensions. Stop exploring soon: use at most two more looks, then reply with your complete answer (the full plan, every required section) as plain text, with no tool calls."
    )
}

/// A read-only agent out of steps: its answer now.
pub const READ_ONLY_FINAL_REQUEST: &str = "[Step limit reached] No more tools. Reply now with your complete answer (the full plan, every required section) from what you have seen; mark anything you could not check as unverified.";

/// Told to an agent whose reply hit the output token limit ({0}) without a complete tool call.
pub fn output_cut_off_notice(max: Option<i32>) -> String {
    format!(
        "[Output limit] Your last reply was cut off at the output limit ({} tokens) before it finished, so none of it ran and no file was written. Do the same work in smaller pieces: one file per write call, and split a large file into a first write plus edits. Keep each call well under the limit.",
        max.map(|m| m.to_string()).unwrap_or_default()
    )
}

/// Told to a helper whose reply was stopped for repeating {0}.
pub fn repetition_notice(unit: &str) -> String {
    format!(
        "[Output stopped] Your last reply got stuck repeating the same text (\"{unit}\") over and over, so it was stopped and none of it ran. Do that step differently and keep it short: no long generated strings or test inputs, a few plain lines per command or file, one tool call at a time."
    )
}

/// Added (peer mode) to [`output_cut_off_notice`].
pub const CUT_OFF_NO_REPEAT_HINT: &str =
    "If the reply was repeating the same text, do that step differently instead of retrying it.";

/// The final report request of a helper whose replies in a row were stopped or cut off.
pub fn cut_off_final_request() -> String {
    crate::agent::prompt_constants::platform_lines(
        "Your last replies were stopped or cut off before they finished, so you are stopping here. Do not call any more tools. Reply with your report in this shape:\n## Completed\nWhat works now, and the last check you ran with its result.\n## Remaining\nEach piece of work still to do, specific enough to continue from (file, what is missing or failing).\n## Files Changed\nThe files you created or changed.",
    )
}

/// What an agent at its step limit is asked for.
pub fn partial_report_request() -> String {
    crate::agent::prompt_constants::platform_lines(
        "You have reached your step limit. Do not call any more tools. Reply with your report in this shape:\n## Completed\nWhat works now, and the last check you ran with its result.\n## Remaining\nEach piece of work still to do, specific enough to continue from (file, what is missing or failing).\n## Files Changed\nThe files you created or changed.",
    )
}

/// The report request after the agent timeout: same shape as at the step limit.
pub fn time_limit_report_request(seconds: i32) -> String {
    partial_report_request().replace(
        "You have reached your step limit.",
        &format!("You have reached your time limit ({seconds} s); your last step was stopped."),
    )
}

/// Options for a spawn beyond task and type (`SpawnOptions`).
#[derive(Default)]
pub struct SpawnOptions {
    pub origin: AgentOrigin,
    /// Keep the conversation after the run so a follow-up can resume the agent.
    pub retain_conversation: bool,
    /// Short bar label; None = derived from the task.
    pub label: Option<String>,
    /// The biggest task of its batch.
    pub heavy: bool,
    /// Called once the agent can run (its slot is leased) or it ended before that.
    pub on_placed: Option<Box<dyn FnOnce() + Send>>,
    /// A letter slot reserved for this agent; None = the next free letter.
    pub letter_slot: Option<i32>,
    /// A reserved place in the creation order; None = the next place.
    pub schedule_position: Option<i32>,
    /// Run on this named provider instead of the schedule's (takes no place in the order).
    pub provider: Option<String>,
    /// Run on this model (rule 1 of [`super::model_choice`]): it wins over the agent type's
    /// model, the provider schedule and the Lead's model. None = inherit.
    pub model: Option<String>,
    pub max_iterations: Option<i32>,
    pub max_output_tokens: Option<i32>,
    pub effort: Option<String>,
    pub timeout_seconds: Option<i32>,
    /// Read-only: only look-and-list tools and read-only bash commands run.
    pub read_only: bool,
    /// Keep the whole result (the planner's plan).
    pub full_result: bool,
}

/// One task of a parallel batch (`ParallelAgentSpec`). `size`: the Lead's size estimate;
/// `after`: indices of tasks that must finish first (their reports are added to this task).
#[derive(Debug, Clone, Default)]
pub struct ParallelAgentSpec {
    pub task: String,
    pub agent_type: String,
    pub label: Option<String>,
    pub size: Option<i32>,
    pub after: Option<Vec<usize>>,
    /// The model for this task (rule 1 of [`super::model_choice`]); None = inherit.
    pub model: Option<String>,
}

impl ParallelAgentSpec {
    pub fn new(task: impl Into<String>, agent_type: impl Into<String>) -> Self {
        Self {
            task: task.into(),
            agent_type: agent_type.into(),
            ..Self::default()
        }
    }
}

/// What happened to a message sent to an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentMessageResult {
    NotFound,
    Queued,
    Resumed,
    NotAccepting,
    /// The agent was waiting on its question (ask_lead): the message answered it.
    Answered,
}

/// Builds the sub-agent system prompt (type, the tools it will see, task); None = the type's own.
pub type SystemPromptFactory =
    Arc<dyn Fn(&AgentTypeDefinition, &[ToolDefinition], &str) -> Option<String> + Send + Sync>;

type EventHandler = Arc<dyn Fn(&AgentEvent) + Send + Sync>;
type UserAgentRepliedHandler = Arc<dyn Fn(&AgentContext, &str) + Send + Sync>;

#[derive(Clone, Default)]
struct Ambient {
    depth: i32,
    agent: Option<Arc<AgentContext>>,
}

tokio::task_local! {
    static AMBIENT: Ambient;
}

/// The spawner of an async flow ([`AgentOrchestrator::capture_spawner`]).
#[derive(Clone, Default)]
pub struct SpawnerScope(Option<Ambient>);

impl SpawnerScope {
    /// Run `fut` as that flow (nothing changes when it was the Lead's or the user's).
    pub async fn run<F: std::future::Future>(self, fut: F) -> F::Output {
        match self.0 {
            Some(a) => AMBIENT.scope(a, fut).await,
            None => fut.await,
        }
    }
}

#[derive(Default)]
struct CreateState {
    next_number: i32,
    /// Places in the creation order handed out so far.
    scheduled: i32,
    /// Every letter slot handed out this session, in order.
    letters_used: Vec<i32>,
}

#[derive(Default)]
struct LeadState {
    progress: Option<f64>,
    note: Option<String>,
    request_mode: Option<String>,
}

pub struct AgentOrchestrator {
    /// The session's settings; [`Self::set_config`] replaces them when the session's change
    /// (its model resolved after the agents were wired), so later agents follow.
    config: RwLock<Arc<OrcaConfig>>,
    types: RwLock<AgentTypeRegistry>,
    provider: Arc<dyn AgentClientProvider>,
    compactor: RwLock<Option<Arc<dyn ConversationCompactor>>>,
    agents: Mutex<Vec<Arc<AgentContext>>>,
    create: Mutex<CreateState>,
    tools: RwLock<Vec<ToolDefinition>>,
    executor: RwLock<Option<Arc<dyn SubAgentToolExecutor>>>,
    system_prompt_factory: RwLock<Option<SystemPromptFactory>>,
    use_streaming: AtomicBool,
    text_tool_calls: AtomicBool,
    handlers: Mutex<Vec<EventHandler>>,
    user_agent_replied: Mutex<Vec<UserAgentRepliedHandler>>,
    lead: Mutex<LeadState>,
    user_agent_notes: Mutex<VecDeque<String>>,
    /// Images from tool calls not yet added to their agent's conversation, by call id
    /// (`_toolImages`).
    tool_images: Mutex<HashMap<String, Vec<crate::client::ImagePart>>>,
    cwd: PathBuf,
    platform: String,
    /// The model the Lead asked for in this conversation (its model picker or `/model`): what
    /// agents it spawns inherit (rule 4 of [`super::model_choice`]). None = the config's.
    lead_model: RwLock<Option<String>>,
    /// Rule 2's hook (a configured model per role); None = no such rule.
    role_model_hook: RwLock<Option<super::model_choice::RoleModelHook>>,
    /// What a model name means under the active layout (`big` -> a model); None = as given.
    model_alias_hook: RwLock<Option<super::model_choice::ModelAliasHook>>,
    /// A follow-up after at least this pause gets the thinking-aware compaction first.
    pub resume_compaction_idle: Mutex<Duration>,
    /// How long the report after a timeout may take.
    pub timeout_report_grace: Mutex<Duration>,
    /// Background agents: inboxes, open questions, the Lead's wake hook (background.rs).
    bg: Mutex<background::BgState>,
    /// Bumped whenever an inbox or a background agent's state changes (waiters re-check).
    bg_changed: tokio::sync::watch::Sender<u64>,
}

impl AgentOrchestrator {
    /// An orchestrator for the session in `cwd`.
    pub fn new(
        provider: Arc<dyn AgentClientProvider>,
        config: OrcaConfig,
        types: AgentTypeRegistry,
        cwd: impl Into<PathBuf>,
    ) -> Arc<Self> {
        let mut types = types;
        types.set_team_enabled(crate::agent::policies::is_team_lead(&config));
        Arc::new(Self {
            config: RwLock::new(Arc::new(config)),
            types: RwLock::new(types),
            provider,
            compactor: RwLock::new(None),
            agents: Mutex::new(Vec::new()),
            create: Mutex::new(CreateState::default()),
            tools: RwLock::new(Vec::new()),
            executor: RwLock::new(None),
            system_prompt_factory: RwLock::new(None),
            use_streaming: AtomicBool::new(false),
            text_tool_calls: AtomicBool::new(true),
            handlers: Mutex::new(Vec::new()),
            user_agent_replied: Mutex::new(Vec::new()),
            lead: Mutex::new(LeadState::default()),
            user_agent_notes: Mutex::new(VecDeque::new()),
            tool_images: Mutex::new(HashMap::new()),
            cwd: cwd.into(),
            platform: crate::agent::system_prompt::os_version_string(),
            lead_model: RwLock::new(None),
            role_model_hook: RwLock::new(None),
            model_alias_hook: RwLock::new(None),
            resume_compaction_idle: Mutex::new(Duration::from_secs(120)),
            timeout_report_grace: Mutex::new(Duration::from_secs(180)),
            bg: Mutex::new(background::BgState::default()),
            bg_changed: tokio::sync::watch::channel(0).0,
        })
    }

    /// The current settings (a snapshot; [`Self::set_config`] may replace them).
    pub fn config(&self) -> Arc<OrcaConfig> {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Replace the settings agents start with (the session's, after its client or model
    /// changed). Running agents keep reading the new ones from their next request on.
    pub fn set_config(&self, config: OrcaConfig) {
        self.type_registry_mut()
            .set_team_enabled(crate::agent::policies::is_team_lead(&config));
        *self.config.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(config);
    }

    /// How a model name is resolved against the active layout's aliases (LAYOUTS-V2.md 4.1):
    /// the hook answers the model an alias names now, None for a name that is no alias.
    pub fn set_model_alias_hook(&self, hook: Option<super::model_choice::ModelAliasHook>) {
        *self
            .model_alias_hook
            .write()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

    /// `name` with a layout alias resolved; as given when it is none. Without a hook, the
    /// router's aliases (router mode) answer.
    pub fn resolve_model_alias(&self, name: &str) -> String {
        let hook = self
            .model_alias_hook
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match hook {
            Some(h) => h(name.trim())
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| name.trim().to_string()),
            // router mode: the active layout's aliases from the router's last model list
            None => crate::router_mode::resolve_alias_cached(&self.config().lm_studio, name.trim()),
        }
    }

    /// An agent type as it runs: `agent.team` settings over a team member's definition, and
    /// its model's layout alias resolved.
    pub fn effective_type(&self, def: AgentTypeDefinition) -> AgentTypeDefinition {
        let mut def = self.team_configured(def);
        if let Some(m) = def.model.take() {
            def.model = Some(self.resolve_model_alias(&m));
        }
        def
    }

    /// The Team mode part of the Lead's system prompt (LAYOUTS-V2.md 4.1): the Lead's prompt
    /// with the roster of team members (their descriptions, models with aliases resolved, and
    /// watched kinds). The caller has checked the mode is Team (the session's settings may be
    /// newer than this orchestrator's), so the team is turned on here.
    pub fn team_lead_section(&self) -> Option<String> {
        let (lead, members) = {
            let mut types = self.type_registry_mut();
            types.set_team_enabled(true);
            (types.team_lead()?, types.team_members())
        };
        let members: Vec<AgentTypeDefinition> = members
            .into_iter()
            .map(|d| self.team_configured(d))
            .collect();
        let resolve = |m: &str| Some(self.resolve_model_alias(m));
        Some(super::team::lead_section(
            &lead, &members, &resolve, &self.cwd,
        ))
    }

    /// `agent.team` settings over a team member's definition (not for a chosen team: its own
    /// settings are the team's, docs/design/TEAMS.md).
    fn team_configured(&self, mut def: AgentTypeDefinition) -> AgentTypeDefinition {
        if def.team
            && self.config().agent.selected_team.is_none()
            && let Some(o) = self
                .config()
                .agent
                .team
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&def.name))
                .map(|(_, v)| v.clone())
        {
            if let Some(m) = o.model.filter(|m| !m.trim().is_empty()) {
                def.model = Some(m);
            }
            if let Some(e) = o.effort.filter(|e| !e.trim().is_empty()) {
                def.effort = Some(e);
            }
            if let Some(w) = o.watches {
                def.watches = super::custom_agents::normalize_watches(w.iter().map(String::as_str));
            }
        }
        def
    }

    pub fn cwd(&self) -> &std::path::Path {
        &self.cwd
    }

    /// The model the Lead asked for in this conversation (the session sets it before each turn
    /// and when its model changes); agents spawned from then on inherit it.
    pub fn set_lead_model(&self, model: Option<String>) {
        *self.lead_model.write().unwrap_or_else(|e| e.into_inner()) =
            model.filter(|m| !m.trim().is_empty());
    }

    /// The Lead's model: the one set by [`Self::set_lead_model`], else the config's.
    pub fn lead_model(&self) -> Option<String> {
        self.lead_model
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .or_else(|| self.config().lm_studio.primary_model().map(str::to_string))
    }

    /// Rule 2 of [`super::model_choice`]: a model per agent role or kind of task.
    pub fn set_role_model_hook(&self, hook: Option<super::model_choice::RoleModelHook>) {
        *self
            .role_model_hook
            .write()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

    /// The model for a new agent and the rule that picked it ([`super::model_choice`]).
    /// `spawn`: the model given for this spawn. Called with the spawner's ambient (a nested
    /// spawn inherits the spawning agent's model).
    pub fn resolve_agent_model(
        &self,
        type_def: &AgentTypeDefinition,
        task: &str,
        spawn: Option<&str>,
    ) -> super::model_choice::AgentModelChoice {
        let hook = self
            .role_model_hook
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let role = type_def.model.clone().or_else(|| {
            hook.and_then(|h| {
                h(&super::model_choice::RoleModelRequest {
                    agent_type: &type_def.name,
                    task,
                })
            })
        });
        let parent = Self::current_agent().and_then(|a| a.model_choice().model);
        let lead = self
            .lead_model
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let config = self.config();
        super::model_choice::resolve(&super::model_choice::ModelInputs {
            spawn,
            role: role.as_deref(),
            parent: parent.as_deref(),
            lead: lead.as_deref(),
            default: config.lm_studio.primary_model(),
        })
    }

    /// A spawn's `model` checked against what the server offers (router mode: the router's
    /// model list; an alias maps to its id). Elsewhere, or when the router can't be asked, it
    /// is taken as given. Err: the message for the Lead.
    pub async fn validate_agent_model(&self, model: &str) -> Result<String, String> {
        let model = model.trim();
        if model.is_empty() {
            return Err("'model' is empty; leave it out to use the Lead's model.".into());
        }
        if model.len() > 200 || model.chars().any(char::is_control) {
            return Err("'model' is not a model name.".into());
        }
        let config = self.config();
        if config.demo_mode || !config.lm_studio.is_router() {
            return Ok(model.to_string());
        }
        let model = &self.resolve_model_alias(model);
        match crate::router_mode::models_cached(
            &config.lm_studio.base_url,
            &config.lm_studio.resolve_api_key(),
            &crate::router_mode::probe_client(),
        )
        .await
        {
            Ok(models) => super::model_choice::check_against_router(&models, model),
            Err(e) => {
                tracing::warn!("could not list the router's models to check '{model}': {e}");
                Ok(model.to_string())
            }
        }
    }

    /// The agent type registry (custom agents are registered through it).
    pub fn type_registry(&self) -> std::sync::RwLockReadGuard<'_, AgentTypeRegistry> {
        self.types.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn type_registry_mut(&self) -> std::sync::RwLockWriteGuard<'_, AgentTypeRegistry> {
        self.types.write().unwrap_or_else(|e| e.into_inner())
    }

    pub fn client_provider(&self) -> &Arc<dyn AgentClientProvider> {
        &self.provider
    }

    /// The tools sub-agents may get (`Tools`), before the per-type filter.
    pub fn set_tools(&self, tools: Vec<ToolDefinition>) {
        *self.tools.write().unwrap_or_else(|e| e.into_inner()) = tools;
    }

    pub fn tools(&self) -> Vec<ToolDefinition> {
        self.tools.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The tool pipeline sub-agents run their calls through (`ToolResultExecutor`).
    pub fn set_executor(&self, executor: Option<Arc<dyn SubAgentToolExecutor>>) {
        *self.executor.write().unwrap_or_else(|e| e.into_inner()) = executor;
    }

    fn executor(&self) -> Option<Arc<dyn SubAgentToolExecutor>> {
        self.executor
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_system_prompt_factory(&self, factory: Option<SystemPromptFactory>) {
        *self
            .system_prompt_factory
            .write()
            .unwrap_or_else(|e| e.into_inner()) = factory;
    }

    pub fn set_compactor(&self, compactor: Option<Arc<dyn ConversationCompactor>>) {
        *self.compactor.write().unwrap_or_else(|e| e.into_inner()) = compactor;
    }

    /// Whether sub-agents' compaction has a model summariser (else it only trims).
    pub fn has_compactor(&self) -> bool {
        self.compactor
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    /// Stream sub-agent responses (the CLI turns it on).
    pub fn set_use_streaming(&self, on: bool) {
        self.use_streaming.store(on, Ordering::SeqCst);
    }

    pub fn use_streaming(&self) -> bool {
        self.use_streaming.load(Ordering::SeqCst)
    }

    /// Parse tool calls out of reply text (`TextToolCallParser` wired; on by default).
    pub fn set_text_tool_calls(&self, on: bool) {
        self.text_tool_calls.store(on, Ordering::SeqCst);
    }

    /// Subscribe to agent events (`AgentEventRaised`).
    pub fn subscribe(&self, handler: impl Fn(&AgentEvent) + Send + Sync + 'static) {
        self.handlers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::new(handler));
    }

    /// `UserAgentReplied`: an agent the user continued is done again, with the note for the Lead.
    pub fn on_user_agent_replied(
        &self,
        handler: impl Fn(&AgentContext, &str) + Send + Sync + 'static,
    ) {
        self.user_agent_replied
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::new(handler));
    }

    fn raise(&self, event: AgentEvent) {
        let handlers: Vec<EventHandler> = self
            .handlers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for h in handlers {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h(&event)));
            if r.is_err() {
                tracing::warn!("Agent event handler threw for {}", event.kind());
            }
        }
    }

    // ── depth, lead progress ─────────────────────────────────────────────────

    /// The spawn depth of a spawn issued from the current async flow: 0 from the Lead or the
    /// user, the calling agent's depth + 1 from inside a sub-agent's tool call.
    pub fn current_depth() -> i32 {
        AMBIENT.try_with(|a| a.depth).unwrap_or(0)
    }

    /// The sub-agent whose tool call is running in this async flow, if any.
    pub fn current_agent() -> Option<Arc<AgentContext>> {
        AMBIENT.try_with(|a| a.agent.clone()).ok().flatten()
    }

    /// The spawner of this async flow, to carry into a task started from it (a background
    /// hand-off): its agents then count as spawned by it (depth, inherited model).
    pub fn capture_spawner() -> SpawnerScope {
        SpawnerScope(AMBIENT.try_with(|a| a.clone()).ok())
    }

    /// `ToolResultImages.From`: keep the images of a native call's result for its tool message
    /// (none when vision is off).
    fn keep_tool_images(&self, call_id: &str, result: &orca_abstractions::ToolResult) {
        if call_id.is_empty() {
            return;
        }
        let images = crate::client::tool_images::tool_result_images(result, &self.config());
        if !images.is_empty() {
            self.tool_images
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(call_id.to_string(), images);
        }
    }

    /// `UsageLedger`: where named providers' requests are added up and costed.
    pub fn usage_ledger(&self) -> Arc<crate::client::usage::ProviderUsageLedger> {
        self.provider
            .usage_ledger()
            .unwrap_or_else(crate::client::usage::ProviderUsageLedger::shared)
    }

    /// Progress the Lead reported for the current task (0..1).
    pub fn lead_progress(&self) -> Option<f64> {
        self.lead.lock().unwrap_or_else(|e| e.into_inner()).progress
    }

    pub fn lead_note(&self) -> Option<String> {
        self.lead
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note
            .clone()
    }

    /// agent.leadMode "auto": the mode the Lead chose for the current request.
    pub fn lead_request_mode(&self) -> Option<String> {
        self.lead
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .request_mode
            .clone()
    }

    /// Record the Lead's mode for this request and repaint its bar.
    pub fn set_lead_request_mode(&self, mode: Option<&str>) {
        let (progress, note) = {
            let mut l = self.lead.lock().unwrap_or_else(|e| e.into_inner());
            l.request_mode = mode.map(str::to_string);
            (l.progress, l.note.clone())
        };
        self.raise(AgentEvent::ProgressReported {
            agent_id: LEAD_ID.into(),
            fraction: progress.unwrap_or(0.0),
            note,
        });
    }

    /// report_progress: move the bar of whoever is calling (the sub-agent in this flow, or the
    /// Lead). Returns the tool's reply.
    pub fn report_progress(&self, percent: i32, label: Option<&str>) -> String {
        let percent = percent.clamp(0, 100);
        let fraction = f64::from(percent) / 100.0;
        let note = labels::normalize(label);
        let note = (!note.is_empty()).then_some(note);
        if let Some(agent) = Self::current_agent() {
            {
                let mut s = agent.state();
                s.reported_progress = Some(fraction);
                s.progress_note = note.clone();
            }
            self.raise(AgentEvent::ProgressReported {
                agent_id: agent.id.clone(),
                fraction,
                note: note.clone(),
            });
            // A background agent's caller hears of it too (at its next step; it never wakes it).
            if agent.is_background() {
                self.post_progress(&agent, percent, note.as_deref());
            }
            return format!("Progress recorded for {}: {percent}%.", agent.tag());
        }
        {
            let mut l = self.lead.lock().unwrap_or_else(|e| e.into_inner());
            l.progress = Some(fraction);
            l.note = note.clone();
        }
        self.raise(AgentEvent::ProgressReported {
            agent_id: LEAD_ID.into(),
            fraction,
            note,
        });
        format!("Progress recorded: {percent}%.")
    }

    /// A new user turn: the Lead's bar starts again at 0%.
    pub fn reset_lead_progress(&self) {
        {
            let mut l = self.lead.lock().unwrap_or_else(|e| e.into_inner());
            if l.progress.is_none() && l.note.is_none() && l.request_mode.is_none() {
                return;
            }
            *l = LeadState::default();
        }
        self.raise(AgentEvent::ProgressReported {
            agent_id: LEAD_ID.into(),
            fraction: 0.0,
            note: None,
        });
    }

    /// Take over from the orchestrator of the session this one replaces (a profile or mode
    /// change makes the session, and its orchestrator, again): agent numbers, letters and the
    /// agent.maxAgents count carry on, so the new agents' tabs never reuse an earlier letter.
    pub fn continue_from(self: &Arc<Self>, earlier: &Arc<AgentOrchestrator>) {
        if Arc::ptr_eq(self, earlier) {
            return;
        }
        let e = earlier.create.lock().unwrap_or_else(|e| e.into_inner());
        let mut c = self.create.lock().unwrap_or_else(|e| e.into_inner());
        c.next_number = c.next_number.max(e.next_number);
        c.scheduled = c.scheduled.max(e.scheduled);
        if c.letters_used.len() < e.letters_used.len() {
            c.letters_used = e.letters_used.clone();
        }
        drop(c);
        drop(e);
        // Background agents of the earlier session report here from now on.
        self.adopt_background(earlier);
    }

    // ── caps ─────────────────────────────────────────────────────────────────

    /// Sub-agents created this session (each counts toward agent.maxAgents).
    pub fn agents_created(&self) -> i32 {
        self.create
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .scheduled
    }

    /// How many more agents may be created, or None without a cap.
    pub fn agents_left(&self) -> Option<i32> {
        let scheduled = self.agents_created();
        (self.config().agent.max_agents > 0)
            .then(|| (self.config().agent.max_agents - scheduled).max(0))
    }

    /// The remaining agent budget for the Lead (swarm mode), or None.
    pub fn budget_note(&self) -> Option<String> {
        let max = self.config().agent.max_agents;
        if !is_swarm(&self.config()) || max <= 0 {
            return None;
        }
        let left = self.agents_left().unwrap_or(0);
        Some(if left > 0 {
            format!(
                "Agent budget: {left} of {max} new agents left (follow-ups with to do not count). A piece that is still large can go to several new agents, one file group each."
            )
        } else {
            format!("Agent budget: all {max} agents used; send new work as follow-ups with to.")
        })
    }

    fn try_reserve_positions(state: &mut CreateState, max: i32, count: i32) -> Option<i32> {
        let first = state.scheduled;
        if max > 0 && state.scheduled + count > max {
            return None;
        }
        state.scheduled += count;
        Some(first)
    }

    /// The error for a call that would create `new_agents` agents past agent.maxAgents.
    pub fn cap_error(&self, new_agents: i32) -> Option<String> {
        let max = self.config().agent.max_agents;
        let used = {
            let c = self.create.lock().unwrap_or_else(|e| e.into_inner());
            if max <= 0 || c.scheduled + new_agents <= max {
                return None;
            }
            c.scheduled
        };
        let left = (max - used).max(0);
        let agents: Vec<Arc<AgentContext>> = self
            .get_all_agents()
            .into_iter()
            .filter(|a| a.schedule_position.is_some())
            .collect();
        let list = if agents.is_empty() {
            String::new()
        } else {
            format!(
                " Existing agents: {}.",
                agents
                    .iter()
                    .map(|a| format!(
                        "{} ({}{}, {})",
                        a.letter(),
                        a.label(),
                        a.model_tag().map(|m| format!(", {m}")).unwrap_or_default(),
                        state_word(a)
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        Some(format!(
            "Agent cap reached: {used} of the session's {max} agents are already created (finished ones count), so {}Send the remaining work as follow-ups to existing agents, best to the agent that wrote the code involved: {{\"to\": \"A\", \"task\": \"<the new work>\"}}; it keeps its context, so say only what is new.{list}",
            if left == 0 {
                format!("no new agent can start ({new_agents} asked for). ")
            } else {
                format!(
                    "only {left} more can start, and this call asks for {new_agents}: send at most {left} new task(s), or fewer. "
                )
            }
        ))
    }

    // ── spawning ─────────────────────────────────────────────────────────────

    /// Spawn a typed agent at the ambient depth and wait for it.
    pub async fn spawn_agent(self: &Arc<Self>, task: &str, agent_type: &str) -> Arc<AgentContext> {
        self.spawn_agent_with(
            task,
            agent_type,
            Self::current_depth(),
            &CancelToken::new(),
            SpawnOptions::default(),
        )
        .await
    }

    /// Spawn a typed agent at `depth` and wait for it. Never fails for agent-level errors.
    pub async fn spawn_agent_with(
        self: &Arc<Self>,
        task: &str,
        agent_type: &str,
        depth: i32,
        ct: &CancelToken,
        options: SpawnOptions,
    ) -> Arc<AgentContext> {
        let (context, type_def) = self.create_context(task, agent_type, depth, options);
        if let Some(type_def) = type_def {
            self.run_context(&context, &type_def, depth, None, ct).await;
        }
        context
    }

    /// Start an agent in the background and return at once (the user's /agent). It keeps its
    /// conversation; [`AgentContext::wait`] waits for it.
    pub fn start_background_agent(
        self: &Arc<Self>,
        task: &str,
        agent_type: &str,
        options: Option<SpawnOptions>,
    ) -> Arc<AgentContext> {
        let options = options.unwrap_or(SpawnOptions {
            origin: AgentOrigin::User,
            retain_conversation: true,
            ..SpawnOptions::default()
        });
        let depth = Self::current_depth();
        let (context, type_def) = self.create_context(task, agent_type, depth, options);
        let Some(type_def) = type_def else {
            return context;
        };
        context.set_status(AgentStatus::Running);
        let me = self.clone();
        let c = context.clone();
        tokio::spawn(crate::agent::permissions::non_interactive(async move {
            me.run_context(&c, &type_def, depth, None, &CancelToken::new())
                .await;
        }));
        context
    }

    /// Send a message to an agent: a running agent gets it at its next turn; a finished one that
    /// kept its conversation is resumed in the background with it.
    pub fn send_message(self: &Arc<Self>, id_or_number: &str, message: &str) -> AgentMessageResult {
        let Some(context) = self.find_agent(id_or_number) else {
            return AgentMessageResult::NotFound;
        };
        if context.is_active() {
            context.enqueue_message(message);
            context.record_user_message(message);
            context.transcript.add(
                super::transcript::AgentTranscriptKind::Status,
                "message queued \u{2014} delivered at the agent's next turn",
                false,
            );
            return AgentMessageResult::Queued;
        }
        if !can_resume(&context) {
            return AgentMessageResult::NotAccepting;
        }
        context.record_user_message(message);
        let type_def = self.resolve_type(&context.agent_type);
        {
            let mut s = context.state();
            s.resumed_by_user = true;
            s.result = None;
            s.status = AgentStatus::Running;
            s.completed_at = None;
            s.error = None;
        }
        let me = self.clone();
        let c = context.clone();
        let message = message.to_string();
        tokio::spawn(crate::agent::permissions::non_interactive(async move {
            me.run_context(&c, &type_def, c.depth, Some(&message), &CancelToken::new())
                .await;
        }));
        AgentMessageResult::Resumed
    }

    fn resolve_type(&self, name: &str) -> AgentTypeDefinition {
        let def = {
            let types = self.type_registry();
            types.resolve(name).unwrap_or_else(|| types.get_default())
        };
        self.effective_type(def)
    }

    /// Notes for the Lead about agents the user messaged after they finished (each once).
    pub fn drain_user_agent_notes(&self) -> Option<String> {
        let mut q = self
            .user_agent_notes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if q.is_empty() {
            return None;
        }
        let mut sb = String::new();
        while let Some(note) = q.pop_front() {
            sb.push_str(&note);
            sb.push_str(NEWLINE);
            sb.push_str(NEWLINE);
        }
        Some(sb.trim_end().to_string())
    }

    /// Cancel one running agent without touching its parent or siblings.
    pub fn cancel_agent(&self, id_or_number: &str) -> bool {
        match self.find_agent(id_or_number) {
            Some(c) if c.is_active() => c.cancel(),
            _ => false,
        }
    }

    /// The Lead's turn was stopped: cancel every running agent it started (spawn tools,
    /// workflows and commands). Agents the user started (/agent) or continued from their tab
    /// run on. Returns how many were cancelled.
    pub fn cancel_lead_agents(&self) -> usize {
        self.get_all_agents()
            .into_iter()
            .filter(|c| {
                c.is_active()
                    && c.origin != AgentOrigin::User
                    && !c.state().resumed_by_user
                    && !background::in_background_tree(c)
            })
            .filter(|c| c.cancel())
            .count()
    }

    /// Find an agent by number ("2", "#2"), id / id prefix (3+ chars) or letter ("A", "Agent A").
    pub fn find_agent(&self, id_or_number: &str) -> Option<Arc<AgentContext>> {
        if id_or_number.trim().is_empty() {
            return None;
        }
        let key = id_or_number.trim().trim_start_matches('#');
        let agents = self.get_all_agents();
        if let Ok(number) = key.parse::<i32>()
            && let Some(a) = agents.iter().find(|a| a.number == number)
        {
            return Some(a.clone());
        }
        agents
            .iter()
            .find(|a| a.id.eq_ignore_ascii_case(key))
            .or_else(|| {
                agents.iter().find(|a| {
                    key.len() >= 3
                        && a.id.len() >= key.len()
                        && a.id[..key.len()].eq_ignore_ascii_case(key)
                })
            })
            .cloned()
            .or_else(|| find_by_letter(&agents, key))
    }

    /// Send a follow-up task to a finished agent and wait for it. Err = the message for the
    /// caller (no such agent, still running, no conversation kept).
    pub async fn follow_up(
        self: &Arc<Self>,
        id_or_letter: &str,
        message: &str,
        ct: &CancelToken,
    ) -> Result<Arc<AgentContext>, String> {
        let Some(context) = self.find_agent(id_or_letter) else {
            return Err(unknown_agent_message(id_or_letter, &self.get_all_agents()));
        };
        let type_def;
        {
            let mut s = context.state();
            if matches!(s.status, AgentStatus::Running | AgentStatus::Pending) {
                return Err(format!(
                    "{} is still running; wait for its result first.",
                    context.tag()
                ));
            }
            if !context.retain_conversation || s.conversation.messages().is_empty() {
                return Err(format!(
                    "{} kept no conversation, so it can't take a follow-up; spawn a new agent with the full context.",
                    context.tag()
                ));
            }
            s.status = AgentStatus::Running;
            s.completed_at = None;
            s.error = None;
            s.result = None;
            drop(s);
            type_def = self.resolve_type(&context.agent_type);
        }
        self.run_context(&context, &type_def, context.depth, Some(message), ct)
            .await;
        Ok(context)
    }

    fn create_context(
        &self,
        task: &str,
        agent_type: &str,
        depth: i32,
        options: SpawnOptions,
    ) -> (Arc<AgentContext>, Option<AgentTypeDefinition>) {
        let mut create = self.create.lock().unwrap_or_else(|e| e.into_inner());
        let max_depth = self.config().agent.max_spawn_depth;
        create.next_number += 1;
        let number = create.next_number;
        let label = labels::derive(options.label.as_deref(), Some(task), Some(agent_type));
        let caller_depth = Self::current_depth();
        let failed = |create: &mut CreateState, error: String| {
            let color_slot = options
                .letter_slot
                .unwrap_or_else(|| self.next_color_slot(create, &[]));
            let ctx = Arc::new(AgentContext::new(AgentSpec {
                number,
                task: task.to_string(),
                label: label.clone(),
                color_slot,
                agent_type: agent_type.to_string(),
                depth,
                caller_depth,
                origin: options.origin,
                ..AgentSpec::default()
            }));
            {
                let mut s = ctx.state();
                let now = SystemTime::now();
                s.started_at = Some(now);
                s.completed_at = Some(now);
                s.status = AgentStatus::Failed;
                s.error = Some(error.clone());
                s.result = Some(error);
            }
            self.track_agent(ctx.clone());
            ctx
        };
        if depth >= max_depth {
            tracing::warn!("Blocked spawn at depth {depth} (max {max_depth}): {task}");
            let ctx = failed(
                &mut create,
                format!(
                    "Maximum agent spawn depth ({max_depth}) reached. Cannot spawn nested agents beyond this depth."
                ),
            );
            return (ctx, None);
        }
        let spawn_model = options
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_string);
        let position = if options.provider.is_some() {
            -1
        } else if let Some(reserved) = options.schedule_position {
            reserved
        } else {
            match Self::try_reserve_positions(&mut create, self.config().agent.max_agents, 1) {
                Some(p) => p,
                None => {
                    drop(create);
                    let error = self.cap_error(1).unwrap_or_else(|| {
                        format!("Agent cap ({}) reached.", self.config().agent.max_agents)
                    });
                    let mut create = self.create.lock().unwrap_or_else(|e| e.into_inner());
                    tracing::warn!(
                        "Blocked spawn: agent cap {} reached: {task}",
                        self.config().agent.max_agents
                    );
                    let ctx = failed(&mut create, error);
                    return (ctx, None);
                }
            }
        };

        let type_def = self.resolve_type(agent_type);
        // The model (super::model_choice): a spawn's own model wins over everything; a named
        // provider (rule 3) over the Lead's model.
        let mut model_choice = self.resolve_agent_model(&type_def, task, spawn_model.as_deref());
        let scheduled_provider = options.provider.clone().or_else(|| {
            if !matches!(
                model_choice.source,
                super::model_choice::AgentModelSource::Spawn
                    | super::model_choice::AgentModelSource::Role
            ) {
                self.config().agent.provider_at(position.max(0) as usize)
            } else {
                None
            }
        });
        let has_schedule = self
            .config()
            .agent
            .provider_schedule
            .as_ref()
            .is_some_and(|s| !s.is_empty());
        // On a named provider (a spawn's own, or the schedule's when no spawn or role model
        // was given) the provider's model answers.
        if scheduled_provider.is_some() {
            model_choice = super::model_choice::AgentModelChoice::new(
                scheduled_provider.clone(),
                super::model_choice::AgentModelSource::Schedule,
            );
        }
        let model_tag = options.provider.clone().or_else(|| {
            has_schedule.then(|| {
                scheduled_provider
                    .clone()
                    .or_else(|| type_def.model.clone())
                    .unwrap_or_else(|| crate::config::AgentConfig::LOCAL_PROVIDER.to_string())
            })
        });
        let lead_delegates = (is_orchestrator_lead(&self.config())
            || crate::agent::policies::is_team_lead(&self.config())
            || is_auto_lead(&self.config())
            || self.config().agent.peer_mode)
            && Self::current_agent().is_none();
        let color_slot = options
            .letter_slot
            .unwrap_or_else(|| self.next_color_slot(&mut create, &[]));
        let max_iterations = options.max_iterations.unwrap_or_else(|| {
            iterations_for(&self.config(), &type_def.name, type_def.max_iterations)
        });
        let ctx = Arc::new(AgentContext::new(AgentSpec {
            number,
            task: task.to_string(),
            label,
            color_slot,
            agent_type: type_def.name.clone(),
            depth,
            caller_depth,
            origin: options.origin,
            read_only: options.read_only,
            max_output_tokens_override: options.max_output_tokens,
            effort: options.effort.clone().or_else(|| type_def.effort.clone()),
            timeout_seconds_override: options.timeout_seconds,
            max_iterations_override: options.max_iterations,
            full_result: options.full_result,
            schedule_position: (position >= 0).then_some(position),
            heavy: options.heavy,
            retain_conversation: options.retain_conversation || lead_delegates,
        }));
        {
            let mut s = ctx.state();
            s.caller = Self::current_agent().as_ref().map(Arc::downgrade);
            s.provider = scheduled_provider;
            s.model_tag = model_tag;
            s.model_choice = model_choice;
            s.started_at = Some(SystemTime::now());
            s.max_iterations = max_iterations;
            s.current_activity = Some("starting".into());
        }
        ctx.arm_placed(options.on_placed);
        self.track_agent(ctx.clone());
        (ctx, Some(type_def))
    }

    /// The next letter (slot): never one an earlier agent of this session had, preferring a
    /// colour no agent on the footer holds. `pending`: slots reserved but not yet on the footer.
    fn next_color_slot(&self, create: &mut CreateState, pending: &[i32]) -> i32 {
        let now = SystemTime::now();
        let held: Vec<i32> = self
            .agents
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|a| holds(a, now))
            .map(|a| a.color_slot)
            .chain(pending.iter().copied())
            .collect();
        let slot = palette::assign_letter(&create.letters_used, &held);
        create.letters_used.push(slot);
        slot
    }

    /// Reserve `count` letters at once, in listed order.
    pub fn reserve_letters(&self, count: usize) -> Vec<i32> {
        let mut create = self.create.lock().unwrap_or_else(|e| e.into_inner());
        let mut slots = Vec::with_capacity(count);
        for _ in 0..count {
            let s = self.next_color_slot(&mut create, &slots);
            slots.push(s);
        }
        slots
    }

    fn track_agent(&self, context: Arc<AgentContext>) {
        let mut agents = self.agents.lock().unwrap_or_else(|e| e.into_inner());
        agents.push(context);
        // Evict the oldest finished agents only: a running agent must stay findable.
        let mut i = 0;
        while agents.len() > MAX_RETAINED_AGENTS && i < agents.len() {
            if agents[i].is_active() {
                i += 1;
            } else {
                agents.remove(i);
            }
        }
    }

    pub fn get_all_agents(&self) -> Vec<Arc<AgentContext>> {
        self.agents
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Agents that are running or pending.
    pub fn get_running_agents(&self) -> Vec<Arc<AgentContext>> {
        self.get_all_agents()
            .into_iter()
            .filter(|a| a.is_active())
            .collect()
    }

    // ── parallel batches ─────────────────────────────────────────────────────

    /// Run a batch concurrently (bounded by agent.maxConcurrent); results in batch order. Err:
    /// a bad `after` list, or the batch does not fit under agent.maxAgents (nothing ran).
    pub async fn spawn_parallel(
        self: &Arc<Self>,
        specs: &[ParallelAgentSpec],
        depth: i32,
        ct: &CancelToken,
    ) -> Result<Vec<Arc<AgentContext>>, String> {
        if let Some(error) = dependency_error(specs) {
            return Err(error);
        }
        let order = start_order(specs);
        let first_position = {
            let mut create = self.create.lock().unwrap_or_else(|e| e.into_inner());
            Self::try_reserve_positions(
                &mut create,
                self.config().agent.max_agents,
                specs.len() as i32,
            )
        };
        let Some(first_position) = first_position else {
            return Err(self.cap_error(specs.len() as i32).unwrap_or_else(|| {
                format!("Agent cap ({}) reached.", self.config().agent.max_agents)
            }));
        };
        let letters = self.reserve_letters(specs.len());
        let heavy = order
            .iter()
            .copied()
            .find(|&i| specs[i].after.as_ref().is_none_or(|a| a.is_empty()))
            .filter(|_| specs.len() >= 2 && self.provider.uses_slots());
        let gate = Arc::new(tokio::sync::Semaphore::new(
            self.config().agent.max_concurrent.max(1) as usize,
        ));
        let done: Vec<tokio::sync::watch::Sender<Option<Arc<AgentContext>>>> = specs
            .iter()
            .map(|_| tokio::sync::watch::channel(None).0)
            .collect();

        let run = |i: usize, placed: Option<tokio::sync::oneshot::Sender<()>>| {
            let is_heavy = heavy == Some(i);
            let me = self.clone();
            let gate = gate.clone();
            let done_tx = done[i].clone();
            let deps: Vec<tokio::sync::watch::Receiver<Option<Arc<AgentContext>>>> = specs[i]
                .after
                .iter()
                .flatten()
                .copied()
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .map(|d| done[d].subscribe())
                .collect();
            let mut spec = specs[i].clone();
            let letter = letters[i];
            let position = first_position + i as i32;
            let ct = ct.clone();
            async move {
                // Dropping the sender (however this task ends) also counts as placed.
                let placed = std::sync::Mutex::new(placed);
                let mut finished = Vec::new();
                for mut rx in deps {
                    let dep = loop {
                        if let Some(d) = rx.borrow().clone() {
                            break Some(d);
                        }
                        if rx.changed().await.is_err() {
                            break rx.borrow().clone();
                        }
                    };
                    if let Some(d) = dep {
                        finished.push(d);
                    }
                }
                let result = if let Some(failed) = finished.iter().find(|d| {
                    !matches!(
                        d.status(),
                        AgentStatus::Completed | AgentStatus::CompletedPartial
                    )
                }) {
                    let reason = format!(
                        "Skipped: it waits for {} ({}), which did not finish ({}).",
                        failed.tag(),
                        failed.label(),
                        failed.status().as_str()
                    );
                    me.skipped(&spec, depth, reason, Some(letter), Some(position))
                } else {
                    if !finished.is_empty() {
                        spec.task = with_dependency_reports(&spec.task, &finished);
                    }
                    let _permit = gate.acquire().await;
                    let on_placed = placed.lock().unwrap_or_else(|e| e.into_inner()).take();
                    me.spawn_agent_with(
                        &spec.task,
                        &spec.agent_type,
                        depth,
                        &ct,
                        SpawnOptions {
                            label: spec.label.clone(),
                            model: spec.model.clone(),
                            heavy: is_heavy,
                            on_placed: on_placed.map(|tx| {
                                Box::new(move || {
                                    let _ = tx.send(());
                                }) as Box<dyn FnOnce() + Send>
                            }),
                            letter_slot: Some(letter),
                            schedule_position: Some(position),
                            ..SpawnOptions::default()
                        },
                    )
                    .await
                };
                drop(placed);
                let _ = done_tx.send(Some(result.clone()));
                (i, result)
            }
        };
        let mut results: Vec<Option<Arc<AgentContext>>> = vec![None; specs.len()];
        let mut futures = Vec::new();
        for &i in &order {
            if heavy == Some(i) {
                // The heavy task takes its copy before any other task asks for a slot.
                let (tx, rx) = tokio::sync::oneshot::channel();
                let mut fut = Box::pin(run(i, Some(tx)));
                tokio::select! {
                    biased;
                    (i, ctx) = &mut fut => {
                        results[i] = Some(ctx);
                        continue;
                    }
                    _ = rx => {}
                }
                futures.push(futures_util::future::Either::Left(fut));
            } else {
                futures.push(futures_util::future::Either::Right(Box::pin(run(i, None))));
            }
        }
        for (i, ctx) in futures_util::future::join_all(futures).await {
            results[i] = Some(ctx);
        }
        Ok(results
            .into_iter()
            .map(|r| r.expect("every task ran"))
            .collect())
    }

    /// A batch task that never ran (its dependency failed).
    fn skipped(
        &self,
        spec: &ParallelAgentSpec,
        depth: i32,
        reason: String,
        letter: Option<i32>,
        position: Option<i32>,
    ) -> Arc<AgentContext> {
        let ctx = {
            let mut create = self.create.lock().unwrap_or_else(|e| e.into_inner());
            create.next_number += 1;
            let number = create.next_number;
            let color_slot = letter.unwrap_or_else(|| self.next_color_slot(&mut create, &[]));
            let ctx = Arc::new(AgentContext::new(AgentSpec {
                number,
                task: spec.task.clone(),
                label: labels::derive(
                    spec.label.as_deref(),
                    Some(&spec.task),
                    Some(&spec.agent_type),
                ),
                color_slot,
                agent_type: spec.agent_type.clone(),
                depth,
                caller_depth: Self::current_depth(),
                schedule_position: position,
                ..AgentSpec::default()
            }));
            {
                let mut s = ctx.state();
                let now = SystemTime::now();
                s.started_at = Some(now);
                s.completed_at = Some(now);
                s.status = AgentStatus::Failed;
                s.error = Some(reason.clone());
                s.result = Some(reason.clone());
            }
            self.track_agent(ctx.clone());
            ctx
        };
        tracing::info!("Sub-agent #{} skipped: {reason}", ctx.number);
        self.raise(AgentEvent::Completed {
            agent_id: ctx.id.clone(),
            status: ctx.status(),
            iterations: 0,
        });
        ctx
    }

    // ── one agent's run ──────────────────────────────────────────────────────

    /// Run (or resume) an agent to a final state: status, timeout, cancellation and failure
    /// handling, completion event. Never fails for agent-level errors.
    async fn run_context(
        self: &Arc<Self>,
        context: &Arc<AgentContext>,
        type_def: &AgentTypeDefinition,
        depth: i32,
        resume_message: Option<&str>,
        ct: &CancelToken,
    ) {
        // A model given for this spawn wins over its type's model (super::model_choice).
        let choice = context.model_choice();
        let overridden;
        let type_def = if choice.source == super::model_choice::AgentModelSource::Spawn
            && type_def.model.is_some()
        {
            overridden = AgentTypeDefinition {
                model: None,
                ..type_def.clone()
            };
            &overridden
        } else {
            type_def
        };
        let timeout_seconds = context
            .timeout_seconds_override
            .or(type_def.timeout_seconds)
            .unwrap_or(self.config().agent.timeout_seconds);
        let mut client = self.client_for_type(type_def);
        let mut route: Option<ProviderRoute> = None;
        // The agent's own slot or provider client: its flow's app-wide calls go there too.
        let mut own_client: Option<Arc<dyn AgentChatClient>> = None;
        if type_def.model.is_none()
            && let Some(provider_name) = context.provider()
        {
            match self.provider.provider_route(&provider_name) {
                Some(r) => {
                    client = Arc::new(super::client::PinnedModelClient::new(
                        r.client.clone(),
                        r.model.clone(),
                    ));
                    context.state().provider_model = Some(r.model.clone());
                    own_client = Some(client.clone());
                    route = Some(r);
                }
                None => {
                    context.transcript.add(
                        super::transcript::AgentTranscriptKind::Status,
                        &format!(
                            "provider {provider_name} unavailable; running on the local model"
                        ),
                        true,
                    );
                    let mut s = context.state();
                    s.provider = None;
                    s.model_tag = Some(crate::config::AgentConfig::LOCAL_PROVIDER.into());
                }
            }
        }
        self.provider.note_type(context, type_def);

        let agent_ct = ct.child();
        {
            let mut s = context.state();
            s.cancellation = Some(agent_ct.clone());
            s.status = AgentStatus::Running;
            s.completed_at = None;
            s.time_limit_seconds = None;
            s.wait_credit = Duration::ZERO;
            s.stopped_by_caller = false;
        }
        // Dropped before it finishes (the Lead's turn stopped while this agent ran inside one of
        // its tool calls, or its task aborted): end it as cancelled rather than leave it running.
        let mut guard = DroppedRunGuard {
            me: Some(self.clone()),
            context: context.clone(),
            type_def: type_def.clone(),
            agent_ct: agent_ct.clone(),
        };
        tracing::info!(
            "{} {} sub-agent #{} {} (depth {depth}): {}",
            if resume_message.is_none() {
                "Spawning"
            } else {
                "Resuming"
            },
            type_def.name,
            context.number,
            context.id,
            context.task
        );
        let spawner = Self::current_agent();
        self.raise(AgentEvent::Started {
            agent_id: context.id.clone(),
            context: context.clone(),
        });

        // A slot first (may queue): the agent's timeout starts once it can run.
        let mut on_slot = false;
        // Per-model leases (router mode): the model this agent runs on, alias resolved. A type
        // model that names a provider of its own ("provider/model") keeps that client.
        let own_provider_model = type_def
            .model
            .as_deref()
            .is_some_and(|m| self.provider.client_for_model(m).is_some());
        let lease_model = (self.provider.leases_per_model()
            && context.provider().is_none()
            && !own_provider_model)
            .then(|| type_def.model.clone().or_else(|| choice.model.clone()))
            .flatten()
            .map(|m| self.resolve_model_alias(&m))
            .filter(|m| !m.trim().is_empty());
        if lease_model.is_some() || (type_def.model.is_none() && context.provider().is_none()) {
            let waiting_ctx = context.clone();
            let me = self.clone();
            let waiting = move || {
                {
                    let mut s = waiting_ctx.state();
                    s.status = AgentStatus::Pending;
                    s.current_activity = Some(WAITING_FOR_SLOT.into());
                }
                waiting_ctx.transcript.add(
                    super::transcript::AgentTranscriptKind::Status,
                    "waiting for a free inference slot",
                    false,
                );
                me.raise(AgentEvent::ProgressReported {
                    agent_id: waiting_ctx.id.clone(),
                    fraction: waiting_ctx.reported_progress().unwrap_or(0.0),
                    note: waiting_ctx.progress_note(),
                });
            };
            // Router mode: a lane (or engine session) of the agent's own model; else a slot
            // of the session's model for agents on it.
            let lease = match &lease_model {
                Some(model) => tokio::select! {
                    l = self.provider.acquire_model(context, model, spawner.as_ref(), &waiting) => Some(l),
                    _ = agent_ct.cancelled() => None,
                },
                None => tokio::select! {
                    l = self.provider.acquire(context, spawner.as_ref(), &waiting) => Some(Ok(l)),
                    _ = agent_ct.cancelled() => None,
                },
            };
            match lease {
                Some(Err(why)) => {
                    tracing::warn!("Sub-agent {} can't start: {why}", context.id);
                    guard.disarm();
                    self.finish_run(context, type_def, RunEnd::Failed(why), &client, &agent_ct)
                        .await;
                    return;
                }
                Some(Ok(Some(lease))) => {
                    on_slot = true;
                    client = lease.client;
                    own_client = Some(client.clone());
                    let mut s = context.state();
                    if s.status == AgentStatus::Pending {
                        s.status = AgentStatus::Running;
                    }
                    if s.current_activity.as_deref() == Some(WAITING_FOR_SLOT) {
                        s.current_activity = Some("starting".into());
                    }
                    if lease.slot.is_some() {
                        s.last_slot = lease.slot.clone();
                    }
                    s.slot = lease.slot;
                    drop(s);
                    if let Some(note) = lease.note {
                        context.transcript.add(
                            super::transcript::AgentTranscriptKind::Status,
                            &note,
                            false,
                        );
                    }
                }
                Some(Ok(None)) => {}
                None => {
                    guard.disarm();
                    self.finish_run(
                        context,
                        type_def,
                        RunEnd::Cancelled(ct.is_cancelled()),
                        &client,
                        &agent_ct,
                    )
                    .await;
                    return;
                }
            }
        }
        context.signal_placed();
        // On the session's client its requests name the agent's model (the Lead's choice when
        // it was spawned, or its own); a slot is a copy of one model, a provider or type model
        // has its own.
        // (The default model is the client's own: nothing to name.)
        let request_model = (type_def.model.is_none()
            && context.provider().is_none()
            && !on_slot
            && choice.source != super::model_choice::AgentModelSource::Default)
            .then(|| choice.model.clone())
            .flatten();
        if on_slot
            && lease_model.is_none()
            && choice.source == super::model_choice::AgentModelSource::Spawn
            && let Some(m) = &choice.model
        {
            context.transcript.add(
                super::transcript::AgentTranscriptKind::Status,
                &format!("model {m} not applied: it runs on a copy of the local model"),
                false,
            );
        }
        context.state().request_model = request_model;

        let ambient = self.provider.ambient_backend(own_client.as_ref());
        let run = self.run_agent(
            context,
            type_def,
            depth,
            client.clone(),
            route.as_ref(),
            resume_message,
        );
        let run = async move {
            match ambient {
                Some(backend) => crate::slots::SlotRuntime::with_ambient(backend, run).await,
                None => run.await,
            }
        };
        let end = tokio::select! {
            r = run => match r {
                Ok(()) => RunEnd::Done,
                Err(e) => RunEnd::Failed(e),
            },
            _ = agent_ct.cancelled() => RunEnd::Cancelled(ct.is_cancelled()),
            _ = background::time_limit(context, Duration::from_secs(timeout_seconds.max(0) as u64)) => RunEnd::TimedOut(timeout_seconds),
        };
        guard.disarm();
        self.finish_run(context, type_def, end, &client, &agent_ct)
            .await;
    }

    async fn finish_run(
        self: &Arc<Self>,
        context: &Arc<AgentContext>,
        type_def: &AgentTypeDefinition,
        end: RunEnd,
        client: &Arc<dyn AgentChatClient>,
        agent_ct: &CancelToken,
    ) {
        match end {
            RunEnd::Done => {
                let mut s = context.state();
                // run_agent sets CompletedPartial itself on iteration exhaustion.
                if s.status == AgentStatus::Running {
                    s.status = AgentStatus::Completed;
                }
            }
            RunEnd::TimedOut(seconds) => {
                // Out of time is like out of steps: the agent comes back INCOMPLETE with a
                // Completed / Remaining report (one short extra request).
                tracing::warn!("Sub-agent {} timed out after {seconds}s", context.id);
                {
                    let mut s = context.state();
                    s.status = AgentStatus::CompletedPartial;
                    s.time_limit_seconds = Some(seconds);
                    s.current_activity = Some("summarizing".into());
                }
                close_open_tool_calls(
                    context,
                    &format!("Not run: the agent's time limit ({seconds} s) was reached."),
                );
                let tools = context.state().request_tools.clone().unwrap_or_default();
                let grace = *self
                    .timeout_report_grace
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let request = time_limit_report_request(seconds);
                let report = tokio::select! {
                    r = self.request_final_summary(context, type_def, client, &tools, Some(&request)) => r,
                    _ = tokio::time::sleep(grace) => None,
                    _ = agent_ct.cancelled() => None,
                };
                let header = format!(
                    "Agent timed out after {seconds} seconds ({} iterations).",
                    context.iteration_count()
                );
                let report = report.unwrap_or_else(|| timeout_report(context, Some(&header)));
                context.state().result = Some(report);
            }
            RunEnd::Cancelled(by_parent) => {
                let mut s = context.state();
                s.status = AgentStatus::Cancelled;
                s.error = Some(if by_parent {
                    CANCELLED_BY_PARENT.into()
                } else {
                    "Agent was cancelled by the user.".into()
                });
            }
            RunEnd::Failed(message) => {
                tracing::error!("Sub-agent {} failed: {message}", context.id);
                let mut s = context.state();
                s.status = AgentStatus::Failed;
                s.error = Some(message);
            }
        }

        context.signal_placed();
        self.provider.release(context).await;
        {
            let mut s = context.state();
            s.slot = None;
        }
        tracing::info!(
            "Sub-agent #{} {} finished: {} after {} iterations",
            context.number,
            type_def.name,
            context.status().as_str(),
            context.iteration_count()
        );
        let mut lead_note = None;
        {
            let mut s = context.state();
            s.completed_at = Some(SystemTime::now());
            s.cancellation = None;
            s.current_activity = None;
            if !context.full_result
                && let Some(long) = s.result.as_ref().filter(|r| len16(r) > MAX_RESULT_CHARS)
            {
                let total = len16(long);
                s.result = Some(format!(
                    "{}\n\n[Result truncated \u{2014} {} more chars omitted]",
                    take16(long, MAX_RESULT_CHARS),
                    crate::chat::n0((total - MAX_RESULT_CHARS) as i64)
                ));
            }
        }
        // Whoever reads the result (the Lead) learns what the user told the agent meanwhile.
        if let Some(told) = user_messages_note(&context.take_user_messages()) {
            let mut s = context.state();
            s.result = Some(match s.result.as_deref() {
                Some(r) if !r.is_empty() => format!("{r}\n\n{told}"),
                _ => told,
            });
        }
        if context.state().resumed_by_user {
            context.state().resumed_by_user = false;
            if context.origin != AgentOrigin::User {
                let reply = {
                    let s = context.state();
                    s.result
                        .clone()
                        .or(s.error.clone())
                        .unwrap_or_else(|| "(no reply)".into())
                };
                let note = format!(
                    "[The user messaged {} ({}) directly after it finished. Its reply ({}):\n{}]",
                    context.tag(),
                    context.label(),
                    state_word(context),
                    truncate3(&reply, 3000)
                );
                // A background agent's caller hears of it through its inbox instead.
                if !context.is_background() {
                    self.user_agent_notes
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_back(note.clone());
                }
                lead_note = Some(note);
            }
        }
        // The result string is what the parent consumes; drop the transcript unless the agent
        // may be resumed.
        if !context.retain_conversation {
            context.state().conversation.clear();
        }
        let (status, error, iterations) = {
            let s = context.state();
            (s.status, s.error.clone(), s.iteration_count)
        };
        let line = match status {
            AgentStatus::Completed => format!("completed ({iterations} iterations)"),
            AgentStatus::CompletedPartial => format!(
                "stopped at its {} \u{2014} partial result",
                context.limit_description()
            ),
            AgentStatus::Cancelled => error.clone().unwrap_or_else(|| "cancelled".into()),
            _ => format!("failed: {}", error.clone().unwrap_or_default()),
        };
        context.transcript.add(
            super::transcript::AgentTranscriptKind::Status,
            &line,
            status == AgentStatus::Failed,
        );
        // A background agent's report is in its caller's inbox before anyone waiting on it
        // hears it finished.
        if context.is_background() {
            self.on_background_finished(context, lead_note.as_deref());
        }
        context.notify_finished();
        self.raise(AgentEvent::Completed {
            agent_id: context.id.clone(),
            status,
            iterations,
        });
        if let Some(note) = lead_note {
            let handlers: Vec<_> = self
                .user_agent_replied
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            for h in handlers {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h(context, &note)))
                    .is_err()
                {
                    tracing::warn!("UserAgentReplied handler threw");
                }
            }
        }
    }

    /// The client for an agent type: its model reference when set and resolvable, else the
    /// default client.
    fn client_for_type(&self, type_def: &AgentTypeDefinition) -> Arc<dyn AgentChatClient> {
        if let Some(model) = &type_def.model {
            match self.provider.client_for_model(model) {
                Some(c) => return c,
                // Router mode: the router serves every model and alias by name, so the
                // default client asks for this one (a Team member's model). Without this the
                // agent asked for the session's configured model, which the router may not
                // have loaded (a 503 at once).
                None if self.config().lm_studio.is_router() => {
                    return Arc::new(super::client::PinnedModelClient::new(
                        self.provider.default_client(),
                        model.clone(),
                    ));
                }
                None => tracing::warn!(
                    "Agent type {} requests model '{model}' but it could not be resolved; using default client.",
                    type_def.name
                ),
            }
        }
        self.provider.default_client()
    }

    /// The tools of an agent type: all when it is unrestricted, else the allowed ones plus the
    /// always-allowed progress tools.
    pub fn filter_tools_for_type(&self, type_def: &AgentTypeDefinition) -> Vec<ToolDefinition> {
        let tools = self.tools();
        match &type_def.allowed_tools {
            None => tools,
            Some(allowed) => tools
                .into_iter()
                .filter(|t| {
                    allowed.iter().any(|a| a.eq_ignore_ascii_case(&t.name))
                        || is_progress_tool(&t.name)
                })
                .collect(),
        }
    }

    /// The model-facing loop of one agent (`RunAgentAsync`). Err = the agent failed.
    async fn run_agent(
        self: &Arc<Self>,
        context: &Arc<AgentContext>,
        type_def: &AgentTypeDefinition,
        depth: i32,
        client: Arc<dyn AgentChatClient>,
        route: Option<&ProviderRoute>,
        resume_message: Option<&str>,
    ) -> Result<(), String> {
        let ambient = Ambient {
            depth: depth + 1,
            agent: Some(context.clone()),
        };
        AMBIENT
            .scope(
                ambient,
                self.run_agent_inner(context, type_def, depth, client, route, resume_message),
            )
            .await
    }

    async fn run_agent_inner(
        self: &Arc<Self>,
        context: &Arc<AgentContext>,
        type_def: &AgentTypeDefinition,
        depth: i32,
        client: Arc<dyn AgentChatClient>,
        route: Option<&ProviderRoute>,
        resume_message: Option<&str>,
    ) -> Result<(), String> {
        let default_model = type_def.model.is_none() && context.provider().is_none();
        let max_iterations = context.max_iterations_override.unwrap_or_else(|| {
            iterations_for(&self.config(), &type_def.name, type_def.max_iterations)
        });
        {
            let mut s = context.state();
            s.max_iterations = max_iterations;
            s.iteration_count = 0;
        }
        let mut reasoning = if default_model {
            AdaptiveReasoning::for_config(&self.config().agent.reasoning, false)
        } else {
            None
        };

        let mut filtered = self.filter_tools_for_type(type_def);
        let next_depth = depth + 1;
        if next_depth >= self.config().agent.max_spawn_depth {
            filtered.retain(|t| !activity::is_agent_tool(&t.name));
        }
        // Background tools: the starting side only where the Lead has them, tell_lead and
        // ask_lead only for an agent that runs in the background.
        background::filter_tools(&mut filtered, context, &self.config(), next_depth);
        let native = self.config().lm_studio.native_tool_calling;
        // Every request (the final summary included) sends the same tools.
        let request_tools: Vec<ToolDefinition> = if native { filtered.clone() } else { Vec::new() };
        context.state().request_tools = Some(request_tools.clone());
        let context_config = self.context_for(route);

        match resume_message {
            None => {
                let mut system_prompt = self.build_system_prompt(context, type_def, &filtered);
                if !native {
                    system_prompt = append_text_tool_instructions(&system_prompt, &filtered);
                }
                let mut user = if self.config().agent.preload_brief_files {
                    brief_files::append(&context.task, &self.cwd)
                } else {
                    context.task.clone()
                };
                if let Some(extra) = self.turn_context(type_def, true).await {
                    user.push_str("\n\n");
                    user.push_str(&extra);
                }
                let mut s = context.state();
                s.conversation.add_system_message(system_prompt);
                s.conversation.add_user_message(user);
                drop(s);
                context.transcript.add(
                    super::transcript::AgentTranscriptKind::Task,
                    &context.task,
                    false,
                );
            }
            Some(message) => {
                // A follow-up after a long pause: make the re-read short first (no model call).
                let idle = context
                    .state()
                    .last_request_at
                    .map(|t| t.elapsed())
                    .unwrap_or(Duration::MAX);
                let resume_idle = *self
                    .resume_compaction_idle
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if context_config.auto_compact_enabled
                    && context_config.thinking_aware_compaction
                    && idle >= resume_idle
                {
                    let settings = CompactionSettings::from_config(&context_config);
                    let mut s = context.state();
                    let before = s
                        .conversation
                        .estimate_context_tokens(context_config.chars_per_token);
                    if before > settings.keep_recent_tokens * 3 / 2 {
                        let reclaimed = planner::compact_for_resume(
                            &mut s.conversation,
                            &settings,
                            &context_config,
                        );
                        if reclaimed > 0 {
                            drop(s);
                            tracing::info!(
                                "Compaction (resume) for agent {}: ~{before} tokens before its follow-up",
                                context.id
                            );
                            context.transcript.add(
                                super::transcript::AgentTranscriptKind::Status,
                                &format!(
                                    "compacted context (~{} tokens of old reasoning and output dropped)",
                                    crate::chat::n0(i64::from(reclaimed))
                                ),
                                false,
                            );
                        }
                    }
                }
                let with_context = match self.turn_context(type_def, false).await {
                    Some(extra) => format!("{message}\n\n{extra}"),
                    None => message.to_string(),
                };
                context.state().conversation.add_user_message(with_context);
                let from = if context.state().resumed_by_user {
                    "user"
                } else {
                    "lead"
                };
                context.transcript.add_message(message, from);
                self.raise(AgentEvent::MessageDelivered {
                    agent_id: context.id.clone(),
                    message: message.to_string(),
                });
            }
        }

        let tool_timeout =
            Duration::from_secs(self.config().agent.tool_timeout_seconds.max(1) as u64);
        let mut narration = String::new();
        // A read-only agent (the planner) has a hard limit: no extensions.
        let mut budget = StepBudget::new(
            max_iterations,
            if context.read_only {
                0
            } else {
                self.config().agent.iteration_extensions
            },
        );
        let mut budget_notice: Option<String> = None;
        let mut cut_offs_in_a_row = 0;
        let mut reasoning_cap = if self.use_streaming() && default_model {
            ReasoningCap::for_config(&self.config(), false)
        } else {
            None
        };
        let peer_guard_on =
            self.config().agent.peer_mode && self.config().agent.peer_repetition_guard;

        let mut idle_wakes = 0;
        let mut iteration: i32 = 0;
        while iteration < budget.max() {
            {
                let mut s = context.state();
                s.iteration_count = iteration + 1;
                s.current_activity = Some("thinking".into());
            }
            let step = iteration + 1;
            tracing::debug!(
                "Sub-agent #{} {} iteration {step}/{}",
                context.number,
                type_def.name,
                budget.max()
            );
            self.raise(AgentEvent::IterationStarted {
                agent_id: context.id.clone(),
                iteration: step,
                max_iterations: budget.max(),
            });
            self.deliver_queued_messages(context);
            self.deliver_inbox(context);
            if budget_notice.is_none()
                && step > 1
                && let Some(warning) = budget.warning_before(step)
            {
                budget_notice = Some(if context.read_only {
                    read_only_wrap_up_notice(step_budget::WARN_STEPS_LEFT, step, budget.max())
                } else {
                    warning
                });
            }
            if let Some(notice) = budget_notice.take() {
                context
                    .state()
                    .conversation
                    .add_user_message(notice.clone());
                context.transcript.add(
                    super::transcript::AgentTranscriptKind::Status,
                    &notice,
                    false,
                );
            }
            self.maybe_compact(context, &context_config, Some(budget.max() - iteration))
                .await;

            let mut options = ChatOptions {
                temperature: Some(self.config().lm_studio.temperature),
                max_output_tokens: self.max_output_tokens_for(context, route),
                tools: request_tools.clone(),
                model: context.state().request_model.clone(),
                model_from_client: true,
                ..ChatOptions::default()
            };
            self.apply_request_parameters(&mut options, type_def, context);
            if let Some(r) = reasoning.as_mut()
                && r.should_skip(context.state().conversation.messages())
            {
                request_parameters::skip_thinking(&mut options);
            }

            let mut guard = peer_guard_on.then(RepetitionDetector::new);
            if let Some(cap) = reasoning_cap.as_mut() {
                cap.begin_request();
            }
            let mut mark = context.state().conversation.mark();
            let mut response = self
                .get_response(
                    context,
                    &client,
                    &options,
                    guard.as_mut(),
                    reasoning_cap.as_mut(),
                )
                .await?;
            // The cap stopped a request that was still only thinking: ask again (append only).
            while let Some(cap) = reasoning_cap.as_mut().filter(|c| c.fired()) {
                tracing::info!(
                    "Reasoning cap: agent #{} step {step} cut at {} reasoning tokens (limit {}, fire {}/{})",
                    context.number,
                    cap.reasoning_tokens(),
                    cap.max_step_tokens(),
                    cap.fires_this_step(),
                    cap.retries()
                );
                context.transcript.add(
                    super::transcript::AgentTranscriptKind::Status,
                    &cap.describe(),
                    false,
                );
                cap.reask(context.state().conversation.messages_mut());
                mark = context.state().conversation.mark();
                guard = peer_guard_on.then(RepetitionDetector::new);
                cap.begin_request();
                response = self
                    .get_response(
                        context,
                        &client,
                        &options,
                        guard.as_mut(),
                        reasoning_cap.as_mut(),
                    )
                    .await?;
            }
            {
                let mut s = context.state();
                s.last_request_at = Some(Instant::now());
                if let Some(tokens) = Conversation::prompt_tokens_of(&response.usage) {
                    s.conversation.record_prompt_usage_at(tokens, mark);
                }
            }

            let has_native_calls = !response.tool_calls.is_empty();
            let found = guard.as_ref().and_then(|g| g.found().map(str::to_string));
            if guard.is_some()
                && (found.is_some()
                    || (was_cut_off(&response, &options)
                        && !has_native_calls
                        && !(self.text_tool_calls.load(Ordering::SeqCst)
                            && !tool_call_parser::parse_tool_calls_from_text(&response.text)
                                .is_empty())))
            {
                cut_offs_in_a_row += 1;
                context
                    .state()
                    .conversation
                    .add_assistant_message(cut_off_stub(&response.text, found.as_deref()));
                let limit = self.config().agent.peer_max_cut_offs_in_a_row;
                if (limit > 0 && cut_offs_in_a_row >= limit) || iteration >= budget.max() - 1 {
                    tracing::warn!(
                        "Sub-agent #{}: {cut_offs_in_a_row} replies in a row stopped or cut off; ending with a partial report",
                        context.number
                    );
                    context.transcript.add(
                        super::transcript::AgentTranscriptKind::Status,
                        &format!(
                            "{cut_offs_in_a_row} replies in a row stopped or cut off; stopping"
                        ),
                        false,
                    );
                    break;
                }
                let notice = match &found {
                    Some(unit) => repetition_notice(&truncate3(unit.trim(), 60)),
                    None => format!(
                        "{} {CUT_OFF_NO_REPEAT_HINT}",
                        output_cut_off_notice(options.max_output_tokens)
                    ),
                };
                context
                    .state()
                    .conversation
                    .add_user_message(notice.clone());
                context.transcript.add(
                    super::transcript::AgentTranscriptKind::Status,
                    &notice,
                    false,
                );
                iteration += 1;
                continue;
            }
            cut_offs_in_a_row = 0;

            let mut message = response.to_message();
            // `ToChatResponse` coalesces the streamed text parts into one.
            message.leading_empty_part = false;
            context.state().conversation.add_message(message);
            let mut response_text = String::new();
            if !response.text.trim().is_empty() {
                response_text.push_str(&response.text);
                response_text.push_str(NEWLINE);
            }
            if !response_text.is_empty() {
                narration.push_str(&response_text);
                narration.push_str(NEWLINE);
                context.transcript.add(
                    super::transcript::AgentTranscriptKind::AssistantText,
                    &response_text,
                    false,
                );
                self.record_progress(context, &response_text);
            }

            if !has_native_calls {
                if self.text_tool_calls.load(Ordering::SeqCst) && !response_text.is_empty() {
                    let parsed = tool_call_parser::parse_tool_calls_from_text(&response_text);
                    if !parsed.is_empty() {
                        let calls: Vec<ToolCall> = parsed
                            .iter()
                            .map(|p| ToolCall {
                                id: p.id.clone(),
                                name: p.name.clone(),
                                arguments: Value::Object(p.arguments.clone()).to_string(),
                            })
                            .collect();
                        budget.record_calls(&calls);
                        self.execute_text_tool_calls(
                            context,
                            type_def,
                            &calls,
                            next_depth,
                            tool_timeout,
                        )
                        .await;
                        budget_notice = self.extend_at_limit(context, &mut budget, iteration);
                        iteration += 1;
                        continue;
                    }
                }
                // Cut off at the output limit: nothing ran; tell the agent to split the work.
                if was_cut_off(&response, &options) && iteration < budget.max() - 1 {
                    let notice = output_cut_off_notice(options.max_output_tokens);
                    tracing::info!(
                        "Sub-agent #{} reply was cut off at the output limit; asking it to continue in smaller pieces",
                        context.number
                    );
                    context
                        .state()
                        .conversation
                        .add_user_message(notice.clone());
                    context.transcript.add(
                        super::transcript::AgentTranscriptKind::Status,
                        &notice,
                        false,
                    );
                    iteration += 1;
                    continue;
                }
                // A message arrived while it wrote its answer: let it react.
                if context.pending_message_count() > 0 && iteration < budget.max() - 1 {
                    iteration += 1;
                    continue;
                }
                // A sub-lead with background agents still running (or news from them not
                // read yet) waits for them before it reports: idle, at its own level.
                if iteration < budget.max() - 1 && self.idle_wait(context, &mut idle_wakes).await {
                    iteration += 1;
                    continue;
                }
                let final_text = activity::strip_progress_markers(Some(&response_text));
                context.state().result = Some(if final_text.is_empty() {
                    activity::strip_progress_markers(Some(&narration))
                } else {
                    final_text
                });
                return Ok(());
            }

            budget.record_calls(&response.tool_calls);
            let mut round: Vec<(String, bool)> = Vec::with_capacity(response.tool_calls.len());
            for call in &response.tool_calls {
                let args = native_args_json(&call.arguments);
                let mut result = self
                    .execute_tool_call(context, type_def, call, &args, next_depth, tool_timeout)
                    .await;
                round.push((call.name.clone(), context.state().last_tool_call_failed));
                if self.config().agent.repeat_call_notes {
                    let note = {
                        let s = context.state();
                        crate::chat::repeat_call_note::note_for(
                            s.conversation.messages(),
                            call,
                            &result,
                        )
                    };
                    if let Some(note) = note {
                        tracing::info!(
                            "Agent {} repeated a {} call with no change",
                            context.id,
                            call.name
                        );
                        result.push_str(&note);
                    }
                }
                // Images the tool returned go next to its result (`AddToolResult`).
                let images = self
                    .tool_images
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&call.id)
                    .unwrap_or_default();
                context.state().conversation.add_message(
                    ChatMessage::tool_result(call.id.clone(), result).with_images(images),
                );
            }
            if let Some(r) = reasoning.as_mut() {
                let s = context.state();
                r.note_round(&round, s.conversation.messages());
            }
            budget_notice = self.extend_at_limit(context, &mut budget, iteration);
            iteration += 1;
        }

        // Out of steps: salvage the work instead of discarding it.
        {
            let mut s = context.state();
            s.status = AgentStatus::CompletedPartial;
            s.current_activity = Some("summarizing".into());
        }
        let request = if context.read_only {
            Some(READ_ONLY_FINAL_REQUEST.to_string())
        } else if cut_offs_in_a_row > 0 {
            Some(cut_off_final_request())
        } else {
            None
        };
        let summary = self
            .request_final_summary(
                context,
                type_def,
                &client,
                &request_tools,
                request.as_deref(),
            )
            .await;
        let narration = narration.trim().to_string();
        context.state().result = Some(summary.unwrap_or_else(|| {
            if narration.is_empty() {
                "Agent reached maximum iterations without completing.".into()
            } else {
                format!("[Partial result \u{2014} iteration limit reached]\n{narration}")
            }
        }));
        Ok(())
    }

    /// After the last step of the budget: extend it while the agent is still making progress.
    fn extend_at_limit(
        &self,
        context: &AgentContext,
        budget: &mut StepBudget,
        iteration: i32,
    ) -> Option<String> {
        if iteration != budget.max() - 1 {
            return None;
        }
        let notice = budget.try_extend()?;
        context.state().max_iterations = budget.max();
        tracing::info!(
            "Sub-agent #{} reached its step limit while making progress; extended to {} steps",
            context.number,
            budget.max()
        );
        Some(notice)
    }

    /// What a turn of an agent starts with besides its task (LAYOUTS-V2.md 4.1, 4.4): a team
    /// member's notes (on its first turn) and, for the kinds it watches, the "Available to you"
    /// block from the router's live state (every turn, so a layout switch shows on the next).
    async fn turn_context(&self, type_def: &AgentTypeDefinition, first: bool) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if first && type_def.team {
            parts.push(super::team::notes_block(&self.cwd, &type_def.name));
        }
        if !type_def.watches.is_empty() {
            let config = self.config();
            if !config.demo_mode && config.lm_studio.is_router() {
                match crate::router_available::for_config(&config).await {
                    Ok(doc) => {
                        if let Some(b) = crate::router_available::block(&doc, &type_def.watches) {
                            parts.push(b);
                        }
                    }
                    Err(e) => tracing::debug!("available models for {}: {e}", type_def.name),
                }
            }
        }
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    fn build_system_prompt(
        &self,
        context: &AgentContext,
        type_def: &AgentTypeDefinition,
        tools: &[ToolDefinition],
    ) -> String {
        let cwd = self.cwd.display().to_string();
        let factory = self
            .system_prompt_factory
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut prompt = factory.and_then(|f| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                f(type_def, tools, &context.task)
            }))
            .unwrap_or_else(|_| {
                tracing::warn!("Sub-agent system prompt factory failed; using the type's prompt");
                None
            })
        });
        if prompt.is_none() {
            prompt = AgentPromptLoader::load_prompt(type_def, &context.task, &cwd, &self.platform);
        }
        let mut prompt = prompt.unwrap_or_else(|| {
            crate::agent::prompt_constants::platform_lines(&format!(
                "You are a focused sub-agent. Complete the following task and return a concise result.\nTask: {}\n\nCurrent working directory: {cwd}\nPlatform: {}\n\nUse tools to accomplish the task. Be efficient and focused.\nWhen done, provide a clear summary of what you found or accomplished.",
                context.task, self.platform
            ))
        });
        if context.origin == AgentOrigin::User {
            prompt.push_str("\n\nYou run in the background while the user keeps working. Tools that need the user's approval are denied \u{2014} work with what is allowed and say what you couldn't do.");
        }
        let progress_tool = tools
            .iter()
            .map(|t| t.name.as_str())
            .find(|n| is_progress_tool(n));
        if progress_tool == Some(REPORT_PROGRESS_TOOL_NAME)
            && !prompt.contains(REPORT_PROGRESS_TOOL_NAME)
        {
            prompt.push_str("\n\n");
            prompt.push_str(PROGRESS_TOOL_HINT);
        } else if progress_tool.is_none() && !prompt.to_lowercase().contains("[progress") {
            prompt.push_str("\n\n");
            prompt.push_str(PROGRESS_HINT);
        }
        if is_swarm(&self.config()) {
            prompt.push_str("\n\n");
            prompt.push_str(SWARM_WORKER_HINT);
        }
        if let Some(hint) = background::prompt_hint(context, tools) {
            prompt.push_str("\n\n");
            prompt.push_str(&hint);
        }
        prompt
    }

    /// Hand queued user messages to the agent as user turns.
    fn deliver_queued_messages(&self, context: &AgentContext) {
        while let Some((from, message)) = context.try_dequeue_message() {
            let who = if from == "user" {
                "the user"
            } else {
                from.as_str()
            };
            context
                .state()
                .conversation
                .add_user_message(format!("[Message from {who} while you work]\n{message}"));
            context
                .transcript
                .add_message(&message, if from == "user" { "user" } else { "lead" });
            self.raise(AgentEvent::MessageDelivered {
                agent_id: context.id.clone(),
                message,
            });
        }
    }

    fn record_progress(&self, context: &AgentContext, text: &str) {
        let Some((fraction, note)) = activity::try_parse_progress(Some(text)) else {
            return;
        };
        {
            let mut s = context.state();
            if s.reported_progress == Some(fraction) && s.progress_note == note {
                return;
            }
            s.reported_progress = Some(fraction);
            s.progress_note = note.clone();
        }
        self.raise(AgentEvent::ProgressReported {
            agent_id: context.id.clone(),
            fraction,
            note,
        });
    }

    /// One request: streamed when [`Self::use_streaming`] (text deltas reach the transcript, the
    /// repetition guard and the reasoning cap can stop it), else a plain request.
    async fn get_response(
        &self,
        context: &AgentContext,
        client: &Arc<dyn AgentChatClient>,
        options: &ChatOptions,
        mut guard: Option<&mut RepetitionDetector>,
        mut cap: Option<&mut ReasoningCap>,
    ) -> Result<ChatResponse, String> {
        let messages = context.state().conversation.get_messages_for_api();
        if !self.use_streaming() {
            return client
                .complete(&context.id, &messages, options)
                .await
                .map_err(|e| chat_error_message(&e));
        }
        let mut streamed = String::new();
        let mut update_text = String::new();
        let mut update_reasoning = String::new();
        let mut on_event = |e: StreamEvent| -> StreamControl {
            match e {
                StreamEvent::Text(t) => update_text.push_str(&t),
                StreamEvent::Reasoning(r) => update_reasoning.push_str(&r),
                StreamEvent::ToolCallStarted { .. }
                | StreamEvent::Usage(_)
                | StreamEvent::Reconnecting { .. }
                | StreamEvent::Phase(_) => {}
                StreamEvent::UpdateEnd { tool_call_delta } => {
                    let text = std::mem::take(&mut update_text);
                    let reasoning = std::mem::take(&mut update_reasoning);
                    if let Some(g) = guard.as_deref_mut()
                        && (g.add_content(Some(&text)) || g.add_reasoning(Some(&reasoning)))
                    {
                        tracing::warn!(
                            "Sub-agent #{} reply stopped: stuck repeating {}",
                            context.number,
                            truncate3(g.found().unwrap_or_default(), 80)
                        );
                        return StreamControl::Stop;
                    }
                    if let Some(c) = cap.as_deref_mut()
                        && c.observe_update(
                            (!reasoning.is_empty()).then_some(reasoning.as_str()),
                            Some(text.as_str()),
                            tool_call_delta,
                        )
                    {
                        return StreamControl::Stop;
                    }
                    if !text.is_empty() {
                        {
                            let mut s = context.state();
                            if s.current_activity.as_deref() == Some("thinking") {
                                s.current_activity = Some("writing".into());
                            }
                        }
                        context.transcript.raise_delta(&text);
                        streamed.push_str(&text);
                        if text.contains('\n') {
                            self.record_progress(context, &streamed);
                        }
                    }
                }
            }
            StreamControl::Continue
        };
        client
            .stream(&context.id, &messages, options, &mut on_event)
            .await
            .map_err(|e| chat_error_message(&e))
    }

    /// Text-parsed calls: run them and feed the results back as one user message.
    async fn execute_text_tool_calls(
        self: &Arc<Self>,
        context: &Arc<AgentContext>,
        type_def: &AgentTypeDefinition,
        calls: &[ToolCall],
        next_depth: i32,
        tool_timeout: Duration,
    ) {
        let mut parts = Vec::new();
        for call in calls {
            let args = native_args_json(&call.arguments);
            let result = self
                .execute_tool_call(context, type_def, call, &args, next_depth, tool_timeout)
                .await;
            parts.push(format!("[Tool result for {}]\n{result}", call.name));
        }
        context.state().conversation.add_user_message(format!(
            "Here are the results of the tool calls you made:\n\n{}\n\nContinue with the task based on these results. If you need to use more tools, use <tool_call> tags.",
            parts.join("\n\n")
        ));
    }

    /// One tool call: allowed-tool, read-only and spawn-depth checks, the timeout, events.
    async fn execute_tool_call(
        self: &Arc<Self>,
        context: &Arc<AgentContext>,
        type_def: &AgentTypeDefinition,
        call: &ToolCall,
        args: &str,
        next_depth: i32,
        tool_timeout: Duration,
    ) -> String {
        let tool_name = call.name.as_str();
        let described = activity::describe(tool_name, Some(args), Some(&self.cwd));
        context.state().current_activity = Some(described.clone());
        context
            .transcript
            .add_tool_call(&described, tool_name, args);
        self.raise(AgentEvent::ToolCallStarted {
            agent_id: context.id.clone(),
            tool_name: tool_name.to_string(),
            args_preview: truncate3(args, ARGS_PREVIEW_MAX_CHARS),
            activity: Some(described),
        });
        let started = Instant::now();
        let max_depth = self.config().agent.max_spawn_depth;
        let (result, is_error) = if !is_tool_allowed(type_def, tool_name) {
            tracing::warn!(
                "Agent {} ({}) attempted disallowed tool: {tool_name}",
                context.id,
                type_def.name
            );
            let allowed = type_def
                .allowed_tools
                .clone()
                .unwrap_or_else(|| vec!["all".into()]);
            (
                format!(
                    "Tool '{tool_name}' is not available to {} agents. Allowed tools: {}.",
                    type_def.name,
                    allowed.join(", ")
                ),
                true,
            )
        } else if let Some(refusal) = context
            .read_only
            .then(|| read_only_command::refusal(tool_name, args))
            .flatten()
        {
            tracing::info!(
                "Read-only agent {}: refused {tool_name}: {refusal}",
                context.id
            );
            (refusal, true)
        } else if activity::is_agent_tool(tool_name) && next_depth >= max_depth {
            (
                format!("Cannot spawn nested agents: maximum depth ({max_depth}) reached."),
                true,
            )
        } else if let Some(executor) = self.executor() {
            let exec = executor.execute(tool_name, args);
            if activity::is_agent_tool(tool_name) || background::waits_by_itself(tool_name) {
                // Spawn tools manage their own (per-agent) time budget; ask_lead and
                // wait_for_agents their own timeout.
                let r = exec.await;
                self.keep_tool_images(&call.id, &r);
                (r.content, r.is_error)
            } else {
                match tokio::time::timeout(tool_timeout, exec).await {
                    Ok(r) => {
                        self.keep_tool_images(&call.id, &r);
                        (r.content, r.is_error)
                    }
                    Err(_) => {
                        tracing::warn!("Tool {tool_name} timed out in agent {}", context.id);
                        (
                            format!(
                                "Error: Tool '{tool_name}' timed out after {} seconds.",
                                tool_timeout.as_secs()
                            ),
                            true,
                        )
                    }
                }
            }
        } else {
            ("Tool execution not available.".to_string(), true)
        };
        if !is_error && let Some(written) = written_path(tool_name, args) {
            context.record_file_written(&written);
        }
        {
            let mut s = context.state();
            s.last_tool_call_failed = is_error;
            s.current_activity = Some("thinking".into());
        }
        context.transcript.add(
            super::transcript::AgentTranscriptKind::ToolResult,
            &preview_lines(&result, TOOL_RESULT_PREVIEW_LINES),
            is_error,
        );
        self.raise(AgentEvent::ToolCallCompleted {
            agent_id: context.id.clone(),
            tool_name: tool_name.to_string(),
            is_error,
            elapsed_ms: started.elapsed().as_millis() as i64,
        });
        result
    }

    /// Keep the agent's conversation inside its context budget (the main loop's policy).
    async fn maybe_compact(
        &self,
        context: &AgentContext,
        context_config: &crate::config::ContextConfig,
        remaining_steps: Option<i32>,
    ) {
        if !context_config.auto_compact_enabled {
            return;
        }
        let settings = CompactionSettings::from_config(context_config);
        let mut conversation = context.state().conversation.clone();
        let plan = planner::plan(
            &conversation,
            &settings,
            context_config,
            remaining_steps,
            None,
        );
        if plan.action == CompactionAction::None {
            if plan.tokens_before > settings.planned_trigger_tokens {
                tracing::debug!("Compaction check for agent {}: {plan}", context.id);
            }
            return;
        }
        // After a failed summary the model is left out for a few checks; past the hard limit
        // the history is still pruned (no model call).
        let use_model = plan.action != CompactionAction::Full
            || !context.state().compaction_backoff.skip_model();
        if !use_model && !settings.should_compact(plan.tokens_before) {
            tracing::info!(
                "Compaction skipped for agent {}: its last summary failed, backing off",
                context.id
            );
            return;
        }
        tracing::info!("Compaction plan for agent {}: {plan}", context.id);
        context.state().current_activity = Some("compacting".into());
        let compactor = if use_model {
            self.compactor
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        } else {
            None
        };
        let (rewritten, report) = planner::apply(
            &mut conversation,
            &plan,
            context_config,
            compactor.as_deref(),
        )
        .await;
        if compactor.is_some() && plan.action == CompactionAction::Full {
            context.state().compaction_backoff.record(&report);
        }
        tracing::info!(
            "Compaction done for agent {}: ~{} -> ~{} tokens ({})",
            context.id,
            plan.tokens_before,
            conversation.estimate_context_tokens(context_config.chars_per_token),
            plan.action
        );
        context.state().conversation = conversation;
        if rewritten {
            context.transcript.add(
                super::transcript::AgentTranscriptKind::Status,
                "compacted context",
                false,
            );
            self.raise(AgentEvent::Compacted {
                agent_id: context.id.clone(),
            });
        }
    }

    /// The context settings an agent's compaction uses: its provider's window when it has one.
    fn context_for(&self, route: Option<&ProviderRoute>) -> crate::config::ContextConfig {
        let mut c = self.config().context.clone();
        if let Some(window) = route.and_then(|r| r.context_window).filter(|w| *w > 0) {
            c.context_window_size = window;
            c.effective_keep_first_tokens = c.compute_effective_keep_first_tokens();
        }
        c
    }

    /// Sampler and thinking parameters apply to the default client only.
    fn apply_request_parameters(
        &self,
        options: &mut ChatOptions,
        type_def: &AgentTypeDefinition,
        context: &AgentContext,
    ) {
        if type_def.model.is_none() && context.provider().is_none() {
            let config = self.config();
            let request_model = context.state().request_model.clone();
            request_parameters::apply(
                options,
                &config,
                request_model
                    .as_deref()
                    .or(config.lm_studio.primary_model()),
                false,
            );
            request_parameters::apply_effort(
                options,
                self.config().agent.reasoning.effort_for(false).as_deref(),
            );
        } else if context.provider().is_some()
            && let Some(effort) = context.effort.as_deref().filter(|e| !e.trim().is_empty())
        {
            options.set("reasoning_effort", Value::String(effort.to_string()));
        }
    }

    /// The output cap of an agent's requests (peer mode caps it further).
    fn max_output_tokens_for(
        &self,
        context: &AgentContext,
        route: Option<&ProviderRoute>,
    ) -> Option<i32> {
        peer_cap(
            context
                .max_output_tokens_override
                .or(route.and_then(|r| r.max_tokens))
                .or(self.config().lm_studio.max_tokens),
            if self.config().agent.peer_mode {
                self.config().agent.peer_max_tokens
            } else {
                0
            },
        )
    }

    /// One last request for the agent's report (non-streaming, with the agent's own tools so
    /// the prompt prefix stays cached). None on any failure.
    async fn request_final_summary(
        &self,
        context: &AgentContext,
        type_def: &AgentTypeDefinition,
        client: &Arc<dyn AgentChatClient>,
        tools: &[ToolDefinition],
        request: Option<&str>,
    ) -> Option<String> {
        let request = request
            .map(str::to_string)
            .unwrap_or_else(partial_report_request);
        context.state().conversation.add_user_message(request);
        let mut options = ChatOptions {
            temperature: Some(self.config().lm_studio.temperature),
            max_output_tokens: self.max_output_tokens_for(context, None),
            tools: tools.to_vec(),
            model: context.state().request_model.clone(),
            model_from_client: true,
            ..ChatOptions::default()
        };
        self.apply_request_parameters(&mut options, type_def, context);
        let messages = context.state().conversation.get_messages_for_api();
        match client.complete(&context.id, &messages, &options).await {
            Ok(r) => {
                let text = r.text.trim().to_string();
                let why = if context.stopped_at_time_limit() {
                    "time limit"
                } else {
                    "iteration limit"
                };
                (!text.is_empty())
                    .then(|| format!("[Partial result \u{2014} {why} reached]\n{text}"))
            }
            Err(e) => {
                tracing::warn!("Final summary request failed for agent {}: {e}", context.id);
                None
            }
        }
    }
}

/// Ends an agent whose run was dropped before it finished: its token is cancelled, it shows as
/// cancelled at once, and the rest of [`AgentOrchestrator::finish_run`] (its slot released, the
/// completion event) runs on the runtime. Without it the agent stayed "running" for good and
/// kept its slot, and stopping it from its tab did nothing.
struct DroppedRunGuard {
    me: Option<Arc<AgentOrchestrator>>,
    context: Arc<AgentContext>,
    type_def: AgentTypeDefinition,
    agent_ct: CancelToken,
}

impl DroppedRunGuard {
    fn disarm(&mut self) {
        self.me = None;
    }
}

impl Drop for DroppedRunGuard {
    fn drop(&mut self) {
        let Some(me) = self.me.take() else { return };
        self.agent_ct.cancel();
        {
            let mut s = self.context.state();
            s.status = AgentStatus::Cancelled;
            s.error = Some(CANCELLED_BY_PARENT.into());
        }
        tracing::info!(
            "Sub-agent #{} was dropped while running (its caller stopped): cancelled",
            self.context.number
        );
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                let context = self.context.clone();
                let type_def = self.type_def.clone();
                let agent_ct = self.agent_ct.clone();
                handle.spawn(async move {
                    let client = me.client_for_type(&type_def);
                    me.finish_run(
                        &context,
                        &type_def,
                        RunEnd::Cancelled(true),
                        &client,
                        &agent_ct,
                    )
                    .await;
                });
            }
            Err(_) => {
                let mut s = self.context.state();
                s.completed_at = Some(SystemTime::now());
                s.cancellation = None;
                s.current_activity = None;
                s.slot = None;
                drop(s);
                self.context.notify_finished();
            }
        }
    }
}

/// The error of an agent stopped because its caller (the Lead's turn) was.
const CANCELLED_BY_PARENT: &str = "Agent was cancelled.";

enum RunEnd {
    Done,
    TimedOut(i32),
    /// true = the caller's token was cancelled (not the user cancelling this agent).
    Cancelled(bool),
    Failed(String),
}

/// The text a failed request leaves as the agent's error (`ex.Message`).
fn chat_error_message(e: &ChatError) -> String {
    e.to_string()
}

/// Arguments as the C# orchestrator passes them on: the parsed object re-serialized indented
/// (`JsonDefaults.Options`), or `{}` when they are not a JSON object.
pub fn native_args_json(raw: &str) -> String {
    match serde_json::from_str::<Value>(raw) {
        Ok(v @ Value::Object(_)) => {
            crate::config::dotnet_json::to_string_dotnet(&v).unwrap_or_else(|_| "{}".into())
        }
        _ => "{}".into(),
    }
}

/// Text-mode results: the tool list (compact signatures) and the shared text tool-calling
/// instructions appended to a sub-agent prompt.
fn append_text_tool_instructions(prompt: &str, tools: &[ToolDefinition]) -> String {
    let mut sb = prompt.to_string();
    let list: Vec<String> = tools
        .iter()
        .map(|t| {
            format!(
                "  - {}",
                crate::agent::prompts::format_signature(
                    &t.name,
                    Some(&t.description),
                    &t.parameters
                )
            )
        })
        .collect();
    let list = list.join("\n");
    if !list.trim().is_empty() {
        sb.push_str(NEWLINE);
        sb.push_str(NEWLINE);
        sb.push_str("TOOLS AVAILABLE:");
        sb.push_str(NEWLINE);
        sb.push_str(&list);
        sb.push_str(NEWLINE);
    }
    sb.push_str(NEWLINE);
    sb.push_str(&crate::agent::prompt_constants::platform_lines(
        crate::config::prompt_manager::TEXT_TOOL_CALL_INSTRUCTIONS,
    ));
    sb
}

/// Give every tool call of the last assistant message a result, so the conversation is valid
/// for one more request after a step was cut off.
fn close_open_tool_calls(context: &AgentContext, text: &str) {
    let mut s = context.state();
    let messages = s.conversation.messages();
    let Some(last) = messages.iter().rposition(|m| m.role == Role::Assistant) else {
        return;
    };
    let answered: std::collections::HashSet<String> = messages[last + 1..]
        .iter()
        .filter(|m| m.role == Role::Tool)
        .filter_map(|m| m.tool_call_id.clone())
        .collect();
    let open: Vec<String> = messages[last]
        .tool_calls
        .iter()
        .filter(|c| !c.id.is_empty() && !answered.contains(&c.id))
        .map(|c| c.id.clone())
        .collect();
    for id in open {
        s.conversation
            .add_message(ChatMessage::tool_result(id, text.to_string()));
    }
}

/// What a timed-out agent hands back: the error plus its last notes and tool calls.
pub fn timeout_report(context: &AgentContext, header: Option<&str>) -> String {
    use super::transcript::AgentTranscriptKind;
    let entries = context.transcript.snapshot();
    let mut sb = header
        .map(str::to_string)
        .or_else(|| context.error())
        .unwrap_or_default();
    sb.push_str(" Its work so far is on disk; check it and finish the task.");
    if let Some(last) = entries
        .iter()
        .rev()
        .find(|e| e.kind == AgentTranscriptKind::AssistantText)
        .map(|e| e.text.trim().to_string())
        .filter(|t| !t.is_empty())
    {
        sb.push_str("\n\nLast notes:\n");
        if len16(&last) > 1500 {
            sb.push_str(&take16(&last, 1500));
            sb.push_str(" \u{2026}");
        } else {
            sb.push_str(&last);
        }
    }
    let calls: Vec<String> = entries
        .iter()
        .filter(|e| e.kind == AgentTranscriptKind::ToolCall)
        .map(|e| format!("- {}", e.text))
        .collect();
    let calls = &calls[calls.len().saturating_sub(12)..];
    if !calls.is_empty() {
        sb.push_str("\n\nLast tool calls:\n");
        sb.push_str(&calls.join("\n"));
    }
    sb
}

/// "User told this agent: ..." for the user's messages since its last report.
pub fn user_messages_note(messages: &[String]) -> Option<String> {
    if messages.is_empty() {
        return None;
    }
    let lines: Vec<String> = messages
        .iter()
        .map(|m| {
            format!(
                "- {}",
                truncate3(
                    m.replace("\r\n", " ").replace(['\n', '\r'], " ").trim(),
                    600
                )
            )
        })
        .collect();
    Some(format!(
        "[User told this agent directly (from its tab):\n{}]",
        lines.join("\n")
    ))
}

/// The error for a follow-up to a name no agent has.
pub fn unknown_agent_message(name: &str, agents: &[Arc<AgentContext>]) -> String {
    if agents.is_empty() {
        return format!("No agent \"{name}\": no agents have run in this session yet.");
    }
    let list: Vec<String> = agents
        .iter()
        .map(|a| format!("{} ({}, {})", a.letter(), a.label(), state_word(a)))
        .collect();
    format!(
        "No agent \"{name}\". Valid names: {}. Use one of these letters in \"to\".",
        list.join(", ")
    )
}

/// A finished agent that kept its conversation: a message resumes it.
pub fn can_resume(context: &AgentContext) -> bool {
    !context.is_active()
        && context.retain_conversation
        && !context.state().conversation.messages().is_empty()
}

fn state_word(a: &AgentContext) -> String {
    match a.status() {
        AgentStatus::Completed => "finished".into(),
        AgentStatus::CompletedPartial => {
            if a.stopped_at_time_limit() {
                "stopped at its time limit".into()
            } else {
                "stopped at its step limit".into()
            }
        }
        AgentStatus::Running | AgentStatus::Pending => "running".into(),
        AgentStatus::Cancelled => "cancelled".into(),
        AgentStatus::Failed => "failed".into(),
    }
}

/// "A", "Agent A" or "agent a": the newest agent with that bar letter.
fn find_by_letter(agents: &[Arc<AgentContext>], key: &str) -> Option<Arc<AgentContext>> {
    let k = if key.len() >= 6 && key[..6].eq_ignore_ascii_case("agent ") {
        key[6..].trim()
    } else {
        key
    };
    let mut chars = k.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return None;
    };
    if !c.is_alphabetic() {
        return None;
    }
    agents
        .iter()
        .rev()
        .find(|a| a.letter().to_uppercase().eq(c.to_uppercase()))
        .cloned()
}

/// True while a finished agent still holds its colour.
pub fn holds(c: &AgentContext, now: SystemTime) -> bool {
    c.is_active()
        || c.completed_at().is_some_and(|done| {
            now.duration_since(done).unwrap_or_default() < palette::hold_after_finish(c.origin)
        })
}

/// A dependent task's brief: its own task, then the reports of the tasks it waited for.
pub fn with_dependency_reports(task: &str, deps: &[Arc<AgentContext>]) -> String {
    let mut sb = task.trim_end().to_string();
    sb.push_str("\n\nThese tasks finished before you started; their reports:");
    for d in deps {
        let mut report = d
            .result()
            .unwrap_or_else(|| "(no report)".into())
            .trim()
            .to_string();
        if len16(&report) > MAX_DEPENDENCY_REPORT_CHARS {
            report = format!(
                "{} [...]",
                take16(&report, MAX_DEPENDENCY_REPORT_CHARS).trim_end()
            );
        }
        sb.push_str(&format!("\n\n## {} ({})\n", d.tag(), d.label()));
        sb.push_str(&report);
    }
    sb
}

/// Why a batch's `after` lists can't run (bad index, self, cycle), or None.
pub fn dependency_error(specs: &[ParallelAgentSpec]) -> Option<String> {
    for (i, s) in specs.iter().enumerate() {
        for &d in s.after.iter().flatten() {
            if d >= specs.len() || d == i {
                return Some(format!(
                    "Task {} waits for task {}, which is {}.",
                    i + 1,
                    d + 1,
                    if d == i { "itself" } else { "not in this call" }
                ));
            }
        }
    }
    // Kahn: every task must become ready.
    let mut indeg: Vec<usize> = specs
        .iter()
        .map(|s| {
            s.after
                .iter()
                .flatten()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
        })
        .collect();
    let mut queue: VecDeque<usize> = (0..specs.len()).filter(|&i| indeg[i] == 0).collect();
    let mut seen = 0;
    while let Some(n) = queue.pop_front() {
        seen += 1;
        for (j, s) in specs.iter().enumerate() {
            if s.after.as_ref().is_some_and(|a| a.contains(&n)) {
                indeg[j] -= 1;
                if indeg[j] == 0 {
                    queue.push_back(j);
                }
            }
        }
    }
    (seen != specs.len())
        .then(|| "The tasks' after lists form a cycle, so no task in it could ever start.".into())
}

/// Start order of a batch: by size, biggest first (stable; unsized last), or as listed.
pub fn start_order(specs: &[ParallelAgentSpec]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..specs.len()).collect();
    if specs.iter().any(|s| s.size.is_some_and(|n| n > 0)) {
        idx.sort_by_key(|&i| std::cmp::Reverse(specs[i].size.unwrap_or(-1)));
    }
    idx
}

/// What stays in a helper's history of a reply stopped for repetition (`unit`) or cut off.
pub fn cut_off_stub(reply: &str, unit: Option<&str>) -> String {
    let mut head = reply.trim().to_string();
    if len16(&head) > CUT_OFF_STUB_CHARS {
        head = format!("{} \u{2026}", take16(&head, CUT_OFF_STUB_CHARS));
    }
    let why = match unit {
        Some(u) => format!(
            "[reply stopped: it kept repeating \"{}\"; nothing ran]",
            truncate3(u.trim(), 60)
        ),
        None => "[reply cut off at the output limit; nothing ran]".into(),
    };
    if head.is_empty() {
        why
    } else {
        format!("{head}\n{why}")
    }
}

/// True when the response stopped at the output token limit rather than finishing.
pub fn was_cut_off(response: &ChatResponse, options: &ChatOptions) -> bool {
    response.finish_reason.as_deref() == Some("length")
        || options.max_output_tokens.is_some_and(|max| {
            max > 0
                && response
                    .usage
                    .completion_tokens
                    .is_some_and(|out| out >= i64::from(max))
        })
}

/// The lower of an output cap and a peer cap (`peer_max` 0 or less = no peer cap).
pub fn peer_cap(max: Option<i32>, peer_max: i32) -> Option<i32> {
    if peer_max <= 0 {
        return max;
    }
    match max {
        Some(m) if m > 0 => Some(m.min(peer_max)),
        _ => Some(peer_max),
    }
}

/// Whether a tool name is allowed for the type (unrestricted types allow everything).
pub fn is_tool_allowed(type_def: &AgentTypeDefinition, tool_name: &str) -> bool {
    match &type_def.allowed_tools {
        None => true,
        Some(_) if is_progress_tool(tool_name) => true,
        Some(allowed) => allowed.iter().any(|a| a.eq_ignore_ascii_case(tool_name)),
    }
}

/// report_progress, or the Pi profile's "progress".
pub fn is_progress_tool(tool_name: &str) -> bool {
    tool_name.eq_ignore_ascii_case(REPORT_PROGRESS_TOOL_NAME)
        || tool_name.eq_ignore_ascii_case(PI_PROGRESS_TOOL_NAME)
}

const WRITE_TOOL_NAMES: &[&str] = &[
    "write",
    "edit",
    "write_file",
    "edit_file",
    "multi_edit",
    "create_file",
];

/// The file a write/edit call changed (its path argument), or None for other tools.
pub fn written_path(tool_name: &str, args_json: &str) -> Option<String> {
    if !WRITE_TOOL_NAMES
        .iter()
        .any(|n| n.eq_ignore_ascii_case(tool_name))
    {
        return None;
    }
    let args: serde_json::Map<String, Value> = serde_json::from_str(args_json).ok()?;
    for key in ["path", "file_path", "filePath"] {
        let text = match args.get(key) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => continue,
            Some(other) => other.to_string(),
        };
        if !text.is_empty() {
            return Some(text);
        }
    }
    None
}

fn preview_lines(text: &str, max_lines: usize) -> String {
    let normalized = text.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    if lines.len() <= max_lines {
        return text.to_string();
    }
    format!(
        "{}\n\u{2026} ({} more lines)",
        lines[..max_lines].join("\n"),
        lines.len() - max_lines
    )
}

/// `Truncate(value, max)`: over the limit, the first `max - 3` units and "...".
pub fn truncate3(value: &str, max_chars: usize) -> String {
    if len16(value) <= max_chars {
        value.to_string()
    } else {
        format!("{}...", take16(value, max_chars.saturating_sub(3)))
    }
}

/// Length in UTF-16 units (C# `string.Length`).
pub(crate) fn len16(s: &str) -> usize {
    s.encode_utf16().count()
}

/// The first `n` UTF-16 units of `s` (C# `s[..n]`), cut back to a char boundary.
pub(crate) fn take16(s: &str, n: usize) -> String {
    let mut units = 0;
    for (i, c) in s.char_indices() {
        units += c.len_utf16();
        if units > n {
            return s[..i].to_string();
        }
    }
    s.to_string()
}

// ── AgentConfig helpers (computed properties in C#) ──────────────────────────

/// `AgentConfig.IterationsFor`: the type's override, the reviewer budget, else maxIterations.
pub fn iterations_for(config: &OrcaConfig, type_name: &str, type_override: Option<i32>) -> i32 {
    let a = &config.agent;
    type_override.unwrap_or(
        if a.reviewer_max_iterations > 0
            && (type_name.eq_ignore_ascii_case("reviewer")
                || type_name.eq_ignore_ascii_case("review"))
        {
            a.reviewer_max_iterations
        } else {
            a.max_iterations
        },
    )
}

/// `AgentConfig.IsOrchestratorLead`.
pub fn is_orchestrator_lead(config: &OrcaConfig) -> bool {
    !config.agent.peer_mode
        && config
            .agent
            .lead_mode
            .trim()
            .eq_ignore_ascii_case("orchestrator")
}

/// `AgentConfig.IsAutoLead`.
pub fn is_auto_lead(config: &OrcaConfig) -> bool {
    !config.agent.peer_mode && config.agent.lead_mode.trim().eq_ignore_ascii_case("auto")
}

/// `AgentConfig.IsSwarm`.
pub fn is_swarm(config: &OrcaConfig) -> bool {
    config
        .agent
        .provider_schedule
        .as_ref()
        .is_some_and(|s| !s.is_empty())
        || config.agent.max_agents > 0
}
