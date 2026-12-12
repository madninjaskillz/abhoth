//! One streamed model response (`StreamingResponseProcessor.ProcessStreamAsync`): thinking
//! accounting (the API reasoning channel and `<think>` tags in the text), the thinking budget,
//! the runaway-thinking guard and the per-step reasoning cap (both stop the stream), the
//! native-tools retry of an empty stream, and partial output kept when the stream dies after
//! text arrived.

use super::log_lines::STREAM;
use super::session::{AgentObserver, AgentSession};
use super::think_tag_filter::ThinkTagFilter;
use crate::chat::ReasoningCap;
use crate::client::{ChatError, ChatOptions, ChatResponse, StreamControl, StreamEvent, Usage};
use crate::live::phase::TurnPhase;

/// `StreamingResult`.
#[derive(Debug, Default)]
pub(super) struct StreamOutcome {
    /// What streamed (on a stream error: the partial output, without tool calls).
    pub response: ChatResponse,
    /// Text content items (the chunk-count fallback for output tokens).
    pub token_count: i64,
    /// Reasoning chunks: API reasoning pieces plus text chunks inside think tags.
    pub thinking_token_count: i64,
    /// `thinking.budgetTokens` was passed while thinking.
    pub budget_exceeded: bool,
    /// No content at all.
    pub empty: bool,
    /// The empty first stream was retried without tools: switch to text tool calling.
    pub native_tools_downgraded: bool,
    /// The runaway guard stopped a reply that was all reasoning.
    pub thinking_runaway: bool,
    /// The per-step reasoning cap stopped the request.
    pub reasoning_capped: bool,
    /// The stream died after text arrived; the partial output is in `response`.
    pub stream_error: Option<ChatError>,
    /// The usage to account (none after a native-tools retry, as in C#).
    pub usage: Usage,
}

/// Per-stream counters shared by the event callback.
#[derive(Default)]
struct Counters {
    token_count: i64,
    text_parts: usize,
    thinking: i64,
    budget_exceeded: bool,
    runaway: bool,
    capped: bool,
    /// The current update's reasoning and answer text (for the reasoning cap).
    update_reasoning: String,
    update_text: String,
    /// "First token received from LLM" was logged.
    first_token_seen: bool,
    /// UTF-16 units of answer and reasoning text shown so far.
    shown_text: usize,
    shown_reasoning: usize,
}

impl Counters {
    fn note_first_token(&mut self) {
        if !self.first_token_seen {
            self.first_token_seen = true;
            tracing::debug!(target: STREAM, "First token received from LLM");
        }
    }
}

