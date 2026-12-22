//! Utility tools (port of `OpenOrca.Tools.Utility`: env, print, task_list, think) and the
//! interactive `ask_user` (port of `OpenOrca.Tools.Interactive`).

use std::sync::{Arc, RwLock};

use orca_abstractions::{
    Tool, ToolCapabilities, ToolContext, ToolRenderHints, ToolResult, ToolRiskLevel,
};
use orca_tools_common::{TaskStore, append_line, get_i32_lenient, get_str, required_str};
use serde_json::Value;

fn schema(text: &str) -> Value {
    serde_json::from_str(text).expect("tool schema is valid JSON")
}

/// The Utility tools (class names sorted, as C# registers them).
pub fn utility_tools() -> Vec<Arc<dyn Tool>> {
    utility_tools_with(TaskStore::shared())
}

/// [`utility_tools`] with its own task list (one per web UI session, D140).
pub fn utility_tools_with(tasks: Arc<TaskStore>) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(EnvTool),
        Arc::new(PrintTool),
        Arc::new(TaskListTool { store: tasks }),
        Arc::new(ThinkTool),
    ]
}

/// The Interactive plugin: `ask_user`, answered by `prompter` (none: the tool reports that
/// prompting is not configured, as in C#).
pub fn interactive_tools(prompter: Option<Arc<dyn UserPrompter>>) -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(AskUserTool::new(prompter))]
}

// ── env ──

pub struct EnvTool;

#[async_trait::async_trait]
impl Tool for EnvTool {
    fn name(&self) -> &str {
        "env"
    }

    fn description(&self) -> &str {
        "Inspect environment variables. Use action 'get' to get a specific variable, 'list' to list all (or filter by prefix)."
    }

    fn risk_level(&self) -> ToolRiskLevel {
        ToolRiskLevel::ReadOnly
    }

    fn render_hints(&self) -> Option<ToolRenderHints> {
        Some(ToolRenderHints {
            emoji: "\u{2022}",
            short_description: "Environment variable",
            summary_arg_keys: &["name"],
            aliases: &[],
        })
    }

    fn parameter_schema(&self) -> Value {
        schema(
            r#"{
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["get", "list"],
                "description": "Action to perform: 'get' a specific variable or 'list' all variables"
            },
            "name": {
                "type": "string",
                "description": "Variable name (required for 'get')"
            },
            "prefix": {
                "type": "string",
                "description": "Filter variables by prefix (optional for 'list')"
            }
        },
        "required": ["action"]
    }"#,
        )
    }

    async fn execute(&self, args: &Value, _ctx: &ToolContext) -> ToolResult {
        let action = match required_str(args, "action") {
            Ok(a) => a,
            Err(e) => return ToolResult::error(e),
        };
        match action {
            "get" => {
                let Some(name) = get_str(args, "name") else {
                    return ToolResult::error("'name' is required for action 'get'.");
                };
                match std::env::var_os(name) {
                    Some(v) => ToolResult::success(format!("{name}={}", v.to_string_lossy())),
                    None => ToolResult::error(format!("Environment variable '{name}' is not set.")),
                }
            }
            "list" => {
                let prefix = get_str(args, "prefix");
                let mut sb = String::new();
                let mut count = 0;
                for (key, value) in std::env::vars_os() {
                    let key = key.to_string_lossy();
                    if let Some(p) = prefix
                        && !starts_with_ignore_case(&key, p)
                    {
                        continue;
                    }
                    append_line(&mut sb, &format!("{key}={}", value.to_string_lossy()));
                    count += 1;
                    if count >= 200 {
                        append_line(&mut sb, "... (truncated at 200 entries)");
                        break;
                    }
                }
                if count > 0 {
                    ToolResult::success(format!("Found {count} variables:\n{sb}"))
                } else {
                    ToolResult::success("No environment variables found matching the criteria.")
                }
            }
            other => ToolResult::error(format!("Unknown action: {other}. Use 'get' or 'list'.")),
        }
    }
}

