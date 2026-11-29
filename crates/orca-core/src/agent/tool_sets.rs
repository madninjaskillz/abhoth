//! Tool sets (TOOLS.md 3.1): a named Off / Ask / Always allow per tool, chosen per model. The
//! active set is the project's override (`project.toolSet`), else the current model's
//! (`tools.modelSets`), else `tools.defaultSet`, else "Default". A Default set with no modes of
//! its own is the old behaviour (`permissions.disabledTools`, `alwaysApprove`, auto-approve).

use crate::config::{OrcaConfig, ToolSetConfig};

/// The set every config has (it can't be deleted).
pub const DEFAULT_SET: &str = "Default";

/// The sets offered before the user makes any (shown, not written until edited).
pub const BUILT_IN_SETS: [&str; 4] = [DEFAULT_SET, "Full", "Pi", "Chat only"];

/// A tool's mode in a set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolMode {
    Off,
    Ask,
    Allow,
}

impl ToolMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "disabled" | "never" => Some(Self::Off),
            "ask" => Some(Self::Ask),
            "allow" | "always" | "on-allow" => Some(Self::Allow),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Ask => "ask",
            Self::Allow => "allow",
        }
    }
}

/// What a set gives the tools it doesn't list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unlisted {
    /// The advertised list and the Approvals settings (the old behaviour).
    Default,
    /// Offered; the Approvals settings decide whether it asks.
    On,
    Mode(ToolMode),
}

impl Unlisted {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "on" | "all" => Self::On,
            other => ToolMode::parse(other).map_or(Self::Default, Self::Mode),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::On => "on",
            Self::Mode(m) => m.as_str(),
        }
    }
}

/// A built-in set's starting point (Default, Full, Pi, Chat only), `None` for other names.
pub fn built_in(name: &str) -> Option<ToolSetConfig> {
    let unlisted = match name {
        DEFAULT_SET | "Pi" => "",
        "Full" => "on",
        "Chat only" => "off",
        _ => return None,
    };
    Some(ToolSetConfig {
        modes: Default::default(),
        unlisted: unlisted.into(),
    })
}

/// Every set by name: the configured ones, then the built-in ones not configured.
pub fn all_sets(config: &OrcaConfig) -> Vec<(String, ToolSetConfig, bool)> {
    let mut out: Vec<(String, ToolSetConfig, bool)> = config
        .tools
        .sets
        .iter()
        .map(|(k, v)| (k.clone(), v.clone(), false))
        .collect();
    for b in BUILT_IN_SETS {
        if !out.iter().any(|(k, _, _)| k.eq_ignore_ascii_case(b)) {
            out.push((b.to_string(), built_in(b).unwrap_or_default(), true));
        }
    }
    out
}

/// The set with this name (configured, else built-in), case-insensitively.
pub fn find_set(config: &OrcaConfig, name: &str) -> Option<ToolSetConfig> {
    config
        .tools
        .sets
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.clone())
        .or_else(|| {
            BUILT_IN_SETS
                .iter()
                .find(|b| b.eq_ignore_ascii_case(name))
                .and_then(|b| built_in(b))
        })
}

/// The name of the set a model is assigned (exact, case-insensitive; then the name after the
/// last `/`, so `router/qwen3` finds `qwen3`).
pub fn set_for_model<'a>(config: &'a OrcaConfig, model: &str) -> Option<&'a str> {
    let by = |m: &str| {
        config
            .tools
            .model_sets
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(m))
            .map(|(_, v)| v.as_str())
    };
    by(model).or_else(|| model.rsplit_once('/').and_then(|(_, tail)| by(tail)))
}

/// The active set's name for `model`: the project override, the model's set, the default.
/// A name that isn't a set falls through to the next.
pub fn active_set_name(config: &OrcaConfig, model: Option<&str>) -> String {
    let known = |n: &str| find_set(config, n).is_some();
    if let Some(p) = config.project.tool_set.as_deref().filter(|p| known(p)) {
        return p.to_string();
    }
    if let Some(m) = model
        .and_then(|m| set_for_model(config, m))
        .filter(|s| known(s))
    {
        return m.to_string();
    }
    match config.tools.default_set.as_deref().filter(|d| known(d)) {
        Some(d) => d.to_string(),
        None => DEFAULT_SET.into(),
    }
}

