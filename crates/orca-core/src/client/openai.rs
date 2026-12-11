//! OpenAI-compatible chat client with SSE streaming (what `OpenAIClient` + `ExtraBodyChatClient`
//! + `ServedModelChatClient` + `ReasoningEchoChatClient` do together in C#).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde_json::{Value, json};

use super::f32_json;
use super::reconnect;
use super::served_models::{self, ServedModels};
use super::tool_images;
use super::types::{
    ChatMessage, ChatOptions, ChatResponse, StreamControl, StreamEvent, ToolCall, ToolCallDelta,
    Usage,
};

#[derive(Debug, thiserror::Error)]
pub enum ChatError {
    #[error("HTTP {status} from {url}: {body}")]
    Http {
        status: u16,
        url: String,
        body: String,
    },
    #[error("request to {url} failed: {source}")]
    Transport { url: String, source: reqwest::Error },
    #[error("no response from the server within {0:?}")]
    Timeout(Duration),
    #[error("the server sent no data for {0:?} while streaming")]
    IdleTimeout(Duration),
    #[error("invalid response from the server: {0}")]
    Protocol(String),
    #[error("no model configured: set lmStudio.models or pass a model")]
    NoModel,
    /// An error message the server gave some other way (the server error probe).
    #[error("{0}")]
    Server(String),
    /// The server could not be reached for the whole reconnect window
    /// (`ClientSettings::reconnect_window`): it is restarting or down.
    #[error(
        "The model server at {host} has not answered for {} s: it is restarting or down. Send the prompt again once it is back. (Last error: {last})",
        waited.as_secs()
    )]
    Unreachable {
        host: String,
        waited: Duration,
        last: String,
    },
    /// The stream broke after it had started (the connection dropped, a chunk could not be
    /// read). `partial` holds what arrived before, without tool calls: the C# client only
    /// surfaces those once the stream has ended.
    #[error("{message}")]
    Interrupted {
        message: String,
        partial: Box<ChatResponse>,
    },
}

impl ChatError {
    /// The HTTP status of a rejected request, if that is what this is.
    pub fn status(&self) -> Option<u16> {
        match self {
            ChatError::Http { status, .. } => Some(*status),
            _ => None,
        }
    }

    /// Why a turn that ended on this error ended, as the web client's `turnEnd` `reason`
    /// (`crate::live::reasons`): refused by the server (auth, rate limit, quota), no model,
    /// or the server failed.
    pub fn turn_reason(&self) -> &'static str {
        use crate::live::reasons;
        match self {
            ChatError::Http {
                status: 401 | 403, ..
            } => reasons::AUTH,
            ChatError::Http { status: 429, .. } => reasons::RATE_LIMITED,
            ChatError::Http { status: 402, .. } => reasons::QUOTA,
            ChatError::NoModel => reasons::NO_MODEL,
            ChatError::Unreachable { .. } => reasons::UNREACHABLE,
            _ => reasons::SERVER,
        }
    }
}

/// Settings for one OpenAI-compatible endpoint.
#[derive(Debug, Clone)]
pub struct ClientSettings {
    /// e.g. `http://localhost:1234/v1` (requests go to `{base_url}/chat/completions`).
    pub base_url: String,
    pub api_key: String,
    /// The model used when a request names none.
    pub default_model: Option<String>,
    /// Sent when neither the request nor `default_model` names one, instead of failing with
    /// [`ChatError::NoModel`]: "auto" on a router (its pick) for a client made before the
    /// router's model was known. Not a model choice: `default_model` stays None.
    pub fallback_model: Option<String>,
    /// Time allowed until the response headers arrive (`lmStudio.timeoutSeconds`).
    pub request_timeout: Duration,
    /// Longest gap between streamed chunks (`lmStudio.streamingTimeoutSeconds`).
    pub idle_timeout: Duration,
    /// Send each assistant turn's reasoning back as `reasoning_content` (preserve-thinking).
    pub echo_reasoning: bool,
    /// One more top-level body field (the `/uncensored` switch), added last and only when the
    /// request doesn't set it itself.
    pub session_field: Option<(String, Value)>,
    /// Asked per request that would carry `session_field`: whether this server gets it (not
    /// one identified as a kind that does not read it, nor one that refused it). `None` = always.
    pub uncensored_gate: Option<Arc<super::uncensored_gate::UncensoredGate>>,
    /// The request went straight to a model server (a slot copy), not through a gateway.
    pub direct: bool,
    /// Whether the server takes images (`lmStudio.vision`); `None` = ask the server once
    /// ([`super::tool_images::supports_vision`]).
    pub vision: Option<bool>,
    /// How long a request that cannot reach the server is sent again ([`super::reconnect`]);
    /// zero = fail at once (a slot copy, whose caller fails over to another copy).
    pub reconnect_window: Duration,
}

impl ClientSettings {
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        default_model: Option<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            api_key: api_key.into(),
            default_model,
            fallback_model: None,
            request_timeout: Duration::from_secs(120),
            idle_timeout: Duration::from_secs(120),
            echo_reasoning: false,
            session_field: None,
            uncensored_gate: None,
            direct: false,
            vision: None,
            reconnect_window: super::reconnect::DEFAULT_WINDOW,
        }
    }
}

#[derive(Clone)]
pub struct OpenAiClient {
    http: reqwest::Client,
    settings: ClientSettings,
    served: Arc<ServedModels>,
    /// Requests go here instead (sticky slots: the Lead's slot-pinned client).
    router: Option<Arc<dyn super::backend::ChatBackend>>,
}

