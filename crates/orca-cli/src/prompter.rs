//! The console answer to `ask_user`: the question picker ([`crate::ui::picker`]) at a
//! terminal; without one (`--print`, piped input) the tool is told that nobody can answer.

use orca_tools_utility::{AskError, AskQuestion, UserPrompter};

use crate::ui::Console;
use crate::ui::markup::escape;
use crate::ui::picker::{self, PickItem, PickQuestion};
use crate::ui::theme::ACCENT;

/// Asks on `console` when it and stdin are a terminal. [`ConsolePrompter::no_user`] never
/// asks: `ask_user` then reports that no user is available, and the run goes on.
pub struct ConsolePrompter {
    console: Option<Console>,
}

impl ConsolePrompter {
    /// For the interactive session.
    pub fn interactive(console: Console) -> Self {
        Self {
            console: Some(console),
        }
    }

    /// For runs nobody watches (`--print`).
    pub fn no_user() -> Self {
        Self { console: None }
    }
}

/// The picker's form of the tool's questions (each with an "Other" row).
pub fn pick_questions(questions: &[AskQuestion]) -> Vec<PickQuestion> {
    questions
        .iter()
        .map(|q| PickQuestion {
            header: q.header.clone(),
            question: q.question.clone(),
            items: q
                .options
                .iter()
                .map(|o| PickItem::new(&o.label, &o.description))
                .collect(),
            multi: q.multi_select,
            allow_other: true,
        })
        .collect()
}

/// What stays in the conversation once the picker is gone: each question and its answer.
pub fn answer_markup(question: &str, answer: &str) -> String {
    format!(
        "  [dim]⎿  {}[/] [{ACCENT}]→ {}[/]",
        escape(question),
        escape(answer)
    )
}

#[async_trait::async_trait]
impl UserPrompter for ConsolePrompter {
    async fn ask(&self, question: &str, options: &[String]) -> Result<String, String> {
        let q = AskQuestion {
            question: question.to_string(),
            header: String::new(),
            options: options
                .iter()
                .map(|o| orca_tools_utility::AskOption {
                    label: o.clone(),
                    description: String::new(),
                })
                .collect(),
            multi_select: false,
        };
        match self.ask_questions(&[q]).await {
            Ok(mut answers) => Ok(answers.remove(0)),
            Err(AskError::Declined) => Err("The user declined to answer.".into()),
            Err(AskError::NoUser) => Err("No user is available to answer.".into()),
            Err(AskError::Failed(e)) => Err(e),
        }
    }

    async fn ask_questions(&self, questions: &[AskQuestion]) -> Result<Vec<String>, AskError> {
        let Some(console) = self.console.clone().filter(picker::available) else {
            return Err(AskError::NoUser);
        };
        let picks = pick_questions(questions);
        let asked = picks.clone();
        let shown = console.clone();
        let answers = tokio::task::spawn_blocking(move || picker::run(&shown, &asked))
            .await
            .map_err(|e| AskError::Failed(e.to_string()))?;
        let Some(answers) = answers else {
            console.markup_line("  [dim]⎿  Question dismissed[/]");
            return Err(AskError::Declined);
        };
        let texts: Vec<String> = answers.iter().zip(&picks).map(|(a, q)| a.text(q)).collect();
        for (q, a) in picks.iter().zip(&texts) {
            console.markup_line(&answer_markup(&q.question, a));
        }
        Ok(texts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orca_abstractions::{Tool, ToolContext};
    use orca_tools_utility::{AskOption, AskUserTool, NO_USER_RESULT};
    use serde_json::json;
    use std::sync::Arc;

    fn question() -> AskQuestion {
        AskQuestion {
            question: "Which colour?".into(),
            header: "Colour".into(),
            options: vec![
                AskOption {
                    label: "Red".into(),
                    description: "warm".into(),
                },
                AskOption {
                    label: "Blue".into(),
                    description: String::new(),
                },
            ],
            multi_select: true,
        }
    }

    #[test]
    fn questions_become_picker_questions_with_other() {
        let picks = pick_questions(&[question()]);
        assert_eq!(picks.len(), 1);
        assert_eq!(picks[0].header, "Colour");
        assert_eq!(picks[0].items[0], PickItem::new("Red", "warm"));
        assert!(picks[0].multi && picks[0].allow_other);
    }

    #[test]
    fn the_answer_line_names_question_and_answer() {
        assert_eq!(
            crate::ui::markup::remove(&answer_markup("Which [x]?", "Red, Blue")),
            "  ⎿  Which [x]? → Red, Blue"
        );
    }

    #[tokio::test]
    async fn without_a_user_nothing_is_asked_and_the_tool_says_so() {
        // --print, and a console that is not a terminal (the test buffer): no prompt, no hang.
        let (buffer, out) = Console::buffer();
        for prompter in [
            ConsolePrompter::no_user(),
            ConsolePrompter::interactive(buffer),
        ] {
            assert_eq!(
                prompter.ask_questions(&[question()]).await,
                Err(AskError::NoUser)
            );
            assert!(prompter.ask("Q", &["A".into(), "B".into()]).await.is_err());
            let tool = AskUserTool::new(Some(Arc::new(prompter)));
            let ctx = ToolContext::new(std::env::temp_dir());
            let both = [
                json!({"question": "Q", "options": ["A", "B"]}),
                json!({"questions": [{"question": "Q", "header": "H", "options": [{"label": "A"}, {"label": "B"}]}]}),
            ];
            for args in both {
                let r = tool.execute(&args, &ctx).await;
                assert!(!r.is_error);
                assert_eq!(r.content, NO_USER_RESULT);
            }
        }
        assert_eq!(Console::buffer_text(&out), "");
    }
}
