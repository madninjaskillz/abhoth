//! The native web session beyond running turns: ask_user questions answered in the browser,
//! the project settings page, and switching a project session's profile / mode.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::Host;
use orca_abstractions::ToolContext;
use orca_core::agent::{AgentSession, ToolRegistry};
use orca_core::client::{ServedModels, client_from_config};
use orca_core::config::OrcaConfig;
use orca_core::live::{LiveChoice, LiveEventBus, LiveQuestion, types};
use orca_testkit::{FakeOpenAi, Reply};
use orca_webui::LiveSession;
use orca_webui::native::{AgentLiveSession, NativeOptions, QuestionBroker, Rebuilt};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

type Seen = Arc<Mutex<Vec<(String, Value)>>>;
type Asked = Arc<Mutex<Vec<(Option<String>, Option<String>)>>>;

struct Asker(Arc<QuestionBroker>);

#[async_trait::async_trait]
impl orca_tools_utility::UserPrompter for Asker {
    async fn ask(&self, question: &str, options: &[String]) -> Result<String, String> {
        self.0.ask(question, options).await
    }

    /// As the web UI host asks: every question at once, with its structure.
    async fn ask_questions(
        &self,
        questions: &[orca_tools_utility::AskQuestion],
    ) -> Result<Vec<String>, orca_tools_utility::AskError> {
        let live = questions
            .iter()
            .map(|q| {
                let choices = q
                    .options
                    .iter()
                    .map(|o| LiveChoice {
                        label: o.label.clone(),
                        description: o.description.clone(),
                    })
                    .collect();
                LiveQuestion::asking(&q.question, &q.header, q.multi_select, choices)
            })
            .collect();
        self.0
            .ask_all(live)
            .await
            .map_err(orca_tools_utility::AskError::Failed)
    }
}

fn config(base_url: &str, model: &str) -> OrcaConfig {
    let mut c = OrcaConfig::default();
    c.lm_studio.base_url = base_url.to_string();
    c.lm_studio.api_key = "k".into();
    c.lm_studio.models = vec![model.into()];
    c.lm_studio.native_tool_calling = true;
    c.agent.verification_mode = "off".into();
    c.permissions.auto_approve_all = true;
    c
}

fn session(
    config: OrcaConfig,
    cwd: &std::path::Path,
    questions: &Arc<QuestionBroker>,
) -> AgentSession {
    let client = client_from_config(&config, Arc::new(ServedModels::new())).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register_all(orca_tools_utility::interactive_tools(Some(Arc::new(
        Asker(questions.clone()),
    ))));
    let mut s = AgentSession::new(config, client, registry, ToolContext::new(cwd));
    s.retry_base_delay = Duration::from_millis(1);
    s.failover_delay = Duration::from_millis(1);
    s
}

