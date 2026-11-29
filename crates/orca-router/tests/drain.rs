//! Graceful drain (docs/GRACEFUL-RESTART.md): `abhoth-router` on SIGTERM stops accepting at
//! once, lets a stream in flight run to its end, then exits; a stream that outlasts
//! `ABHOTH_DRAIN_SECONDS` is cut at the limit.
#![cfg(unix)]

mod common;

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::*;
use futures_util::StreamExt;
use serde_json::json;

struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// The router binary on `port` over the two fakes' config, with this drain limit.
async fn start(fake: &Fake, drain_secs: u64) -> (Proc, String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let cfg = two_cards(&fake.url(), &fake.url(), None, dir.path());
    let path = dir.path().join("router.json");
    std::fs::write(&path, serde_json::to_string(&cfg).unwrap()).unwrap();
    let port = free_port();
    let child = Command::new(env!("CARGO_BIN_EXE_abhoth-router"))
        .args(["--config", path.to_str().unwrap()])
        .args([
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--mdns",
            "off",
        ])
        .env("ABHOTH_DRAIN_SECONDS", drain_secs.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let url = format!("http://127.0.0.1:{port}");
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(r) = http().get(format!("{url}/health")).send().await
            && r.status().is_success()
        {
            break;
        }
        assert!(Instant::now() < until, "the router did not start");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    (Proc(child), url, dir)
}

fn sigterm(p: &Proc) {
    let ok = Command::new("kill")
        .args(["-TERM", &p.0.id().to_string()])
        .status()
        .unwrap()
        .success();
    assert!(ok);
}

/// Wait for the process to exit; its status, or None after `limit`.
async fn exited(p: &mut Proc, limit: Duration) -> Option<std::process::ExitStatus> {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        if let Some(s) = p.0.try_wait().unwrap() {
            return Some(s);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    None
}

#[tokio::test]
async fn sigterm_refuses_new_connections_and_finishes_the_stream_in_flight() {
    // 30 tokens, 100 ms apart: the stream runs about 3 s.
    let fake = Fake::start(|_| {
        let mut events: Vec<(u64, String)> = (0..30)
            .map(|i| {
                (
                    100,
                    format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"t{i} \"}}}}]}}\n\n"),
                )
            })
            .collect();
        events.push((0, "data: [DONE]\n\n".into()));
        Reply::Sse(events)
    })
    .await;
    let (mut p, url, _dir) = start(&fake, 30).await;

    let resp = http()
        .post(format!("{url}/v1/chat/completions"))
        .json(&json!({"model": "jarvis-brain", "stream": true,
                      "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let mut body = resp.bytes_stream();
    let first = body.next().await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&first).contains("t0"));

    let signalled = Instant::now();
    sigterm(&p);
    tokio::time::sleep(Duration::from_millis(300)).await;
    // New connections are refused (the client retries until the next process answers).
    let refused = reqwest::Client::new()
        .get(format!("{url}/health"))
        .timeout(Duration::from_secs(2))
        .send()
        .await;
    match refused {
        Err(e) => assert!(e.is_connect(), "not a refused connection: {e}"),
        Ok(r) => panic!("a new request was answered while draining: {}", r.status()),
    }
    assert!(
        p.0.try_wait().unwrap().is_none(),
        "exited before the stream ended"
    );

    // The stream in flight runs to its end.
    let mut text = String::from_utf8_lossy(&first).to_string();
    while let Some(chunk) = body.next().await {
        text.push_str(&String::from_utf8_lossy(
            &chunk.expect("the stream broke off"),
        ));
    }
    assert!(text.contains("t29 "), "{text}");
    assert!(text.contains("[DONE]"), "{text}");

    // Then the router stops on its own, well before the limit.
    let status = exited(&mut p, Duration::from_secs(10))
        .await
        .expect("still running after the drain");
    assert!(status.success(), "{status:?}");
    assert!(signalled.elapsed() < Duration::from_secs(15));
}

#[tokio::test]
async fn a_stream_longer_than_the_drain_limit_is_cut_at_the_limit() {
    let fake = Fake::start(|_| Reply::Endless).await;
    let (mut p, url, _dir) = start(&fake, 2).await;
    let resp = http()
        .post(format!("{url}/v1/chat/completions"))
        .json(&json!({"model": "jarvis-brain", "stream": true,
                      "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    let mut body = resp.bytes_stream();
    body.next().await.unwrap().unwrap();
    let signalled = Instant::now();
    sigterm(&p);
    let status = exited(&mut p, Duration::from_secs(15))
        .await
        .expect("still running long after the drain limit");
    let took = signalled.elapsed();
    assert!(status.success(), "{status:?}");
    assert!(
        took >= Duration::from_secs(2),
        "stopped before the limit: {took:?}"
    );
    assert!(took < Duration::from_secs(10), "{took:?}");
}
