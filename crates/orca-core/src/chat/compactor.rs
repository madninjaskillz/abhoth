//! The model summary (`IConversationCompactor` and the CLI's `ConversationCompactor`):
//! Pi-style compaction (Pi 0.87.1 core/compaction). Everything before a cut point that keeps
//! ~keepRecentTokens of the newest messages verbatim is summarized with Pi's system prompt and
//! checkpoint template (the UPDATE prompt when a checkpoint exists), and deterministic
//! `<read-files>`/`<modified-files>` lists are appended. The cut never separates a tool call
//! from its result; a cut inside a turn adds a turn-prefix summary. One implementation serves
//! auto-compaction, `/compact` and overflow recovery.

use std::sync::LazyLock;

use async_trait::async_trait;
use regex::Regex;

use super::compaction::{
    self, CompactionFileOps, CompactionPreparation, CompactionSettings, TOOL_RESULT_MAX_CHARS,
    TextToolCallParser, effective_keep_first_tokens,
};
use super::compaction_prompts::{
    self as prompts, NO_PRIOR_HISTORY, SPLIT_TURN_SEPARATOR, SUMMARIZATION_SYSTEM_PROMPT,
};
use super::conversation::Conversation;
use super::{cpt_or_default, len16};
use crate::client::{ChatMessage, ChatOptions, OpenAiClient};
use crate::config::{ContextConfig, OrcaConfig};

/// What a compaction told the user (the console lines of the C# compactor), in order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompactionReport {
    pub notices: Vec<String>,
    /// The model summary failed (the history was only pruned, if at all). Callers back off
    /// ([`CompactionBackoff`]) instead of asking again on the next request.
    pub failed: bool,
}

impl CompactionReport {
    fn notice(&mut self, text: impl Into<String>) {
        let text = text.into();
        tracing::info!("{text}");
        self.notices.push(text);
    }

    /// Whether any notice contains `needle`.
    pub fn mentions(&self, needle: &str) -> bool {
        self.notices.iter().any(|n| n.contains(needle))
    }
}

/// After a failed model summary, the next few compaction checks skip the model (doubling: 2,
/// 4, 8, then 16 checks) instead of paying for the same failing request on every turn. While
/// it waits, a conversation past the hard limit is still pruned without the model.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompactionBackoff {
    failures: u32,
    skip_left: u32,
}

impl CompactionBackoff {
    /// Most checks skipped after one failure.
    pub const MAX_SKIP: u32 = 16;

    /// Whether this check should leave the model out (and count it).
    pub fn skip_model(&mut self) -> bool {
        if self.skip_left == 0 {
            return false;
        }
        self.skip_left -= 1;
        true
    }

    /// The outcome of a compaction that asked the model.
    pub fn record(&mut self, report: &CompactionReport) {
        if report.failed {
            self.failures = self.failures.saturating_add(1);
            self.skip_left = 2u32
                .saturating_pow(self.failures.min(4))
                .min(Self::MAX_SKIP);
            tracing::warn!(
                "Compaction failed {} time(s) in a row: the next {} check(s) skip the model summary",
                self.failures,
                self.skip_left
            );
        } else {
            *self = Self::default();
        }
    }

    /// Failed summaries in a row.
    pub fn failures(&self) -> u32 {
        self.failures
    }
}

/// Compacts a conversation by summarizing older messages.
#[async_trait]
pub trait ConversationCompactor: Send + Sync {
    /// `context`: the context settings of the conversation's model; None = the app's.
    async fn compact_conversation(
        &self,
        conversation: &mut Conversation,
        extra_instructions: Option<&str>,
        context: Option<&ContextConfig>,
    ) -> CompactionReport;
}

/// The LLM summariser, over the session's [`OpenAiClient`].
pub struct LlmCompactor<'a> {
    client: &'a OpenAiClient,
    config: &'a OrcaConfig,
    actor: &'a str,
    text_tool_call_parser: Option<TextToolCallParser<'a>>,
}

/// Summaries smaller than this get lifted to it where the window has room.
const SMALL_WINDOW_FLOOR_TOKENS: i32 = 4096;

/// A summary still cut off at the token cap after the shorter re-ask is used when it has at
/// least this much text (marked as cut short, and the compaction counts as failed so the
/// backoff spaces the next one out): the start of a checkpoint (goal, progress, decisions) is
/// worth more than pruning and asking again on the next request.
pub const MIN_PARTIAL_SUMMARY_CHARS: usize = 600;

/// Appended to a summary that hit the token cap.
pub const PARTIAL_SUMMARY_NOTE: &str =
    "\n\n(This summary was cut short at its length limit; details after this point are lost.)";

