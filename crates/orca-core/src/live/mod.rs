//! Live session events (port of `OpenOrca.Core.Live`): the process-wide event stream the web UI
//! renders from, and the records it carries. `ILiveSession` itself is implemented by the CLI host
//! (phase 5); its snapshot and payload records live here so both sides share them.

pub mod phase;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// One thing that happened in the live session, in order. `seq` is strictly increasing so a
/// client can merge a snapshot with live events without gaps or repeats.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveEvent {
    pub seq: i64,
    #[serde(rename = "type")]
    pub kind: String,
    /// UTC time, ISO 8601.
    pub at: String,
    pub data: Value,
}

/// Event type names (the web client switches on these).
pub mod types {
    pub const TURN_START: &str = "turnStart";
    pub const TURN_END: &str = "turnEnd";
    pub const USER: &str = "user";
    pub const ASSISTANT_DELTA: &str = "assistantDelta";
    pub const THINKING_DELTA: &str = "thinkingDelta";
    pub const TOOL_CALL: &str = "toolCall";
    pub const TOOL_RESULT: &str = "toolResult";
    pub const NOTICE: &str = "notice";
    pub const BUSY: &str = "busy";
    pub const AGENTS: &str = "agents";
    pub const SLOTS: &str = "slots";
    pub const PERMISSION: &str = "permission";
    pub const PERMISSION_RESOLVED: &str = "permissionResolved";
    pub const SESSION: &str = "session";
    pub const ENGINE: &str = "engine";
    pub const ENGINE_AUTH: &str = "engineAuth";
    pub const QUESTION: &str = "question";
    pub const QUESTION_RESOLVED: &str = "questionResolved";
    pub const AGENT_ENTRY: &str = "agentEntry";
    pub const AGENT_DELTA: &str = "agentDelta";
    /// Take back the tail of the streamed reply: `{"assistant": n, "thinking": m}` UTF-16 units
    /// of the current turn's assistant and thinking text (a stream that broke mid-reply is
    /// asked again, `client::reconnect`).
    pub const ASSISTANT_RETRACT: &str = "assistantRetract";
    /// The session's status line ([`super::LiveStatus`]): context use, the model that answered
    /// and the Lead's mode. Sent when a turn starts, after each model response and when it ends.
    pub const STATUS: &str = "status";
    /// What the running turn is doing now ([`super::phase::TurnPhase::to_json`]): `phase` (its
    /// key, or null between steps), `label` (the words to show) and the phase's fields. Sent
    /// when it changes; the client times it from the event's `at`.
    pub const PHASE: &str = "phase";
    /// `/clear` in the chat: the conversation starts over (`sessionId`: the id it is saved as
    /// now). Clients empty the transcript.
    pub const CLEARED: &str = "cleared";
}

/// Why a turn ended, beyond its `outcome` ("done", "error", "cancelled"): the `reason` of a
/// `turnEnd` event, when there is one. The web client picks the mascot's mood from these
/// (client/src/lib/moods.ts), never from the message text.
pub mod reasons {
    /// The server refused the credentials (HTTP 401/403; a router that refused the key).
    pub const AUTH: &str = "auth";
    /// Rate limited (HTTP 429).
    pub const RATE_LIMITED: &str = "rateLimited";
    /// Out of quota or credit (HTTP 402).
    pub const QUOTA: &str = "quota";
    /// No model is configured.
    pub const NO_MODEL: &str = "noModel";
    /// The selected engine (Claude Code, Codex) cannot run: not installed or not signed in.
    pub const UNAVAILABLE: &str = "unavailable";
    /// The model server failed (other HTTP errors, unreachable, timed out, broken stream).
    pub const SERVER: &str = "server";
    /// The model server could not be reached for the whole reconnect window (restarting or
    /// down); requests were sent again until then (`client::reconnect`).
    pub const UNREACHABLE: &str = "unreachable";
    /// The engine's turn failed.
    pub const FAILED: &str = "failed";
    /// The agent stopped at its iteration limit without finishing.
    pub const ITERATION_LIMIT: &str = "iterationLimit";
}

