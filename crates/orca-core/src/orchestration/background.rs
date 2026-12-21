//! Background agents (docs/design/BACKGROUND-AGENTS.md): agents a Lead (or a sub-lead) starts
//! with `start_agent` and goes on without waiting for.
//!
//! - Each caller (the Lead, or an agent that started others) has an **inbox**. A background
//!   agent's progress, notes (`tell_lead`), questions (`ask_lead`) and final report go to its
//!   caller's inbox; the caller reads it as one compact block at its next step.
//! - A question pauses the agent until its caller answers (`answer_agent`, or the user in the
//!   agent's tab), the question times out, or the agent is stopped.
//! - A caller that is idle is woken: the Lead (waiting for the user) by the host through a
//!   [`LeadWaker`] (debounced and capped), a sub-lead by waiting on its own agents before it
//!   reports ([`AgentOrchestrator::idle_wait`]).
//! - A session made again (a mode switch) keeps the wiring: the earlier orchestrator forwards
//!   the Lead's inbox to the new one, which finds the earlier agents by letter
//!   ([`AgentOrchestrator::continue_from`]).
//!
//! A child module of the orchestrator, so it reaches its private state.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use super::{AgentMessageResult, AgentOrchestrator, LEAD_ID, SpawnOptions, can_resume, truncate3};
use crate::client::ToolDefinition;
use crate::config::OrcaConfig;
use crate::orchestration::cancel::CancelToken;
use crate::orchestration::context::AgentContext;
use crate::orchestration::events::AgentEvent;
use crate::orchestration::transcript::AgentTranscriptKind;
use crate::orchestration::types::{AgentOrigin, AgentStatus};

/// The tools of an agent that starts others in the background.
pub const START_AGENT: &str = "start_agent";
pub const MESSAGE_AGENT: &str = "message_agent";
pub const ANSWER_AGENT: &str = "answer_agent";
pub const CHECK_AGENTS: &str = "check_agents";
pub const WAIT_FOR_AGENTS: &str = "wait_for_agents";
pub const STOP_AGENT: &str = "stop_agent";
pub const LEAD_SIDE_TOOLS: [&str; 6] = [
    START_AGENT,
    MESSAGE_AGENT,
    ANSWER_AGENT,
    CHECK_AGENTS,
    WAIT_FOR_AGENTS,
    STOP_AGENT,
];
/// The tools of an agent running in the background (never the Lead's).
pub const TELL_LEAD: &str = "tell_lead";
pub const ASK_LEAD: &str = "ask_lead";
pub const AGENT_SIDE_TOOLS: [&str; 2] = [TELL_LEAD, ASK_LEAD];

/// The first line of an inbox block (the chat history hides such blocks).
pub const INBOX_HEADER: &str = "[Agent inbox: news from your background agents]";
/// Between an inbox block and the user's message in one user turn.
pub const USER_MESSAGE_MARK: &str = "[User message]";
/// How a wake turn's message starts ("[Lead woken by Agent B's question ...").
pub const WAKE_PREFIX: &str = "[Lead woken by ";

/// Arrivals this close together wake the caller once.
pub const WAKE_DEBOUNCE: Duration = Duration::from_secs(3);
/// Wake turns the Lead may take between two of the user's messages.
pub const MAX_LEAD_WAKES: u32 = 6;
/// Times a sub-lead waits for its agents and goes on, in one run.
pub const MAX_SUB_LEAD_WAKES: u32 = 12;
/// ask_lead's timeout when none is given, and the most it may ask for.
pub const DEFAULT_ASK_TIMEOUT: Duration = Duration::from_secs(900);
pub const MAX_ASK_TIMEOUT: Duration = Duration::from_secs(3600);
/// wait_for_agents' timeout when none is given, and the most it may ask for.
pub const DEFAULT_WAIT_TIMEOUT: Duration = Duration::from_secs(300);
pub const MAX_WAIT_TIMEOUT: Duration = Duration::from_secs(1800);
/// Most of a final report an inbox carries (its full text is in the agent's tab).
pub const MAX_INBOX_REPORT_CHARS: usize = 6000;
/// Most items one inbox keeps (the oldest notes go first).
const MAX_INBOX_ITEMS: usize = 200;

/// Called when news that should wake the Lead reaches its inbox (the host debounces).
pub type LeadWakeHook = Arc<dyn Fn() + Send + Sync>;

pub fn is_lead_side_tool(name: &str) -> bool {
    LEAD_SIDE_TOOLS.iter().any(|t| t.eq_ignore_ascii_case(name))
}

pub fn is_agent_side_tool(name: &str) -> bool {
    AGENT_SIDE_TOOLS
        .iter()
        .any(|t| t.eq_ignore_ascii_case(name))
}

/// Tools that wait with a timeout of their own (no tool timeout around them).
pub fn waits_by_itself(name: &str) -> bool {
    name.eq_ignore_ascii_case(ASK_LEAD) || name.eq_ignore_ascii_case(WAIT_FOR_AGENTS)
}

/// Whether the session's Lead has the background tools (Team mode, or listed in its tools):
/// its agents then may start agents of their own in the background too.
pub fn background_enabled(config: &OrcaConfig) -> bool {
    crate::agent::tool_exposure::is_advertised(START_AGENT, config)
}

/// An agent's tools as background agents need them: the starting side only where the Lead has
/// it and another level may start (`next_depth` under the limit), tell_lead and ask_lead only
/// for an agent that runs in the background.
pub fn filter_tools(
    tools: &mut Vec<ToolDefinition>,
    context: &AgentContext,
    config: &OrcaConfig,
    next_depth: i32,
) {
    let can_start = next_depth < config.agent.max_spawn_depth && background_enabled(config);
    let background = context.is_background();
    tools.retain(|t| {
        (can_start || !is_lead_side_tool(&t.name)) && (background || !is_agent_side_tool(&t.name))
    });
}

/// The lines a background agent's prompt gets (None for any other agent).
pub fn prompt_hint(context: &AgentContext, tools: &[ToolDefinition]) -> Option<String> {
    if !context.is_background() {
        return None;
    }
    let has = |n: &str| tools.iter().any(|t| t.name.eq_ignore_ascii_case(n));
    let lead = caller_name(context);
    let mut hint = format!(
        "You run in the background: {lead} goes on with other work (and talks to the user) while you work, and gets your final reply as your report."
    );
    if has(ASK_LEAD) {
        hint.push_str(&format!(
            " When you need a decision you can't make yourself, call ask_lead with one clear question: you pause until {lead} answers. Call tell_lead for news {lead} should have before your report (a finding that changes the plan, a blocker); not for routine progress, which report_progress covers."
        ));
    }
    if has(START_AGENT) {
        hint.push_str(" Agents you start with start_agent run in the background too: their questions and reports reach you in an [Agent inbox] block at your next step, and when you end your reply while they still run you wait for them. Answer their questions with answer_agent, or pass a question up with ask_lead when it needs your lead.");
    }
    Some(hint)
}

