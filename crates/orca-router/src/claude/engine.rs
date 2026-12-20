//! The Claude engine's sessions: one `claude -p` per request, stream-json both ways.
//!
//! - **Pool:** at most `maxSessions` CLIs at once, the rest queue up to `queueSeconds` (then
//!   429 + Retry-After). Processes are spawned on demand and end with their request; none is
//!   kept idle, so a large limit costs nothing until it is used (crate::subscription).
//! - **Plain model:** `--tools ""` (Claude Code's own tools off), `--permission-mode dontAsk`,
//!   `--safe-mode` (none of the operator's CLAUDE.md, hooks, plugins or MCP servers), the
//!   caller's system prompt from a file in place of Claude Code's, no session persistence, an
//!   empty working directory. `ANTHROPIC_API_KEY` / `ANTHROPIC_AUTH_TOKEN` are removed from the
//!   CLI's environment so it always uses the subscription login (or `oauthTokenFile`).
//! - **Client tools:** offered to Claude as an in-process MCP server over the CLI's control
//!   protocol (`--mcp-config` with `"type": "sdk"`): Claude sees the real JSON schemas and
//!   answers with real tool_use blocks, which become OpenAI tool_calls. The CLI is stopped at
//!   the end of that message, before it would call the tool, so the client runs it.
//! - **Cancellation:** the CLI is killed when the client goes away (the answer's receiver is
//!   dropped), at the timeout, and when the answer is complete.
//! - **Rate limits:** a rejected request marks the subscription limited until its reset;
//!   requests then wait up to `rateLimitWaitSeconds` for it, else get 429 + Retry-After.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc;

use super::convert::{self, Out, Prepared, TOOL_SERVER, Translator};
use super::{ClaudeConfig, Outcome, error_response, failed};
use crate::config::Snapshot;
use crate::state::AppState;
use crate::subscription::{self, Labels, Permit, TempFile, now_unix, write_private};

/// Engine state kept across config reloads (in `Extensions`).
pub type Engine = subscription::Engine;

fn pick(st: &AppState) -> &subscription::Engine {
    &st.ext.claude
}

static LABELS: Labels = Labels {
    what: "the Claude CLI",
    sub: "Claude",
    key: "claude",
};

/// Run one chat (see [`super::send`]).
pub async fn send(
    st: &Arc<AppState>,
    snap: &Snapshot,
    _card: &str,
    body: &Map<String, Value>,
) -> Outcome {
    let cfg = &snap.config.claude;
    let eng = &st.ext.claude;
    let p = match convert::prepare(body) {
        Ok(p) => p,
        Err(e) => return Ok(error_response(400, &e, "invalid_request_error", None)),
    };
    let deadline = Instant::now() + Duration::from_secs(cfg.timeout_seconds.max(1));
    // the session task owns the slot from here (released when its CLI has stopped)
    let owned = match subscription::admit(
        st,
        pick,
        &LABELS,
        cfg.rate_limit_wait_seconds,
        cfg.max_sessions,
        cfg.queue_seconds,
    )
    .await
    {
        Ok(p) => p,
        Err(o) => return *o,
    };

    let id = eng.next_id();
    let (tx, rx) = mpsc::channel::<Out>(256);
    let model_slot = Arc::new(Mutex::new(None::<String>));
    let session = match Session::spawn(cfg, &p, &id) {
        Ok(s) => s,
        Err(e) => {
            eng.failed.fetch_add(1, Ordering::Relaxed);
            tracing::warn!("claude: could not start `{}`: {e}", cfg.command);
            let msg = format!("could not start the Claude CLI ({}): {e}", cfg.command);
            return failed(
                format!("claude: {e}"),
                Some(error_response(503, &msg, "no_upstream", None)),
            );
        }
    };
    eng.started.fetch_add(1, Ordering::Relaxed);
    tokio::spawn(session.run(tx, deadline, owned, model_slot.clone()));
    subscription::respond(
        st,
        pick,
        &LABELS,
        rx,
        p.stream,
        p.include_usage,
        id,
        model_slot,
        &p.model,
    )
    .await
}

/// The engine's directory: `work/` (the CLI's empty cwd) and `prompts/` (system prompt files).
fn base_dir(cfg: &ClaudeConfig) -> PathBuf {
    cfg.work_dir
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("abhoth-claude"))
}

