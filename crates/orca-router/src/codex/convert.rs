//! OpenAI chat <-> `codex app-server`: the request side ([`prepare`]: base instructions, the
//! one user turn as Codex input items, client tools as dynamic tools, effort) and the answer
//! side ([`Translator`]: app-server notifications and tool-call requests to the Claude
//! engine's [`Out`] events, which crate::subscription turns into OpenAI answers).
//!
//! Like the Claude CLI, a Codex thread takes user turns only, so a conversation with history
//! goes as one turn holding a transcript of it (the Claude engine's [`claude::convert`]
//! builds it; its Anthropic blocks become Codex `text` and `image` items here).

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use crate::claude::convert::{self as claude, Out, Usage};

/// The reasoning efforts passed to Codex (`reasoning_effort`; which a model takes is Codex's
/// business: an unknown one fails the turn with its message).
const EFFORTS: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];

/// A chat request made ready for Codex.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    /// The route's served id: a Codex model, or [`super::DEFAULT_MODEL`].
    pub model: String,
    /// The caller's system and developer messages; None = the engine's default.
    pub system: Option<String>,
    /// The one user turn: Codex `UserInput` items (`text`, `image`).
    pub input: Vec<Value>,
    /// Codex dynamic tool specs (`type`, `name`, `description`, `inputSchema`).
    pub tools: Vec<Value>,
    /// `effort` on `turn/start`.
    pub effort: Option<String>,
    pub stream: bool,
    pub include_usage: bool,
}

impl Prepared {
    /// The model for `thread/start` (None = Codex's default).
    pub fn codex_model(&self) -> Option<&str> {
        Some(self.model.as_str()).filter(|m| !m.is_empty() && *m != super::DEFAULT_MODEL)
    }
}

/// Check and convert an OpenAI chat body. `Err` = a 400 for the caller.
pub fn prepare(body: &Map<String, Value>) -> Result<Prepared, String> {
    let mut b = body.clone();
    let effort = match b.remove("reasoning_effort") {
        None | Some(Value::Null) => None,
        Some(Value::String(e)) if e.is_empty() => None,
        Some(Value::String(e)) if EFFORTS.contains(&e.as_str()) => Some(e),
        Some(e) => {
            return Err(format!(
                "reasoning_effort {e} is not supported on this route ({})",
                EFFORTS.join(", ")
            ));
        }
    };
    let p = claude::prepare(&b)?;
    let input = p.content.iter().map(input_item).collect::<Result<_, _>>()?;
    let tools = p
        .tools
        .into_iter()
        .map(|t| {
            json!({
                "type": "function",
                "name": t["name"],
                "description": t["description"],
                "inputSchema": t["inputSchema"],
            })
        })
        .collect();
    Ok(Prepared {
        model: p.model,
        system: p.system,
        input,
        tools,
        effort,
        stream: p.stream,
        include_usage: p.include_usage,
    })
}

/// An Anthropic content block (from the shared request conversion) as a Codex input item.
fn input_item(b: &Value) -> Result<Value, String> {
    match b.get("type").and_then(Value::as_str).unwrap_or("") {
        "text" => Ok(json!({"type": "text",
            "text": b.get("text").and_then(Value::as_str).unwrap_or(""),
            "text_elements": []})),
        "image" => {
            let s = b.get("source").unwrap_or(&Value::Null);
            let url = match s.get("type").and_then(Value::as_str) {
                Some("base64") => format!(
                    "data:{};base64,{}",
                    s.get("media_type").and_then(Value::as_str).unwrap_or(""),
                    s.get("data").and_then(Value::as_str).unwrap_or("")
                ),
                _ => s
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            };
            Ok(json!({"type": "image", "url": url}))
        }
        t => Err(format!("content `{t}` is not supported on this route")),
    }
}

