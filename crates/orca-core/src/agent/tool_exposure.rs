//! `ToolExposure.FilterAdvertised`: which registered tools are advertised to the model.
//! Everything stays executable; this trims the per-request schema payload to a core set.

use crate::config::OrcaConfig;

/// The everyday set: file I/O, search, shell, core git, orchestration, interaction.
/// Excluded by default: LSP/MCP (advertised when their configs enable them), image generation
/// (config-gated), archive/network/env utilities, redundant file aliases (create_directory,
/// rename_file, copy_file, cd, apply_patch) and the git remotes (push/pull/stash); all
/// reachable through `tools.extraTools` or `tools.extendedTools`.
pub const CORE_TOOLS: &[&str] = &[
    "read_file",
    "write_file",
    "edit_file",
    "multi_edit",
    "delete_file",
    "move_file",
    "mkdir",
    "glob",
    "grep",
    "list_directory",
    "bash",
    "start_background_process",
    "get_process_output",
    "stop_process",
    "list_processes",
    "git_status",
    "git_diff",
    "git_log",
    "git_commit",
    "git_branch",
    "git_checkout",
    "web_fetch",
    "web_search",
    "github",
    "think",
    "task_list",
    "print",
    "ask_user",
    "spawn_agent",
    "spawn_agents",
    "report_progress",
];

/// `PiLeadModeTool.ToolName`: registered only in `agent.leadMode` "auto", then advertised.
const LEAD_MODE_TOOL: &str = "lead_mode";

/// Whether the tool `name` is advertised under `config`, for its primary model.
pub fn is_advertised(name: &str, config: &OrcaConfig) -> bool {
    is_advertised_for(name, config, super::tool_sets::model_of(config))
}

/// Whether the tool `name` is advertised to `model` (TOOLS.md 3.1): its tool set's Off hides
/// it, an Ask or Always allow (or an "on" set) offers it, anything else follows the lists below.
pub fn is_advertised_for(name: &str, config: &OrcaConfig, model: Option<&str>) -> bool {
    use super::tool_sets::{Resolved, ToolMode, active_set};
    // tell_lead and ask_lead belong to agents running in the background, never the Lead.
    if crate::orchestration::background::is_agent_side_tool(name) {
        return false;
    }
    match active_set(config, model).resolve(name, config) {
        Resolved::Mode(ToolMode::Off) => false,
        Resolved::Mode(_) | Resolved::On => true,
        Resolved::Default => is_advertised_by_lists(name, config),
    }
}

/// The advertised list without tool sets (the core set, `tools.extraTools`, the Pi profile).
pub fn is_advertised_by_lists(name: &str, config: &OrcaConfig) -> bool {
    // Team mode: the Lead starts its team in the background (BACKGROUND-AGENTS.md), with either
    // tool profile.
    if crate::orchestration::background::is_lead_side_tool(name)
        && super::policies::is_team_lead(config)
    {
        return true;
    }
    if orca_tools_pi::is_pi_profile(&config.tool_profile) {
        return is_advertised_pi(name, config);
    }
    if config.tools.extended_tools {
        return true;
    }
    if CORE_TOOLS.iter().any(|n| n.eq_ignore_ascii_case(name))
        || config
            .tools
            .extra_tools
            .iter()
            .any(|n| n.eq_ignore_ascii_case(name))
    {
        return true;
    }
    if name == LEAD_MODE_TOOL {
        return true;
    }
    // the router's live model list (LAYOUTS-V2.md 4.4)
    if name == "models_available" {
        return config.lm_studio.is_router();
    }
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("mcp_") {
        return true;
    }
    if lower.starts_with("lsp_") {
        return config.lsp.enabled;
    }
    if matches!(
        name,
        "generate_image" | "edit_image" | "resize_image" | "crop_image"
    ) {
        // D156: or an image engine to send to (the router's, or one exposed in Local Engines)
        return config.image_gen.enabled
            || crate::media_route::available(&config.lm_studio, crate::engine_prefs::kinds::IMAGE);
    }
    if let Some(kind) = crate::media_route::kind_of_tool(name) {
        return crate::media_route::available(&config.lm_studio, kind);
    }
    false
}

