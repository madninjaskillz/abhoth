//! The turn loop (`AgentLoopRunner.RunAgentLoopAsync` with `ToolCallDispatcher`): streaming
//! requests, native and text tool calls, nudges, the doom-loop and retry-loop guards, the
//! failing-test gate, same-model retries and model failover, the verification / summary
//! wind-down and the iteration-limit handoff.
//!
//! Also the stream guards (`streaming.rs`: the thinking-runaway cancel and the per-step
//! reasoning cap stop a stream; partial output survives a stream that dies mid-response and
//! its complete text tool call runs), adaptive reasoning, the server error probe after an
//! empty reply, and the startup probes (`MaxTokensNegotiator`, the context-window detection).
//!
//! Also pair model programming (`pair_vote.rs`: the alternates' requests go out with each
//! request, the vote runs once the primary's stream ended) and the early read-only tool runs
//! (`early_runs.rs`: started while the response still streams, taken when the call runs).
//!
//! Not ported yet (see STATUS.md): the parameter auto-correction and the non-streaming
//! fallback of the loop's catch-all error handler.

use std::time::Duration;

use serde_json::Value;

use orca_abstractions::{ToolResult, ToolRiskLevel};

use super::log_lines::{self, dotnet_bool};
use super::long_task::LongTaskMonitor;
use super::loop_messages as msg;
use super::outcome_guard::{self, OutcomeVerdict};
use super::prompts::{self, MAX_SUMMARY_CONTINUATIONS, SUMMARY_CONTINUE_MESSAGE};
use super::run_evidence;
use super::session::{AgentError, AgentObserver, AgentSession, TurnEnd};
use super::tool_call_parser::{self, ParsedToolCall};
use crate::chat::ReasoningCap;
use crate::chat::adaptive_reasoning::AdaptiveReasoning;
use crate::client::{ChatError, ChatMessage, ChatResponse, Role, ToolCall};

/// What the model is told after the runaway guard cut a reply that was all reasoning.
pub const RUNAWAY_REDIRECT_MESSAGE: &str = "Your last response was cut off because it was entirely internal reasoning with no action. Do NOT deliberate further. Immediately output the tool call (or the final answer) for your next step.";

/// `ToolCallExecutor.DoomLoopThreshold`.
const DOOM_LOOP_THRESHOLD: usize = 3;

/// Per-turn state (`AgentLoopState`).
#[derive(Default)]
pub(super) struct LoopState {
    pub nudge_attempts: u32,
    pub tools_executed: bool,
    pub verification_requested: bool,
    pub verification_tools_used: bool,
    pub summary_requested: bool,
    pub summary_continuations: u32,
    pub doom_loop_strikes: u32,
    pub test_fail_retries: u32,
    pub same_model_retry_attempts: u32,
    pub total_retry_delay: Duration,
    /// Streams that broke mid-reply and were asked again since the last healthy one.
    pub stream_drop_retries: u32,
    pub budget_advisory_injected: bool,
    pub task_brief: Option<String>,
    pub iterations_since_reminder: i32,
    pub iteration_budget: i32,
    /// Why the budget was not extended (named in the handoff request).
    pub exhaust_reason: Option<String>,
    /// History length at the start of each iteration (progress windows).
    pub history_marks: Vec<usize>,
    pub stuck_strikes: i32,
    pub stuck_anchor: Option<usize>,
    pub stuck_fires_in_streak: i32,
    pub stuck_last_fire_count: Option<usize>,
    pub pre_verification_wrap_up: Option<String>,
    pub pre_verification_epoch: u64,
    /// Runaway-thinking cancels this turn.
    pub runaway_trips: i32,
    /// The cold (temperature 0.2) recovery attempt after the third runaway.
    pub runaway_recovery_active: bool,
    /// The runaway cap for this turn's next requests (halved per trip); None = configured.
    pub runaway_cap_override: Option<i32>,
    /// The iteration of each compaction this turn (one entry per compaction).
    pub compaction_iterations: Vec<i32>,
    /// [`AgentSession::compactions`] when last looked at (new ones are this turn's).
    pub compactions_seen: i64,
    /// The repeated-compaction notice was shown this turn.
    pub compaction_notice_shown: bool,
    /// The one budget extension granted because compactions ate the progress window.
    pub compaction_extension_used: bool,
    /// When the next wall-clock progress check is due (turn time); None = after
    /// `agent.wallClockCheckMinutes`.
    pub wall_clock_next_check: Option<Duration>,
    /// The wall-clock check ended the turn (the handoff names the time, not the iterations).
    pub wall_clock_stopped: bool,
}

impl LoopState {
    /// `ResetForModelSwitch`: the next model must not inherit the old one's strikes.
    fn reset_for_model_switch(&mut self) {
        self.nudge_attempts = 0;
        self.verification_requested = false;
        self.verification_tools_used = false;
        self.summary_requested = false;
        self.summary_continuations = 0;
        self.same_model_retry_attempts = 0;
    }
}

/// Streams broken mid-reply that are asked again at once (before the usual delayed retries).
const MAX_STREAM_DROP_RETRIES: u32 = 3;

/// More compactions than this in one turn get a notice saying why and what to change.
pub(super) const MANY_COMPACTIONS_PER_TURN: usize = 3;

/// Compactions inside the no-progress window that buy the turn one more extension (and are
/// named in the reason when the budget runs out anyway).
pub(super) const COMPACTIONS_EXCUSING_NO_PROGRESS: usize = 2;

/// Iterations a turn must have run before the wall-clock check judges it: a few slow steps
/// (a long build, a big download) are too little evidence to end a turn on.
pub(super) const WALL_CLOCK_MIN_ITERATIONS: i32 = 10;

/// What to do after a failed request.
enum Recovery {
    Continue,
    Break,
}

impl AgentSession {
    /// Run one user turn to the end.
    pub async fn run_turn(
        &mut self,
        user_message: &str,
        observer: &mut dyn AgentObserver,
    ) -> Result<TurnEnd, AgentError> {
        self.run_turn_with_message(ChatMessage::user(user_message), observer)
            .await
    }

    /// [`Self::run_turn`] with a prepared user message (a prompt with attachments:
    /// `attachments::message_builder::build`).
    pub async fn run_turn_with_message(
        &mut self,
        user_message: ChatMessage,
        observer: &mut dyn AgentObserver,
    ) -> Result<TurnEnd, AgentError> {
        self.turn_pair_stats = Default::default();
        let end = self.run_turn_loop(user_message, observer).await;
        // The `finally` of `RunAgentLoopAsync`: unused early runs stop, the pair tallies show.
        self.end_early_runs();
        self.finish_pair_stats(observer);
        end
    }

