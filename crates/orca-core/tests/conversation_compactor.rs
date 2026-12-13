//! Port of `tests/OpenOrca.Cli.Tests/ConversationCompactorTests.cs` against the fake OpenAI
//! server (the C# tests use a scripted `IChatClient`; console output is the report's notices).

use std::sync::Arc;

use orca_core::chat::compaction::{self, CompactionSettings};
use orca_core::chat::compaction_prompts::SUMMARIZATION_SYSTEM_PROMPT;
use orca_core::chat::compactor::{summary_length_budget, summary_retry_note};
use orca_core::chat::{CompactionReport, Conversation, ConversationCompactor, LlmCompactor};
use orca_core::client::{ChatMessage, ClientSettings, OpenAiClient, Role, ServedModels, ToolCall};
use orca_core::config::OrcaConfig;
use orca_testkit::{FakeOpenAi, Reply};
use serde_json::{Value, json};

const SUMMARY: &str = "## Goal\nTHE SUMMARY";

/// Keep ~`keep_recent_tokens` verbatim; big window so nothing else interferes. No kept head
/// (keepFirstTokens 0) unless asked: these conversations are a few tokens long.
fn create_config(keep_recent_tokens: i32, window: i32, keep_first_tokens: i32) -> OrcaConfig {
    let mut config = OrcaConfig::default();
    config.context.context_window_size = window;
    config.context.keep_recent_tokens = keep_recent_tokens;
    config.context.keep_first_tokens = keep_first_tokens;
    config.lm_studio.models = vec!["scripted-model".into()];
    config
}

fn default_config() -> OrcaConfig {
    create_config(9, 100_000, 0)
}

/// N user/assistant turn pairs: u1, a1, u2, a2, ...
fn build_conversation(turns: usize) -> Conversation {
    let mut c = Conversation::new();
    for i in 1..=turns {
        c.add_user_message(format!("user message {i}"));
        c.add_assistant_message(format!("assistant reply {i}"));
    }
    c
}

fn call(id: &str, tool: &str, path: &str) -> ChatMessage {
    let mut m = ChatMessage::assistant("");
    m.tool_calls.push(ToolCall {
        id: id.into(),
        name: tool.into(),
        arguments: json!({ "path": path }).to_string(),
    });
    m
}

fn result(id: &str, text: &str) -> ChatMessage {
    ChatMessage::tool_result(id, text)
}

fn text(m: &ChatMessage) -> &str {
    m.content.as_deref().unwrap_or("")
}

fn client_for(server: &FakeOpenAi) -> OpenAiClient {
    OpenAiClient::new(
        ClientSettings::new(server.base_url(), "k", None),
        Arc::new(ServedModels::default()),
    )
}

async fn compact(
    server: &FakeOpenAi,
    config: &OrcaConfig,
    conversation: &mut Conversation,
    extra: Option<&str>,
) -> CompactionReport {
    let client = client_for(server);
    LlmCompactor::new(&client, config, "lead")
        .compact_conversation(conversation, extra, None)
        .await
}

/// The user prompt of each summary request.
fn prompts(server: &FakeOpenAi) -> Vec<String> {
    server
        .requests()
        .iter()
        .map(|r| {
            r.body["messages"][1]["content"]
                .as_str()
                .unwrap_or("")
                .to_string()
        })
        .collect()
}

fn body_max_tokens(body: &Value) -> i32 {
    body["max_completion_tokens"]
        .as_i64()
        .or_else(|| body["max_tokens"].as_i64())
        .unwrap() as i32
}

fn summary_of(m: &ChatMessage) -> String {
    compaction::try_get_summary(m).expect("a checkpoint")
}

#[tokio::test]
async fn compact_summarizes_older_messages_keeps_recent_tail() {
    let server = FakeOpenAi::start(vec![Reply::text(SUMMARY)]).await;
    let mut c = build_conversation(4);

    let report = compact(&server, &default_config(), &mut c, None).await;

    assert_eq!(summary_of(&c.messages()[0]), SUMMARY);
    assert_eq!(c.messages()[0].role, Role::User);
    assert_eq!(
        text(&c.messages()[c.messages().len() - 2]),
        "user message 4"
    );
    assert!(!c.messages().iter().any(|m| text(m) == "user message 1"));
    assert!(report.mentions("Compacted"));
}