type Handler = Arc<dyn Fn(&LiveEvent) + Send + Sync>;

const MAX_TURN_EVENTS: usize = 4000;

#[derive(Default)]
struct BusState {
    handlers: Vec<(u64, Handler)>,
    next_handler: u64,
    turn: VecDeque<(LiveEvent, bool)>,
    open_tools: HashMap<String, VecDeque<String>>,
    seq: i64,
    tool_ids: u64,
    turn_base_message_index: i64,
    in_turn: bool,
}

/// Process-wide stream of live-session events (`LiveEventBus`). Publishing is a no-op until
/// something subscribes. Events of the current turn are kept (text deltas merged) so a client
/// that connects mid-turn sees the partial answer.
pub struct LiveEventBus {
    state: Mutex<BusState>,
    active: AtomicBool,
}

impl Default for LiveEventBus {
    fn default() -> Self {
        Self::new()
    }
}

/// Unsubscribes when dropped.
pub struct Subscription {
    bus: Weak<LiveEventBus>,
    id: u64,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(bus) = self.bus.upgrade() {
            let mut s = bus.state.lock().unwrap();
            s.handlers.retain(|(id, _)| *id != self.id);
            bus.active.store(!s.handlers.is_empty(), Ordering::SeqCst);
        }
    }
}

fn now_iso() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    // `DateTime.UtcNow` as System.Text.Json writes it (round-trip "O" form, UTC).
    let secs = d.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let mut frac = format!(".{:07}", d.subsec_nanos() / 100);
    while frac.ends_with('0') {
        frac.pop();
    }
    if frac == "." {
        frac.clear();
    }
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{frac}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