/// Who an agent's caller is, as the agent names it: "the Lead" or "Agent B".
pub fn caller_name(context: &AgentContext) -> String {
    match context.caller() {
        Some(c) => c.tag(),
        None => "the Lead".into(),
    }
}

/// Whether `agent` runs in the background or was started (at any depth) by an agent that does:
/// stopping the Lead's turn leaves it running.
pub fn in_background_tree(agent: &AgentContext) -> bool {
    if agent.is_background() {
        return true;
    }
    let mut next = agent.caller();
    while let Some(c) = next {
        if c.is_background() {
            return true;
        }
        next = c.caller();
    }
    false
}

/// Whether `caller` (None = the Lead) may address `agent`: the Lead any agent, an agent only
/// the agents it started, at any depth.
pub fn may_address(caller: Option<&Arc<AgentContext>>, agent: &AgentContext) -> bool {
    let Some(caller) = caller else { return true };
    let mut next = agent.caller();
    while let Some(c) = next {
        if c.id == caller.id {
            return true;
        }
        next = c.caller();
    }
    false
}

// ── the inbox ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboxKind {
    /// ask_lead: the agent waits for the answer.
    Question,
    /// tell_lead, or something that happened to the agent (stopped, a question timed out).
    Note,
    /// report_progress (only the latest per agent is kept).
    Progress,
    /// Its run ended: the report (or the failure).
    Finished,
    /// The user wrote to the agent in its tab (the caller stays in the loop).
    UserNote,
}

#[derive(Debug, Clone)]
pub struct InboxItem {
    pub agent_id: String,
    pub letter: char,
    pub label: String,
    pub kind: InboxKind,
    pub text: String,
    /// The finished sub-lead it was meant for (it went up a level).
    pub via: Option<String>,
}

impl InboxItem {
    fn of(agent: &AgentContext, kind: InboxKind, text: impl Into<String>) -> Self {
        Self {
            agent_id: agent.id.clone(),
            letter: agent.letter(),
            label: agent.label(),
            kind,
            text: text.into(),
            via: None,
        }
    }

    /// Questions and final reports wake an idle caller; notes and progress wait for its next step.
    pub fn wakes(&self) -> bool {
        matches!(self.kind, InboxKind::Question | InboxKind::Finished)
    }
}

/// The inbox as one block for its owner's next step. `for_lead`: the Lead's (it asks the user
/// what it can't answer; a sub-lead asks its own lead).
pub fn format_inbox(items: &[InboxItem], for_lead: bool) -> String {
    let mut out = String::from(INBOX_HEADER);
    for i in items {
        let who = if i.label.trim().is_empty() {
            format!("Agent {}", i.letter)
        } else {
            format!("Agent {} ({})", i.letter, i.label)
        };
        let via = i
            .via
            .as_ref()
            .map(|v| format!(" [meant for {v}, which has finished]"))
            .unwrap_or_default();
        out.push('\n');
        match i.kind {
            InboxKind::Question => {
                out.push_str(&format!("- {who} asks{via}: {}\n  It waits for your answer: answer_agent {{\"to\": \"{}\", \"answer\": \"...\"}}.{}", i.text.trim(), i.letter, if for_lead {
                    " If only the user can decide, ask the user in your reply and answer the agent once they have."
                } else {
                    " If your own lead must decide, ask it with ask_lead, then answer the agent."
                }));
            }
            InboxKind::Note => out.push_str(&format!("- {who}{via}: {}", i.text.trim())),
            InboxKind::Progress => out.push_str(&format!("- {who} progress: {}", i.text.trim())),
            InboxKind::Finished => {
                out.push_str(&format!("- {who}{via} {}", i.text.trim()));
            }
            InboxKind::UserNote => out.push_str(&format!("- {who}: {}", i.text.trim())),
        }
    }
    out
}

/// Why the Lead is woken, for the chat ("Agent B's question", "Agent C finishing", "Agents B
/// and C"); None when nothing in `items` wakes it.
pub fn wake_reason(items: &[InboxItem]) -> Option<String> {
    let waking: Vec<&InboxItem> = items.iter().filter(|i| i.wakes()).collect();
    let mut letters: Vec<char> = Vec::new();
    for i in &waking {
        if !letters.contains(&i.letter) {
            letters.push(i.letter);
        }
    }
    match letters.len() {
        0 => None,
        1 => {
            let l = letters[0];
            Some(if waking.iter().any(|i| i.kind == InboxKind::Question) {
                format!("Agent {l}'s question")
            } else {
                format!("Agent {l} finishing")
            })
        }
        n => {
            let names: Vec<String> = letters.iter().map(char::to_string).collect();
            Some(format!(
                "Agents {} and {}",
                names[..n - 1].join(", "),
                names[n - 1]
            ))
        }
    }
}

/// The message of a wake turn (the user did not write it); the inbox goes before it.
pub fn wake_message(reason: &str) -> String {
    format!(
        "{WAKE_PREFIX}{reason}. The user did not write this; they see this turn in the chat.] Read the agent inbox above. Answer what you can with answer_agent and keep it short. A question only the user can decide: ask the user in your reply, naming the agent, and answer the agent once they reply. A finished agent: check its report, send fixes back to it (message_agent), or tell the user in a few lines what is done. Do not start new work the user did not ask for."
    )
}

/// The chat's line for a wake turn: "Lead (woken by Agent B's question)".
pub fn wake_label(reason: &str) -> String {
    format!("Lead (woken by {reason})")
}

