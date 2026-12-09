//! Ported from `OpenOrca.Tools.Tests/UtilityToolTests.cs` and `AskUserToolTests.cs`.

use std::sync::Arc;

use orca_abstractions::{Tool, ToolContext, ToolResult};
use orca_tools_common::{NEWLINE, TaskStore};
use orca_tools_utility::*;
use serde_json::{Value, json};

fn ctx() -> ToolContext {
    ToolContext::new(std::env::temp_dir())
}

async fn run(tool: &dyn Tool, args: Value) -> ToolResult {
    tool.execute(&args, &ctx()).await
}

/// Each test gets its own store (C# resets the static one around every test).
fn task_tool() -> TaskListTool {
    TaskListTool {
        store: Arc::new(TaskStore::default()),
    }
}

// ── ThinkTool ──

#[tokio::test]
async fn think_tool_returns_thought_verbatim() {
    let thought = "I need to: 1) read the file 2) find the bug 3) fix it";
    let r = run(&ThinkTool, json!({"thought": thought})).await;
    assert!(!r.is_error);
    assert_eq!(r.content, thought);
}

#[tokio::test]
async fn think_tool_handles_multiline_thoughts() {
    let r = run(&ThinkTool, json!({"thought": "Line1\nLine2\nLine3"})).await;
    assert!(!r.is_error);
    assert!(r.content.contains("Line1") && r.content.contains("Line3"));
}

// ── TaskListTool ──

#[tokio::test]
async fn task_list_tool_add_and_list() {
    let tool = task_tool();
    let add = run(&tool, json!({"action": "add", "task": "Write unit tests"})).await;
    assert!(!add.is_error);
    assert!(add.content.contains("#1") && add.content.contains("Write unit tests"));
    let list = run(&tool, json!({"action": "list"})).await;
    assert!(!list.is_error);
    assert!(list.content.contains("Write unit tests"));
    assert!(list.content.contains("0/1 completed"));
}

#[tokio::test]
async fn task_list_tool_complete_task() {
    let tool = task_tool();
    run(&tool, json!({"action": "add", "task": "Task A"})).await;
    run(&tool, json!({"action": "add", "task": "Task B"})).await;
    let r = run(&tool, json!({"action": "complete", "id": 1})).await;
    assert!(!r.is_error);
    assert!(r.content.contains("1/2 completed"));
    assert!(r.content.contains("[x] #1"));
    assert!(r.content.contains("[ ] #2"));
}

#[tokio::test]
async fn task_list_tool_remove_task() {
    let tool = task_tool();
    run(&tool, json!({"action": "add", "task": "Temporary"})).await;
    let r = run(&tool, json!({"action": "remove", "id": 1})).await;
    assert!(!r.is_error);
    assert!(r.content.contains("No tasks"));
}

#[tokio::test]
async fn task_list_tool_complete_invalid_id_returns_error() {
    let r = run(&task_tool(), json!({"action": "complete", "id": 999})).await;
    assert!(r.is_error);
    assert!(r.content.contains("not found"));
}

#[tokio::test]
async fn task_list_tool_add_without_description_returns_error() {
    let r = run(&task_tool(), json!({"action": "add"})).await;
    assert!(r.is_error);
    assert!(r.content.to_lowercase().contains("required"));
}

#[tokio::test]
async fn task_list_tool_empty_list() {
    let r = run(&task_tool(), json!({"action": "list"})).await;
    assert!(!r.is_error);
    assert!(r.content.contains("No tasks"));
}

#[tokio::test]
async fn task_list_exact_output() {
    let tool = task_tool();
    let r = run(&tool, json!({"action": "add", "task": "A"})).await;
    let nl = NEWLINE;
    assert_eq!(
        r.content,
        format!("Added task #1: A\n\nTasks: 0/1 completed{nl}{nl}  [ ] #1: A{nl}")
    );
    let r = run(&tool, json!({"action": "complete", "id": "1"})).await;
    assert!(r.content.starts_with("Completed task #1.\n\n"));
    let r = run(&tool, json!({"action": "remove"})).await;
    assert_eq!(r.content, "Task ID is required for 'remove'.");
}

// ── print / env ──

#[tokio::test]
async fn print_returns_message() {
    let r = run(&PrintTool, json!({"message": "hi there"})).await;
    assert_eq!(r.content, "hi there");
}