/// The CLI's arguments for a request (no secrets: the token goes in the environment).
pub fn cli_args(cfg: &ClaudeConfig, p: &Prepared, prompt_file: &Path) -> Vec<String> {
    let mut a: Vec<String> = [
        "-p",
        "--output-format",
        "stream-json",
        "--input-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--no-session-persistence",
        "--permission-mode",
        "dontAsk",
        "--tools",
        "",
        "--disable-slash-commands",
        "--strict-mcp-config",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if cfg.safe_mode {
        a.push("--safe-mode".into());
    }
    a.push("--model".into());
    a.push(p.model.clone());
    a.push("--system-prompt-file".into());
    a.push(prompt_file.to_string_lossy().into_owned());
    if let Some(e) = &p.effort {
        a.push("--effort".into());
        a.push(e.clone());
    }
    a.push("--mcp-config".into());
    if p.tools.is_empty() {
        a.push(json!({"mcpServers": {}}).to_string());
    } else {
        a.push(
            json!({"mcpServers": {TOOL_SERVER: {"type": "sdk", "name": TOOL_SERVER}}}).to_string(),
        );
        a.push("--allowedTools".into());
        a.push(format!("mcp__{TOOL_SERVER}"));
    }
    a.extend(cfg.extra_args.iter().cloned());
    a
}

struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    tools: Vec<Value>,
    stderr: Arc<Mutex<String>>,
    token: Option<String>,
    /// Control handshake and the user turn, written when the session runs.
    pending: Option<String>,
    _prompt: TempFile,
}