impl LiveEventBus {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(BusState {
                turn_base_message_index: -1,
                ..BusState::default()
            }),
            active: AtomicBool::new(false),
        }
    }

    /// The bus the app publishes to.
    pub fn shared() -> Arc<LiveEventBus> {
        static SHARED: OnceLock<Arc<LiveEventBus>> = OnceLock::new();
        SHARED.get_or_init(|| Arc::new(LiveEventBus::new())).clone()
    }

    /// True while at least one subscriber listens.
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    pub fn last_seq(&self) -> i64 {
        self.state.lock().unwrap().seq
    }

    /// Conversation message count when the current turn started (-1 before any).
    pub fn turn_base_message_index(&self) -> i64 {
        self.state.lock().unwrap().turn_base_message_index
    }

    pub fn in_turn(&self) -> bool {
        self.state.lock().unwrap().in_turn
    }

    pub fn subscribe(
        self: &Arc<Self>,
        handler: impl Fn(&LiveEvent) + Send + Sync + 'static,
    ) -> Subscription {
        let mut s = self.state.lock().unwrap();
        s.next_handler += 1;
        let id = s.next_handler;
        s.handlers.push((id, Arc::new(handler)));
        self.active.store(true, Ordering::SeqCst);
        Subscription {
            bus: Arc::downgrade(self),
            id,
        }
    }

    /// Publish an event to every subscriber (in order, under the lock). No-op with none.
    pub fn publish(&self, kind: &str, data: Value) {
        self.publish_inner(kind, data, false);
    }

    /// A text delta (`LiveText`): consecutive ones of the same type merge in the replay buffer.
    pub fn publish_text(&self, kind: &str, text: &str) {
        self.publish_inner(kind, json!({"text": text}), true);
    }

    /// A thinking delta; `model` (the model the request runs on) goes on the first chunk of a
    /// block so the client can name it ("Qwen4 thinking…"). It survives the replay merge.
    pub fn publish_thinking(&self, text: &str, model: Option<&str>) {
        let mut data = json!({"text": text});
        if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) {
            data["model"] = json!(m);
        }
        self.publish_inner(types::THINKING_DELTA, data, true);
    }

    fn publish_inner(&self, kind: &str, data: Value, is_text: bool) {
        if !self.is_active() {
            return;
        }
        let mut s = self.state.lock().unwrap();
        s.seq += 1;
        let ev = LiveEvent {
            seq: s.seq,
            kind: kind.to_string(),
            at: now_iso(),
            data,
        };
        remember(&mut s, &ev, is_text);
        for (_, h) in &s.handlers {
            // A broken subscriber must never break the agent loop.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h(&ev)));
        }
    }

    /// Take back the tail of the streamed reply ([`types::ASSISTANT_RETRACT`]): the replay
    /// buffer drops it too, so a client that connects later never sees it.
    pub fn publish_retract(&self, assistant: usize, thinking: usize) {
        if assistant + thinking == 0 {
            return;
        }
        self.publish(
            types::ASSISTANT_RETRACT,
            json!({"assistant": assistant, "thinking": thinking}),
        );
    }

    /// Re-publish an event from elsewhere (a worker process), its seq shifted by `seq_offset`.
    pub fn forward(&self, ev: &LiveEvent, seq_offset: i64) {
        let mut s = self.state.lock().unwrap();
        let mut shifted = ev.clone();
        shifted.seq += seq_offset;
        if shifted.seq <= s.seq {
            return;
        }
        s.seq = shifted.seq;
        if ev.kind == types::TURN_START {
            s.turn.clear();
            s.in_turn = true;
        } else if ev.kind == types::TURN_END {
            s.in_turn = false;
        }
        if !self.is_active() {
            return;
        }
        let is_text = matches!(
            ev.kind.as_str(),
            types::ASSISTANT_DELTA | types::THINKING_DELTA
        ) && ev.data.get("text").is_some_and(Value::is_string)
            && ev
                .data
                .as_object()
                .is_some_and(|o| o.keys().all(|k| k == "text" || k == "model"));
        remember(&mut s, &shifted, is_text);
        for (_, h) in &s.handlers {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h(&shifted)));
        }
    }

    /// Raise the sequence number to at least `seq`.
    pub fn advance_to(&self, seq: i64) -> i64 {
        let mut s = self.state.lock().unwrap();
        if seq > s.seq {
            s.seq = seq;
        }
        s.seq
    }

    /// Mark the start of a turn: the replay buffer starts over.
    pub fn publish_turn_start(&self, base_message_index: i64, source: &str) {
        if !self.is_active() {
            return;
        }
        {
            let mut s = self.state.lock().unwrap();
            s.turn.clear();
            s.open_tools.clear();
            s.turn_base_message_index = base_message_index;
            s.in_turn = true;
        }
        self.publish(types::TURN_START, json!({"source": source}));
    }

    pub fn publish_turn_end(&self, elapsed_ms: i64, tokens: i64, outcome: &str) {
        self.publish_turn_end_with(elapsed_ms, tokens, outcome, None);
    }

    /// [`Self::publish_turn_end`] with why it ended (one of [`reasons`]), when known.
    pub fn publish_turn_end_with(
        &self,
        elapsed_ms: i64,
        tokens: i64,
        outcome: &str,
        reason: Option<&str>,
    ) {
        if !self.is_active() {
            return;
        }
        self.state.lock().unwrap().in_turn = false;
        let mut data = json!({"elapsedMs": elapsed_ms, "tokens": tokens, "outcome": outcome});
        if let Some(r) = reason {
            data["reason"] = json!(r);
        }
        self.publish(types::TURN_END, data);
    }

    /// A tool call is starting: returns the id its result will carry.
    pub fn publish_tool_call(&self, name: &str, args: &str) -> Option<String> {
        if !self.is_active() {
            return None;
        }
        let id = {
            let mut s = self.state.lock().unwrap();
            s.tool_ids += 1;
            let id = format!("t{}", s.tool_ids);
            s.open_tools
                .entry(name.to_string())
                .or_default()
                .push_back(id.clone());
            id
        };
        self.publish(
            types::TOOL_CALL,
            json!({"id": id, "name": name, "args": truncate(args, 4000)}),
        );
        Some(id)
    }

    /// A tool call finished; paired with the oldest open call of the same tool.
    pub fn publish_tool_result(
        &self,
        name: &str,
        result: &str,
        is_error: bool,
        elapsed_ms: Option<i64>,
    ) {
        if !self.is_active() {
            return;
        }
        let id = self
            .state
            .lock()
            .unwrap()
            .open_tools
            .get_mut(name)
            .and_then(VecDeque::pop_front);
        self.publish(
            types::TOOL_RESULT,
            json!({"id": id, "name": name, "result": truncate(result, 20000), "isError": is_error, "elapsedMs": elapsed_ms}),
        );
    }

    /// The current turn's events (deltas merged), oldest first.
    pub fn current_turn_events(&self) -> Vec<LiveEvent> {
        self.state
            .lock()
            .unwrap()
            .turn
            .iter()
            .map(|(e, _)| e.clone())
            .collect()
    }

    /// The replay buffer, the seq it is complete up to, the turn's base index and whether a turn runs.
    pub fn capture_turn(&self) -> (Vec<LiveEvent>, i64, i64, bool) {
        let s = self.state.lock().unwrap();
        (
            s.turn.iter().map(|(e, _)| e.clone()).collect(),
            s.seq,
            s.turn_base_message_index,
            s.in_turn,
        )
    }
}

