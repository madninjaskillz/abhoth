//! What the subscription engines (the Claude engine, crate::claude, and the Codex engine,
//! crate::codex) share: the session pool with its queue, the rate-limit memory and counters
//! ([`Engine`]), and turning a session's [`Out`] events into an OpenAI answer ([`respond`]),
//! plain or streamed. Each engine drives its own CLI and translates its own wire format.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use futures_util::StreamExt;
use tokio::io::AsyncReadExt;
use tokio::sync::{Notify, mpsc};

use crate::claude::convert::{self, Collector, Out};
use crate::claude::{Outcome, error_response, failed};
use crate::state::AppState;

/// Engine state kept across config reloads (in `Extensions`).
#[derive(Default)]
pub struct Engine {
    gate: Gate,
    limited_until: Mutex<Option<Instant>>,
    seq: AtomicU64,
    pub(crate) started: AtomicU64,
    pub(crate) rate_limited: AtomicU64,
    pub(crate) failed: AtomicU64,
    pub(crate) queue_full: AtomicU64,
}

/// A counting gate whose size can change with the config.
#[derive(Default)]
struct Gate {
    state: Mutex<(u32, u32)>, // (active, waiting)
    notify: Notify,
}

impl Gate {
    /// Take a slot (true), or give up at `deadline` (false). The caller wraps a taken slot
    /// in a [`Permit`].
    async fn acquire(&self, max: u32, deadline: Instant) -> bool {
        let mut waiting = false;
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut s = self.state.lock().unwrap();
                if s.0 < max {
                    s.0 += 1;
                    if waiting {
                        s.1 -= 1;
                    }
                    return true;
                }
                if !waiting {
                    s.1 += 1;
                    waiting = true;
                }
            }
            if tokio::time::timeout_at(deadline.into(), notified)
                .await
                .is_err()
            {
                self.state.lock().unwrap().1 -= 1;
                // pass a wake-up we may have taken on to the next waiter
                self.notify.notify_one();
                return false;
            }
        }
    }
}

/// Which engine's state, from the shared `AppState`.
pub type Pick = fn(&AppState) -> &Engine;

/// A session slot, held by the session task until its CLI has stopped.
pub struct Permit(Arc<AppState>, Pick);

impl Drop for Permit {
    fn drop(&mut self) {
        let g = &(self.1)(&self.0).gate;
        g.state.lock().unwrap().0 -= 1;
        g.notify.notify_one();
    }
}

/// How an engine names itself in answers, logs and metrics.
pub struct Labels {
    /// `the Claude CLI`: what ended, timed out or could not start.
    pub what: &'static str,
    /// `Claude`: whose sessions and subscription.
    pub sub: &'static str,
    /// `claude`: the log prefix and the metrics' middle name (`abhoth_claude_sessions`).
    pub key: &'static str,
}

impl Engine {
    /// `(active, queued)`.
    pub fn load(&self) -> (u32, u32) {
        *self.gate.state.lock().unwrap()
    }

    fn limited_for(&self) -> Option<Duration> {
        let g = self.limited_until.lock().unwrap();
        g.and_then(|t| t.checked_duration_since(Instant::now()))
    }

    /// The subscription is limited for `secs` from now (the later reset wins).
    pub fn limit(&self, secs: u64) {
        let until = Instant::now() + Duration::from_secs(secs.max(1));
        let mut g = self.limited_until.lock().unwrap();
        if g.is_none_or(|t| t < until) {
            *g = Some(until);
        }
    }

    pub fn metrics_text(&self, key: &str) -> String {
        let (active, queued) = self.load();
        let limited = self.limited_for().map_or(0, |d| d.as_secs());
        format!(
            "# TYPE abhoth_{key}_sessions gauge\nabhoth_{key}_sessions {active}\n\
             # TYPE abhoth_{key}_queued gauge\nabhoth_{key}_queued {queued}\n\
             # TYPE abhoth_{key}_rate_limited_seconds gauge\nabhoth_{key}_rate_limited_seconds {limited}\n\
             # TYPE abhoth_{key}_sessions_started_total counter\nabhoth_{key}_sessions_started_total {}\n\
             # TYPE abhoth_{key}_rate_limited_total counter\nabhoth_{key}_rate_limited_total {}\n\
             # TYPE abhoth_{key}_failed_total counter\nabhoth_{key}_failed_total {}\n\
             # TYPE abhoth_{key}_queue_full_total counter\nabhoth_{key}_queue_full_total {}\n",
            self.started.load(Ordering::Relaxed),
            self.rate_limited.load(Ordering::Relaxed),
            self.failed.load(Ordering::Relaxed),
            self.queue_full.load(Ordering::Relaxed),
        )
    }

