//! The agent team (LAYOUTS-V2.md 4.1, 4.3): the starter team shipped with the app, its
//! per-project notes, the Lead's roster, and the files Settings › Team reads and writes.
//!
//! - **Definitions** are `.md` files with frontmatter (`name`, `description`, `model`, `effort`,
//!   `watches`, `tools`, `team: true`), as custom agents are. The starter team is built in; a
//!   file of the same name in `<config>/agents/` (global) or `<project>/.orca/agents/` replaces
//!   one. Team members are offered only while the agent mode is Team.
//! - **Models** are a router model or a model alias (`lead`, `big`, `fast`, `image`, `music`): an
//!   alias resolves against the active layout, else the router-wide default, when the agent
//!   starts (see
//!   [`super::AgentOrchestrator::set_model_alias_hook`]), so switching layouts never breaks the
//!   team.
//! - **Notes**: each member keeps notes per project in `.orca/agents/<name>/notes.md`; they are
//!   put in its task message when it starts, and its prompt tells it to append to them.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::custom_agents::CustomAgentLoader;
use super::prompt_loader::AgentPromptLoader;
use super::types::AgentTypeDefinition;
use crate::config::project_instructions::find_project_root;

/// The Lead's name: its definition is the Team mode's part of the main agent's system prompt,
/// never an agent to spawn.
pub const LEAD: &str = "lead";

/// Prefix of the starter team's embedded prompt resources (`team-researcher.md`).
pub const RESOURCE_PREFIX: &str = "team-";

/// The starter team, by file name (LAYOUTS-V2.md 4.3).
pub const STARTER: [(&str, &str); 15] = [
    ("lead.md", include_str!("prompts/team/lead.md")),
    ("researcher.md", include_str!("prompts/team/researcher.md")),
    ("engineer.md", include_str!("prompts/team/engineer.md")),
    ("reviewer.md", include_str!("prompts/team/reviewer.md")),
    ("art-lead.md", include_str!("prompts/team/art-lead.md")),
    (
        "pixel-artist.md",
        include_str!("prompts/team/pixel-artist.md"),
    ),
    ("3d-artist.md", include_str!("prompts/team/3d-artist.md")),
    (
        "ui-icon-artist.md",
        include_str!("prompts/team/ui-icon-artist.md"),
    ),
    ("music-lead.md", include_str!("prompts/team/music-lead.md")),
    (
        "sound-designer.md",
        include_str!("prompts/team/sound-designer.md"),
    ),
    (
        "game-designer.md",
        include_str!("prompts/team/game-designer.md"),
    ),
    ("writer.md", include_str!("prompts/team/writer.md")),
    (
        "web-ui-designer.md",
        include_str!("prompts/team/web-ui-designer.md"),
    ),
    (
        "qa-playtester.md",
        include_str!("prompts/team/qa-playtester.md"),
    ),
    ("ops.md", include_str!("prompts/team/ops.md")),
];

/// A starter file's whole text (frontmatter included) by its resource name (`team-ops.md`).
pub fn starter_source(resource: &str) -> Option<&'static str> {
    let file = resource.strip_prefix(RESOURCE_PREFIX)?;
    STARTER
        .iter()
        .find(|(name, _)| *name == file)
        .map(|(_, text)| *text)
}

/// A starter prompt's body (frontmatter stripped) by resource name.
pub fn embedded_prompt(resource: &str) -> Option<String> {
    starter_source(resource).map(|t| {
        AgentPromptLoader::strip_frontmatter(t)
            .trim_start()
            .to_string()
    })
}

/// The starter team's definitions (the Lead's included; [`super::AgentTypeRegistry`] never
/// offers it as an agent). `registered_tool_names`: the session's tools, to drop unknown ones.
pub fn starter_team(registered_tool_names: Option<&[String]>) -> Vec<AgentTypeDefinition> {
    STARTER
        .iter()
        .filter_map(|(file, text)| {
            let resource = format!("{RESOURCE_PREFIX}{file}");
            let (def, warning) =
                CustomAgentLoader::parse_agent_content(text, &resource, registered_tool_names);
            if let Some(w) = warning {
                tracing::debug!("starter agent {file}: {w}");
            }
            def.map(|mut d| {
                d.team = true;
                d
            })
        })
        .collect()
}