/// The active set for `model`, with its name.
#[derive(Debug, Clone)]
pub struct ActiveSet {
    pub name: String,
    pub set: ToolSetConfig,
    /// The Default set: the old list settings apply to tools it doesn't list.
    pub legacy: bool,
}

pub fn active_set(config: &OrcaConfig, model: Option<&str>) -> ActiveSet {
    let name = active_set_name(config, model);
    let set = find_set(config, &name).unwrap_or_default();
    ActiveSet {
        legacy: name.eq_ignore_ascii_case(DEFAULT_SET),
        name,
        set,
    }
}

/// How a tool comes out of a set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolved {
    /// A mode the set (or the old lists, for Default) gives it.
    Mode(ToolMode),
    /// Offered regardless of the advertised list; the Approvals settings decide.
    On,
    /// Neither: the advertised list and the Approvals settings.
    Default,
}

impl ActiveSet {
    /// The set's own mode for `tool`: by name, then by its MCP server (`mcp:<server>` covers
    /// `mcp_<server>_*`).
    pub fn listed(&self, tool: &str) -> Option<ToolMode> {
        let modes = &self.set.modes;
        if let Some(m) = modes
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(tool))
            .and_then(|(_, v)| ToolMode::parse(v))
        {
            return Some(m);
        }
        let lower = tool.to_ascii_lowercase();
        modes
            .iter()
            .filter_map(|(k, v)| {
                let server = k.strip_prefix("mcp:")?;
                let prefix = format!("mcp_{}_", mcp_name_part(server));
                lower.starts_with(&prefix).then(|| ToolMode::parse(v))?
            })
            .next()
    }

    /// The tool's mode in this set, the old lists (Default only), then `unlisted`.
    pub fn resolve(&self, tool: &str, config: &OrcaConfig) -> Resolved {
        if let Some(m) = self.listed(tool) {
            return Resolved::Mode(m);
        }
        if self.legacy {
            let has = |l: &Vec<String>| l.iter().any(|t| t.eq_ignore_ascii_case(tool));
            if has(&config.permissions.disabled_tools) {
                return Resolved::Mode(ToolMode::Off);
            }
            if has(&config.permissions.always_approve) {
                return Resolved::Mode(ToolMode::Allow);
            }
        }
        match Unlisted::parse(&self.set.unlisted) {
            Unlisted::Default => Resolved::Default,
            Unlisted::On => Resolved::On,
            Unlisted::Mode(m) => Resolved::Mode(m),
        }
    }
}

/// A server name as MCP tool names spell it (`mcp_{server}_{tool}`: lowercase, every other
/// character `_`).
pub fn mcp_name_part(server: &str) -> String {
    server
        .chars()
        .flat_map(|c| {
            let n = if c.is_ascii_alphanumeric() {
                1
            } else {
                c.len_utf16()
            };
            std::iter::repeat_n(
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                },
                n,
            )
        })
        .collect()
}

/// A model name the agent is using: the failover position, else the primary model.
pub fn model_of(config: &OrcaConfig) -> Option<&str> {
    config.lm_studio.primary_model()
}

/// The config keys a built-in tool's settings are (TOOLS.md 3.2), shown under it in the Tools
/// tab with the usual editors. Tools 🟦A adds can be listed here too.
pub fn settings_keys(tool: &str) -> &'static [&'static str] {
    match tool {
        "bash" | "start_background_process" => &["shell.idleTimeoutSeconds"],
        "generate_image" | "edit_image" => &[
            "imageGen.model",
            "imageGen.timeoutSeconds",
            "imageGen.outputDirectory",
            "agent.uncensored.imageModel",
        ],
        _ => &[],
    }
}

