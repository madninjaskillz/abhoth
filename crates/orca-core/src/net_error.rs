//! Says why an HTTP request failed. reqwest's own text is "error sending request for url (…)"
//! for a refused connection, a failed name lookup, an untrusted certificate and a timeout alike;
//! the cause is in the error's `source()` chain, which this reads.
//!
//! Only `std`, `reqwest` and `webpki-root-certs` here: the Android app (its own workspace)
//! includes this file as is.

use std::error::Error;

/// Mozilla's root certificates as bundled in this build (webpki-root-certs), for when the
/// device's own store lacks one (an older system that has not fetched a newer root yet).
pub fn bundled_roots() -> Vec<reqwest::Certificate> {
    webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .filter_map(|c| reqwest::Certificate::from_der(c.as_ref()).ok())
        .collect()
}

/// The system's verifier (its store, revocation and policies) with the bundled roots trusted
/// too. Not for Android: reqwest's platform verifier there takes no extra roots.
#[cfg(not(target_os = "android"))]
pub fn with_bundled_roots(b: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    b.tls_certs_merge(bundled_roots())
}

/// A short reason (what to check first) and the full chain behind it, e.g.
/// "TLS: the server's certificate is not trusted (invalid peer certificate: UnknownIssuer)".
pub fn describe_http_error(e: &reqwest::Error) -> String {
    describe(e, e.is_timeout(), e.is_connect())
}