/// A summary request's answer, before it is accepted.
enum Answer {
    /// A finished summary.
    Done(String),
    /// Stopped at the output cap: the text so far.
    CutOff(String),
    /// Called a tool (continued the conversation instead of summarizing it).
    ToolCall,
}

/// The length budget appended to the summary prompt (not for the Pi profile, whose model was
/// trained on Pi's prompts verbatim). Pi's UPDATE prompt says to PRESERVE everything, so
/// without a budget each compaction's summary grows (and models copy code into it) until it
/// hits the cap: seen 10 times in one turn, each one cut off at 10,485 tokens.
pub fn summary_length_budget(max_tokens: i32) -> String {
    format!(
        "\n\nLength budget: keep the whole summary under about {} words (it is cut off at {} tokens). Use terse bullets. Do not copy code, file contents or long command output into it: name the file, function or line instead (files can be read again). In Done, one line per finished item; merge or drop items that no longer matter for the next steps.",
        budget_words(max_tokens),
        max_tokens
    )
}

/// What the re-ask adds after a summary was cut off or called a tool.
pub fn summary_retry_note(problem: &str, max_tokens: i32) -> String {
    format!(
        "\n\nIMPORTANT: your previous answer {problem}. Answer again with ONLY the summary in the format above (no tool calls, no code), at most about {} words: only what is needed to continue the work.",
        budget_words(max_tokens) / 2
    )
}

/// About 40% of the cap in words (a token is ~0.75 words): room to spare under the cap.
fn budget_words(max_tokens: i32) -> i32 {
    ((f64::from(max_tokens.max(512)) * 0.4 / 100.0).round() as i32 * 100).max(200)
}

static THINK_BLOCK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<think>.*?</think>").unwrap());
static THINK_UNCLOSED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<think>.*$").unwrap());

impl<'a> LlmCompactor<'a> {
    pub fn new(client: &'a OpenAiClient, config: &'a OrcaConfig, actor: &'a str) -> Self {
        Self {
            client,
            config,
            actor,
            text_tool_call_parser: None,
        }
    }

    /// Also read file operations from text-mode tool calls in assistant text.
    pub fn with_text_tool_call_parser(mut self, parser: TextToolCallParser<'a>) -> Self {
        self.text_tool_call_parser = Some(parser);
        self
    }

    /// Pi `compact`: one summary of the history (UPDATE prompt when a checkpoint exists), plus
    /// a turn-prefix summary merged underneath when the cut splits a turn.
    /// The checkpoint, and whether it was still cut off at its cap after the shorter re-ask.
    async fn generate_checkpoint(
        &self,
        prep: &CompactionPreparation,
        settings: &CompactionSettings,
        extra_instructions: Option<&str>,
        summary_max_tokens: i32,
    ) -> Result<(String, bool), String> {
        // Pi's caps (0.8 x reserve, 0.5 x for a turn prefix), under context.summaryMaxTokens.
        let configured = |pi: f64, share: i32| {
            let pi = (pi * f64::from(settings.reserve_tokens)) as i32;
            if summary_max_tokens > 0 {
                pi.min(share)
            } else {
                pi
            }
        };
        let summary_cap = configured(0.8, summary_max_tokens);
        let prefix_cap = configured(0.5, summary_max_tokens / 2);
        let history_prompt = || {
            prompts::build_summary_prompt(
                &compaction::serialize_conversation(&prep.messages_to_summarize),
                prep.previous_summary.as_deref(),
                extra_instructions,
            )
        };
        if prep.is_split_turn && !prep.turn_prefix_messages.is_empty() {
            let mut history = prep
                .previous_summary
                .clone()
                .unwrap_or_else(|| NO_PRIOR_HISTORY.to_string());
            let mut cut_short = false;
            if !prep.messages_to_summarize.is_empty() {
                (history, cut_short) = self
                    .summarize(&history_prompt(), summary_cap, settings, "Summarization")
                    .await?;
            }
            let (turn_prefix, prefix_cut) = self
                .summarize(
                    &prompts::build_turn_prefix_prompt(&compaction::serialize_conversation(
                        &prep.turn_prefix_messages,
                    )),
                    prefix_cap,
                    settings,
                    "Turn prefix summarization",
                )
                .await?;
            return Ok((
                format!("{history}{SPLIT_TURN_SEPARATOR}{turn_prefix}"),
                cut_short || prefix_cut,
            ));
        }
        self.summarize(&history_prompt(), summary_cap, settings, "Summarization")
            .await
    }

