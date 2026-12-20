//! What a running turn is doing right now ([`TurnPhase`]), for the "working" line of the CLI
//! and the web UI. Every phase stands for a real signal: a request went out, the server
//! answered, a token of a kind arrived, a tool started, the router said it is loading a model.
//! Nothing here is guessed from a timer.
//!
//! [`PhaseTracker`] holds the current phase with when it began and how many stream chunks it
//! has seen; both UIs keep one and show the same words ([`TurnPhase::label`]).

use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The `id` of the chunks Sothoth sends while a request waits for its model
/// (`orca-router` ondemand.rs `note_chunk`): progress notes, not part of the reply.
pub const ROUTER_NOTE_ID: &str = "chatcmpl-ondemand";

/// The field of such a chunk that says what the router is doing, as an object
/// (`{"state": "loading" | "waiting" | "live", "model", "card", "reason"}`); routers before
/// 0.16.86 only send the text.
pub const ROUTER_STATUS_FIELD: &str = "abhoth_status";

/// One thing a turn can be doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnPhase {
    /// The request is on its way: the server has not answered yet.
    Sending { model: Option<String> },
    /// The server took the request (its response began) and the engine is reading the prompt
    /// (prefill); nothing of the reply has come yet. `prompt_tokens`: the prompt's size as the
    /// client knows it (the last reported prompt plus an estimate of what was added since).
    ReadingPrompt {
        model: Option<String>,
        prompt_tokens: Option<u64>,
    },
    /// Sothoth is loading the model onto a card for this request.
    Loading { model: String, card: Option<String> },
    /// Sothoth has no card free to load the model yet (the request chose to wait).
    WaitingForCard { model: String, reason: String },
    /// Something else the router said about this request, in its words.
    Note { text: String },
    /// Reasoning is arriving.
    Thinking,
    /// The reply's text is arriving.
    Writing,
    /// The model is writing a tool call (its name is known, its arguments are streaming).
    CallingTool { name: String },
    /// A tool is running.
    RunningTool {
        name: String,
        summary: Option<String>,
    },
    /// A request failed or the server could not be reached, and it is being asked again.
    Retrying { reason: String },
}

