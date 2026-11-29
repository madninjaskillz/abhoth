//! Riding out a model server that restarts (a Sothoth deploy or config restart): which failures
//! mean "the server is not there right now" and are worth sending the same request again, and
//! how long to keep trying.
//!
//! What is retried, and where (docs/GRACEFUL-RESTART.md):
//! - in the client ([`super::OpenAiClient`]), for up to [`DEFAULT_WINDOW`]: a request that could
//!   not be sent or got no answer (connection refused or reset, DNS, "error sending request"), a
//!   502/503/504 that is not the API server's own JSON error (a proxy in front of a server that is
//!   down), and a stream that broke before anything of the reply arrived. Nothing has been shown
//!   and no tool has run, so sending the request again is invisible.
//! - in the agent loop (`agent::turn`): a stream that broke mid-reply. The partial reply is
//!   taken back from the UI (`AgentObserver::on_retract`) and the same request is sent again from
//!   the same conversation (nothing of the partial reply was added to it), so no text is doubled.
//!   Tool calls only run once a reply is complete, so none runs twice.
//!
//! A server that answers with its own error (401, 429, a JSON 503 "card reserved") is up: that is
//! not retried here.

use std::time::Duration;

/// How long a request keeps being sent again while the server cannot be reached.
pub const DEFAULT_WINDOW: Duration = Duration::from_secs(90);

/// The wait before attempt `attempt + 1` (0-based): 0.5 s, 1 s, 2 s, 4 s, then 5 s.
pub fn backoff(attempt: u32) -> Duration {
    let ms = 500u64.saturating_mul(1u64 << attempt.min(10));
    Duration::from_millis(ms.min(5000))
}

/// A send that failed below HTTP (nothing came back): connection refused or reset, DNS, a
/// connect timeout, the connection closed before the answer. Not a malformed request.
pub fn is_retryable_transport(e: &reqwest::Error) -> bool {
    !e.is_builder() && !e.is_redirect() && (e.is_connect() || e.is_request() || e.is_timeout())
}

/// A 502/503/504 that did not come from the API server itself: a proxy in front of a server
/// that is down answers with an HTML page or nothing, while the server's own refusals (Sothoth's
/// "card reserved", a model loading) are JSON with an `error` (or `detail`) field.
pub fn is_retryable_status(status: u16, body: &str) -> bool {
    matches!(status, 502..=504) && !is_api_error_body(body)
}

fn is_api_error_body(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body.trim())
        .ok()
        .and_then(|v| v.as_object().cloned())
        .is_some_and(|o| o.contains_key("error") || o.contains_key("detail"))
}

/// For a media call (an image, speech, music or a video, through Sothoth): send `rb`, and send
/// it again for up to `window` while it never reached the server (connection refused, DNS, a
/// connect timeout) or a proxy answered 502-504 with a page of its own (not JSON). A request
/// that may have reached the server is not sent again: the engine behind it could still be
/// rendering, and a second job would run. Nor is one whose body cannot be copied (a multipart
/// upload).
pub async fn send_media(
    mut rb: reqwest::RequestBuilder,
    window: Duration,
) -> Result<reqwest::Response, reqwest::Error> {
    let started = std::time::Instant::now();
    let mut attempt = 0u32;
    loop {
        let next = rb.try_clone();
        let result = rb.send().await;
        let retry = match &result {
            Err(e) => e.is_connect(),
            Ok(r) => is_gateway_page(r),
        };
        let delay = backoff(attempt);
        let Some(again) = next.filter(|_| retry && started.elapsed() + delay <= window) else {
            return result;
        };
        tracing::warn!(
            "Media call: the server is not answering (retry {} in {:.1}s)",
            attempt + 1,
            delay.as_secs_f64()
        );
        attempt += 1;
        tokio::time::sleep(delay).await;
        rb = again;
    }
}

/// A 502-504 from something in front of the server (a page, not the server's JSON error).
fn is_gateway_page(r: &reqwest::Response) -> bool {
    let json = r
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("json"));
    matches!(r.status().as_u16(), 502..=504) && !json
}

/// The status line shown while a request is being sent again (`first`: the first retry).
pub fn status_line(first: bool, waited: Duration, window: Duration) -> String {
    if first {
        format!(
            "Model server not answering (Sothoth restarting?) \u{2014} retrying for up to {} s\u{2026}",
            window.as_secs()
        )
    } else {
        format!(
            "Model server still not answering after {} s \u{2014} retrying\u{2026}",
            waited.as_secs()
        )
    }
}

/// The host and port of a URL, for messages (`http://h:8010/v1/x` -> `h:8010`).
pub fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split('/').next().unwrap_or(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_then_caps() {
        assert_eq!(backoff(0), Duration::from_millis(500));
        assert_eq!(backoff(1), Duration::from_secs(1));
        assert_eq!(backoff(3), Duration::from_secs(4));
        assert_eq!(backoff(4), Duration::from_secs(5));
        assert_eq!(backoff(40), Duration::from_secs(5));
    }

    #[test]
    fn gateway_pages_retry_but_api_errors_do_not() {
        assert!(is_retryable_status(502, "<html>Bad Gateway</html>"));
        assert!(is_retryable_status(503, ""));
        assert!(is_retryable_status(504, "upstream timed out"));
        assert!(!is_retryable_status(
            503,
            r#"{"error":{"message":"card B reserved","type":"no_upstream"}}"#
        ));
        assert!(!is_retryable_status(503, r#"{"detail":"loading"}"#));
        assert!(!is_retryable_status(500, ""));
        assert!(!is_retryable_status(429, ""));
    }

    #[test]
    fn host_of_strips_scheme_and_path() {
        assert_eq!(host_of("http://10.0.0.1:8010/v1/chat"), "10.0.0.1:8010");
        assert_eq!(host_of("localhost:1234"), "localhost:1234");
    }
}