/// `StartsWith(prefix, OrdinalIgnoreCase)`.
fn starts_with_ignore_case(s: &str, prefix: &str) -> bool {
    let mut it = s.chars();
    prefix.chars().all(|p| {
        it.next()
            .is_some_and(|c| c.to_uppercase().eq(p.to_uppercase()))
    })
}

// ── print ──

pub struct PrintTool;

#[async_trait::async_trait]
impl Tool for PrintTool {
    fn name(&self) -> &str {
        "print"
    }

    fn description(&self) -> &str {
        "Display a message to the user. Use this to show results, status updates, or explanations. The message content will always be visible to the user regardless of their verbosity setting."
    }

    fn risk_level(&self) -> ToolRiskLevel {
        ToolRiskLevel::ReadOnly
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::ALWAYS_VISIBLE
    }

    fn render_hints(&self) -> Option<ToolRenderHints> {
        Some(ToolRenderHints {
            emoji: "\u{2022}",
            short_description: "Print message",
            summary_arg_keys: &["message"],
            aliases: &[],
        })
    }

    fn parameter_schema(&self) -> Value {
        schema(
            r#"{
        "type": "object",
        "properties": {
            "message": {
                "type": "string",
                "description": "The message to display to the user"
            }
        },
        "required": ["message"]
    }"#,
        )
    }

    async fn execute(&self, args: &Value, _ctx: &ToolContext) -> ToolResult {
        ToolResult::success(get_str(args, "message").unwrap_or(""))
    }
}

// ── task_list ──

pub struct TaskListTool {
    pub store: Arc<TaskStore>,
}

impl Default for TaskListTool {
    /// The process-wide store, as in C# (sub-agents share it).
    fn default() -> Self {
        Self {
            store: TaskStore::shared(),
        }
    }
}

#[async_trait::async_trait]
impl Tool for TaskListTool {
    fn name(&self) -> &str {
        "task_list"
    }

    fn description(&self) -> &str {
        "Manage a session-scoped task list to track progress on complex work. Actions: add (create task), list (show all), complete (mark done), remove (delete). Helps organize multi-step tasks and show progress."
    }

    fn risk_level(&self) -> ToolRiskLevel {
        ToolRiskLevel::ReadOnly
    }

    fn render_hints(&self) -> Option<ToolRenderHints> {
        Some(ToolRenderHints {
            emoji: "\u{2022}",
            short_description: "Task list",
            summary_arg_keys: &[],
            aliases: &[],
        })
    }

    fn parameter_schema(&self) -> Value {
        schema(
            r#"{
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["add", "list", "complete", "remove"],
                "description": "Task action. Defaults to 'list'."
            },
            "task": {
                "type": "string",
                "description": "Task description (required for 'add')"
            },
            "id": {
                "type": "integer",
                "description": "Task ID (required for 'complete' and 'remove')"
            }
        }
    }"#,
        )
    }

    async fn execute(&self, args: &Value, _ctx: &ToolContext) -> ToolResult {
        let store = &self.store;
        match get_str(args, "action").unwrap_or("list") {
            "add" => match get_str(args, "task").filter(|t| !t.trim().is_empty()) {
                None => ToolResult::error("Task description is required for 'add'."),
                Some(task) => {
                    let id = store.add(task);
                    ToolResult::success(format!("Added task #{id}: {task}\n\n{}", store.list()))
                }
            },
            action @ ("complete" | "remove") => {
                let Some(id) = args.get("id") else {
                    return ToolResult::error(format!("Task ID is required for '{action}'."));
                };
                let id = get_i32_lenient(Some(id), 0);
                let (found, done) = if action == "complete" {
                    (store.complete(id), "Completed")
                } else {
                    (store.remove(id), "Removed")
                };
                if !found {
                    return ToolResult::error(format!("Task #{id} not found."));
                }
                ToolResult::success(format!("{done} task #{id}.\n\n{}", store.list()))
            }
            _ => ToolResult::success(store.list()),
        }
    }
}

// ── think ──

pub struct ThinkTool;

#[async_trait::async_trait]
impl Tool for ThinkTool {
    fn name(&self) -> &str {
        "think"
    }