impl TurnPhase {
    /// The phase's name on the wire (the web client switches on it).
    pub fn key(&self) -> &'static str {
        match self {
            TurnPhase::Sending { .. } => "sending",
            TurnPhase::ReadingPrompt { .. } => "readingPrompt",
            TurnPhase::Loading { .. } => "loading",
            TurnPhase::WaitingForCard { .. } => "waitingForCard",
            TurnPhase::Note { .. } => "note",
            TurnPhase::Thinking => "thinking",
            TurnPhase::Writing => "writing",
            TurnPhase::CallingTool { .. } => "callingTool",
            TurnPhase::RunningTool { .. } => "runningTool",
            TurnPhase::Retrying { .. } => "retrying",
        }
    }

    /// Tokens stream in during this phase (a count and a rate make sense).
    pub fn counts_tokens(&self) -> bool {
        matches!(
            self,
            TurnPhase::Thinking | TurnPhase::Writing | TurnPhase::CallingTool { .. }
        )
    }

    /// The model this phase names (the request's, the one being loaded), when it names one.
    pub fn model(&self) -> Option<&str> {
        let m = match self {
            TurnPhase::Sending { model } | TurnPhase::ReadingPrompt { model, .. } => {
                model.as_deref()
            }
            TurnPhase::Loading { model, .. } | TurnPhase::WaitingForCard { model, .. } => {
                Some(model.as_str())
            }
            _ => None,
        };
        // ("the model": a router note that did not say which.)
        m.map(str::trim)
            .filter(|m| !m.is_empty() && *m != "the model")
    }

    /// The words both UIs show, without time or counts.
    pub fn label(&self) -> String {
        let named = |m: &Option<String>| m.as_deref().filter(|m| !m.is_empty()).map(str::to_string);
        match self {
            TurnPhase::Sending { model } => match named(model) {
                Some(m) => format!("Sending to {m}"),
                None => "Sending the request".into(),
            },
            // Not "waiting for the model to start": the model is running and reading the
            // prompt, which takes a while on a long conversation. Only the router's own
            // `Loading` says a model is being loaded.
            TurnPhase::ReadingPrompt { prompt_tokens, .. } => match prompt_tokens {
                Some(n) if *n > 0 => format!("Reading the prompt ({} tokens)", prompt_size(*n)),
                _ => "Reading the prompt".into(),
            },
            TurnPhase::Loading { model, card } => match card.as_deref().filter(|c| !c.is_empty()) {
                Some(c) => format!("Loading {model} onto card {c}"),
                None => format!("Loading {model}"),
            },
            TurnPhase::WaitingForCard { model, reason } => {
                if reason.trim().is_empty() {
                    format!("Waiting for a card for {model}")
                } else {
                    format!("Waiting for a card for {model} ({})", reason.trim())
                }
            }
            TurnPhase::Note { text } => one_line(text),
            TurnPhase::Thinking => "Thinking".into(),
            TurnPhase::Writing => "Writing the reply".into(),
            TurnPhase::CallingTool { name } => format!("Preparing {name}"),
            TurnPhase::RunningTool { name, summary } => {
                match summary.as_deref().filter(|s| !s.is_empty()) {
                    Some(s) => format!("Running {name} \u{b7} {s}"),
                    None => format!("Running {name}"),
                }
            }
            TurnPhase::Retrying { reason } => {
                let r = one_line(reason);
                if r.is_empty() {
                    "Retrying".into()
                } else {
                    format!("Retrying \u{2014} {r}")
                }
            }
        }
    }

    /// The `phase` live event's data: the key, its fields and the label.
    pub fn to_json(&self) -> Value {
        let mut v = json!({"phase": self.key(), "label": self.label()});
        match self {
            TurnPhase::Sending { model } => v["model"] = json!(model),
            TurnPhase::ReadingPrompt {
                model,
                prompt_tokens,
            } => {
                v["model"] = json!(model);
                v["promptTokens"] = json!(prompt_tokens);
            }
            TurnPhase::Loading { model, card } => {
                v["model"] = json!(model);
                v["card"] = json!(card);
            }
            TurnPhase::WaitingForCard { model, reason } => {
                v["model"] = json!(model);
                v["reason"] = json!(reason);
            }
            TurnPhase::Note { text } => v["text"] = json!(text),
            TurnPhase::CallingTool { name } => v["name"] = json!(name),
            TurnPhase::RunningTool { name, summary } => {
                v["name"] = json!(name);
                v["summary"] = json!(summary);
            }
            TurnPhase::Retrying { reason } => v["reason"] = json!(reason),
            TurnPhase::Thinking | TurnPhase::Writing => {}
        }
        v
    }

    /// A router progress chunk (`id` [`ROUTER_NOTE_ID`]) as a phase: its
    /// [`ROUTER_STATUS_FIELD`] when it has one, else its text (the three sentences
    /// ondemand.rs writes; any other text is shown as it is).
    pub fn from_router_note(chunk: &Value, text: &str, requested: Option<&str>) -> TurnPhase {
        let st = &chunk[ROUTER_STATUS_FIELD];
        let field = |k: &str| {
            st[k]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let model = || {
            field("model")
                .or_else(|| {
                    chunk["model"]
                        .as_str()
                        .filter(|m| !m.is_empty())
                        .map(str::to_string)
                })
                .or_else(|| requested.map(str::to_string))
        };
        match st["state"].as_str() {
            Some("loading") => {
                return TurnPhase::Loading {
                    model: model().unwrap_or_else(|| "the model".into()),
                    card: field("card"),
                };
            }
            Some("waiting") => {
                return TurnPhase::WaitingForCard {
                    model: model().unwrap_or_else(|| "the model".into()),
                    reason: field("reason").unwrap_or_default(),
                };
            }
            Some("live") => {
                return TurnPhase::ReadingPrompt {
                    model: model(),
                    prompt_tokens: None,
                };
            }
            _ => {}
        }
        let t = text.trim().trim_end_matches('\u{2026}').trim();
        if let Some(rest) = t.strip_prefix("Switching card ")
            && let Some((card, target)) = rest.split_once(" to ")
        {
            return TurnPhase::Loading {
                model: target.trim().to_string(),
                card: Some(card.trim().to_string()).filter(|c| c != "?"),
            };
        }
        if let Some(rest) = t.strip_prefix("Waiting to switch a card to ") {
            let (target, reason) = rest.split_once(": ").unwrap_or((rest, ""));
            return TurnPhase::WaitingForCard {
                model: target.trim().to_string(),
                reason: reason.trim().to_string(),
            };
        }
        if let Some((target, _)) = t.split_once(" is live on card ") {
            return TurnPhase::ReadingPrompt {
                model: Some(target.trim().to_string()),
                prompt_tokens: None,
            };
        }
        TurnPhase::Note {
            text: t.to_string(),
        }
    }
}