fn remember(s: &mut BusState, ev: &LiveEvent, is_text: bool) {
    // Bars, slots and queue state are snapshotted separately; only the transcript is replayed.
    if matches!(
        ev.kind.as_str(),
        types::AGENTS | types::SLOTS | types::BUSY | types::AGENT_ENTRY | types::AGENT_DELTA
    ) {
        return;
    }
    if ev.kind == types::ASSISTANT_RETRACT {
        retract(s, ev);
        return;
    }
    // Only the phase the turn is in now matters to a browser that connects part-way.
    if ev.kind == types::PHASE {
        s.turn.retain(|(e, _)| e.kind != types::PHASE);
    }
    if is_text
        && let Some((last, true)) = s.turn.back_mut()
        && last.kind == ev.kind
    {
        let merged = format!(
            "{}{}",
            last.data["text"].as_str().unwrap_or_default(),
            ev.data["text"].as_str().unwrap_or_default()
        );
        last.seq = ev.seq;
        // The block's first chunk may name its model: keep it (a later one may name it too).
        let model = ev
            .data
            .get("model")
            .or_else(|| last.data.get("model"))
            .cloned();
        last.data = json!({"text": merged});
        if let Some(m) = model {
            last.data["model"] = m;
        }
        return;
    }
    if s.turn.len() >= MAX_TURN_EVENTS {
        s.turn.pop_front();
    }
    s.turn.push_back((ev.clone(), is_text));
}

/// [`types::ASSISTANT_RETRACT`] on the replay buffer: cut that many UTF-16 units of answer and
/// thinking text off its trailing text events (the same rule as the web client's reducer).
fn retract(s: &mut BusState, ev: &LiveEvent) {
    let units = |k: &str| ev.data[k].as_u64().unwrap_or(0) as usize;
    let mut left = [
        (types::ASSISTANT_DELTA, units("assistant")),
        (types::THINKING_DELTA, units("thinking")),
    ];
    // The phase is not transcript: it is lifted out of the way of the text and put back last.
    let phase = s
        .turn
        .iter()
        .position(|(e, _)| e.kind == types::PHASE)
        .and_then(|i| s.turn.remove(i));
    retract_text(s, &mut left);
    s.turn.extend(phase);
}