    fn description(&self) -> &str {
        "Use this tool to think through a problem step-by-step before acting. Returns the thought verbatim. No side effects. Especially useful for planning complex multi-step tasks, analyzing errors, or reasoning about code structure before making changes."
    }

    fn risk_level(&self) -> ToolRiskLevel {
        ToolRiskLevel::ReadOnly
    }

    fn render_hints(&self) -> Option<ToolRenderHints> {
        Some(ToolRenderHints {
            emoji: "\u{2022}",
            short_description: "Think",
            summary_arg_keys: &["thought"],
            aliases: &[],
        })
    }

    fn parameter_schema(&self) -> Value {
        schema(
            r#"{
        "type": "object",
        "properties": {
            "thought": {
                "type": "string",
                "description": "Your step-by-step reasoning, analysis, or plan"
            }
        },
        "required": ["thought"]
    }"#,
        )
    }

    async fn execute(&self, args: &Value, _ctx: &ToolContext) -> ToolResult {
        match required_str(args, "thought") {
            Ok(t) => ToolResult::success(t),
            Err(e) => ToolResult::error(e),
        }
    }
}

// ── ask_user ──

/// One choice of an [`AskQuestion`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskOption {
    pub label: String,
    /// What picking it means (may be empty).
    pub description: String,
}

impl AskOption {
    /// "label — description" (the label alone without a description).
    pub fn with_description(&self) -> String {
        if self.description.trim().is_empty() {
            self.label.clone()
        } else {
            format!("{} — {}", self.label, self.description.trim())
        }
    }
}

/// One question put to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskQuestion {
    pub question: String,
    /// A short label for the question (a chip; may be empty).
    pub header: String,
    pub options: Vec<AskOption>,
    /// Several options may be chosen.
    pub multi_select: bool,
}

impl AskQuestion {
    pub fn labels(&self) -> Vec<String> {
        self.options.iter().map(|o| o.label.clone()).collect()
    }
}

/// Why a question got no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskError {
    /// The user dismissed the question (Esc).
    Declined,
    /// Nobody can answer: the run is not interactive (`--print`, piped input).
    NoUser,
    /// Asking failed.
    Failed(String),
}

/// What `ask_user` tells the model when the user dismissed the question.
pub const DECLINED_RESULT: &str = "The user declined to answer. Do not ask the same question again: carry on with your best judgement and say what you assumed, or stop and tell the user what you need.";

/// What `ask_user` tells the model when the run is not interactive.
pub const NO_USER_RESULT: &str = "No user is available to answer: this run is not interactive. Do not ask again. Carry on with your best judgement and say what you assumed, or stop and state what you need to know.";

/// Puts multiple-choice questions to the user (the C# `UserPrompter` callback, which the
/// host wires: the terminal's question picker, or the web UI's).
#[async_trait::async_trait]
pub trait UserPrompter: Send + Sync {
    /// The chosen option (or a typed answer); `Err` holds the failure message.
    async fn ask(&self, question: &str, options: &[String]) -> Result<String, String>;

    /// One answer per question, in order (several picks of a multi-select question are
    /// joined with ", "). A host without its own picker for this asks them one at a time
    /// through [`ask`](Self::ask); a choice reads "label — description".
    async fn ask_questions(&self, questions: &[AskQuestion]) -> Result<Vec<String>, AskError> {
        let mut answers = Vec::with_capacity(questions.len());
        for q in questions {
            // The choice shows what it means; the answer is its label.
            let shown: Vec<String> = q.options.iter().map(AskOption::with_description).collect();
            let answer = self
                .ask(&q.question, &shown)
                .await
                .map_err(AskError::Failed)?;
            answers.push(match shown.iter().position(|s| *s == answer) {
                Some(i) => q.options[i].label.clone(),
                None => answer,
            });
        }
        Ok(answers)
    }
}

pub struct AskUserTool {
    prompter: RwLock<Option<Arc<dyn UserPrompter>>>,
}

impl AskUserTool {
    pub fn new(prompter: Option<Arc<dyn UserPrompter>>) -> Self {
        Self {
            prompter: RwLock::new(prompter),
        }
    }

