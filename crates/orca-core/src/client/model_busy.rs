//! Sothoth's `model_busy` refusal (503): the model asked for is not loaded and no card is free
//! to load it now. The client can wait for a card (the request sent again with
//! [`WAIT_HEADER`]), use a model that is loaded, or stop. Also the router's other model-name
//! refusals (`model_not_found`, `model_not_loaded`, `ondemand_unavailable`), whose message is
//! the thing to show.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;

use super::ChatError;

/// Sent with a chat request to queue for a card instead of getting `model_busy`.
pub const WAIT_HEADER: &str = "x-abhoth-wait";

/// The router's `error.type` values that are about the model name, not a failure of the server.
pub const MODEL_ERROR_TYPES: [&str; 4] = [
    "model_busy",
    "model_not_found",
    "model_not_loaded",
    "ondemand_unavailable",
];

static WAIT: AtomicBool = AtomicBool::new(false);

/// Whether chat requests of this process carry [`WAIT_HEADER`] (one user's choice for the
/// turn being retried; every client of the process sends it, the Lead's slot client included).
pub fn waiting() -> bool {
    WAIT.load(Ordering::SeqCst)
}

pub fn set_waiting(on: bool) {
    WAIT.store(on, Ordering::SeqCst);
}

/// [`set_waiting`]`(true)` until dropped.
pub struct WaitGuard(());

impl WaitGuard {
    pub fn on() -> Self {
        set_waiting(true);
        WaitGuard(())
    }
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        set_waiting(false);
    }
}

/// A parsed `model_busy` refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelBusy {
    /// The model that was asked for.
    pub model: String,
    /// Why no card can switch (the router's words: "card A is busy; card B is busy").
    pub reason: String,
    /// The names to ask for to get what is loaded now (no repeats, in card order).
    pub loaded: Vec<String>,
    /// The router's whole message.
    pub message: String,
}

/// The `error` object of a router refusal body, when it is JSON with one.
fn error_of(body: &str) -> Option<Value> {
    serde_json::from_str::<Value>(body.trim())
        .ok()?
        .get("error")
        .filter(|e| e.is_object())
        .cloned()
}

/// `body` (a 503's) as a `model_busy` refusal.
pub fn parse(status: u16, body: &str) -> Option<ModelBusy> {
    let e = error_of(body)?;
    if status != 503 || e["type"] != "model_busy" {
        return None;
    }
    let mut loaded: Vec<String> = Vec::new();
    for l in e["loaded"].as_array().into_iter().flatten() {
        if let Some(n) = l["name"].as_str().filter(|n| !n.is_empty())
            && !loaded.iter().any(|x| x == n)
        {
            loaded.push(n.to_string());
        }
    }
    Some(ModelBusy {
        model: e["model"].as_str().unwrap_or_default().to_string(),
        reason: e["reason"].as_str().unwrap_or_default().to_string(),
        loaded,
        message: e["message"].as_str().unwrap_or_default().to_string(),
    })
}

/// The router's own message when `body` is one of its model-name refusals
/// ([`MODEL_ERROR_TYPES`]): `(type, message)`.
pub fn model_refusal(body: &str) -> Option<(String, String)> {
    let e = error_of(body)?;
    let t = e["type"].as_str()?;
    if !MODEL_ERROR_TYPES.contains(&t) {
        return None;
    }
    let m = e["message"].as_str().filter(|m| !m.trim().is_empty())?;
    Some((t.to_string(), m.trim().to_string()))
}

impl ChatError {
    /// This error as the router's `model_busy` refusal, if that is what it is.
    pub fn model_busy(&self) -> Option<ModelBusy> {
        match self {
            ChatError::Http { status, body, .. } => parse(*status, body),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = r#"{"error":{"message":"flash-next is not loaded and no card is free to load it now (card A is busy; card B is busy); loaded now: qwen4-35b-a3b.","type":"model_busy","code":503,"retry_after":30,"model":"flash-next","reason":"card A is busy; card B is busy","loaded":[{"card":"A","model":"qwen4-35b-a3b","name":"qwen4-35b-a3b"},{"card":"B","model":"qwen4-35b-a3b","name":"qwen4-35b-a3b"}],"wait_header":"x-abhoth-wait"}}"#;

    #[test]
    fn a_model_busy_body_is_parsed_and_other_503s_are_not() {
        let b = parse(503, BODY).unwrap();
        assert_eq!(b.model, "flash-next");
        assert_eq!(b.reason, "card A is busy; card B is busy");
        assert_eq!(b.loaded, ["qwen4-35b-a3b"]);
        assert!(b.message.starts_with("flash-next is not loaded"));
        assert_eq!(parse(500, BODY), None);
        assert_eq!(
            parse(
                503,
                r#"{"error":{"message":"x","type":"service_unavailable"}}"#
            ),
            None
        );
        assert_eq!(parse(503, "<html>bad gateway</html>"), None);
        let e = ChatError::Http {
            status: 503,
            url: "http://r/v1/chat/completions".into(),
            body: BODY.into(),
        };
        assert_eq!(e.model_busy().unwrap().model, "flash-next");
        assert!(ChatError::NoModel.model_busy().is_none());
    }

    #[test]
    fn model_refusals_carry_the_routers_message() {
        let (t, m) = model_refusal(
            r#"{"error":{"message":"unknown model: model=x. Ask for `auto`.","type":"model_not_found","code":404}}"#,
        )
        .unwrap();
        assert_eq!(t, "model_not_found");
        assert!(m.contains("`auto`"));
        assert!(model_refusal(r#"{"error":{"message":"boom","type":"internal_error"}}"#).is_none());
        assert_eq!(model_refusal(BODY).unwrap().0, "model_busy");
    }

    #[test]
    fn a_503_model_busy_is_never_retried_as_a_down_server() {
        assert!(!crate::client::reconnect::is_retryable_status(503, BODY));
    }
}
