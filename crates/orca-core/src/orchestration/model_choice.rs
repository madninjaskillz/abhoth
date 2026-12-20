//! Which model a sub-agent runs on: one resolution step with a fixed order, so every spawn path
//! (spawn_agent, spawn_agents, the Pi profile's subagent, background hand-offs, the planner, the
//! user's /agent) picks the same way, and later rules slot in without rewiring them.
//!
//! The order ([`resolve`]):
//! 1. **Spawn**: the model given for this spawn (the Lead's `model` argument on spawn_agent,
//!    spawn_agents or subagent), e.g. a cheaper model for a search worker.
//! 2. **Role**: a configured default for the agent's role: its type's own `model` (a custom
//!    agent's frontmatter), else the [`RoleModelHook`] (none by default; the place for "workers
//!    use X, reviewers use Y" settings).
//! 3. **Schedule**: a named provider for this spawn or its place in `agent.providerSchedule`
//!    (configured routing, decided by the orchestrator before this step; see
//!    [`AgentModelSource::Schedule`]).
//! 4. **Lead / Parent**: the model the spawner asked for: the Lead's chosen model for this
//!    conversation (the chat's model picker, `/model`), or, for a nested spawn, the spawning
//!    agent's own model. What was *asked for* is inherited (e.g. `auto`), not what answered.
//! 5. **Default**: the session's configured model (`lmStudio.models[0]`).

use std::sync::Arc;

/// Why an agent runs on its model (shown on its tab: "from lead", "set for this agent").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentModelSource {
    /// Given for this spawn (rule 1).
    Spawn,
    /// The agent type's model or the role hook (rule 2).
    Role,
    /// A named provider (agent.providerSchedule or a spawn's provider) (rule 3).
    Schedule,
    /// The Lead's chosen model (rule 4).
    Lead,
    /// The spawning agent's model (rule 4, nested spawn).
    Parent,
    /// The session's configured model (rule 5).
    #[default]
    Default,
}

impl AgentModelSource {
    /// The wire name (`LiveAgent.modelSource`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spawn => "spawn",
            Self::Role => "role",
            Self::Schedule => "schedule",
            Self::Lead => "lead",
            Self::Parent => "parent",
            Self::Default => "default",
        }
    }

    /// Words for a status line or tooltip.
    pub fn describe(self) -> &'static str {
        match self {
            Self::Spawn => "set for this agent",
            Self::Role => "its agent type's model",
            Self::Schedule => "the provider schedule",
            Self::Lead => "from lead",
            Self::Parent => "from the agent that spawned it",
            Self::Default => "the default model",
        }
    }
}

/// The model an agent runs on and the rule that picked it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentModelChoice {
    /// The model id requests name; None = whatever the client sends (no model known).
    pub model: Option<String>,
    pub source: AgentModelSource,
}

impl AgentModelChoice {
    pub fn new(model: Option<String>, source: AgentModelSource) -> Self {
        Self { model, source }
    }

    /// "qwen4 (from lead)".
    pub fn describe(&self) -> String {
        match &self.model {
            Some(m) => format!("{m} ({})", self.source.describe()),
            None => self.source.describe().to_string(),
        }
    }
}

/// What a role default sees: the agent's type and its task.
#[derive(Debug, Clone, Copy)]
pub struct RoleModelRequest<'a> {
    pub agent_type: &'a str,
    pub task: &'a str,
}

/// Rule 2's hook: a configured model for an agent's role or kind of task (None = no rule).
/// Not set by default; settings such as "workers use X" plug in here
/// ([`super::AgentOrchestrator::set_role_model_hook`]).
pub type RoleModelHook = Arc<dyn Fn(&RoleModelRequest<'_>) -> Option<String> + Send + Sync>;

/// What a model name means under the active layout: the model a layout alias (`big`, `fast`,
/// `image`) names now, None for a name that is no alias (LAYOUTS-V2.md 4.1). Applied to an
/// agent type's model and a spawn's before rule 1-2, so an agent's model follows the layout.
pub type ModelAliasHook = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The inputs of [`resolve`], one per rule (blank strings count as not given).
#[derive(Debug, Clone, Copy, Default)]
pub struct ModelInputs<'a> {
    /// Rule 1: the spawn's own model.
    pub spawn: Option<&'a str>,
    /// Rule 2: the agent type's model, else the role hook's.
    pub role: Option<&'a str>,
    /// Rule 4: the spawning agent's model (a nested spawn).
    pub parent: Option<&'a str>,
    /// Rule 4: the Lead's chosen model.
    pub lead: Option<&'a str>,
    /// Rule 5: the session's configured model.
    pub default: Option<&'a str>,
}

/// The first rule that names a model, in the order of the module docs. Rule 3 (a named
/// provider) is decided by the caller, which skips this step for such an agent.
pub fn resolve(inputs: &ModelInputs<'_>) -> AgentModelChoice {
    let pick = |m: Option<&str>| {
        m.map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_string)
    };
    let rules = [
        (inputs.spawn, AgentModelSource::Spawn),
        (inputs.role, AgentModelSource::Role),
        (inputs.parent, AgentModelSource::Parent),
        (inputs.lead, AgentModelSource::Lead),
    ];
    for (model, source) in rules {
        if let Some(m) = pick(model) {
            return AgentModelChoice::new(Some(m), source);
        }
    }
    AgentModelChoice::new(pick(inputs.default), AgentModelSource::Default)
}