/// Whether `name` is a usable agent name: 1-40 of `a-z`, `0-9` and `-`, starting with a letter
/// or digit (it names the file and the notes folder).
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
}

/// `.orca/agents/<name>/notes.md` under the project root of `cwd` (else `cwd`).
pub fn notes_path(cwd: &Path, name: &str) -> PathBuf {
    let root = find_project_root(cwd).unwrap_or_else(|| cwd.to_path_buf());
    root.join(".orca")
        .join("agents")
        .join(notes_dir_name(name))
        .join("notes.md")
}

fn notes_dir_name(name: &str) -> String {
    let slug: String = name
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        "agent".into()
    } else {
        slug
    }
}

/// The most of an agent's notes put in its task (the newest part is kept).
pub const NOTES_MAX_CHARS: usize = 6000;

/// An agent's notes for the project of `cwd`, when it has any (the last
/// [`NOTES_MAX_CHARS`] characters of a long file, from a line start).
pub fn read_notes(cwd: &Path, name: &str) -> Option<String> {
    let text = std::fs::read_to_string(notes_path(cwd, name)).ok()?;
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let count = text.chars().count();
    if count <= NOTES_MAX_CHARS {
        return Some(text.to_string());
    }
    let tail: String = text.chars().skip(count - NOTES_MAX_CHARS).collect();
    let tail = match tail.find('\n') {
        Some(i) => &tail[i + 1..],
        None => tail.as_str(),
    };
    Some(format!("(earlier notes cut)\n{tail}"))
}

/// The part of a team member's task about its notes: where they are and what they hold now.
pub fn notes_block(cwd: &Path, name: &str) -> String {
    let path = notes_path(cwd, name);
    match read_notes(cwd, name) {
        Some(notes) => format!(
            "## Your notes for this project ({})\n{notes}",
            path.display()
        ),
        None => format!(
            "## Your notes for this project\nNone yet. Keep them in {} (create it when you first have something worth keeping).",
            path.display()
        ),
    }
}

/// What every team member's prompt ends with: notes and model rules.
pub fn common_section(name: &str) -> String {
    let dir = notes_dir_name(name);
    format!(
        "## Team rules\n\
         - Notes: your notes for this project are `.orca/agents/{dir}/notes.md` under the project root; what they held when you started is in your task. When you learn something a later task should know (a decision, a style rule, where things live, a gotcha), append a short dated line to that file, creating it if needed. Never rewrite or delete earlier lines, and never put secrets in it. If you cannot write files, put such points under **Notes** in your reply instead.\n\
         - Models: your task lists the models of the kinds you watch under \"Available to you\" (loaded now, loadable on demand, down). Call models_available(kind) for their full cards before choosing, and pass your choice as `model` to the image, music, speech and video tools. Aliases such as big, fast, image and music mean whatever the active layout maps them to.\n\
         - Never switch the layout or load a model that is not loaded unless you are Ops and your brief asks for it. Otherwise report what you need and its cost (load time, what it would stop) to the lead and carry on with what is loaded."
    )
}

/// One roster line for the Lead: `- **art-lead** (big -> swift-qwen4-35b-a3b; watches image,
/// video): Plans a game's art…`.
pub fn roster_line(def: &AgentTypeDefinition, resolve: &dyn Fn(&str) -> Option<String>) -> String {
    let mut meta: Vec<String> = Vec::new();
    if let Some(m) = def.model.as_deref() {
        meta.push(match resolve(m) {
            Some(r) if !r.eq_ignore_ascii_case(m) => format!("{m} -> {r}"),
            _ => m.to_string(),
        });
    }
    if !def.watches.is_empty() {
        meta.push(format!("watches {}", def.watches.join(", ")));
    }
    if def.allowed_tools.is_some() {
        meta.push("limited tools".into());
    }
    let meta = if meta.is_empty() {
        String::new()
    } else {
        format!(" ({})", meta.join("; "))
    };
    format!("- **{}**{meta}: {}", def.name, def.description)
}