    async fn run_turn_loop(
        &mut self,
        user_message: ChatMessage,
        observer: &mut dyn AgentObserver,
    ) -> Result<TurnEnd, AgentError> {
        self.messages.push(user_message);
        self.begin_turn();
        // Agents this turn spawns run on the model it asks for (`/model` changes only the
        // session's settings): bring them to the session's client, settings and model.
        self.sync_agents();
        // A new request: no Lead mode chosen yet, and the Lead's bar starts at 0%.
        if let Some(o) = &self.orchestrator {
            o.reset_lead_progress();
        }
        self.overflow_recovery_used = false;
        let mut s = LoopState {
            iteration_budget: self.config.agent.main_loop_max_iterations.max(1),
            task_brief: self.snapshot_task_brief(),
            compactions_seen: self.compactions,
            ..Default::default()
        };
        // Per-step reasoning cap (agent.reasoning.maxStepTokens) and adaptive reasoning, fresh
        // every turn; None = off.
        let mut reasoning_cap = ReasoningCap::for_config(&self.config, true);
        let mut adaptive = AdaptiveReasoning::for_config(&self.config.agent.reasoning, true);
        // Set when the cap stops a request: the re-ask sends that request's thinking setting.
        let mut cap_reask_skips_thinking: Option<bool> = None;
        // A previous turn's failover must not pin the session on a backup model.
        self.model_index = 0;
        self.prepare_for_generation(observer).await;
        self.native_tools = self.resolve_native_tools();
        self.sync_system_prompt_tool_mode();

        let mut iteration: i32 = 0;
        let mut budget_exhausted = false;
        let turn_started = std::time::Instant::now();
        loop {
            // Soft limit reached: keep going only while the turn shows measurable progress.
            if iteration >= s.iteration_budget
                && !self.try_extend_budget(&mut s, iteration, observer)
            {
                budget_exhausted = true;
                break;
            }
            // The same check on the clock: slow iterations must not stretch a stuck turn
            // over hours before the iteration budget runs out.
            if !self.check_wall_clock(&mut s, iteration, turn_started.elapsed(), observer) {
                budget_exhausted = true;
                break;
            }
            s.history_marks.push(self.tool_call_history.len());
            tracing::debug!(
                target: log_lines::LOOP,
                "=== Agent loop iteration {}/{} ===",
                iteration + 1,
                s.iteration_budget
            );
            // The served window can change while a session (or a long turn) runs: a router
            // that now serves the model with a larger window must not leave this session
            // compacting at the old one's size. Cheap: at most one check a minute.
            if iteration > 0 {
                self.refresh_context_window(observer).await;
            }
            // Long tool-heavy turns overflow the window mid-loop.
            let compacted = self.maybe_compact().await;
            if compacted {
                observer.on_status(&self.live_status());
            }
            self.note_turn_compactions(&mut s, iteration, observer);
            self.inject_task_reminder(&mut s, iteration, compacted);
            self.inject_budget_advisory(&mut s, iteration);
            let closed = self.close_dangling_tool_calls();
            // News from background agents (BACKGROUND-AGENTS.md) at each step boundary.
            self.inject_agent_inbox(iteration);
            if closed > 0 {
                tracing::warn!(
                    target: log_lines::LOOP,
                    "Conversation ended on {closed} tool call(s) without results \u{2014} recorded them as not run before the request"
                );
            }

            let context_mark = self.context_mark();
            // A reasoning-cap re-ask is the same step asked again: it keeps the thinking
            // setting of the request it replaces and is not a new adaptive decision.
            let skip_thinking = match cap_reask_skips_thinking.take() {
                Some(skip) => skip,
                None => adaptive
                    .as_mut()
                    .is_some_and(|a| a.should_skip(&self.messages)),
            };
            tracing::debug!(
                target: log_lines::LOOP,
                "Conversation has {} messages, sending to LLM",
                self.messages.len()
            );
            let options = self.build_options_for(s.runaway_recovery_active, skip_thinking);
            tracing::debug!(
                target: log_lines::LOOP,
                "Native tool calling: {}, tool count: {}",
                dotnet_bool(self.native_tools),
                // The executor's tool list (C# logs it whichever way calls are made).
                self.tools_for_mode().len()
            );
            // Pair model programming: the alternates' requests run alongside the stream (left
            // running when the loop moves on without voting, as C# leaves its tasks).
            let pair_tasks = self.fire_parallel_requests(&options);
            // Read-only calls may start while the rest of the response is still streaming.
            self.begin_early_runs();
            // The cap watches this request only (not the wind-down requests made elsewhere).
            if let Some(cap) = reasoning_cap.as_mut() {
                cap.begin_request();
            }
            let runaway_cap = s
                .runaway_cap_override
                .unwrap_or(self.config.thinking.runaway_cap_chunks);
            tracing::debug!(target: log_lines::LOOP, "Starting streaming request to LLM...");
            let outcome = match self
                .process_stream(&options, observer, reasoning_cap.as_mut(), runaway_cap)
                .await
            {
                Ok(o) => o,
                Err(ChatError::IdleTimeout(d)) => {
                    observer.on_notice(&format!(
                        "Streaming timeout: no tokens received for {}s",
                        d.as_secs()
                    ));
                    // What it showed before it went quiet is asked again.
                    let (text, reasoning) = std::mem::take(&mut self.last_stream_shown);
                    observer.on_retract(text, reasoning);
                    match self.retry_or_failover(&mut s, None, observer).await {
                        Recovery::Continue => {
                            iteration += 1;
                            continue;
                        }
                        Recovery::Break => break,
                    }
                }
                Err(e) => {
                    // The server rejected the prompt as too long: compact and retry once.
                    if self.recover_from_overflow(&e).await {
                        iteration += 1;
                        continue;
                    }
                    return Err(e.into());
                }
            };

            if outcome.reasoning_capped
                && let Some(cap) = reasoning_cap.as_mut()
            {
                // Ask again, appending only (the prompt cache holds).
                tracing::info!(
                    target: log_lines::LOOP,
                    "Reasoning cap: lead step {} cut at {} reasoning tokens (limit {}, fire {}/{})",
                    iteration + 1,
                    cap.reasoning_tokens(),
                    cap.max_step_tokens(),
                    cap.fires_this_step(),
                    cap.retries()
                );
                observer.on_notice(&format!("Lead {}.", cap.describe()));
                self.total_output_tokens += i64::from(cap.reasoning_tokens());
                cap.reask(&mut self.messages);
                cap_reask_skips_thinking = Some(skip_thinking);
                iteration += 1;
                continue;
            }

            if outcome.thinking_runaway {
                // Escalate: shrink the cap each trip; after the third, one cold recovery
                // attempt, and a spiral during recovery ends the turn.
                s.runaway_trips += 1;
                let base = self.config.thinking.runaway_cap_chunks;
                s.runaway_cap_override = Some(base.min(500).max(base >> (s.runaway_trips & 31)));
                observer.on_notice(&format!(
                    "Thinking runaway cancelled after {} reasoning chunks with no action (strike {}).",
                    crate::chat::n0(outcome.thinking_token_count),
                    s.runaway_trips
                ));
                if s.runaway_trips >= 3 && s.runaway_recovery_active {
                    observer.on_notice("Model keeps disappearing into reasoning spirals \u{2014} ending this turn. A fresh prompt (or a smaller step) usually breaks the pattern.");
                    break;
                }
                if s.runaway_trips >= 3 {
                    s.runaway_recovery_active = true;
                    observer.on_notice(
                        "Third strike \u{2014} one recovery attempt at low temperature.",
                    );
                }
                self.messages
                    .push(ChatMessage::user(RUNAWAY_REDIRECT_MESSAGE));
                iteration += 1;
                continue;
            }

            if outcome.empty {
                tracing::warn!(target: log_lines::LOOP, "No tokens received from LLM \u{2014} empty response");
                let server_error = crate::client::max_tokens_negotiator::probe_for_server_error(
                    &self.probe_http,
                    &self.config,
                    &self.messages,
                    &options,
                )
                .await;
                if let Some(e) = &server_error {
                    observer.on_notice(&format!("LLM server error: {e}"));
                }
                let recovered = match server_error {
                    Some(e) => self.recover_from_overflow(&ChatError::Server(e)).await,
                    None => false,
                };
                if recovered {
                    iteration += 1;
                    continue;
                }
                observer.on_notice("LLM returned an empty response.");
                match self.retry_or_failover(&mut s, None, observer).await {
                    Recovery::Continue => {
                        iteration += 1;
                        continue;
                    }
                    Recovery::Break => break,
                }
            }

            let outcome_note = (
                outcome.budget_exceeded,
                outcome.thinking_token_count,
                self.config.thinking.budget_tokens,
            );
            let mut response = outcome.response;
            if let Some(err) = &outcome.stream_error {
                // Partial output survived a mid-stream death: run it if it holds a complete
                // tool call (the generation wasn't wasted); otherwise retry.
                let salvageable = !response.tool_calls.is_empty()
                    || !tool_call_parser::parse_tool_calls_from_text(&response.text).is_empty();
                if !salvageable && s.stream_drop_retries < MAX_STREAM_DROP_RETRIES {
                    // The connection dropped mid-reply (a server restart): take the partial
                    // reply back and ask again from the same conversation (it was never added),
                    // at once; the client waits for the server to answer again. No tool of
                    // this reply has run (calls only run once a reply is complete).
                    s.stream_drop_retries += 1;
                    tracing::warn!(
                        target: log_lines::LOOP,
                        "Stream broke mid-reply ({err}) \u{2014} asking again ({}/{MAX_STREAM_DROP_RETRIES})",
                        s.stream_drop_retries
                    );
                    let (text, reasoning) = std::mem::take(&mut self.last_stream_shown);
                    observer.on_retract(text, reasoning);
                    observer.on_phase(&crate::live::phase::TurnPhase::Retrying {
                        reason: "the connection dropped mid-reply".into(),
                    });
                    observer.on_reconnecting(
                        "Connection to the model server dropped mid-reply \u{2014} asking again\u{2026}",
                    );
                    iteration += 1;
                    continue;
                }
                if !salvageable {
                    observer.on_notice(&format!(
                        "Stream interrupted: {err} \u{2014} partial text had no complete tool call."
                    ));
                    let (text, reasoning) = std::mem::take(&mut self.last_stream_shown);
                    observer.on_retract(text, reasoning);
                    match self.retry_or_failover(&mut s, Some(err), observer).await {
                        Recovery::Continue => {
                            iteration += 1;
                            continue;
                        }
                        Recovery::Break => break,
                    }
                }
                observer.on_notice(
                    "Stream interrupted mid-response \u{2014} executing the completed tool call from partial output.",
                );
            } else {
                // A healthy stream proves the connection is good again.
                s.same_model_retry_attempts = 0;
                s.stream_drop_retries = 0;
            }

            // The server's real prompt size becomes the base for the next estimate.
            self.record_prompt_usage(context_mark, &outcome.usage);
            observer.on_status(&self.live_status());

            self.last_assistant_response = Some(prompts::strip_next_prompt_tag(&response.text));

            // Quality-based failover (refusals, too-short replies) when backups exist.
            if self.model_index + 1 < self.config.lm_studio.models.len() {
                let verdict = super::response_quality::check(&self.config, &response.text);
                if verdict.should_switch_to_backup {
                    observer.on_notice(&format!(
                        "{} \u{2014} retrying with next model...",
                        verdict.reason.as_deref().unwrap_or("Low-quality response")
                    ));
                    if self.switch_model(&mut s, observer).await {
                        iteration += 1;
                        continue;
                    }
                }
            }

            // Pair model voting: the winner's text and tool calls replace the primary's.
            if let Some(tasks) = pair_tasks {
                self.handle_pair_voting(tasks, &mut response, observer)
                    .await;
            }

            // Prefer the server's real output count over stream-chunk counting.
            self.total_output_tokens += outcome
                .usage
                .completion_tokens
                .unwrap_or(outcome.token_count);

            tracing::debug!(
                target: log_lines::LOOP,
                "Native function calls: {}",
                response.tool_calls.len()
            );
            // Text-mode parsing (and its log lines) only when no native call came back.
            let parsed_calls = if response.tool_calls.is_empty() && !response.text.is_empty() {
                self.log_and_parse_tool_calls(&response.text)
            } else {
                Vec::new()
            };
            if !response.tool_calls.is_empty() {
                // A native call without arguments for a tool that needs some: the server lost
                // the payload. Drop the response and fall back to text tool calling.
                if self.native_tools && self.has_missing_required_args(&response.tool_calls) {
                    tracing::warn!(
                        target: log_lines::LOOP,
                        "Native tool call(s) have empty args \u{2014} auto-downgrading to text-based calling."
                    );
                    self.native_tools = false;
                    self.remember_native_tools_support(false);
                    iteration += 1;
                    continue;
                }
                let assistant = response.to_message();
                if let Some(stop) = self.handle_doom_loop(
                    &mut s,
                    &response.tool_calls,
                    assistant.clone(),
                    true,
                    observer,
                ) {
                    if stop {
                        break;
                    }
                    iteration += 1;
                    continue;
                }
                self.messages.push(assistant);
                self.inject_thinking_budget_note(&outcome_note);
                tracing::info!(
                    target: log_lines::LOOP,
                    "Executing {} native tool call(s)",
                    response.tool_calls.len()
                );
                let history_before = self.tool_call_history.len();
                self.execute_native_calls(&response.tool_calls, observer)
                    .await;
                self.note_round_for_reasoning(
                    adaptive.as_mut(),
                    history_before,
                    response.tool_calls.len(),
                );
                s.tools_executed = true;
                if s.verification_requested {
                    s.verification_tools_used = true;
                }
                self.check_stuck_probing(&mut s, observer);
            } else if let parsed @ [_, ..] = parsed_calls.as_slice() {
                let calls: Vec<ToolCall> = parsed.iter().map(parsed_to_call).collect();
                let assistant = response.to_message();
                if let Some(stop) =
                    self.handle_doom_loop(&mut s, &calls, assistant.clone(), false, observer)
                {
                    if stop {
                        break;
                    }
                    iteration += 1;
                    continue;
                }
                tracing::info!(
                    target: log_lines::LOOP,
                    "Executing {} text-parsed tool call(s)",
                    calls.len()
                );
                self.messages.push(assistant);
                self.inject_thinking_budget_note(&outcome_note);
                self.execute_text_calls(&calls, observer).await;
                s.tools_executed = true;
                if s.verification_requested {
                    s.verification_tools_used = true;
                }
                self.check_stuck_probing(&mut s, observer);
            } else {
                self.messages.push(response.to_message());

                // Helpers started in the background and never collected: wait for them and
                // hand their reports back, so the turn (or a -p run) can't end under them.
                if let Some(collect) = self.collect_background.clone()
                    && let Some(background) = collect().await.filter(|b| !b.is_empty())
                {
                    observer.on_notice("Background helpers finished; handing their reports over.");
                    self.messages.push(ChatMessage::user(background));
                    iteration += 1;
                    continue;
                }

                // Refuse to wind down over a failing test run (at most twice per turn).
                if !s.summary_requested
                    && s.test_fail_retries < 2
                    && let Some(tail) = self.recent_test_failure()
                {
                    s.test_fail_retries += 1;
                    observer.on_notice(&format!(
                        "Tests are failing \u{2014} sending the model back to fix them (retry {}/2).",
                        s.test_fail_retries
                    ));
                    self.messages
                        .push(ChatMessage::user(msg::test_failure_message(&tail)));
                    iteration += 1;
                    continue;
                }

                if !self.handle_no_tool_call_response(&response, &mut s, observer) {
                    break;
                }
            }

            if self.check_retry_loop(observer) || self.check_repeated_outcome(observer) {
                break;
            }
            iteration += 1;
        }

        if budget_exhausted {
            self.handle_iteration_exhaustion(&s, observer).await;
            return Ok(TurnEnd::IterationLimit);
        }
        Ok(TurnEnd::Done)
    }

