//! The background-agent tools (docs/design/BACKGROUND-AGENTS.md).
//!
//! For an agent that starts others (the Lead, a sub-lead): start_agent, message_agent,
//! answer_agent, check_agents, wait_for_agents, stop_agent. For an agent running in the
//! background: tell_lead, ask_lead. They act on the session's orchestrator through the
//! [`AgentToolsHandle`]; who calls is the agent in the calling flow (none: the Lead).

use std::sync::Arc;
use std::time::Duration;

use orca_abstractions::{
    Tool, ToolCapabilities, ToolContext, ToolErrorCode, ToolRenderHints, ToolResult, ToolRiskLevel,
};
use orca_core::orchestration::background as bg;
use serde_json::Value;

use crate::{AgentToolsHandle, schema, str_arg};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Start,
    Message,
    Answer,
    Check,
    Wait,
    Stop,
    Tell,
    Ask,
}

const ALL: [Kind; 8] = [
    Kind::Start,
    Kind::Message,
    Kind::Answer,
    Kind::Check,
    Kind::Wait,
    Kind::Stop,
    Kind::Tell,
    Kind::Ask,
];

/// The eight tools, wired to `handle`, in this order.
pub fn background_tools(handle: &AgentToolsHandle) -> Vec<Arc<dyn Tool>> {
    ALL.iter()
        .map(|k| {
            Arc::new(BackgroundTool {
                kind: *k,
                handle: handle.clone(),
            }) as Arc<dyn Tool>
        })
        .collect()
}

pub struct BackgroundTool {
    kind: Kind,
    handle: AgentToolsHandle,
}

pub const START_AGENT_DESCRIPTION: &str = concat!(
    "Start a sub-agent in the BACKGROUND and return at once with its letter: you keep working, and keep answering the user, while it runs. ",
    "Same arguments as spawn_agent (task, agent_type, label, model; `to` with a finished agent's letter sends it a follow-up). ",
    "The agent gets its own tab and progress bar. Its progress, notes, questions and final report reach you as an [Agent inbox] block at your next step; ",
    "after you end your turn, a question or a final report wakes you for a short turn. ",
    "Then use answer_agent for its questions, message_agent to steer it, check_agents for the state of all of them, wait_for_agents when you have nothing else to do, stop_agent to stop one. ",
    "Prefer it to spawn_agent for real pieces of work; spawn_agent (which waits for the result) stays for a quick lookup you need before you can go on. ",
    "Each task must be self-contained: the agent can't see your conversation."
);

pub const MESSAGE_AGENT_DESCRIPTION: &str = concat!(
    "Send a message to one of your agents (`to`: its letter). A running agent reads it at its next step; one waiting on a question takes it as the answer; ",
    "a finished one resumes in the background with it (it keeps its context, so say only what is new)."
);

pub const ANSWER_AGENT_DESCRIPTION: &str = concat!(
    "Answer the question one of your agents asked (it waits for this; `to`: its letter, `answer`: your answer). ",
    "If only the user can decide, ask the user first and answer once they reply."
);

pub const CHECK_AGENTS_DESCRIPTION: &str = concat!(
    "The state of your background agents (running with progress and what it is doing, waiting on a question, finished, failed), their models, ",
    "and any news from them you have not read yet. Returns at once."
);

pub const WAIT_FOR_AGENTS_DESCRIPTION: &str = concat!(
    "Wait until your background agents finish (all of them, or the letters given), one of them asks you a question, or the timeout passes ",
    "(default 300 s, at most 1800). Returns their state and their news. Use it only when you have nothing else to do: ",
    "if you end your turn instead, you are woken when they ask or finish."
);

pub const STOP_AGENT_DESCRIPTION: &str =
    "Stop one of your background agents (`to`: its letter), and the agents it started.";

pub const TELL_LEAD_DESCRIPTION: &str = concat!(
    "Send a short note to your lead (who started you) without stopping: it reads it at its next step. ",
    "For news that matters before your final report (a finding that changes the plan, a blocker you work around); not for routine progress (report_progress)."
);

pub const ASK_LEAD_DESCRIPTION: &str = concat!(
    "Ask your lead (who started you) a question you can't decide yourself, and wait for the answer. ",
    "One clear question with the options you see. You pause until it answers, or the timeout passes (default 900 s, at most 3600): ",
    "then make the most reasonable assumption and say which one in your report."
);