/// The Team mode part of the Lead's system prompt: its definition's body with `{{TEAM}}` (the
/// roster of `members`) and `{{NOTES}}` (its notes) filled in.
pub fn lead_section(
    lead: &AgentTypeDefinition,
    members: &[AgentTypeDefinition],
    resolve: &dyn Fn(&str) -> Option<String>,
    cwd: &Path,
) -> String {
    let body = AgentPromptLoader::load_body(lead).unwrap_or_default();
    let roster = if members.is_empty() {
        "(no team members are defined: add them in the team editor, the mode chip's Team section)"
            .to_string()
    } else {
        members
            .iter()
            .filter(|m| !m.name.eq_ignore_ascii_case(LEAD))
            .map(|m| roster_line(m, resolve))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let notes = read_notes(cwd, LEAD).unwrap_or_else(|| "(none yet)".into());
    let mut text = body
        .replace("{{TEAM}}", &roster)
        .replace("{{NOTES}}", &notes);
    if !body.contains("{{TEAM}}") {
        text.push_str("\n\n## Your team\n");
        text.push_str(&roster);
    }
    text.trim().to_string()
}

// ── Settings › Team ─────────────────────────────────────────────────────────────────────────

/// One team member as Settings › Team shows and edits it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TeamAgentDoc {
    pub name: String,
    pub description: String,
    /// A router model or a layout alias; empty: the Lead's.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub effort: String,
    pub watches: Vec<String>,
    /// The tools it may use; `None`: all.
    pub tools: Option<Vec<String>>,
    /// The prompt (the file's body).
    pub prompt: String,
    /// `starter` (built in, unchanged), `edited` (a starter member replaced by a file),
    /// `custom` (a file of its own). Read-only.
    pub source: String,
    /// The file it was read from; empty for an unchanged starter member. Read-only.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub path: String,
}

