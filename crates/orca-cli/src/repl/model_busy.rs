//! The router said `model_busy` (the model asked for is not loaded and no card is free to
//! load it): show the problem and let the user wait for a card, use a model that is loaded,
//! or cancel.

use orca_core::agent::AgentError;
use orca_core::client::model_busy::ModelBusy;
use orca_core::client::types::Role;

use super::Repl;
use crate::ui::markup::escape;

/// What the user chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BusyChoice {
    /// Send the turn again and queue for a card.
    Wait,
    /// Send the turn again to this (loaded) model, and keep using it.
    Use(String),
    Cancel,
}

/// The question and its answers, in the order shown.
pub fn menu(b: &ModelBusy) -> (String, Vec<(String, BusyChoice)>) {
    let model = if b.model.is_empty() {
        "The model"
    } else {
        &b.model
    };
    let why = if b.reason.is_empty() {
        String::new()
    } else {
        format!(" [dim]({})[/]", escape(&b.reason))
    };
    let title = format!(
        "[yellow]{} is not loaded and no card is free to load it now.[/]{why}",
        escape(model)
    );
    let mut items = vec![(
        format!(
            "Wait for a card to be free, then load {}",
            escape(if b.model.is_empty() { "it" } else { &b.model })
        ),
        BusyChoice::Wait,
    )];
    for name in &b.loaded {
        items.push((
            format!("Use {} (loaded now)", escape(name)),
            BusyChoice::Use(name.clone()),
        ));
    }
    items.push(("Cancel".to_string(), BusyChoice::Cancel));
    (title, items)
}

impl Repl {
    /// The user's choice for a turn that failed on `model_busy`; `None` when the error is
    /// something else, when nobody can be asked, or when the turn cannot simply be sent again
    /// (it was past its first request).
    pub(super) fn ask_model_busy(&self, error: &AgentError) -> Option<BusyChoice> {
        let AgentError::Chat(chat) = error;
        let busy = chat.model_busy()?;
        if !self.interactive || self.session.messages.last().map(|m| &m.role) != Some(&Role::User) {
            return None;
        }
        let (title, items) = menu(&busy);
        let labels: Vec<String> = items.iter().map(|(l, _)| l.clone()).collect();
        let console = self.console.clone();
        self.console.blank();
        let picked =
            tokio::task::block_in_place(|| crate::ui::prompt::select(&console, &title, &labels));
        Some(match picked {
            Some(i) => items[i].1.clone(),
            None => BusyChoice::Cancel,
        })
    }

    /// Switch this session to `model` (what `/model` and the backup-model retry do).
    pub(super) fn use_model_from_now(&mut self, model: &str) {
        self.session.client.settings_mut().default_model = Some(model.to_string());
        self.session.primary_model_override = Some(model.to_string());
        self.session.sync_agents();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn busy(loaded: &[&str]) -> ModelBusy {
        ModelBusy {
            model: "flash-next".into(),
            reason: "card A is busy; card B is busy".into(),
            loaded: loaded.iter().map(|s| s.to_string()).collect(),
            message: String::new(),
        }
    }

    #[test]
    fn the_menu_offers_wait_each_loaded_model_and_cancel() {
        let (title, items) = menu(&busy(&["qwen4-35b-a3b"]));
        assert!(title.contains("flash-next is not loaded"), "{title}");
        assert!(title.contains("card A is busy; card B is busy"), "{title}");
        let choices: Vec<&BusyChoice> = items.iter().map(|(_, c)| c).collect();
        assert_eq!(
            choices,
            [
                &BusyChoice::Wait,
                &BusyChoice::Use("qwen4-35b-a3b".into()),
                &BusyChoice::Cancel
            ]
        );
        assert!(items[0].0.contains("Wait for a card"));
        assert_eq!(items[1].0, "Use qwen4-35b-a3b (loaded now)");
    }

    #[test]
    fn print_mode_says_what_the_router_said_and_does_not_prompt() {
        let body = r#"{"error":{"message":"flash-next is not loaded and no card is free to load it now (card A is busy); loaded now: qwen4-35b-a3b.","type":"model_busy","code":503,"model":"flash-next","loaded":[]}}"#;
        let text = format!("HTTP 503 from http://r:8010/v1/chat/completions: {body}");
        let lines = crate::print_mode_model_refusal(&text, "http://r:8010/v1").unwrap();
        assert!(
            lines[0].starts_with("Error: flash-next is not loaded"),
            "{lines:?}"
        );
        assert!(
            lines[1].contains("Nothing was sent to a model"),
            "{lines:?}"
        );
        // an unknown name: the router's message, no busy advice
        let body = r#"{"error":{"message":"unknown model: model=old. Ask for `auto`.","type":"model_not_found","code":404}}"#;
        let text = format!("HTTP 404 from http://r:8010/v1/chat/completions: {body}");
        let lines = crate::print_mode_model_refusal(&text, "").unwrap();
        assert_eq!(lines, ["Error: unknown model: model=old. Ask for `auto`."]);
        // any other failure is not ours to word
        assert!(
            crate::print_mode_model_refusal("request to http://r failed: refused", "").is_none()
        );
    }

    #[test]
    fn print_mode_does_not_call_an_empty_turn_a_success() {
        let mut r = crate::SinglePromptResult {
            response: "  ".into(),
            tokens: 0,
            duration_ms: 1,
            tool_calls: None,
            files_modified: None,
            success: true,
        };
        assert!(crate::print_mode_empty(&r));
        r.response = "pong".into();
        assert!(!crate::print_mode_empty(&r));
    }

    #[test]
    fn with_nothing_loaded_it_is_wait_or_cancel() {
        let (_, items) = menu(&busy(&[]));
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].1, BusyChoice::Cancel);
    }
}