fn retract_text(s: &mut BusState, left: &mut [(&str, usize); 2]) {
    while let Some((last, _)) = s.turn.back_mut() {
        let Some(slot) = left.iter_mut().find(|(k, _)| *k == last.kind) else {
            break;
        };
        if slot.1 == 0 {
            break;
        }
        let text: Vec<u16> = last.data["text"]
            .as_str()
            .unwrap_or_default()
            .encode_utf16()
            .collect();
        if text.len() <= slot.1 {
            slot.1 -= text.len();
            s.turn.pop_back();
        } else {
            let keep = String::from_utf16_lossy(&text[..text.len() - slot.1]);
            slot.1 = 0;
            last.data["text"] = json!(keep);
        }
    }
}

/// `LiveEventBus.Truncate`: at most `max` UTF-16 units, then "… (N more characters)" with the
/// count grouped by thousands (`N0`).
pub fn truncate(text: &str, max: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= max {
        return text.to_string();
    }
    let head = String::from_utf16_lossy(&units[..max]);
    format!(
        "{head}\n… ({} more characters)",
        group_thousands(units.len() - max)
    )
}

fn group_thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A finished transcript entry: kind is "user", "assistant", "tool" or "system".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveTranscriptItem {
    pub kind: String,
    pub text: Option<String>,
    pub tool_id: Option<String>,
    pub tool_name: Option<String>,
    pub args: Option<String>,
    pub result: Option<String>,
    pub is_error: bool,
}

/// One agent bar: the Lead or a helper, with the slot and model it runs on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveAgent {
    pub id: String,
    pub letter: String,
    pub label: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub status: String,
    pub progress: Option<f64>,
    pub note: Option<String>,
    pub activity: Option<String>,
    pub slot: Option<String>,
    pub model: Option<String>,
    pub is_lead: bool,
    pub requested_model: Option<String>,
    pub served_model: Option<String>,
    /// Why a helper runs on its model (`spawn`: set for it, `role`, `schedule`, `lead`:
    /// inherited from the Lead, `parent`, `default`); None for the Lead and bridges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_source: Option<String>,
    /// The question it waits on (ask_lead, BACKGROUND-AGENTS.md); None = none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    /// Who it waits on for that answer: "Lead" or "Agent B".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_on: Option<String>,
    /// Started with start_agent: it runs in the background and talks to its caller.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub background: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveSlotLease {
    pub owner: String,
    pub kind: String,
    pub label: String,
    pub slot: Option<String>,
    pub copy: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveSlots {
    pub total: i32,
    pub leases: Vec<LiveSlotLease>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LivePermission {
    pub id: String,
    pub tool: String,
    pub risk: String,
}

/// An ask_user question waiting in the web UI.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveQuestion {
    pub id: String,
    pub question: String,
    /// Each option as one line of text ("label — description"): what older web UIs show, and
    /// send back as the answer.
    pub options: Vec<String>,
    /// A short label for the question (a chip; may be empty).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub header: String,
    /// Several options may be chosen (the answer joins their labels with ", ").
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multi_select: bool,
    /// The options with their label and description apart, in the order of `options`
    /// (empty from older servers: the client falls back to `options`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<LiveChoice>,
}

/// One option of a [`LiveQuestion`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveChoice {
    pub label: String,
    /// What picking it means (may be empty).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

impl LiveQuestion {
    /// A question to ask (the broker gives it its id), with `options` made from `choices`.
    pub fn asking(
        question: &str,
        header: &str,
        multi_select: bool,
        choices: Vec<LiveChoice>,
    ) -> Self {
        let options = choices
            .iter()
            .map(|c| {
                if c.description.trim().is_empty() {
                    c.label.clone()
                } else {
                    format!("{} — {}", c.label, c.description.trim())
                }
            })
            .collect();
        Self {
            id: String::new(),
            question: question.to_string(),
            options,
            header: header.to_string(),
            multi_select,
            choices,
        }
    }

