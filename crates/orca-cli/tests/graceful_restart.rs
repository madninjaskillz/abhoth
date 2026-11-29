//! A model server that restarts under a running turn (docs/GRACEFUL-RESTART.md): a fake Sothoth
//! (a TCP proxy in front of the fake model server) that refuses connections for a while, or
//! dies mid-stream and comes back. The turn completes, no tool call runs twice and no streamed
//! text shows twice.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use orca_abstractions::ToolContext;
use orca_core::agent::{AgentObserver, AgentSession, TurnEnd};
use orca_core::client::{ServedModels, client_from_config};
use orca_core::config::OrcaConfig;
use orca_testkit::{FakeOpenAi, Reply};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

/// A fake Sothoth on a fixed port: forwards to `upstream` while up; down, the port refuses
/// connections and every connection in flight is cut (a restart).
struct Restarting {
    port: u16,
    upstream: SocketAddr,
    tasks: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl Restarting {
    fn new(upstream: SocketAddr) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        Self {
            port,
            upstream,
            tasks: Arc::default(),
        }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}/v1", self.port)
    }

    async fn up(&self) {
        let l = tokio::net::TcpListener::bind(("127.0.0.1", self.port))
            .await
            .unwrap();
        let (upstream, tasks) = (self.upstream, self.tasks.clone());
        let accept = tokio::spawn(async move {
            while let Ok((mut client, _)) = l.accept().await {
                let conn = tokio::spawn(async move {
                    if let Ok(mut server) = tokio::net::TcpStream::connect(upstream).await {
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                    }
                });
                tasks.lock().unwrap().push(conn);
            }
        });
        self.tasks.lock().unwrap().push(accept);
    }

    /// Stop: the listener closes (refused) and the connections in flight are reset.
    fn down(&self) {
        for t in self.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
    }
}

fn config(base_url: String) -> OrcaConfig {
    let mut config = OrcaConfig::default();
    config.lm_studio.base_url = base_url;
    config.lm_studio.api_key = "k".into();
    config.lm_studio.models = vec!["model-a".into()];
    config.lm_studio.native_tool_calling = true;
    config.agent.verification_mode = "off".into();
    config.permissions.auto_approve_all = true;
    config
}

fn session(config: OrcaConfig, work: &std::path::Path) -> AgentSession {
    let client = client_from_config(&config, Arc::new(ServedModels::new())).unwrap();
    let registry = orca_cli::build_registry(&config);
    let mut s = AgentSession::new(config, client, registry, ToolContext::new(work));
    s.retry_base_delay = Duration::from_millis(1);
    s.failover_delay = Duration::from_millis(1);
    s.set_system_prompt("system".into());
    s
}

/// What a UI shows: the streamed text with retractions applied, and the notices.
#[derive(Default)]
struct Screen {
    text: String,
    notices: Vec<String>,
    reconnecting: Vec<String>,
    tools: Vec<String>,
}

impl AgentObserver for Screen {
    fn on_text(&mut self, text: &str) {
        self.text.push_str(text);
    }
    fn on_tool_start(&mut self, call: &orca_core::client::ToolCall) {
        self.tools.push(call.name.clone());
    }
    fn on_notice(&mut self, message: &str) {
        self.notices.push(message.to_string());
    }
    fn on_reconnecting(&mut self, status: &str) {
        self.reconnecting.push(status.to_string());
    }
    fn on_retract(&mut self, assistant: usize, _reasoning: usize) {
        let units: Vec<u16> = self.text.encode_utf16().collect();
        let keep = units.len().saturating_sub(assistant);
        self.text = String::from_utf16_lossy(&units[..keep]);
    }
}

fn write_call(path: &str, content: &str) -> Reply {
    Reply::tool("write_file", json!({"path": path, "content": content}))
}

/// Each request's last message, for failure messages.
fn lasts(reqs: &[orca_testkit::Recorded]) -> Vec<String> {
    reqs.iter()
        .map(|r| {
            let m = r.body["messages"].as_array().unwrap().last().unwrap();
            format!("{}: {}", m["role"], m["content"])
        })
        .collect()
}

fn tool_results(body: &Value) -> usize {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .count()
}