/// A spawn's `model` checked against the models the router offers: the router's id for it (an
/// alias or other case maps to the id), or an error naming what it offers. `auto` always passes
/// (the router picks).
pub fn check_against_router(
    models: &crate::router_mode::RouterModels,
    requested: &str,
) -> Result<String, String> {
    let requested = requested.trim();
    let resolved;
    let requested = match models.alias_now(requested) {
        crate::router_mode::AliasNow::Model(m) => {
            resolved = m;
            resolved.as_str()
        }
        crate::router_mode::AliasNow::Unresolved => {
            return Err(format!(
                "'{requested}' names no model now: no chat model is loaded. Leave model out to use the Lead's."
            ));
        }
        crate::router_mode::AliasNow::NotAlias => requested,
    };
    if requested.eq_ignore_ascii_case("auto") {
        // a router before 0.17.7 picks for `auto` itself
        return Ok(requested.to_string());
    }
    let found = models.find(requested).or_else(|| {
        models.models.iter().find(|m| {
            m.aliases.iter().any(|a| a.eq_ignore_ascii_case(requested))
                || m.title
                    .as_deref()
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case(requested))
        })
    });
    match found {
        Some(m) if m.can_load == Some(false) => Err(format!(
            "Model '{}' can't run now: {}",
            m.id,
            m.why_not
                .as_deref()
                .unwrap_or("the router says it can't be served")
        )),
        Some(m) => Ok(m.id.clone()),
        None => {
            let offered: Vec<&str> = models
                .models
                .iter()
                .filter(|m| m.can_load != Some(false))
                .map(|m| m.id.as_str())
                .collect();
            Err(format!(
                "Unknown model '{requested}'. Models the router offers: {}. Leave model out to use the Lead's.",
                if offered.is_empty() {
                    "none".to_string()
                } else {
                    offered.join(", ")
                }
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spawns_model_wins_then_role_then_parent_then_lead_then_default() {
        let all = ModelInputs {
            spawn: Some("cheap"),
            role: Some("role-m"),
            parent: Some("parent-m"),
            lead: Some("lead-m"),
            default: Some("default-m"),
        };
        assert_eq!(
            resolve(&all),
            AgentModelChoice::new(Some("cheap".into()), AgentModelSource::Spawn)
        );
        let no_spawn = ModelInputs {
            spawn: Some("  "),
            ..all
        };
        assert_eq!(resolve(&no_spawn).source, AgentModelSource::Role);
        let no_role = ModelInputs {
            role: None,
            ..no_spawn
        };
        assert_eq!(
            resolve(&no_role),
            AgentModelChoice::new(Some("parent-m".into()), AgentModelSource::Parent)
        );
        let lead_only = ModelInputs {
            parent: None,
            ..no_role
        };
        assert_eq!(
            resolve(&lead_only),
            AgentModelChoice::new(Some("lead-m".into()), AgentModelSource::Lead)
        );
        let nothing = ModelInputs {
            lead: None,
            ..lead_only
        };
        assert_eq!(
            resolve(&nothing),
            AgentModelChoice::new(Some("default-m".into()), AgentModelSource::Default)
        );
        assert_eq!(
            resolve(&ModelInputs::default()),
            AgentModelChoice::new(None, AgentModelSource::Default)
        );
    }

    #[test]
    fn the_lead_asking_for_auto_is_inherited_as_auto() {
        let c = resolve(&ModelInputs {
            lead: Some("auto"),
            default: Some("qwen"),
            ..Default::default()
        });
        assert_eq!(c.model.as_deref(), Some("auto"));
        assert_eq!(c.source, AgentModelSource::Lead);
        assert_eq!(c.describe(), "auto (from lead)");
    }

    fn router() -> crate::router_mode::RouterModels {
        serde_json::from_value(serde_json::json!({
            "principal": "user:t#1",
            "claude": false,
            "models": [
                {"id": "qwen4-35b", "kind": "local", "title": "Qwen4 35B-A3B", "aliases": ["qwen4"]},
                {"id": "caveling-2-mini", "kind": "local"},
                {"id": "big-one", "kind": "local", "canLoad": false, "whyNot": "No card can run it now."}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn a_spawn_model_is_checked_against_the_routers_models() {
        let r = router();
        assert_eq!(
            check_against_router(&r, "Caveling-2-Mini").unwrap(),
            "caveling-2-mini"
        );
        assert_eq!(check_against_router(&r, "qwen4").unwrap(), "qwen4-35b");
        assert_eq!(
            check_against_router(&r, "Qwen4 35B-A3B").unwrap(),
            "qwen4-35b"
        );
        assert_eq!(check_against_router(&r, "auto").unwrap(), "auto");
        let e = check_against_router(&r, "gpt-9").unwrap_err();
        assert!(e.contains("Unknown model 'gpt-9'"), "{e}");
        assert!(e.contains("qwen4-35b, caveling-2-mini"), "{e}");
        assert!(!e.contains("big-one"), "{e}");
        let e = check_against_router(&r, "big-one").unwrap_err();
        assert!(e.contains("No card can run it now."), "{e}");
    }
}