#[tokio::test]
async fn env_get_list_and_errors() {
    let r = run(
        &EnvTool,
        json!({"action": "get", "name": "ORCA_SURELY_UNSET_VAR"}),
    )
    .await;
    assert!(r.is_error);
    assert_eq!(
        r.content,
        "Environment variable 'ORCA_SURELY_UNSET_VAR' is not set."
    );
    let r = run(&EnvTool, json!({"action": "get", "name": "PATH"})).await;
    assert!(!r.is_error && r.content.to_uppercase().starts_with("PATH="));
    let r = run(&EnvTool, json!({"action": "list", "prefix": "pAtH"})).await;
    assert!(r.content.starts_with("Found "), "{}", r.content);
    let r = run(
        &EnvTool,
        json!({"action": "list", "prefix": "ORCA_SURELY_UNSET_"}),
    )
    .await;
    assert_eq!(
        r.content,
        "No environment variables found matching the criteria."
    );
    let r = run(&EnvTool, json!({"action": "get"})).await;
    assert_eq!(r.content, "'name' is required for action 'get'.");
    let r = run(&EnvTool, json!({"action": "x"})).await;
    assert_eq!(r.content, "Unknown action: x. Use 'get' or 'list'.");
}

// ── AskUserTool ──

struct FirstOption;

#[async_trait::async_trait]
impl UserPrompter for FirstOption {
    async fn ask(&self, _question: &str, options: &[String]) -> Result<String, String> {
        Ok(options[0].clone())
    }
}

fn ask_tool() -> AskUserTool {
    AskUserTool::new(Some(Arc::new(FirstOption)))
}

#[tokio::test]
async fn ask_user_normal_array_works() {
    let r = run(
        &ask_tool(),
        json!({"question": "Pick one", "options": ["A", "B"]}),
    )
    .await;
    assert!(!r.is_error);
    assert_eq!(r.content, "A");
}

#[tokio::test]
async fn ask_user_stringified_array_parsed_successfully() {
    let r = run(
        &ask_tool(),
        json!({"question": "Pick one", "options": "[\"Option A\", \"Option B\", \"Option C\"]"}),
    )
    .await;
    assert!(!r.is_error);
    assert_eq!(r.content, "Option A");
}

#[tokio::test]
async fn ask_user_invalid_string_options_returns_error() {
    let r = run(
        &ask_tool(),
        json!({"question": "Pick one", "options": "not valid json"}),
    )
    .await;
    assert!(r.is_error);
    assert!(r.content.contains("array"));
}

#[tokio::test]
async fn ask_user_too_few_options_returns_error() {
    let r = run(
        &ask_tool(),
        json!({"question": "Pick one", "options": ["Only one"]}),
    )
    .await;
    assert!(r.is_error);
    assert!(r.content.contains("2 options"));
}

#[tokio::test]
async fn ask_user_without_prompter_and_with_failure() {
    let r = run(
        &AskUserTool::new(None),
        json!({"question": "Q", "options": ["A", "B"]}),
    )
    .await;
    assert_eq!(r.content, "User prompting not configured.");

    struct Fails;
    #[async_trait::async_trait]
    impl UserPrompter for Fails {
        async fn ask(&self, _q: &str, _o: &[String]) -> Result<String, String> {
            Err("no terminal".into())
        }
    }
    let tool = AskUserTool::new(None);
    tool.configure(Arc::new(Fails));
    let r = run(&tool, json!({"question": "Q", "options": ["A", "B"]})).await;
    assert!(r.is_error);
    assert_eq!(r.content, "Failed to get user input: no terminal");
}

// ── ask_user: the questions form (no C# counterpart) ──

/// Answers every question from a script and records what it was asked.
struct Scripted(
    Result<Vec<String>, AskError>,
    std::sync::Mutex<Vec<AskQuestion>>,
);

impl Scripted {
    fn new(outcome: Result<Vec<&str>, AskError>) -> Arc<Self> {
        Arc::new(Self(
            outcome.map(|a| a.into_iter().map(str::to_string).collect()),
            Default::default(),
        ))
    }
}

#[async_trait::async_trait]
impl UserPrompter for Scripted {
    async fn ask(&self, _q: &str, _o: &[String]) -> Result<String, String> {
        unreachable!("the questions form is answered in one go")
    }

    async fn ask_questions(&self, questions: &[AskQuestion]) -> Result<Vec<String>, AskError> {
        self.1.lock().unwrap().extend_from_slice(questions);
        self.0.clone()
    }
}

fn two_questions() -> serde_json::Value {
    json!({"questions": [
        {"question": "Which colour?", "header": "Colour", "multiSelect": true, "options": [
            {"label": "Red", "description": "warm"}, {"label": "Blue", "description": "calm"}]},
        {"question": "Which size?", "options": ["Small", "Large"]}
    ]})
}

#[tokio::test]
async fn ask_user_questions_are_parsed_and_answers_are_keyed_by_question() {
    let prompter = Scripted::new(Ok(vec!["Red, Blue", "my own size"]));
    let tool = AskUserTool::new(Some(prompter.clone()));
    let r = run(&tool, two_questions()).await;
    assert!(!r.is_error, "{}", r.content);
    assert_eq!(
        r.content,
        "The user answered your questions: \"Which colour?\"=\"Red, Blue\", \"Which size?\"=\"my own size\". Continue with these answers in mind."
    );
    let asked = prompter.1.lock().unwrap().clone();
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[0].header, "Colour");
    assert!(asked[0].multi_select);
    assert_eq!(asked[0].options[0].label, "Red");
    assert_eq!(asked[0].options[0].description, "warm");
    assert!(!asked[1].multi_select);
    assert_eq!(asked[1].labels(), ["Small", "Large"]);
}