    /// `ToolCallExecutor.BeginTurn`: evidence scans and loop guards start fresh.
    fn begin_turn(&mut self) {
        self.turn_history_start = self.tool_call_history.len();
        self.final_prose = None;
        self.recent_tool_errors.clear();
        self.recent_call_history.clear();
        self.outcome_tracker.clear();
    }

    /// `SnapshotTaskBrief`: the latest user message, at most 500 characters.
    fn snapshot_task_brief(&self) -> Option<String> {
        let text = self
            .messages
            .iter()
            .rev()
            .find(|m| m.role == Role::User)?
            .content
            .as_deref()?
            .trim();
        if text.is_empty() {
            return None;
        }
        let units: Vec<u16> = text.encode_utf16().collect();
        Some(if units.len() > 500 {
            format!("{}\u{2026}", String::from_utf16_lossy(&units[..500]))
        } else {
            text.to_string()
        })
    }

    /// `PiToolset.IsPiProfile(config.ToolProfile)`: Pi's wording for the loop's messages.
    pub(super) fn is_pi_profile(&self) -> bool {
        orca_tools_pi::is_pi_profile(&self.config.tool_profile)
    }

    /// `ResolveNativeToolsForActiveModel`: native iff config wants it, there are tools, and
    /// this model hasn't already proven it can't do native calls (sticky).
    pub fn resolve_native_tools(&self) -> bool {
        if !self.config.lm_studio.native_tool_calling || self.registry.all().is_empty() {
            return false;
        }
        match self.active_model() {
            Some(m) => self.native_tools_support.get(&m).copied().unwrap_or(true),
            None => true,
        }
    }

    /// Remember (sticky) whether the active model can do native calls, and keep the system
    /// prompt's tool protocol in step with the mode now in use.
    pub(super) fn remember_native_tools_support(&mut self, supported: bool) {
        if let Some(m) = self.active_model() {
            self.prompt_builder
                .remember_native_tools_support(&m, supported);
            self.native_tools_support.insert(m, supported);
        }
        self.sync_system_prompt_tool_mode();
    }

    /// The task brief, recited on a cadence once the context is large (never during the
    /// verification / summary wind-down).
    fn inject_task_reminder(&mut self, s: &mut LoopState, iteration: i32, compacted: bool) {
        s.iterations_since_reminder += 1;
        let interval = self.config.agent.task_reminder_interval;
        let Some(brief) = s.task_brief.clone() else {
            return;
        };
        if interval <= 0 || !s.tools_executed || s.verification_requested || s.summary_requested {
            return;
        }
        // Right after compaction, or on the cadence once the context is large.
        if !compacted
            && (s.iterations_since_reminder < interval
                || self.estimate_context_tokens()
                    < self.config.agent.task_reminder_min_context_tokens)
        {
            return;
        }
        s.iterations_since_reminder = 0;
        tracing::debug!(
            target: log_lines::LOOP,
            "Injecting task reminder at iteration {}",
            iteration + 1
        );
        let files = if self.files_modified.is_empty() {
            "(none yet)".to_string()
        } else {
            self.files_modified
                .iter()
                .take(10)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        };
        let note = msg::task_reminder(&brief, &files, iteration + 1, s.iteration_budget);
        self.add_harness_note(&note);
    }

    /// "Wrap it up" near the end of the budget, deferred while the turn is still measurably
    /// progressing and the budget can still be extended.
    fn inject_budget_advisory(&mut self, s: &mut LoopState, iteration: i32) {
        if s.budget_advisory_injected
            || !s.tools_executed
            || iteration < (s.iteration_budget as f64 * 0.8) as i32
        {
            return;
        }
        let hard_cap = s
            .iteration_budget
            .max(self.config.agent.max_iterations_hard_cap);
        let extendable = s.iteration_budget < hard_cap;
        if extendable {
            let start = self.progress_window_start(s, iteration);
            if self
                .long_task_monitor()
                .assess_progress(&self.tool_call_history, start)
                .progress
            {
                return;
            }
        }
        s.budget_advisory_injected = true;
        let note = msg::budget_advisory(s.iteration_budget - iteration, extendable);
        self.add_harness_note(&note);
    }

    /// `AddHarnessNote`: after a tool round the note rides on the last tool result (keeps the
    /// server's prefix cache); otherwise it is a user message.
    pub fn add_harness_note(&mut self, note: &str) {
        if let Some(last) = self.messages.last_mut()
            && last.role == Role::Tool
        {
            let content = last.content.get_or_insert_with(String::new);
            content.push_str("\n\n");
            content.push_str(note);
            return;
        }
        self.messages.push(ChatMessage::user(note));
    }

    /// The Lead's agent inbox (background agents' questions, notes and reports, and notes about
    /// agents the user messaged) at a step boundary: before the user's message on the first
    /// step, as a message of its own after a step's tool results. Nothing when it is empty.
    pub fn inject_agent_inbox(&mut self, iteration: i32) {
        use crate::orchestration::background::{USER_MESSAGE_MARK, WAKE_PREFIX};
        let Some(block) = self
            .orchestrator
            .as_ref()
            .and_then(|o| o.take_lead_inbox_block())
        else {
            return;
        };
        if iteration == 0
            && let Some(last) = self.messages.last_mut()
            && last.role == Role::User
            && let Some(text) = last.content.as_deref()
        {
            let mark = if text.starts_with(WAKE_PREFIX) {
                String::new()
            } else {
                format!("{USER_MESSAGE_MARK}\n")
            };
            last.content = Some(format!("{block}\n\n{mark}{text}"));
            return;
        }
        self.messages.push(ChatMessage::user(block));
    }

    /// `CloseDanglingToolCalls`: the conversation must not end on an assistant message with
    /// tool calls (llama.cpp rejects the prefill). Returns how many calls were closed.
    pub fn close_dangling_tool_calls(&mut self) -> usize {
        let Some(last) = self.messages.last() else {
            return 0;
        };
        if last.role != Role::Assistant {
            return 0;
        }
        let ids: Vec<String> = last.tool_calls.iter().map(|c| c.id.clone()).collect();
        for id in &ids {
            self.messages.push(ChatMessage::tool_result(
                id.clone(),
                msg::DANGLING_CALL_RESULT,
            ));
        }
        ids.len()
    }

    /// `TryRetrySameModelAsync`, then `TrySwitchModelAsync`: two delayed retries (at most 60 s
    /// of waiting per turn), then the next model in `lmStudio.models`.
    async fn retry_or_failover(
        &mut self,
        s: &mut LoopState,
        err: Option<&ChatError>,
        observer: &mut dyn AgentObserver,
    ) -> Recovery {
        if s.same_model_retry_attempts < 2
            && s.total_retry_delay < Duration::from_secs(60)
            && err.is_none_or(is_retryable_error)
        {
            let delay = self.retry_base_delay * 2u32.pow(s.same_model_retry_attempts);
            let delay = delay.min(Duration::from_secs(30));
            s.same_model_retry_attempts += 1;
            s.total_retry_delay += delay;
            observer.on_notice(&format!(
                "Transient failure \u{2014} retrying same model in {:.0}s (attempt {}/2)...",
                delay.as_secs_f64(),
                s.same_model_retry_attempts
            ));
            observer.on_phase(&crate::live::phase::TurnPhase::Retrying {
                reason: match err {
                    Some(e) => format!(
                        "{} (attempt {}/2)",
                        crate::live::truncate(&e.to_string(), 80)
                            .lines()
                            .next()
                            .unwrap_or_default(),
                        s.same_model_retry_attempts
                    ),
                    None => format!(
                        "no tokens arrived (attempt {}/2)",
                        s.same_model_retry_attempts
                    ),
                },
            });
            tokio::time::sleep(delay).await;
            return Recovery::Continue;
        }
        if self.switch_model(s, observer).await {
            Recovery::Continue
        } else {
            Recovery::Break
        }
    }

    /// `TrySwitchModelAsync`: the next model in `lmStudio.models`, with per-turn state reset
    /// and a short breather.
    async fn switch_model(&mut self, s: &mut LoopState, observer: &mut dyn AgentObserver) -> bool {
        let models = &self.config.lm_studio.models;
        let next = self.model_index + 1;
        if next >= models.len() {
            return false;
        }
        self.model_index = next;
        observer.on_notice(&format!(
            "Model failed \u{2014} retrying with: {} (priority {}/{})",
            models[next],
            next + 1,
            models.len()
        ));
        s.reset_for_model_switch();
        self.recent_tool_errors.clear();
        self.recent_call_history.clear();
        self.outcome_tracker.clear();
        self.native_tools = self.resolve_native_tools();
        self.sync_system_prompt_tool_mode();
        tokio::time::sleep(self.failover_delay).await;
        true
    }

    /// `ToolCallExecutor.DetectDoomLoop`: the same call (tool + arguments) three times in a
    /// row for read-only tools, or three times within the last nine calls for the others,
    /// with no file change in between. Records every call.
    fn detect_doom_loop(&mut self, calls: &[ToolCall]) -> Option<String> {
        for call in calls {
            let args = normalized_args(&call.arguments);
            let epoch = self.mutation_epoch;
            self.recent_call_history
                .push((call.name.clone(), args.clone(), epoch));
            let read_only = self
                .registry
                .resolve(&call.name)
                .is_some_and(|t| t.risk_level() == ToolRiskLevel::ReadOnly);
            let same = |t: &(String, String, u64)| t.0 == call.name && t.1 == args && t.2 == epoch;
            let h = &self.recent_call_history;
            let doomed = if read_only {
                h.len() >= DOOM_LOOP_THRESHOLD
                    && h[h.len() - DOOM_LOOP_THRESHOLD..].iter().all(same)
            } else {
                let window = DOOM_LOOP_THRESHOLD * 3;
                let from = h.len().saturating_sub(window);
                h[from..].iter().filter(|t| same(t)).count() >= DOOM_LOOP_THRESHOLD
            };
            if doomed {
                tracing::warn!(
                    target: log_lines::EXECUTOR,
                    "Doom loop detected: {} called {DOOM_LOOP_THRESHOLD}+ times with identical arguments",
                    call.name
                );
                return Some(call.name.clone());
            }
        }
        None
    }

    /// `HandleDoomLoop` / `CheckDoomLoop`: on detection the calls are not run; the round is
    /// committed (calls, "not run" results, redirect). `Some(true)` ends the turn (second
    /// detection), `Some(false)` continues, `None` means no doom loop.
    fn handle_doom_loop(
        &mut self,
        s: &mut LoopState,
        calls: &[ToolCall],
        assistant: ChatMessage,
        native: bool,
        observer: &mut dyn AgentObserver,
    ) -> Option<bool> {
        let tool = self.detect_doom_loop(calls)?;
        tracing::warn!(
            target: log_lines::DISPATCHER,
            "Doom loop detected for tool '{tool}' \u{2014} skipping the calls and injecting a redirect"
        );
        observer.on_notice(&format!(
            "Doom loop detected: {tool} called repeatedly with identical args \u{2014} redirecting."
        ));
        let redirect = msg::doom_loop_redirect_message(&tool);
        self.messages.push(assistant);
        if native {
            for c in calls {
                self.messages.push(ChatMessage::tool_result(
                    c.id.clone(),
                    msg::DOOM_LOOP_SKIPPED_RESULT,
                ));
            }
            self.add_harness_note(&redirect);
        } else {
            let skipped: Vec<String> = calls
                .iter()
                .map(|c| {
                    format!(
                        "[Tool result for {}]\n{}",
                        c.name,
                        msg::DOOM_LOOP_SKIPPED_RESULT
                    )
                })
                .collect();
            self.messages.push(ChatMessage::user(format!(
                "{}\n\n{redirect}",
                skipped.join("\n\n")
            )));
        }
        s.doom_loop_strikes += 1;
        if s.doom_loop_strikes >= 2 {
            observer.on_notice("Doom loop persisted after redirect \u{2014} stopping this turn.");
            return Some(true);
        }
        Some(false)
    }