/// The `.md` text of `doc` (frontmatter and prompt).
pub fn render_md(doc: &TeamAgentDoc) -> String {
    let mut s = String::from("---\n");
    s.push_str(&format!("name: {}\n", doc.name.trim()));
    s.push_str(&format!("description: {}\n", one_line(&doc.description)));
    if !doc.model.trim().is_empty() {
        s.push_str(&format!("model: {}\n", one_line(&doc.model)));
    }
    if !doc.effort.trim().is_empty() {
        s.push_str(&format!("effort: {}\n", one_line(&doc.effort)));
    }
    if !doc.watches.is_empty() {
        s.push_str(&format!("watches: [{}]\n", doc.watches.join(", ")));
    }
    match &doc.tools {
        None => s.push_str("tools: all\n"),
        Some(t) => s.push_str(&format!(
            "tools: [{}]\n",
            t.iter()
                .map(|x| x.trim())
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
    s.push_str("team: true\n---\n");
    s.push_str(doc.prompt.trim());
    s.push('\n');
    s
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn doc_of(def: &AgentTypeDefinition, source: &str, path: &str) -> TeamAgentDoc {
    TeamAgentDoc {
        name: def.name.clone(),
        description: def.description.clone(),
        model: def.model.clone().unwrap_or_default(),
        effort: def.effort.clone().unwrap_or_default(),
        watches: def.watches.clone(),
        tools: def.allowed_tools.clone(),
        prompt: AgentPromptLoader::load_body(def)
            .map(|b| b.trim_end().to_string())
            .unwrap_or_default(),
        source: source.into(),
        path: path.into(),
    }
}

/// The team as Settings › Team lists it: the starter team (each replaced by a file of the same
/// name in `<config_dir>/agents`), then the other team files there, by name.
pub fn list(config_dir: &Path) -> Vec<TeamAgentDoc> {
    let dir = config_dir.join("agents");
    let mut files: Vec<(AgentTypeDefinition, String)> = Vec::new();
    for f in super::custom_agents::files_with_extension(&dir, "md") {
        if let (Some(def), _) = CustomAgentLoader::parse_agent_file(&f, None) {
            files.push((def, f.display().to_string()));
        }
    }
    let mut out: Vec<TeamAgentDoc> = Vec::new();
    for def in starter_team(None) {
        match files
            .iter()
            .position(|(d, _)| d.name.eq_ignore_ascii_case(&def.name))
        {
            Some(i) => {
                let (d, p) = files.remove(i);
                out.push(doc_of(&d, "edited", &p));
            }
            None => out.push(doc_of(&def, "starter", "")),
        }
    }
    let mut rest: Vec<TeamAgentDoc> = files
        .iter()
        .filter(|(d, _)| d.team)
        .map(|(d, p)| doc_of(d, "custom", p))
        .collect();
    rest.sort_by(|a, b| a.name.cmp(&b.name));
    out.extend(rest);
    out
}

/// The Lead's model name: the chosen team's lead model (docs/design/TEAMS.md; `lead` when it
/// sets none). Without a chosen team (legacy): `agent.team.lead.model`, else its definition's
/// (an edited `<config_dir>/agents/lead.md`, else the starter's), else `lead`. The `lead` alias
/// resolves at the router: the layout's (deprecated), the router default's, `big`, `auto`.
pub fn lead_model_name(config: &crate::config::OrcaConfig, config_dir: &Path) -> String {
    if let Some(team) = &config.agent.selected_team {
        return team.lead_model_name();
    }
    let configured = config
        .agent
        .team
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(LEAD))
        .and_then(|(_, v)| v.model.clone())
        .filter(|m| !m.trim().is_empty());
    configured
        .or_else(|| {
            list(config_dir)
                .into_iter()
                .find(|d| d.name.eq_ignore_ascii_case(LEAD))
                .map(|d| d.model)
                .filter(|m| !m.trim().is_empty())
        })
        .unwrap_or_else(|| crate::router_mode::LEAD_ALIAS.to_string())
        .trim()
        .to_string()
}

/// Write `doc` to `<config_dir>/agents/<name>.md` (creating the folder). Err: why it can't be
/// saved (a bad name, no description, no prompt).
pub fn save(config_dir: &Path, doc: &TeamAgentDoc) -> Result<PathBuf, String> {
    let name = doc.name.trim();
    if !valid_name(name) {
        return Err(
            "The name must be 1-40 lower-case letters, digits or dashes (it names the file)."
                .into(),
        );
    }
    if doc.description.trim().is_empty() {
        return Err("The description is empty: the Lead picks agents by it.".into());
    }
    if doc.prompt.trim().is_empty() {
        return Err("The prompt is empty.".into());
    }
    if doc
        .tools
        .as_ref()
        .is_some_and(|t| t.iter().all(|x| x.trim().is_empty()))
    {
        return Err("No tools are listed (choose all tools, or name at least one).".into());
    }
    let dir = config_dir.join("agents");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Can't create {}: {e}", dir.display()))?;
    let path = dir.join(format!("{name}.md"));
    let text = render_md(&TeamAgentDoc {
        name: name.to_string(),
        watches: super::custom_agents::normalize_watches(doc.watches.iter().map(String::as_str)),
        ..doc.clone()
    });
    // the file must read back as the same agent
    if CustomAgentLoader::parse_agent_content(&text, &path.display().to_string(), None)
        .0
        .is_none()
    {
        return Err("The definition would not read back; check the fields.".into());
    }
    std::fs::write(&path, text).map_err(|e| format!("Can't write {}: {e}", path.display()))?;
    Ok(path)
}

/// Remove `<config_dir>/agents/<name>.md`: a custom member goes, an edited starter member is
/// back to its built-in definition. Ok(false): there was no such file.
pub fn remove(config_dir: &Path, name: &str) -> Result<bool, String> {
    if !valid_name(name) {
        return Err("Not an agent name.".into());
    }
    let path = config_dir.join("agents").join(format!("{name}.md"));
    if !path.is_file() {
        return Ok(false);
    }
    // only team files: a hand-written custom agent is not Settings › Team's to delete
    match CustomAgentLoader::parse_agent_file(&path, None) {
        (Some(d), _) if d.team => {}
        _ => return Err("That file is not a team member; remove it by hand.".into()),
    }
    std::fs::remove_file(&path).map_err(|e| format!("Can't remove {}: {e}", path.display()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_starter_team_parses_with_its_models_and_watches() {
        let team = starter_team(None);
        assert_eq!(team.len(), STARTER.len());
        let by = |n: &str| team.iter().find(|d| d.name == n).unwrap().clone();
        assert!(team.iter().all(|d| d.team && !d.description.is_empty()));
        assert_eq!(by("reviewer").model.as_deref(), Some("claude-sonnet"));
        assert_eq!(by("art-lead").watches, ["image", "video"]);
        assert_eq!(by("music-lead").watches, ["music", "tts"]);
        assert_eq!(by("ops").watches.len(), 7);
        assert_eq!(by("engineer").allowed_tools, None);
        assert!(
            by("researcher")
                .allowed_tools
                .unwrap()
                .contains(&"web_search".to_string())
        );
        assert_eq!(by("lead").effort.as_deref(), Some("high"));
        // every body loads, without its frontmatter
        for d in &team {
            let body = AgentPromptLoader::load_body(d).unwrap();
            assert!(!body.starts_with("---"), "{}", d.name);
        }
    }

    #[test]
    fn art_and_music_prompts_ask_for_original_work_and_no_switching() {
        for n in [
            "art-lead",
            "pixel-artist",
            "3d-artist",
            "ui-icon-artist",
            "music-lead",
            "sound-designer",
        ] {
            let body = embedded_prompt(&format!("{RESOURCE_PREFIX}{n}.md")).unwrap();
            assert!(body.contains("Original work only"), "{n}");
            assert!(body.contains("franchise"), "{n}");
            assert!(
                body.contains("do not switch the layout") || body.contains("or switch the layout"),
                "{n}"
            );
        }
    }

    #[test]
    fn notes_live_under_the_project() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        let p = notes_path(tmp.path(), "Art Lead");
        assert!(
            p.ends_with(".orca/agents/art-lead/notes.md")
                || p.ends_with(".orca\\agents\\art-lead\\notes.md")
        );
        assert!(read_notes(tmp.path(), "art-lead").is_none());
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "- 2026-12-20 palette: #112233\n").unwrap();
        assert_eq!(
            read_notes(tmp.path(), "art-lead").as_deref(),
            Some("- 2026-12-20 palette: #112233")
        );
        assert!(notes_block(tmp.path(), "art-lead").contains("#112233"));
        let long: String = (0..2000).map(|i| format!("- note {i}\n")).collect();
        std::fs::write(&p, long).unwrap();
        let cut = read_notes(tmp.path(), "art-lead").unwrap();
        assert!(cut.starts_with("(earlier notes cut)\n- note "));
        assert!(cut.ends_with("- note 1999"));
    }

    #[test]
    fn the_lead_section_lists_the_team_with_resolved_models() {
        let team = starter_team(None);
        let lead = team.iter().find(|d| d.name == LEAD).unwrap();
        // the Lead runs on its own alias, so a layout (or the router default) picks its model
        assert_eq!(lead.model.as_deref(), Some("lead"));
        let resolve = |m: &str| (m == "big").then(|| "swift-qwen4-35b-a3b".to_string());
        let tmp = tempfile::tempdir().unwrap();
        let s = lead_section(lead, &team, &resolve, tmp.path());
        assert!(s.contains("- **engineer** (big -> swift-qwen4-35b-a3b; watches llm): Writes"));
        assert!(s.contains("- **reviewer** (claude-sonnet; watches llm; limited tools)"));
        assert!(!s.contains("- **lead**"));
        assert!(!s.contains("{{TEAM}}") && !s.contains("{{NOTES}}"));
    }

    #[test]
    fn the_leads_model_name_is_its_alias_unless_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = crate::config::OrcaConfig::default();
        assert_eq!(lead_model_name(&config, tmp.path()), "lead");
        // an edited lead.md
        let mut lead = list(tmp.path())
            .into_iter()
            .find(|d| d.name == LEAD)
            .unwrap();
        lead.model = "claude-sonnet".into();
        save(tmp.path(), &lead).unwrap();
        assert_eq!(lead_model_name(&config, tmp.path()), "claude-sonnet");
        // agent.team.lead.model over the file
        config.agent.team.insert(
            "lead".into(),
            crate::config::model::TeamMemberConfig {
                model: Some("big".into()),
                ..Default::default()
            },
        );
        assert_eq!(lead_model_name(&config, tmp.path()), "big");
    }

    #[test]
    fn settings_save_list_and_remove_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let listed = list(tmp.path());
        assert_eq!(listed.len(), STARTER.len());
        assert!(listed.iter().all(|d| d.source == "starter"));
        // edit a starter member
        let mut w = listed.iter().find(|d| d.name == "writer").unwrap().clone();
        w.model = "claude-haiku".into();
        w.watches = vec!["Chat".into(), "image".into()];
        save(tmp.path(), &w).unwrap();
        // and make a new one
        let doc = TeamAgentDoc {
            name: "level-builder".into(),
            description: "Builds levels\nfrom the design doc.".into(),
            model: "fast".into(),
            tools: Some(vec!["read_file".into(), "write_file".into()]),
            prompt: "Build the level.\n\n{{TASK}}".into(),
            ..Default::default()
        };
        save(tmp.path(), &doc).unwrap();
        let listed = list(tmp.path());
        let w2 = listed.iter().find(|d| d.name == "writer").unwrap();
        assert_eq!(w2.source, "edited");
        assert_eq!(w2.model, "claude-haiku");
        assert_eq!(w2.watches, ["llm", "image"]);
        let lb = listed.last().unwrap();
        assert_eq!(lb.name, "level-builder");
        assert_eq!(lb.source, "custom");
        assert_eq!(lb.description, "Builds levels from the design doc.");
        assert_eq!(lb.prompt, "Build the level.\n\n{{TASK}}");
        assert!(
            save(
                tmp.path(),
                &TeamAgentDoc {
                    name: "Bad Name".into(),
                    ..doc.clone()
                }
            )
            .is_err()
        );
        assert!(remove(tmp.path(), "writer").unwrap());
        assert_eq!(
            list(tmp.path())
                .iter()
                .find(|d| d.name == "writer")
                .unwrap()
                .source,
            "starter"
        );
        assert!(!remove(tmp.path(), "writer").unwrap());
        // a hand-written custom agent is left alone
        std::fs::write(
            tmp.path().join("agents/mine.md"),
            "---\nname: mine\ndescription: x\ntools: [read_file]\n---\nhi",
        )
        .unwrap();
        assert!(remove(tmp.path(), "mine").is_err());
        assert!(list(tmp.path()).iter().all(|d| d.name != "mine"));
    }

    #[test]
    fn the_registry_offers_the_team_only_in_team_mode() {
        let mut r = super::super::types::AgentTypeRegistry::new();
        r.set_team(starter_team(None));
        assert!(r.resolve("art-lead").is_none());
        assert_eq!(r.get_all().len(), 5);
        assert!(r.team_members().is_empty());
        r.set_team_enabled(true);
        assert_eq!(r.resolve("Art-Lead").unwrap().name, "art-lead");
        // the Lead is the main agent, never one to spawn
        assert!(r.resolve(LEAD).is_none());
        assert_eq!(r.team_lead().unwrap().name, LEAD);
        assert_eq!(r.team_members().len(), STARTER.len() - 1);
        assert_eq!(r.get_all().len(), 5 + STARTER.len() - 1);
        // a team file replaces a starter member; an ordinary custom agent stays on in every mode
        let (edited, _) = CustomAgentLoader::parse_agent_content(
            "---\nname: writer\ndescription: mine\nmodel: claude-haiku\ntools: all\nteam: true\n---\nhi",
            "/x/writer.md",
            None,
        );
        let (plain, _) = CustomAgentLoader::parse_agent_content(
            "---\nname: helper\ndescription: h\ntools: [read_file]\n---\nhi",
            "/x/helper.md",
            None,
        );
        r.register(edited.unwrap());
        r.register(plain.unwrap());
        assert_eq!(r.resolve("writer").unwrap().description, "mine");
        assert_eq!(
            r.team_members()
                .iter()
                .filter(|d| d.name == "writer")
                .count(),
            1
        );
        r.set_team_enabled(false);
        assert!(r.resolve("writer").is_none());
        assert!(r.resolve("helper").is_some());
    }

    #[test]
    fn tool_names_of_the_other_profile_map_to_registered_twins() {
        let registered: Vec<String> = ["read", "bash", "edit", "write"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let (def, warning) = CustomAgentLoader::parse_agent_content(
            "---\nname: r\ndescription: d\ntools: [read_file, read, edit_file, grep]\neffort: low\nwatches: [Chat, image, bogus]\n---\nx",
            "/x/r.md",
            Some(&registered),
        );
        let def = def.unwrap();
        assert_eq!(def.allowed_tools.unwrap(), ["read", "edit"]);
        assert!(warning.unwrap().contains("grep"));
        assert_eq!(def.effort.as_deref(), Some("low"));
        assert_eq!(def.watches, ["llm", "image"]);
    }
}