/// A prompt size, short: "850", "1.2k", "48k".
pub fn prompt_size(n: u64) -> String {
    if n < 1000 {
        return n.to_string();
    }
    let tenths = (n + 50) / 100;
    if tenths < 100 {
        return if tenths.is_multiple_of(10) {
            format!("{}k", tenths / 10)
        } else {
            format!("{}.{}k", tenths / 10, tenths % 10)
        };
    }
    format!("{}k", (n + 500) / 1000)
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// At most `max` characters of `s`, ending in "…" when cut.
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max.saturating_sub(1)).collect();
    format!("{head}\u{2026}")
}

/// What a tool call is about, from its JSON arguments: the path, command, pattern, URL or
/// query (the first of these it has), on one line and at most 60 characters. `None`: nothing
/// of the kind (or the arguments are not an object).
pub fn tool_summary(arguments: &str) -> Option<String> {
    const KEYS: [&str; 16] = [
        "path",
        "file_path",
        "filePath",
        "file",
        "command",
        "cmd",
        "pattern",
        "query",
        "url",
        "directory",
        "dir",
        "name",
        "description",
        "task",
        "question",
        "prompt",
    ];
    let v: Value = serde_json::from_str(arguments).ok()?;
    let o = v.as_object()?;
    for k in KEYS {
        let Some(val) = o.get(k) else { continue };
        let s = match val {
            Value::String(s) => one_line(s),
            Value::Number(n) => n.to_string(),
            _ => continue,
        };
        if !s.is_empty() {
            return Some(clip(&s, 60));
        }
    }
    None
}

/// A snapshot of [`PhaseTracker`] for drawing.
#[derive(Debug, Clone, PartialEq)]
pub struct PhaseView {
    /// `None`: between steps (nothing is known to be happening).
    pub phase: Option<TurnPhase>,
    /// [`PhaseTracker::label`].
    pub label: String,
    /// How long this phase has run.
    pub elapsed: Duration,
    /// Stream chunks seen in this phase (about one token each); `None` when the phase streams
    /// nothing.
    pub tokens: Option<u64>,
}

/// The current phase of one turn: fed by the observer callbacks, read by the status line.
#[derive(Debug)]
pub struct PhaseTracker {
    phase: Option<TurnPhase>,
    since: Instant,
    tokens: u64,
    /// Why the turn is asking again; shown until something of the reply arrives.
    retry: Option<String>,
    /// Tools running now (call id, phase), oldest first.
    running: Vec<(String, TurnPhase)>,
}

impl Default for PhaseTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl PhaseTracker {
    pub fn new() -> Self {
        Self {
            phase: None,
            since: Instant::now(),
            tokens: 0,
            retry: None,
            running: Vec::new(),
        }
    }

    pub fn phase(&self) -> Option<&TurnPhase> {
        self.phase.as_ref()
    }