/// The media kind whose destination (`machine/tools.json` `defaults.<kind>`, TOOLS.md 3.2)
/// belongs under a tool, if it is a media tool.
pub fn media_kind(tool: &str) -> Option<&'static str> {
    match tool {
        "generate_image" | "edit_image" => Some("image"),
        "speak" => Some("tts"),
        "transcribe" => Some("stt"),
        "make_music" => Some("music"),
        "make_video" => Some("video"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_sets() -> OrcaConfig {
        let mut c = OrcaConfig::default();
        c.tools.sets.insert(
            "Coding".into(),
            ToolSetConfig {
                modes: [("bash".to_string(), "allow".to_string())]
                    .into_iter()
                    .collect(),
                unlisted: String::new(),
            },
        );
        c.tools.sets.insert(
            "Quiet".into(),
            ToolSetConfig {
                modes: [("mcp:files".to_string(), "off".to_string())]
                    .into_iter()
                    .collect(),
                unlisted: "ask".into(),
            },
        );
        c.tools
            .model_sets
            .insert("qwen3-coder".into(), "Coding".into());
        c
    }

    #[test]
    fn project_then_model_then_default() {
        let mut c = with_sets();
        assert_eq!(active_set_name(&c, Some("other")), "Default");
        assert_eq!(active_set_name(&c, Some("QWEN3-coder")), "Coding");
        assert_eq!(active_set_name(&c, Some("router/qwen3-coder")), "Coding");
        c.tools.default_set = Some("Quiet".into());
        assert_eq!(active_set_name(&c, Some("other")), "Quiet");
        c.project.tool_set = Some("Chat only".into());
        assert_eq!(active_set_name(&c, Some("qwen3-coder")), "Chat only");
        // An unknown name falls through.
        c.project.tool_set = Some("nope".into());
        assert_eq!(active_set_name(&c, Some("qwen3-coder")), "Coding");
    }

    #[test]
    fn resolves_modes_mcp_servers_legacy_and_unlisted() {
        let mut c = with_sets();
        c.permissions.disabled_tools = vec!["glob".into()];
        c.permissions.always_approve = vec!["Grep".into()];
        let d = active_set(&c, None);
        assert_eq!(d.resolve("glob", &c), Resolved::Mode(ToolMode::Off));
        assert_eq!(d.resolve("grep", &c), Resolved::Mode(ToolMode::Allow));
        assert_eq!(d.resolve("bash", &c), Resolved::Default);
        let coding = active_set(&c, Some("qwen3-coder"));
        assert_eq!(coding.resolve("bash", &c), Resolved::Mode(ToolMode::Allow));
        // The old lists are Default's only.
        assert_eq!(coding.resolve("glob", &c), Resolved::Default);
        c.tools.default_set = Some("Quiet".into());
        let q = active_set(&c, None);
        assert_eq!(
            q.resolve("mcp_files_read", &c),
            Resolved::Mode(ToolMode::Off)
        );
        assert_eq!(
            q.resolve("mcp_other_read", &c),
            Resolved::Mode(ToolMode::Ask)
        );
        let full = ActiveSet {
            name: "Full".into(),
            set: built_in("Full").unwrap(),
            legacy: false,
        };
        assert_eq!(full.resolve("archive", &c), Resolved::On);
    }

    #[test]
    fn empty_tool_settings_are_not_written() {
        let c = OrcaConfig::default();
        let v = serde_json::to_value(&c).unwrap();
        let tools = v["tools"].as_object().unwrap();
        assert_eq!(tools.len(), 2, "{tools:?}");
        assert!(v.get("project").is_none());
        let mut c = with_sets();
        c.project.tool_set = Some("Coding".into());
        let v = serde_json::to_value(&c).unwrap();
        // A project's override is the session's, never config.json's.
        assert!(v.get("project").is_none());
        let back: OrcaConfig = serde_json::from_value(v).unwrap();
        assert_eq!(back.tools, c.tools);
    }
}