/// `thread/start` params for a request: a plain model, not an agent. Codex's own tools are
/// off (`disable` features, web search, MCP servers, project docs); what is left of them
/// asks for approval, which the engine declines, inside a read-only sandbox on `cwd` (an
/// empty directory). The caller's system prompt replaces Codex's base instructions.
pub fn thread_params(
    p: &Prepared,
    cwd: &str,
    system: &str,
    disable: &[String],
    extra: &Map<String, Value>,
) -> Value {
    let mut config = Map::new();
    for f in disable {
        config.insert(format!("features.{f}"), json!(false));
    }
    config.insert("web_search".into(), json!("disabled"));
    config.insert("mcp_servers".into(), json!({}));
    config.insert("project_doc_max_bytes".into(), json!(0));
    config.insert("tools.view_image".into(), json!(false));
    for (k, v) in extra {
        config.insert(k.clone(), v.clone());
    }
    let mut t = Map::new();
    t.insert("cwd".into(), json!(cwd));
    if let Some(m) = p.codex_model() {
        t.insert("model".into(), json!(m));
    }
    t.insert("approvalPolicy".into(), json!("untrusted"));
    t.insert("sandbox".into(), json!("read-only"));
    t.insert("ephemeral".into(), json!(true));
    t.insert("baseInstructions".into(), json!(system));
    t.insert("config".into(), Value::Object(config));
    t.insert("serviceName".into(), json!("abhoth"));
    if !p.tools.is_empty() {
        t.insert("dynamicTools".into(), json!(p.tools));
    }
    Value::Object(t)
}

/// `turn/start` params: the one user turn.
pub fn turn_params(p: &Prepared, thread_id: &str) -> Value {
    let mut t = json!({"threadId": thread_id, "input": p.input});
    if let Some(e) = &p.effort {
        t["effort"] = json!(e);
    }
    t
}

/// The answer to a server request Codex makes outside a tool call: every approval is
/// declined (the client's tools are the only ones meant to run), questions get no answers.
pub fn refuse(method: &str) -> Result<Value, String> {
    match method {
        "item/commandExecution/requestApproval"
        | "item/fileChange/requestApproval"
        | "item/permissions/requestApproval" => Ok(json!({"decision": "decline"})),
        "execCommandApproval" | "applyPatchApproval" => Ok(json!({"decision": "denied"})),
        "item/tool/requestUserInput" => Ok(json!({"answers": {}})),
        m => Err(format!("not supported by Abhoth's Codex engine: {m}")),
    }
}

/// Item types that are Codex's own tools (off; logged if one shows up anyway).
const OWN_TOOL_ITEMS: &[&str] = &[
    "commandExecution",
    "fileChange",
    "mcpToolCall",
    "webSearch",
    "imageView",
    "imageGeneration",
    "collabAgentToolCall",
];

/// App-server messages in, [`Out`] events out.
#[derive(Debug, Default)]
pub struct Translator {
    /// The model Codex runs (`thread/start`'s answer, `model/rerouted`).
    pub model: Option<String>,
    /// Codex's own tool items seen (they are off; each was declined or harmless).
    pub own_tools: Vec<String>,
    tools: usize,
    text_item: Option<String>,
    delta_items: HashSet<String>,
    usage: Usage,
    /// When the exhausted rate-limit window resets (Unix seconds).
    resets_at: Option<u64>,
    done: bool,
}

impl Translator {
    pub fn done(&self) -> bool {
        self.done
    }

    /// Tool calls passed on so far.
    pub fn tool_calls(&self) -> usize {
        self.tools
    }