impl OpenAiClient {
    pub fn new(settings: ClientSettings, served: Arc<ServedModels>) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(settings.request_timeout.min(Duration::from_secs(30)))
            .user_agent(concat!("openorca-rs/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("reqwest client builds with static settings");
        Self {
            http,
            settings,
            served,
            router: None,
        }
    }

    /// Route every request through `router` (e.g. the slot runtime's Lead client); the
    /// settings stay this client's (the model names the session sends).
    pub fn with_router(mut self, router: Arc<dyn super::backend::ChatBackend>) -> Self {
        self.router = Some(router);
        self
    }

    /// This client without its router: what the router itself falls back to.
    pub fn without_router(&self) -> Self {
        Self {
            router: None,
            ..self.clone()
        }
    }

    pub fn router(&self) -> Option<&Arc<dyn super::backend::ChatBackend>> {
        self.router.as_ref()
    }

    pub fn settings(&self) -> &ClientSettings {
        &self.settings
    }

    /// For switches the REPL changes between requests (`/uncensored`).
    pub fn settings_mut(&mut self) -> &mut ClientSettings {
        &mut self.settings
    }

    pub fn served_models(&self) -> &Arc<ServedModels> {
        &self.served
    }

    fn endpoint(&self) -> String {
        format!(
            "{}/chat/completions",
            self.settings.base_url.trim_end_matches('/')
        )
    }

    /// The JSON body for a request (public for tests and the cross-check harness).
    pub fn build_body(
        &self,
        messages: &[ChatMessage],
        options: &ChatOptions,
        stream: bool,
    ) -> Result<Value, ChatError> {
        self.build_body_with(
            messages,
            options,
            stream,
            self.settings.session_field.as_ref(),
            None,
        )
    }

    /// [`Self::build_body`] with the session field decided by the caller (the gate) and one
    /// request field to leave out (`drop`: the refused field, also when the request sets it).
    fn build_body_with(
        &self,
        messages: &[ChatMessage],
        options: &ChatOptions,
        stream: bool,
        session_field: Option<&(String, Value)>,
        drop: Option<&str>,
    ) -> Result<Value, ChatError> {
        let model = options
            .model
            .clone()
            .or_else(|| self.settings.default_model.clone())
            .or_else(|| self.settings.fallback_model.clone())
            .ok_or(ChatError::NoModel)?;
        // Key order as the OpenAI .NET SDK writes it (checked by the cross-check harness):
        // temperature, top_p, messages, max_completion_tokens, presence_penalty, stream,
        // stream_options, tools, tool_choice; the ExtraBodyChatClient fields; model.
        let mut body = serde_json::Map::new();
        if let Some(t) = options.temperature {
            body.insert("temperature".into(), f32_json(t));
        }
        if let Some(p) = options.top_p {
            body.insert("top_p".into(), f32_json(p));
        }
        let wire: Vec<Value> = messages
            .iter()
            .map(|m| m.to_wire(self.settings.echo_reasoning))
            .collect();
        body.insert("messages".into(), Value::Array(wire));
        // A request that names no model of its own (a sub-agent's: the C# orchestrator leaves
        // `ChatOptions.ModelId` unset) gets the client's model right after the messages.
        let early_model = options.model_from_client && options.model.is_none();
        if early_model {
            body.insert("model".into(), json!(model));
        }
        if let Some(n) = options.max_output_tokens {
            // The OpenAI .NET SDK (2.x) sends MaxOutputTokenCount as max_completion_tokens.
            body.insert("max_completion_tokens".into(), json!(n));
        }
        if let Some(p) = options.presence_penalty {
            body.insert("presence_penalty".into(), f32_json(p));
        }
        if stream {
            body.insert("stream".into(), json!(true));
            body.insert("stream_options".into(), json!({"include_usage": true}));
        }
        if !options.tools.is_empty() {
            body.insert(
                "tools".into(),
                Value::Array(options.tools.iter().map(|t| t.to_wire()).collect()),
            );
            body.insert("tool_choice".into(), json!("auto"));
        }
        // ExtraBodyChatClient: top_k first, then the additional properties in order, then the
        // session field last (only when the request doesn't set that key itself).
        if let Some(k) = options.top_k {
            body.insert("top_k".into(), json!(k));
        }
        for (k, v) in &options.additional {
            if drop != Some(k.as_str()) {
                body.insert(k.clone(), v.clone());
            }
        }
        if let Some((k, v)) = session_field
            && !options.additional.contains_key(k)
        {
            body.insert(k.clone(), v.clone());
        }
        // The SDK writes `model` after the patched extra-body fields.
        if !early_model {
            body.insert("model".into(), json!(model));
        }
        Ok(Value::Object(body))
    }

    /// Whether this server takes images now (`ToolImagesChatClient.SupportsVisionAsync`).
    async fn supports_vision(&self) -> bool {
        tool_images::supports_vision(
            &self.settings.base_url,
            Some(&self.settings.api_key),
            self.settings.vision,
        )
        .await
    }

    /// Non-streaming request. Images in the messages go as `ToolImagesChatClient` sends them
    /// ([`tool_images::rewrite`]); a server that refuses them gets the request once more
    /// without.
    pub async fn complete(
        &self,
        actor: &str,
        messages: &[ChatMessage],
        options: &ChatOptions,
    ) -> Result<ChatResponse, ChatError> {
        if let Some(router) = &self.router {
            return router.complete(actor, messages, options).await;
        }
        if !tool_images::has_images(messages) {
            return self.complete_once(actor, messages, options).await;
        }
        let with_images = self.supports_vision().await;
        match self
            .complete_once(actor, &tool_images::rewrite(messages, with_images), options)
            .await
        {
            Err(e) if with_images && tool_images::is_vision_refusal(&e) => {
                tool_images::mark_refused(&self.settings.base_url, self.settings.vision, &e);
            }
            other => return other,
        }
        self.complete_once(actor, &tool_images::rewrite(messages, false), options)
            .await
    }

    /// The session field for this request: none while off, or when the gate keeps it from this
    /// server (`ExtraBodyChatClient.SessionFieldAsync`).
    async fn session_field_for_request(&self) -> Option<(String, Value)> {
        let field = self.settings.session_field.clone()?;
        if let Some(gate) = &self.settings.uncensored_gate
            && !gate.allows().await
        {
            return None;
        }
        Some(field)
    }

    /// One request with the `/uncensored` safety net: a server that answers the field with a
    /// 400 gets the request once more without it, and never again.
    async fn complete_once(
        &self,
        actor: &str,
        messages: &[ChatMessage],
        options: &ChatOptions,
    ) -> Result<ChatResponse, ChatError> {
        let field = self.session_field_for_request().await;
        let (Some(field), Some(gate)) = (field.as_ref(), &self.settings.uncensored_gate) else {
            return self
                .complete_raw(actor, messages, options, field.as_ref(), None)
                .await;
        };
        match self
            .complete_raw(actor, messages, options, Some(field), None)
            .await
        {
            Err(e) if super::uncensored_gate::is_field_refusal(&e) => gate.mark_refused(&e),
            other => return other,
        }
        self.complete_raw(actor, messages, options, None, Some(&field.0))
            .await
    }

    async fn complete_raw(
        &self,
        actor: &str,
        messages: &[ChatMessage],
        options: &ChatOptions,
        session_field: Option<&(String, Value)>,
        drop: Option<&str>,
    ) -> Result<ChatResponse, ChatError> {
        let body = self.build_body_with(messages, options, false, session_field, drop)?;
        let requested = body["model"].as_str().map(str::to_string);
        let mut retry = Retry::default();
        let mut quiet = |_: Duration, _: String| {};
        let text = loop {
            self.served.begin(actor);
            let response = self
                .send_reconnecting(&body, &mut retry, &mut quiet)
                .await?;
            self.note_header(actor, &response);
            let url = self.endpoint();
            match tokio::time::timeout(self.settings.request_timeout, response.text())
                .await
                .map_err(|_| ChatError::Timeout(self.settings.request_timeout))?
            {
                Ok(text) => break text,
                // The connection broke while the answer was read: nothing was reported yet.
                Err(source) if reconnect::is_retryable_transport(&source) || source.is_body() => {
                    let e = ChatError::Transport { url, source };
                    self.wait_or_give_up(e, &mut retry, &mut quiet).await?;
                }
                Err(source) => return Err(ChatError::Transport { url, source }),
            }
        };
        let v: Value =
            serde_json::from_str(&text).map_err(|e| ChatError::Protocol(format!("{e}: {text}")))?;
        let mut out = ChatResponse {
            model: v["model"].as_str().map(str::to_string),
            ..ChatResponse::default()
        };
        let choice = &v["choices"][0];
        let msg = &choice["message"];
        out.text = msg["content"].as_str().unwrap_or_default().to_string();
        out.reasoning = msg["reasoning_content"]
            .as_str()
            .or(msg["reasoning"].as_str())
            .unwrap_or_default()
            .to_string();
        out.finish_reason = choice["finish_reason"].as_str().map(str::to_string);
        if let Some(calls) = msg["tool_calls"].as_array() {
            for c in calls {
                out.tool_calls.push(ToolCall {
                    id: c["id"].as_str().unwrap_or_default().to_string(),
                    name: c["function"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    arguments: c["function"]["arguments"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                });
            }
        }
        out.usage = parse_usage(&v["usage"]);
        out.usage_reported = v["usage"].is_object();
        out.timings = super::usage::ServerTimings::from_value(&v["timings"]);
        let served = self.served.complete(
            actor,
            requested.as_deref(),
            out.model.as_deref(),
            self.settings.direct,
        );
        out.served_model = served.served;
        Ok(out)
    }

    /// Streaming request: `on_event` sees text, reasoning and tool-call starts as they arrive;
    /// the assembled response is returned at the end.
    pub async fn stream(
        &self,
        actor: &str,
        messages: &[ChatMessage],
        options: &ChatOptions,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> Result<ChatResponse, ChatError> {
        let mut control = |e: StreamEvent| {
            on_event(e);
            StreamControl::Continue
        };
        self.stream_with_control(actor, messages, options, &mut control)
            .await
    }

    /// [`Self::stream`] with a stop hook: when `on_event` returns [`StreamControl::Stop`] the
    /// stream is dropped (ending the request) and the response so far comes back with
    /// `stopped` set. An error after the stream started is [`ChatError::Interrupted`] with the
    /// partial response; an idle gap stays [`ChatError::IdleTimeout`].
    pub async fn stream_with_control(
        &self,
        actor: &str,
        messages: &[ChatMessage],
        options: &ChatOptions,
        on_event: &mut (dyn FnMut(StreamEvent) -> StreamControl + Send),
    ) -> Result<ChatResponse, ChatError> {
        self.stream_observed(actor, messages, options, on_event, None)
            .await
    }

    /// [`Self::stream_with_control`] that also hands every raw tool-call fragment to
    /// `on_tool_delta` as it arrives (the early read-only tool runs: the C# client's raw
    /// `StreamingChatCompletionUpdate.ToolCallUpdates`), before the update's other events.
    /// A routed client (slots) passes no fragments: its calls then start at the stream's end.
    pub async fn stream_observed(
        &self,
        actor: &str,
        messages: &[ChatMessage],
        options: &ChatOptions,
        on_event: &mut (dyn FnMut(StreamEvent) -> StreamControl + Send),
        mut on_tool_delta: Option<&mut (dyn FnMut(&ToolCallDelta) + Send)>,
    ) -> Result<ChatResponse, ChatError> {
        if let Some(router) = &self.router {
            return router
                .stream_with_control(actor, messages, options, on_event)
                .await;
        }
        if !tool_images::has_images(messages) {
            return self
                .stream_once(actor, messages, options, on_event, on_tool_delta)
                .await;
        }
        let with_images = self.supports_vision().await;
        match self
            .stream_once(
                actor,
                &tool_images::rewrite(messages, with_images),
                options,
                on_event,
                on_tool_delta
                    .as_mut()
                    .map(|f| &mut **f as &mut (dyn FnMut(&ToolCallDelta) + Send)),
            )
            .await
        {
            // The refusal is the answer to the request itself: nothing has streamed yet.
            Err(e) if with_images && tool_images::is_vision_refusal(&e) => {
                tool_images::mark_refused(&self.settings.base_url, self.settings.vision, &e);
            }
            other => return other,
        }
        self.stream_once(
            actor,
            &tool_images::rewrite(messages, false),
            options,
            on_event,
            on_tool_delta,
        )
        .await
    }

    /// [`Self::complete_once`] for a stream: the refusal is the answer to the request itself,
    /// so nothing has streamed when it comes.
    async fn stream_once(
        &self,
        actor: &str,
        messages: &[ChatMessage],
        options: &ChatOptions,
        on_event: &mut (dyn FnMut(StreamEvent) -> StreamControl + Send),
        mut on_tool_delta: Option<&mut (dyn FnMut(&ToolCallDelta) + Send)>,
    ) -> Result<ChatResponse, ChatError> {
        let field = self.session_field_for_request().await;
        let (Some(field), Some(gate)) = (field.as_ref(), &self.settings.uncensored_gate) else {
            return self
                .stream_raw(
                    actor,
                    messages,
                    options,
                    on_event,
                    on_tool_delta,
                    field.as_ref(),
                    None,
                )
                .await;
        };
        match self
            .stream_raw(
                actor,
                messages,
                options,
                on_event,
                on_tool_delta
                    .as_mut()
                    .map(|f| &mut **f as &mut (dyn FnMut(&ToolCallDelta) + Send)),
                Some(field),
                None,
            )
            .await
        {
            Err(e) if super::uncensored_gate::is_field_refusal(&e) => gate.mark_refused(&e),
            other => return other,
        }
        self.stream_raw(
            actor,
            messages,
            options,
            on_event,
            on_tool_delta,
            None,
            Some(&field.0),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn stream_raw(
        &self,
        actor: &str,
        messages: &[ChatMessage],
        options: &ChatOptions,
        on_event: &mut (dyn FnMut(StreamEvent) -> StreamControl + Send),
        mut on_tool_delta: Option<&mut (dyn FnMut(&ToolCallDelta) + Send)>,
        session_field: Option<&(String, Value)>,
        drop: Option<&str>,
    ) -> Result<ChatResponse, ChatError> {
        let body = self.build_body_with(messages, options, true, session_field, drop)?;
        let requested = body["model"].as_str().map(str::to_string);
        let mut retry = Retry::default();
        loop {
            let delivered = AtomicBool::new(false);
            let broke = AtomicBool::new(false);
            let result = self
                .stream_attempt(
                    actor,
                    &body,
                    requested.as_deref(),
                    on_event,
                    on_tool_delta
                        .as_mut()
                        .map(|f| &mut **f as &mut (dyn FnMut(&ToolCallDelta) + Send)),
                    (&delivered, &broke),
                    &mut retry,
                )
                .await;
            match result {
                // The stream broke before anything of the reply was reported: send it again
                // (reconnect.rs). A stream that broke mid-reply is the agent loop's to retry.
                Err(e @ ChatError::Interrupted { .. })
                    if broke.load(Ordering::SeqCst) && !delivered.load(Ordering::SeqCst) =>
                {
                    let mut notify = |waited: Duration, status: String| {
                        on_event(StreamEvent::Reconnecting { waited, status });
                    };
                    self.wait_or_give_up(e, &mut retry, &mut notify).await?;
                }
                other => return other,
            }
        }
    }

    /// One attempt of [`Self::stream_raw`]: the request (sent again while the server cannot be
    /// reached), then its stream. `flags`: (anything of the reply was reported, the connection
    /// broke: not an error the server sent).
    #[allow(clippy::too_many_arguments)]
    async fn stream_attempt(
        &self,
        actor: &str,
        body: &Value,
        requested: Option<&str>,
        on_event: &mut (dyn FnMut(StreamEvent) -> StreamControl + Send),
        on_tool_delta: Option<&mut (dyn FnMut(&ToolCallDelta) + Send)>,
        flags: (&AtomicBool, &AtomicBool),
        retry: &mut Retry,
    ) -> Result<ChatResponse, ChatError> {
        let (delivered, broke) = flags;
        self.served.begin(actor);
        let response = {
            let mut notify = |waited: Duration, status: String| {
                on_event(StreamEvent::Reconnecting { waited, status });
            };
            self.send_reconnecting(body, retry, &mut notify).await?
        };
        self.note_header(actor, &response);
        // The server took the request: the engine reads the prompt before the first token
        // (the agent fills in the prompt's size).
        on_event(StreamEvent::Phase(
            crate::live::phase::TurnPhase::ReadingPrompt {
                model: requested.map(str::to_string),
                prompt_tokens: None,
            },
        ));
        let mut seen = |e: StreamEvent| -> StreamControl {
            // (A phase is where the request is, not a piece of the reply.)
            if !matches!(
                e,
                StreamEvent::UpdateEnd { .. } | StreamEvent::Usage(_) | StreamEvent::Phase(_)
            ) {
                delivered.store(true, Ordering::SeqCst);
            }
            on_event(e)
        };
        let mut tool_delta = on_tool_delta.map(|f| {
            move |d: &ToolCallDelta| {
                delivered.store(true, Ordering::SeqCst);
                f(d)
            }
        });
        let mut on_tool_delta = tool_delta
            .as_mut()
            .map(|f| f as &mut (dyn FnMut(&ToolCallDelta) + Send));

        let idle = self.settings.idle_timeout;
        let mut bytes = response.bytes_stream();
        let mut parser = SseParser::default();
        let mut acc = Accumulator::default();
        let mut served_done = false;
        let mut stopped = false;
        let mut failure: Option<String> = None;

        'outer: loop {
            let next = tokio::time::timeout(idle, bytes.next())
                .await
                .map_err(|_| ChatError::IdleTimeout(idle))?;
            let Some(chunk) = next else { break };
            let chunk = match chunk {
                Ok(c) => c,
                Err(e) => {
                    broke.store(true, Ordering::SeqCst);
                    // No URL in the message: C# shows the transport's own words, and a port
                    // number must not look like a status code to the retry classifier.
                    failure = Some(format!(
                        "The response ended prematurely: {}",
                        error_chain(&e.without_url())
                    ));
                    break;
                }
            };
            for data in parser.push(&chunk) {
                if data.trim() == "[DONE]" {
                    break 'outer;
                }
                match acc.apply_observed(&data, &mut seen, on_tool_delta.as_deref_mut()) {
                    Ok(StreamControl::Continue) => {}
                    Ok(StreamControl::Stop) => {
                        stopped = true;
                        break 'outer;
                    }
                    Err(e) => {
                        failure = Some(e.to_string());
                        break 'outer;
                    }
                }
                if !served_done && acc.model.is_some() {
                    served_done = true;
                    self.served.complete(
                        actor,
                        requested,
                        acc.model.as_deref(),
                        self.settings.direct,
                    );
                }
            }
        }
        if !stopped && failure.is_none() {
            for data in parser.finish() {
                if data.trim() == "[DONE]" {
                    continue;
                }
                match acc.apply_observed(&data, &mut seen, on_tool_delta.as_deref_mut()) {
                    Ok(StreamControl::Continue) => {}
                    Ok(StreamControl::Stop) => {
                        stopped = true;
                        break;
                    }
                    Err(e) => {
                        failure = Some(e.to_string());
                        break;
                    }
                }
            }
        }
        // Dropping the byte stream closes the connection, which ends a stopped request.
        std::mem::drop(bytes);
        let served = if served_done {
            self.served.for_actor(actor).and_then(|s| s.served)
        } else {
            self.served
                .complete(actor, requested, None, self.settings.direct)
                .served
        };
        if let Some(message) = failure {
            let mut partial = acc.finish(false);
            partial.served_model = served;
            return Err(ChatError::Interrupted {
                message,
                partial: Box::new(partial),
            });
        }
        // A stopped stream never ended: like the C# client, its tool calls are not surfaced.
        let mut out = acc.finish(!stopped);
        out.stopped = stopped;
        out.served_model = served;
        Ok(out)
    }

    /// [`Self::send`], sent again while the failure means the server is not there right now
    /// ([`reconnect`]) and the reconnect window lasts. `notify` sees each status line.
    async fn send_reconnecting(
        &self,
        body: &Value,
        retry: &mut Retry,
        notify: &mut (dyn FnMut(Duration, String) + Send),
    ) -> Result<reqwest::Response, ChatError> {
        loop {
            match self.send(body).await {
                Ok(r) => {
                    if retry.attempt > 0 {
                        tracing::info!(
                            "Model server answering again after {:.1}s ({} retries)",
                            retry.waited().as_secs_f64(),
                            retry.attempt
                        );
                    }
                    return Ok(r);
                }
                Err(e) if is_retryable(&e) => self.wait_or_give_up(e, retry, notify).await?,
                Err(e) => return Err(e),
            }
        }
    }

    /// After a failure worth retrying: wait for the next attempt, or give up with `e` (no
    /// reconnect window: a slot copy) or [`ChatError::Unreachable`] once the window is over.
    async fn wait_or_give_up(
        &self,
        e: ChatError,
        retry: &mut Retry,
        notify: &mut (dyn FnMut(Duration, String) + Send),
    ) -> Result<(), ChatError> {
        let window = self.settings.reconnect_window;
        if window.is_zero() {
            return Err(e);
        }
        let first = *retry.first_failure.get_or_insert_with(Instant::now);
        let waited = first.elapsed();
        let delay = reconnect::backoff(retry.attempt);
        if waited + delay > window {
            tracing::warn!(
                "Model server unreachable for {:.0}s, giving up: {}",
                waited.as_secs_f64(),
                short_error(&e)
            );
            return Err(ChatError::Unreachable {
                host: reconnect::host_of(&self.settings.base_url).to_string(),
                waited,
                last: short_error(&e),
            });
        }
        tracing::warn!(
            "Model server not answering (retry {} in {:.1}s, {:.1}s so far): {}",
            retry.attempt + 1,
            delay.as_secs_f64(),
            waited.as_secs_f64(),
            short_error(&e)
        );
        // The first retry, then about every 30 s.
        if retry.attempt.is_multiple_of(6) {
            notify(
                waited,
                reconnect::status_line(retry.attempt == 0, waited, window),
            );
        }
        retry.attempt += 1;
        tokio::time::sleep(delay).await;
        Ok(())
    }

    async fn send(&self, body: &Value) -> Result<reqwest::Response, ChatError> {
        let url = self.endpoint();
        let mut req = self
            .http
            .post(&url)
            .bearer_auth(&self.settings.api_key)
            .json(body);
        // The user chose to wait for a card (the router's `model_busy`): queue, don't fail.
        // A request that is not streamed has no headers until the card is free and loaded.
        let mut limit = self.settings.request_timeout;
        if super::model_busy::waiting() {
            req = req.header(super::model_busy::WAIT_HEADER, "1");
            limit = limit.max(Duration::from_secs(1800));
        }
        let response = tokio::time::timeout(limit, req.send())
            .await
            .map_err(|_| ChatError::Timeout(limit))?
            .map_err(|source| ChatError::Transport {
                url: url.clone(),
                source,
            })?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(ChatError::Http {
                status: status.as_u16(),
                url,
                body,
            });
        }
        Ok(response)
    }

    fn note_header(&self, actor: &str, response: &reqwest::Response) {
        for name in served_models::HEADERS {
            if let Some(v) = response.headers().get(name).and_then(|v| v.to_str().ok())
                && let Some(served) = served_models::clean(Some(v))
            {
                self.served.note_header(actor, &served);
                return;
            }
        }
    }
}

/// Retries of one request while the server cannot be reached ([`reconnect`]).
#[derive(Default)]
struct Retry {
    first_failure: Option<Instant>,
    attempt: u32,
}

impl Retry {
    fn waited(&self) -> Duration {
        self.first_failure.map(|t| t.elapsed()).unwrap_or_default()
    }
}

/// Whether a failed send means the server is not there right now ([`reconnect`]).
fn is_retryable(e: &ChatError) -> bool {
    match e {
        ChatError::Transport { source, .. } => reconnect::is_retryable_transport(source),
        ChatError::Http { status, body, .. } => reconnect::is_retryable_status(*status, body),
        _ => false,
    }
}

/// A failure in a few words, without the URL (for the log and [`ChatError::Unreachable`]).
fn short_error(e: &ChatError) -> String {
    match e {
        ChatError::Transport { source, .. } => {
            let text = error_chain(source);
            match source.url() {
                Some(u) => text.replace(&format!(" for url ({u})"), ""),
                None => text,
            }
        }
        ChatError::Http { status, .. } => format!("HTTP {status}"),
        other => other.to_string(),
    }
}

/// An error with its sources, ": "-joined.
fn error_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(s) = cur {
        let text = s.to_string();
        if !out.contains(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        cur = s.source();
    }
    out
}

fn parse_usage(u: &Value) -> Usage {
    Usage {
        prompt_tokens: u["prompt_tokens"].as_i64(),
        completion_tokens: u["completion_tokens"].as_i64(),
        cached_tokens: u["prompt_tokens_details"]["cached_tokens"].as_i64(),
        reasoning_tokens: u["completion_tokens_details"]["reasoning_tokens"].as_i64(),
        cache_creation_tokens: None,
    }
}

/// Server-sent events: collects `data:` lines and yields each event's data at a blank line.
#[derive(Default)]
pub struct SseParser {
    buf: Vec<u8>,
    data: Vec<String>,
}

impl SseParser {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(bytes);
        let mut events = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line).into_owned();
            self.line(&line, &mut events);
        }
        events
    }

    fn line(&mut self, line: &str, events: &mut Vec<String>) {
        if line.is_empty() {
            if !self.data.is_empty() {
                events.push(self.data.join("\n"));
                self.data.clear();
            }
        } else if let Some(rest) = line.strip_prefix("data:") {
            self.data
                .push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
        }
        // Comments (":"), "event:", "id:" and "retry:" lines carry nothing we use.
    }

    /// The stream ended: whatever is left (a last event without its blank line).
    pub fn finish(&mut self) -> Vec<String> {
        let mut events = Vec::new();
        if !self.buf.is_empty() {
            let rest = String::from_utf8_lossy(&std::mem::take(&mut self.buf)).into_owned();
            self.line(rest.trim_end_matches('\r'), &mut events);
        }
        if !self.data.is_empty() {
            events.push(self.data.join("\n"));
            self.data.clear();
        }
        events
    }
}

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    arguments: String,
}