/// A user message as the history shows it: an inbox block before it is dropped, and a wake
/// turn's message is its label (`Ok(None)`: the message is only an inbox block, hide it;
/// `Err(label)`: a wake turn).
pub fn split_user_message(text: &str) -> Result<Option<&str>, String> {
    let rest = if text.starts_with(INBOX_HEADER) {
        let user_mark = format!("\n\n{USER_MESSAGE_MARK}\n");
        let wake_mark = format!("\n\n{WAKE_PREFIX}");
        if let Some(at) = text.find(&user_mark) {
            &text[at + user_mark.len()..]
        } else if let Some(at) = text.find(&wake_mark) {
            &text[at + 2..]
        } else {
            return Ok(None);
        }
    } else {
        text
    };
    if let Some(r) = rest.strip_prefix(WAKE_PREFIX) {
        let reason = r.split(". The user did not write").next().unwrap_or(r);
        return Err(wake_label(reason.trim_end_matches(']')));
    }
    Ok(Some(rest))
}

/// An open question: where its answer goes.
struct PendingQuestion {
    tx: tokio::sync::oneshot::Sender<String>,
}

/// The orchestrator's background state.
#[derive(Default)]
pub struct BgState {
    /// Inboxes by owner: an agent's id, or [`LEAD_ID`].
    inboxes: HashMap<String, Vec<InboxItem>>,
    /// Open questions by the asking agent's id.
    questions: HashMap<String, PendingQuestion>,
    /// The session's newer orchestrator (the session was made again): the Lead's news goes
    /// there.
    forward: Option<Weak<AgentOrchestrator>>,
    /// The orchestrators of the sessions this one replaced: their agents are still addressable.
    earlier: Vec<Weak<AgentOrchestrator>>,
    lead_wake: Option<LeadWakeHook>,
    /// Background agents may ask the user for approvals (the web UI answers them any time).
    interactive: bool,
}

/// Moves an agent's time limit on by however long it waited (dropped when the wait ends).
struct WaitGuard {
    agent: Option<Arc<AgentContext>>,
    since: tokio::time::Instant,
}

impl WaitGuard {
    fn new(agent: Option<Arc<AgentContext>>) -> Self {
        let since = tokio::time::Instant::now();
        if let Some(a) = &agent {
            a.state().waiting_since = Some(since);
        }
        Self { agent, since }
    }
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        if let Some(a) = &self.agent {
            let mut s = a.state();
            s.wait_credit += self.since.elapsed();
            s.waiting_since = None;
        }
    }
}

/// An agent's time limit: `limit` after now, moved on by the time it spends waiting on its
/// caller or its own agents.
pub(super) async fn time_limit(context: &AgentContext, limit: Duration) {
    let start = tokio::time::Instant::now();
    loop {
        let until = {
            let s = context.state();
            let waiting = s.waiting_since.map(|t| t.elapsed()).unwrap_or_default();
            start + limit + s.wait_credit + waiting
        };
        if tokio::time::Instant::now() >= until {
            return;
        }
        tokio::time::sleep_until(until).await;
    }
}

/// Clears an agent's open question however its wait ends (answered, timed out, stopped).
struct QuestionGuard {
    owner: Arc<AgentOrchestrator>,
    agent: Arc<AgentContext>,
}

impl Drop for QuestionGuard {
    fn drop(&mut self) {
        self.owner.lock_bg().questions.remove(&self.agent.id);
        self.owner.remove_question_items(&self.agent.id);
        {
            let mut s = self.agent.state();
            s.question = None;
            if s.current_activity
                .as_deref()
                .is_some_and(|a| a.starts_with("? "))
            {
                s.current_activity = Some("thinking".into());
            }
        }
        self.owner.refresh(&self.agent);
    }
}

