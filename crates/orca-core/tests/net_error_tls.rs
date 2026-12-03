//! A local HTTPS server whose chain reaches the trusted root only through a cross-sign, like
//! Let's Encrypt's newer hierarchy (leaf ← intermediate ← new root, cross-signed by the old root),
//! and what `net_error` says when the client trusts none of it.
//!
//! The fixtures (tests/fixtures/tls, test-only keys, ECDSA P-384, valid to 2126) were made with
//! openssl: "Test Old Root" (self-signed) cross-signs "Test New Root", which signs
//! "Test Intermediate", which signs the leaf for localhost / 127.0.0.1. `cross-chain.pem` is
//! what the server sends: leaf, intermediate, new root as cross-signed by the old one.

use std::sync::Arc;

use orca_core::net_error::describe_http_error;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const CHAIN: &[u8] = include_bytes!("fixtures/tls/cross-chain.pem");
const KEY: &[u8] = include_bytes!("fixtures/tls/leaf-key.pem");
const OLD_ROOT: &[u8] = include_bytes!("fixtures/tls/old-root.pem");
const UNRELATED_ROOT: &[u8] = include_bytes!("fixtures/tls/unrelated-root.pem");

/// Serves `200 ok` over TLS on 127.0.0.1 until the test ends; the port.
async fn serve() -> u16 {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(CHAIN)
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(certs.len(), 3);
    let key = PrivateKeyDer::from_pem_slice(KEY).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = l.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut buf = [0u8; 4096];
                let _ = tls.read(&mut buf).await;
                let _ = tls
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
                let _ = tls.shutdown().await;
            });
        }
    });
    port
}

fn client(root: &[u8]) -> reqwest::Client {
    reqwest::Client::builder()
        .tls_certs_only([reqwest::Certificate::from_pem(root).unwrap()])
        .build()
        .unwrap()
}

#[tokio::test]
async fn a_chain_through_a_cross_signed_root_is_trusted_by_the_old_root() {
    let port = serve().await;
    let r = client(OLD_ROOT)
        .get(format!("https://localhost:{port}/"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.text().await.unwrap(), "ok");
}

#[tokio::test]
async fn an_untrusted_chain_says_why() {
    let port = serve().await;
    let e = client(UNRELATED_ROOT)
        .get(format!("https://localhost:{port}/"))
        .send()
        .await
        .unwrap_err();
    // reqwest's own text hides the cause...
    assert!(e.to_string().starts_with("error sending request"), "{e}");
    // ...which the description names.
    let s = describe_http_error(&e);
    assert!(
        s.starts_with("TLS: the server's certificate is not trusted"),
        "{s}"
    );
    assert!(s.contains("UnknownIssuer"), "{s}");
}

#[tokio::test]
async fn the_bundled_roots_do_not_trust_a_private_chain() {
    // The bundled roots are public CAs only: a private chain stays untrusted (and the list is
    // not empty, so a device whose own store is unreadable still reaches public servers).
    assert!(orca_core::net_error::bundled_roots().len() > 100);
    let port = serve().await;
    let e = reqwest::Client::builder()
        .tls_certs_only(orca_core::net_error::bundled_roots())
        .build()
        .unwrap()
        .get(format!("https://localhost:{port}/"))
        .send()
        .await
        .unwrap_err();
    assert!(describe_http_error(&e).starts_with("TLS: the server's certificate is not trusted"));
}