    /// Run native calls in order; each result becomes a tool message.
    async fn execute_native_calls(&mut self, calls: &[ToolCall], observer: &mut dyn AgentObserver) {
        let several = calls.len() > 1;
        for (i, call) in calls.iter().enumerate() {
            // C# starts the first call early while the response streams (and records its raw
            // arguments) only when it is one of the ReadOnlyCommand tools and it may run early
            // (agent.earlyReadOnlyTools on, `IsEarlyEligible`).
            self.record_raw_arguments = several
                && i == 0
                && early_start_tool(&call.name)
                && self.config.agent.early_read_only_tools
                && self.native_tools
                && (self.early_eligibility())(&call.name, &call.arguments);
            self.last_tool_images.clear();
            let mut result = self.run_one_call(call, true, observer).await;
            if self.config.agent.repeat_call_notes
                && let Some(note) =
                    crate::chat::repeat_call_note::note_for(&self.messages, call, &result)
            {
                result.push_str(&note);
            }
            // The client sends these as C# does (ToolImagesChatClient).
            let images = std::mem::take(&mut self.last_tool_images);
            if !images.is_empty() {
                tracing::debug!(
                    target: log_lines::EXECUTOR,
                    "Attached {} image(s) to the {} result",
                    images.len(),
                    call.name
                );
            }
            self.messages
                .push(ChatMessage::tool_result(call.id.clone(), result).with_images(images));
            tracing::debug!(
                target: log_lines::EXECUTOR,
                "Added tool result message to conversation (callId: {})",
                call.id
            );
        }
        self.record_raw_arguments = false;
    }

    /// Text-mode calls: all results go back as one user message.
    async fn execute_text_calls(&mut self, calls: &[ToolCall], observer: &mut dyn AgentObserver) {
        let mut parts = Vec::new();
        for call in calls {
            let result = self.run_one_call(call, false, observer).await;
            parts.push((call.name.clone(), result));
        }
        let injected = msg::text_tool_results_message(&parts);
        tracing::debug!(
            target: log_lines::EXECUTOR,
            "Injected tool results as user message ({} chars)",
            injected.encode_utf16().count()
        );
        self.messages.push(ChatMessage::user(injected));
    }

    /// Policies, then the tool pipeline and retry detection. Returns the model-visible result.
    async fn run_one_call(
        &mut self,
        call: &ToolCall,
        native: bool,
        observer: &mut dyn AgentObserver,
    ) -> String {
        let types = self
            .orchestrator
            .as_ref()
            .map(|o| o.type_registry().clone());
        let mut block = super::policies::check_blocked(
            &self.config,
            &self.registry,
            self.plan_mode,
            native,
            &call.name,
            &call.arguments,
            types.as_ref(),
        );
        // agent.leadMode "auto": the per-request choice (only with the lead_mode tool).
        if block.is_none()
            && let Some(orchestrator) = &self.orchestrator
        {
            let advertised = self
                .registry
                .resolve(super::policies::LEAD_MODE_TOOL_NAME)
                .is_some();
            match super::policies::check_auto_lead(
                &self.config,
                orchestrator.lead_request_mode().as_deref(),
                advertised,
                &call.name,
            ) {
                super::policies::AutoLeadVerdict::Run => {}
                super::policies::AutoLeadVerdict::ChooseHandsOn(reason) => {
                    tracing::info!(target: "orca_core::Program",
                        "Lead mode for this request: {} \u{2014} {reason}",
                        super::policies::LEAD_MODE_HANDS_ON
                    );
                    orchestrator.set_lead_request_mode(Some(super::policies::LEAD_MODE_HANDS_ON));
                }
                super::policies::AutoLeadVerdict::Blocked(b) => block = Some(b),
            }
        }
        if let Some(block) = block {
            tracing::info!(target: log_lines::EXECUTOR, "Blocked tool {}: {}", call.name, block.message);
            observer.on_notice(&block.message);
            return block.message;
        }
        let call = ToolCall {
            arguments: strip_reason(&call.arguments),
            ..call.clone()
        };
        tracing::debug!(
            target: log_lines::EXECUTOR,
            "Preparing tool: {} args: {}",
            call.name,
            log_lines::head_ellipsis(&call.arguments, log_lines::ARGS_MAX_CHARS)
        );
        observer.on_phase(&crate::live::phase::TurnPhase::RunningTool {
            name: call.name.clone(),
            summary: crate::live::phase::tool_summary(&call.arguments),
        });
        observer.on_tool_start(&call);
        let started = std::time::Instant::now();
        let epoch_before = self.mutation_epoch;
        let history_before = self.tool_call_history.len();
        let result = self.execute_tool_call(&call, observer).await;
        tracing::debug!(
            target: log_lines::EXECUTOR,
            "Tool {} returned {} chars in {:.1}s",
            call.name,
            result.content.encode_utf16().count(),
            started.elapsed().as_secs_f64()
        );
        observer.on_tool_end(&call, &result);
        self.last_tool_images =
            crate::client::tool_images::tool_result_images(&result, &self.config);
        let soft_error = self.soft_error(&call, &result);
        let changed_files = self.mutation_epoch != epoch_before
            || self
                .tool_call_history
                .get(history_before..)
                .is_some_and(|added| added.iter().any(|r| r.changed_workspace));
        self.record_outcome(&result, soft_error.is_some(), changed_files);
        self.apply_retry_detection(&call, &result, soft_error.is_some())
    }

    /// A shell call that exited 0 but whose output plainly says it failed
    /// ([`outcome_guard::soft_error`]): counted by the retry and repeated-outcome guards like
    /// an error. The model's tool result is left as it is.
    fn soft_error(&self, call: &ToolCall, result: &ToolResult) -> Option<String> {
        if result.is_error {
            return None;
        }
        let resolved = self
            .registry
            .resolve(&call.name)
            .map(|t| t.name().to_string());
        let name = resolved.as_deref().unwrap_or(&call.name);
        let tool = if outcome_guard::is_shell_tool(name) {
            name
        } else {
            &call.name
        };
        let command = outcome_guard::shell_command(&call.arguments);
        let line = outcome_guard::soft_error(tool, command.as_deref(), &result.content)?;
        tracing::debug!(
            target: log_lines::EXECUTOR,
            "Tool {} exited 0 but its output reads as a failure: {line}",
            call.name
        );
        Some(line)
    }

    /// Feed one call's outcome to the repeated-outcome guard: a failure (hard or soft) by its
    /// signature, a file change as progress.
    fn record_outcome(&mut self, result: &ToolResult, soft_error: bool, changed_files: bool) {
        let failure = (result.is_error || soft_error)
            .then(|| outcome_guard::error_signature(&result.content))
            .flatten();
        self.outcome_tracker.record(failure, changed_files);
    }

    /// The repeated-outcome guard: different calls that keep failing the same way with no
    /// file change between them. The first time a nudge rides on the last tool result (step
    /// back, explain, ask or change approach); if the same failure comes back twice more, the
    /// turn ends. Quiet while the identical-failure guard is already redirecting.
    fn check_repeated_outcome(&mut self, observer: &mut dyn AgentObserver) -> bool {
        if self.recent_tool_errors.values().any(|v| v.1 >= 3) {
            return false;
        }
        match self.outcome_tracker.check() {
            OutcomeVerdict::None => false,
            OutcomeVerdict::Nudge { signature, count } => {
                tracing::warn!(
                    target: log_lines::DISPATCHER,
                    "Repeated outcome: {count} calls failed with the same error ({signature}) \u{2014} injecting a redirect"
                );
                observer.on_notice(&format!(
                    "Same failure {count} times with different arguments \u{2014} steering the model to step back. ({})",
                    crate::live::truncate(&signature, 120)
                ));
                self.add_harness_note(&msg::repeated_outcome_nudge(count, &signature));
                false
            }
            OutcomeVerdict::Stop { signature, count } => {
                tracing::warn!(
                    target: log_lines::DISPATCHER,
                    "Force-breaking agent loop \u{2014} the same failure came back after the redirect ({count} times: {signature})"
                );
                observer.on_notice(&format!(
                    "Same failure {count} times, still after the redirect \u{2014} stopping this turn. ({})",
                    crate::live::truncate(&signature, 120)
                ));
                true
            }
        }
    }

    /// `ApplyRetryDetection`: count identical failures; the 2nd gets a warning, the 3rd and
    /// later are replaced by a STOP notice (verbatim-output tools keep their text).
    /// A soft error (exit 0, output says it failed) counts as a failure here.
    fn apply_retry_detection(
        &mut self,
        call: &ToolCall,
        result: &ToolResult,
        soft_error: bool,
    ) -> String {
        let key = format!("{}::{}", call.name, normalized_args(&call.arguments));
        if !result.is_error && !soft_error {
            self.recent_tool_errors.remove(&key);
            return result.content.clone();
        }
        let epoch = self.mutation_epoch;
        let entry = self
            .recent_tool_errors
            .entry(key)
            .and_modify(|prev| {
                if prev.0 == result.content && prev.2 == epoch {
                    prev.1 += 1;
                } else {
                    *prev = (result.content.clone(), 1, epoch);
                }
            })
            .or_insert_with(|| (result.content.clone(), 1, epoch));
        let count = entry.1;
        let verbatim = self.registry.resolve(&call.name).is_some_and(|t| {
            t.capabilities()
                .contains(orca_abstractions::ToolCapabilities::VERBATIM_OUTPUT)
        });
        if verbatim {
            return result.content.clone();
        }
        if count >= 3 {
            tracing::warn!(
                target: log_lines::EXECUTOR,
                "Tool {} has failed {count} times with same error \u{2014} forcing stop",
                call.name
            );
            return msg::retry_stop_message(count, &result.content);
        }
        if count >= 2 {
            tracing::warn!(
                target: log_lines::EXECUTOR,
                "Tool {} has failed {count} times with same error \u{2014} warning appended",
                call.name
            );
            return format!("{}{}", result.content, msg::RETRY_WARNING_SUFFIX);
        }
        result.content.clone()
    }