#[tokio::test]
async fn compact_keeps_the_first_turns_verbatim_summary_goes_after_them() {
    let server = FakeOpenAi::start(vec![Reply::text(SUMMARY)]).await;
    let mut c = build_conversation(6);

    // ~6 tokens per message: the task and its reply fit the head, the next turn does not.
    compact(&server, &create_config(9, 100_000, 12), &mut c, None).await;

    assert_eq!(text(&c.messages()[0]), "user message 1");
    assert_eq!(text(&c.messages()[1]), "assistant reply 1");
    assert!(compaction::try_get_summary(&c.messages()[2]).is_some());
    assert_eq!(
        text(&c.messages()[c.messages().len() - 2]),
        "user message 6"
    );
    assert!(!c.messages().iter().any(|m| text(m) == "user message 3"));
    let p = prompts(&server);
    assert_eq!(p.len(), 1);
    assert!(!p[0].contains("user message 1")); // the head is kept, not summarized
}

#[tokio::test]
async fn compact_request_uses_pi_system_prompt_serialized_transcript_and_template() {
    let server = FakeOpenAi::start(vec![Reply::text(SUMMARY)]).await;
    let mut c = build_conversation(4);

    compact(&server, &default_config(), &mut c, Some("the API design")).await;

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let messages = requests[0].body["messages"].as_array().unwrap().clone();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[0]["content"], SUMMARIZATION_SYSTEM_PROMPT);
    let prompt = messages[1]["content"].as_str().unwrap();
    assert!(
        prompt.starts_with(
            "<conversation>\n[User]: user message 1\n\n[Assistant]: assistant reply 1"
        )
    );
    assert!(
        prompt.contains("</conversation>\n\nThe messages above are a conversation to summarize.")
    );
    assert!(prompt.contains("## Constraints & Preferences"));
    // Pi's template and focus, then the length budget for the capped summary.
    let max = body_max_tokens(&requests[0].body);
    assert!(prompt.contains("\n\nAdditional focus: the API design\n\nLength budget:"));
    assert!(prompt.ends_with(&summary_length_budget(max)));
    assert!(!prompt.contains("<previous-summary>"));
    // Request shape: low temperature, a summary cap, the configured model, not streamed.
    let body = &requests[0].body;
    assert_eq!(body["temperature"], json!(0.3));
    assert_eq!(body["model"], "scripted-model");
    assert!(body["max_completion_tokens"].as_i64().unwrap() >= 512);
    assert_eq!(body.get("stream"), None);
}

#[tokio::test]
async fn compact_with_previous_checkpoint_uses_update_prompt_and_carries_file_lists() {
    let server = FakeOpenAi::start(vec![Reply::text(SUMMARY)]).await;
    let mut c = Conversation::new();
    c.add_message(compaction::create_summary_message(
        "## Goal\nOLD\n\n<read-files>\nold-read.txt\n</read-files>\n\n<modified-files>\nold-mod.txt\n</modified-files>",
    ));
    c.add_user_message("user message 2");
    c.add_message(call("c1", "read", "new-read.txt"));
    c.add_message(result("c1", "contents"));
    c.add_assistant_message("assistant reply 2");
    c.add_user_message("user message 3");
    c.add_assistant_message("assistant reply 3");

    compact(&server, &default_config(), &mut c, None).await;

    let p = prompts(&server);
    assert_eq!(p.len(), 1);
    assert!(p[0].contains("<previous-summary>\n## Goal\nOLD\n</previous-summary>"));
    assert!(p[0].contains("The messages above are NEW conversation messages"));
    assert!(!p[0].contains("[User]: The conversation history before this point")); // old checkpoint not re-serialized
    assert!(p[0].contains("[Assistant tool calls]: read(path=\"new-read.txt\")"));

    let summary = summary_of(&c.messages()[0]);
    assert!(summary.ends_with(
        "\n\n<read-files>\nnew-read.txt\nold-read.txt\n</read-files>\n\n<modified-files>\nold-mod.txt\n</modified-files>"
    ));
    assert_eq!(
        c.messages()
            .iter()
            .filter(|m| text(m).contains("<summary>"))
            .count(),
        1
    );
}

#[tokio::test]
async fn compact_appends_file_lists_from_pi_and_open_orca_tools_and_strips_echoed_lists() {
    let server = FakeOpenAi::start(vec![Reply::text(format!(
        "{SUMMARY}\n\n<read-files>\nhallucinated.txt\n</read-files>"
    ))])
    .await;
    let mut c = Conversation::new();
    c.add_user_message("do it");
    c.add_message(call("c1", "read_file", "a.txt"));
    c.add_message(result("c1", "A"));
    c.add_message(call("c2", "edit", "b.txt"));
    c.add_message(result("c2", "ok"));
    c.add_message(call("c3", "write_file", "c.txt"));
    c.add_message(result("c3", "ok"));
    c.add_message(call("c4", "read", "b.txt"));
    c.add_message(result("c4", "B"));
    c.add_assistant_message("done");
    c.add_user_message("next request");
    c.add_assistant_message("next reply");

    compact(&server, &create_config(7, 100_000, 0), &mut c, None).await;

    assert_eq!(
        summary_of(&c.messages()[0]),
        format!(
            "{SUMMARY}\n\n<read-files>\na.txt\n</read-files>\n\n<modified-files>\nb.txt\nc.txt\n</modified-files>"
        )
    );
}