#[tokio::test]
async fn ask_user_questions_as_a_json_string_and_one_question() {
    let prompter = Scripted::new(Ok(vec!["A"]));
    let tool = AskUserTool::new(Some(prompter));
    let r = run(
        &tool,
        json!({"questions": "[{\"question\": \"Q?\", \"options\": [{\"label\": \"A\"}, {\"label\": \"B\"}]}]"}),
    )
    .await;
    assert_eq!(
        r.content,
        "The user answered your questions: \"Q?\"=\"A\". Continue with these answers in mind."
    );
}

#[tokio::test]
async fn ask_user_declined_and_no_user_are_results_not_failures() {
    for (outcome, text) in [
        (AskError::Declined, DECLINED_RESULT),
        (AskError::NoUser, NO_USER_RESULT),
    ] {
        let tool = AskUserTool::new(Some(Scripted::new(Err(outcome))));
        for args in [
            two_questions(),
            json!({"question": "Q", "options": ["A", "B"]}),
        ] {
            let r = run(&tool, args).await;
            assert!(!r.is_error);
            assert_eq!(r.content, text);
        }
    }
    let tool = AskUserTool::new(Some(Scripted::new(Err(AskError::Failed("boom".into())))));
    let r = run(&tool, two_questions()).await;
    assert!(r.is_error);
    assert_eq!(r.content, "Failed to get user input: boom");
}

#[tokio::test]
async fn ask_user_questions_are_validated() {
    let tool = AskUserTool::new(Some(Scripted::new(Ok(vec![]))));
    let option = json!({"label": "A"});
    let cases = [
        (json!({"questions": []}), "At least 1 question"),
        (
            json!({"questions": "nope"}),
            "questions must be a JSON array",
        ),
        (
            json!({"questions": [{"options": ["A", "B"]}]}),
            "Question 1: missing required field: question",
        ),
        (
            json!({"questions": [{"question": "Q?"}]}),
            "Question 1: missing required field: options",
        ),
        (
            json!({"questions": [{"question": "Q?", "options": [option]}]}),
            "Question 1: At least 2 options",
        ),
        (
            json!({"questions": [
                {"question": "Q?", "options": ["A", "B"]},
                {"question": "Q?", "options": ["A", "B"]}]}),
            "Question 2: the same question appears twice",
        ),
        (
            json!({"questions": (0..5).map(|i| json!({"question": format!("Q{i}?"), "options": ["A", "B"]})).collect::<Vec<_>>()}),
            "A maximum of 4 questions",
        ),
    ];
    for (args, expected) in cases {
        let r = run(&tool, args).await;
        assert!(r.is_error);
        assert!(r.content.contains(expected), "{} / {expected}", r.content);
    }
}

#[tokio::test]
async fn ask_user_questions_fall_back_to_one_prompt_each() {
    // A host with only the single-question prompt (the web UI) is asked once per question;
    // it shows "label — description" and the answer is the label.
    struct Shown(std::sync::Mutex<Vec<Vec<String>>>);
    #[async_trait::async_trait]
    impl UserPrompter for Shown {
        async fn ask(&self, _q: &str, options: &[String]) -> Result<String, String> {
            self.0.lock().unwrap().push(options.to_vec());
            Ok(options[0].clone())
        }
    }
    let shown = Arc::new(Shown(Default::default()));
    let tool = AskUserTool::new(Some(shown.clone()));
    run(&tool, two_questions()).await;
    assert_eq!(
        *shown.0.lock().unwrap(),
        [vec!["Red — warm", "Blue — calm"], vec!["Small", "Large"]]
    );
    let tool = ask_tool();
    let r = run(&tool, two_questions()).await;
    assert_eq!(
        r.content,
        "The user answered your questions: \"Which colour?\"=\"Red\", \"Which size?\"=\"Small\". Continue with these answers in mind."
    );
}

#[test]
fn ask_user_schema_offers_questions_with_labelled_options() {
    let schema = AskUserTool::new(None).parameter_schema();
    // Not "required": the session would refuse the older {question, options} form.
    assert!(schema.get("required").is_none());
    let r = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(run(&AskUserTool::new(None), json!({})));
    assert_eq!(r.content, "Missing required argument: questions");
    let q = &schema["properties"]["questions"]["items"]["properties"];
    for key in ["question", "header", "options", "multiSelect"] {
        assert!(q.get(key).is_some(), "{key}");
    }
    assert!(
        q["options"]["items"]["properties"]
            .get("description")
            .is_some()
    );
}