    /// Enter `phase`; false when it is the current one already (its clock keeps running).
    pub fn set(&mut self, phase: TurnPhase) -> bool {
        if self.phase.as_ref() == Some(&phase) {
            return false;
        }
        match &phase {
            TurnPhase::Retrying { reason } => self.retry = Some(one_line(reason)),
            TurnPhase::Thinking
            | TurnPhase::Writing
            | TurnPhase::CallingTool { .. }
            | TurnPhase::RunningTool { .. } => self.retry = None,
            _ => {}
        }
        self.phase = Some(phase);
        self.since = Instant::now();
        self.tokens = 0;
        true
    }

    /// Reasoning arrived; true when the phase changed.
    pub fn reasoning(&mut self) -> bool {
        let changed = self.set(TurnPhase::Thinking);
        self.tokens += 1;
        changed
    }

    /// Reply text arrived; true when the phase changed.
    pub fn text(&mut self) -> bool {
        let changed = self.set(TurnPhase::Writing);
        self.tokens += 1;
        changed
    }

    /// One more stream chunk in the current phase (a tool call's arguments).
    pub fn chunk(&mut self) {
        self.tokens += 1;
    }

    /// A tool started; true when the phase changed.
    pub fn tool_started(&mut self, id: &str, name: &str, arguments: &str) -> bool {
        let phase = TurnPhase::RunningTool {
            name: name.to_string(),
            summary: tool_summary(arguments),
        };
        self.running.push((id.to_string(), phase.clone()));
        self.set(phase)
    }

    /// A tool ended: the newest one still running shows, or nothing. True when the phase
    /// changed.
    pub fn tool_ended(&mut self, id: &str) -> bool {
        if let Some(i) = self.running.iter().rposition(|(x, _)| x == id) {
            self.running.remove(i);
        }
        match self.running.last().cloned() {
            Some((_, p)) => self.set(p),
            None => self.clear(),
        }
    }

    /// A tool ended that is known by its name only (a bridge's calls carry no id here): the
    /// oldest running call of that name.
    pub fn tool_ended_by_name(&mut self, name: &str) -> bool {
        let at = self
            .running
            .iter()
            .position(|(_, p)| matches!(p, TurnPhase::RunningTool { name: n, .. } if n == name));
        if let Some(i) = at {
            self.running.remove(i);
        }
        match self.running.last().cloned() {
            Some((_, p)) => self.set(p),
            None => self.clear(),
        }
    }

    /// One event of a bridge engine's turn (Claude Code, Codex): thinking, reply text, a tool
    /// started or ended. True when the phase changed.
    pub fn bridge_event(&mut self, event: &crate::engines::AgentEngineEvent) -> bool {
        use crate::engines::AgentEngineEvent as E;
        match event {
            E::ThinkingDelta(text) if !text.is_empty() => self.reasoning(),
            E::TextDelta(text) if !text.is_empty() => self.text(),
            E::ToolCall {
                name, args_json, ..
            } => self.tool_started("", name, args_json),
            E::ToolResult { name, .. } => self.tool_ended_by_name(name),
            _ => false,
        }
    }

    /// Between steps: nothing is known to be happening. True when a phase was showing.
    pub fn clear(&mut self) -> bool {
        self.running.clear();
        if self.phase.is_none() {
            return false;
        }
        self.phase = None;
        self.since = Instant::now();
        self.tokens = 0;
        true
    }

    /// The words to show: the phase's label, with why the request is being asked again while
    /// nothing of the new reply has come ("Sending to m — after: stream dropped").
    pub fn label(&self) -> String {
        let Some(p) = &self.phase else {
            return "Working".into();
        };
        let base = p.label();
        match (&self.retry, p) {
            (Some(r), TurnPhase::Sending { .. } | TurnPhase::ReadingPrompt { .. })
                if !r.is_empty() =>
            {
                format!("{base} (asked again: {r})")
            }
            _ => base,
        }
    }