    /// `CheckRetryLoopDetection`: a redirect at 3 identical failures, the end of the turn at 4.
    fn check_retry_loop(&mut self, observer: &mut dyn AgentObserver) -> bool {
        let max = self
            .recent_tool_errors
            .values()
            .map(|v| v.1)
            .max()
            .unwrap_or(0);
        if max >= 4 {
            tracing::warn!(
                target: log_lines::DISPATCHER,
                "Force-breaking agent loop \u{2014} a tool has failed {max} times identically"
            );
            observer.on_notice(&format!(
                "Tool stuck in retry loop ({max} identical failures) \u{2014} stopping."
            ));
            return true;
        }
        if max >= 3 {
            tracing::warn!(
                target: log_lines::DISPATCHER,
                "Injecting user message to redirect model after {max} identical tool failures"
            );
            self.messages
                .push(ChatMessage::user(msg::RETRY_LOOP_REDIRECT_MESSAGE));
        }
        false
    }

    /// `TryGetRecentTestFailure`: the latest test/build-style run this turn failed (and no
    /// later one passed): a head+tail excerpt of its output.
    pub fn recent_test_failure(&self) -> Option<String> {
        for r in self.turn_history().iter().rev() {
            if !is_command_runner(&r.name) {
                continue;
            }
            match run_evidence::classify(r.result.as_deref(), r.is_error, r.arguments.as_deref()) {
                run_evidence::RunOutcome::Pass => return None,
                run_evidence::RunOutcome::Fail => {
                    return Some(run_evidence::excerpt(
                        r.result.as_deref().unwrap_or(""),
                        run_evidence::EXCERPT_HEAD_CHARS,
                        run_evidence::EXCERPT_TAIL_CHARS,
                    ));
                }
                _ => {}
            }
        }
        None
    }

    /// `ToolCallDispatcher.HandleNoToolCallResponse`: nudges, verification and the summary
    /// wind-down. True when a follow-up message was added and the loop goes on.
    fn handle_no_tool_call_response(
        &mut self,
        response: &ChatResponse,
        s: &mut LoopState,
        observer: &mut dyn AgentObserver,
    ) -> bool {
        let text = &response.text;
        let lower = text.to_lowercase();
        let has_open = lower.contains("<tool_call>");
        let has_close = lower.contains("</tool_call>");
        if !s.summary_requested && has_open && !has_close && s.nudge_attempts < 2 {
            s.nudge_attempts += 1;
            tracing::info!(
                target: log_lines::DISPATCHER,
                "Truncated tool call detected (attempt {}) \u{2014} asking model to continue",
                s.nudge_attempts
            );
            observer.on_notice("Tool call was truncated \u{2014} asking model to continue...");
            self.messages
                .push(ChatMessage::user(prompts::platform_lines(
                    super::prompt_constants::get_truncated_tool_call_message(self.is_pi_profile()),
                )));
            return true;
        }

        if !s.summary_requested
            && s.nudge_attempts < 1
            && !text.is_empty()
            && tool_call_parser::should_nudge_for_tool_calls(text)
            && !self.is_wrap_up_after_passing_run(s.tools_executed)
        {
            s.nudge_attempts += 1;
            tracing::info!(
                target: log_lines::DISPATCHER,
                "Nudging model (attempt {}) \u{2014} response has code blocks but no tool calls",
                s.nudge_attempts
            );
            observer.on_notice("Nudging model to use tool calls...");
            self.messages
                .push(ChatMessage::user(prompts::platform_lines(
                    super::prompt_constants::get_nudge_message(
                        self.native_tools,
                        self.is_pi_profile(),
                    ),
                )));
            return true;
        }

        // Delegated work and no passing check since the agents finished: ask the Lead once to
        // check the result itself before it answers.
        if s.tools_executed
            && !s.verification_requested
            && !self.is_verification_off()
            && self.delegated_without_check()
        {
            s.verification_requested = true;
            // One request: whatever the Lead does next, its reply ends the turn.
            s.verification_tools_used = true;
            let wrap_up = prompts::extract_final_prose(text);
            s.pre_verification_wrap_up =
                prompts::is_substantive_final_message(&wrap_up).then_some(wrap_up);
            s.pre_verification_epoch = self.mutation_epoch;
            tracing::info!(
                target: log_lines::DISPATCHER,
                "Delegated work with no check since the agents finished \u{2014} asking the Lead for the final check"
            );
            self.messages
                .push(ChatMessage::user(prompts::platform_lines(
                    super::prompt_constants::get_delegated_check_message(
                        self.config.tool_profile.eq_ignore_ascii_case("pi"),
                    ),
                )));
            return true;
        }

        if s.tools_executed && !s.verification_requested {
            s.verification_requested = true;
            if self.should_request_verification() {
                let wrap_up = prompts::extract_final_prose(text);
                s.pre_verification_wrap_up =
                    prompts::is_substantive_final_message(&wrap_up).then_some(wrap_up);
                s.pre_verification_epoch = self.mutation_epoch;
                tracing::debug!(
                    target: log_lines::DISPATCHER,
                    "Files modified without later passing run \u{2014} requesting verification before finishing"
                );
                self.messages
                    .push(ChatMessage::user(prompts::platform_lines(
                        super::prompt_constants::get_verification_message(self.is_pi_profile()),
                    )));
                return true;
            }
            s.verification_tools_used = true;
            tracing::debug!(
                target: log_lines::DISPATCHER,
                "Skipping forced verification (mode {}: no unverified modifications)",
                self.config.agent.verification_mode
            );
        }
        if s.tools_executed && s.verification_requested && !s.summary_requested {
            if !s.verification_tools_used {
                s.verification_tools_used = true;
                tracing::debug!(
                    target: log_lines::DISPATCHER,
                    "Verification response had no tool calls \u{2014} re-prompting for actual file reads"
                );
                self.messages
                    .push(ChatMessage::user(prompts::platform_lines(
                        super::prompt_constants::get_verification_retry_message(
                            self.is_pi_profile(),
                        ),
                    )));
                return true;
            }
            let mut prose = prompts::extract_final_prose(text);
            if !prompts::is_substantive_final_message(&prose)
                && self.mutation_epoch == s.pre_verification_epoch
                && let Some(wrap_up) = s.pre_verification_wrap_up.take()
            {
                prose = wrap_up;
            }
            s.pre_verification_wrap_up = None;
            if prompts::is_substantive_final_message(&prose) {
                tracing::debug!(
                    target: log_lines::DISPATCHER,
                    "Final message already contains a wrap-up ({} chars) \u{2014} no summary request",
                    prose.encode_utf16().count()
                );
                observer.on_wrap_up(Some(&prose));
                self.final_prose = Some(prose);
                return false;
            }
            observer.on_wrap_up(None);
            s.summary_requested = true;
            tracing::debug!(
                target: log_lines::DISPATCHER,
                "Verification complete \u{2014} requesting final summary"
            );
            self.messages
                .push(ChatMessage::user(prompts::summary_request_message()));
            return true;
        }
        if s.summary_requested
            && response.finish_reason.as_deref() == Some("length")
            && s.summary_continuations < MAX_SUMMARY_CONTINUATIONS
        {
            s.summary_continuations += 1;
            tracing::info!(
                target: log_lines::DISPATCHER,
                "Summary truncated (attempt {}/{MAX_SUMMARY_CONTINUATIONS}) \u{2014} requesting continuation",
                s.summary_continuations
            );
            self.messages
                .push(ChatMessage::user(SUMMARY_CONTINUE_MESSAGE));
            return true;
        }
        tracing::debug!(
            target: log_lines::DISPATCHER,
            "No tool calls \u{2014} ending agent loop (nudge attempts: {})",
            s.nudge_attempts
        );
        false
    }

    /// `ToolCallDispatcher.IsWrapUpAfterPassingRun`: tests already ran green after the last
    /// edit this turn, so a no-tool reply is the wrap-up and is not nudged.
    fn is_wrap_up_after_passing_run(&self, tools_executed: bool) -> bool {
        if !tools_executed || !self.has_recent_test_pass_evidence() {
            return false;
        }
        tracing::debug!(
            target: log_lines::DISPATCHER,
            "Skipping code-block nudge \u{2014} this turn already has a passing run after the last edit"
        );
        true
    }

    /// `ToolCallDispatcher.LogAndParseToolCalls`: the text tool calls of a reply without
    /// native ones, with C#'s log lines (think tags, the parsed calls or a preview of the text).
    fn log_and_parse_tool_calls(&self, text: &str) -> Vec<ParsedToolCall> {
        let lower = text.to_lowercase();
        if lower.contains("<think>") {
            let closed = lower.contains("</think>");
            tracing::debug!(
                target: log_lines::DISPATCHER,
                "Model used <think> tags (closed: {})",
                dotnet_bool(closed)
            );
            if closed {
                let after = prompts::extract_final_prose(text);
                tracing::debug!(
                    target: log_lines::DISPATCHER,
                    "Content after </think> ({} chars): {}",
                    after.encode_utf16().count(),
                    log_lines::head(&after, log_lines::PREVIEW_MAX_CHARS)
                );
            } else {
                tracing::warn!(
                    target: log_lines::DISPATCHER,
                    "Model opened <think> but never closed it \u{2014} entire response is reasoning"
                );
            }
        }
        let parsed = tool_call_parser::parse_tool_calls_from_text(text);
        tracing::debug!(
            target: log_lines::DISPATCHER,
            "Parsed function calls from text: {}",
            parsed.len()
        );
        if parsed.is_empty() {
            let len = text.chars().count();
            tracing::debug!(
                target: log_lines::DISPATCHER,
                "No tool calls found. Full text ({} chars), first 500: {}",
                text.encode_utf16().count(),
                log_lines::head(text, log_lines::PREVIEW_MAX_CHARS)
            );
            if len > log_lines::TAIL_MAX_CHARS {
                tracing::debug!(
                    target: log_lines::DISPATCHER,
                    "Last {} chars: {}",
                    log_lines::TAIL_MAX_CHARS,
                    log_lines::tail(text, log_lines::TAIL_MAX_CHARS)
                );
            }
        }
        for p in &parsed {
            tracing::info!(
                target: log_lines::DISPATCHER,
                "Text-parsed tool call: {} args: {}",
                p.name,
                parsed_to_call(p).arguments
            );
        }
        parsed
    }

    /// `HandleIterationExhaustionAsync`: ask for a structured handoff (with the tools still
    /// advertised so the prompt cache holds), or leave the recorded facts if that fails.
    async fn handle_iteration_exhaustion(
        &mut self,
        s: &LoopState,
        observer: &mut dyn AgentObserver,
    ) {
        let limit = if s.wall_clock_stopped {
            format!(
                "Time check ({} min)",
                self.config.agent.wall_clock_check_minutes
            )
        } else {
            format!("Iteration limit ({})", s.iteration_budget)
        };
        observer.on_notice(&format!(
            "{limit} reached{}. Requesting a progress summary.",
            s.exhaust_reason
                .as_deref()
                .map(|r| format!(" \u{2014} {r}"))
                .unwrap_or_default()
        ));
        let facts = self
            .long_task_monitor()
            .build_handoff_facts(&self.tool_call_history, self.files_modified.iter());
        let reason = s
            .exhaust_reason
            .clone()
            .unwrap_or_else(|| format!("{} iterations", s.iteration_budget));
        self.messages
            .push(ChatMessage::user(msg::iteration_handoff_message(
                &reason, &facts,
            )));
        let options = self.build_options();
        let text = match self
            .client
            .complete(&self.actor, &self.messages, &options)
            .await
        {
            Ok(r) => prompts::extract_final_prose(r.text.trim()),
            Err(e) => {
                tracing::warn!(target: log_lines::LOOP, "Iteration-exhaustion summary request failed: {e}");
                String::new()
            }
        };
        let text = if text.is_empty() {
            format!("## Handoff (automatic \u{2014} the model returned no summary)\n{facts}")
        } else {
            text
        };
        self.messages.push(ChatMessage::assistant(text.clone()));
        self.last_assistant_response = Some(text);
    }