    /// The answer in the tool's terms: an older web UI sends the whole "label — description"
    /// line of the option it picked, which becomes that option's label; anything else (labels,
    /// typed text) stays as it is.
    pub fn answer_label(&self, answer: &str) -> String {
        match self.options.iter().position(|o| o == answer) {
            Some(i) => self
                .choices
                .get(i)
                .map_or_else(|| answer.to_string(), |c| c.label.clone()),
            None => answer.to_string(),
        }
    }
}

/// Log in first: run `login_command` in a terminal, then ask for the engine again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveEngineAuth {
    pub engine: String,
    pub message: String,
    pub login_command: String,
}

/// What asking for an engine (or profile, mode) did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveEngineResult {
    pub ok: bool,
    pub engine: String,
    pub message: Option<String>,
    pub auth: Option<LiveEngineAuth>,
}

/// The session's status line as the chat shows it: how full the context is, which model
/// answered the last request, and how the Lead works.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveStatus {
    /// Size of the next request: the server's last prompt size plus an estimate of what was
    /// added since (`exact`), else a chars-per-token estimate. 0 = not known (a bridge).
    pub context_tokens: i64,
    /// The window of the model serving (configured, lowered to what the server reports).
    /// 0 = not known.
    pub context_window: i64,
    /// `context_tokens` is based on the server's own count (plus newer messages).
    pub exact: bool,
    /// Estimated parts of `context_tokens`: the system prompt, the tool definitions, and the
    /// conversation (the rest).
    pub system_tokens: i64,
    pub tool_tokens: i64,
    pub history_tokens: i64,
    /// The prompt size the server reported for the last request, when it did.
    pub last_prompt_tokens: Option<i64>,
    /// Where auto-compaction starts (tokens), 0 when it is off.
    pub compact_at: i64,
    /// Compactions this session, and the last one (tokens before → after, UTC time).
    pub compactions: i64,
    pub last_compaction: Option<LiveCompaction>,
    /// The model id requests ask for (may be `auto` or a gateway alias).
    pub model: Option<String>,
    /// The model that answered the last request (the router's `x-served-model`), when known.
    pub served_model: Option<String>,
    /// "native", "pi", "claude", "codex".
    pub engine: String,
    /// The Lead's configured mode: auto, hands-on, orchestrator or peer (none for a bridge).
    pub mode: Option<String>,
    /// What the Lead chose for the current request in auto mode (`lead_mode`): delegate,
    /// hands-on or answer.
    pub lead_choice: Option<String>,
}

/// One compaction: tokens before and after, and when (UTC, ISO 8601).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveCompaction {
    pub before: i64,
    pub after: i64,
    pub at: String,
}

/// UTC now, ISO 8601 (as event times are written).
pub fn now_utc() -> String {
    now_iso()
}