#[tokio::test]
async fn compact_never_separates_tool_call_from_result() {
    // One long turn of tool calls with big results: whatever the budget, the kept tail must
    // start at a user or assistant message, never at an orphaned tool result.
    let server = FakeOpenAi::start(vec![Reply::text(SUMMARY)]).await;
    for keep in (5..4000).step_by(97) {
        let mut c = Conversation::new();
        c.add_user_message("refactor everything");
        for i in 0..12 {
            c.add_message(call(&format!("c{i}"), "read", &format!("f{i}.py")));
            c.add_message(result(&format!("c{i}"), &"x".repeat(300 + i * 50)));
        }

        compact(&server, &create_config(keep, 100_000, 0), &mut c, None).await;

        let msgs = c.messages();
        assert_ne!(msgs[1].role, Role::Tool, "keep {keep}");
        let call_ids: Vec<&str> = msgs
            .iter()
            .flat_map(|m| m.tool_calls.iter().map(|c| c.id.as_str()))
            .collect();
        for r in msgs.iter().filter(|m| m.role == Role::Tool) {
            assert!(
                call_ids.contains(&r.tool_call_id.as_deref().unwrap()),
                "keep {keep}"
            );
        }
    }
}

#[tokio::test]
async fn compact_split_turn_adds_turn_prefix_summary() {
    let server = FakeOpenAi::start(vec![Reply::text("## Original Request\nPREFIX")]).await;
    let mut c = Conversation::new();
    c.add_user_message("refactor everything");
    for i in 0..6 {
        c.add_message(call(&format!("c{i}"), "read", &format!("f{i}.py")));
        c.add_message(result(&format!("c{i}"), &"x".repeat(400)));
    }

    compact(&server, &create_config(200, 100_000, 0), &mut c, None).await;

    // Nothing before the turn start: only the turn-prefix request is made.
    let p = prompts(&server);
    assert_eq!(p.len(), 1);
    assert!(p[0].starts_with("# Conversation\n[User]: refactor everything"));
    assert!(p[0].contains(
        "# Instructions\nThe messages above are earlier context from an ongoing conversation."
    ));

    let summary = summary_of(&c.messages()[0]);
    assert!(summary.starts_with(
        "No prior history.\n\n---\n\n**Turn Context (split turn):**\n\n## Original Request\nPREFIX"
    ));
    assert_eq!(c.messages()[1].role, Role::Assistant); // kept tail starts at a tool call
    assert!(summary.contains("<read-files>\nf0.py"));
}

#[tokio::test]
async fn compact_system_prompt_survives() {
    let server = FakeOpenAi::start(vec![Reply::text(SUMMARY)]).await;
    let mut c = build_conversation(4);
    c.add_system_message("You are a helpful test agent.");

    compact(&server, &default_config(), &mut c, None).await;

    assert_eq!(c.system_prompt(), Some("You are a helpful test agent."));
    assert!(!c.messages().iter().any(|m| m.role == Role::System));
}

#[tokio::test]
async fn compact_short_conversation_no_ops() {
    let server = FakeOpenAi::start(vec![Reply::text(SUMMARY)]).await;
    let mut c = build_conversation(1);

    let report = compact(&server, &create_config(10_000, 100_000, 0), &mut c, None).await;

    assert_eq!(c.messages().len(), 2);
    assert!(server.requests().is_empty()); // no LLM call made
    assert!(report.mentions("Not enough messages"));
}

#[tokio::test]
async fn compact_empty_summary_response_leaves_conversation_unchanged() {
    let server = FakeOpenAi::start(vec![Reply::text("")]).await;
    let mut c = build_conversation(4);

    let report = compact(&server, &default_config(), &mut c, None).await;

    assert_eq!(c.messages().len(), 8);
    assert!(report.mentions("Failed to generate summary"));
}

