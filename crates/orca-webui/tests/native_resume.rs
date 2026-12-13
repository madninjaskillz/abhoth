//! Restore tabs on launch: a project session saves its conversation after each turn, and a new
//! session given that file shows the old chat and sends the old conversation to the model.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use orca_abstractions::ToolContext;
use orca_core::agent::{AgentSession, ToolRegistry};
use orca_core::client::{ServedModels, client_from_config};
use orca_core::config::OrcaConfig;
use orca_core::live::{LiveEventBus, types};
use orca_core::session::SessionManager;
use orca_testkit::{FakeOpenAi, Reply};
use orca_webui::native::AgentLiveSession;
use orca_webui::{LiveSession, SavedSession};
use serde_json::Value;

fn config(base_url: &str) -> OrcaConfig {
    let mut c = OrcaConfig::default();
    c.lm_studio.base_url = base_url.to_string();
    c.lm_studio.api_key = "k".into();
    c.lm_studio.models = vec!["m".into()];
    c.lm_studio.native_tool_calling = true;
    c.agent.verification_mode = "off".into();
    c.permissions.auto_approve_all = true;
    c
}

fn session(config: OrcaConfig, cwd: &std::path::Path) -> AgentSession {
    let client = client_from_config(&config, Arc::new(ServedModels::new())).unwrap();
    let mut s = AgentSession::new(config, client, ToolRegistry::new(), ToolContext::new(cwd));
    s.retry_base_delay = Duration::from_millis(1);
    s.failover_delay = Duration::from_millis(1);
    s
}