    /// One notification (a message with `method` and no `id`). `now` = Unix seconds.
    pub fn push(&mut self, v: &Value, now: u64) -> Vec<Out> {
        let mut out = Vec::new();
        if self.done {
            return out;
        }
        let p = v.get("params").unwrap_or(&Value::Null);
        let s = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("");
        match v.get("method").and_then(Value::as_str).unwrap_or("") {
            "item/agentMessage/delta" => {
                let item = s("itemId").to_string();
                self.delta_items.insert(item.clone());
                self.text(item, s("delta"), &mut out);
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                let d = s("delta");
                if !d.is_empty() {
                    out.push(Out::Reasoning(d.to_string()));
                }
            }
            "item/started" => {
                let t = p
                    .pointer("/item/type")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if OWN_TOOL_ITEMS.contains(&t) {
                    self.own_tools.push(t.to_string());
                }
            }
            "item/completed" => {
                // a message that came whole, without deltas
                let item = p.get("item").unwrap_or(&Value::Null);
                if item.get("type").and_then(Value::as_str) == Some("agentMessage") {
                    let id = item.get("id").and_then(Value::as_str).unwrap_or("");
                    if !self.delta_items.contains(id) {
                        let t = item.get("text").and_then(Value::as_str).unwrap_or("");
                        self.text(id.to_string(), t, &mut out);
                    }
                }
            }
            "thread/tokenUsage/updated" => {
                if let Some(t) = p.pointer("/tokenUsage/total") {
                    let n = |k: &str| t.get(k).and_then(Value::as_u64).unwrap_or(0);
                    let cached = n("cachedInputTokens");
                    self.usage = Usage {
                        input: n("inputTokens").saturating_sub(cached),
                        cache_creation: 0,
                        cache_read: cached,
                        output: n("outputTokens"),
                    };
                }
            }
            "account/rateLimits/updated" => {
                let rl = p.get("rateLimits").unwrap_or(&Value::Null);
                for w in ["primary", "secondary"] {
                    let Some(w) = rl.get(w).filter(|w| w.is_object()) else {
                        continue;
                    };
                    let used = w.get("usedPercent").and_then(Value::as_f64).unwrap_or(0.0);
                    if let (true, Some(at)) =
                        (used >= 100.0, w.get("resetsAt").and_then(Value::as_u64))
                    {
                        self.resets_at = Some(self.resets_at.map_or(at, |r| r.max(at)));
                    }
                }
            }
            "model/rerouted" => {
                if let Some(m) = p.get("toModel").and_then(Value::as_str) {
                    self.model = Some(m.to_string());
                }
            }
            "error" => {
                if !p.get("willRetry").and_then(Value::as_bool).unwrap_or(false) {
                    out.push(self.turn_error(p.get("error").unwrap_or(&Value::Null), now));
                }
            }
            "turn/completed" => {
                let turn = p.get("turn").unwrap_or(&Value::Null);
                match turn.get("status").and_then(Value::as_str).unwrap_or("") {
                    "failed" => {
                        out.push(self.turn_error(turn.get("error").unwrap_or(&Value::Null), now))
                    }
                    "interrupted" => out.push(Out::Error {
                        status: 502,
                        kind: "upstream_error".into(),
                        message: "the Codex turn was interrupted".into(),
                    }),
                    _ => out.push(Out::Finish {
                        reason: if self.tools > 0 { "tool_calls" } else { "stop" }.into(),
                        usage: self.usage,
                    }),
                }
            }
            _ => {}
        }
        if out.iter().any(Out::is_end) {
            self.done = true;
        }
        out
    }

    fn text(&mut self, item: String, t: &str, out: &mut Vec<Out>) {
        if t.is_empty() {
            return;
        }
        // a second message in the turn starts a new paragraph
        match &self.text_item {
            Some(prev) if *prev != item => out.push(Out::Text(format!("\n\n{t}"))),
            _ => out.push(Out::Text(t.to_string())),
        }
        self.text_item = Some(item);
    }