    /// `CheckStuckProbing`: the model keeps probing (no file change) while the latest test run
    /// keeps failing the same way. Steer once per `agent.stuckProbeThreshold` calls, at most
    /// twice per streak; it only steers (the budget ends the turn).
    fn check_stuck_probing(&mut self, s: &mut LoopState, observer: &mut dyn AgentObserver) {
        let threshold = self.config.agent.stuck_probe_threshold;
        if threshold <= 0 || s.summary_requested {
            return;
        }
        let Some(streak) = self
            .long_task_monitor()
            .current_stuck_streak(&self.tool_call_history)
        else {
            return;
        };
        if s.stuck_anchor != Some(streak.anchor_index) {
            s.stuck_anchor = Some(streak.anchor_index);
            s.stuck_fires_in_streak = 0;
            s.stuck_last_fire_count = None;
        }
        if s.stuck_fires_in_streak >= 2 {
            return;
        }
        let count = self.tool_call_history.len();
        let since = match s.stuck_last_fire_count {
            Some(last) => count.saturating_sub(last),
            None => streak.calls,
        };
        if (since as i64) < threshold as i64 {
            return;
        }
        s.stuck_strikes += 1;
        s.stuck_fires_in_streak += 1;
        s.stuck_last_fire_count = Some(count);
        let failure = streak.failure.describe();
        tracing::warn!(
            target: log_lines::LOOP,
            "Stuck probing: {} calls since the last file change, {} still {failure} (strike {})",
            streak.calls,
            streak.failure.key,
            s.stuck_strikes
        );
        observer.on_notice(&format!(
            "Probing in circles ({} calls, no file change, same failing tests) \u{2014} steering toward a decisive fix (strike {}).",
            streak.calls, s.stuck_strikes
        ));
        let note = super::prompt_constants::get_stuck_probe_message(
            s.stuck_strikes.min(2),
            streak.calls as i32,
            &streak.failure.key,
            &failure,
            &streak.recent_probes,
            self.is_pi_profile(),
        );
        self.add_harness_note(&note);
    }

    /// `ToolCallDispatcher.InjectBudgetAdvisory`: the reply's thinking passed
    /// `thinking.budgetTokens`.
    fn inject_thinking_budget_note(&mut self, note: &(bool, i64, i32)) {
        let (exceeded, used, budget) = *note;
        if exceeded {
            self.messages.push(ChatMessage::user(format!(
                "Note: Your thinking exceeded the budget of {budget} tokens ({used} used). Keep reasoning concise for simple tasks."
            )));
        }
    }

    /// `NoteRoundForReasoning`: record the round just run for adaptive reasoning. A round the
    /// history does not fully cover (a call refused before it ran) counts as not obvious.
    fn note_round_for_reasoning(
        &self,
        adaptive: Option<&mut AdaptiveReasoning>,
        history_before: usize,
        call_count: usize,
    ) {
        let Some(adaptive) = adaptive else {
            return;
        };
        let history = &self.tool_call_history;
        let calls: Vec<(String, bool)> = if history.len() - history_before == call_count {
            history[history_before..]
                .iter()
                .map(|r| (r.name.clone(), r.is_error))
                .collect()
        } else {
            Vec::new()
        };
        adaptive.note_round(&calls, &self.messages);
    }

    /// `PrepareForGenerationAsync`: once per session, negotiate `max_tokens` (when not
    /// configured); every turn, check the context window ([`Self::refresh_context_window`]).
    /// Skipped in demo mode, for Anthropic, and when [`AgentSession::startup_probes`] is off.
    async fn prepare_for_generation(&mut self, observer: &mut dyn AgentObserver) {
        if !self.startup_probes || self.config.demo_mode || self.config.lm_studio.is_anthropic() {
            return;
        }
        // Router mode (D149): the router said the model's limits; a negotiation would send real
        // chat requests, which must never be what wakes a cold model.
        if !self.max_tokens_negotiated && !self.config.lm_studio.is_router() {
            self.max_tokens_negotiated = true;
            if let Some(n) =
                crate::client::max_tokens_negotiator::negotiate(&self.config, &self.probe_http)
                    .await
            {
                self.config.lm_studio.max_tokens = Some(n);
                observer.on_notice(&format!("Negotiated max output tokens: {n}"));
            }
        }
        self.max_tokens_negotiated = true;
        self.refresh_context_window(observer).await;
    }

    /// The context window the server serves now, adopted when it differs (up or down), with a
    /// notice only when it changes. Before each turn and between a turn's requests, at most
    /// once a minute: a session made while the router served the model with a 64k window
    /// kept compacting at 32k for the rest of its life after the router moved it to 128k.
    ///
    /// - Router mode: the router's metadata for the model (`/v1/abhoth/models`, cached 30 s
    ///   process-wide). The router owns the window there, as it does when a session starts.
    /// - Otherwise, only with `context.autoDetectContextWindow` on (an explicit
    ///   `contextWindowSize` with it off is never touched): LM Studio / Ollama's reported window
    ///   (unless `slots.lead.contextWindow` sets it), lowered to what Strata / vLLM-style
    ///   servers say they serve; neither saying anything leaves the configured window.
    pub(super) async fn refresh_context_window(&mut self, observer: &mut dyn AgentObserver) {
        if !self.startup_probes || self.config.demo_mode || self.config.lm_studio.is_anthropic() {
            return;
        }
        if self
            .context_window_checked
            .is_some_and(|at| at.elapsed() < self.context_window_recheck)
        {
            return;
        }
        let first = self.context_window_checked.is_none();
        self.context_window_checked = Some(std::time::Instant::now());
        let current = self.config.context.context_window_size;
        let configured = *self.configured_context_window.get_or_insert(current);
        let router = self.config.lm_studio.is_router();
        let (target, served_lowered) = if router {
            (self.router_context_window().await, false)
        } else if self.config.context.auto_detect_context_window {
            self.detected_context_window(configured).await
        } else {
            (None, false)
        };
        let Some(target) = target.filter(|t| *t > 0 && *t != current) else {
            return;
        };
        self.config.context.context_window_size = target;
        self.config.context.effective_keep_first_tokens =
            self.config.context.compute_effective_keep_first_tokens();
        // Sub-agents compact by the session's settings too.
        self.sync_agents();
        tracing::info!(
            target: log_lines::LOOP,
            "Context window {current} -> {target} tokens (as served now)"
        );
        let text = if first && served_lowered {
            // The startup probe's wording.
            format!(
                "Server context window is {} tokens (configured {}) \u{2014} using the server's.",
                crate::chat::n0(i64::from(target)),
                crate::chat::n0(i64::from(current))
            )
        } else if first && !router {
            format!(
                "Detected context window: {} tokens",
                crate::chat::n0(i64::from(target))
            )
        } else {
            format!(
                "Context window is now {} tokens (was {}): compaction follows the window the model is served with.",
                crate::chat::n0(i64::from(target)),
                crate::chat::n0(i64::from(current))
            )
        };
        observer.on_notice(&text);
        observer.on_status(&self.live_status());
    }

    /// Router mode: the router's window for the model requests go to (`None`: not said, or the
    /// router can't be asked now).
    async fn router_context_window(&self) -> Option<i32> {
        let lm = &self.config.lm_studio;
        let model = self.active_model()?;
        let models = match crate::router_mode::models_cached(
            &lm.base_url,
            &lm.resolve_api_key(),
            &self.probe_http,
        )
        .await
        {
            Ok(m) => m,
            Err(e) => {
                tracing::debug!(target: log_lines::LOOP, "Router metadata for the context window: {e}");
                return None;
            }
        };
        let meta = models.find(&model).or_else(|| {
            models
                .models
                .iter()
                .find(|m| m.aliases.iter().any(|a| a.eq_ignore_ascii_case(&model)))
        })?;
        meta.context_window
            .and_then(|n| i32::try_from(n).ok())
            .filter(|n| *n > 0)
    }

    /// Auto-detection (not router mode): LM Studio / Ollama's window, else the `slots.lead`
    /// window, else `configured`; then lowered to the smallest window a Strata / vLLM-style
    /// server serves. Also whether that lowering decided it.
    async fn detected_context_window(&self, configured: i32) -> (Option<i32>, bool) {
        let lead_window = self
            .config
            .slots
            .as_ref()
            .and_then(|s| s.compute_lead_context_window());
        let detected = if lead_window.is_none() {
            crate::client::context_window_detector::detect(
                &self.config.lm_studio.base_url,
                self.config.lm_studio.primary_model(),
                &self.probe_http,
            )
            .await
            .filter(|d| *d > 0)
        } else {
            None
        };
        let base = detected.or(lead_window).unwrap_or(configured);
        let served = crate::client::server_identity::smallest_context_window(
            &self.config,
            &self.server_identity,
        )
        .await;
        match served {
            Some(w) if w < base => (Some(w), true),
            _ => (Some(base), false),
        }
    }

    /// Count this turn's compactions (the loop's and overflow recovery's); past
    /// [`MANY_COMPACTIONS_PER_TURN`], say once why the turn keeps compacting.
    fn note_turn_compactions(
        &mut self,
        s: &mut LoopState,
        iteration: i32,
        observer: &mut dyn AgentObserver,
    ) {
        let new = (self.compactions - s.compactions_seen).max(0);
        s.compactions_seen = self.compactions;
        for _ in 0..new {
            s.compaction_iterations.push(iteration);
        }
        let n = s.compaction_iterations.len();
        if n <= MANY_COMPACTIONS_PER_TURN || s.compaction_notice_shown {
            return;
        }
        s.compaction_notice_shown = true;
        let settings = crate::chat::CompactionSettings::from_config(&self.config.context);
        let text = format!(
            "Compacted {n} times this turn \u{2014} the context window is {} tokens and compaction starts at ~{} (context.compactAtRatio {}). Each compaction costs a summary request, and the model re-reads files afterwards. Consider a model served with a larger window, a higher context.compactAtRatio, or splitting the task into smaller steps.",
            crate::chat::n0(i64::from(self.config.context.context_window_size)),
            crate::chat::n0(i64::from(
                settings
                    .planned_trigger_tokens
                    .min(settings.trigger_tokens())
            )),
            self.config.context.compact_at_ratio
        );
        tracing::warn!(target: log_lines::LOOP, "{text}");
        observer.on_notice(&text);
    }