    /// One summary: asked once with the length budget; a reply cut off at the cap or one that
    /// calls a tool is asked again once, firmly shorter. Never stores a cut-off summary
    /// silently: a second cut-off is kept only with real content, marked, and reported as cut
    /// short (the caller counts it as a failure for the backoff).
    async fn summarize(
        &self,
        prompt_text: &str,
        pi_max_tokens: i32,
        settings: &CompactionSettings,
        label: &str,
    ) -> Result<(String, bool), String> {
        let pi = orca_tools_pi::is_pi_profile(&self.config.tool_profile);
        let max_tokens = self.resolve_max_output_tokens(pi_max_tokens, prompt_text, settings);
        let prompt = if pi {
            prompt_text.to_string()
        } else {
            format!("{prompt_text}{}", summary_length_budget(max_tokens))
        };
        let problem = match self.ask(&prompt, max_tokens).await? {
            Answer::Done(text) => return Ok((text, false)),
            Answer::CutOff(_) => "was cut off at the length limit",
            Answer::ToolCall => "called a tool instead of writing the summary",
        };
        tracing::warn!("{label}: the summary {problem}; asking once more for a shorter one");
        let firmer = format!("{prompt}{}", summary_retry_note(problem, max_tokens));
        match self.ask(&firmer, max_tokens).await? {
            Answer::Done(text) => Ok((text, false)),
            Answer::ToolCall => Err(format!("{label} attempted to call a tool")),
            Answer::CutOff(text) => {
                // Pi getSummarizationFailure treats a length stop as a failure.
                if text.chars().count() < MIN_PARTIAL_SUMMARY_CHARS {
                    return Err(format!(
                        "{label} failed: generation hit the token cap and the summary is incomplete"
                    ));
                }
                tracing::warn!(
                    "{label} hit the token cap twice: keeping the {} chars it wrote, marked as cut short",
                    text.chars().count()
                );
                Ok((format!("{text}{PARTIAL_SUMMARY_NOTE}"), true))
            }
        }
    }

    /// One summary request.
    async fn ask(&self, prompt_text: &str, max_tokens: i32) -> Result<Answer, String> {
        let request = [
            ChatMessage::system(SUMMARIZATION_SYSTEM_PROMPT),
            ChatMessage::user(prompt_text),
        ];
        let mut options = ChatOptions {
            temperature: Some(0.3),
            max_output_tokens: Some(max_tokens),
            model: self.config.lm_studio.primary_model().map(str::to_string),
            ..ChatOptions::default()
        };
        // No thinking: a summary needs none, and a thinking model given the server's default
        // spends the whole output cap reasoning (seen: 9.8k of a 9.8k cap, no summary, every
        // turn). The router and llama.cpp-style servers read enable_thinking; the Anthropic
        // client maps it to no extended thinking.
        crate::client::request_parameters::skip_thinking(&mut options);
        let response = self
            .client
            .complete(self.actor, &request, &options)
            .await
            .map_err(|e| e.to_string())?;
        // Thinking models may inline their reasoning; the checkpoint is the answer only.
        let text = THINK_BLOCK.replace_all(&response.text, "");
        let text = THINK_UNCLOSED.replace_all(&text, "");
        // The file lists are appended deterministically; drop any the model echoed.
        let text = compaction::strip_file_lists(text.trim());
        // A tool call first: a model that continues the conversation instead of summarizing it
        // writes tool calls until the cap (seen: 9,200 of 10,485 output tokens).
        if !response.tool_calls.is_empty() {
            return Ok(Answer::ToolCall);
        }
        if response.finish_reason.as_deref() == Some("length") {
            return Ok(Answer::CutOff(text));
        }
        Ok(Answer::Done(text))
    }

    /// Pi caps a summary at 0.8 x reserveTokens (0.5 x for a turn prefix; both under
    /// `context.summaryMaxTokens`, applied by the caller). Small windows get a small reserve,
    /// so lift the cap to up to 4096 (never past summaryMaxTokens) where the window has room
    /// after the prompt; never exceed the room left or maxTokens.
    fn resolve_max_output_tokens(
        &self,
        pi_max_tokens: i32,
        prompt_text: &str,
        settings: &CompactionSettings,
    ) -> i32 {
        let cpt = cpt_or_default(self.config.context.chars_per_token);
        let prompt_tokens =
            ((len16(SUMMARIZATION_SYSTEM_PROMPT) + len16(prompt_text)) as f32 / cpt) as i32;
        let room = settings.context_window - prompt_tokens - 256;
        let mut max = pi_max_tokens;
        let configured = self.config.context.summary_max_tokens;
        let floor = if configured > 0 {
            SMALL_WINDOW_FLOOR_TOKENS.min(configured)
        } else {
            SMALL_WINDOW_FLOOR_TOKENS
        };
        if max < floor {
            max = max.max(room.min(floor));
        }
        if room >= 512 {
            max = max.min(room);
        }
        if let Some(cap) = self.config.lm_studio.max_tokens.filter(|c| *c > 0) {
            max = max.min(cap);
        }
        max.max(512)
    }

