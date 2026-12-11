//! What the user sees during a turn: streamed text (tool-call and next-prompt tags filtered
//! out), thinking, tool calls and their results (`ToolCallRenderer`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use orca_abstractions::{Tool, ToolResult};
use orca_core::agent::AgentObserver;
use orca_core::client::ToolCall;

use crate::render::markdown::MarkdownStreamRenderer;
use crate::render::tag_filters::{NextPromptTagFilter, ToolCallTagFilter};
use crate::render::tool_call::ToolCallRenderer;
use crate::ui::Console;
use crate::ui::markup::escape;

use super::state::ReplState;
use super::status_line::SharedTracker;

pub struct TurnObserver {
    console: Console,
    state: ReplState,
    tools: ToolCallRenderer,
    /// The tools by name (for summaries), taken from the session's registry.
    registry: HashMap<String, Arc<dyn Tool>>,
    started: HashMap<String, Instant>,
    think: orca_core::agent::think_tag_filter::ThinkTagFilter,
    tag_filter: ToolCallTagFilter,
    next_prompt: NextPromptTagFilter,
    markdown: MarkdownStreamRenderer,
    /// Text streamed since the last line break (to end the line before a tool header).
    mid_line: bool,
    in_reasoning: bool,
    /// `StreamingRenderer.Suppressed`: model text and thinking are not shown (the benchmark
    /// runner); tool calls still are.
    suppressed: bool,
    /// A tool ran this turn: from then on the text is collected in `wrap_up` and shown once
    /// at the end of the turn (C# `ToolsExecuted` / `SummaryBuffer` / `RenderFinalSummary`).
    tools_ran: bool,
    wrap_up: String,
    /// What the turn is doing now, for the status line (none: nothing draws it).
    phase: Option<SharedTracker>,
}

impl TurnObserver {
    pub fn new(console: Console, state: ReplState, tools: &[Arc<dyn Tool>]) -> Self {
        Self {
            tools: ToolCallRenderer::new(console.clone()),
            markdown: MarkdownStreamRenderer::new(console.clone()),
            console,
            state,
            registry: tools
                .iter()
                .map(|t| (t.name().to_string(), t.clone()))
                .collect(),
            started: HashMap::new(),
            think: orca_core::agent::think_tag_filter::ThinkTagFilter::new(),
            tag_filter: ToolCallTagFilter::new(),
            next_prompt: NextPromptTagFilter::new(),
            mid_line: false,
            in_reasoning: false,
            suppressed: false,
            tools_ran: false,
            wrap_up: String::new(),
            phase: None,
        }
    }

    /// Keep `tracker` up to date with what the turn is doing (the status line reads it).
    pub fn with_phase(mut self, tracker: Option<SharedTracker>) -> Self {
        self.phase = tracker;
        self
    }

