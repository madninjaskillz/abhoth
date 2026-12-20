//! The Codex engine's sessions: one `codex app-server` per request, JSON-RPC over stdio.
//!
//! - **Pool:** as the Claude engine's (crate::subscription): at most `maxSessions` at once,
//!   the rest queue up to `queueSeconds`, processes are spawned per request, none kept idle.
//! - **Login:** the operator's ChatGPT subscription, from `auth.json` in `CODEX_HOME`
//!   (`codexHome`). `OPENAI_API_KEY` / `CODEX_API_KEY` are removed from the CLI's environment
//!   so it never bills an API key. `account/read` is checked first: not logged in is a 503
//!   before any turn starts.
//! - **Plain model:** an ephemeral thread (nothing saved), the caller's system prompt as its
//!   base instructions, Codex's own tools off (features, web search, MCP servers), approval
//!   policy `untrusted` with every approval declined, a read-only sandbox, an empty working
//!   directory.
//! - **Client tools:** Codex dynamic tools. Codex calls one with an `item/tool/call` request;
//!   it becomes an OpenAI tool call and, once no further call follows within
//!   [`TOOL_SETTLE`], the answer ends with `finish_reason: "tool_calls"` and the CLI is
//!   stopped without answering: the client runs the tools and sends the results next time.
//! - **Cancellation:** the CLI is killed when the client goes away, at the timeout, and when
//!   the answer is complete.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;

use super::CodexConfig;
use super::convert::{self, Prepared, Translator};
use crate::claude::convert::Out;
use crate::claude::{Outcome, error_response, failed};
use crate::config::Snapshot;
use crate::state::AppState;
use crate::subscription::{self, Labels, Permit, now_unix};

/// Engine state kept across config reloads (in `Extensions`).
pub type Engine = subscription::Engine;

/// After a tool call, how long further calls of the same answer may take to arrive.
pub const TOOL_SETTLE: Duration = Duration::from_millis(300);

/// Environment variables never passed on: API keys (the subscription only) and the markers a
/// Codex that started the router sets for its shells.
const STRIPPED_ENV: &[&str] = &[
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "CODEX_THREAD_ID",
    "CODEX_SANDBOX",
    "CODEX_SANDBOX_NETWORK_DISABLED",
];

fn pick(st: &AppState) -> &subscription::Engine {
    &st.ext.codex
}

static LABELS: Labels = Labels {
    what: "the Codex CLI",
    sub: "Codex",
    key: "codex",
};