    /// A long-task monitor over this turn's tool history.
    pub(super) fn long_task_monitor(&self) -> LongTaskMonitor<'_> {
        let mutating: std::collections::HashSet<String> = self
            .registry
            .all()
            .iter()
            .filter(|t| {
                t.capabilities()
                    .contains(orca_abstractions::ToolCapabilities::MODIFIES_FILES)
            })
            .map(|t| t.name().to_string())
            .collect();
        LongTaskMonitor::new(
            self.turn_history_start,
            move |r: &super::session::ToolCallRecord| !r.is_error && mutating.contains(&r.name),
            Some(self.ctx.cwd.as_path()),
        )
    }

    /// `ProgressWindowStart`: history index where the window ending at `iteration` begins.
    fn progress_window_start(&self, s: &LoopState, iteration: i32) -> usize {
        let first =
            (iteration.max(0) as usize).saturating_sub(LongTaskMonitor::EXTENSION_ITERATIONS);
        s.history_marks
            .get(first)
            .copied()
            .unwrap_or(self.tool_call_history.len())
    }

    /// The wall-clock budget (`agent.wallClockCheckMinutes`): once the turn has run that long
    /// (and at least [`WALL_CLOCK_MIN_ITERATIONS`] iterations), the progress check
    /// [`Self::try_extend_budget`] makes. Progress (or the one compaction excuse) schedules
    /// the next check as many minutes later; none ends the turn with a handoff. False = stop.
    /// `elapsed` is the turn's running time (passed in, so tests need no clock).
    pub(super) fn check_wall_clock(
        &mut self,
        s: &mut LoopState,
        iteration: i32,
        elapsed: Duration,
        observer: &mut dyn AgentObserver,
    ) -> bool {
        let minutes = self.config.agent.wall_clock_check_minutes;
        if minutes <= 0 || iteration < WALL_CLOCK_MIN_ITERATIONS {
            return true;
        }
        let step = Duration::from_secs(minutes as u64 * 60);
        if elapsed < s.wall_clock_next_check.unwrap_or(step) {
            return true;
        }
        let ran = elapsed.as_secs() / 60;
        let start = self.progress_window_start(s, iteration);
        let verdict = self
            .long_task_monitor()
            .assess_progress(&self.tool_call_history, start);
        if verdict.progress {
            s.wall_clock_next_check = Some(elapsed + step);
            tracing::info!(
                target: log_lines::LOOP,
                "Time check after {ran} min: still progressing ({}) \u{2014} next check in {minutes} min",
                verdict.reason
            );
            return true;
        }
        let window_first = iteration - LongTaskMonitor::EXTENSION_ITERATIONS as i32;
        let compactions_in_window = s
            .compaction_iterations
            .iter()
            .filter(|i| **i >= window_first)
            .count();
        if compactions_in_window >= COMPACTIONS_EXCUSING_NO_PROGRESS && !s.compaction_extension_used
        {
            s.compaction_extension_used = true;
            s.wall_clock_next_check = Some(elapsed + step);
            observer.on_notice(&format!(
                "Turn has run {ran} min with no measurable progress, but the context was compacted {compactions_in_window} times in that window \u{2014} checking again in {minutes} min."
            ));
            return true;
        }
        let window = iteration.min(LongTaskMonitor::EXTENSION_ITERATIONS as i32);
        tracing::info!(
            target: log_lines::LOOP,
            "Time check after {ran} min without progress: {}",
            verdict.reason
        );
        s.wall_clock_stopped = true;
        s.exhaust_reason = Some(format!(
            "{ran} minutes with no measurable progress in the last {window} iterations ({})",
            verdict.reason
        ));
        false
    }

    /// `TryExtendBudget`: more iterations (up to `agent.maxIterationsHardCap`) while the last
    /// window shows measurable progress.
    fn try_extend_budget(
        &mut self,
        s: &mut LoopState,
        iteration: i32,
        observer: &mut dyn AgentObserver,
    ) -> bool {
        let hard_cap = s
            .iteration_budget
            .max(self.config.agent.max_iterations_hard_cap);
        if s.iteration_budget >= hard_cap {
            s.exhaust_reason = (hard_cap > self.config.agent.main_loop_max_iterations.max(1))
                .then(|| format!("hard cap agent.maxIterationsHardCap = {hard_cap}"));
            return false;
        }
        let start = self.progress_window_start(s, iteration);
        let verdict = self
            .long_task_monitor()
            .assess_progress(&self.tool_call_history, start);
        if !verdict.progress {
            let window_first = iteration - LongTaskMonitor::EXTENSION_ITERATIONS as i32;
            let compactions_in_window = s
                .compaction_iterations
                .iter()
                .filter(|i| **i >= window_first)
                .count();
            // Compaction wipes the model's working memory, and the iterations after it go to
            // reading the same files again: the harness's cost, not a stuck model. One
            // extension per turn when that happened repeatedly in the window; a model that
            // still shows nothing after it stops as before (and the hard cap still applies).
            if compactions_in_window >= COMPACTIONS_EXCUSING_NO_PROGRESS
                && !s.compaction_extension_used
            {
                s.compaction_extension_used = true;
                let previous = s.iteration_budget;
                s.iteration_budget =
                    hard_cap.min(previous + LongTaskMonitor::EXTENSION_ITERATIONS as i32);
                s.budget_advisory_injected = false;
                tracing::info!(
                    target: log_lines::LOOP,
                    "Extending iteration budget {previous} \u{2192} {} once: {compactions_in_window} compactions in the progress window ({})",
                    s.iteration_budget,
                    verdict.reason
                );
                observer.on_notice(&format!(
                    "Iteration budget {previous} reached with no measurable progress, but the context was compacted {compactions_in_window} times in that window (the model re-reads files after each one) \u{2014} extended once to {}.",
                    s.iteration_budget
                ));
                return true;
            }
            tracing::info!(
                target: log_lines::LOOP,
                "Iteration budget {} reached without progress: {}",
                s.iteration_budget,
                verdict.reason
            );
            let compaction_note = if compactions_in_window >= COMPACTIONS_EXCUSING_NO_PROGRESS {
                format!(
                    "; the context was compacted {compactions_in_window} times in that window ({} this turn, window {} tokens), so the model likely spent its iterations re-reading files after each compaction",
                    s.compaction_iterations.len(),
                    crate::chat::n0(i64::from(self.config.context.context_window_size))
                )
            } else {
                String::new()
            };
            s.exhaust_reason = Some(format!(
                "no measurable progress in the last {} iterations ({}){compaction_note}",
                LongTaskMonitor::EXTENSION_ITERATIONS,
                verdict.reason
            ));
            return false;
        }
        let previous = s.iteration_budget;
        s.iteration_budget = hard_cap.min(previous + LongTaskMonitor::EXTENSION_ITERATIONS as i32);
        s.budget_advisory_injected = false;
        tracing::info!(
            target: log_lines::LOOP,
            "Extending iteration budget {previous} \u{2192} {} (hard cap {hard_cap}): {}",
            s.iteration_budget,
            verdict.reason
        );
        observer.on_notice(&format!(
            "Iteration budget {previous} reached, still progressing ({}) \u{2014} extended to {} (cap {hard_cap}).",
            verdict.reason, s.iteration_budget
        ));
        if !s.summary_requested {
            self.messages.push(ChatMessage::user(format!(
                "[Budget] You are making progress ({}), so the iteration budget was extended from {previous} to {}. Continue with the original request. Further extensions are granted only while your changes measurably move the tests forward.",
                verdict.reason, s.iteration_budget
            )));
        }
        true
    }
}

/// `ErrorRecoveryHandler.IsRetryableError`: rate limits, overload and timeouts are worth a
/// delayed retry of the same model; anything else is not.
pub fn is_retryable_error(err: &ChatError) -> bool {
    let msg = err.to_string().to_lowercase();
    if msg.contains("rate limit") || msg.contains("429") || msg.contains("too many requests") {
        return true;
    }
    if msg.contains("503") || msg.contains("overloaded") || msg.contains("service unavailable") {
        return true;
    }
    if msg.contains("timeout") || msg.contains("timed out") {
        return true;
    }
    matches!(err.status(), Some(429 | 503 | 504))
}

fn parsed_to_call(p: &ParsedToolCall) -> ToolCall {
    ToolCall {
        id: p.id.clone(),
        name: p.name.clone(),
        arguments: Value::Object(p.arguments.clone()).to_string(),
    }
}

impl AgentSession {
    fn is_verification_off(&self) -> bool {
        matches!(
            self.config
                .agent
                .verification_mode
                .trim()
                .to_lowercase()
                .as_str(),
            "off" | "never" | "false"
        )
    }

    /// `DelegatedWithoutCheck`: this turn's last successful delegation of code work has no
    /// passing command run after it.
    pub(super) fn delegated_without_check(&self) -> bool {
        delegated_without_check(self.turn_history())
    }
}

/// `DelegatedWithoutCheck` over a turn's records: the last successful delegation of code work
/// has no passing command run after it.
pub fn delegated_without_check(history: &[super::session::ToolCallRecord]) -> bool {
    let Some(last) = history.iter().rposition(|r| {
        matches!(r.name.as_str(), "subagent" | "spawn_agent" | "spawn_agents")
            && !r.is_error
            && delegates_code_work(r.arguments.as_deref())
    }) else {
        return false;
    };
    !history[last + 1..].iter().any(|r| {
        is_command_runner(&r.name)
            && run_evidence::classify(r.result.as_deref(), r.is_error, r.arguments.as_deref())
                == run_evidence::RunOutcome::Pass
    })
}

/// Agent types that only read: delegating to them changes no code.
const READ_ONLY_AGENT_TYPES: &[&str] =
    &["scout", "planner", "reviewer", "explore", "plan", "review"];

/// `DelegatesCodeWork`: whether a delegation call's arguments send work to an agent that can
/// change code: any named agent (agent / agent_type, in single, tasks, chain or agents form)
/// that is not read-only, a task with no agent, or a follow-up ("to"). Unparsable = yes.
pub fn delegates_code_work(args_json: Option<&str>) -> bool {
    let Some(text) = args_json.filter(|a| !a.trim().is_empty()) else {
        return true;
    };
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(text) else {
        return true;
    };
    if root
        .get("to")
        .and_then(Value::as_str)
        .is_some_and(|t| !t.trim().is_empty())
    {
        return true;
    }
    let root = Value::Object(root);
    let mut items = vec![&root];
    for key in ["tasks", "chain", "agents"] {
        if let Some(Value::Array(arr)) = root.get(key) {
            items.extend(arr.iter().filter(|e| e.is_object()));
        }
    }
    let mut saw_task = false;
    for item in items {
        if !item.get("task").is_some_and(Value::is_string) {
            continue;
        }
        saw_task = true;
        let agent = item
            .get("agent")
            .and_then(Value::as_str)
            .or_else(|| item.get("agent_type").and_then(Value::as_str))
            .map(str::trim);
        match agent {
            Some(a)
                if !a.is_empty()
                    && READ_ONLY_AGENT_TYPES
                        .iter()
                        .any(|r| r.eq_ignore_ascii_case(a)) => {}
            _ => return true,
        }
    }
    !saw_task
}

fn is_command_runner(name: &str) -> bool {
    matches!(
        name,
        "bash" | "shell" | "run_command" | "execute_command" | "get_process_output" | "run_tests"
    )
}

/// `ReadOnlyCommand.Tools`: the only tools `EarlyToolStarter` may start before a response ends.
fn early_start_tool(name: &str) -> bool {
    [
        "read",
        "read_file",
        "grep",
        "find",
        "ls",
        "glob",
        "list_directory",
        "bash",
    ]
    .iter()
    .any(|t| t.eq_ignore_ascii_case(name))
}

/// Arguments in one canonical form for loop detection (compact JSON, or the raw text).
fn normalized_args(raw: &str) -> String {
    match serde_json::from_str::<Value>(raw) {
        Ok(v) => v.to_string(),
        Err(_) => raw.to_string(),
    }
}