/// Assembles streamed chunks into a [`ChatResponse`]; tool calls are keyed by their index.
#[derive(Default)]
struct Accumulator {
    text: String,
    reasoning: String,
    calls: BTreeMap<usize, PartialCall>,
    finish_reason: Option<String>,
    usage: Usage,
    usage_reported: bool,
    timings: Option<super::usage::ServerTimings>,
    model: Option<String>,
    leading_empty_part: bool,
    content_items: usize,
    text_parts: usize,
    updates: usize,
}

impl Accumulator {
    /// Apply one SSE data chunk; the events go to `on_event`, ending with
    /// [`StreamEvent::UpdateEnd`]. Stops early when `on_event` says so.
    #[cfg(test)]
    fn apply(
        &mut self,
        data: &str,
        on_event: &mut (dyn FnMut(StreamEvent) -> StreamControl + Send),
    ) -> Result<StreamControl, ChatError> {
        self.apply_observed(data, on_event, None)
    }

    /// [`Self::apply`] that also reports each raw tool-call fragment to `on_tool_delta`.
    fn apply_observed<'d>(
        &mut self,
        data: &str,
        on_event: &mut (dyn FnMut(StreamEvent) -> StreamControl + Send),
        on_tool_delta: Option<&mut (dyn FnMut(&ToolCallDelta) + Send + 'd)>,
    ) -> Result<StreamControl, ChatError> {
        let v: Value =
            serde_json::from_str(data).map_err(|e| ChatError::Protocol(format!("{e}: {data}")))?;
        if let Some(err) = v.get("error") {
            return Err(ChatError::Protocol(format!("error in stream: {err}")));
        }
        // Sothoth's notes while the request waits for its model (a card is switching, none is
        // free yet) are where the request is, not reasoning of the reply.
        if v["id"].as_str() == Some(crate::live::phase::ROUTER_NOTE_ID) {
            let delta = &v["choices"][0]["delta"];
            let text = delta["reasoning_content"]
                .as_str()
                .or(delta["reasoning"].as_str())
                .unwrap_or_default();
            let phase = crate::live::phase::TurnPhase::from_router_note(&v, text, None);
            return Ok(on_event(StreamEvent::Phase(phase)));
        }
        self.updates += 1;
        let mut stop = false;
        let mut emit = |e: StreamEvent| {
            if on_event(e) == StreamControl::Stop {
                stop = true;
            }
        };
        if self.model.is_none()
            && let Some(m) = v["model"].as_str().filter(|m| !m.is_empty())
        {
            self.model = Some(m.to_string());
        }
        // RequestStats: the timings ride next to the usage (any chunk's win over earlier ones).
        if let Some(t) = super::usage::ServerTimings::from_value(&v["timings"]) {
            self.timings = Some(t);
        }
        // Microsoft.Extensions.AI reports an update's text and reasoning before its usage.
        let mut tool_call_delta = false;
        if let Some(choice) = v["choices"].as_array().and_then(|c| c.first()) {
            if let Some(observe) = on_tool_delta
                && let Some(calls) = choice["delta"]["tool_calls"].as_array()
            {
                for (pos, c) in calls.iter().enumerate() {
                    observe(&ToolCallDelta {
                        index: c["index"].as_u64().map(|i| i as usize).unwrap_or(pos),
                        id: c["id"].as_str().map(str::to_string),
                        name: c["function"]["name"].as_str().map(str::to_string),
                        arguments: c["function"]["arguments"].as_str().map(str::to_string),
                    });
                }
            }
            tool_call_delta = self.apply_choice(choice, &mut emit);
        }
        if v.get("usage").is_some_and(|u| u.is_object()) {
            let usage = parse_usage(&v["usage"]);
            self.usage = usage;
            self.usage_reported = true;
            self.content_items += 1;
            emit(StreamEvent::Usage(usage));
        }
        emit(StreamEvent::UpdateEnd { tool_call_delta });
        Ok(if stop {
            StreamControl::Stop
        } else {
            StreamControl::Continue
        })
    }