/// Everything a newly connected client needs; live events with seq > `last_seq` follow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveSnapshot {
    pub session_id: Option<String>,
    pub title: Option<String>,
    pub working_directory: String,
    pub mode: String,
    pub model: Option<String>,
    pub busy: bool,
    pub queued: i32,
    pub last_seq: i64,
    pub history: Vec<LiveTranscriptItem>,
    pub current_turn: Vec<LiveEvent>,
    pub agents: Vec<LiveAgent>,
    pub slots: Option<LiveSlots>,
    pub pending_permissions: Vec<LivePermission>,
    pub engine: Option<String>,
    pub pending_questions: Option<Vec<LiveQuestion>>,
    /// The status line (context use, model, mode) as of the last update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<LiveStatus>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collecting(bus: &Arc<LiveEventBus>) -> (Subscription, Arc<Mutex<Vec<LiveEvent>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let sub = bus.subscribe(move |e| s2.lock().unwrap().push(e.clone()));
        (sub, seen)
    }

    #[test]
    fn a_retract_trims_the_replay_buffer_and_reaches_subscribers() {
        let bus = Arc::new(LiveEventBus::new());
        let (_sub, seen) = collecting(&bus);
        bus.publish_turn_start(0, "web");
        bus.publish_text(types::ASSISTANT_DELTA, "Earlier. ");
        bus.publish(types::NOTICE, json!({"level": "info", "text": "n"}));
        bus.publish_text(types::THINKING_DELTA, "hmm");
        bus.publish_text(types::ASSISTANT_DELTA, "Broken ");
        bus.publish_text(types::ASSISTANT_DELTA, "off");
        bus.publish_retract(10, 3);
        bus.publish_text(types::ASSISTANT_DELTA, "Whole");
        let turn = bus.current_turn_events();
        let kinds: Vec<&str> = turn.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(
            kinds,
            [
                types::TURN_START,
                types::ASSISTANT_DELTA,
                types::NOTICE,
                types::ASSISTANT_DELTA
            ]
        );
        assert_eq!(turn[1].data["text"], "Earlier. ");
        assert_eq!(turn[3].data["text"], "Whole");
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .any(|e| e.kind == types::ASSISTANT_RETRACT && e.data["assistant"] == 10)
        );
    }

    /// The replay buffer holds the phase the turn is in now, once, and a retract reaches the
    /// text on both sides of it.
    #[test]
    fn the_replay_keeps_one_phase_and_a_retract_passes_it() {
        let bus = Arc::new(LiveEventBus::new());
        let (_sub, _seen) = collecting(&bus);
        bus.publish_turn_start(0, "web");
        bus.publish(
            types::PHASE,
            json!({"phase": "thinking", "label": "Thinking"}),
        );
        bus.publish_text(types::THINKING_DELTA, "hmm");
        bus.publish(
            types::PHASE,
            json!({"phase": "writing", "label": "Writing the reply"}),
        );
        bus.publish_text(types::ASSISTANT_DELTA, "Broken");
        bus.publish(
            types::PHASE,
            json!({"phase": "retrying", "label": "Retrying"}),
        );
        bus.publish_retract(6, 3);
        let turn = bus.current_turn_events();
        let kinds: Vec<&str> = turn.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, [types::TURN_START, types::PHASE]);
        assert_eq!(turn[1].data["phase"], "retrying");
    }

    #[test]
    fn publish_is_a_no_op_without_subscribers() {
        let bus = Arc::new(LiveEventBus::new());
        bus.publish(types::NOTICE, json!({}));
        assert_eq!(bus.last_seq(), 0);
        assert!(!bus.is_active());
        assert!(bus.publish_tool_call("bash", "{}").is_none());
    }

    #[test]
    fn seq_rises_and_unsubscribe_deactivates() {
        let bus = Arc::new(LiveEventBus::new());
        let (sub, seen) = collecting(&bus);
        bus.publish(types::NOTICE, json!({"level": "info", "text": "a"}));
        bus.publish(types::NOTICE, json!({"level": "info", "text": "b"}));
        let seqs: Vec<i64> = seen.lock().unwrap().iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![1, 2]);
        drop(sub);
        assert!(!bus.is_active());
    }

    /// A thinking block's model rides on its first chunk and stays on the merged replay event,
    /// also when it is forwarded from a worker.
    #[test]
    fn a_thinking_blocks_model_survives_the_merge() {
        let bus = Arc::new(LiveEventBus::new());
        let (_sub, seen) = collecting(&bus);
        bus.publish_turn_start(0, "web");
        bus.publish_thinking("hm", Some("qwen4-35b-a3b"));
        bus.publish_thinking("mm", None);
        let turn = bus.current_turn_events();
        assert_eq!(turn.len(), 2);
        assert_eq!(turn[1].data["text"], "hmmm");
        assert_eq!(turn[1].data["model"], "qwen4-35b-a3b");
        let live = seen.lock().unwrap().clone();
        assert_eq!(live[1].data["model"], "qwen4-35b-a3b");
        assert!(
            live[2].data.get("model").is_none(),
            "later chunks are text only"
        );
        bus.publish_retract(0, 1);
        assert_eq!(bus.current_turn_events()[1].data["model"], "qwen4-35b-a3b");

        let fwd = Arc::new(LiveEventBus::new());
        let (_sub2, _) = collecting(&fwd);
        for e in &live {
            fwd.forward(e, 0);
        }
        let turn = fwd.current_turn_events();
        assert_eq!(turn.len(), 2);
        assert_eq!(turn[1].data["text"], "hmmm");
        assert_eq!(turn[1].data["model"], "qwen4-35b-a3b");
    }

    #[test]
    fn text_deltas_merge_in_the_turn_buffer() {
        let bus = Arc::new(LiveEventBus::new());
        let (_sub, seen) = collecting(&bus);
        bus.publish_turn_start(3, "tui");
        bus.publish_text(types::ASSISTANT_DELTA, "Hel");
        bus.publish_text(types::ASSISTANT_DELTA, "lo");
        bus.publish_text(types::THINKING_DELTA, "hm");
        bus.publish(types::AGENTS, json!({"agents": []}));
        let turn = bus.current_turn_events();
        assert_eq!(turn.len(), 3);
        assert_eq!(turn[1].data["text"], "Hello");
        assert_eq!(turn[1].seq, 3);
        assert_eq!(seen.lock().unwrap().len(), 5, "subscribers see every delta");
        let (_, seq, base, in_turn) = bus.capture_turn();
        assert_eq!((seq, base, in_turn), (5, 3, true));
        bus.publish_turn_end(10, 5, "success");
        assert!(!bus.in_turn());
    }

    #[test]
    fn turn_end_carries_a_reason_only_when_there_is_one() {
        let bus = Arc::new(LiveEventBus::new());
        let (_sub, seen) = collecting(&bus);
        bus.publish_turn_end(1, 0, "done");
        bus.publish_turn_end_with(1, 0, "error", Some(reasons::RATE_LIMITED));
        let seen = seen.lock().unwrap();
        assert!(seen[0].data.get("reason").is_none());
        assert_eq!(seen[1].data["outcome"], "error");
        assert_eq!(seen[1].data["reason"], "rateLimited");
    }

    #[test]
    fn tool_results_pair_with_the_oldest_open_call() {
        let bus = Arc::new(LiveEventBus::new());
        let (_sub, seen) = collecting(&bus);
        let a = bus.publish_tool_call("bash", "{}").unwrap();
        let b = bus.publish_tool_call("bash", "{}").unwrap();
        assert_eq!((a.as_str(), b.as_str()), ("t1", "t2"));
        bus.publish_tool_result("bash", "ok", false, Some(4));
        bus.publish_tool_result("read_file", "x", true, None);
        let seen = seen.lock().unwrap();
        assert_eq!(seen[2].data["id"], "t1");
        assert_eq!(seen[3].data["id"], Value::Null);
    }

    #[test]
    fn forward_keeps_order_and_skips_replays() {
        let bus = Arc::new(LiveEventBus::new());
        let (_sub, seen) = collecting(&bus);
        let ev = |seq, kind: &str| LiveEvent {
            seq,
            kind: kind.into(),
            at: String::new(),
            data: json!({}),
        };
        bus.forward(&ev(1, types::TURN_START), 10);
        bus.forward(&ev(1, types::NOTICE), 10);
        bus.forward(&ev(2, types::TURN_END), 10);
        assert_eq!(bus.last_seq(), 12);
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert!(!bus.in_turn());
        assert_eq!(bus.advance_to(5), 12);
        assert_eq!(bus.advance_to(20), 20);
    }

    #[test]
    fn truncate_counts_utf16_and_groups_thousands() {
        assert_eq!(truncate("abc", 5), "abc");
        let long = "x".repeat(1300);
        assert_eq!(
            truncate(&long, 100),
            format!("{}\n… (1,200 more characters)", "x".repeat(100))
        );
    }
}