impl AgentSession {
    /// Stream one response with `options`. `cap` is the turn's reasoning cap (its
    /// `begin_request` already called); `runaway_cap` the runaway guard's chunk limit (0 = off).
    pub(super) async fn process_stream(
        &mut self,
        options: &ChatOptions,
        observer: &mut dyn AgentObserver,
        mut cap: Option<&mut ReasoningCap>,
        runaway_cap: i32,
    ) -> Result<StreamOutcome, ChatError> {
        let budget = i64::from(self.config.thinking.budget_tokens);
        let runaway_cap = i64::from(runaway_cap);
        let mut think = ThinkTagFilter::new();
        let mut c = Counters::default();
        // The prompt's size for "Reading the prompt (48k tokens)": the last prompt the server
        // reported plus an estimate of what was added since (or a calibrated estimate).
        let prompt_tokens = u64::try_from(self.estimate_context_tokens())
            .ok()
            .filter(|n| *n > 0);
        // The request goes out now; the client reports when the server takes it.
        observer.on_phase(&TurnPhase::Sending {
            model: options
                .model
                .clone()
                .or_else(|| self.active_model())
                .filter(|m| !m.is_empty()),
        });
        let result = {
            let mut on_event = |e: StreamEvent| -> StreamControl {
                match e {
                    StreamEvent::Text(t) => {
                        c.note_first_token();
                        c.token_count += 1;
                        c.text_parts += 1;
                        let (think_text, _) = think.process(&t);
                        if !think_text.is_empty() {
                            c.thinking += 1;
                            if budget > 0 && c.thinking > budget && !think.in_response_phase() {
                                c.budget_exceeded = true;
                            }
                            // (A native tool call only surfaces at the end of the stream, so
                            // "no function call yet" always holds while it runs.)
                            if runaway_cap > 0
                                && c.thinking >= runaway_cap
                                && !think.in_response_phase()
                            {
                                c.runaway = true;
                            }
                        }
                        c.update_text.push_str(&t);
                        if !t.is_empty() {
                            c.shown_text += t.encode_utf16().count();
                            observer.on_text(&t);
                        }
                    }
                    StreamEvent::Reasoning(r) => {
                        c.note_first_token();
                        c.thinking += 1;
                        if budget > 0 && c.thinking > budget {
                            c.budget_exceeded = true;
                        }
                        think.append_external_thinking(&r);
                        c.shown_reasoning += r.encode_utf16().count();
                        observer.on_reasoning(&r);
                        if runaway_cap > 0 && c.thinking >= runaway_cap && c.text_parts == 0 {
                            c.runaway = true;
                        }
                        c.update_reasoning.push_str(&r);
                    }
                    StreamEvent::ToolCallStarted { name, .. } => {
                        c.note_first_token();
                        observer.on_phase(&TurnPhase::CallingTool { name });
                    }
                    StreamEvent::Usage(_) => {}
                    StreamEvent::Reconnecting { status, .. } => {
                        // The notice below carries the long form; the phase's clock says how long.
                        observer.on_phase(&TurnPhase::Retrying {
                            reason: "the model server is not answering".into(),
                        });
                        observer.on_reconnecting(&status);
                    }
                    StreamEvent::Phase(TurnPhase::ReadingPrompt {
                        model,
                        prompt_tokens: None,
                    }) => observer.on_phase(&TurnPhase::ReadingPrompt {
                        model,
                        prompt_tokens,
                    }),
                    StreamEvent::Phase(p) => observer.on_phase(&p),
                    StreamEvent::UpdateEnd { tool_call_delta } => {
                        let reasoning = std::mem::take(&mut c.update_reasoning);
                        let text = std::mem::take(&mut c.update_text);
                        if let Some(cap) = cap.as_deref_mut()
                            && cap.observe_update(
                                (!reasoning.is_empty()).then_some(reasoning.as_str()),
                                Some(text.as_str()),
                                tool_call_delta,
                            )
                        {
                            c.capped = true;
                            return StreamControl::Stop;
                        }
                        if c.runaway {
                            return StreamControl::Stop;
                        }
                    }
                }
                StreamControl::Continue
            };
            // Read-only calls may start while the rest of the response is still streaming.
            let mut on_tool_delta = self
                .early_runs
                .as_mut()
                .map(|early| move |d: &crate::client::ToolCallDelta| early.observe(d));
            self.client
                .stream_observed(
                    &self.actor,
                    &self.messages,
                    options,
                    &mut on_event,
                    on_tool_delta
                        .as_mut()
                        .map(|f| f as &mut (dyn FnMut(&crate::client::ToolCallDelta) + Send)),
                )
                .await
        };

        self.last_stream_shown = (c.shown_text, c.shown_reasoning);
        let mut stream_error = None;
        let response = match result {
            Ok(r) => r,
            // The stream died mid-response (the client already sent the request again while
            // nothing had arrived): keep what came and let the loop decide whether it holds a
            // complete tool call, or ask again.
            Err(ChatError::Interrupted { message, partial }) => {
                tracing::warn!(
                    target: STREAM,
                    "Stream died mid-response after {} text parts \u{2014} preserving partial output",
                    partial.text_parts
                );
                stream_error = Some(ChatError::Interrupted {
                    message,
                    partial: Box::default(),
                });
                *partial
            }
            Err(e) => {
                if let ChatError::IdleTimeout(d) = &e {
                    tracing::warn!(
                        target: STREAM,
                        "Streaming idle timeout after {}s \u{2014} no tokens received",
                        d.as_secs()
                    );
                }
                self.last_chunk_count = c.token_count;
                return Err(e);
            }
        };

        for call in &response.tool_calls {
            tracing::debug!(
                target: STREAM,
                "Native FunctionCallContent received: {} (id: {})",
                call.name,
                call.id
            );
        }
        let mut out = StreamOutcome {
            token_count: c.token_count,
            thinking_token_count: c.thinking,
            budget_exceeded: c.budget_exceeded,
            usage: response.usage,
            ..Default::default()
        };
        if c.capped {
            out.reasoning_capped = true;
            out.response = response;
            return Ok(out);
        }
        if c.runaway {
            tracing::warn!(
                target: STREAM,
                "Thinking runaway: {} reasoning chunks with no text or tool call \u{2014} generation cancelled",
                c.thinking
            );
            out.thinking_runaway = true;
            out.response = response;
            return Ok(out);
        }

        // Native tools retry: the stream had updates but no content (the server could not
        // stream a call). Same request without tools; the session switches to text calling
        // after it (the retry still carries the system prompt it was built with).
        if stream_error.is_none()
            && response.content_items == 0
            && response.updates > 0
            && self.native_tools
        {
            tracing::debug!(
                target: STREAM,
                "Stream had {} updates but 0 contents with native tools \u{2014} retrying without native tools",
                response.updates
            );
            let mut retry_options = options.clone();
            retry_options.tools.clear();
            let mut retry_tokens = 0i64;
            let retry = {
                let mut on_event = |e: StreamEvent| {
                    // The C# retry loop only looks at text.
                    if let StreamEvent::Text(t) = e {
                        retry_tokens += 1;
                        if !t.is_empty() {
                            observer.on_text(&t);
                        }
                    }
                };
                self.client
                    .stream(&self.actor, &self.messages, &retry_options, &mut on_event)
                    .await
            };
            self.native_tools = false;
            self.remember_native_tools_support(false);
            let retry = retry?;
            tracing::debug!(
                target: STREAM,
                "Retry stream complete: {} updates, {} contents",
                retry.updates,
                retry.content_items
            );
            out.native_tools_downgraded = true;
            out.token_count += retry_tokens;
            out.empty = retry.content_items == 0;
            // C# keeps the first stream's (empty) usage: the retry's is not counted.
            out.usage = Usage::default();
            out.response = retry;
            self.last_chunk_count = out.token_count;
            return Ok(out);
        }

        out.empty = stream_error.is_none() && response.content_items == 0;
        if !out.empty {
            log_stream_complete(&response.text, out.token_count, response.content_items);
        }
        out.stream_error = stream_error;
        out.response = response;
        self.last_chunk_count = out.token_count;
        Ok(out)
    }
}

/// "Streaming complete" (the bench reads its token count) and the captured `<next-prompt>`
/// suggestion, as `ProcessStreamAsync` logs them at the end of a stream with content.
fn log_stream_complete(raw: &str, token_count: i64, content_items: usize) {
    let text = super::prompts::strip_next_prompt_tag(raw);
    tracing::debug!(
        target: STREAM,
        "Streaming complete: {token_count} tokens, {} chars, {content_items} content items",
        text.encode_utf16().count()
    );
    let lower = raw.to_ascii_lowercase();
    if let Some(start) = lower.find("<next-prompt>") {
        let from = start + "<next-prompt>".len();
        if let Some(len) = lower[from..].find("</next-prompt>") {
            tracing::debug!(
                target: STREAM,
                "Captured next-prompt suggestion: {}",
                raw[from..from + len].trim()
            );
        }
    }
}