/// `StripReason`: drop a `_reason` argument before the tool sees it.
pub(super) fn strip_reason(raw: &str) -> String {
    if !raw.contains("_reason") {
        return raw.to_string();
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(mut o)) if o.contains_key("_reason") => {
            o.shift_remove("_reason");
            Value::Object(o).to_string()
        }
        _ => raw.to_string(),
    }
}

#[cfg(test)]
mod compaction_turn_tests {
    use std::sync::Arc;

    use super::*;
    use crate::client::{ClientSettings, OpenAiClient, ServedModels};

    #[derive(Default)]
    struct Notices(Vec<String>);
    impl AgentObserver for Notices {
        fn on_notice(&mut self, message: &str) {
            self.0.push(message.to_string());
        }
    }

    fn session() -> AgentSession {
        let mut config = crate::config::OrcaConfig::default();
        config.context.context_window_size = 65_536;
        let client = OpenAiClient::new(
            ClientSettings::new("http://127.0.0.1:9/v1", "k", None),
            Arc::new(ServedModels::default()),
        );
        AgentSession::new(
            config,
            client,
            super::super::registry::ToolRegistry::new(),
            orca_abstractions::ToolContext::new(std::env::temp_dir()),
        )
    }

    /// `iterations` iterations that ran no tool call.
    fn idle_state(iterations: i32) -> LoopState {
        LoopState {
            iteration_budget: iterations,
            history_marks: vec![0; iterations as usize],
            ..Default::default()
        }
    }

    #[test]
    fn more_than_three_compactions_in_a_turn_are_explained_once() {
        let mut s = session();
        let mut st = idle_state(1);
        let mut notices = Notices::default();
        for i in 0..6 {
            s.compactions += 1;
            st.history_marks.push(0);
            s.note_turn_compactions(&mut st, i * 4, &mut notices);
        }
        assert_eq!(st.compaction_iterations, [0, 4, 8, 12, 16, 20]);
        assert_eq!(notices.0.len(), 1, "{:?}", notices.0);
        assert!(
            notices.0[0].starts_with(
                "Compacted 4 times this turn \u{2014} the context window is 65,536 tokens and compaction starts at ~32,768"
            ),
            "{}",
            notices.0[0]
        );
    }

    #[test]
    fn compactions_before_the_turn_are_not_this_turns() {
        let mut s = session();
        s.compactions = 7;
        let mut st = LoopState {
            compactions_seen: s.compactions,
            ..Default::default()
        };
        s.note_turn_compactions(&mut st, 0, &mut Notices::default());
        assert!(st.compaction_iterations.is_empty());
        s.compactions += 2; // overflow recovery and the loop's own
        s.note_turn_compactions(&mut st, 3, &mut Notices::default());
        assert_eq!(st.compaction_iterations, [3, 3]);
    }

    #[test]
    fn no_progress_without_compactions_ends_the_turn_as_before() {
        let mut s = session();
        let mut st = idle_state(50);
        assert!(!s.try_extend_budget(&mut st, 50, &mut Notices::default()));
        assert_eq!(
            st.exhaust_reason.as_deref(),
            Some(
                "no measurable progress in the last 25 iterations (no file changes and no test improvement)"
            )
        );
    }

    #[test]
    fn compactions_in_the_progress_window_buy_one_extension_then_are_named() {
        let mut s = session();
        let mut st = idle_state(50);
        // One compaction before the window (iteration 20) and two inside it.
        st.compaction_iterations = vec![20, 30, 41];
        let mut notices = Notices::default();
        assert!(s.try_extend_budget(&mut st, 50, &mut notices));
        assert_eq!(st.iteration_budget, 75);
        assert!(notices.0[0].contains("compacted 2 times in that window"));

        // Still nothing after the extension: the turn ends, and the reason says why.
        st.history_marks.extend(vec![0; 25]);
        st.compaction_iterations.extend([55, 62, 70]);
        assert!(!s.try_extend_budget(&mut st, 75, &mut notices));
        assert_eq!(st.iteration_budget, 75);
        let reason = st.exhaust_reason.clone().unwrap();
        assert!(
            reason.starts_with(
                "no measurable progress in the last 25 iterations (no file changes and no test improvement); the context was compacted 3 times in that window (6 this turn, window 65,536 tokens)"
            ),
            "{reason}"
        );
    }

    #[test]
    fn one_compaction_in_the_window_is_no_excuse() {
        let mut s = session();
        let mut st = idle_state(50);
        st.compaction_iterations = vec![40];
        assert!(!s.try_extend_budget(&mut st, 50, &mut Notices::default()));
        assert!(!st.exhaust_reason.unwrap().contains("compacted"));
    }

    // ── wall-clock budget ──

    const MIN: Duration = Duration::from_secs(60);

    fn bash_record(
        command: &str,
        result: &str,
        changed_workspace: bool,
    ) -> super::super::session::ToolCallRecord {
        super::super::session::ToolCallRecord {
            name: "bash".into(),
            arguments: Some(serde_json::json!({ "command": command }).to_string()),
            result: Some(result.into()),
            changed_workspace,
            ..Default::default()
        }
    }

    #[test]
    fn wall_clock_ends_a_turn_with_no_progress_after_the_configured_minutes() {
        let mut s = session();
        assert_eq!(s.config.agent.wall_clock_check_minutes, 20);
        let mut st = idle_state(50);
        let mut notices = Notices::default();
        // Before the time: nothing happens, however idle.
        assert!(s.check_wall_clock(&mut st, 12, 19 * MIN, &mut notices));
        assert!(st.exhaust_reason.is_none());
        // Past it with nothing to show: the turn ends with a handoff reason.
        assert!(!s.check_wall_clock(&mut st, 12, 21 * MIN, &mut notices));
        assert!(st.wall_clock_stopped);
        assert_eq!(
            st.exhaust_reason.as_deref(),
            Some(
                "21 minutes with no measurable progress in the last 12 iterations (no file changes and no test improvement)"
            )
        );
    }

    #[test]
    fn wall_clock_leaves_a_productive_turn_alone_and_checks_again_later() {
        let mut s = session();
        s.tool_call_history
            .push(bash_record("sed -i 's/a/b/' x.c", "", true));
        let mut st = idle_state(50);
        let mut notices = Notices::default();
        assert!(s.check_wall_clock(&mut st, 15, 25 * MIN, &mut notices));
        assert_eq!(st.wall_clock_next_check, Some(45 * MIN));
        assert!(!st.wall_clock_stopped);
        // Not checked again before then.
        assert!(s.check_wall_clock(&mut st, 30, 44 * MIN, &mut notices));
        // Then: the window has moved past the edit (iterations 15..40 ran no tool calls).
        st.history_marks = vec![0; 15];
        st.history_marks.extend(vec![1; 35]);
        assert!(!s.check_wall_clock(&mut st, 40, 46 * MIN, &mut notices));
    }

    #[test]
    fn wall_clock_waits_for_enough_iterations_and_can_be_turned_off() {
        let mut s = session();
        let mut st = idle_state(50);
        let mut notices = Notices::default();
        // Three slow steps in an hour are too little to judge.
        assert!(s.check_wall_clock(
            &mut st,
            WALL_CLOCK_MIN_ITERATIONS - 1,
            60 * MIN,
            &mut notices
        ));
        assert!(!s.check_wall_clock(&mut st, WALL_CLOCK_MIN_ITERATIONS, 60 * MIN, &mut notices));

        s.config.agent.wall_clock_check_minutes = 0;
        let mut st = idle_state(50);
        assert!(s.check_wall_clock(&mut st, 45, 600 * MIN, &mut notices));
        assert!(st.exhaust_reason.is_none());
    }

    #[test]
    fn wall_clock_grants_the_compaction_excuse_once() {
        let mut s = session();
        let mut st = idle_state(50);
        st.compaction_iterations = vec![14, 18];
        let mut notices = Notices::default();
        assert!(s.check_wall_clock(&mut st, 20, 21 * MIN, &mut notices));
        assert!(
            notices.0[0].contains("compacted 2 times"),
            "{:?}",
            notices.0
        );
        assert_eq!(st.wall_clock_next_check, Some(41 * MIN));
        assert!(!s.check_wall_clock(&mut st, 30, 42 * MIN, &mut notices));
    }

    // ── soft errors and repeated outcomes in the loop ──

    fn call(command: &str) -> ToolCall {
        ToolCall {
            id: "c".into(),
            name: "bash".into(),
            arguments: serde_json::json!({ "command": command }).to_string(),
        }
    }

    #[test]
    fn a_soft_error_counts_for_the_retry_guard_but_the_result_is_unchanged() {
        let mut s = session();
        let c = call("curl -s http://console/api/upload | head -5");
        let r = ToolResult::success("{\"error\":\"No compatible PC64 runtime\"}");
        let soft = s.soft_error(&c, &r);
        assert!(soft.is_some());
        let first = s.apply_retry_detection(&c, &r, soft.is_some());
        assert_eq!(first, r.content);
        let second = s.apply_retry_detection(&c, &r, true);
        assert!(second.ends_with(msg::RETRY_WARNING_SUFFIX));
        // A plain success clears it, as before.
        let ok = ToolResult::success("uploaded");
        assert!(s.soft_error(&c, &ok).is_none());
        assert_eq!(s.apply_retry_detection(&c, &ok, false), "uploaded");
        assert!(s.recent_tool_errors.is_empty());
    }

    #[test]
    fn varied_calls_failing_the_same_way_are_nudged_then_stopped() {
        let mut s = session();
        s.messages
            .push(ChatMessage::tool_result("c".to_string(), "x"));
        let mut notices = Notices::default();
        let mut nudged = false;
        for i in 0..6 {
            let c = call(&format!(
                "curl -si http://console/api/upload?probe={i} | head -5"
            ));
            let r = ToolResult::success(format!(
                "HTTP/1.1 400 Bad Request\n{{\"error\":\"No compatible PC64 runtime for probe{i}.tar.zst\"}}"
            ));
            let soft = s.soft_error(&c, &r).is_some();
            s.record_outcome(&r, soft, false);
            s.apply_retry_detection(&c, &r, soft);
            let stop = s.check_repeated_outcome(&mut notices);
            if i == 3 {
                nudged = true;
                let last = s.messages.last().unwrap().content.clone().unwrap();
                assert!(
                    last.contains("[Loop guard] The last 4 attempts failed with the same error"),
                    "{last}"
                );
            }
            assert_eq!(stop, i == 5, "call {i}: {:?}", notices.0);
        }
        assert!(nudged);
        assert!(notices.0.last().unwrap().contains("stopping this turn"));
    }

    #[test]
    fn file_changes_between_the_same_failures_keep_the_guard_quiet() {
        let mut s = session();
        let mut notices = Notices::default();
        let fail = ToolResult::error("error: build failed: undefined symbol foo");
        for _ in 0..8 {
            s.record_outcome(&fail, false, false);
            // The model fixed something in between: real progress.
            s.record_outcome(&ToolResult::success("edited"), false, true);
            assert!(!s.check_repeated_outcome(&mut notices));
        }
        assert!(notices.0.is_empty(), "{:?}", notices.0);
    }
}