impl AgentOrchestrator {
    fn lock_bg(&self) -> std::sync::MutexGuard<'_, BgState> {
        self.bg.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bump(&self) {
        self.bg_changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Repaint an agent's bar (the hosts publish on any event).
    fn refresh(&self, agent: &AgentContext) {
        self.raise(AgentEvent::ProgressReported {
            agent_id: agent.id.clone(),
            fraction: agent.reported_progress().unwrap_or(0.0),
            note: agent.progress_note(),
        });
        self.bump();
    }

    /// Where the Lead's news goes when it is woken (the host's [`LeadWaker::poke`]).
    pub fn set_lead_wake(&self, hook: Option<LeadWakeHook>) {
        self.lock_bg().lead_wake = hook;
    }

    /// Background agents may ask for approvals (a host that answers them while no turn runs).
    pub fn set_background_interactive(&self, on: bool) {
        self.lock_bg().interactive = on;
    }

    fn forward_target(&self) -> Option<Arc<AgentOrchestrator>> {
        self.lock_bg().forward.as_ref().and_then(Weak::upgrade)
    }

    /// This orchestrator and the earlier ones of the session (newest first).
    fn with_earlier(self: &Arc<Self>) -> Vec<Arc<AgentOrchestrator>> {
        let mut all = vec![self.clone()];
        let earlier: Vec<_> = self
            .lock_bg()
            .earlier
            .iter()
            .rev()
            .filter_map(Weak::upgrade)
            .collect();
        all.extend(earlier);
        all
    }

    /// Take over the earlier session's background agents: its Lead news comes here from now on.
    pub(super) fn adopt_background(self: &Arc<Self>, earlier: &Arc<AgentOrchestrator>) {
        if Arc::ptr_eq(self, earlier) {
            return;
        }
        let (items, hook, interactive, older) = {
            let mut e = earlier.lock_bg();
            e.forward = Some(Arc::downgrade(self));
            (
                e.inboxes.remove(LEAD_ID).unwrap_or_default(),
                e.lead_wake.clone(),
                e.interactive,
                e.earlier.clone(),
            )
        };
        {
            let mut me = self.lock_bg();
            for o in older {
                me.earlier.push(o);
            }
            me.earlier.push(Arc::downgrade(earlier));
            me.interactive |= interactive;
            if me.lead_wake.is_none() {
                me.lead_wake = hook;
            }
        }
        for item in items {
            self.post(LEAD_ID, item);
        }
    }

    /// Add to `key`'s inbox (the Lead's goes to the newest orchestrator); news that wakes the
    /// Lead calls its wake hook.
    fn post(&self, key: &str, item: InboxItem) {
        if key == LEAD_ID
            && let Some(next) = self.forward_target()
        {
            next.post(key, item);
            return;
        }
        let wake = key == LEAD_ID && item.wakes();
        let hook = {
            let mut bg = self.lock_bg();
            let inbox = bg.inboxes.entry(key.to_string()).or_default();
            if item.kind == InboxKind::Progress {
                inbox.retain(|i| !(i.kind == InboxKind::Progress && i.agent_id == item.agent_id));
            }
            inbox.push(item);
            while inbox.len() > MAX_INBOX_ITEMS {
                match inbox.iter().position(|i| !i.wakes()) {
                    Some(at) => inbox.remove(at),
                    None => inbox.remove(0),
                };
            }
            if wake { bg.lead_wake.clone() } else { None }
        };
        self.bump();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Send `item` to `agent`'s caller: the nearest one up its chain still running (a finished
    /// sub-lead's news goes up a level), else the Lead.
    fn post_to_caller(&self, agent: &AgentContext, mut item: InboxItem) {
        let mut next = agent.caller();
        while let Some(c) = next {
            if c.is_active() {
                self.post(&c.id, item);
                return;
            }
            if item.via.is_none() {
                item.via = Some(c.tag());
            }
            next = c.caller();
        }
        self.post(LEAD_ID, item);
    }

    fn remove_question_items(&self, agent_id: &str) {
        {
            let mut bg = self.lock_bg();
            for inbox in bg.inboxes.values_mut() {
                inbox.retain(|i| !(i.kind == InboxKind::Question && i.agent_id == agent_id));
            }
        }
        if let Some(next) = self.forward_target() {
            next.remove_question_items(agent_id);
        }
    }

    fn take_inbox(&self, key: &str) -> Vec<InboxItem> {
        self.lock_bg().inboxes.remove(key).unwrap_or_default()
    }

    fn peek_inbox(&self, key: &str) -> Vec<InboxItem> {
        self.lock_bg().inboxes.get(key).cloned().unwrap_or_default()
    }

    /// The Lead's inbox as a block for its next step (the notes about agents the user messaged
    /// after they finished included), emptied; None when there is nothing.
    pub fn take_lead_inbox_block(&self) -> Option<String> {
        if let Some(next) = self.forward_target() {
            return next.take_lead_inbox_block();
        }
        let items = self.take_inbox(LEAD_ID);
        let notes = self.drain_user_agent_notes();
        if items.is_empty() && notes.is_none() {
            return None;
        }
        let mut block = format_inbox(&items, true);
        if let Some(n) = notes {
            block.push('\n');
            block.push_str(&n);
        }
        Some(block)
    }

    /// Why the Lead should be woken now (news that wakes it is waiting), or None.
    pub fn lead_wake_reason(&self) -> Option<String> {
        if let Some(next) = self.forward_target() {
            return next.lead_wake_reason();
        }
        wake_reason(&self.peek_inbox(LEAD_ID))
    }

    /// Whether the Lead has anything in its inbox.
    pub fn has_lead_news(&self) -> bool {
        if let Some(next) = self.forward_target() {
            return next.has_lead_news();
        }
        !self.peek_inbox(LEAD_ID).is_empty()
    }

    // ── starting ────────────────────────────────────────────────────────────

    /// start_agent: create the agent and run it in the background; returns at once. Its caller
    /// is the agent in this flow (None: the Lead). A failed start (cap, depth) comes back
    /// failed and never ran.
    pub fn start_background(
        self: &Arc<Self>,
        task: &str,
        agent_type: &str,
        label: Option<&str>,
        model: Option<String>,
    ) -> Arc<AgentContext> {
        let caller = Self::current_agent();
        let depth = Self::current_depth();
        let (context, type_def) = self.create_context(
            task,
            agent_type,
            depth,
            SpawnOptions {
                origin: AgentOrigin::Model,
                retain_conversation: true,
                label: label.map(str::to_string),
                model,
                ..SpawnOptions::default()
            },
        );
        {
            let mut s = context.state();
            s.background = true;
            s.caller = caller.as_ref().map(Arc::downgrade);
        }
        let Some(type_def) = type_def else {
            return context;
        };
        context.set_status(AgentStatus::Running);
        self.spawn_background_run(&context, type_def, depth, None);
        context
    }

    fn spawn_background_run(
        self: &Arc<Self>,
        context: &Arc<AgentContext>,
        type_def: super::AgentTypeDefinition,
        depth: i32,
        resume: Option<String>,
    ) {
        let me = self.clone();
        let c = context.clone();
        let interactive = self.lock_bg().interactive;
        // It runs as spawned by its caller: a nested agent may borrow its caller's slot (a
        // sub-lead waiting for its agents holds one).
        let spawner = Self::capture_spawner();
        let run = spawner.run(async move {
            me.run_context(&c, &type_def, depth, resume.as_deref(), &CancelToken::new())
                .await;
        });
        if interactive {
            tokio::spawn(run);
        } else {
            tokio::spawn(crate::agent::permissions::non_interactive(run));
        }
    }

    /// The agent `key` names (letter, number or id) in this session and the orchestrator it
    /// belongs to, if `caller` may address it.
    fn locate(
        self: &Arc<Self>,
        caller: Option<&Arc<AgentContext>>,
        key: &str,
    ) -> Result<(Arc<AgentOrchestrator>, Arc<AgentContext>), String> {
        let key = key.trim();
        for o in self.with_earlier() {
            if let Some(a) = o.find_agent(key) {
                if caller.is_some_and(|c| c.id == a.id) {
                    return Err("That is you.".into());
                }
                if !may_address(caller, &a) {
                    return Err(format!(
                        "{} is not one of your agents (you can address only the agents you started).",
                        a.tag()
                    ));
                }
                return Ok((o, a));
            }
        }
        let mut all = Vec::new();
        for o in self.with_earlier() {
            all.extend(o.get_all_agents());
        }
        Err(super::unknown_agent_message(key, &all))
    }

    /// start_agent with `to`: a finished agent takes `task` as a follow-up, in the background.
    pub fn follow_up_background(
        self: &Arc<Self>,
        to: &str,
        task: &str,
    ) -> Result<Arc<AgentContext>, String> {
        let caller = Self::current_agent();
        let (owner, agent) = self.locate(caller.as_ref(), to)?;
        if agent.is_active() {
            return Err(format!(
                "{} is still running; send it a message with message_agent instead.",
                agent.tag()
            ));
        }
        if !can_resume(&agent) {
            return Err(format!(
                "{} kept no conversation, so it can't take a follow-up; start a new agent with the full context.",
                agent.tag()
            ));
        }
        owner.resume_background(&agent, task, caller.as_ref());
        Ok(agent)
    }

    fn resume_background(
        self: &Arc<Self>,
        agent: &Arc<AgentContext>,
        message: &str,
        caller: Option<&Arc<AgentContext>>,
    ) {
        let type_def = self.resolve_type(&agent.agent_type);
        {
            let mut s = agent.state();
            s.result = None;
            s.error = None;
            s.completed_at = None;
            s.status = AgentStatus::Running;
            s.background = true;
            s.caller = caller.map(Arc::downgrade);
        }
        self.spawn_background_run(agent, type_def, agent.depth, Some(message.to_string()));
    }

    // ── the caller's side ───────────────────────────────────────────────────

    /// The name an agent gives the one writing to it ("the Lead", "Agent B (your lead)").
    fn sender_name(caller: Option<&Arc<AgentContext>>) -> String {
        match caller {
            Some(c) => format!("{} (your lead)", c.tag()),
            None => "the Lead".into(),
        }
    }

    /// message_agent: a running agent reads it at its next step (an agent waiting on its
    /// question takes it as the answer); a finished one resumes with it in the background.
    pub fn message_agent(self: &Arc<Self>, to: &str, text: &str) -> Result<String, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("'text' is empty.".into());
        }
        let caller = Self::current_agent();
        let (owner, agent) = self.locate(caller.as_ref(), to)?;
        let from = Self::sender_name(caller.as_ref());
        if owner.answer_pending(&agent, text, &from) {
            return Ok(format!(
                "{} was waiting on its question; your message went to it as the answer.",
                agent.tag()
            ));
        }
        if agent.is_active() {
            agent.enqueue_message_from(&from, text);
            agent.transcript.add(
                AgentTranscriptKind::Status,
                &format!("message from {from} queued \u{2014} read at its next step"),
                false,
            );
            owner.bump();
            return Ok(format!(
                "Queued for {}; it reads it at its next step.",
                agent.tag()
            ));
        }
        if can_resume(&agent) {
            owner.resume_background(&agent, text, caller.as_ref());
            return Ok(format!(
                "{} had finished; it resumes in the background with your message.",
                agent.tag()
            ));
        }
        Err(format!(
            "{} finished and kept no conversation; start a new agent with the full context.",
            agent.tag()
        ))
    }