    fn track(&self, f: impl FnOnce(&mut orca_core::live::phase::PhaseTracker)) {
        if let Some(t) = &self.phase {
            f(&mut t.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }

    /// Hide streamed text and thinking (`StreamingRenderer.Suppressed = true`).
    pub fn suppressed(mut self) -> Self {
        self.suppressed = true;
        self
    }

    fn end_line(&mut self) {
        self.markdown.finish();
        if self.in_reasoning {
            self.console.raw("\x1b[0m");
            self.in_reasoning = false;
        }
        if self.mid_line {
            self.console.raw("\n");
            self.mid_line = false;
        }
    }

    /// The turn was cancelled: the partial reply stays as it is on screen (the collected
    /// wrap-up is shown, as C# renders its summary buffer in `finally`).
    pub fn cancel(&mut self) {
        self.markdown.clear();
        if self.in_reasoning {
            self.console.raw("[0m");
            self.in_reasoning = false;
        }
        self.show_wrap_up();
    }

    /// End the streamed output (before the turn footer); the suggested next prompt, if the
    /// model gave one.
    pub fn finish(&mut self) -> Option<String> {
        self.end_line();
        self.show_wrap_up();
        self.next_prompt.captured_prompt()
    }

    /// `RenderFinalSummary`: the text collected since a tool ran, rendered once.
    fn show_wrap_up(&mut self) {
        let text = std::mem::take(&mut self.wrap_up);
        if !text.is_empty() && !self.suppressed {
            self.markdown.append(&text);
            self.markdown.finish();
        }
    }
}

impl AgentObserver for TurnObserver {
    fn on_text(&mut self, text: &str) {
        if self.suppressed {
            return;
        }
        if self.in_reasoning {
            self.end_line();
        }
        let (thinking, visible) = self.think.process(text);
        if !visible.is_empty() {
            self.track(|t| {
                t.text();
            });
        }
        if !thinking.is_empty() {
            self.on_reasoning(&thinking);
            if self.in_reasoning {
                self.end_line();
            }
        }
        let shown = self.tag_filter.filter(&visible);
        let shown = self.next_prompt.filter(&shown);
        if shown.is_empty() {
            return;
        }
        if self.tools_ran {
            self.wrap_up.push_str(&shown);
            return;
        }
        self.markdown.append(&shown);
    }

    fn on_reasoning(&mut self, text: &str) {
        if !text.is_empty() {
            self.track(|t| {
                t.reasoning();
            });
        }
        if self.suppressed || !self.state.show_thinking() {
            return;
        }
        if !self.in_reasoning {
            self.end_line();
            self.console.raw("\x1b[2m");
            self.in_reasoning = true;
        }
        self.console.raw(text);
        self.mid_line = !text.ends_with('\n');
    }

    fn on_phase(&mut self, phase: &orca_core::live::phase::TurnPhase) {
        self.track(|t| {
            t.set(phase.clone());
        });
    }

    fn on_tool_start(&mut self, call: &ToolCall) {
        self.track(|t| {
            t.tool_started(&call.id, &call.name, &call.arguments);
        });
        self.end_line();
        self.started.insert(call.id.clone(), Instant::now());
        let tool = self.registry.get(&call.name).cloned();
        self.tools
            .render_tool_call(&call.name, &call.arguments, tool.as_deref(), &self.state);
    }

    fn on_tool_output(&mut self, line: &str) {
        if self.state.show_full_tool_output() {
            self.console
                .markup_line(&format!("    [dim]{}[/]", escape(line)));
        }
    }

    fn on_wrap_up(&mut self, replacement: Option<&str>) {
        self.wrap_up.clear();
        if let Some(text) = replacement {
            self.wrap_up.push_str(text);
        }
    }

    fn on_tool_end(&mut self, call: &ToolCall, result: &ToolResult) {
        self.track(|t| {
            t.tool_ended(&call.id);
        });
        self.tools_ran = true;
        let elapsed = self.started.remove(&call.id).map(|t| t.elapsed());
        let tool = self.registry.get(&call.name).cloned();
        self.tools.render_tool_result(
            &call.name,
            &result.content,
            result.is_error,
            elapsed,
            Some(&call.arguments),
            tool.as_deref(),
            &self.state,
        );
    }

    fn on_notice(&mut self, message: &str) {
        self.end_line();
        self.console
            .markup_line(&format!("[yellow]{}[/]", escape(message)));
    }

    fn on_reconnecting(&mut self, status: &str) {
        self.end_line();
        self.console
            .markup_line(&format!("[dim]{}[/]", escape(status)));
    }

    fn on_retract(&mut self, assistant: usize, reasoning: usize) {
        // Printed text stays on the terminal: say that the reply above starts over.
        if assistant + reasoning > 0 && !self.suppressed {
            self.end_line();
            self.console
                .markup_line("[dim](the reply above was cut off; it is asked again)[/]");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call() -> ToolCall {
        ToolCall {
            id: "c1".into(),
            name: "read_file".into(),
            arguments: "{}".into(),
        }
    }

    /// Text after a tool ran is collected and shown once at the end (C# `SummaryBuffer`): a
    /// requested summary replaces the wrap-up streamed before it (cross-check 225).
    #[test]
    fn text_after_a_tool_shows_once_at_the_end() {
        let (console, buf) = Console::buffer();
        let mut o = TurnObserver::new(console, ReplState::default(), &[]);
        o.on_text("Reading. ");
        o.on_tool_end(&call(), &ToolResult::success("ok"));
        o.on_text("Wrap-up one.");
        o.on_wrap_up(None);
        o.on_text("Summary two.");
        let before = Console::buffer_text(&buf);
        assert!(!before.contains("Wrap-up one.") && !before.contains("Summary two."));
        o.finish();
        let after = Console::buffer_text(&buf);
        assert!(after.contains("Reading.") && !after.contains("Wrap-up one."));
        assert_eq!(after.matches("Summary two.").count(), 1);
    }

    /// The status line's tracker follows the turn: the phases the core reports, reasoning
    /// (also when it is not shown, and when it arrives as `<think>` text), the reply, a tool
    /// while it runs, and nothing known between steps.
    #[test]
    fn the_tracker_follows_the_turn() {
        use orca_core::live::phase::{PhaseTracker, TurnPhase};
        use std::sync::{Arc, Mutex};
        let (console, _buf) = Console::buffer();
        let tracker = Arc::new(Mutex::new(PhaseTracker::new()));
        let mut o =
            TurnObserver::new(console, ReplState::default(), &[]).with_phase(Some(tracker.clone()));
        let label = || tracker.lock().unwrap().view().label;
        assert_eq!(label(), "Working");
        o.on_phase(&TurnPhase::ReadingPrompt {
            model: Some("qwen".into()),
            prompt_tokens: Some(48_213),
        });
        assert_eq!(label(), "Reading the prompt (48k tokens)");
        o.on_reasoning("hm");
        assert_eq!(label(), "Thinking");
        o.on_text("Hello");
        assert_eq!(label(), "Writing the reply");
        o.on_text("<think>more");
        assert_eq!(label(), "Thinking");
        o.on_text("</think>Done.");
        assert_eq!(label(), "Writing the reply");
        let bash = ToolCall {
            id: "c2".into(),
            name: "bash".into(),
            arguments: r#"{"command":"cargo test"}"#.into(),
        };
        o.on_tool_start(&bash);
        assert_eq!(label(), "Running bash \u{b7} cargo test");
        o.on_tool_end(&bash, &ToolResult::success("ok"));
        assert_eq!(label(), "Working");
        assert_eq!(tracker.lock().unwrap().view().phase, None);
    }

    #[test]
    fn a_standing_wrap_up_replaces_the_collected_text() {
        let (console, buf) = Console::buffer();
        let mut o = TurnObserver::new(console, ReplState::default(), &[]);
        o.on_tool_end(&call(), &ToolResult::success("ok"));
        o.on_text("Verified.");
        o.on_wrap_up(Some("The earlier wrap-up."));
        o.finish();
        let out = Console::buffer_text(&buf);
        assert!(out.contains("The earlier wrap-up.") && !out.contains("Verified."));
    }
}