/// [`describe_http_error`] for any error chain; `timeout`/`connect` are what the client knows.
pub fn describe(e: &(dyn Error + 'static), timeout: bool, connect: bool) -> String {
    let chain = causes(e);
    let joined = chain.join(": ");
    let lower = joined.to_ascii_lowercase();
    let reason = if let Some(tls) = tls_reason(&chain) {
        tls
    } else if timeout || io_kind(e, std::io::ErrorKind::TimedOut) {
        if connect {
            "timed out connecting (nothing answered at that address)".into()
        } else {
            "timed out waiting for the server's answer".into()
        }
    } else if lower.contains("dns error")
        || lower.contains("failed to lookup address")
        || lower.contains("no such host")
        || lower.contains("name or service not known")
    {
        "could not look up the name (DNS)".into()
    } else if io_kind(e, std::io::ErrorKind::ConnectionRefused) {
        "connection refused (nothing listens on that port)".into()
    } else if io_kind(e, std::io::ErrorKind::HostUnreachable)
        || io_kind(e, std::io::ErrorKind::NetworkUnreachable)
    {
        "no route to the host (another network?)".into()
    } else if io_kind(e, std::io::ErrorKind::ConnectionReset)
        || io_kind(e, std::io::ErrorKind::ConnectionAborted)
        || lower.contains("connection closed")
    {
        "the connection was closed by the other end".into()
    } else if connect {
        "could not connect".into()
    } else {
        "the request failed".into()
    };
    if chain.is_empty() {
        reason
    } else {
        format!("{reason} ({joined})")
    }
}

/// The messages under the top one, deepest last; reqwest's wrappers that add nothing
/// ("client error (Connect)") and repeats are left out. The top one when there is nothing under it.
fn causes(e: &(dyn Error + 'static)) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = e.source();
    while let Some(c) = cur {
        let s = c.to_string();
        let noise = s.starts_with("client error (") || s.is_empty();
        if !noise && !out.iter().any(|o| o == &s) {
            out.push(s);
        }
        cur = c.source();
    }
    if out.is_empty() {
        let top = e.to_string();
        if !top.starts_with("error sending request") {
            out.push(top);
        }
    }
    out
}

/// "TLS: …" when a cause is rustls's (its messages are stable: "invalid peer certificate: …").
fn tls_reason(chain: &[String]) -> Option<String> {
    const MARKS: [&str; 4] = [
        "invalid peer certificate: ",
        "received fatal alert: ",
        "peer is incompatible: ",
        "peer misbehaved: ",
    ];
    let (mark, what) = chain.iter().find_map(|s| {
        MARKS
            .iter()
            .find_map(|m| s.find(m).map(|i| (*m, s[i + m.len()..].to_string())))
    })?;
    if mark != MARKS[0] {
        return Some(format!("TLS: the handshake failed ({what})"));
    }
    let lower = what.to_ascii_lowercase();
    Some(if what == "UnknownIssuer" {
        "TLS: the server's certificate is not trusted (unknown issuer: is the full chain served, \
         and is its root trusted here?)"
            .into()
    } else if lower.contains("expired") {
        "TLS: the server's certificate has expired (or this device's clock is wrong)".into()
    } else if lower.contains("notvalidforname") || lower.contains("not valid for name") {
        "TLS: the server's certificate is for another name".into()
    } else {
        format!("TLS: the server's certificate was refused ({what})")
    })
}

/// Whether an `io::Error` of `kind` is somewhere in the chain.
fn io_kind(e: &(dyn Error + 'static), kind: std::io::ErrorKind) -> bool {
    let mut cur: Option<&(dyn Error + 'static)> = Some(e);
    while let Some(c) = cur {
        if let Some(io) = c.downcast_ref::<std::io::Error>()
            && io.kind() == kind
        {
            return true;
        }
        cur = c.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt;

    #[derive(Debug)]
    struct E(&'static str, Option<Box<dyn Error + Send + Sync>>);
    impl fmt::Display for E {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.0)
        }
    }
    impl Error for E {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            self.1.as_deref().map(|e| e as &(dyn Error + 'static))
        }
    }
    fn wrap(top: &'static str, inner: impl Error + Send + Sync + 'static) -> E {
        E(top, Some(Box::new(inner)))
    }
    fn reqwestish(inner: impl Error + Send + Sync + 'static) -> E {
        wrap(
            "error sending request for url (https://hub.example/api/x)",
            wrap("client error (Connect)", inner),
        )
    }

    #[test]
    fn an_untrusted_certificate_says_so() {
        let io = std::io::Error::other(E("invalid peer certificate: UnknownIssuer", None));
        let s = describe(&reqwestish(io), false, true);
        assert!(
            s.starts_with("TLS: the server's certificate is not trusted"),
            "{s}"
        );
        assert!(
            s.ends_with("(invalid peer certificate: UnknownIssuer)"),
            "{s}"
        );
        assert!(!s.contains("client error"), "{s}");
    }

    #[test]
    fn other_certificate_problems_name_themselves() {
        let io = std::io::Error::other(E("invalid peer certificate: Expired", None));
        assert!(
            describe(&reqwestish(io), false, true)
                .starts_with("TLS: the server's certificate has expired")
        );
        let io = std::io::Error::other(E("received fatal alert: HandshakeFailure", None));
        assert!(
            describe(&reqwestish(io), false, true)
                .starts_with("TLS: the handshake failed (HandshakeFailure)")
        );
    }

    #[test]
    fn refused_unreachable_and_timeouts() {
        let refused = std::io::Error::from(std::io::ErrorKind::ConnectionRefused);
        let s = describe(&reqwestish(wrap("tcp connect error", refused)), false, true);
        assert!(s.starts_with("connection refused"), "{s}");
        let unreach = std::io::Error::from(std::io::ErrorKind::HostUnreachable);
        let s = describe(&reqwestish(wrap("tcp connect error", unreach)), false, true);
        assert!(s.starts_with("no route to the host"), "{s}");
        let s = describe(&reqwestish(E("operation timed out", None)), true, false);
        assert!(
            s.starts_with("timed out waiting for the server's answer"),
            "{s}"
        );
        assert!(s.ends_with("(operation timed out)"), "{s}");
        let s = describe(
            &reqwestish(E("dns error: failed to lookup address information", None)),
            false,
            true,
        );
        assert!(s.starts_with("could not look up the name (DNS)"), "{s}");
    }

    #[test]
    fn a_lone_error_keeps_its_own_text() {
        assert_eq!(
            describe(&E("boom", None), false, false),
            "the request failed (boom)"
        );
        assert_eq!(
            describe(&E("error sending request for url (x)", None), false, false),
            "the request failed"
        );
    }

    #[tokio::test]
    async fn a_real_refused_connection_and_timeout() {
        // A port nothing listens on: bind, note it, close.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let e = reqwest::get(format!("http://127.0.0.1:{port}/"))
            .await
            .unwrap_err();
        let s = describe_http_error(&e);
        assert!(s.starts_with("connection refused"), "{s}");

        // A server that accepts and never answers.
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let hold = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((s, _)) = l.accept().await {
                held.push(s);
            }
        });
        let e = reqwest::Client::new()
            .get(format!("http://{addr}/"))
            .timeout(std::time::Duration::from_millis(300))
            .send()
            .await
            .unwrap_err();
        let s = describe_http_error(&e);
        assert!(
            s.starts_with("timed out waiting for the server's answer"),
            "{s}"
        );
        hold.abort();
    }
}