impl Session {
    fn spawn(cfg: &ClaudeConfig, p: &Prepared, id: &str) -> std::io::Result<Session> {
        let base = base_dir(cfg);
        let work = base.join("work");
        let prompts = base.join("prompts");
        std::fs::create_dir_all(&work)?;
        std::fs::create_dir_all(&prompts)?;
        let prompt_path = prompts.join(format!("{id}.txt"));
        let system = p
            .system
            .clone()
            .unwrap_or_else(|| cfg.default_system_prompt.clone());
        write_private(&prompt_path, &system)?;
        let prompt = TempFile(prompt_path);

        let token = match cfg.oauth_token_file.as_deref() {
            Some(f) => {
                let t = std::fs::read_to_string(f).map_err(|e| {
                    std::io::Error::new(e.kind(), format!("oauthTokenFile {f}: {e}"))
                })?;
                Some(t.trim().to_string()).filter(|t| !t.is_empty())
            }
            None => None,
        };

        let mut cmd = Command::new(&cfg.command);
        cmd.args(cli_args(cfg, p, &prompt.0))
            .current_dir(&work)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            // the subscription, never an API key that happens to be in the router's env
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_AUTH_TOKEN")
            // not a nested Claude Code session (when the router runs under one)
            .env_remove("CLAUDECODE")
            .env_remove("CLAUDE_CODE_ENTRYPOINT")
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
        if let Some(n) = p.max_tokens {
            cmd.env("CLAUDE_CODE_MAX_OUTPUT_TOKENS", n.to_string());
        }
        if let Some(t) = &token {
            cmd.env("CLAUDE_CODE_OAUTH_TOKEN", t);
        }
        if let Some(h) = cfg.home.as_deref().filter(|h| !h.is_empty()) {
            std::fs::create_dir_all(h)
                .map_err(|e| std::io::Error::new(e.kind(), format!("home {h}: {e}")))?;
            // HOME alone decides where the CLI keeps its files
            cmd.env("HOME", h).env_remove("CLAUDE_CONFIG_DIR");
        }
        #[cfg(windows)]
        {
            // no console window per request
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take();
        let stderr = Arc::new(Mutex::new(String::new()));
        if let Some(err) = child.stderr.take() {
            subscription::capture_stderr(err, stderr.clone());
        }
        let mut s = Session {
            child,
            stdin,
            tools: p.tools.clone(),
            stderr,
            token,
            pending: None,
            _prompt: prompt,
        };
        // what goes in first: the control handshake (only with client tools: their MCP server
        // lives on this side of the control protocol), then the one user turn
        let mut input = String::new();
        if !s.tools.is_empty() {
            input.push_str(
                &json!({"type": "control_request", "request_id": "init",
                        "request": {"subtype": "initialize", "hooks": null}})
                .to_string(),
            );
            input.push('\n');
        }
        input.push_str(
            &json!({"type": "user", "session_id": "",
                    "message": {"role": "user", "content": p.content},
                    "parent_tool_use_id": null})
            .to_string(),
        );
        input.push('\n');
        s.pending = Some(input);
        Ok(s)
    }

    /// Drive the CLI to the end of the answer, passing events to `tx`; then stop it.
    async fn run(
        mut self,
        tx: mpsc::Sender<Out>,
        deadline: Instant,
        _permit: Permit,
        model: Arc<Mutex<Option<String>>>,
    ) {
        let Some(stdout) = self.child.stdout.take() else {
            let _ = self.child.start_kill();
            return;
        };
        let mut lines = BufReader::new(stdout).lines();
        if let Some(mut w) = self.stdin.take() {
            let input = self.pending.take().unwrap_or_default();
            if w.write_all(input.as_bytes()).await.is_ok() && w.flush().await.is_ok() {
                // with client tools stdin stays open for the MCP replies; without, EOF now
                // tells the CLI there is nothing more to come
                if !self.tools.is_empty() {
                    self.stdin = Some(w);
                }
            }
        }
        let mut tr = Translator::default();
        'read: loop {
            tokio::select! {
                _ = tx.closed() => break 'read, // the client went away
                _ = tokio::time::sleep_until(deadline.into()) => {
                    let _ = tx.send(Out::Error {
                        status: 504,
                        kind: "timeout".into(),
                        message: "the Claude CLI did not finish in time".into(),
                    }).await;
                    break 'read;
                }
                line = lines.next_line() => match line {
                    Ok(Some(l)) => {
                        let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
                        if v.get("type").and_then(Value::as_str) == Some("control_request") {
                            self.control(&v).await;
                            continue;
                        }
                        let outs = tr.push(&v, now_unix());
                        if let Some(m) = &tr.model {
                            *model.lock().unwrap() = Some(m.clone());
                        }
                        for o in outs {
                            if tx.send(o).await.is_err() {
                                break 'read;
                            }
                        }
                        if tr.done() {
                            break 'read;
                        }
                    }
                    _ => {
                        let status =
                            tokio::time::timeout(Duration::from_secs(5), self.child.wait()).await;
                        let code = match status {
                            Ok(Ok(s)) => s.to_string(),
                            _ => "still running".into(),
                        };
                        let err = self.stderr_tail();
                        let msg = if err.is_empty() {
                            format!("the Claude CLI ended ({code}) without an answer")
                        } else {
                            format!("the Claude CLI ended ({code}) without an answer: {err}")
                        };
                        let _ = tx.send(tr.exit_error(&msg, now_unix())).await;
                        break 'read;
                    }
                }
            }
        }
        drop(self.stdin.take());
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(5), self.child.wait()).await;
    }

    /// The CLI's stderr tail, one line, with the token (if any) removed.
    fn stderr_tail(&self) -> String {
        subscription::one_line_tail(&self.stderr.lock().unwrap(), self.token.as_deref())
    }

    /// Answer a control request from the CLI (the client tools' MCP server; nothing else).
    async fn control(&mut self, v: &Value) {
        let rid = v.get("request_id").cloned().unwrap_or(Value::Null);
        let req = v.get("request").unwrap_or(&Value::Null);
        let resp = match req.get("subtype").and_then(Value::as_str).unwrap_or("") {
            "mcp_message" => {
                let reply = mcp_reply(&self.tools, req.get("message").unwrap_or(&Value::Null));
                json!({"subtype": "success", "request_id": rid,
                       "response": {"mcp_response": reply}})
            }
            // never expected (the tools are allowed up front); the client runs tools, not us
            "can_use_tool" => json!({"subtype": "success", "request_id": rid,
                "response": {"behavior": "deny", "message": "the client runs this tool"}}),
            other => json!({"subtype": "error", "request_id": rid,
                "error": format!("not supported here: {other}")}),
        };
        if let Some(w) = self.stdin.as_mut() {
            let line = format!(
                "{}\n",
                json!({"type": "control_response", "response": resp})
            );
            let _ = w.write_all(line.as_bytes()).await;
            let _ = w.flush().await;
        }
    }
}

/// The client tools' MCP server (JSON-RPC in, JSON-RPC out). A `tools/call` is answered with a
/// placeholder: the session is stopped at the end of the message that asked for it, so Claude
/// never reads it; the client runs the tool and sends the result in its next request.
pub fn mcp_reply(tools: &[Value], msg: &Value) -> Value {
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let result = match method {
        "initialize" => json!({
            "protocolVersion": msg
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "abhoth-client-tools", "version": "1.0.0"},
        }),
        m if m.starts_with("notifications/") => json!({}),
        "tools/list" => json!({"tools": tools}),
        "tools/call" => json!({"content": [{"type": "text",
            "text": "This tool runs on the client; its result arrives with the next request."}]}),
        _ => {
            return json!({"jsonrpc": "2.0", "id": id,
                          "error": {"code": -32601, "message": format!("method not found: {method}")}});
        }
    };
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}