    /// A new `chatcmpl-...` id.
    pub fn next_id(&self) -> String {
        format!(
            "chatcmpl-{:x}{:x}",
            now_unix(),
            self.seq.fetch_add(1, Ordering::Relaxed)
        )
    }
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Record a rate limit and answer 429 with Retry-After.
pub fn rate_limited(
    st: &AppState,
    pick: Pick,
    l: &Labels,
    secs: Option<u64>,
    message: &str,
) -> Outcome {
    let secs = secs.unwrap_or(60).max(1);
    let eng = pick(st);
    eng.limit(secs);
    eng.rate_limited.fetch_add(1, Ordering::Relaxed);
    let msg = format!(
        "the {} subscription is rate limited; retry in {secs} s ({message})",
        l.sub
    );
    failed(
        format!("{}: rate limited", l.key),
        Some(error_response(429, &msg, "rate_limit_error", Some(secs))),
    )
}

/// Wait out a short rate limit (refuse a long one), then take a session slot or give up after
/// `queue_seconds` with 429.
pub async fn admit(
    st: &Arc<AppState>,
    pick: Pick,
    l: &Labels,
    rate_limit_wait_seconds: u64,
    max_sessions: u32,
    queue_seconds: u64,
) -> Result<Permit, Box<Outcome>> {
    let eng = pick(st);
    if let Some(left) = eng.limited_for() {
        if left.as_secs() > rate_limit_wait_seconds {
            return Err(Box::new(rate_limited(
                st,
                pick,
                l,
                Some(left.as_secs() + 1),
                "limit not reset yet",
            )));
        }
        tokio::time::sleep(left).await;
    }
    let queue_deadline = Instant::now() + Duration::from_secs(queue_seconds);
    if !eng.gate.acquire(max_sessions.max(1), queue_deadline).await {
        eng.queue_full.fetch_add(1, Ordering::Relaxed);
        let msg = format!(
            "all {max_sessions} {} sessions are busy; retry shortly",
            l.sub
        );
        return Err(Box::new(failed(
            format!("{}: all sessions busy", l.key),
            Some(error_response(429, &msg, "rate_limit_error", Some(5))),
        )));
    }
    Ok(Permit(st.clone(), pick))
}

/// The answer to the caller from a running session's events: the first event decides the
/// status (an error before any content is an HTTP error the proxy may fail over on); then a
/// plain `chat.completion`, or SSE as the events arrive.
#[allow(clippy::too_many_arguments)]
pub async fn respond(
    st: &Arc<AppState>,
    pick: Pick,
    l: &'static Labels,
    mut rx: mpsc::Receiver<Out>,
    stream: bool,
    include_usage: bool,
    id: String,
    model_slot: Arc<Mutex<Option<String>>>,
    default_model: &str,
) -> Outcome {
    let eng = pick(st);
    let mut first: Vec<Out> = Vec::new();
    loop {
        let Some(o) = rx.recv().await else {
            eng.failed.fetch_add(1, Ordering::Relaxed);
            return Ok(error_response(
                502,
                &format!("{} ended without an answer", l.what),
                "upstream_error",
                None,
            ));
        };
        match o {
            Out::RateLimited {
                retry_after,
                message,
            } => return rate_limited(st, pick, l, retry_after, &message),
            Out::Error {
                status,
                kind,
                message,
            } => {
                eng.failed.fetch_add(1, Ordering::Relaxed);
                let r = error_response(status, &message, &kind, None);
                return if matches!(status, 502 | 503) {
                    failed(format!("{}: {message}", l.key), Some(r))
                } else {
                    Ok(r)
                };
            }
            o => {
                let end = o.is_end();
                first.push(o);
                if end || stream {
                    break;
                }
            }
        }
    }
    let model = model_slot
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(|| default_model.to_string());
    let created = now_unix() as i64;

    if !stream {
        let mut c = Collector::default();
        for o in &first {
            c.push(o);
        }
        while c.finish.is_none() {
            match rx.recv().await {
                Some(Out::RateLimited {
                    retry_after,
                    message,
                }) => return rate_limited(st, pick, l, retry_after, &message),
                Some(Out::Error {
                    status,
                    kind,
                    message,
                }) => {
                    eng.failed.fetch_add(1, Ordering::Relaxed);
                    return Ok(error_response(status, &message, &kind, None));
                }
                Some(o) => c.push(&o),
                None => {
                    eng.failed.fetch_add(1, Ordering::Relaxed);
                    return Ok(error_response(
                        502,
                        &format!("{} ended mid-answer", l.what),
                        "upstream_error",
                        None,
                    ));
                }
            }
        }
        let v = c.completion(&id, created, &model);
        let r = axum::http::Response::builder()
            .status(200)
            .header("content-type", "application/json")
            .body(reqwest::Body::from(v.to_string()))
            .expect("static response parts");
        return Ok(reqwest::Response::from(r));
    }

    // streaming: the role chunk, what came already, then the rest as it arrives
    let mut pre = convert::sse_role(&id, created, &model);
    let mut ended = false;
    for o in &first {
        pre.push_str(&tail_for(o, &id, created, &model, include_usage));
        ended |= o.is_end();
    }
    if ended {
        pre.push_str("data: [DONE]\n\n");
    }
    let st2 = st.clone();
    let rest =
        futures_util::stream::unfold((rx, ended, id, model), move |(mut rx, ended, id, model)| {
            let st2 = st2.clone();
            async move {
                if ended {
                    return None;
                }
                let o = rx.recv().await;
                let eng = pick(&st2);
                let (chunk, end) = match &o {
                    Some(o) => {
                        if let Out::RateLimited { retry_after, .. } = o {
                            eng.limit(retry_after.unwrap_or(60));
                            eng.rate_limited.fetch_add(1, Ordering::Relaxed);
                        }
                        if matches!(o, Out::Error { .. }) {
                            eng.failed.fetch_add(1, Ordering::Relaxed);
                        }
                        let mut s = tail_for(o, &id, created, &model, include_usage);
                        if o.is_end() {
                            s.push_str("data: [DONE]\n\n");
                        }
                        (s, o.is_end())
                    }
                    None => (
                        format!(
                            "{}data: [DONE]\n\n",
                            convert::sse_chunk(
                                &Out::Error {
                                    status: 502,
                                    kind: "upstream_error".into(),
                                    message: format!("{} ended mid-answer", l.what),
                                },
                                &id,
                                created,
                                &model
                            )
                            .unwrap_or_default()
                        ),
                        true,
                    ),
                };
                Some((Bytes::from(chunk), (rx, end, id, model)))
            }
        });
    let body = futures_util::stream::once(async move { Bytes::from(pre) })
        .chain(rest)
        .map(Ok::<Bytes, std::io::Error>);
    let r = axum::http::Response::builder()
        .status(200)
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-cache")
        .body(reqwest::Body::wrap_stream(body))
        .expect("static response parts");
    Ok(reqwest::Response::from(r))
}

/// The SSE text for one event (plus the include_usage chunk after the finish).
fn tail_for(o: &Out, id: &str, created: i64, model: &str, include_usage: bool) -> String {
    let mut s = convert::sse_chunk(o, id, created, model).unwrap_or_default();
    if let (Out::Finish { usage, .. }, true) = (o, include_usage) {
        s.push_str(&convert::sse_usage(*usage, id, created, model));
    }
    s
}

/// Deletes a request's temporary file when dropped.
pub struct TempFile(pub std::path::PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Write a new file only the router's user can read.
pub fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    use std::io::Write;
    o.open(path)?.write_all(text.as_bytes())
}

/// Keep the last 4 KiB of a child's stderr in `buf`.
pub fn capture_stderr(err: tokio::process::ChildStderr, buf: Arc<Mutex<String>>) {
    let mut err = err;
    tokio::spawn(async move {
        let mut chunk = [0u8; 2048];
        while let Ok(n) = err.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            let mut b = buf.lock().unwrap();
            b.push_str(&String::from_utf8_lossy(&chunk[..n]));
            if b.len() > 4096 {
                let cut = b.len() - 4096;
                let cut = (cut..b.len()).find(|i| b.is_char_boundary(*i)).unwrap_or(0);
                b.drain(..cut);
            }
        }
    });
}

/// A stderr tail as one line of at most 600 bytes, with `secret` (if any) scrubbed.
pub fn one_line_tail(raw: &str, secret: Option<&str>) -> String {
    let mut s = raw.trim().replace(['\r', '\n'], " ");
    if let Some(t) = secret
        && t.len() >= 8
    {
        s = s.replace(t, "[token]");
    }
    if s.len() > 600 {
        let cut = (s.len() - 600..s.len())
            .find(|i| s.is_char_boundary(*i))
            .unwrap_or(0);
        s.drain(..cut);
    }
    s
}