    /// Give `agent`'s open question its answer; false when it has none.
    fn answer_pending(&self, agent: &AgentContext, answer: &str, from: &str) -> bool {
        let Some(q) = self.lock_bg().questions.remove(&agent.id) else {
            return false;
        };
        agent
            .transcript
            .add_message(answer, if from == "the user" { "user" } else { "lead" });
        q.tx.send(format!("Answer from {from}: {answer}")).is_ok()
    }

    /// answer_agent: answer the question `to` waits on.
    pub fn answer_agent(self: &Arc<Self>, to: &str, answer: &str) -> Result<String, String> {
        let answer = answer.trim();
        if answer.is_empty() {
            return Err("'answer' is empty.".into());
        }
        let caller = Self::current_agent();
        let (owner, agent) = self.locate(caller.as_ref(), to)?;
        let from = Self::sender_name(caller.as_ref());
        if owner.answer_pending(&agent, answer, &from) {
            Ok(format!("Answered {}; it goes on.", agent.tag()))
        } else {
            Err(format!(
                "{} has no question waiting (it was answered, timed out, or it never asked). To tell it something, use message_agent.",
                agent.tag()
            ))
        }
    }

    /// stop_agent: stop `to` and the background agents it started.
    pub fn stop_agent(self: &Arc<Self>, to: &str) -> Result<String, String> {
        let caller = Self::current_agent();
        let (owner, agent) = self.locate(caller.as_ref(), to)?;
        if !agent.is_active() {
            return Err(format!(
                "{} is not running ({}).",
                agent.tag(),
                super::state_word(&agent)
            ));
        }
        let mut stopped = owner.stop_tree(&agent, true);
        stopped.retain(|l| *l != agent.letter());
        Ok(if stopped.is_empty() {
            format!("Stopped {}.", agent.tag())
        } else {
            let names: Vec<String> = stopped.iter().map(char::to_string).collect();
            format!(
                "Stopped {} and the agents it had started ({}).",
                agent.tag(),
                names.join(", ")
            )
        })
    }

    /// Stop `agent` and its running descendants; `by_caller`: no one is told (the caller did
    /// it). Returns the letters stopped.
    pub fn stop_tree(&self, agent: &Arc<AgentContext>, by_caller: bool) -> Vec<char> {
        let mut letters = Vec::new();
        let all = self.get_all_agents();
        let mut todo = vec![agent.clone()];
        while let Some(a) = todo.pop() {
            for child in all
                .iter()
                .filter(|c| c.is_active() && c.caller().is_some_and(|p| p.id == a.id))
            {
                todo.push(child.clone());
            }
            if a.is_active() {
                // Descendants always stop quietly; the agent itself as asked.
                if by_caller || a.id != agent.id {
                    a.state().stopped_by_caller = true;
                }
                if a.cancel() {
                    letters.push(a.letter());
                }
            }
        }
        letters
    }

    /// The user stopped an agent from its tab: it and the agents it started stop; its caller
    /// hears of it.
    pub fn stop_by_user(self: &Arc<Self>, id_or_letter: &str) -> bool {
        match self.find_agent(id_or_letter) {
            Some(a) if a.is_active() => !self.stop_tree(&a, false).is_empty(),
            _ => false,
        }
    }

    /// The agents `caller` (None: the Lead) started that run in the background.
    fn background_agents_of(
        self: &Arc<Self>,
        caller: Option<&Arc<AgentContext>>,
    ) -> Vec<Arc<AgentContext>> {
        let mut out = Vec::new();
        for o in self.with_earlier() {
            for a in o.get_all_agents() {
                if a.is_background()
                    && a.caller().map(|c| c.id.clone()) == caller.map(|c| c.id.clone())
                    && !out.iter().any(|x: &Arc<AgentContext>| x.id == a.id)
                {
                    out.push(a);
                }
            }
        }
        out
    }