impl BackgroundTool {
    fn description_text(&self) -> &'static str {
        match self.kind {
            Kind::Start => START_AGENT_DESCRIPTION,
            Kind::Message => MESSAGE_AGENT_DESCRIPTION,
            Kind::Answer => ANSWER_AGENT_DESCRIPTION,
            Kind::Check => CHECK_AGENTS_DESCRIPTION,
            Kind::Wait => WAIT_FOR_AGENTS_DESCRIPTION,
            Kind::Stop => STOP_AGENT_DESCRIPTION,
            Kind::Tell => TELL_LEAD_DESCRIPTION,
            Kind::Ask => ASK_LEAD_DESCRIPTION,
        }
    }

    fn schema_text(&self) -> &'static str {
        match self.kind {
            Kind::Start => {
                r#"{
        "type": "object",
        "properties": {
            "task": { "type": "string", "description": "A clear, self-contained task for the agent: the goal, the files it owns, the constraints and what done looks like. It can't see your conversation." },
            "agent_type": { "type": "string", "description": "The type of agent (as for spawn_agent): explore, plan, bash, review, general (default), or a team member's name." },
            "label": { "type": "string", "description": "Optional short name for its bar and tab, at most 4 words." },
            "model": { "type": "string", "description": "Optional model for this agent, one the server offers. Leave it out for the agent type's or your model." },
            "to": { "type": "string", "description": "Follow-up: the letter of an agent that finished; it resumes in the background with the task as its next message." }
        },
        "required": ["task"]
    }"#
            }
            Kind::Message => {
                r#"{
        "type": "object",
        "properties": {
            "to": { "type": "string", "description": "The agent's letter (e.g. \"B\")." },
            "text": { "type": "string", "description": "The message." }
        },
        "required": ["to", "text"]
    }"#
            }
            Kind::Answer => {
                r#"{
        "type": "object",
        "properties": {
            "to": { "type": "string", "description": "The letter of the agent that asked." },
            "answer": { "type": "string", "description": "Your answer." }
        },
        "required": ["to", "answer"]
    }"#
            }
            Kind::Check => r#"{ "type": "object", "properties": {} }"#,
            Kind::Wait => {
                r#"{
        "type": "object",
        "properties": {
            "letters": { "type": "array", "items": { "type": "string" }, "description": "Optional: the agents to wait for (e.g. [\"B\", \"C\"]). Default: all your running background agents." },
            "timeout_seconds": { "type": "integer", "description": "Optional: how long to wait at most (default 300, at most 1800)." }
        }
    }"#
            }
            Kind::Stop => {
                r#"{
        "type": "object",
        "properties": {
            "to": { "type": "string", "description": "The agent's letter." }
        },
        "required": ["to"]
    }"#
            }
            Kind::Tell => {
                r#"{
        "type": "object",
        "properties": {
            "text": { "type": "string", "description": "The note, a line or two." }
        },
        "required": ["text"]
    }"#
            }
            Kind::Ask => {
                r#"{
        "type": "object",
        "properties": {
            "question": { "type": "string", "description": "One clear question, with the options you see." },
            "timeout_seconds": { "type": "integer", "description": "Optional: how long to wait for the answer (default 900, at most 3600)." }
        },
        "required": ["question"]
    }"#
            }
        }
    }
}