#[tokio::test]
async fn a_router_that_refuses_connections_for_20_s_is_waited_for() {
    let fake = FakeOpenAi::start(vec![
        write_call("out.txt", "once"),
        Reply::text("Wrote out.txt."),
    ])
    .await;
    let router = Arc::new(Restarting::new(fake.addr));
    // Down when the turn starts; back 20 s later.
    let r = router.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(20)).await;
        r.up().await;
    });
    let work = tempfile::tempdir().unwrap();
    let mut s = session(config(router.base_url()), work.path());
    let mut screen = Screen::default();
    let started = std::time::Instant::now();
    let end = s.run_turn("write the file", &mut screen).await.unwrap();
    assert_eq!(end, TurnEnd::Done);
    assert!(started.elapsed() >= Duration::from_secs(19));
    assert_eq!(
        std::fs::read_to_string(work.path().join("out.txt")).unwrap(),
        "once"
    );
    assert_eq!(s.tool_call_history.len(), 1);
    // The call, its result back, and the final-summary request (the reply was short).
    assert_eq!(fake.requests().len(), 3, "{:?}", lasts(&fake.requests()));
    // A quiet status line, then (about every 30 s) another; never an error.
    assert!(
        screen.reconnecting[0].starts_with("Model server not answering"),
        "{:?}",
        screen.reconnecting
    );
    assert!(
        screen.notices.iter().all(|n| !n.contains("failed")),
        "{:?}",
        screen.notices
    );
    assert!(screen.text.starts_with("Wrote out.txt."), "{}", screen.text);
}

#[tokio::test]
async fn a_router_restart_mid_stream_asks_again_without_doubling_text_or_tool_calls() {
    let intro = "Let me write the file now, it only takes a moment.";
    let fake = FakeOpenAi::start(vec![
        // Cut by the restart after a few pieces of text, before its tool call arrives.
        Reply {
            text: intro.into(),
            chunk_delay_ms: 100,
            ..write_call("out.txt", "once")
        },
        // Asked again: the same reply, whole.
        Reply {
            text: intro.into(),
            ..write_call("out.txt", "once")
        },
        Reply::text("Done."),
    ])
    .await;
    let router = Arc::new(Restarting::new(fake.addr));
    router.up().await;
    let r = router.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(450)).await;
        r.down();
        tokio::time::sleep(Duration::from_secs(3)).await;
        r.up().await;
    });
    let work = tempfile::tempdir().unwrap();
    let mut s = session(config(router.base_url()), work.path());
    let mut screen = Screen::default();
    let end = s.run_turn("write the file", &mut screen).await.unwrap();
    assert_eq!(end, TurnEnd::Done);

    let reqs = fake.requests();
    assert_eq!(
        reqs.len(),
        4,
        "the cut request, its retry, the tool result back, the final summary: {:?}",
        lasts(&reqs)
    );
    // The retry is the same request: the partial reply was never added to the conversation.
    assert_eq!(reqs[0].body["messages"], reqs[1].body["messages"]);
    // The tool ran once, and its one result went back.
    assert_eq!(s.tool_call_history.len(), 1);
    assert_eq!(screen.tools, vec!["write_file".to_string()]);
    assert_eq!(tool_results(&reqs[2].body), 1);
    assert_eq!(
        std::fs::read_to_string(work.path().join("out.txt")).unwrap(),
        "once"
    );
    // No text twice: the cut stream's text was taken back.
    assert!(
        screen.text.starts_with(&format!("{intro}Done.")),
        "{}",
        screen.text
    );
    assert_eq!(screen.text.matches(intro).count(), 1, "{}", screen.text);
    assert!(
        screen
            .reconnecting
            .iter()
            .any(|n| n.contains("dropped mid-reply")),
        "{:?}",
        screen.reconnecting
    );
}

#[tokio::test]
async fn a_router_that_stays_down_ends_the_turn_with_a_clear_error() {
    let fake = FakeOpenAi::start(vec![Reply::text("never")]).await;
    let router = Restarting::new(fake.addr);
    let work = tempfile::tempdir().unwrap();
    let mut s = session(config(router.base_url()), work.path());
    // A short window keeps the test short; the default is 90 s.
    s.client.settings_mut().reconnect_window = Duration::from_secs(3);
    let err = s
        .run_turn("q", &mut Screen::default())
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("restarting or down"), "{err}");
    assert!(!err.contains("error sending request for url"), "{err}");
    assert!(fake.requests().is_empty());
}