    /// `item/tool/call`: Codex calls a client tool. It becomes an OpenAI tool call; the
    /// answer ends once no more calls come ([`Self::finish_tools`]) and the client runs them.
    pub fn tool_call(&mut self, params: &Value) -> Vec<Out> {
        if self.done {
            return Vec::new();
        }
        let index = self.tools;
        self.tools += 1;
        let s = |k: &str| {
            params
                .get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let args = match params.get("arguments") {
            None | Some(Value::Null) => "{}".to_string(),
            Some(Value::String(a)) => a.clone(),
            Some(a) => a.to_string(),
        };
        vec![
            Out::ToolStart {
                index,
                id: s("callId"),
                name: s("tool"),
            },
            Out::ToolArgs { index, json: args },
        ]
    }

    /// The end of an answer that asks for tool calls.
    pub fn finish_tools(&mut self) -> Vec<Out> {
        if self.done || self.tools == 0 {
            return Vec::new();
        }
        self.done = true;
        vec![Out::Finish {
            reason: "tool_calls".into(),
            usage: self.usage,
        }]
    }

    /// A JSON-RPC error answer to one of the engine's requests (`thread/start`, ...).
    pub fn rpc_error(&mut self, what: &str, err: &Value, now: u64) -> Out {
        self.done = true;
        let m = err
            .get("message")
            .and_then(Value::as_str)
            .map_or_else(|| err.to_string(), str::to_string);
        self.failure(None, &format!("Codex refused {what}: {m}"), now)
    }

    /// The CLI ended without an answer: its message (stderr) classified like a turn error.
    pub fn exit_error(&mut self, text: &str, now: u64) -> Out {
        self.done = true;
        self.failure(None, text, now)
    }

    fn turn_error(&self, e: &Value, now: u64) -> Out {
        let mut text = e
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if let Some(d) = e.get("additionalDetails").and_then(Value::as_str)
            && !d.is_empty()
        {
            text.push_str(&format!(" ({d})"));
        }
        if text.is_empty() {
            text = "the Codex turn failed".into();
        }
        // `"usageLimitExceeded"` or `{"httpConnectionFailed": {...}}`
        let info = match e.get("codexErrorInfo") {
            Some(Value::String(s)) => Some(s.clone()),
            Some(Value::Object(o)) => o.keys().next().cloned(),
            _ => None,
        };
        self.failure(info.as_deref(), &text, now)
    }

    /// An error as [`Out`]: rate limits apart, then auth and overload (503: another card may
    /// take it), the caller's own mistakes (400) and the rest (502).
    fn failure(&self, info: Option<&str>, text: &str, now: u64) -> Out {
        let lower = text.to_lowercase();
        let rate = matches!(info, Some("usageLimitExceeded" | "rateLimitExceeded"))
            || (info.is_none()
                && [
                    "usage limit",
                    "rate limit",
                    "hit your limit",
                    "too many requests",
                    " 429",
                ]
                .iter()
                .any(|p| lower.contains(p)));
        if rate {
            return Out::RateLimited {
                retry_after: self.resets_at.map(|t| t.saturating_sub(now).max(1)),
                message: text.to_string(),
            };
        }
        let auth = info == Some("unauthorized")
            || (info.is_none()
                && [
                    "not logged in",
                    "codex login",
                    "unauthorized",
                    "401",
                    "403",
                    "refresh token",
                ]
                .iter()
                .any(|p| lower.contains(p)));
        if auth {
            return Out::Error {
                status: 503,
                kind: "upstream_auth_error".into(),
                message: format!("Codex is not logged in or its login was refused: {text}"),
            };
        }
        match info {
            Some("contextWindowExceeded") => Out::Error {
                status: 400,
                kind: "context_length_exceeded".into(),
                message: text.to_string(),
            },
            Some("badRequest") => Out::Error {
                status: 400,
                kind: "invalid_request_error".into(),
                message: text.to_string(),
            },
            Some(
                "serverOverloaded"
                | "internalServerError"
                | "policyCapacityUnavailable"
                | "flexUnavailable"
                | "httpConnectionFailed"
                | "responseStreamConnectionFailed"
                | "responseStreamDisconnected"
                | "responseTooManyFailedAttempts",
            ) => Out::Error {
                status: 503,
                kind: "upstream_error".into(),
                message: text.to_string(),
            },
            _ => Out::Error {
                status: if info.is_none()
                    && ["overloaded", " 500", " 502", " 503"]
                        .iter()
                        .any(|p| lower.contains(p))
                {
                    503
                } else {
                    502
                },
                kind: "upstream_error".into(),
                message: text.to_string(),
            },
        }
    }
}