/// A seconds argument as a duration, `default` when absent, at most `max`.
fn seconds_arg(args: &Value, key: &str, default: Duration, max: Duration) -> Duration {
    let secs = match args.get(key) {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    match secs {
        Some(s) if s.is_finite() && s > 0.0 => Duration::from_secs_f64(s).min(max),
        _ => default,
    }
}

/// `letters` as a list (an array, or one string "B, C").
fn letters_arg(args: &Value) -> Vec<String> {
    match args.get("letters") {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(Value::String(s)) => s
            .split([',', ' '])
            .filter(|p| !p.trim().is_empty())
            .map(|p| p.trim().to_string())
            .collect(),
        _ => Vec::new(),
    }
}

#[allow(clippy::result_large_err)] // the error is the tool's result itself, returned once
fn required_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolResult> {
    match str_arg(args, key).filter(|s| !s.trim().is_empty()) {
        Some(s) => Ok(s),
        None => Err(ToolResult::error_with(
            format!("'{key}' is required."),
            ToolErrorCode::InvalidArguments,
        )),
    }
}

fn outcome(r: Result<String, String>) -> ToolResult {
    match r {
        Ok(s) => ToolResult::success(s),
        Err(e) => ToolResult::error(e),
    }
}

#[async_trait::async_trait]
impl Tool for BackgroundTool {
    fn name(&self) -> &str {
        match self.kind {
            Kind::Start => bg::START_AGENT,
            Kind::Message => bg::MESSAGE_AGENT,
            Kind::Answer => bg::ANSWER_AGENT,
            Kind::Check => bg::CHECK_AGENTS,
            Kind::Wait => bg::WAIT_FOR_AGENTS,
            Kind::Stop => bg::STOP_AGENT,
            Kind::Tell => bg::TELL_LEAD,
            Kind::Ask => bg::ASK_LEAD,
        }
    }

    fn description(&self) -> &str {
        self.description_text()
    }

    fn risk_level(&self) -> ToolRiskLevel {
        // Starting an agent is a spawn (as spawn_agent); talking to one changes nothing outside.
        match self.kind {
            Kind::Start => ToolRiskLevel::Moderate,
            _ => ToolRiskLevel::ReadOnly,
        }
    }

    fn capabilities(&self) -> ToolCapabilities {
        match self.kind {
            Kind::Wait | Kind::Ask => ToolCapabilities::LONG_RUNNING,
            _ => ToolCapabilities::default(),
        }
    }

    fn affected_file_paths(&self, _args: &Value, _ctx: &ToolContext) -> Vec<String> {
        Vec::new()
    }

    fn render_hints(&self) -> Option<ToolRenderHints> {
        let (emoji, short, keys): (&'static str, &'static str, &'static [&'static str]) =
            match self.kind {
                Kind::Start => (
                    "\u{1f680}",
                    "Start background agent",
                    &["label", "agent_type", "task"],
                ),
                Kind::Message => ("\u{1f4e8}", "Message agent", &["to", "text"]),
                Kind::Answer => ("\u{1f4ac}", "Answer agent", &["to", "answer"]),
                Kind::Check => ("\u{1f4cb}", "Check agents", &[]),
                Kind::Wait => ("\u{23f3}", "Wait for agents", &["letters"]),
                Kind::Stop => ("\u{1f6d1}", "Stop agent", &["to"]),
                Kind::Tell => ("\u{1f4dd}", "Note to lead", &["text"]),
                Kind::Ask => ("\u{2753}", "Ask lead", &["question"]),
            };
        Some(ToolRenderHints {
            emoji,
            short_description: short,
            summary_arg_keys: keys,
            aliases: &[],
        })
    }

    fn parameter_schema(&self) -> Value {
        schema(self.schema_text())
    }

    async fn execute(&self, args: &Value, _ctx: &ToolContext) -> ToolResult {
        let Some(manager) = self.handle.get() else {
            return ToolResult::error("Background agents are not configured.");
        };
        let o = manager.orchestrator().clone();
        match self.kind {
            Kind::Start => {
                let task = match required_str(args, "task") {
                    Ok(t) => t,
                    Err(e) => return e,
                };
                let agent_type = str_arg(args, "agent_type")
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or("general");
                outcome(
                    manager
                        .run_start_tool(
                            task,
                            agent_type,
                            str_arg(args, "label"),
                            str_arg(args, "model"),
                            str_arg(args, "to"),
                        )
                        .await,
                )
            }
            Kind::Message => {
                let (to, text) = match (required_str(args, "to"), required_str(args, "text")) {
                    (Ok(to), Ok(t)) => (to, t),
                    (Err(e), _) | (_, Err(e)) => return e,
                };
                outcome(o.message_agent(to, text))
            }
            Kind::Answer => {
                let (to, answer) = match (required_str(args, "to"), required_str(args, "answer")) {
                    (Ok(to), Ok(a)) => (to, a),
                    (Err(e), _) | (_, Err(e)) => return e,
                };
                outcome(o.answer_agent(to, answer))
            }
            Kind::Check => ToolResult::success(o.check_agents()),
            Kind::Wait => {
                let timeout = seconds_arg(
                    args,
                    "timeout_seconds",
                    bg::DEFAULT_WAIT_TIMEOUT,
                    bg::MAX_WAIT_TIMEOUT,
                );
                ToolResult::success(o.wait_for_agents(&letters_arg(args), timeout).await)
            }
            Kind::Stop => match required_str(args, "to") {
                Ok(to) => outcome(o.stop_agent(to)),
                Err(e) => e,
            },
            Kind::Tell => match required_str(args, "text") {
                Ok(t) => outcome(o.tell_lead(t)),
                Err(e) => e,
            },
            Kind::Ask => {
                let question = match required_str(args, "question") {
                    Ok(q) => q,
                    Err(e) => return e,
                };
                let timeout = seconds_arg(
                    args,
                    "timeout_seconds",
                    bg::DEFAULT_ASK_TIMEOUT,
                    bg::MAX_ASK_TIMEOUT,
                );
                outcome(o.ask_lead(question, timeout).await)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_tool_has_a_valid_schema_and_a_known_name() {
        for t in background_tools(&AgentToolsHandle::new()) {
            assert!(t.parameter_schema().is_object(), "{}", t.name());
            assert!(
                bg::is_lead_side_tool(t.name()) || bg::is_agent_side_tool(t.name()),
                "{}",
                t.name()
            );
        }
    }

    #[test]
    fn seconds_and_letters_parse_leniently() {
        let d = Duration::from_secs(300);
        let m = Duration::from_secs(1800);
        assert_eq!(seconds_arg(&json!({}), "t", d, m), d);
        assert_eq!(
            seconds_arg(&json!({"t": 10}), "t", d, m),
            Duration::from_secs(10)
        );
        assert_eq!(
            seconds_arg(&json!({"t": "20"}), "t", d, m),
            Duration::from_secs(20)
        );
        assert_eq!(seconds_arg(&json!({"t": 99999}), "t", d, m), m);
        assert_eq!(seconds_arg(&json!({"t": -1}), "t", d, m), d);
        assert_eq!(letters_arg(&json!({"letters": ["B", "C"]})), ["B", "C"]);
        assert_eq!(letters_arg(&json!({"letters": "B, C"})), ["B", "C"]);
        assert!(letters_arg(&json!({})).is_empty());
    }
}
