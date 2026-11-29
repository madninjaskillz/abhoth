//! Tool sets end to end (docs/design/TOOLS.md) against the fake model server: an Off tool is not
//! in the request's tool list (and a call to it is refused without running), an Ask tool goes
//! through the approval prompt even with auto-approve on, the set follows the model, and a
//! Python script tool round-trips through the registry and the agent loop.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use orca_abstractions::ToolContext;
use orca_core::agent::permissions::{PermissionDecision, PermissionPrompter};
use orca_core::agent::{AgentSession, NullObserver};
use orca_core::client::{ServedModels, client_from_config};
use orca_core::config::{CustomToolConfig, OrcaConfig, ToolSetConfig};
use orca_testkit::{FakeOpenAi, Reply};
use serde_json::{Value, json};

fn config(server: &FakeOpenAi, model: &str) -> OrcaConfig {
    let mut c = OrcaConfig::default();
    c.lm_studio.base_url = server.base_url();
    c.lm_studio.api_key = "k".into();
    c.lm_studio.models = vec![model.into()];
    c.lm_studio.native_tool_calling = true;
    c.agent.verification_mode = "off".into();
    c.permissions.auto_approve_all = true;
    c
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

fn tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|t| t["function"]["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn set(modes: &[(&str, &str)], unlisted: &str) -> ToolSetConfig {
    ToolSetConfig {
        modes: modes
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        unlisted: unlisted.into(),
    }
}

struct Recorder(Arc<Mutex<Vec<String>>>, PermissionDecision);
impl PermissionPrompter for Recorder {
    fn prompt(&mut self, tool: &str, _risk: &str) -> PermissionDecision {
        self.0.lock().unwrap().push(tool.to_string());
        self.1
    }
}

fn tool_results(s: &AgentSession) -> Vec<String> {
    s.messages
        .iter()
        .filter(|m| m.role == orca_core::client::Role::Tool)
        .filter_map(|m| m.content.clone())
        .collect()
}

#[tokio::test]
async fn off_tools_are_not_sent_and_ask_prompts_even_with_auto_approve() {
    let server = FakeOpenAi::start(vec![
        Reply::tool("list_directory", json!({"path": "."})),
        Reply::tool("glob", json!({"pattern": "*.txt"})),
        Reply::text("done"),
    ])
    .await;
    let work = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("a.txt"), "x").unwrap();
    let mut c = config(&server, "model-a");
    c.tools.sets.insert(
        "Default".into(),
        set(&[("bash", "off"), ("list_directory", "ask")], ""),
    );
    // The old list still turns glob off in Default.
    c.permissions.disabled_tools = vec!["glob".into()];
    let asked = Arc::new(Mutex::new(Vec::new()));
    let mut s = session(c, work.path());
    s.set_prompter(Box::new(Recorder(
        asked.clone(),
        PermissionDecision::Approved,
    )));
    s.run_turn("look around", &mut NullObserver).await.unwrap();

    let reqs = server.requests();
    let names = tool_names(&reqs[0].body);
    assert!(names.iter().any(|n| n == "read_file"), "{names:?}");
    assert!(names.iter().any(|n| n == "list_directory"));
    assert!(
        !names.iter().any(|n| n == "bash"),
        "Off is not offered: {names:?}"
    );
    assert!(
        !names.iter().any(|n| n == "glob"),
        "old disabled list: {names:?}"
    );
    // Ask asked (auto-approve-all is on), and the approved call ran.
    assert_eq!(*asked.lock().unwrap(), vec!["list_directory".to_string()]);
    let results = tool_results(&s);
    assert!(results[0].contains("a.txt"), "{results:?}");
    // A call to an Off tool anyway is refused without asking.
    assert!(!results[1].contains("a.txt"), "{results:?}");
    assert_eq!(asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_set_follows_the_model() {
    let server = FakeOpenAi::start(vec![Reply::text("hi")]).await;
    let work = tempfile::tempdir().unwrap();
    let mut c = config(&server, "chatty");
    c.tools
        .model_sets
        .insert("chatty".into(), "Chat only".into());
    let mut s = session(c.clone(), work.path());
    s.run_turn("hello", &mut NullObserver).await.unwrap();
    assert!(tool_names(&server.requests()[0].body).is_empty());

    // A project override beats the model's set.
    let server2 = FakeOpenAi::start(vec![Reply::text("hi")]).await;
    let mut c2 = config(&server2, "chatty");
    c2.tools.model_sets = c.tools.model_sets.clone();
    c2.project.tool_set = Some("Full".into());
    let mut s2 = session(c2, work.path());
    s2.run_turn("hello", &mut NullObserver).await.unwrap();
    let names = tool_names(&server2.requests()[0].body);
    assert!(
        names.iter().any(|n| n == "archive"),
        "Full offers every tool: {names:?}"
    );
}

fn python_available() -> bool {
    std::process::Command::new(if cfg!(windows) { "python" } else { "python3" })
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

const SCRIPT: &str = r#"
"""Demo tools."""
SETTINGS = {"greeting": {"type": "text", "default": "Hello"}, "token": {"type": "secret"}}

def greet(name: str, times: int = 1) -> str:
    """Greet someone.

    :param name: Who to greet
    """
    return " ".join([settings["greeting"] + ", " + name] * times) + " / " + str(len(settings.get("token", "")))

def _private():
    pass
"#;

#[tokio::test]
async fn script_tool_round_trip() {
    if !python_available() {
        eprintln!("python is not installed: skipped");
        return;
    }
    let mut def = CustomToolConfig {
        id: "demo".into(),
        kind: "script".into(),
        code: SCRIPT.into(),
        ..Default::default()
    };
    // Describe: the public function, its schema and the declared settings; nothing ran.
    let d = orca_cli::custom_tools::describe(&def).await.unwrap();
    let fns = orca_cli::custom_tools::functions_from(&d);
    assert_eq!(fns.len(), 1);
    assert_eq!(fns[0].name, "greet");
    assert_eq!(fns[0].description, "Greet someone.");
    assert_eq!(fns[0].parameters["required"], json!(["name"]));
    assert_eq!(fns[0].parameters["properties"]["times"]["type"], "integer");
    assert_eq!(
        fns[0].parameters["properties"]["name"]["description"],
        "Who to greet"
    );
    def.settings = orca_cli::custom_tools::settings_from(&d);
    assert_eq!(def.settings.len(), 2);
    def.functions = fns;
    def.values.insert("token".into(), json!("abcd"));

    // Test button.
    let out = orca_cli::custom_tools::test(&def, "greet", json!({"name": "Ada", "times": 2}))
        .await
        .unwrap();
    assert_eq!(out, "Hello, Ada Hello, Ada / 4");
    let err = orca_cli::custom_tools::test(&def, "greet", json!({}))
        .await
        .unwrap_err();
    assert!(err.contains("TypeError"), "{err}");

    // Through the agent loop: offered once the set enables it, asked, run.
    let server = FakeOpenAi::start(vec![
        Reply::tool("greet", json!({"name": "Bob"})),
        Reply::text("done"),
    ])
    .await;
    let work = tempfile::tempdir().unwrap();
    let mut c = config(&server, "model-a");
    c.tools.custom.push(def);
    c.tools
        .sets
        .insert("Default".into(), set(&[("greet", "ask")], ""));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let mut s = session(c, work.path());
    s.set_prompter(Box::new(Recorder(
        asked.clone(),
        PermissionDecision::Approved,
    )));
    s.run_turn("greet bob", &mut NullObserver).await.unwrap();
    assert!(tool_names(&server.requests()[0].body).contains(&"greet".to_string()));
    assert_eq!(*asked.lock().unwrap(), vec!["greet".to_string()]);
    let results = tool_results(&s);
    assert_eq!(results[0], "Hello, Bob / 4", "{results:?}");
}

#[tokio::test]
async fn script_timeout_stops_it() {
    if !python_available() {
        return;
    }
    let mut def = CustomToolConfig {
        id: "slow".into(),
        kind: "script".into(),
        code: "import time\ndef wait() -> str:\n    time.sleep(30)\n    return 'no'\n".into(),
        timeout_seconds: 1,
        ..Default::default()
    };
    def.functions = orca_cli::custom_tools::functions_from(
        &orca_cli::custom_tools::describe(&def).await.unwrap(),
    );
    let started = std::time::Instant::now();
    let err = orca_cli::custom_tools::test(&def, "wait", json!({}))
        .await
        .unwrap_err();
    assert!(err.contains("more than 1 seconds"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(10));
}
