//! Extra HTTP headers for the chat requests made inside one future ([`with_headers`]): how an
//! agent's lane client tells the router which lease a request belongs to
//! (`x-abhoth-slot-key`, so it goes to the leased card) and that it may not switch a card
//! (`x-abhoth-no-switch`), without a header field on every request type. The OpenAI-compatible
//! client adds them when it sends ([`current`]).

use std::future::Future;

tokio::task_local! {
    static HEADERS: Vec<(String, String)>;
}

/// Run `fut` with `headers` added to every chat request it sends (nested calls add theirs to
/// the outer ones).
pub async fn with_headers<F: Future>(headers: Vec<(String, String)>, fut: F) -> F::Output {
    if headers.is_empty() {
        return fut.await;
    }
    let mut all = current();
    all.extend(headers);
    HEADERS.scope(all, fut).await
}

/// The headers in force here (none outside [`with_headers`]).
pub fn current() -> Vec<(String, String)> {
    HEADERS.try_with(Clone::clone).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn headers_hold_inside_the_future_only_and_nest() {
        assert!(current().is_empty());
        let inner = with_headers(vec![("a".into(), "1".into())], async {
            with_headers(vec![("b".into(), "2".into())], async { current() }).await
        })
        .await;
        assert_eq!(
            inner,
            [("a".to_string(), "1".to_string()), ("b".into(), "2".into())]
        );
        assert!(current().is_empty());
    }
}