    /// One line per background agent of the caller's: state, progress, last update, model.
    fn status_lines(&self, agents: &[Arc<AgentContext>]) -> String {
        let mut lines = Vec::new();
        for a in agents {
            let (activity, progress, note, model, question, error) = {
                let s = a.state();
                (
                    s.current_activity.clone(),
                    s.reported_progress,
                    s.progress_note.clone(),
                    s.provider_model
                        .clone()
                        .or_else(|| s.model_choice.model.clone())
                        .or_else(|| s.model_tag.clone()),
                    s.question.clone(),
                    s.error.clone(),
                )
            };
            let mut line = format!("- {} ({} \u{b7} {}", a.tag(), a.label(), a.agent_type);
            if let Some(m) = model {
                line.push_str(&format!(" \u{b7} {m}"));
            }
            line.push_str(") \u{2014} ");
            if let Some(q) = question {
                line.push_str(&format!("? waiting on an answer: {}", truncate3(&q, 300)));
            } else if a.is_active() {
                line.push_str(&format!(
                    "running {}%",
                    (progress.unwrap_or_else(|| a.estimated_progress()) * 100.0).round()
                ));
                if let Some(n) = note {
                    line.push_str(&format!(" ({n})"));
                }
                if let Some(act) = activity {
                    line.push_str(&format!(" \u{b7} now: {act}"));
                }
            } else {
                match a.status() {
                    AgentStatus::Failed => line.push_str(&format!(
                        "failed: {}",
                        truncate3(&error.unwrap_or_default(), 200)
                    )),
                    _ => line.push_str(&super::state_word(a)),
                }
            }
            lines.push(line);
        }
        lines.join("\n")
    }

    /// The caller's inbox key.
    fn key_of(caller: Option<&Arc<AgentContext>>) -> String {
        caller
            .map(|c| c.id.clone())
            .unwrap_or_else(|| LEAD_ID.into())
    }

    /// The caller's inbox as a block, emptied (None when empty).
    fn take_block_for(&self, caller: Option<&Arc<AgentContext>>) -> Option<String> {
        match caller {
            None => self.take_lead_inbox_block(),
            Some(c) => {
                let items = self.take_inbox(&c.id);
                (!items.is_empty()).then(|| format_inbox(&items, false))
            }
        }
    }

    /// check_agents: the caller's background agents and its unread news.
    pub fn check_agents(self: &Arc<Self>) -> String {
        let caller = Self::current_agent();
        let mut agents = self.background_agents_of(caller.as_ref());
        agents.sort_by_key(|a| (!a.is_active(), a.number));
        let recent: Vec<_> = agents.into_iter().take(20).collect();
        let mut out = if recent.is_empty() {
            "You have no background agents.".to_string()
        } else {
            format!("Your background agents:\n{}", self.status_lines(&recent))
        };
        if let Some(block) = self.take_block_for(caller.as_ref()) {
            out.push_str("\n\n");
            out.push_str(&block);
        }
        out
    }

    /// wait_for_agents: wait until the agents named (default: all the caller's running
    /// background agents) finish, one of the caller's agents asks a question, or `timeout`.
    pub async fn wait_for_agents(
        self: &Arc<Self>,
        letters: &[String],
        timeout: Duration,
    ) -> String {
        let caller = Self::current_agent();
        let mut targets = Vec::new();
        let mut errors = Vec::new();
        if letters.iter().all(|l| l.trim().is_empty()) {
            targets = self
                .background_agents_of(caller.as_ref())
                .into_iter()
                .filter(|a| a.is_active())
                .collect();
        } else {
            for l in letters.iter().filter(|l| !l.trim().is_empty()) {
                match self.locate(caller.as_ref(), l) {
                    Ok((_, a)) => targets.push(a),
                    Err(e) => errors.push(e),
                }
            }
        }
        let key = Self::key_of(caller.as_ref());
        let lead_side = self.forward_target().unwrap_or_else(|| self.clone());
        let inbox_owner = if caller.is_none() {
            lead_side
        } else {
            self.clone()
        };
        let mut rx = inbox_owner.bg_changed.subscribe();
        let mut rx_self = self.bg_changed.subscribe();
        let _wait = WaitGuard::new(caller.clone());
        let deadline = tokio::time::Instant::now() + timeout;
        let headline;
        loop {
            let running: Vec<&Arc<AgentContext>> =
                targets.iter().filter(|a| a.is_active()).collect();
            let asked = inbox_owner
                .peek_inbox(&key)
                .iter()
                .any(|i| i.kind == InboxKind::Question);
            if asked {
                headline =
                    "A question came in; answer it, then wait again if you need to.".to_string();
                break;
            }
            if running.is_empty() {
                headline = if targets.is_empty() {
                    "None of your background agents is running.".to_string()
                } else {
                    "They have all finished.".to_string()
                };
                break;
            }
            tokio::select! {
                _ = rx.changed() => {}
                _ = rx_self.changed() => {}
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                _ = tokio::time::sleep_until(deadline) => {
                    let names: Vec<String> = running.iter().map(|a| a.letter().to_string()).collect();
                    headline = format!("Timed out after {} s; still running: {}.", timeout.as_secs(), names.join(", "));
                    break;
                }
            }
        }
        let mut out = headline;
        for e in errors {
            out.push('\n');
            out.push_str(&e);
        }
        if !targets.is_empty() {
            out.push_str("\n\n");
            out.push_str(&self.status_lines(&targets));
        }
        if let Some(block) = self.take_block_for(caller.as_ref()) {
            out.push_str("\n\n");
            out.push_str(&block);
        }
        out
    }

    // ── the background agent's side ─────────────────────────────────────────

    /// The background agent in this flow, or the reason the tool is not for its caller.
    fn background_self(&self, tool: &str) -> Result<Arc<AgentContext>, String> {
        match Self::current_agent() {
            None => Err(format!(
                "{tool} is for agents running in the background; you are the Lead (ask the user with ask_user, or in your reply)."
            )),
            Some(a) if !a.is_background() => Err(format!(
                "You were started with spawn_agent: your caller waits for your report and can't read {tool} now. Put it in your report instead (a question: make the most reasonable assumption, say which, and go on)."
            )),
            Some(a) => Ok(a),
        }
    }

    /// tell_lead: a note for the caller's next step (it never wakes it).
    pub fn tell_lead(&self, text: &str) -> Result<String, String> {
        let agent = self.background_self(TELL_LEAD)?;
        let text = text.trim();
        if text.is_empty() {
            return Err("'text' is empty.".into());
        }
        let lead = caller_name(&agent);
        agent.transcript.add(
            AgentTranscriptKind::Status,
            &format!("told {lead}: {}", truncate3(text, 200)),
            false,
        );
        self.post_to_caller(&agent, InboxItem::of(&agent, InboxKind::Note, text));
        Ok(format!("Sent; {lead} reads it at its next step."))
    }