#[tokio::test]
async fn compact_short_length_stop_is_a_failure_not_a_checkpoint() {
    let server = FakeOpenAi::start(vec![
        Reply::text("## Goal\npartial").with_finish_reason("length"),
    ])
    .await;
    let mut c = build_conversation(4);

    let report = compact(&server, &default_config(), &mut c, None).await;

    assert_eq!(c.messages().len(), 8);
    assert!(report.mentions("token cap"));
    assert!(report.failed);
}

#[tokio::test]
async fn compact_length_stop_is_asked_again_shorter_and_the_short_answer_is_kept() {
    // The game-project session: every summary ran to the cap. The re-ask says so and asks for
    // half the budget; its complete answer is the checkpoint, and nothing is marked cut short.
    let partial = format!(
        "## Goal\nPort the console.\n## Progress\n{}",
        "- did a thing\n".repeat(60)
    );
    let server = FakeOpenAi::start(vec![
        Reply::text(partial).with_finish_reason("length"),
        Reply::text(SUMMARY),
    ])
    .await;
    let mut c = build_conversation(4);

    let report = compact(&server, &default_config(), &mut c, None).await;

    assert!(!report.failed);
    let p = prompts(&server);
    assert_eq!(p.len(), 2);
    let max = body_max_tokens(&server.requests()[1].body);
    assert!(p[1].starts_with(&p[0]));
    assert!(p[1].ends_with(&summary_retry_note("was cut off at the length limit", max)));
    assert_eq!(summary_of(&c.messages()[0]), SUMMARY);
}

#[tokio::test]
async fn compact_long_length_stop_twice_keeps_the_partial_summary_marked_and_backs_off() {
    // Cut off again after the shorter re-ask: real content is kept, marked as cut short, and
    // the compaction counts as failed so the backoff spaces the next summary out.
    let partial = format!(
        "## Goal\nPort the console.\n## Progress\n{}",
        "- did a thing\n".repeat(60)
    );
    let server = FakeOpenAi::start(vec![Reply::text(partial).with_finish_reason("length")]).await;
    let mut c = build_conversation(4);

    let report = compact(&server, &default_config(), &mut c, None).await;

    assert_eq!(server.requests().len(), 2);
    assert!(report.failed);
    assert!(report.mentions("Compacted"));
    assert!(report.mentions("cut off at its length limit"));
    let summary = summary_of(&c.messages()[0]);
    assert!(summary.starts_with("## Goal\nPort the console."));
    assert!(summary.contains("cut short at its length limit"));
    assert!(!c.messages().iter().any(|m| text(m) == "user message 1"));
}

#[tokio::test]
async fn compact_a_tool_call_then_a_summary_keeps_the_summary() {
    let server = FakeOpenAi::start(vec![
        Reply::tool("bash", json!({"command": "ls"})),
        Reply::text(SUMMARY),
    ])
    .await;
    let mut c = build_conversation(4);

    let report = compact(&server, &default_config(), &mut c, None).await;

    assert!(!report.failed);
    assert_eq!(summary_of(&c.messages()[0]), SUMMARY);
    assert!(prompts(&server)[1].contains("called a tool instead of writing the summary"));
}

#[tokio::test]
async fn compact_summary_cap_is_summary_max_tokens_not_pis_reserve_share() {
    // 128k window: Pi's cap is 0.8 x 16,384 = 13,107 tokens; context.summaryMaxTokens holds it
    // at 4,096 by default, and a configured value wins (0 = Pi's).
    let mut config = create_config(9, 131_072, 0);
    let server = FakeOpenAi::start(vec![Reply::text(SUMMARY)]).await;
    compact(&server, &config, &mut build_conversation(4), None).await;
    assert_eq!(body_max_tokens(&server.requests()[0].body), 4096);

    config.context.summary_max_tokens = 2500;
    let server = FakeOpenAi::start(vec![Reply::text(SUMMARY)]).await;
    compact(&server, &config, &mut build_conversation(4), None).await;
    assert_eq!(body_max_tokens(&server.requests()[0].body), 2500);
    assert!(prompts(&server)[0].contains("(it is cut off at 2500 tokens)"));

    config.context.summary_max_tokens = 0;
    let server = FakeOpenAi::start(vec![Reply::text(SUMMARY)]).await;
    compact(&server, &config, &mut build_conversation(4), None).await;
    assert_eq!(body_max_tokens(&server.requests()[0].body), 13_107);
}