    /// Summarization failed: the window still has to shrink or the next request overflows.
    /// Stub old tool results deterministically, and squeeze the tail if that wasn't enough.
    fn fall_back_to_pruning(
        &self,
        conversation: &mut Conversation,
        prep: &CompactionPreparation,
        settings: &CompactionSettings,
        report: &mut CompactionReport,
    ) {
        let cpt = self.config.context.chars_per_token;
        if !settings.should_compact(conversation.estimate_context_tokens(cpt)) {
            return;
        }
        let reclaimed = conversation.prune_tool_results_before(prep.first_kept_index, 200);
        if reclaimed > 0 {
            tracing::warn!(
                "Compaction failed — pruned {reclaimed} chars of old tool results instead"
            );
        }
        self.squeeze_if_still_over(conversation, settings, 0, report);
    }

    /// True when tool results had to be truncated to fit.
    fn squeeze_if_still_over(
        &self,
        conversation: &mut Conversation,
        settings: &CompactionSettings,
        start_index: usize,
        report: &mut CompactionReport,
    ) -> bool {
        let cpt = self.config.context.chars_per_token;
        if !settings.should_compact(conversation.estimate_context_tokens(cpt)) {
            return false;
        }
        let reclaimed = conversation.truncate_tool_results_from(start_index, TOOL_RESULT_MAX_CHARS);
        if reclaimed > 0 {
            tracing::warn!(
                "Context still over budget after compaction — truncated {reclaimed} chars of tool output"
            );
            report.notice("Context still over budget — truncated large tool outputs.");
        }
        reclaimed > 0
    }
}

#[async_trait]
impl ConversationCompactor for LlmCompactor<'_> {
    async fn compact_conversation(
        &self,
        conversation: &mut Conversation,
        extra_instructions: Option<&str>,
        context: Option<&ContextConfig>,
    ) -> CompactionReport {
        let mut report = CompactionReport::default();
        let context = context.unwrap_or(&self.config.context);
        let settings = CompactionSettings::from_config(context);
        let cpt = self.config.context.chars_per_token;
        let prep = compaction::prepare(
            conversation.messages(),
            settings.keep_recent_tokens,
            cpt_or_default(cpt),
            self.text_tool_call_parser,
            effective_keep_first_tokens(context),
        );
        let tokens_before = conversation.estimate_context_tokens(cpt);
        let count_before = conversation.messages().len();

        let Some(prep) = prep else {
            // Everything left is the verbatim tail. If that alone overflows (huge tool output
            // in a small window), squeeze tool results once, as this compaction event.
            if !self.squeeze_if_still_over(conversation, &settings, 0, &mut report) {
                report.notice("Not enough messages to compact.");
            }
            return report;
        };

        match self
            .generate_checkpoint(
                &prep,
                &settings,
                extra_instructions,
                context.summary_max_tokens,
            )
            .await
        {
            Ok((summary, _)) if summary.trim().is_empty() => {
                report.failed = true;
                report.notice("Failed to generate summary — empty response.");
                self.fall_back_to_pruning(conversation, &prep, &settings, &mut report);
            }
            Ok((mut summary, cut_short)) => {
                let (read, modified) = prep.file_ops.compute_file_lists();
                summary.push_str(&CompactionFileOps::format(&read, &modified));
                conversation.apply_compaction(&summary, prep.first_kept_index, prep.head_end);
                self.squeeze_if_still_over(conversation, &settings, 1, &mut report);
                let tokens_after = conversation.estimate_context_tokens(cpt);
                tracing::info!(
                    "Compaction: {count_before} -> {} messages, ~{tokens_before} -> ~{tokens_after} tokens (split turn: {}, incremental: {})",
                    conversation.messages().len(),
                    prep.is_split_turn,
                    prep.previous_summary.is_some()
                );
                tracing::debug!("Compaction summary:\n{summary}");
                report.notice(format!(
                    "Compacted: {count_before} messages -> {} messages (~{tokens_before} -> ~{tokens_after} tokens)",
                    conversation.messages().len()
                ));
                if cut_short {
                    // Kept (marked), but counted as a failure: the backoff spaces the next
                    // model summary out instead of paying for another cut-off one next request.
                    report.failed = true;
                    report.notice(
                        "The summary was cut off at its length limit even when asked for a shorter one: kept it, marked incomplete (context.summaryMaxTokens).",
                    );
                }
            }
            Err(e) => {
                report.failed = true;
                tracing::error!("Failed to compact conversation: {e}");
                report.notice(format!("Failed to compact: {e}"));
                self.fall_back_to_pruning(conversation, &prep, &settings, &mut report);
            }
        }
        report
    }
}