    /// ask_lead: ask the caller and wait for the answer (or `timeout`, or a stop).
    pub async fn ask_lead(
        self: &Arc<Self>,
        question: &str,
        timeout: Duration,
    ) -> Result<String, String> {
        let agent = self.background_self(ASK_LEAD)?;
        let question = question.trim();
        if question.is_empty() {
            return Err("'question' is empty.".into());
        }
        let lead = caller_name(&agent);
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.lock_bg()
            .questions
            .insert(agent.id.clone(), PendingQuestion { tx });
        {
            let mut s = agent.state();
            s.question = Some(question.to_string());
            s.current_activity = Some(format!("? waiting for {}", short_caller(&lead)));
        }
        agent.transcript.add(
            AgentTranscriptKind::Status,
            &format!("asked {lead}: {}", truncate3(question, 400)),
            false,
        );
        let _guard = QuestionGuard {
            owner: self.clone(),
            agent: agent.clone(),
        };
        self.refresh(&agent);
        self.post_to_caller(&agent, InboxItem::of(&agent, InboxKind::Question, question));
        let _wait = WaitGuard::new(Some(agent.clone()));
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(_)) => Ok(
                "Your question was dropped (no one can answer it now). Make the most reasonable assumption, say which one in your report, and carry on."
                    .into(),
            ),
            Err(_) => {
                self.remove_question_items(&agent.id);
                self.post_to_caller(
                    &agent,
                    InboxItem::of(
                        &agent,
                        InboxKind::Note,
                        format!(
                            "its question timed out after {} s with no answer; it goes on with its own assumption.",
                            timeout.as_secs()
                        ),
                    ),
                );
                Ok(format!(
                    "No answer within {} s. Make the most reasonable assumption, say which one in your report, and carry on.",
                    timeout.as_secs()
                ))
            }
        }
    }

    /// The user wrote to an agent in its tab: an open question takes it as the answer, else it
    /// is a message (as [`Self::send_message`]); the agent's caller gets a note either way.
    pub fn user_message_to_agent(
        self: &Arc<Self>,
        id_or_number: &str,
        text: &str,
    ) -> AgentMessageResult {
        let Some(agent) = self.find_agent(id_or_number) else {
            return AgentMessageResult::NotFound;
        };
        if self.answer_pending(&agent, text, "the user") {
            agent.record_user_message(text);
            self.post_to_caller(
                &agent,
                InboxItem::of(
                    &agent,
                    InboxKind::UserNote,
                    format!(
                        "the user answered its question directly in its tab: {}",
                        truncate3(text, 1500)
                    ),
                ),
            );
            return AgentMessageResult::Answered;
        }
        let result = self.send_message(&agent.id, text);
        if result == AgentMessageResult::Queued && agent.is_background() {
            self.post_to_caller(
                &agent,
                InboxItem::of(
                    &agent,
                    InboxKind::UserNote,
                    format!(
                        "the user told it directly in its tab: {}",
                        truncate3(text, 1500)
                    ),
                ),
            );
        }
        result
    }

    // ── the orchestrator's hooks ────────────────────────────────────────────

    /// A background agent's progress, for its caller (only the latest is kept).
    pub(super) fn post_progress(&self, agent: &AgentContext, percent: i32, note: Option<&str>) {
        let text = match note {
            Some(n) => format!("{percent}% ({n})"),
            None => format!("{percent}%"),
        };
        self.post_to_caller(agent, InboxItem::of(agent, InboxKind::Progress, text));
    }

    /// A background agent's run ended: its report goes to its caller (which wakes), unless
    /// the caller stopped it. `user_reply`: the note about the user's message to it instead.
    pub(super) fn on_background_finished(&self, context: &AgentContext, user_reply: Option<&str>) {
        if let Some(note) = user_reply {
            self.post_to_caller(context, InboxItem::of(context, InboxKind::UserNote, note));
            return;
        }
        let (status, stopped_by_caller, result, error) = {
            let s = context.state();
            (
                s.status,
                s.stopped_by_caller,
                s.result.clone(),
                s.error.clone(),
            )
        };
        if stopped_by_caller {
            self.bump();
            return;
        }
        if status == AgentStatus::Cancelled {
            self.post_to_caller(
                context,
                InboxItem::of(context, InboxKind::Note, "was stopped by the user."),
            );
            return;
        }
        let word = super::super::manager::status_word(context);
        let body = match status {
            AgentStatus::Completed | AgentStatus::CompletedPartial => {
                result.unwrap_or_else(|| "(no result)".into())
            }
            _ => error.or(result).unwrap_or_default(),
        };
        let files = super::super::manager::files_line(context, &self.cwd);
        let text = format!(
            "finished ({word}):\n{}{files}",
            truncate3(body.trim(), MAX_INBOX_REPORT_CHARS)
        );
        self.post_to_caller(context, InboxItem::of(context, InboxKind::Finished, text));
    }

    /// At an agent's step boundary: its inbox (news from the agents it started) as a message.
    pub(super) fn deliver_inbox(&self, context: &AgentContext) {
        let items = self.take_inbox(&context.id);
        if items.is_empty() {
            return;
        }
        let summary: Vec<String> = items
            .iter()
            .map(|i| {
                format!(
                    "{} {}",
                    i.letter,
                    match i.kind {
                        InboxKind::Question => "asks",
                        InboxKind::Finished => "finished",
                        InboxKind::Progress => "progress",
                        InboxKind::Note => "note",
                        InboxKind::UserNote => "user note",
                    }
                )
            })
            .collect();
        context
            .state()
            .conversation
            .add_user_message(format_inbox(&items, false));
        context.transcript.add(
            AgentTranscriptKind::Status,
            &format!("inbox: {}", summary.join(" \u{b7} ")),
            false,
        );
    }

    /// The background agents `context` started that still run.
    fn running_children(&self, context: &AgentContext) -> Vec<Arc<AgentContext>> {
        self.get_all_agents()
            .into_iter()
            .filter(|a| {
                a.is_active() && a.is_background() && a.caller().is_some_and(|c| c.id == context.id)
            })
            .collect()
    }

    /// A sub-lead about to report while its background agents still run (or with news from
    /// them unread): wait until one asks or finishes (batched over [`WAKE_DEBOUNCE`]), then
    /// go on. False: nothing to wait for (or the wake cap is reached): report now.
    pub(super) async fn idle_wait(&self, context: &Arc<AgentContext>, wakes: &mut u32) -> bool {
        let unread = !self.peek_inbox(&context.id).is_empty();
        if self.running_children(context).is_empty() && !unread {
            return false;
        }
        if *wakes >= MAX_SUB_LEAD_WAKES {
            context.transcript.add(
                AgentTranscriptKind::Status,
                &format!("stopped waiting for its agents after {MAX_SUB_LEAD_WAKES} wakes"),
                false,
            );
            return false;
        }
        *wakes += 1;
        context.state().current_activity = Some("waiting for its agents".into());
        context
            .transcript
            .add(AgentTranscriptKind::Status, "waiting for its agents", false);
        self.refresh(context);
        let _wait = WaitGuard::new(Some(context.clone()));
        let mut rx = self.bg_changed.subscribe();
        loop {
            let inbox = self.peek_inbox(&context.id);
            if inbox.iter().any(InboxItem::wakes) {
                break;
            }
            if self.running_children(context).is_empty() {
                if inbox.is_empty() {
                    context.state().current_activity = Some("thinking".into());
                    return false;
                }
                break;
            }
            tokio::select! {
                _ = rx.changed() => {}
                // agents end without news when they are stopped quietly
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            }
        }
        tokio::time::sleep(WAKE_DEBOUNCE).await;
        context.state().current_activity = Some("thinking".into());
        true
    }
}