/// `FilterPiProfile`: exactly Pi's tools (read, bash, edit, write [, grep, find, ls] [, job]),
/// the Pi-style agent tools (`pi.agentTools`), then MCP tools and `tools.extraTools` names.
/// The order the model sees is the registration order: the Pi wiring registers its tools in
/// Pi's order after the OpenOrca ones (re-registering extra tools after them).
fn is_advertised_pi(name: &str, config: &OrcaConfig) -> bool {
    use orca_tools_pi::{lead_mode, progress, subagent};
    if orca_tools_pi::advertised_names(config.pi.extra_tools, config.pi.jobs)
        .iter()
        .any(|n| n.eq_ignore_ascii_case(name))
    {
        return true;
    }
    if config.pi.agent_tools
        && [
            subagent::TOOL_NAME,
            progress::TOOL_NAME,
            lead_mode::TOOL_NAME,
        ]
        .iter()
        .any(|n| n.eq_ignore_ascii_case(name))
    {
        return true;
    }
    name.to_ascii_lowercase().starts_with("mcp_")
        || config
            .tools
            .extra_tools
            .iter()
            .any(|n| n.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_tools_advertised_and_aliases_hidden() {
        let mut config = OrcaConfig::default();
        assert!(is_advertised("read_file", &config));
        assert!(is_advertised("TASK_LIST", &config));
        assert!(!is_advertised("cd", &config));
        assert!(!is_advertised("apply_patch", &config));
        assert!(!is_advertised("archive", &config));
        assert!(is_advertised("mcp_server_tool", &config));
        assert!(!is_advertised("lsp_hover", &config));
        config.tools.extra_tools = vec!["Apply_Patch".into()];
        assert!(is_advertised("apply_patch", &config));
        config.tools.extended_tools = true;
        assert!(is_advertised("archive", &config));
    }

    #[test]
    fn tool_sets_hide_and_offer() {
        let mut config = OrcaConfig::default();
        config.permissions.disabled_tools = vec!["read_file".into()];
        assert!(!is_advertised("read_file", &config));
        config.tools.sets.insert(
            "Default".into(),
            crate::config::ToolSetConfig {
                modes: [
                    ("archive".to_string(), "ask".to_string()),
                    ("bash".to_string(), "off".to_string()),
                ]
                .into_iter()
                .collect(),
                unlisted: String::new(),
            },
        );
        assert!(is_advertised("archive", &config));
        assert!(!is_advertised("bash", &config));
        config
            .tools
            .model_sets
            .insert("chat".into(), "Chat only".into());
        assert!(!is_advertised_for("glob", &config, Some("chat")));
        assert!(is_advertised_for("glob", &config, Some("coder")));
        assert!(is_advertised_for("archive", &config, Some("coder")));
    }

    /// Team mode's Lead gets the background-agent tools with either tool profile; tell_lead
    /// and ask_lead are never the Lead's (BACKGROUND-AGENTS.md).
    #[test]
    fn team_leads_get_the_background_agent_tools_with_either_profile() {
        for profile in ["", orca_tools_pi::PROFILE_NAME] {
            let mut config = OrcaConfig {
                tool_profile: profile.into(),
                ..Default::default()
            };
            assert!(!is_advertised("start_agent", &config), "{profile}");
            config.agent.lead_mode = "team".into();
            for name in crate::orchestration::background::LEAD_SIDE_TOOLS {
                assert!(is_advertised(name, &config), "{profile} {name}");
            }
            assert!(!is_advertised("tell_lead", &config), "{profile}");
            assert!(!is_advertised("ask_lead", &config), "{profile}");
        }
    }
}