/// Run one prompt to its turn end.
async fn turn(live: &AgentLiveSession, bus: &Arc<LiveEventBus>, text: &str) {
    let ended = Arc::new(Mutex::new(false));
    let flag = ended.clone();
    let _sub = bus.subscribe(move |e| {
        if e.kind == types::TURN_END {
            *flag.lock().unwrap() = true;
        }
    });
    assert!(live.submit_prompt(text, "web").await.is_none());
    for _ in 0..400 {
        if *ended.lock().unwrap() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("no turn end for {text}");
}

fn texts(body: &Value) -> Vec<(String, String)> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["role"].as_str().unwrap_or_default().to_string(),
                m["content"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_saved_tab_resumes_with_its_chat_and_the_models_context() {
    let work = tempfile::tempdir().unwrap();
    let sessions = work.path().join("sessions");

    // The first launch: a tab whose conversation is kept as tab00001.
    let first_server = FakeOpenAi::start(vec![Reply::text("Noted: the word is PELICAN.")]).await;
    let bus = Arc::new(LiveEventBus::new());
    let live = AgentLiveSession::start(
        session(config(&first_server.base_url()), work.path()),
        bus.clone(),
        "worker",
    );
    live.keep_saved(SavedSession {
        dir: sessions.clone(),
        id: "tab00001".into(),
        restored: None,
        notice: None,
        warn: false,
    });
    turn(&live, &bus, "Remember the word PELICAN.").await;
    live.shutdown().await;

    let data = SessionManager::with_dir(&sessions)
        .load("tab00001")
        .unwrap()
        .expect("saved after the turn");
    assert_eq!(data.messages.len(), 2);
    assert_eq!(
        data.working_directory.as_deref(),
        Some(work.path().display().to_string().as_str()),
        "saved with the tab's folder, not the process's"
    );
    assert!(data.system_prompt.is_some());

    // The next launch: a new session, given the file.
    let server = FakeOpenAi::start(vec![Reply::text("The word was PELICAN.")]).await;
    let bus = Arc::new(LiveEventBus::new());
    let live = AgentLiveSession::start(
        session(config(&server.base_url()), work.path()),
        bus.clone(),
        "worker",
    );
    live.keep_saved(SavedSession {
        dir: sessions.clone(),
        id: "tab00001".into(),
        restored: Some(data),
        notice: Some("Resumed.".into()),
        warn: false,
    });

    // The old chat shows before any prompt, then the notice.
    let snap = live.get_snapshot().await.unwrap();
    assert_eq!(snap.session_id.as_deref(), Some("tab00001"));
    let kinds: Vec<&str> = snap.history.iter().map(|h| h.kind.as_str()).collect();
    assert_eq!(kinds, vec!["user", "assistant", "notice"]);
    assert_eq!(
        snap.history[0].text.as_deref(),
        Some("Remember the word PELICAN.")
    );
    assert_eq!(snap.history[2].text.as_deref(), Some("Resumed."));
    assert!(!snap.history[2].is_error);

    // The model gets the old conversation with the new prompt.
    turn(&live, &bus, "Which word?").await;
    let reqs = server.requests();
    assert_eq!(reqs.len(), 1);
    let sent = texts(&reqs[0].body);
    assert_eq!(sent[0].0, "system");
    assert_eq!(
        sent[1..].to_vec(),
        vec![
            ("user".into(), "Remember the word PELICAN.".into()),
            ("assistant".into(), "Noted: the word is PELICAN.".into()),
            ("user".into(), "Which word?".into()),
        ]
    );

    // The notice stays where the restored part ends; the file has the whole conversation.
    let snap = live.get_snapshot().await.unwrap();
    let kinds: Vec<&str> = snap.history.iter().map(|h| h.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec!["user", "assistant", "notice", "user", "assistant"]
    );
    let again = SessionManager::with_dir(&sessions)
        .load("tab00001")
        .unwrap()
        .unwrap();
    assert_eq!(again.messages.len(), 4);
    live.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_saved_with_auto_save_off_or_without_a_keep() {
    let work = tempfile::tempdir().unwrap();
    let sessions = work.path().join("sessions");
    let server = FakeOpenAi::start(vec![Reply::text("one"), Reply::text("two")]).await;

    // No keep_saved: nothing on disk, no session id.
    let bus = Arc::new(LiveEventBus::new());
    let live = AgentLiveSession::start(
        session(config(&server.base_url()), work.path()),
        bus.clone(),
        "worker",
    );
    turn(&live, &bus, "hi").await;
    assert!(live.get_snapshot().await.unwrap().session_id.is_none());
    live.shutdown().await;

    // session.autoSave off: kept, but not written.
    let mut c = config(&server.base_url());
    c.session.auto_save = false;
    let bus = Arc::new(LiveEventBus::new());
    let live = AgentLiveSession::start(session(c, work.path()), bus.clone(), "worker");
    live.keep_saved(SavedSession {
        dir: sessions.clone(),
        id: "tab00002".into(),
        restored: None,
        notice: None,
        warn: false,
    });
    turn(&live, &bus, "hi again").await;
    assert!(!sessions.join("tab00002.json").exists());
    live.shutdown().await;
}

/// `/clear` in a kept tab: the old conversation stays saved under its id, the tab saves to a
/// new one from now on, and the snapshot is empty.
#[tokio::test(flavor = "multi_thread")]
async fn clear_keeps_the_old_conversation_and_saves_the_new_one_apart() {
    let work = tempfile::tempdir().unwrap();
    let sessions = work.path().join("sessions");
    let server =
        FakeOpenAi::start(vec![Reply::text("Noted: PELICAN."), Reply::text("Hello.")]).await;
    let bus = Arc::new(LiveEventBus::new());
    let live = AgentLiveSession::start(
        session(config(&server.base_url()), work.path()),
        bus.clone(),
        "worker",
    );
    live.keep_saved(SavedSession {
        dir: sessions.clone(),
        id: "tab00001".into(),
        restored: None,
        notice: None,
        warn: false,
    });
    turn(&live, &bus, "Remember the word PELICAN.").await;

    let r = live.run_command("clear", "").await;
    assert!(r.ok, "{r:?}");
    let new_id = r.session_id.expect("a new id");
    assert_ne!(new_id, "tab00001");
    let snap = live.get_snapshot().await.unwrap();
    assert_eq!(snap.session_id.as_deref(), Some(new_id.as_str()));
    assert!(snap.history.is_empty());

    turn(&live, &bus, "Hi.").await;
    live.shutdown().await;
    let store = SessionManager::with_dir(&sessions);
    let old = store.load("tab00001").unwrap().expect("the old one stays");
    assert_eq!(old.messages.len(), 2);
    let new = store.load(&new_id).unwrap().expect("the new one is saved");
    assert_eq!(new.messages.len(), 2);
    assert!(
        texts(&server.requests()[1].body)
            .iter()
            .all(|(_, t)| !t.contains("PELICAN"))
    );
}