    /// `IConfigurable.Configure`: install or replace the prompter.
    pub fn configure(&self, prompter: Arc<dyn UserPrompter>) {
        *self.prompter.write().unwrap() = Some(prompter);
    }
}

const NOT_ARRAY: &str = "options must be a JSON array of strings.";
const MAX_QUESTIONS: usize = 4;

/// A value that may arrive as a JSON string of itself (local models do that with arrays).
fn unwrap_json_string(v: &Value) -> Result<Value, ()> {
    match v {
        Value::String(raw) => serde_json::from_str::<Value>(raw).map_err(|_| ()),
        other => Ok(other.clone()),
    }
}

/// The options of one question: strings, or `{label, description}` objects.
fn parse_options(options: &Value) -> Result<Vec<AskOption>, String> {
    let options = unwrap_json_string(options).map_err(|_| NOT_ARRAY.to_string())?;
    let Some(items) = options.as_array() else {
        return Err(NOT_ARRAY.into());
    };
    let options: Vec<AskOption> = items
        .iter()
        .filter_map(|o| match o {
            Value::String(s) => Some(AskOption {
                label: s.clone(),
                description: String::new(),
            }),
            Value::Object(obj) => Some(AskOption {
                label: obj
                    .get("label")
                    .or_else(|| obj.get("text"))
                    .and_then(Value::as_str)?
                    .to_string(),
                description: obj
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            }),
            _ => None,
        })
        .filter(|o| !o.label.trim().is_empty())
        .collect();
    if options.len() < 2 {
        return Err("At least 2 options are required.".into());
    }
    if options.len() > 10 {
        return Err("A maximum of 10 options is allowed.".into());
    }
    Ok(options)
}

/// The `questions` form: 1-4 questions, each with its own options.
fn parse_questions(questions: &Value) -> Result<Vec<AskQuestion>, String> {
    const NOT_LIST: &str = "questions must be a JSON array of question objects.";
    let questions = unwrap_json_string(questions).map_err(|_| NOT_LIST.to_string())?;
    let Some(items) = questions.as_array() else {
        return Err(NOT_LIST.into());
    };
    if items.is_empty() {
        return Err("At least 1 question is required.".into());
    }
    if items.len() > MAX_QUESTIONS {
        return Err(format!(
            "A maximum of {MAX_QUESTIONS} questions is allowed per call."
        ));
    }
    let mut out: Vec<AskQuestion> = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let n = i + 1;
        let Some(obj) = item.as_object() else {
            return Err(NOT_LIST.into());
        };
        let text = |key: &str| {
            obj.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        let header = text("header").unwrap_or("").to_string();
        let Some(question) = text("question").or(text("header")) else {
            return Err(format!("Question {n}: missing required field: question"));
        };
        let Some(options) = obj.get("options") else {
            return Err(format!("Question {n}: missing required field: options"));
        };
        let options = parse_options(options).map_err(|e| format!("Question {n}: {e}"))?;
        let multi_select = ["multiSelect", "multi_select", "multiselect"]
            .iter()
            .find_map(|k| obj.get(*k))
            .is_some_and(|v| v.as_bool().unwrap_or_else(|| v.as_str() == Some("true")));
        if out.iter().any(|q| q.question == question) {
            return Err(format!(
                "Question {n}: the same question appears twice; each must be different."
            ));
        }
        out.push(AskQuestion {
            question: question.to_string(),
            header,
            options,
            multi_select,
        });
    }
    Ok(out)
}

/// The tool result for answered questions, keyed by question.
pub fn format_answers(questions: &[AskQuestion], answers: &[String]) -> String {
    let pairs: Vec<String> = questions
        .iter()
        .zip(answers)
        .map(|(q, a)| format!("\"{}\"=\"{}\"", q.question, a))
        .collect();
    format!(
        "The user answered your questions: {}. Continue with these answers in mind.",
        pairs.join(", ")
    )
}

#[async_trait::async_trait]
impl Tool for AskUserTool {
    fn name(&self) -> &str {
        "ask_user"
    }

