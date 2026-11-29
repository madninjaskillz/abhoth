//! The Tools tab's host (TOOLS.md): the catalog from a registry built as sessions build theirs,
//! MCP server tests, and custom tool runs.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use orca_core::agent::tool_sets;
use orca_core::config::{CustomToolConfig, McpServerConfig, OrcaConfig};
use orca_webui::tools::{CatalogTool, ToolHost};
use serde_json::Value;

/// Lists tools for the Tools tab. MCP tools are known once a server was tested (or a session
/// connected it): they are kept per server here.
#[derive(Default)]
pub struct CliToolHost {
    mcp: Mutex<HashMap<String, Vec<CatalogTool>>>,
}

impl CliToolHost {
    pub fn new() -> Self {
        Self::default()
    }
}

/// The heading a built-in tool is listed under.
pub fn group_of(name: &str) -> &'static str {
    let n = name.to_ascii_lowercase();
    if n.starts_with("git_") || n == "github" {
        return "Git";
    }
    if n.starts_with("lsp_") {
        return "Language servers";
    }
    if n.starts_with("web_") {
        return "Web";
    }
    match n.as_str() {
        "read_file" | "write_file" | "edit_file" | "multi_edit" | "delete_file" | "move_file"
        | "copy_file" | "rename_file" | "mkdir" | "create_directory" | "glob" | "grep"
        | "list_directory" | "apply_patch" | "cd" | "read" | "write" | "edit" | "find" | "ls" => {
            "Files"
        }
        "bash"
        | "start_background_process"
        | "get_process_output"
        | "stop_process"
        | "list_processes"
        | "job" => "Shell",
        "spawn_agent" | "spawn_agents" | "report_progress" | "lead_mode" | "subagent"
        | "progress" => "Agents",
        "think" | "task_list" | "print" | "ask_user" => "Conversation",
        _ if tool_sets::media_kind(&n).is_some() || n.ends_with("_image") => "Media",
        _ => "Other",
    }
}

fn risk(r: orca_abstractions::ToolRiskLevel) -> String {
    orca_core::agent::permissions::risk_name(r).to_string()
}

/// Every tool a session with `config` would register, as the Tools tab lists it.
pub fn catalog_of(config: &OrcaConfig) -> Vec<CatalogTool> {
    let cwd = std::env::temp_dir();
    let mut quiet = config.clone();
    // Listing must not start language servers.
    quiet.lsp.enabled = false;
    let (registry, _services) = crate::build_registry_in(&quiet, &cwd);
    let custom = custom_names(config);
    registry
        .all()
        .iter()
        .map(|t| {
            let name = t.name().to_string();
            let (source, group) = match custom.get(&name.to_ascii_lowercase()) {
                Some((kind, title)) => (kind.clone(), title.clone()),
                None if tool_sets::media_kind(&name).is_some() => {
                    ("media".to_string(), "Media".to_string())
                }
                None => ("built-in".to_string(), group_of(&name).to_string()),
            };
            CatalogTool {
                description: first_line(t.description()),
                risk: risk(t.risk_level()),
                name,
                source,
                group,
            }
        })
        .collect()
}

/// Custom tool names (lowercase) -> (kind, title).
fn custom_names(config: &OrcaConfig) -> HashMap<String, (String, String)> {
    let mut out = HashMap::new();
    for t in &config.tools.custom {
        let title = if t.title.is_empty() {
            t.id.clone()
        } else {
            t.title.clone()
        };
        for n in crate::custom_tools::tool_names(t) {
            out.insert(n.to_ascii_lowercase(), (t.kind.clone(), title.clone()));
        }
    }
    out
}

fn first_line(s: &str) -> String {
    let line = s.trim().lines().next().unwrap_or("").trim();
    if line.chars().count() > 240 {
        let cut: String = line.chars().take(237).collect();
        format!("{cut}...")
    } else {
        line.to_string()
    }
}

#[async_trait::async_trait]
impl ToolHost for CliToolHost {
    fn catalog(&self, config: &OrcaConfig) -> Vec<CatalogTool> {
        let mut out = catalog_of(config);
        let mcp = self.mcp.lock().unwrap();
        for name in config.mcp_servers.keys() {
            if let Some(tools) = mcp.get(name) {
                for t in tools {
                    if !out.iter().any(|o| o.name.eq_ignore_ascii_case(&t.name)) {
                        out.push(t.clone());
                    }
                }
            }
        }
        out
    }

    async fn probe_mcp(
        &self,
        name: &str,
        server: &McpServerConfig,
    ) -> Result<Vec<CatalogTool>, String> {
        let tools = probe_mcp_server(name, server).await?;
        self.mcp
            .lock()
            .unwrap()
            .insert(name.to_string(), tools.clone());
        Ok(tools)
    }

    async fn test_custom(
        &self,
        tool: &CustomToolConfig,
        function: &str,
        args: Value,
    ) -> Result<String, String> {
        crate::custom_tools::test(tool, function, args).await
    }

    async fn describe_custom(&self, tool: &CustomToolConfig) -> Result<Value, String> {
        crate::custom_tools::describe(tool).await
    }
}

/// Connect to one MCP server, list its tools, disconnect.
#[cfg(feature = "mcp")]
async fn probe_mcp_server(
    name: &str,
    server: &McpServerConfig,
) -> Result<Vec<CatalogTool>, String> {
    let mut manager = orca_tools_mcp::McpManager::new();
    let mut one = orca_core::config::Map::new();
    let mut s = server.clone();
    s.enabled = true;
    one.insert(name.to_string(), s);
    let cwd: PathBuf = std::env::temp_dir();
    let regs = tokio::time::timeout(
        std::time::Duration::from_secs(70),
        manager.initialize(&one, &cwd),
    )
    .await
    .map_err(|_| "The server did not answer in 70 seconds.".to_string())?;
    let connected = manager.clients() > 0;
    let tools: Vec<CatalogTool> = orca_tools_mcp::proxy_tools(regs)
        .into_iter()
        .map(|t| CatalogTool {
            name: t.name().to_string(),
            description: first_line(t.description()),
            risk: risk(t.risk_level()),
            source: "mcp".into(),
            group: name.to_string(),
        })
        .collect();
    manager.dispose().await;
    if !connected {
        return Err(format!(
            "Could not connect to '{name}': check the command (or URL), its arguments and environment. The server log has the details."
        ));
    }
    Ok(tools)
}

#[cfg(not(feature = "mcp"))]
async fn probe_mcp_server(_: &str, _: &McpServerConfig) -> Result<Vec<CatalogTool>, String> {
    Err("This build has no MCP support.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_lists_built_ins_with_groups() {
        let c = OrcaConfig::default();
        let cat = catalog_of(&c);
        let bash = cat.iter().find(|t| t.name == "bash").expect("bash");
        assert_eq!(bash.group, "Shell");
        assert_eq!(bash.source, "built-in");
        assert_eq!(bash.risk, "Dangerous");
        assert!(!bash.description.is_empty());
        assert!(
            cat.iter()
                .any(|t| t.name == "read_file" && t.group == "Files")
        );
    }
}