    /// One choice's delta; true when it carried a tool-call fragment.
    fn apply_choice(&mut self, choice: &Value, emit: &mut dyn FnMut(StreamEvent)) -> bool {
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.finish_reason = Some(reason.to_string());
        }
        let delta = &choice["delta"];
        let reasoning = delta["reasoning_content"]
            .as_str()
            .or(delta["reasoning"].as_str());
        if let Some(r) = reasoning.filter(|r| !r.is_empty()) {
            self.reasoning.push_str(r);
            self.content_items += 1;
            emit(StreamEvent::Reasoning(r.to_string()));
        }
        if delta["content"].as_str() == Some("") && self.text.is_empty() {
            self.leading_empty_part = true;
        }
        // Every content string is a text item in the C# client, an empty one too.
        if let Some(t) = delta["content"].as_str() {
            self.text.push_str(t);
            self.content_items += 1;
            self.text_parts += 1;
            emit(StreamEvent::Text(t.to_string()));
        }
        let mut tool_call_delta = false;
        if let Some(calls) = delta["tool_calls"].as_array() {
            tool_call_delta = !calls.is_empty();
            for (pos, c) in calls.iter().enumerate() {
                let index = c["index"].as_u64().map(|i| i as usize).unwrap_or(pos);
                let entry = self.calls.entry(index).or_default();
                if let Some(id) = c["id"].as_str().filter(|s| !s.is_empty()) {
                    entry.id = id.to_string();
                }
                if let Some(name) = c["function"]["name"].as_str().filter(|s| !s.is_empty()) {
                    let first = entry.name.is_empty();
                    entry.name.push_str(name);
                    if first {
                        emit(StreamEvent::ToolCallStarted {
                            index,
                            name: name.to_string(),
                        });
                    }
                }
                if let Some(args) = c["function"]["arguments"].as_str() {
                    entry.arguments.push_str(args);
                }
            }
        }
        tool_call_delta
    }

    /// The assembled response. Tool calls only when the stream `completed` (the C# client
    /// surfaces them once it has seen the end of the stream).
    fn finish(self, completed: bool) -> ChatResponse {
        let tool_calls: Vec<ToolCall> = self
            .calls
            .into_iter()
            .filter(|(_, c)| completed && !c.name.is_empty())
            .map(|(i, c)| ToolCall {
                id: if c.id.is_empty() {
                    format!("call_{i}")
                } else {
                    c.id
                },
                name: c.name,
                arguments: c.arguments,
            })
            .collect();
        ChatResponse {
            text: self.text,
            reasoning: self.reasoning,
            reasoning_signature: None,
            content_items: self.content_items + tool_calls.len(),
            tool_calls,
            finish_reason: self.finish_reason,
            usage: self.usage,
            usage_reported: self.usage_reported,
            timings: self.timings,
            model: self.model,
            served_model: None,
            leading_empty_part: self.leading_empty_part,
            empty_first_part: false,
            text_parts: self.text_parts,
            updates: self.updates,
            stopped: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_parser_handles_split_chunks_and_crlf() {
        let mut p = SseParser::default();
        assert!(p.push(b"data: {\"a\"").is_empty());
        let ev = p.push(b":1}\r\n\r\ndata: [DONE]\n\n");
        assert_eq!(ev, vec!["{\"a\":1}".to_string(), "[DONE]".to_string()]);
        assert!(p.push(b": keep-alive\n\n").is_empty());
        p.push(b"data: tail");
        assert_eq!(p.finish(), vec!["tail".to_string()]);
    }

    #[test]
    fn accumulator_joins_tool_call_fragments_by_index() {
        let mut acc = Accumulator::default();
        let mut events = Vec::new();
        let mut sink = |e: StreamEvent| {
            events.push(e);
            StreamControl::Continue
        };
        for d in [
            r#"{"model":"m","choices":[{"index":0,"delta":{"reasoning_content":"think"}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"b","function":{"name":"glob","arguments":"{\"pat"}}]}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"read_file","arguments":"{}"}}]}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"function":{"arguments":"tern\":\"*\"}"}}]}}]}"#,
            r#"{"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":8}}}"#,
        ] {
            acc.apply(d, &mut sink).unwrap();
        }
        let r = acc.finish(true);
        assert_eq!(r.reasoning, "think");
        assert_eq!(r.tool_calls.len(), 2);
        assert_eq!(r.tool_calls[0].name, "read_file");
        assert_eq!(r.tool_calls[1].arguments, r#"{"pattern":"*"}"#);
        assert_eq!(r.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(r.usage.cached_tokens, Some(8));
        assert_eq!(r.model.as_deref(), Some("m"));
        assert!(events.contains(&StreamEvent::ToolCallStarted {
            index: 1,
            name: "glob".into()
        }));
    }

    /// Sothoth's on-demand notes are where the request is, not reasoning of the reply.
    #[test]
    fn router_notes_become_phases_and_leave_the_reply_alone() {
        use crate::live::phase::TurnPhase;
        let mut acc = Accumulator::default();
        let mut events = Vec::new();
        let mut sink = |e: StreamEvent| {
            events.push(e);
            StreamControl::Continue
        };
        for d in [
            r#"{"id":"chatcmpl-ondemand","object":"chat.completion.chunk","model":"flash-next","choices":[{"index":0,"delta":{"role":"assistant","reasoning_content":"Switching card A to flash-next…\n"},"finish_reason":null}]}"#,
            r#"{"id":"chatcmpl-ondemand","model":"flash-next","choices":[{"index":0,"delta":{"reasoning_content":"flash-next is live on card A after 63 s.\n\n"}}]}"#,
            r#"{"id":"chatcmpl-1","model":"served-id","choices":[{"index":0,"delta":{"content":"Hi"}}]}"#,
        ] {
            acc.apply(d, &mut sink).unwrap();
        }
        let r = acc.finish(true);
        assert_eq!(r.reasoning, "");
        assert_eq!(r.text, "Hi");
        assert_eq!(r.updates, 1);
        assert_eq!(r.model.as_deref(), Some("served-id"));
        assert_eq!(
            events[..2],
            [
                StreamEvent::Phase(TurnPhase::Loading {
                    model: "flash-next".into(),
                    card: Some("A".into())
                }),
                StreamEvent::Phase(TurnPhase::ReadingPrompt {
                    model: Some("flash-next".into()),
                    prompt_tokens: None
                }),
            ]
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, StreamEvent::Reasoning(_)))
        );
    }
}
