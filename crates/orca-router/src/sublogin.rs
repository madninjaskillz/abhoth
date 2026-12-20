//! Signing the subscription engines in and out from the admin pages (ROUTER.md 12.7, 21.6), so
//! the operator never needs a shell in the container:
//!
//! - **Status** (`GET /admin/api/subscriptions`): per engine, signed in or out, the account and
//!   plan when the CLI says them, and when that was checked. Codex: `account/read` over a short
//!   `codex app-server`. Claude: `claude auth status --json`. Only named, non-secret fields are
//!   passed on.
//! - **Codex sign-in** (`POST .../codex/login`): `codex login --device-auth` in the engine's
//!   `CODEX_HOME`. Its link and one-time code are read from its output and shown to the
//!   operator; the process then waits for them to approve it in a browser. One at a time,
//!   stopped after `codex.loginTimeoutSeconds` or when the operator cancels
//!   (`DELETE .../codex/login`).
//! - **Claude sign-in** (`POST .../claude/token`): Claude Code's own sign-in flows are terminal
//!   UIs (they need a TTY to paste the code back), so the operator runs `claude setup-token` on
//!   any machine with a browser and pastes the token here. It is written to `oauthTokenFile`, or
//!   to `<workDir>/oauth-token`, mode 0600, and never shown again.
//! - **Sign-out** (`POST .../{engine}/logout`): `codex logout`; for Claude the token file is
//!   removed and, when the engine has a `home` of its own, `claude auth logout` run there.
//!
//! Admins only; start, finish, cancel, token saves and sign-outs are audited under the acting
//! user. No token, `auth.json` content or CLI output beyond the link, the code and a short
//! scrubbed reason ever reaches the browser or the logs.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Notify, mpsc, watch};

use crate::claude::ClaudeConfig;
use crate::codex::CodexConfig;
use crate::control_api::ControlPlane;
use crate::state::AppState;

/// How long a status check may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// How long starting a sign-in waits for the link and code before it answers.
const START_WAIT: Duration = Duration::from_secs(30);
/// Sign-out commands.
const LOGOUT_TIMEOUT: Duration = Duration::from_secs(30);
/// A cached status older than this is checked again when the page asks.
const STALE: u64 = 300;

/// Sign-ins and the last checks, kept for the process (in `Extensions`).
#[derive(Default)]
pub struct Logins {
    seq: AtomicU64,
    codex: Mutex<Option<Arc<Run>>>,
    /// engine -> (what the check depends on, its answer)
    checks: Mutex<HashMap<&'static str, (String, Value)>>,
}

/// Where a sign-in is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    /// The CLI is starting; no link yet.
    Starting,
    /// The link and code are shown; the CLI waits for the operator to approve them.
    Waiting,
    SignedIn,
    Failed,
    /// The code ran out (the CLI said so, or `loginTimeoutSeconds` passed).
    Expired,
    Cancelled,
}

impl Phase {
    pub fn active(self) -> bool {
        matches!(self, Phase::Starting | Phase::Waiting)
    }
}

/// A sign-in as the page sees it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginView {
    pub id: u64,
    pub state: Phase,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub started_at: u64,
    pub expires_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
    /// Who started it (an audit label, never a key).
    pub by: String,
}

/// One sign-in process.
pub struct Run {
    view: watch::Sender<LoginView>,
    cancel: Notify,
}