fn recorder(bus: &Arc<LiveEventBus>) -> (Seen, impl Drop) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let sub = bus.subscribe(move |e| sink.lock().unwrap().push((e.kind.clone(), e.data.clone())));
    (seen, sub)
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..400 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn ask_user_goes_to_the_browser_and_the_answer_goes_back_to_the_model() {
    let server = FakeOpenAi::start(vec![
        Reply::tool(
            "ask_user",
            json!({"question": "Which colour?", "options": ["red", "blue"]}),
        ),
        Reply::text("Blue it is, then; I will use blue everywhere from now on."),
    ])
    .await;
    let work = tempfile::tempdir().unwrap();
    let bus = Arc::new(LiveEventBus::new());
    let questions = Arc::new(QuestionBroker::new(bus.clone()));
    let (seen, _sub) = recorder(&bus);
    let live = AgentLiveSession::start_with(
        session(config(&server.base_url(), "m"), work.path(), &questions),
        bus.clone(),
        "headless",
        NativeOptions {
            questions: Some(questions.clone()),
            ..Default::default()
        },
    );
    assert!(live.submit_prompt("pick a colour", "web").await.is_none());
    until("the question", || !questions.pending().is_empty()).await;
    let snap = live.get_snapshot().await.unwrap();
    let pending = snap.pending_questions.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, "q0001");
    assert_eq!(pending[0].question, "Which colour?");
    assert_eq!(pending[0].options, vec!["red", "blue"]);

    assert!(!live.answer_question("q0001", "   ").await, "empty answer");
    assert!(!live.answer_question("q9999", "blue").await, "unknown id");
    assert!(live.answer_question("q0001", " blue ").await);
    until("the turn end", || {
        seen.lock()
            .unwrap()
            .iter()
            .any(|(k, _)| k == types::TURN_END)
    })
    .await;
    let reqs = server.requests();
    assert_eq!(reqs.len(), 2);
    let tool_msg = reqs[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap()
        .clone();
    assert!(
        tool_msg["content"].as_str().unwrap().contains("blue"),
        "{tool_msg}"
    );
    let events = seen.lock().unwrap().clone();
    let asked = events.iter().find(|(k, _)| k == types::QUESTION).unwrap();
    assert_eq!(
        asked.1,
        json!({"id": "q0001", "question": "Which colour?", "options": ["red", "blue"],
               "choices": [{"label": "red"}, {"label": "blue"}]})
    );
    let resolved = events
        .iter()
        .find(|(k, _)| k == types::QUESTION_RESOLVED)
        .unwrap();
    assert_eq!(resolved.1, json!({"id": "q0001", "answer": "blue"}));
    live.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn several_questions_wait_in_the_browser_together_with_their_structure() {
    let server = FakeOpenAi::start(vec![
        Reply::tool(
            "ask_user",
            json!({"questions": [
                {"question": "Which colour?", "header": "Colour", "options": [
                    {"label": "Blue (Recommended)", "description": "Calm, and on brand"},
                    {"label": "Red", "description": "Loud"}
                ]},
                {"question": "Which sizes?", "multiSelect": true, "options": ["S", "M", "L"]}
            ]}),
        ),
        Reply::text("Done."),
    ])
    .await;
    let work = tempfile::tempdir().unwrap();
    let bus = Arc::new(LiveEventBus::new());
    let questions = Arc::new(QuestionBroker::new(bus.clone()));
    let (seen, _sub) = recorder(&bus);
    let live = AgentLiveSession::start_with(
        session(config(&server.base_url(), "m"), work.path(), &questions),
        bus.clone(),
        "headless",
        NativeOptions {
            questions: Some(questions.clone()),
            ..Default::default()
        },
    );
    assert!(live.submit_prompt("pick", "web").await.is_none());
    // Both questions are shown at once.
    until("both questions", || questions.pending().len() == 2).await;
    let pending = live
        .get_snapshot()
        .await
        .unwrap()
        .pending_questions
        .unwrap();
    let colour = &pending[0];
    assert_eq!(colour.id, "q0001");
    assert_eq!(colour.header, "Colour");
    assert!(!colour.multi_select);
    assert_eq!(
        colour.options,
        ["Blue (Recommended) — Calm, and on brand", "Red — Loud"]
    );
    assert_eq!(colour.choices[0].label, "Blue (Recommended)");
    assert_eq!(colour.choices[0].description, "Calm, and on brand");
    assert!(pending[1].multi_select);
    assert_eq!(pending[1].header, "");

    // An older web UI sends the option's whole line; a newer one the labels, joined.
    assert!(live.answer_question("q0001", "Red — Loud").await);
    assert!(live.answer_question("q0002", "S, L").await);
    until("the turn end", || {
        seen.lock()
            .unwrap()
            .iter()
            .any(|(k, _)| k == types::TURN_END)
    })
    .await;
    let reqs = server.requests();
    let tool_msg = reqs[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap()["content"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        tool_msg.contains(r#""Which colour?"="Red""#)
            && tool_msg.contains(r#""Which sizes?"="S, L""#),
        "{tool_msg}"
    );
    let asked = seen
        .lock()
        .unwrap()
        .iter()
        .find(|(k, d)| k == types::QUESTION && d["id"] == "q0002")
        .unwrap()
        .1
        .clone();
    assert_eq!(asked["multiSelect"], true);
    assert_eq!(
        asked["choices"],
        json!([{"label": "S"}, {"label": "M"}, {"label": "L"}])
    );
    assert!(asked.get("header").is_none());
    live.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_turn_withdraws_its_question() {
    let server = FakeOpenAi::start(vec![Reply::tool(
        "ask_user",
        json!({"question": "Go on?", "options": ["yes", "no"]}),
    )])
    .await;
    let work = tempfile::tempdir().unwrap();
    let bus = Arc::new(LiveEventBus::new());
    let questions = Arc::new(QuestionBroker::new(bus.clone()));
    let (seen, _sub) = recorder(&bus);
    let live = AgentLiveSession::start_with(
        session(config(&server.base_url(), "m"), work.path(), &questions),
        bus.clone(),
        "headless",
        NativeOptions {
            questions: Some(questions.clone()),
            ..Default::default()
        },
    );
    live.submit_prompt("ask me", "web").await;
    until("the question", || !questions.pending().is_empty()).await;
    assert!(live.cancel().await);
    until("the withdrawal", || {
        seen.lock()
            .unwrap()
            .iter()
            .any(|(k, d)| k == types::QUESTION_RESOLVED && d["answer"].is_null())
    })
    .await;
    assert!(questions.pending().is_empty());
    live.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn project_settings_describe_the_session_change_it_and_save_config_json() {
    let server = FakeOpenAi::start(vec![Reply::text(
        "Hello there, this is a reply long enough to count as a wrap-up.",
    )])
    .await;
    let work = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let bus = Arc::new(LiveEventBus::new());
    let questions = Arc::new(QuestionBroker::new(bus.clone()));
    let live = AgentLiveSession::start_with(
        session(config(&server.base_url(), "m"), work.path(), &questions),
        bus,
        "headless",
        NativeOptions {
            config_home: Some(home.path().to_path_buf()),
            overlay: Some(orca_core::config::schema::ProfileOverlay::new(
                "fast",
                vec!["lmStudio.maxTokens".into()],
            )),
            ..Default::default()
        },
    );
    let host = Host::start(live.clone()).await;
    let pid = host.primary();
    let page: Value = host
        .api(Method::GET, &format!("/api/projects/{pid}/settings"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page["profile"], "fast");
    assert!(
        page["configFile"]
            .as_str()
            .unwrap()
            .ends_with("config.json")
    );
    let ok: Value = host
        .api(Method::PUT, &format!("/api/projects/{pid}/settings"))
        .json(&json!({"key": "lmStudio.temperature", "value": 0.15}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok["ok"], true, "{ok}");
    let refused = host
        .api(Method::PUT, &format!("/api/projects/{pid}/settings"))
        .json(&json!({"key": "lmStudio.maxTokens", "value": 100}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    let refused: Value = refused.json().await.unwrap();
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("Set by profile fast")
    );
    let saved = std::fs::read_to_string(home.path().join("config.json")).unwrap();
    assert!(saved.contains("0.15"), "{saved}");

    // The next turn uses the changed setting.
    live.submit_prompt("hi", "web").await;
    until("the request", || !server.requests().is_empty()).await;
    assert_eq!(server.requests()[0].body["temperature"], json!(0.15));
    live.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_session_switches_profile_and_mode_before_its_next_turn_on_the_same_conversation()
{
    let wrap = "Done here, and this reply is long enough to count as a wrap-up.";
    let server = FakeOpenAi::start(vec![Reply::text(wrap), Reply::text(wrap)]).await;
    let work = tempfile::tempdir().unwrap();
    let bus = Arc::new(LiveEventBus::new());
    let questions = Arc::new(QuestionBroker::new(bus.clone()));
    let asked: Asked = Arc::default();
    let (base, cwd, q, log) = (
        server.base_url(),
        work.path().to_path_buf(),
        questions.clone(),
        asked.clone(),
    );
    let rebuild: orca_webui::native::RebuildFn = Arc::new(move |profile, mode, _team| {
        log.lock().unwrap().push((profile.clone(), mode.clone()));
        let s = session(config(&base, "model-b"), &cwd, &q);
        Box::pin(async move {
            Ok(Rebuilt {
                session: s,
                overlay: None,
            })
        })
    });
    let live = AgentLiveSession::start_with(
        session(
            config(&server.base_url(), "model-a"),
            work.path(),
            &questions,
        ),
        bus,
        "worker",
        NativeOptions {
            questions: Some(questions.clone()),
            rebuild: Some(rebuild),
            ..Default::default()
        },
    );
    live.submit_prompt("first", "web").await;
    until("the first turn", || server.requests().len() == 1).await;
    until("idle", || !live.bus().in_turn()).await;

    let r = live.set_mode(Some("peer")).await;
    assert!(r.ok && r.message.is_none(), "{r:?}");
    let r = live.set_profile(Some("dense2")).await;
    assert!(r.ok);
    live.submit_prompt("second", "web").await;
    until("the second turn", || server.requests().len() == 2).await;
    assert_eq!(
        asked.lock().unwrap().clone(),
        vec![(Some("dense2".to_string()), Some("peer".to_string()))]
    );
    let second = &server.requests()[1].body;
    assert_eq!(second["model"], "model-b");
    let users: Vec<&str> = second["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user")
        .filter_map(|m| m["content"].as_str())
        .collect();
    assert_eq!(users, vec!["first", "second"], "the same conversation");
    let snap = live.get_snapshot().await.unwrap();
    assert_eq!(snap.model.as_deref(), Some("model-b"));
    live.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_primary_session_keeps_its_profile_and_mode_as_in_csharp() {
    let work = tempfile::tempdir().unwrap();
    let bus = Arc::new(LiveEventBus::new());
    let questions = Arc::new(QuestionBroker::new(bus.clone()));
    let live = AgentLiveSession::start_with(
        session(
            config("http://127.0.0.1:9/v1", "m"),
            work.path(),
            &questions,
        ),
        bus,
        "headless",
        NativeOptions::default(),
    );
    let r = live.set_profile(Some("x")).await;
    assert!(!r.ok);
    assert!(r.message.unwrap().contains("set where it was started"));
    let r = live.set_mode(Some("peer")).await;
    assert!(!r.ok);
    live.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_status_line_says_context_use_the_model_that_answered_and_the_mode() {
    let mut reply =
        Reply::text("Done: nothing else to change here.").with_served_header("openai/qwen-real");
    reply.prompt_tokens = 5000;
    let server = FakeOpenAi::start(vec![reply]).await;
    let work = tempfile::tempdir().unwrap();
    let bus = Arc::new(LiveEventBus::new());
    let questions = Arc::new(QuestionBroker::new(bus.clone()));
    let (seen, _sub) = recorder(&bus);
    let mut c = config(&server.base_url(), "auto");
    c.context.context_window_size = 32_768;
    c.agent.lead_mode = "hands-on".into();
    let live = AgentLiveSession::start_with(
        session(c, work.path(), &questions),
        bus.clone(),
        "headless",
        NativeOptions::default(),
    );
    // Before any turn: the window and mode, the model asked for, nothing served yet.
    let before = live.get_snapshot().await.unwrap().status.unwrap();
    assert_eq!(before.context_window, 32_768);
    assert_eq!(before.model.as_deref(), Some("auto"));
    assert_eq!(before.served_model, None);
    assert_eq!(before.mode.as_deref(), Some("hands-on"));
    assert_eq!(before.engine, "native");

    assert!(live.submit_prompt("say done", "web").await.is_none());
    until("the turn end", || {
        seen.lock()
            .unwrap()
            .iter()
            .any(|(k, _)| k == types::TURN_END)
    })
    .await;
    let events = seen.lock().unwrap().clone();
    let statuses: Vec<_> = events.iter().filter(|(k, _)| k == types::STATUS).collect();
    assert!(!statuses.is_empty(), "{events:?}");
    let last = &statuses.last().unwrap().1;
    assert_eq!(last["servedModel"], "qwen-real", "{last}");
    assert_eq!(last["model"], "auto");
    assert_eq!(last["exact"], true, "{last}");
    assert!(last["contextTokens"].as_i64().unwrap() >= 5000, "{last}");
    assert_eq!(last["lastPromptTokens"], 5000);
    assert_eq!(last["contextWindow"], 32_768);
    assert_eq!(last["mode"], "hands-on");
    // The status comes before the turn's end, and a client connecting later gets it too.
    let at_status = events
        .iter()
        .rposition(|(k, _)| k == types::STATUS)
        .unwrap();
    let at_end = events
        .iter()
        .position(|(k, _)| k == types::TURN_END)
        .unwrap();
    assert!(at_status < at_end);
    let snap = live.get_snapshot().await.unwrap();
    let status = snap.status.unwrap();
    assert_eq!(status.served_model.as_deref(), Some("qwen-real"));
    let json = orca_webui::live::snapshot_json(&live.get_snapshot().await.unwrap());
    assert_eq!(json["status"]["servedModel"], "qwen-real");
    live.shutdown().await;
}

/// Choosing a team (docs/design/TEAMS.md) makes the session again with it before its next turn,
/// on the same conversation, as a mode change does; choosing the same team again does nothing,
/// and the team saved again (a newer version) makes it again.
#[tokio::test(flavor = "multi_thread")]
async fn choosing_a_team_rebuilds_the_session_with_it_before_the_next_turn() {
    use orca_core::orchestration::teams::starter_template;
    let wrap = "Done here, and this reply is long enough to count as a wrap-up.";
    let server = FakeOpenAi::start(vec![
        Reply::text(wrap),
        Reply::text(wrap),
        Reply::text(wrap),
        Reply::text(wrap),
    ])
    .await;
    let work = tempfile::tempdir().unwrap();
    let bus = Arc::new(LiveEventBus::new());
    let questions = Arc::new(QuestionBroker::new(bus.clone()));
    // (team id, its version, the team the rebuilt session's config carries)
    type Made = Arc<Mutex<Vec<(Option<String>, Option<i64>, Option<String>)>>>;
    let made: Made = Arc::default();
    let (base, cwd, q, log) = (
        server.base_url(),
        work.path().to_path_buf(),
        questions.clone(),
        made.clone(),
    );
    let rebuild: orca_webui::native::RebuildFn = Arc::new(move |_profile, _mode, team| {
        let mut c = config(&base, "model-b");
        c.agent.selected_team = team.clone();
        let s = session(c, &cwd, &q);
        log.lock().unwrap().push((
            team.as_ref().map(|t| t.id.clone()),
            team.as_ref().map(|t| t.updated),
            s.config
                .agent
                .selected_team
                .as_ref()
                .map(|t| t.name.clone()),
        ));
        Box::pin(async move {
            Ok(Rebuilt {
                session: s,
                overlay: None,
            })
        })
    });
    let live = AgentLiveSession::start_with(
        session(
            config(&server.base_url(), "model-a"),
            work.path(),
            &questions,
        ),
        bus,
        "worker",
        NativeOptions {
            questions: Some(questions.clone()),
            rebuild: Some(rebuild),
            ..Default::default()
        },
    );
    live.submit_prompt("first", "web").await;
    until("the first turn", || server.requests().len() == 1).await;
    until("idle", || !live.bus().in_turn()).await;
    assert!(made.lock().unwrap().is_empty());

    let mut team = starter_template();
    team.id = "game-dev-1".into();
    team.name = "Game dev".into();
    team.updated = 10;
    let r = live.set_team(Some(Arc::new(team.clone()))).await;
    assert!(r.ok, "{r:?}");
    live.submit_prompt("second", "web").await;
    until("the second turn", || server.requests().len() == 2).await;
    until("idle", || !live.bus().in_turn()).await;
    assert_eq!(
        made.lock().unwrap().clone(),
        vec![(
            Some("game-dev-1".to_string()),
            Some(10),
            Some("Game dev".to_string())
        )]
    );
    let second = server.requests()[1].body.clone();
    let users: Vec<&str> = second["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user")
        .filter_map(|m| m["content"].as_str())
        .collect();
    assert_eq!(users, vec!["first", "second"], "the same conversation");

    // the same team again: nothing to make
    assert!(live.set_team(Some(Arc::new(team.clone()))).await.ok);
    live.submit_prompt("third", "web").await;
    until("the third turn", || server.requests().len() == 3).await;
    until("idle", || !live.bus().in_turn()).await;
    assert_eq!(made.lock().unwrap().len(), 1);

    // the team saved again
    team.updated = 11;
    live.set_preferred_team(Some(Arc::new(team.clone())));
    live.submit_prompt("fourth", "web").await;
    until("the fourth turn", || server.requests().len() == 4).await;
    assert_eq!(made.lock().unwrap().len(), 2);
    assert_eq!(made.lock().unwrap()[1].1, Some(11));
    live.shutdown().await;
}