    fn description(&self) -> &str {
        "Ask the user 1-4 multiple-choice questions and wait for the answers. Use when you need clarification, want user confirmation before a risky action, or need them to choose between approaches. Each question has 2-4 options; the user can always type their own answer instead, so do not add an \"Other\" option. Ask related questions in one call. Options are shown one per line, the label in bold with its description beneath: keep each label short (1-5 words) and put the detail in the description. To recommend an option, list it first and end its label with \"(Recommended)\"."
    }

    fn risk_level(&self) -> ToolRiskLevel {
        ToolRiskLevel::ReadOnly
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::INTERACTIVE
    }

    fn render_hints(&self) -> Option<ToolRenderHints> {
        Some(ToolRenderHints {
            emoji: "\u{2022}",
            short_description: "Ask user",
            summary_arg_keys: &["question"],
            aliases: &[],
        })
    }

    /// `questions` is not listed as required: the session refuses a call that lacks a
    /// required argument before the tool runs, and the older {question, options} form must
    /// still get through. The tool reports a missing `questions` itself.
    fn parameter_schema(&self) -> Value {
        schema(
            r#"{
        "type": "object",
        "properties": {
            "questions": {
                "type": "array",
                "description": "1-4 questions to ask the user",
                "items": {
                    "type": "object",
                    "properties": {
                        "question": {
                            "type": "string",
                            "description": "The complete question, ending in a question mark"
                        },
                        "header": {
                            "type": "string",
                            "description": "A very short label for the question (at most 12 characters), e.g. \"Auth method\""
                        },
                        "options": {
                            "type": "array",
                            "description": "2-4 distinct choices",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "label": {
                                        "type": "string",
                                        "description": "The choice, in 1-5 words (detail goes in description)"
                                    },
                                    "description": {
                                        "type": "string",
                                        "description": "What choosing it means, in a short sentence (shown under the label)"
                                    }
                                },
                                "required": ["label"]
                            }
                        },
                        "multiSelect": {
                            "type": "boolean",
                            "description": "true when the user may choose several options"
                        }
                    },
                    "required": ["question", "options"]
                }
            }
        }
    }"#,
        )
    }

    async fn execute(&self, args: &Value, _ctx: &ToolContext) -> ToolResult {
        // The older form, {question, options: [strings]}, still works (bridge engines and
        // saved sessions send it); its answer is the bare choice.
        let legacy = args.get("questions").is_none();
        if legacy && args.get("question").is_none() && args.get("options").is_none() {
            return ToolResult::error("Missing required argument: questions");
        }
        let questions = if legacy {
            let question = match required_str(args, "question") {
                Ok(q) => q,
                Err(e) => return ToolResult::error(e),
            };
            let Some(options) = args.get("options") else {
                return ToolResult::error("Missing required argument: options");
            };
            match parse_options(options) {
                Ok(options) => vec![AskQuestion {
                    question: question.to_string(),
                    header: String::new(),
                    options,
                    multi_select: false,
                }],
                Err(e) => return ToolResult::error(e),
            }
        } else {
            match parse_questions(&args["questions"]) {
                Ok(q) => q,
                Err(e) => return ToolResult::error(e),
            }
        };
        let prompter = self.prompter.read().unwrap().clone();
        let Some(prompter) = prompter else {
            return ToolResult::error("User prompting not configured.");
        };
        match prompter.ask_questions(&questions).await {
            Ok(answers) if answers.len() != questions.len() => ToolResult::error(format!(
                "Failed to get user input: {} answers for {} questions.",
                answers.len(),
                questions.len()
            )),
            Ok(mut answers) if legacy => ToolResult::success(answers.remove(0)),
            Ok(answers) => ToolResult::success(format_answers(&questions, &answers)),
            Err(AskError::Declined) => ToolResult::success(DECLINED_RESULT),
            Err(AskError::NoUser) => ToolResult::success(NO_USER_RESULT),
            Err(AskError::Failed(e)) => ToolResult::error(format!("Failed to get user input: {e}")),
        }
    }
}