#[tokio::test]
async fn compact_pi_profile_prompt_stays_verbatim() {
    // The Pi profile's model was trained on Pi's prompts: no length budget is appended.
    let mut config = default_config();
    config.tool_profile = "pi".into();
    let server = FakeOpenAi::start(vec![Reply::text(SUMMARY)]).await;
    compact(&server, &config, &mut build_conversation(4), None).await;
    let p = prompts(&server);
    assert!(p[0].ends_with("Preserve exact file paths, function names, and error messages."));
    assert!(!p[0].contains("Length budget"));
}

#[tokio::test]
async fn compact_summary_request_switches_thinking_off() {
    // A thinking model on the server's default spent its whole cap reasoning (9.8k of 9.8k
    // output tokens, no summary) on every turn; the summary request asks for no thinking.
    let server = FakeOpenAi::start(vec![Reply::text(SUMMARY)]).await;
    let mut c = build_conversation(4);

    compact(&server, &default_config(), &mut c, None).await;

    let body = &server.requests()[0].body;
    assert_eq!(
        body["chat_template_kwargs"]["enable_thinking"],
        json!(false)
    );
}

#[tokio::test]
async fn compact_success_is_not_a_failure() {
    let server = FakeOpenAi::start(vec![Reply::text(SUMMARY)]).await;
    let mut c = build_conversation(4);

    let report = compact(&server, &default_config(), &mut c, None).await;

    assert!(!report.failed);
}

#[test]
fn backoff_skips_the_model_for_doubling_runs_of_checks_and_resets_on_success() {
    use orca_core::chat::compactor::CompactionBackoff;
    let failed = CompactionReport {
        failed: true,
        ..Default::default()
    };
    let mut b = CompactionBackoff::default();
    assert!(!b.skip_model());

    // 2, 4, 8, 16, 16 skipped checks after 1..5 failures in a row
    for expected in [2, 4, 8, 16, 16] {
        b.record(&failed);
        let mut skipped = 0;
        while b.skip_model() {
            skipped += 1;
        }
        assert_eq!(skipped, expected);
    }
    assert_eq!(b.failures(), 5);

    b.record(&CompactionReport::default());
    assert_eq!(b.failures(), 0);
    assert!(!b.skip_model());
}

#[tokio::test]
async fn compact_llm_error_leaves_conversation_unchanged_when_not_over_budget() {
    let server = FakeOpenAi::start(vec![Reply::error(500, "server exploded")]).await;
    let mut c = build_conversation(4);
    let rewrites = c.rewrite_count();

    let report = compact(&server, &default_config(), &mut c, None).await;

    assert_eq!(c.messages().len(), 8);
    assert_eq!(c.rewrite_count(), rewrites);
    assert!(report.mentions("Failed to compact"));
}

#[tokio::test]
async fn compact_llm_error_over_budget_falls_back_to_pruning_old_tool_results() {
    let server = FakeOpenAi::start(vec![Reply::error(500, "server exploded")]).await;
    let mut c = Conversation::new();
    c.add_user_message("go");
    for i in 0..8 {
        c.add_message(call(&format!("c{i}"), "read", &format!("f{i}.py")));
        c.add_message(result(&format!("c{i}"), &"x".repeat(3000)));
    }

    let config = create_config(1500, 4096, 0);
    compact(&server, &config, &mut c, None).await;

    let settings = CompactionSettings::from_config(&config.context);
    assert!(!settings.should_compact(c.estimate_context_tokens(config.context.chars_per_token)));
    assert!(text(&c.messages()[2]).contains("[tool result pruned"));
}

#[tokio::test]
async fn compact_a_tool_call_reply_is_a_failure() {
    // Pi getSummarizationFailure: a summary request that calls a tool is no checkpoint.
    let server = FakeOpenAi::start(vec![Reply::tool("read_file", json!({"path": "x"}))]).await;
    let mut c = build_conversation(4);

    let report = compact(&server, &default_config(), &mut c, None).await;

    assert_eq!(c.messages().len(), 8);
    assert!(report.mentions("attempted to call a tool"));
    let _: Value = server.requests()[0].body.clone();
}

#[tokio::test]
async fn session_compactor_summarizes_like_the_llm_compactor() {
    // The owned compactor sub-agents use (wire_agents sets it on the orchestrator).
    let server = FakeOpenAi::start(vec![Reply::text(SUMMARY)]).await;
    let mut c = build_conversation(4);
    let compactor = orca_core::agent::SessionCompactor::new(client_for(&server), default_config());

    let report = compactor.compact_conversation(&mut c, None, None).await;

    assert_eq!(summary_of(&c.messages()[0]), SUMMARY);
    assert!(!c.messages().iter().any(|m| text(m) == "user message 1"));
    assert!(report.mentions("Compacted"));
    assert_eq!(server.requests().len(), 1);
}
