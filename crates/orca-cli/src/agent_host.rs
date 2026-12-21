//! The orchestrator behind the REPL's and the web UI's sub-agent features: `/review`,
//! `/workflow`, `/agent`, `/agents` ([`ReplAgentHost`]) and the agent tabs and bars of
//! `--hostui` sessions ([`WebAgentHost`], `LiveSessionAdapter`'s agent part).

use std::sync::Arc;

use async_trait::async_trait;
use orca_core::config::OrcaConfig;
use orca_core::live::LiveAgent;
use orca_core::orchestration::transcript::{AgentTranscriptEntry, AgentTranscriptKind};
use orca_core::orchestration::types::AgentStatus;
use orca_core::orchestration::{
    AgentContext, AgentManager, AgentMessageResult, AgentOrchestrator, LEAD_ID, can_resume,
};
use orca_webui::live::{LiveAgentEntry, LiveAgentMessageResult, LiveAgentTranscript};

use crate::commands::{AgentHost, AgentRunOutcome};

/// The REPL's sub-agents: the session's [`AgentManager`].
pub struct ReplAgentHost {
    manager: Arc<AgentManager>,
}

impl ReplAgentHost {
    pub fn new(manager: Arc<AgentManager>) -> Self {
        Self { manager }
    }
}

/// What a finished run reports to `/review`.
pub fn run_outcome(c: &AgentContext) -> AgentRunOutcome {
    let status = c.status();
    AgentRunOutcome {
        completed: status == AgentStatus::Completed,
        status: status.as_str().to_string(),
        iterations: c.iteration_count().max(0) as u32,
        result: c.result(),
        error: c.error(),
    }
}

#[async_trait]
impl AgentHost for ReplAgentHost {
    async fn spawn_agent(&self, task: &str, agent_type: &str) -> Result<AgentRunOutcome, String> {
        let c = self
            .manager
            .orchestrator()
            .spawn_agent(task, agent_type)
            .await;
        Ok(run_outcome(&c))
    }

    fn manager(&self) -> Option<Arc<AgentManager>> {
        Some(self.manager.clone())
    }
}

/// Most of a message the user sends an agent from its tab.
pub const MAX_AGENT_MESSAGE_CHARS: usize = 50_000;

/// The web UI's agent tabs and bars over the session's orchestrator.
///
/// A profile or mode change (entering Team mode, say) makes the session again, and with it a
/// new orchestrator for its agent tools: [`WebAgentHost::adopt`] moves the tabs onto it, and
/// the earlier orchestrators' agents stay listed (some may still be running).
pub struct WebAgentHost {
    /// The orchestrator the Lead's agent tools spawn on now, and its manager.
    current: std::sync::RwLock<(Arc<AgentOrchestrator>, Option<Arc<AgentManager>>)>,
    /// Those of the sessions this one replaced, oldest first.
    earlier: std::sync::Mutex<Vec<Arc<AgentOrchestrator>>>,
    config: std::sync::RwLock<OrcaConfig>,
    in_turn: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Where [`Self::attach`] publishes (an adopted orchestrator is attached there too).
    attached: std::sync::Mutex<Option<Attached>>,
    /// The Lead's wake hook (BACKGROUND-AGENTS.md), set on every orchestrator it follows.
    lead_wake: std::sync::Mutex<Option<orca_core::orchestration::background::LeadWakeHook>>,
}

#[derive(Clone)]
struct Attached {
    bus: Arc<orca_core::live::LiveEventBus>,
    decorate: Option<orca_webui::bridge::AgentsDecorator>,
}

impl WebAgentHost {
    /// `in_turn`: whether the Lead's turn runs now (its bar's status).
    pub fn new(
        orchestrator: Arc<AgentOrchestrator>,
        config: OrcaConfig,
        in_turn: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self {
            current: std::sync::RwLock::new((orchestrator, None)),
            earlier: std::sync::Mutex::new(Vec::new()),
            config: std::sync::RwLock::new(config),
            in_turn,
            attached: std::sync::Mutex::new(None),
            lead_wake: std::sync::Mutex::new(None),
        }
    }

    /// The session's manager (its background hand-offs stop with the Lead).
    pub fn with_manager(self, manager: Arc<AgentManager>) -> Self {
        self.current.write().unwrap_or_else(|e| e.into_inner()).1 = Some(manager);
        self
    }

    /// The orchestrator the tabs follow now.
    pub fn orchestrator(&self) -> Arc<AgentOrchestrator> {
        self.current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .clone()
    }