    pub fn view(&self) -> PhaseView {
        PhaseView {
            label: self.label(),
            elapsed: self.since.elapsed(),
            tokens: self
                .phase
                .as_ref()
                .filter(|p| p.counts_tokens() && self.tokens > 0)
                .map(|_| self.tokens),
            phase: self.phase.clone(),
        }
    }

    /// The `phase` live event's data for the current state (`{"phase": null}` between steps).
    pub fn to_json(&self) -> Value {
        match &self.phase {
            Some(p) => {
                let mut v = p.to_json();
                v["label"] = json!(self.label());
                v
            }
            None => json!({"phase": null, "label": "Working"}),
        }
    }
}

/// "4.2s", or "1m 05s" from a minute on.
pub fn format_elapsed(elapsed: Duration) -> String {
    if elapsed.as_secs() >= 60 {
        format!("{}m {:02}s", elapsed.as_secs() / 60, elapsed.as_secs() % 60)
    } else {
        format!("{:.1}s", elapsed.as_secs_f64())
    }
}

/// The count and rate after a label: " · ~142 tokens · 11.5 tok/s" (the rate from half a
/// second on); empty without a count.
pub fn format_tokens(tokens: Option<u64>, elapsed: Duration) -> String {
    let Some(n) = tokens.filter(|n| *n > 0) else {
        return String::new();
    };
    let secs = elapsed.as_secs_f64();
    let rate = if secs > 0.5 {
        format!(" \u{b7} {:.1} tok/s", n as f64 / secs)
    } else {
        String::new()
    };
    format!(" \u{b7} ~{n} token{}{rate}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_say_what_is_happening() {
        assert_eq!(
            TurnPhase::Sending {
                model: Some("qwen4-35b-a3b".into())
            }
            .label(),
            "Sending to qwen4-35b-a3b"
        );
        assert_eq!(
            TurnPhase::Sending { model: None }.label(),
            "Sending the request"
        );
        assert_eq!(
            TurnPhase::ReadingPrompt {
                model: Some("m".into()),
                prompt_tokens: Some(48_213)
            }
            .label(),
            "Reading the prompt (48k tokens)"
        );
        assert_eq!(
            TurnPhase::ReadingPrompt {
                model: Some("m".into()),
                prompt_tokens: None
            }
            .label(),
            "Reading the prompt"
        );
        // Nothing before the reply suggests the model is starting; only the router's
        // `Loading` says a model is being loaded.
        for p in [
            TurnPhase::Sending {
                model: Some("m".into()),
            },
            TurnPhase::ReadingPrompt {
                model: Some("m".into()),
                prompt_tokens: Some(1),
            },
        ] {
            let l = p.label().to_lowercase();
            assert!(!l.contains("start") && !l.contains("load"), "{l}");
        }
        assert_eq!(
            TurnPhase::Loading {
                model: "flash-next".into(),
                card: Some("A".into())
            }
            .label(),
            "Loading flash-next onto card A"
        );
        assert_eq!(
            TurnPhase::WaitingForCard {
                model: "flash-next".into(),
                reason: "card A is busy; card B is busy".into()
            }
            .label(),
            "Waiting for a card for flash-next (card A is busy; card B is busy)"
        );
        assert_eq!(TurnPhase::Thinking.label(), "Thinking");
        assert_eq!(TurnPhase::Writing.label(), "Writing the reply");
        assert_eq!(
            TurnPhase::CallingTool {
                name: "read_file".into()
            }
            .label(),
            "Preparing read_file"
        );
        assert_eq!(
            TurnPhase::RunningTool {
                name: "bash".into(),
                summary: Some("cargo test".into())
            }
            .label(),
            "Running bash \u{b7} cargo test"
        );
        assert_eq!(
            TurnPhase::Retrying {
                reason: "Model server not answering\n retrying".into()
            }
            .label(),
            "Retrying \u{2014} Model server not answering retrying"
        );
    }

    #[test]
    fn the_routers_notes_become_phases() {
        let chunk = json!({"id": ROUTER_NOTE_ID, "model": "flash-next"});
        assert_eq!(
            TurnPhase::from_router_note(&chunk, "Switching card A to flash-next\u{2026}\n", None),
            TurnPhase::Loading {
                model: "flash-next".into(),
                card: Some("A".into())
            }
        );
        assert_eq!(
            TurnPhase::from_router_note(&chunk, "Switching card ? to flash-next\u{2026}\n", None),
            TurnPhase::Loading {
                model: "flash-next".into(),
                card: None
            }
        );
        assert_eq!(
            TurnPhase::from_router_note(
                &chunk,
                "Waiting to switch a card to flash-next: card A is busy; card B is busy\u{2026}\n",
                None
            ),
            TurnPhase::WaitingForCard {
                model: "flash-next".into(),
                reason: "card A is busy; card B is busy".into()
            }
        );
        assert_eq!(
            TurnPhase::from_router_note(
                &chunk,
                "flash-next is live on card A after 63 s.\n\n",
                None
            ),
            TurnPhase::ReadingPrompt {
                model: Some("flash-next".into()),
                prompt_tokens: None
            }
        );
        assert_eq!(
            TurnPhase::from_router_note(&chunk, "Something new\n", None),
            TurnPhase::Note {
                text: "Something new".into()
            }
        );
    }

    #[test]
    fn a_structured_router_status_wins_over_the_text() {
        let chunk = json!({"id": ROUTER_NOTE_ID, "model": "x",
            ROUTER_STATUS_FIELD: {"state": "loading", "model": "flash-next", "card": "B"}});
        assert_eq!(
            TurnPhase::from_router_note(&chunk, "words that changed", None),
            TurnPhase::Loading {
                model: "flash-next".into(),
                card: Some("B".into())
            }
        );
        let chunk = json!({ROUTER_STATUS_FIELD: {"state": "waiting", "reason": "card A is busy"}});
        assert_eq!(
            TurnPhase::from_router_note(&chunk, "", Some("asked")),
            TurnPhase::WaitingForCard {
                model: "asked".into(),
                reason: "card A is busy".into()
            }
        );
        let chunk = json!({ROUTER_STATUS_FIELD: {"state": "live", "model": "m", "card": "A"}});
        assert_eq!(
            TurnPhase::from_router_note(&chunk, "", None),
            TurnPhase::ReadingPrompt {
                model: Some("m".into()),
                prompt_tokens: None
            }
        );
    }

    #[test]
    fn tool_summaries_pick_the_telling_argument() {
        assert_eq!(
            tool_summary(r#"{"path":"src/main.rs","content":"x"}"#).as_deref(),
            Some("src/main.rs")
        );
        assert_eq!(
            tool_summary(r#"{"command":"cargo test\n  --all","timeout":5}"#).as_deref(),
            Some("cargo test --all")
        );
        assert_eq!(
            tool_summary(r#"{"pattern":"fn main","path":"src"}"#).as_deref(),
            Some("src")
        );
        assert_eq!(tool_summary(r#"{"count":3}"#), None);
        assert_eq!(tool_summary("not json"), None);
        let long = format!(r#"{{"command":"{}"}}"#, "x".repeat(200));
        let s = tool_summary(&long).unwrap();
        assert_eq!(s.chars().count(), 60);
        assert!(s.ends_with('\u{2026}'));
    }

    #[test]
    fn the_tracker_follows_a_turn() {
        let mut t = PhaseTracker::new();
        assert_eq!(t.view().label, "Working");
        assert!(t.set(TurnPhase::Sending {
            model: Some("m".into())
        }));
        assert!(!t.set(TurnPhase::Sending {
            model: Some("m".into())
        }));
        assert!(t.set(TurnPhase::ReadingPrompt {
            model: Some("m".into()),
            prompt_tokens: Some(1200),
        }));
        assert_eq!(t.view().label, "Reading the prompt (1.2k tokens)");
        assert_eq!(t.view().tokens, None);
        assert!(t.reasoning());
        assert!(!t.reasoning());
        assert_eq!(t.view().tokens, Some(2));
        assert_eq!(t.view().label, "Thinking");
        assert!(t.text());
        assert_eq!(t.view().tokens, Some(1));
        assert!(t.tool_started("c1", "read_file", r#"{"path":"a.rs"}"#));
        assert_eq!(t.view().label, "Running read_file \u{b7} a.rs");
        assert_eq!(t.view().tokens, None);
        assert!(t.tool_started("c2", "grep", r#"{"pattern":"x"}"#));
        assert!(t.tool_ended("c2"));
        assert_eq!(t.view().label, "Running read_file \u{b7} a.rs");
        assert!(t.tool_ended("c1"));
        assert_eq!(t.view().phase, None);
        t.tool_started("", "bash", r#"{"command":"ls"}"#);
        t.tool_started("", "read_file", "{}");
        // The newer call is still the one showing.
        assert!(!t.tool_ended_by_name("bash"));
        assert_eq!(t.view().label, "Running read_file");
        assert!(t.tool_ended_by_name("read_file"));
        assert_eq!(t.view().phase, None);
        assert_eq!(t.view().label, "Working");
        assert!(!t.clear());
    }

    #[test]
    fn a_retry_reason_stays_until_the_reply_starts() {
        let mut t = PhaseTracker::new();
        t.set(TurnPhase::Retrying {
            reason: "stream dropped".into(),
        });
        assert_eq!(t.label(), "Retrying \u{2014} stream dropped");
        t.set(TurnPhase::Sending { model: None });
        assert_eq!(
            t.label(),
            "Sending the request (asked again: stream dropped)"
        );
        t.set(TurnPhase::ReadingPrompt {
            model: None,
            prompt_tokens: None,
        });
        assert!(t.label().ends_with("(asked again: stream dropped)"));
        assert_eq!(t.to_json()["label"], t.label());
        t.text();
        assert_eq!(t.label(), "Writing the reply");
        t.set(TurnPhase::Sending { model: None });
        assert_eq!(t.label(), "Sending the request");
    }

    #[test]
    fn json_carries_key_fields_and_label() {
        let v = TurnPhase::RunningTool {
            name: "bash".into(),
            summary: Some("ls".into()),
        }
        .to_json();
        assert_eq!(v["phase"], "runningTool");
        assert_eq!(v["name"], "bash");
        assert_eq!(v["summary"], "ls");
        assert_eq!(v["label"], "Running bash \u{b7} ls");
        assert_eq!(PhaseTracker::new().to_json()["phase"], Value::Null);
        let v = TurnPhase::ReadingPrompt {
            model: Some("m".into()),
            prompt_tokens: Some(950),
        }
        .to_json();
        assert_eq!(v["phase"], "readingPrompt");
        assert_eq!(v["promptTokens"], 950);
        assert_eq!(v["label"], "Reading the prompt (950 tokens)");
    }

    #[test]
    fn prompt_sizes_round_sensibly() {
        assert_eq!(prompt_size(850), "850");
        assert_eq!(prompt_size(1000), "1k");
        assert_eq!(prompt_size(1234), "1.2k");
        assert_eq!(prompt_size(9_949), "9.9k");
        assert_eq!(prompt_size(9_960), "10k");
        assert_eq!(prompt_size(48_213), "48k");
        assert_eq!(prompt_size(131_072), "131k");
    }

    #[test]
    fn elapsed_and_tokens_format() {
        assert_eq!(format_elapsed(Duration::from_millis(4200)), "4.2s");
        assert_eq!(format_elapsed(Duration::from_secs(65)), "1m 05s");
        assert_eq!(format_tokens(None, Duration::from_secs(3)), "");
        assert_eq!(
            format_tokens(Some(1), Duration::from_millis(100)),
            " \u{b7} ~1 token"
        );
        assert_eq!(
            format_tokens(Some(30), Duration::from_secs(2)),
            " \u{b7} ~30 tokens \u{b7} 15.0 tok/s"
        );
    }
}