/// "Lead" / "Agent B" for a bar ("? waiting for Lead").
fn short_caller(name: &str) -> String {
    name.strip_prefix("the ").unwrap_or(name).to_string()
}

// ── waking the idle Lead ─────────────────────────────────────────────────────

/// What a [`LeadWaker`] asks its host.
pub struct WakerHooks {
    /// The Lead is waiting for the user (no turn runs, nothing queued).
    pub is_idle: Box<dyn Fn() -> bool + Send + Sync>,
    /// Why to wake it now ([`AgentOrchestrator::lead_wake_reason`]), None = nothing to say.
    pub news: Box<dyn Fn() -> Option<String> + Send + Sync>,
    /// Start a wake turn for this reason.
    pub wake: Box<dyn Fn(String) + Send + Sync>,
    /// The cap was reached (once per user turn): the news waits for the user's next message.
    pub capped: Box<dyn Fn(u32) + Send + Sync>,
}

#[derive(Default)]
struct WakerState {
    scheduled: bool,
    wakes: u32,
    capped_told: bool,
}

/// Wakes the Lead when its background agents ask or finish while it waits for the user:
/// arrivals within `debounce` make one wake; never during a turn (the turn's end checks
/// again); at most `max_wakes` wake turns between two of the user's messages, so agents can't
/// keep the Lead busy for ever.
pub struct LeadWaker {
    debounce: Duration,
    max_wakes: u32,
    handle: Option<tokio::runtime::Handle>,
    state: Mutex<WakerState>,
    hooks: WakerHooks,
}

impl LeadWaker {
    pub fn new(
        debounce: Duration,
        max_wakes: u32,
        handle: Option<tokio::runtime::Handle>,
        hooks: WakerHooks,
    ) -> Arc<Self> {
        Arc::new(Self {
            debounce,
            max_wakes,
            handle,
            state: Mutex::new(WakerState::default()),
            hooks,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, WakerState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// News arrived: wake the Lead after the debounce, if it is idle then.
    pub fn poke(self: &Arc<Self>) {
        {
            let mut s = self.lock();
            if s.scheduled {
                return;
            }
            s.scheduled = true;
        }
        let me = self.clone();
        let fut = async move {
            tokio::time::sleep(me.debounce).await;
            me.fire();
        };
        match self
            .handle
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        {
            Some(h) => {
                h.spawn(fut);
            }
            None => self.lock().scheduled = false,
        }
    }

    fn fire(&self) {
        self.lock().scheduled = false;
        if !(self.hooks.is_idle)() {
            return;
        }
        let Some(reason) = (self.hooks.news)() else {
            return;
        };
        {
            let mut s = self.lock();
            if s.wakes >= self.max_wakes {
                if s.capped_told {
                    return;
                }
                s.capped_told = true;
                drop(s);
                (self.hooks.capped)(self.max_wakes);
                return;
            }
            s.wakes += 1;
        }
        (self.hooks.wake)(reason);
    }

    /// The user sent a message: the wake count starts again.
    pub fn user_turn(&self) {
        let mut s = self.lock();
        s.wakes = 0;
        s.capped_told = false;
    }

    /// A turn ended: news that came in during it (after its last step) wakes the Lead now.
    pub fn turn_ended(self: &Arc<Self>) {
        if (self.hooks.news)().is_some() {
            self.poke();
        }
    }

    /// Wake turns taken since the user's last message.
    pub fn wakes(&self) -> u32 {
        self.lock().wakes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(letter: char, kind: InboxKind) -> InboxItem {
        InboxItem {
            agent_id: letter.to_string(),
            letter,
            label: "Job".into(),
            kind,
            text: "text".into(),
            via: None,
        }
    }

    #[test]
    fn wake_reasons_name_the_agents() {
        assert_eq!(wake_reason(&[item('B', InboxKind::Progress)]), None);
        assert_eq!(
            wake_reason(&[item('B', InboxKind::Question)]).as_deref(),
            Some("Agent B's question")
        );
        assert_eq!(
            wake_reason(&[item('C', InboxKind::Finished), item('C', InboxKind::Note)]).as_deref(),
            Some("Agent C finishing")
        );
        assert_eq!(
            wake_reason(&[
                item('B', InboxKind::Question),
                item('C', InboxKind::Finished),
                item('D', InboxKind::Finished)
            ])
            .as_deref(),
            Some("Agents B, C and D")
        );
    }

    #[test]
    fn user_messages_drop_their_inbox_and_wake_turns_show_their_label() {
        let inbox = format_inbox(&[item('B', InboxKind::Question)], true);
        assert!(inbox.starts_with(INBOX_HEADER));
        assert!(inbox.contains("Agent B (Job) asks: text"));
        assert!(inbox.contains("answer_agent"));
        let with_user = format!("{inbox}\n\n{USER_MESSAGE_MARK}\nhello");
        assert_eq!(split_user_message(&with_user), Ok(Some("hello")));
        assert_eq!(split_user_message("plain"), Ok(Some("plain")));
        assert_eq!(split_user_message(&inbox), Ok(None));
        let wake = format!("{inbox}\n\n{}", wake_message("Agent B's question"));
        assert_eq!(
            split_user_message(&wake),
            Err("Lead (woken by Agent B's question)".to_string())
        );
    }
}