    fn manager(&self) -> Option<Arc<AgentManager>> {
        self.current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .1
            .clone()
    }

    /// Every orchestrator of this tab, the current one first.
    fn orchestrators(&self) -> Vec<Arc<AgentOrchestrator>> {
        let mut all = vec![self.orchestrator()];
        all.extend(
            self.earlier
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .rev()
                .cloned(),
        );
        all
    }

    /// The session was made again (profile or mode change) with its own agent tools: follow
    /// `manager`'s orchestrator from now on. Its numbering and letters carry on from the
    /// current one, the earlier agents stay listed, and the bars are published at once.
    pub fn adopt(self: &Arc<Self>, manager: Arc<AgentManager>, config: OrcaConfig) {
        let next = manager.orchestrator().clone();
        let previous = {
            let mut cur = self.current.write().unwrap_or_else(|e| e.into_inner());
            if Arc::ptr_eq(&cur.0, &next) {
                cur.1 = Some(manager);
                return;
            }
            // Numbering, letters, and the background agents' inboxes carry on.
            next.continue_from(&cur.0);
            std::mem::replace(&mut *cur, (next.clone(), Some(manager))).0
        };
        let hook = self
            .lead_wake
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(hook) = hook {
            next.set_lead_wake(Some(hook));
            next.set_background_interactive(true);
        }
        self.earlier
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(previous);
        *self.config.write().unwrap_or_else(|e| e.into_inner()) = config;
        let attached = self
            .attached
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(a) = attached {
            self.subscribe(&next, &a);
            self.publish(&a);
        }
    }

    /// Publish on `bus`: the agent bars whenever an agent changes (`OnAgentEvent` +
    /// `FlushAgents`), and a notice when an agent the user continued from its tab replies
    /// (`OnUserAgentReplied`).
    /// `decorate`: the session's view of the list (a bridge's Lead bar), `None` as is.
    pub fn attach(
        self: &Arc<Self>,
        bus: Arc<orca_core::live::LiveEventBus>,
        decorate: Option<orca_webui::bridge::AgentsDecorator>,
    ) {
        let a = Attached { bus, decorate };
        *self.attached.lock().unwrap_or_else(|e| e.into_inner()) = Some(a.clone());
        for o in self.orchestrators() {
            self.subscribe(&o, &a);
        }
    }

    fn publish(&self, a: &Attached) {
        if !a.bus.is_active() {
            return;
        }
        let mut agents = orca_webui::live::AgentHost::agents(self);
        if let Some(d) = &a.decorate {
            agents = d(agents);
        }
        a.bus.publish(
            orca_core::live::types::AGENTS,
            serde_json::json!({ "agents": agents }),
        );
    }

    fn subscribe(self: &Arc<Self>, o: &Arc<AgentOrchestrator>, a: &Attached) {
        let me = Arc::downgrade(self);
        let on_event = a.clone();
        o.subscribe(move |_| {
            if let Some(me) = me.upgrade() {
                me.publish(&on_event);
            }
        });
        let bus = a.bus.clone();
        o.on_user_agent_replied(move |agent: &AgentContext, _note: &str| {
            bus.publish(
                orca_core::live::types::NOTICE,
                serde_json::json!({"level": "info", "text": reply_notice(agent)}),
            );
        });
    }

    /// The agent and the orchestrator it belongs to.
    fn owned(&self, id: &str) -> Option<(Arc<AgentOrchestrator>, Arc<AgentContext>)> {
        if id.is_empty() {
            return None;
        }
        self.orchestrators().into_iter().find_map(|o| {
            let a = o.get_all_agents().into_iter().find(|a| a.id == id)?;
            Some((o, a))
        })
    }

    fn by_id(&self, id: &str) -> Option<Arc<AgentContext>> {
        self.owned(id).map(|(_, a)| a)
    }

    /// Every agent of this tab (earlier orchestrators' too), each once.
    fn all_agents(&self) -> Vec<Arc<AgentContext>> {
        let mut seen = std::collections::HashSet::new();
        let mut all = Vec::new();
        for o in self.orchestrators().iter().rev() {
            for a in o.get_all_agents() {
                if seen.insert(a.id.clone()) {
                    all.push(a);
                }
            }
        }
        all
    }
}