/// Run one chat (see [`super::send`]).
pub async fn send(
    st: &Arc<AppState>,
    snap: &Snapshot,
    _card: &str,
    body: &Map<String, Value>,
) -> Outcome {
    let cfg = &snap.config.codex;
    let eng = &st.ext.codex;
    let p = match convert::prepare(body) {
        Ok(p) => p,
        Err(e) => return Ok(error_response(400, &e, "invalid_request_error", None)),
    };
    let deadline = Instant::now() + Duration::from_secs(cfg.timeout_seconds.max(1));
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
    let session = match Session::spawn(cfg, &p) {
        Ok(s) => s,
        Err(e) => {
            eng.failed.fetch_add(1, Ordering::Relaxed);
            tracing::warn!("codex: could not start `{}`: {e}", cfg.command);
            let msg = format!("could not start the Codex CLI ({}): {e}", cfg.command);
            return failed(
                format!("codex: {e}"),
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

/// The engine's directory; the CLI runs in its empty `work/`.
fn base_dir(cfg: &CodexConfig) -> PathBuf {
    cfg.work_dir
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("abhoth-codex"))
}

/// The CLI's arguments (the rest of the setup goes over JSON-RPC).
pub fn cli_args(cfg: &CodexConfig) -> Vec<String> {
    let mut a = vec!["app-server".to_string()];
    a.extend(cfg.extra_args.iter().cloned());
    a
}

/// How a session ended early.
enum Stop {
    /// The client went away, or the answer is complete.
    Quiet,
    /// Tell the client this, then stop.
    Say(Out),
}

struct Session {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    stderr: Arc<Mutex<String>>,
    p: Prepared,
    cwd: String,
    system: String,
    disable: Vec<String>,
    config: Map<String, Value>,
    home: Option<String>,
    ids: i64,
}

impl Session {
    fn spawn(cfg: &CodexConfig, p: &Prepared) -> std::io::Result<Session> {
        let work = base_dir(cfg).join("work");
        std::fs::create_dir_all(&work)?;
        let mut cmd = Command::new(&cfg.command);
        cmd.args(cli_args(cfg))
            .current_dir(&work)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for k in STRIPPED_ENV {
            cmd.env_remove(k);
        }
        let home = cfg.codex_home.clone().filter(|h| !h.is_empty());
        if let Some(h) = &home {
            std::fs::create_dir_all(h)
                .map_err(|e| std::io::Error::new(e.kind(), format!("codexHome {h}: {e}")))?;
            cmd.env("CODEX_HOME", h);
        }
        #[cfg(windows)]
        {
            // no console window per request
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("no stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("no stdout"))?;
        let stderr = Arc::new(Mutex::new(String::new()));
        if let Some(err) = child.stderr.take() {
            subscription::capture_stderr(err, stderr.clone());
        }
        Ok(Session {
            child,
            stdin,
            lines: BufReader::new(stdout).lines(),
            stderr,
            p: p.clone(),
            cwd: work.to_string_lossy().into_owned(),
            system: p
                .system
                .clone()
                .unwrap_or_else(|| cfg.default_system_prompt.clone()),
            disable: cfg.disable_features.clone(),
            config: cfg.config.clone(),
            home,
            ids: 0,
        })
    }

    async fn write(&mut self, v: Value) -> Result<(), Stop> {
        let line = format!("{v}\n");
        match self.stdin.write_all(line.as_bytes()).await {
            Ok(()) => {
                let _ = self.stdin.flush().await;
                Ok(())
            }
            Err(_) => Err(self.exited().await),
        }
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<i64, Stop> {
        self.ids += 1;
        let id = self.ids;
        self.write(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        Ok(id)
    }

    /// The CLI's stdout ended: why, from its exit status and stderr.
    async fn exited(&mut self) -> Stop {
        let status = tokio::time::timeout(Duration::from_secs(5), self.child.wait()).await;
        let code = match status {
            Ok(Ok(s)) => s.to_string(),
            _ => "still running".into(),
        };
        let err = subscription::one_line_tail(&self.stderr.lock().unwrap(), None);
        let msg = if err.is_empty() {
            format!("the Codex CLI ended ({code}) without an answer")
        } else {
            format!("the Codex CLI ended ({code}) without an answer: {err}")
        };
        Stop::Say(Translator::default().exit_error(&msg, now_unix()))
    }

    /// The next message, or why to stop (the client left, the deadline, the CLI ended).
    async fn next(
        &mut self,
        tx: &mpsc::Sender<Out>,
        deadline: Instant,
        settle: Option<Instant>,
    ) -> Result<Option<Value>, Stop> {
        loop {
            let settle_at = settle.unwrap_or(deadline);
            tokio::select! {
                _ = tx.closed() => return Err(Stop::Quiet),
                _ = tokio::time::sleep_until(deadline.into()) => {
                    return Err(Stop::Say(Out::Error {
                        status: 504,
                        kind: "timeout".into(),
                        message: "the Codex CLI did not finish in time".into(),
                    }));
                }
                _ = tokio::time::sleep_until(settle_at.into()), if settle.is_some() => {
                    return Ok(None);
                }
                line = self.lines.next_line() => match line {
                    Ok(Some(l)) => {
                        if let Ok(v) = serde_json::from_str::<Value>(&l) {
                            return Ok(Some(v));
                        }
                    }
                    _ => return Err(self.exited().await),
                }
            }
        }
    }

    /// Answer a server request that is not a client tool call (approvals: declined).
    async fn answer(&mut self, v: &Value) -> Result<(), Stop> {
        let id = v.get("id").cloned().unwrap_or(Value::Null);
        let method = v.get("method").and_then(Value::as_str).unwrap_or("");
        let reply = match convert::refuse(method) {
            Ok(r) => {
                if method.contains("Approval") {
                    tracing::warn!("codex: declined {method} (Codex's own tools are off)");
                }
                json!({"jsonrpc": "2.0", "id": id, "result": r})
            }
            Err(e) => json!({"jsonrpc": "2.0", "id": id,
                             "error": {"code": -32601, "message": e}}),
        };
        self.write(reply).await
    }

    /// A request whose answer the session waits for, answering what Codex asks meanwhile.
    async fn call(
        &mut self,
        tx: &mpsc::Sender<Out>,
        deadline: Instant,
        tr: &mut Translator,
        method: &str,
        params: Value,
    ) -> Result<Value, Stop> {
        let id = self.request(method, params).await?;
        loop {
            let Some(v) = self.next(tx, deadline, None).await? else {
                continue;
            };
            if v.get("method").is_some() {
                if v.get("id").is_some() {
                    self.answer(&v).await?;
                }
                continue;
            }
            if v.get("id").and_then(Value::as_i64) == Some(id) {
                if let Some(e) = v.get("error") {
                    return Err(Stop::Say(tr.rpc_error(method, e, now_unix())));
                }
                return Ok(v.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }

    async fn drive(
        &mut self,
        tx: &mpsc::Sender<Out>,
        deadline: Instant,
        model: &Mutex<Option<String>>,
    ) -> Result<(), Stop> {
        let mut tr = Translator::default();
        self.call(
            tx,
            deadline,
            &mut tr,
            "initialize",
            json!({"clientInfo": {"name": "abhoth", "title": "Abhoth", "version": env!("CARGO_PKG_VERSION")},
                   // dynamic tools are experimental API
                   "capabilities": {"experimentalApi": true}}),
        )
        .await?;
        self.write(json!({"jsonrpc": "2.0", "method": "initialized"}))
            .await?;
        let acct = self
            .call(tx, deadline, &mut tr, "account/read", json!({}))
            .await?;
        if acct.get("account").is_none_or(Value::is_null)
            && acct.get("requiresOpenaiAuth").and_then(Value::as_bool) == Some(true)
        {
            let home = self.home.as_deref().unwrap_or("~/.codex");
            return Err(Stop::Say(Out::Error {
                status: 503,
                kind: "upstream_auth_error".into(),
                message: format!(
                    "Codex is not logged in (CODEX_HOME {home}): log in there with `codex login --device-auth`"
                ),
            }));
        }
        let params = convert::thread_params(
            &self.p,
            &self.cwd,
            &self.system,
            &self.disable,
            &self.config,
        );
        let thread = self
            .call(tx, deadline, &mut tr, "thread/start", params)
            .await?;
        let Some(thread_id) = thread
            .pointer("/thread/id")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            return Err(Stop::Say(Out::Error {
                status: 502,
                kind: "upstream_error".into(),
                message: "Codex did not start a thread".into(),
            }));
        };
        if let Some(m) = thread.get("model").and_then(Value::as_str) {
            tr.model = Some(m.to_string());
            *model.lock().unwrap() = Some(m.to_string());
        }
        let turn_id = self
            .request("turn/start", convert::turn_params(&self.p, &thread_id))
            .await?;

        let mut settle: Option<Instant> = None;
        loop {
            let Some(v) = self.next(tx, deadline, settle).await? else {
                // no more tool calls: the client runs them
                for o in tr.finish_tools() {
                    let _ = tx.send(o).await;
                }
                return Err(Stop::Quiet);
            };
            let outs = match (v.get("method").and_then(Value::as_str), v.get("id")) {
                (Some("item/tool/call"), Some(_)) => {
                    settle.get_or_insert_with(|| Instant::now() + TOOL_SETTLE);
                    tr.tool_call(v.get("params").unwrap_or(&Value::Null))
                }
                (Some(_), Some(_)) => {
                    self.answer(&v).await?;
                    continue;
                }
                (Some(_), None) => {
                    let seen = tr.own_tools.len();
                    let outs = tr.push(&v, now_unix());
                    for t in &tr.own_tools[seen..] {
                        tracing::warn!("codex: Codex started its own {t} item (its tools are off)");
                    }
                    outs
                }
                (None, _) => {
                    if v.get("id").and_then(Value::as_i64) == Some(turn_id)
                        && let Some(e) = v.get("error")
                    {
                        return Err(Stop::Say(tr.rpc_error("the turn", e, now_unix())));
                    }
                    continue;
                }
            };
            if let Some(m) = &tr.model {
                *model.lock().unwrap() = Some(m.clone());
            }
            for o in outs {
                if tx.send(o).await.is_err() {
                    return Err(Stop::Quiet);
                }
            }
            if tr.done() {
                return Ok(());
            }
        }
    }

    /// Drive the CLI to the end of the answer, passing events to `tx`; then stop it.
    async fn run(
        mut self,
        tx: mpsc::Sender<Out>,
        deadline: Instant,
        _permit: Permit,
        model: Arc<Mutex<Option<String>>>,
    ) {
        if let Err(Stop::Say(o)) = self.drive(&tx, deadline, &model).await {
            let _ = tx.send(o).await;
        }
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(5), self.child.wait()).await;
    }
}