impl Run {
    pub fn view(&self) -> LoginView {
        self.view.borrow().clone()
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ---- folders ----------------------------------------------------------------------------------

/// Create a login folder if missing, private to the router's user (0700), and check that the
/// router can write in it (Codex refreshes its tokens there).
pub fn ensure_dir(dir: &Path) -> std::io::Result<()> {
    if !dir.is_dir() {
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(dir)?;
    }
    Ok(())
}

/// Can the router write in `dir`? Err says why, naming the router's user.
pub fn check_writable(dir: &Path) -> Result<(), String> {
    ensure_dir(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let probe = dir.join(format!(".abhoth-write-check-{}", std::process::id()));
    match std::fs::write(&probe, b"") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            Ok(())
        }
        Err(e) => Err(format!(
            "{} is not writable by the router's user{}: {e}",
            dir.display(),
            router_user()
        )),
    }
}

fn router_user() -> String {
    #[cfg(unix)]
    {
        format!(" (uid {})", rustix::process::getuid().as_raw())
    }
    #[cfg(not(unix))]
    {
        String::new()
    }
}

/// Write `text` to `path` atomically, mode 0600 (the folder created if missing).
fn write_secret(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(p) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        ensure_dir(p)?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let r = (|| {
        use std::io::Write;
        let mut f = o.open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

// ---- output parsing ---------------------------------------------------------------------------

/// `s` without terminal escapes (colours, OSC links) or other control characters.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            match it.next() {
                Some('[') => {
                    for d in it.by_ref() {
                        if ('@'..='~').contains(&d) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(d) = it.next() {
                        if d == '\u{7}' {
                            break;
                        }
                        if d == '\u{1b}' {
                            if it.peek() == Some(&'\\') {
                                it.next();
                            }
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        if c.is_control() && c != '\t' && c != '\n' {
            continue;
        }
        out.push(c);
    }
    out
}

/// Does `s` look like a device one-time code (`ABCD-1234`)?
pub fn is_code(s: &str) -> bool {
    (4..=24).contains(&s.len())
        && s.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-')
        && s.chars().filter(char::is_ascii_alphanumeric).count() >= 4
        && !s.starts_with('-')
        && !s.ends_with('-')
}

/// The verification link and the one-time code in `codex login --device-auth`'s output so far
/// (either may be missing yet). The code is the line after the one that asks for it ("Enter
/// this one-time code"), or text after a colon on that line; failing both, a dashed code
/// anywhere.
pub fn parse_device(text: &str) -> (Option<String>, Option<String>) {
    let lines: Vec<String> = text
        .lines()
        .map(|l| strip_ansi(l).trim().to_string())
        .collect();
    let urls: Vec<String> = lines
        .iter()
        .flat_map(|l| l.split_whitespace())
        .filter(|w| w.starts_with("https://"))
        .map(|w| {
            w.trim_end_matches(['.', ',', ')', ']', '>', '"', '\''])
                .to_string()
        })
        .collect();
    let url = urls
        .iter()
        .find(|u| u.contains("device"))
        .or(urls.first())
        .cloned();
    let mut code = None;
    for (i, l) in lines.iter().enumerate() {
        let low = l.to_ascii_lowercase();
        if !low.contains("code") || low.contains("https://") {
            continue;
        }
        let same = l
            .rsplit_once(':')
            .map(|(_, r)| r.trim())
            .filter(|r| is_code(r));
        let next = lines[i + 1..]
            .iter()
            .find(|n| !n.is_empty())
            .map(String::as_str)
            .filter(|n| is_code(n));
        if let Some(c) = same.or(next) {
            code = Some(c.to_string());
            break;
        }
    }
    if code.is_none() {
        code = lines
            .iter()
            .flat_map(|l| l.split_whitespace())
            .find(|w| is_code(w) && w.contains('-'))
            .map(str::to_string);
    }
    (url, code)
}

/// The last meaningful line of a CLI's output, for a failure message: terminal escapes gone,
/// anything long and token-like replaced, at most 300 characters.
pub fn reason(text: &str) -> Option<String> {
    let line = text
        .lines()
        .map(|l| strip_ansi(l).trim().to_string())
        .rfind(|l| !l.is_empty() && !l.starts_with("WARNING: proceeding"))?;
    let scrubbed: Vec<String> = line
        .split(' ')
        .map(|w| {
            let tokenish = w.len() >= 24
                && w.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.=+/".contains(c))
                && !w.starts_with("http");
            if tokenish {
                "[redacted]".to_string()
            } else {
                w.to_string()
            }
        })
        .collect();
    let mut s = scrubbed.join(" ");
    if s.len() > 300 {
        let cut = (0..=300)
            .rev()
            .find(|i| s.is_char_boundary(*i))
            .unwrap_or(0);
        s.truncate(cut);
        s.push('…');
    }
    Some(s)
}

// ---- processes --------------------------------------------------------------------------------

fn quiet(cmd: &mut Command) {
    cmd.env("NO_COLOR", "1").kill_on_drop(true);
    #[cfg(unix)]
    {
        // its own process group, so a stop reaches the CLI behind an npm shim too
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000);
    }
}

async fn stop(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child
        .id()
        .and_then(|p| rustix::process::Pid::from_raw(p as i32))
    {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}

/// Run a short CLI command to its end: (exit success, stdout + stderr).
async fn run_short(mut cmd: Command, limit: Duration) -> Result<(bool, String), String> {
    quiet(&mut cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("could not start: {e}"))?;
    let out = child.stdout.take();
    let err = child.stderr.take();
    let read = async {
        let mut o = String::new();
        let mut e = String::new();
        let (a, b) = tokio::join!(read_all(out), read_all(err));
        o.push_str(&a);
        e.push_str(&b);
        (o, e)
    };
    match tokio::time::timeout(limit, async {
        let (o, e) = read.await;
        let s = child.wait().await;
        (o, e, s)
    })
    .await
    {
        Ok((o, e, s)) => Ok((s.map(|s| s.success()).unwrap_or(false), format!("{o}\n{e}"))),
        Err(_) => {
            stop(&mut child).await;
            Err("the CLI did not finish in time".into())
        }
    }
}

async fn read_all<R: AsyncRead + Unpin>(r: Option<R>) -> String {
    let Some(r) = r else {
        return String::new();
    };
    let mut lines = BufReader::new(r).lines();
    let mut s = String::new();
    while let Ok(Some(l)) = lines.next_line().await {
        if s.len() < 256 * 1024 {
            s.push_str(&l);
            s.push('\n');
        }
    }
    s
}

// ---- status -----------------------------------------------------------------------------------

/// What a Codex check depends on (a changed config checks again).
fn codex_key(c: &CodexConfig) -> String {
    format!("{}|{:?}|{:?}", c.command, c.home(), c.extra_args)
}

fn claude_key(c: &ClaudeConfig) -> String {
    format!(
        "{}|{:?}|{:?}|{}",
        c.command,
        c.cli_home(),
        c.oauth_token_file,
        c.token_file().is_some()
    )
}

/// Codex's account: `account/read` over a short `codex app-server` (the engine's own
/// arguments and environment). `{signedIn, account}`; Err = why it could not tell.
async fn codex_account(cfg: &CodexConfig) -> Result<Value, String> {
    let work = cfg.base_dir().join("work");
    ensure_dir(&work).map_err(|e| format!("workDir {}: {e}", work.display()))?;
    let mut cmd = Command::new(&cfg.command);
    cmd.arg("app-server")
        .args(&cfg.extra_args)
        .current_dir(&work)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::codex::cli_env(cfg, &mut cmd).map_err(|e| e.to_string())?;
    quiet(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("could not start the Codex CLI ({}): {e}", cfg.command))?;
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let stderr = child.stderr.take();
    let err_text = tokio::spawn(read_all(stderr));
    let msgs = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"clientInfo": {"name": "abhoth", "title": "Abhoth",
                                         "version": env!("CARGO_PKG_VERSION")}}}),
        json!({"jsonrpc": "2.0", "method": "initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "account/read", "params": {}}),
    ];
    let mut out = String::new();
    for m in msgs {
        out.push_str(&m.to_string());
        out.push('\n');
    }
    let _ = stdin.write_all(out.as_bytes()).await;
    let _ = stdin.flush().await;
    let mut lines = BufReader::new(stdout).lines();
    let answer = loop {
        match lines.next_line().await {
            Ok(Some(l)) => {
                let Ok(v) = serde_json::from_str::<Value>(&l) else {
                    continue;
                };
                if v.get("method").is_none() && v.get("id").and_then(Value::as_i64) == Some(2) {
                    break Some(v);
                }
            }
            _ => break None,
        }
    };
    drop(stdin);
    stop(&mut child).await;
    let Some(v) = answer else {
        let e = err_text.await.unwrap_or_default();
        return Err(match reason(&e) {
            Some(r) => format!("the Codex CLI ended without an answer: {r}"),
            None => "the Codex CLI ended without an answer".into(),
        });
    };
    err_text.abort();
    if let Some(e) = v.get("error") {
        let m = e.get("message").and_then(Value::as_str).unwrap_or("error");
        return Err(format!("account/read: {}", reason(m).unwrap_or_default()));
    }
    let r = v.get("result").cloned().unwrap_or(Value::Null);
    let acct = r.get("account").filter(|a| !a.is_null());
    let needs = r.get("requiresOpenaiAuth").and_then(Value::as_bool) == Some(true);
    let account = acct.map(|a| {
        let mut o = serde_json::Map::new();
        for (from, to) in [("type", "kind"), ("email", "email"), ("planType", "plan")] {
            if let Some(s) = a.get(from).and_then(Value::as_str) {
                o.insert(to.into(), json!(s));
            }
        }
        Value::Object(o)
    });
    Ok(json!({"signedIn": acct.is_some() || !needs, "account": account}))
}

/// Claude's login: `claude auth status --json` with the engine's environment (its `home`, its
/// token file). `{signedIn, account}`; Err = why it could not tell.
async fn claude_account(cfg: &ClaudeConfig) -> Result<Value, String> {
    let work = cfg.base_dir().join("work");
    ensure_dir(&work).map_err(|e| format!("workDir {}: {e}", work.display()))?;
    let mut cmd = Command::new(&cfg.command);
    cmd.args(["auth", "status", "--json"]).current_dir(&work);
    let token = crate::claude::cli_env(cfg, &mut cmd).map_err(|e| e.to_string())?;
    let (_, out) = run_short(cmd, CHECK_TIMEOUT)
        .await
        .map_err(|e| format!("the Claude CLI ({}): {e}", cfg.command))?;
    let v = out
        .find('{')
        .zip(out.rfind('}'))
        .and_then(|(a, b)| serde_json::from_str::<Value>(&out[a..=b]).ok())
        .filter(|v| v.get("loggedIn").is_some());
    let Some(v) = v else {
        let r = reason(&out).unwrap_or_default();
        let r = match &token {
            Some(t) if t.len() >= 8 => r.replace(t.as_str(), "[token]"),
            _ => r,
        };
        return Err(format!(
            "`{} auth status --json` gave no status (an older CLI?): {r}",
            cfg.command
        ));
    };
    let mut account = serde_json::Map::new();
    for (from, to) in [
        ("authMethod", "method"),
        ("email", "email"),
        ("accountEmail", "email"),
        ("emailAddress", "email"),
        ("orgName", "org"),
        ("organizationName", "org"),
        ("subscriptionType", "plan"),
        ("apiProvider", "provider"),
    ] {
        if let Some(s) = v.get(from).and_then(Value::as_str)
            && !account.contains_key(to)
        {
            account.insert(to.into(), json!(s));
        }
    }
    Ok(json!({"signedIn": v["loggedIn"].as_bool() == Some(true), "account": account}))
}

fn finish_check(r: Result<Value, String>) -> Value {
    let mut v = match r {
        Ok(v) => v,
        Err(e) => json!({"signedIn": null, "account": null, "error": e}),
    };
    v["checkedAt"] = json!(now());
    v
}

/// Check Codex's login now (and remember the answer).
pub async fn check_codex(st: &AppState) -> Value {
    let cfg = st.snapshot().config.codex.clone();
    let v = finish_check(
        tokio::time::timeout(CHECK_TIMEOUT, codex_account(&cfg))
            .await
            .unwrap_or_else(|_| Err("the Codex CLI did not answer in time".into())),
    );
    st.ext
        .logins
        .checks
        .lock()
        .unwrap()
        .insert("codex", (codex_key(&cfg), v.clone()));
    v
}

/// Check Claude's login now (and remember the answer).
pub async fn check_claude(st: &AppState) -> Value {
    let cfg = st.snapshot().config.claude.clone();
    let v = finish_check(claude_account(&cfg).await);
    st.ext
        .logins
        .checks
        .lock()
        .unwrap()
        .insert("claude", (claude_key(&cfg), v.clone()));
    v
}

fn cached(st: &AppState, engine: &str, key: &str) -> Option<Value> {
    let g = st.ext.logins.checks.lock().unwrap();
    let (k, v) = g.get(engine)?;
    let fresh = v["checkedAt"]
        .as_u64()
        .is_some_and(|t| now().saturating_sub(t) < STALE);
    (k == key && fresh).then(|| v.clone())
}

/// The page's view of one engine: its config bits, the last check, a running sign-in.
async fn codex_view(st: &AppState, fresh: bool) -> Value {
    let cfg = st.snapshot().config.codex.clone();
    let check = match (!fresh)
        .then(|| cached(st, "codex", &codex_key(&cfg)))
        .flatten()
    {
        Some(v) => v,
        None => check_codex(st).await,
    };
    let login = st
        .ext
        .logins
        .codex
        .lock()
        .unwrap()
        .as_ref()
        .map(|r| r.view());
    let mut v = check;
    v["enabled"] = json!(cfg.enabled);
    v["command"] = json!(cfg.command);
    v["home"] = json!(cfg.home());
    v["login"] = json!(login);
    v["canSignIn"] = json!(cfg.home().is_some());
    v
}

async fn claude_view(st: &AppState, fresh: bool) -> Value {
    let cfg = st.snapshot().config.claude.clone();
    let check = match (!fresh)
        .then(|| cached(st, "claude", &claude_key(&cfg)))
        .flatten()
    {
        Some(v) => v,
        None => check_claude(st).await,
    };
    let configured = cfg
        .oauth_token_file
        .as_deref()
        .is_some_and(|f| !f.trim().is_empty());
    let target = cfg.token_target();
    let mut v = check;
    v["enabled"] = json!(cfg.enabled);
    v["command"] = json!(cfg.command);
    v["home"] = json!(cfg.cli_home());
    v["tokenFile"] = json!({
        "path": target.display().to_string(),
        "present": target.is_file(),
        "source": if configured { "oauthTokenFile" } else { "saved" },
    });
    v
}

// ---- Codex sign-in ----------------------------------------------------------------------------

/// Start `codex login --device-auth`; answers once the link and code are known (or it ended,
/// or [`START_WAIT`] passed). Err: (HTTP status, why).
pub async fn start_codex(st: &Arc<AppState>, who: &str) -> Result<LoginView, (u16, String)> {
    let cfg = st.snapshot().config.codex.clone();
    let Some(home) = cfg.home() else {
        return Err((
            409,
            "set the engine's login folder (codexHome) first: a sign-in from here never writes \
             the router's own ~/.codex"
                .into(),
        ));
    };
    let run = {
        let mut slot = st.ext.logins.codex.lock().unwrap();
        if slot.as_ref().is_some_and(|r| r.view().state.active()) {
            return Err((
                409,
                "a Codex sign-in is already running; finish or cancel it first".into(),
            ));
        }
        check_writable(Path::new(&home)).map_err(|e| (500, e))?;
        let work = cfg.base_dir();
        ensure_dir(&work).map_err(|e| (500, format!("workDir {}: {e}", work.display())))?;
        let mut cmd = Command::new(&cfg.command);
        cmd.args(["login", "--device-auth"])
            .current_dir(&work)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        crate::codex::cli_env(&cfg, &mut cmd).map_err(|e| (500, e.to_string()))?;
        quiet(&mut cmd);
        let child = cmd.spawn().map_err(|e| {
            (
                503,
                format!("could not start the Codex CLI ({}): {e}", cfg.command),
            )
        })?;
        let t = now();
        let limit = cfg.login_timeout_seconds.max(1);
        let id = st.ext.logins.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, _) = watch::channel(LoginView {
            id,
            state: Phase::Starting,
            url: None,
            code: None,
            message: None,
            started_at: t,
            expires_at: t + limit,
            finished_at: None,
            by: who.to_string(),
        });
        let run = Arc::new(Run {
            view: tx,
            cancel: Notify::new(),
        });
        *slot = Some(run.clone());
        tokio::spawn(drive(
            st.clone(),
            run.clone(),
            child,
            Duration::from_secs(limit),
        ));
        run
    };
    tracing::info!("codex: sign-in started by {who}");
    audit(st, who, "subscription.login.start", "codex", "");
    let mut rx = run.view.subscribe();
    let _ = tokio::time::timeout(START_WAIT, rx.wait_for(|v| v.state != Phase::Starting)).await;
    Ok(run.view())
}

/// Follow a sign-in to its end.
async fn drive(st: Arc<AppState>, run: Arc<Run>, mut child: Child, limit: Duration) {
    let (ltx, mut lrx) = mpsc::channel::<String>(64);
    if let Some(o) = child.stdout.take() {
        tokio::spawn(lines_to(o, ltx.clone()));
    }
    if let Some(e) = child.stderr.take() {
        tokio::spawn(lines_to(e, ltx.clone()));
    }
    drop(ltx);
    let deadline = Instant::now() + limit;
    let mut text = String::new();
    let stopped = loop {
        tokio::select! {
            l = lrx.recv() => match l {
                Some(l) => {
                    if text.len() < 64 * 1024 {
                        text.push_str(&l);
                        text.push('\n');
                    }
                    if run.view().state == Phase::Starting
                        && let (Some(url), Some(code)) = parse_device(&text)
                    {
                        run.view.send_modify(|v| {
                            v.state = Phase::Waiting;
                            v.url = Some(url);
                            v.code = Some(code);
                        });
                    }
                }
                None => break None,
            },
            _ = run.cancel.notified() => break Some(Phase::Cancelled),
            _ = tokio::time::sleep_until(deadline.into()) => break Some(Phase::Expired),
        }
    };
    let (phase, message) = match stopped {
        Some(p) => {
            stop(&mut child).await;
            let m = match p {
                Phase::Expired => "the code was not approved in time; start again".to_string(),
                _ => "cancelled".to_string(),
            };
            (p, Some(m))
        }
        None => match tokio::time::timeout(Duration::from_secs(10), child.wait()).await {
            Ok(Ok(s)) if s.success() => (Phase::SignedIn, None),
            Ok(Ok(s)) => {
                let low = text.to_ascii_lowercase();
                let phase = if low.contains("expired") {
                    Phase::Expired
                } else {
                    Phase::Failed
                };
                let why = reason(&text).unwrap_or_else(|| format!("the Codex CLI ended ({s})"));
                (phase, Some(why))
            }
            _ => {
                stop(&mut child).await;
                (
                    Phase::Failed,
                    Some("the Codex CLI did not exit after its output ended".into()),
                )
            }
        },
    };
    let by = run.view().by;
    if phase == Phase::SignedIn {
        // the page reads the status once it sees the end: have the new one ready
        check_codex(&st).await;
    }
    run.view.send_modify(|v| {
        v.state = phase;
        v.message = message.clone();
        v.url = None;
        v.code = None;
        v.finished_at = Some(now());
    });
    tracing::info!("codex: sign-in by {by} ended: {phase:?}");
    let detail = match &message {
        Some(m) => format!("{phase:?}: {m}"),
        None => format!("{phase:?}"),
    };
    audit(&st, &by, "subscription.login.finish", "codex", &detail);
    if phase != Phase::SignedIn {
        check_codex(&st).await;
    }
}

async fn lines_to<R: AsyncRead + Unpin>(r: R, tx: mpsc::Sender<String>) {
    let mut lines = BufReader::new(r).lines();
    while let Ok(Some(l)) = lines.next_line().await {
        if tx.send(l).await.is_err() {
            break;
        }
    }
}

/// Cancel a running Codex sign-in. Err: (HTTP status, why).
pub async fn cancel_codex(st: &AppState, who: &str) -> Result<LoginView, (u16, String)> {
    let run = st.ext.logins.codex.lock().unwrap().clone();
    let Some(run) = run.filter(|r| r.view().state.active()) else {
        return Err((409, "no Codex sign-in is running".into()));
    };
    audit(st, who, "subscription.login.cancel", "codex", "");
    run.cancel.notify_one();
    let mut rx = run.view.subscribe();
    let _ = tokio::time::timeout(Duration::from_secs(10), rx.wait_for(|v| !v.state.active())).await;
    Ok(run.view())
}

// ---- sign-out and tokens ----------------------------------------------------------------------

/// `codex logout` in the engine's CODEX_HOME.
pub async fn logout_codex(st: &AppState, who: &str) -> Result<Value, (u16, String)> {
    let cfg = st.snapshot().config.codex.clone();
    if cfg.home().is_none() {
        return Err((
            409,
            "the engine has no login folder of its own (codexHome); signing out here would sign \
             the router's own ~/.codex out"
                .into(),
        ));
    }
    if st
        .ext
        .logins
        .codex
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|r| r.view().state.active())
    {
        return Err((409, "a sign-in is running; cancel it first".into()));
    }
    let mut cmd = Command::new(&cfg.command);
    cmd.arg("logout").current_dir(cfg.base_dir());
    let _ = ensure_dir(&cfg.base_dir());
    crate::codex::cli_env(&cfg, &mut cmd).map_err(|e| (500, e.to_string()))?;
    let (ok, out) = run_short(cmd, LOGOUT_TIMEOUT)
        .await
        .map_err(|e| (503, format!("the Codex CLI ({}): {e}", cfg.command)))?;
    let said = reason(&out);
    audit(
        st,
        who,
        "subscription.logout",
        "codex",
        said.as_deref().unwrap_or(""),
    );
    let status = check_codex(st).await;
    if !ok {
        return Err((
            502,
            format!(
                "`codex logout` failed: {}",
                said.unwrap_or_else(|| "no reason given".into())
            ),
        ));
    }
    Ok(json!({"ok": true, "message": said, "status": status}))
}

/// Check a pasted `claude setup-token` token: one line of printable ASCII, an OAuth token
/// (`sk-ant-oat…`), never an API key.
pub fn valid_token(t: &str) -> Result<&str, String> {
    let t = t.trim();
    if t.is_empty() {
        return Err("paste the token `claude setup-token` printed".into());
    }
    if t.starts_with("sk-ant-api") {
        return Err(
            "that is an Anthropic API key; the engine uses the subscription only (paste the token \
             `claude setup-token` prints, sk-ant-oat…)"
                .into(),
        );
    }
    if !t.starts_with("sk-ant-") || !(20..=4096).contains(&t.len()) {
        return Err("that does not look like a `claude setup-token` token (sk-ant-oat…)".into());
    }
    if !t.chars().all(|c| c.is_ascii_graphic()) {
        return Err("the token must be one line without spaces".into());
    }
    Ok(t)
}

/// Save a `claude setup-token` token where the engine reads it.
pub async fn save_claude_token(
    st: &AppState,
    who: &str,
    token: &str,
) -> Result<Value, (u16, String)> {
    let cfg = st.snapshot().config.claude.clone();
    let t = valid_token(token).map_err(|e| (400, e))?;
    let path = cfg.token_target();
    write_secret(&path, t).map_err(|e| {
        (
            409,
            format!(
                "could not write {}: {e} (if it is mounted read-only, put the token there on \
                 the host instead)",
                path.display()
            ),
        )
    })?;
    tracing::info!("claude: a subscription token was saved by {who}");
    audit(
        st,
        who,
        "subscription.token.save",
        "claude",
        &path.display().to_string(),
    );
    let status = check_claude(st).await;
    Ok(json!({"ok": true, "path": path.display().to_string(), "status": status}))
}

/// Sign Claude out: the token file removed and, when the engine has a `home` of its own,
/// `claude auth logout` there.
pub async fn logout_claude(st: &AppState, who: &str) -> Result<Value, (u16, String)> {
    let cfg = st.snapshot().config.claude.clone();
    let mut notes: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    if let Some(f) = cfg.token_file() {
        match std::fs::remove_file(&f) {
            Ok(()) => notes.push(format!("removed the token file {}", f.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => failed.push(format!(
                "could not remove {}: {e} (remove it on the host)",
                f.display()
            )),
        }
    }
    match cfg.cli_home() {
        Some(h) => {
            let mut cmd = Command::new(&cfg.command);
            let work = cfg.base_dir().join("work");
            let _ = ensure_dir(&work);
            cmd.args(["auth", "logout"]).current_dir(&work);
            crate::claude::cli_env(&cfg, &mut cmd).map_err(|e| (500, e.to_string()))?;
            match run_short(cmd, LOGOUT_TIMEOUT).await {
                Ok((true, _)) => notes.push(format!("signed the CLI's own login out in {h}")),
                Ok((false, out)) => failed.push(format!(
                    "`claude auth logout` failed: {}",
                    reason(&out).unwrap_or_default()
                )),
                Err(e) => failed.push(format!("`claude auth logout`: {e}")),
            }
        }
        None => notes.push(
            "the engine has no home of its own, so the CLI's login in the router's HOME (shared \
             with other Claude Code users) was left alone"
                .into(),
        ),
    }
    let detail = notes
        .iter()
        .chain(failed.iter())
        .cloned()
        .collect::<Vec<_>>()
        .join("; ");
    audit(st, who, "subscription.logout", "claude", &detail);
    let status = check_claude(st).await;
    if !failed.is_empty() {
        return Err((502, failed.join("; ")));
    }
    Ok(json!({"ok": true, "notes": notes, "status": status}))
}

fn audit(st: &AppState, who: &str, action: &str, target: &str, reason: &str) {
    if let Some(cp) = st.admin_plane() {
        cp.backend.record(who, action, target, "", "", "", reason);
    }
}

// ---- HTTP -------------------------------------------------------------------------------------

fn json_resp(status: u16, v: &Value) -> Response {
    let mut r = (
        StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
        axum::Json(v.clone()),
    )
        .into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn err(status: u16, msg: &str) -> Response {
    json_resp(status, &json!({"error": msg}))
}

fn answer(r: Result<Value, (u16, String)>) -> Response {
    match r {
        Ok(v) => json_resp(200, &v),
        Err((s, m)) => err(s, &m),
    }
}

/// Is this one of [`handle`]'s paths?
pub fn is_path(p: &str) -> bool {
    p == "/admin/api/subscriptions" || p.starts_with("/admin/api/subscriptions/")
}

/// `/admin/api/subscriptions[/...]` (admins only).
pub async fn handle(
    st: &Arc<AppState>,
    cp: &ControlPlane,
    method: &Method,
    path: &str,
    headers: &HeaderMap,
    peer: Option<IpAddr>,
    raw: &Bytes,
) -> Response {
    let principal = match crate::control_api::authorize(cp, method, path, headers, peer).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    if !principal.is_admin() {
        return err(403, "only an admin can do that");
    }
    let who = principal.label();
    let body: Value = if raw.is_empty() {
        Value::Null
    } else {
        match serde_json::from_slice(raw) {
            Ok(v) => v,
            Err(_) => return err(400, "the body must be JSON"),
        }
    };
    let sub = path
        .strip_prefix("/admin/api/subscriptions")
        .unwrap_or("")
        .trim_end_matches('/');
    match (method.clone(), sub) {
        (Method::GET, "") => {
            let (codex, claude) = tokio::join!(codex_view(st, false), claude_view(st, false));
            json_resp(200, &json!({"codex": codex, "claude": claude}))
        }
        (Method::POST, "/codex/check") => json_resp(200, &codex_view(st, true).await),
        (Method::POST, "/claude/check") => json_resp(200, &claude_view(st, true).await),
        (Method::GET, "/codex/login") => match st.ext.logins.codex.lock().unwrap().as_ref() {
            Some(r) => json_resp(200, &json!(r.view())),
            None => err(404, "no Codex sign-in yet"),
        },
        (Method::POST, "/codex/login") => answer(start_codex(st, &who).await.map(|v| json!(v))),
        (Method::DELETE, "/codex/login") => answer(cancel_codex(st, &who).await.map(|v| json!(v))),
        (Method::POST, "/codex/logout") => answer(logout_codex(st, &who).await),
        (Method::POST, "/claude/token") => {
            let t = body["token"].as_str().unwrap_or("");
            answer(save_claude_token(st, &who, t).await)
        }
        (Method::POST, "/claude/logout") => answer(logout_claude(st, &who).await),
        _ => err(404, "no such admin call"),
    }
}

#[cfg(test)]
mod tests;