/// The main chat's line when an agent the user continued replies.
pub fn reply_notice(agent: &AgentContext) -> String {
    let mut reply = agent
        .result()
        .or_else(|| agent.error())
        .unwrap_or_else(|| "(no reply)".into());
    // The note for the Lead repeats what the user wrote; the user knows.
    if let Some(at) = reply.find("\n\n[User told this agent directly") {
        reply.truncate(at);
    }
    if orca_tools_common::utf16_len(&reply) > 600 {
        let mut cut = String::new();
        let mut units = 0;
        for ch in reply.chars() {
            if units + ch.len_utf16() > 600 {
                break;
            }
            units += ch.len_utf16();
            cut.push(ch);
        }
        reply = format!("{cut}\u{2026}");
    }
    format!(
        "You messaged {} ({}); its reply:\n{reply}\n\nThe Lead gets this with your next message.",
        agent.tag(),
        agent.label()
    )
}

fn display_label(a: &AgentContext) -> String {
    let label = a.label();
    if label.trim().is_empty() {
        a.tag()
    } else {
        label
    }
}

/// `LiveSessionAdapter.ToLive`.
pub fn to_live(agent_id: &str, e: &AgentTranscriptEntry) -> LiveAgentEntry {
    LiveAgentEntry {
        agent_id: agent_id.to_string(),
        n: e.n,
        at: {
            let d =
                e.at.duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default();
            orca_webui::util::iso_from_unix(d.as_secs() as i64, d.subsec_nanos())
        },
        kind: match e.kind {
            AgentTranscriptKind::Task => "task",
            AgentTranscriptKind::AssistantText => "assistant",
            AgentTranscriptKind::ToolCall => "tool",
            AgentTranscriptKind::ToolResult => "toolResult",
            AgentTranscriptKind::UserMessage => "message",
            _ => "status",
        }
        .to_string(),
        text: e.text.clone(),
        is_error: e.is_error,
        tool: e.tool.clone(),
        args: e.args.clone(),
        from: e.from.clone(),
    }
}

#[async_trait]
impl orca_webui::live::AgentHost for WebAgentHost {
    /// `BuildAgents`: the Lead's bar, then running helpers and the six most recent finished.
    fn agents(&self) -> Vec<LiveAgent> {
        let o = &self.orchestrator();
        // The model this conversation asks for now (its picker or /model), not the one the
        // session started with.
        let model = o.lead_model().or_else(|| {
            self.config
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .lm_studio
                .primary_model()
                .map(str::to_string)
        });
        let mut list = vec![LiveAgent {
            id: LEAD_ID.into(),
            letter: "L".into(),
            label: "Lead".into(),
            kind: o.lead_request_mode().unwrap_or_else(|| "main".into()),
            status: if (self.in_turn)() { "running" } else { "idle" }.into(),
            progress: o.lead_progress(),
            note: o.lead_note(),
            activity: None,
            slot: None,
            model: model.clone(),
            is_lead: true,
            requested_model: model.clone(),
            served_model: None,
            model_source: None,
            question: None,
            waiting_on: None,
            background: false,
        }];
        let all = self.all_agents();
        let mut finished: Vec<_> = all.iter().filter(|a| !a.is_active()).cloned().collect();
        finished.sort_by_key(|a| std::cmp::Reverse(a.completed_at()));
        let shown = all
            .iter()
            .filter(|a| a.is_active())
            .cloned()
            .chain(finished.into_iter().take(6))
            .take(16);
        for a in shown {
            let question = a.pending_question();
            let waiting_on = question.as_ref().map(|_| match a.caller() {
                Some(c) => c.tag(),
                None => "Lead".to_string(),
            });
            let (slot, configured, source) = {
                let s = a.state();
                (
                    s.slot.clone().or_else(|| s.last_slot.clone()),
                    // A named provider's model once resolved, else the agent's own choice
                    // (fixed at spawn: a later model pick does not change it).
                    s.provider_model
                        .clone()
                        .or_else(|| s.model_choice.model.clone())
                        .or_else(|| s.model_tag.clone())
                        .or_else(|| model.clone()),
                    s.model_choice.source.as_str().to_string(),
                )
            };
            list.push(LiveAgent {
                id: a.id.clone(),
                letter: a.letter().to_string(),
                label: display_label(&a),
                kind: a.agent_type.clone(),
                status: a.status().as_str().to_lowercase(),
                progress: Some(if a.is_active() {
                    a.estimated_progress()
                } else {
                    1.0
                }),
                note: a.progress_note(),
                activity: a.current_activity(),
                slot,
                model: configured.clone(),
                is_lead: false,
                requested_model: configured,
                served_model: None,
                model_source: Some(source),
                question,
                waiting_on,
                background: a.is_background(),
            });
        }
        list
    }

    async fn transcript(&self, agent_id: &str) -> Option<LiveAgentTranscript> {
        let a = self.by_id(agent_id)?;
        let c = a.transcript.capture();
        let active = a.is_active();
        Some(LiveAgentTranscript {
            agent_id: a.id.clone(),
            letter: a.letter().to_string(),
            label: display_label(&a),
            kind: a.agent_type.clone(),
            status: a.status().as_str().to_lowercase(),
            task: a.task.clone(),
            entries: c.entries.iter().map(|e| to_live(&a.id, e)).collect(),
            dropped: c.dropped as i32,
            streaming: c.streaming,
            stream_end: c.stream_end,
            can_message: active || can_resume(&a),
            can_cancel: active,
            result: if active {
                None
            } else {
                a.result().or_else(|| a.error())
            },
            question: a.pending_question(),
        })
    }

    async fn send_message(&self, agent_id: &str, text: &str) -> LiveAgentMessageResult {
        if text.trim().is_empty() {
            return LiveAgentMessageResult::new(false, "empty", Some("Empty message."));
        }
        let len = orca_tools_common::utf16_len(text);
        if len > MAX_AGENT_MESSAGE_CHARS {
            return LiveAgentMessageResult::new(
                false,
                "tooLong",
                Some(&format!(
                    "Message too long ({} characters; the limit is {}).",
                    orca_webui::util::group_thousands(len),
                    orca_webui::util::group_thousands(MAX_AGENT_MESSAGE_CHARS)
                )),
            );
        }
        let Some((owner, a)) = self.owned(agent_id) else {
            return LiveAgentMessageResult::new(
                false,
                "notFound",
                Some("No such agent in this session."),
            );
        };
        let tag = a.tag();
        // An agent waiting on its question takes the message as the answer; a background
        // agent's caller (the Lead) gets a note of what the user said either way.
        let lead = match a.caller() {
            Some(c) => c.tag(),
            None => "the Lead".to_string(),
        };
        match owner.user_message_to_agent(&a.id, text.trim()) {
            AgentMessageResult::Answered => LiveAgentMessageResult::new(
                true,
                "answered",
                Some(&format!(
                    "{tag} was waiting on its question: your message answered it. {lead} gets a note."
                )),
            ),
            AgentMessageResult::Queued if a.is_background() => LiveAgentMessageResult::new(
                true,
                "queued",
                Some(&format!(
                    "{tag} gets it at its next step; {lead} gets a note."
                )),
            ),
            AgentMessageResult::Queued => LiveAgentMessageResult::new(
                true,
                "queued",
                Some(&format!("{tag} gets it at its next turn.")),
            ),
            AgentMessageResult::Resumed => LiveAgentMessageResult::new(
                true,
                "resumed",
                Some(&format!("{tag} is continuing with your message.")),
            ),
            AgentMessageResult::NotAccepting => LiveAgentMessageResult::new(
                false,
                "notAccepting",
                Some(&format!(
                    "{tag} finished and kept no conversation, so it can't be continued; ask the Lead instead."
                )),
            ),
            AgentMessageResult::NotFound => LiveAgentMessageResult::new(
                false,
                "notFound",
                Some("No such agent in this session."),
            ),
        }
    }

    async fn cancel(&self, agent_id: &str) -> bool {
        // The agents it started in the background stop with it.
        match self.owned(agent_id) {
            Some((owner, a)) => owner.stop_by_user(&a.id),
            None => false,
        }
    }

    fn set_lead_wake(&self, hook: Option<orca_core::orchestration::background::LeadWakeHook>) {
        *self.lead_wake.lock().unwrap_or_else(|e| e.into_inner()) = hook.clone();
        let o = self.orchestrator();
        // The web UI answers approvals while no turn runs: background agents may ask.
        o.set_background_interactive(hook.is_some());
        o.set_lead_wake(hook);
    }

    fn lead_wake_reason(&self) -> Option<String> {
        self.orchestrator().lead_wake_reason()
    }

    fn cancel_lead_agents(&self) -> usize {
        let now = match self.manager() {
            Some(m) => m.cancel_lead_work(),
            None => self.orchestrator().cancel_lead_agents(),
        };
        // Agents the Lead started before the session was made again stop with it too.
        let earlier: Vec<_> = self
            .earlier
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        now + earlier
            .iter()
            .map(|o| o.cancel_lead_agents())
            .sum::<usize>()
    }
}
