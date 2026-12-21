//! Teams (docs/design/TEAMS.md): named agent teams a user owns, each with its members (name,
//! description, role prompt, model, effort, watched kinds, tools) and the member that leads.
//! Team mode runs on the session's chosen team: the Lead's prompt and model are the leading
//! member's, and the other members are the agents it can start.
//!
//! - **Templates** are built in and read-only: [`STARTER_ID`] is generated from the shipped
//!   `prompts/team/*.md` ([`super::team::STARTER`]). Copying one makes a team of one's own.
//! - **Storage** ([`TeamStore`]): one JSON file per team in a folder; the web host keeps a folder
//!   per user (`<state>/teams/<user id>/`), the CLI uses `<config>/teams/`. `selected.json` there
//!   names the team last chosen.
//! - **Model refs** are a router model or an alias. `big`, `fast`, `image` and `music` stay the
//!   GPU layout's (or the router-wide default's), since they describe what is loaded. The Lead's
//!   model is the leading member's `model`; empty or `lead` means the router's `lead` alias,
//!   which is deprecated and resolves layout → router default → `big` → `auto`. A member whose
//!   model is `lead` runs on the team's lead model.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use super::custom_agents::{CustomAgentLoader, normalize_watches};
use super::team::{self, LEAD, TeamAgentDoc};
use super::types::AgentTypeDefinition;

/// The built-in starter team's id (a template: read-only).
pub const STARTER_ID: &str = "builtin:starter";
/// Ids of built-in templates start with this.
pub const BUILTIN_PREFIX: &str = "builtin:";
/// The most members a team may have.
pub const MAX_MEMBERS: usize = 40;
/// The longest prompt a member may have (characters).
pub const MAX_PROMPT_CHARS: usize = 64 * 1024;
/// The most teams one user may keep.
pub const MAX_TEAMS: usize = 100;
/// The lead alias (deprecated in layouts; see the module docs).
pub const LEAD_ALIAS: &str = "lead";

/// One team member.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TeamMember {
    /// 1-40 of `a-z`, `0-9`, `-` (it names the member's notes folder too).
    pub name: String,
    /// What it does: the Lead picks members by it.
    pub description: String,
    /// The role prompt (markdown; may hold `{{TASK}}`, `{{CWD}}`, `{{PLATFORM}}`, and for the
    /// lead `{{TEAM}}` and `{{NOTES}}`).
    pub prompt: String,
    /// A router model or an alias (`auto`, `big`, `fast`, `image`, `music`, `lead`); empty: the
    /// Lead's model.
    pub model: String,
    /// `low`, `medium`, `high`, ...; empty: the spawn's or the config's.
    pub effort: String,
    /// The model kinds it is told about each turn (`llm`, `image`, ...).
    pub watches: Vec<String>,
    /// The tools it may use; `None`: all.
    pub tools: Option<Vec<String>>,
}

/// A team.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Team {
    /// `builtin:<name>` for a template; otherwise `[a-z0-9-]`, unique in its owner's store.
    pub id: String,
    pub name: String,
    /// Who owns it (the user's name, for display; the store it is in is what counts). None for
    /// a template.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// The member that leads (its prompt is the Lead's, its model the team's lead model).
    pub lead: String,
    pub members: Vec<TeamMember>,
    /// A built-in template (read-only).
    pub builtin: bool,
    /// What it was made from (a template's or team's id).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Unix seconds.
    pub created: i64,
    pub updated: i64,
}

impl Team {
    /// The leading member, if `lead` names one.
    pub fn lead_member(&self) -> Option<&TeamMember> {
        self.members
            .iter()
            .find(|m| m.name.eq_ignore_ascii_case(self.lead.trim()))
    }

    /// The team's lead model as set: the leading member's model; `None` when it sets none (or
    /// names the deprecated `lead` alias), so the router's `lead` alias decides.
    pub fn lead_model(&self) -> Option<String> {
        self.lead_member()
            .map(|m| m.model.trim().to_string())
            .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case(LEAD_ALIAS))
    }

    /// The model name the session's Lead runs on: [`Self::lead_model`], else the `lead` alias
    /// (the deprecated fallback chain).
    pub fn lead_model_name(&self) -> String {
        self.lead_model().unwrap_or_else(|| LEAD_ALIAS.to_string())
    }

    /// The agent definitions of this team, as the registry takes them
    /// ([`super::AgentTypeRegistry::set_team`]): the leading member as `lead` (the main agent's
    /// Team mode prompt), every other member as an agent to start. A member's `lead` model is
    /// the team's lead model. `registered_tool_names`: the session's tools, to map or drop
    /// unknown ones.
    pub fn definitions(
        &self,
        registered_tool_names: Option<&[String]>,
    ) -> Vec<AgentTypeDefinition> {
        let lead_model = self.lead_model();
        let lead_name = self.lead_member().map(|m| m.name.clone());
        let mut out = Vec::new();
        for m in &self.members {
            let is_lead = lead_name.as_deref() == Some(m.name.as_str());
            // a member called `lead` that doesn't lead would shadow the Lead
            if !is_lead && m.name.eq_ignore_ascii_case(LEAD) {
                continue;
            }
            let mut model = m.model.trim().to_string();
            if !is_lead
                && model.eq_ignore_ascii_case(LEAD_ALIAS)
                && let Some(l) = &lead_model
            {
                model = l.clone();
            }
            if is_lead && model.is_empty() {
                model = LEAD_ALIAS.to_string();
            }
            let description = if m.description.trim().is_empty() {
                "Leads the team.".to_string()
            } else {
                m.description.clone()
            };
            let doc = TeamAgentDoc {
                name: if is_lead {
                    LEAD.to_string()
                } else {
                    m.name.clone()
                },
                description,
                model,
                effort: m.effort.clone(),
                watches: m.watches.clone(),
                tools: m.tools.clone(),
                prompt: "-".into(),
                ..Default::default()
            };
            let resource = format!("teams:{}:{}", self.id, m.name);
            let text = team::render_md(&doc);
            let (def, warning) =
                CustomAgentLoader::parse_agent_content(&text, &resource, registered_tool_names);
            if let Some(w) = warning {
                tracing::debug!("team {} member {}: {w}", self.id, m.name);
            }
            if let Some(mut d) = def {
                d.team = true;
                d.prompt_body = Some(Arc::from(m.prompt.trim_end()));
                out.push(d);
            }
        }
        out
    }

    /// Why this team can't be saved (None: it can). Unknown models are not errors: a model may
    /// be loaded later (the editor warns).
    pub fn problem(&self) -> Option<String> {
        if self.name.trim().is_empty() {
            return Some("Give the team a name.".into());
        }
        if self.name.chars().count() > 80 {
            return Some("Team names are at most 80 characters.".into());
        }
        if self.members.is_empty() {
            return Some("A team needs at least one member: its lead.".into());
        }
        if self.members.len() > MAX_MEMBERS {
            return Some(format!("A team has at most {MAX_MEMBERS} members."));
        }
        let mut seen: Vec<String> = Vec::new();
        for m in &self.members {
            let n = m.name.trim();
            if !team::valid_name(n) {
                return Some(format!(
                    "Member name '{n}': use 1-40 lower-case letters, digits or dashes."
                ));
            }
            if seen.iter().any(|s| s == n) {
                return Some(format!("Two members are called {n}."));
            }
            seen.push(n.to_string());
            if m.prompt.trim().is_empty() {
                return Some(format!("{n}'s prompt is empty."));
            }
            if m.prompt.chars().count() > MAX_PROMPT_CHARS {
                return Some(format!("{n}'s prompt is too long."));
            }
            if m.tools
                .as_ref()
                .is_some_and(|t| t.iter().all(|x| x.trim().is_empty()))
            {
                return Some(format!(
                    "{n} has no tools listed (choose all tools, or name at least one)."
                ));
            }
        }
        let Some(lead) = self.lead_member() else {
            return Some("Choose the member that leads the team.".into());
        };
        for m in &self.members {
            if m.name != lead.name && m.name.eq_ignore_ascii_case(LEAD) {
                return Some(
                    "Only the leading member may be called 'lead' (rename it, or make it the lead)."
                        .into(),
                );
            }
            if m.name != lead.name && m.description.trim().is_empty() {
                return Some(format!(
                    "{}'s description is empty: the Lead picks members by it.",
                    m.name
                ));
            }
        }
        None
    }

    /// The team with names trimmed and watched kinds normalized.
    pub fn normalized(mut self) -> Self {
        self.name = self.name.trim().to_string();
        self.lead = self.lead.trim().to_string();
        for m in &mut self.members {
            m.name = m.name.trim().to_string();
            m.description = m
                .description
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            m.model = m.model.trim().to_string();
            m.effort = m.effort.trim().to_string();
            m.watches = normalize_watches(m.watches.iter().map(String::as_str));
            if let Some(t) = &mut m.tools {
                t.retain(|x| !x.trim().is_empty());
                for x in t.iter_mut() {
                    *x = x.trim().to_string();
                }
            }
        }
        self
    }
}

/// The built-in starter team, generated from the shipped `prompts/team/*.md`.
pub fn starter_template() -> Team {
    let members = team::starter_team(None)
        .into_iter()
        .map(|d| TeamMember {
            name: d.name.clone(),
            description: d.description.clone(),
            prompt: super::prompt_loader::AgentPromptLoader::load_body(&d)
                .map(|b| b.trim_end().to_string())
                .unwrap_or_default(),
            model: d.model.clone().unwrap_or_default(),
            effort: d.effort.clone().unwrap_or_default(),
            watches: d.watches.clone(),
            tools: d.allowed_tools.clone(),
        })
        .collect();
    Team {
        id: STARTER_ID.into(),
        name: "Starter team".into(),
        owner: None,
        lead: LEAD.into(),
        members,
        builtin: true,
        from: None,
        created: 0,
        updated: 0,
    }
}

/// Every built-in template.
pub fn templates() -> Vec<Team> {
    vec![starter_template()]
}

/// A built-in template by id.
pub fn template(id: &str) -> Option<Team> {
    templates().into_iter().find(|t| t.id == id)
}

/// Whether `id` may name a stored team (it names its file): 1-64 of `a-z`, `0-9`, `-`.
pub fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !id.starts_with('-')
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// A new id for a team called `name`: its slug and a short random suffix.
fn new_id(name: &str) -> String {
    let slug: String = name
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let slug: String = slug
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let slug: String = slug.chars().take(40).collect();
    let slug = slug.trim_matches('-');
    let mut b = [0u8; 3];
    let _ = getrandom::fill(&mut b);
    let suffix = format!("{:02x}{:02x}{:02x}", b[0], b[1], b[2]);
    if slug.is_empty() {
        format!("team-{suffix}")
    } else {
        format!("{slug}-{suffix}")
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Selected {
    #[serde(default)]
    team: Option<String>,
}

/// One owner's teams: `<dir>/<id>.json`, and `<dir>/selected.json` (the team last chosen).
pub struct TeamStore {
    dir: PathBuf,
    lock: Mutex<()>,
}

impl TeamStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            lock: Mutex::new(()),
        }
    }

    /// The CLI's store: `<config_dir>/teams/`.
    pub fn local(config_dir: &Path) -> Self {
        Self::new(config_dir.join("teams"))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, id: &str) -> Option<PathBuf> {
        valid_id(id).then(|| self.dir.join(format!("{id}.json")))
    }

    fn read(path: &Path) -> Option<Team> {
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str::<Team>(&text).ok()
    }

    /// The teams in the store, by name.
    pub fn list(&self) -> Vec<Team> {
        let Ok(rd) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut out: Vec<Team> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                let stem = p.file_stem()?.to_str()?.to_string();
                if p.extension()? != "json" || !valid_id(&stem) || stem == "selected" {
                    return None;
                }
                let mut t = Self::read(&p)?;
                t.id = stem;
                t.builtin = false;
                Some(t)
            })
            .collect();
        out.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then(a.id.cmp(&b.id))
        });
        out
    }

    /// A stored team by id.
    pub fn get(&self, id: &str) -> Option<Team> {
        let mut t = Self::read(&self.path(id)?)?;
        t.id = id.to_string();
        t.builtin = false;
        Some(t)
    }

    /// A team by id: a template (`builtin:…`) or a stored one.
    pub fn resolve(&self, id: &str) -> Option<Team> {
        if id.starts_with(BUILTIN_PREFIX) {
            template(id)
        } else {
            self.get(id)
        }
    }

    fn write(&self, team: &Team) -> Result<(), String> {
        let path = self.path(&team.id).ok_or("Not a team id.")?;
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| format!("Can't create {}: {e}", self.dir.display()))?;
        let text = serde_json::to_string_pretty(team).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("Can't write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("Can't write {}: {e}", path.display()))
    }

    /// A new team called `name`, a copy of `from` (a template or a team of this store; none:
    /// the starter template), owned by `owner`.
    pub fn create(
        &self,
        name: &str,
        from: Option<&str>,
        owner: Option<&str>,
    ) -> Result<Team, String> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.list().len() >= MAX_TEAMS {
            return Err(format!("You can keep at most {MAX_TEAMS} teams."));
        }
        let from_id = from.unwrap_or(STARTER_ID);
        let source = self
            .resolve(from_id)
            .ok_or_else(|| format!("No team or template {from_id}."))?;
        let name = if name.trim().is_empty() {
            format!("{} (copy)", source.name)
        } else {
            name.trim().to_string()
        };
        let t = now();
        let team = Team {
            id: new_id(&name),
            name,
            owner: owner.map(str::to_string),
            builtin: false,
            from: Some(source.id.clone()),
            created: t,
            updated: t,
            ..source
        }
        .normalized();
        if let Some(p) = team.problem() {
            return Err(p);
        }
        self.write(&team)?;
        Ok(team)
    }

    /// Save `team` over the stored team of its id (which must exist): its members, lead and name.
    pub fn save(&self, team: Team) -> Result<Team, String> {
        if team.id.starts_with(BUILTIN_PREFIX) {
            return Err("Built-in templates are read-only: copy one to change it.".into());
        }
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let old = self.get(&team.id).ok_or("No such team.")?;
        let team = Team {
            builtin: false,
            created: old.created,
            from: old.from.clone(),
            owner: old.owner.clone(),
            updated: now().max(old.updated + 1),
            ..team
        }
        .normalized();
        if let Some(p) = team.problem() {
            return Err(p);
        }
        self.write(&team)?;
        Ok(team)
    }

    /// Delete a stored team. Ok(false): there was none.
    pub fn delete(&self, id: &str) -> Result<bool, String> {
        if id.starts_with(BUILTIN_PREFIX) {
            return Err("Built-in templates can't be deleted.".into());
        }
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let Some(path) = self.path(id) else {
            return Ok(false);
        };
        if !path.is_file() {
            return Ok(false);
        }
        std::fs::remove_file(&path).map_err(|e| format!("Can't remove {}: {e}", path.display()))?;
        if self.selected().as_deref() == Some(id) {
            self.write_selected(None)?;
        }
        Ok(true)
    }

    /// The team chosen last (a template or stored id); None: none chosen yet.
    pub fn selected(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.dir.join("selected.json")).ok()?;
        serde_json::from_str::<Selected>(&text)
            .ok()?
            .team
            .filter(|t| !t.is_empty())
    }

    /// Remember `id` as the team chosen last.
    pub fn set_selected(&self, id: Option<&str>) -> Result<(), String> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.write_selected(id)
    }

    fn write_selected(&self, id: Option<&str>) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| format!("Can't create {}: {e}", self.dir.display()))?;
        let text = serde_json::to_string(&Selected {
            team: id.map(str::to_string),
        })
        .map_err(|e| e.to_string())?;
        std::fs::write(self.dir.join("selected.json"), text).map_err(|e| e.to_string())
    }

    /// The selected team, resolved (a deleted one: None).
    pub fn selected_team(&self) -> Option<Team> {
        self.resolve(&self.selected()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn by<'a>(defs: &'a [AgentTypeDefinition], n: &str) -> &'a AgentTypeDefinition {
        defs.iter().find(|d| d.name == n).unwrap()
    }

    #[test]
    fn the_starter_template_comes_from_the_shipped_prompts() {
        let t = starter_template();
        assert_eq!(t.id, STARTER_ID);
        assert!(t.builtin);
        assert_eq!(t.lead, "lead");
        assert_eq!(t.members.len(), team::STARTER.len());
        let lead = t.lead_member().unwrap();
        assert_eq!(lead.model, "lead");
        assert!(
            lead.prompt
                .starts_with("TEAM MODE: YOU LEAD A TEAM OF AGENTS.")
        );
        let reviewer = t.members.iter().find(|m| m.name == "reviewer").unwrap();
        assert_eq!(reviewer.model, "claude-sonnet");
        assert!(reviewer.tools.is_some());
        assert_eq!(t.problem(), None);
        // the starter's lead model is the (deprecated) router alias
        assert_eq!(t.lead_model(), None);
        assert_eq!(t.lead_model_name(), "lead");
    }

    #[test]
    fn definitions_carry_the_teams_prompts_models_and_lead() {
        let mut t = starter_template();
        let eng = t.members.iter_mut().find(|m| m.name == "engineer").unwrap();
        eng.model = "claude-haiku".into();
        eng.prompt = "You build games. {{TASK}}".into();
        eng.effort = "low".into();
        // a member on `lead` follows the team's lead model
        t.members
            .iter_mut()
            .find(|m| m.name == "writer")
            .unwrap()
            .model = "lead".into();
        // the researcher leads, on its own model
        t.lead = "researcher".into();
        t.members
            .iter_mut()
            .find(|m| m.name == "researcher")
            .unwrap()
            .model = "swift-qwen4-35b-a3b".into();
        // the old lead member can't stay `lead` when it doesn't lead
        t.members.retain(|m| m.name != "lead");
        assert_eq!(t.problem(), None);
        let defs = t.definitions(None);
        let e = by(&defs, "engineer");
        assert_eq!(e.model.as_deref(), Some("claude-haiku"));
        assert_eq!(e.effort.as_deref(), Some("low"));
        assert!(e.team);
        let body = crate::orchestration::prompt_loader::AgentPromptLoader::load_body(e).unwrap();
        assert_eq!(body, "You build games. {{TASK}}");
        // the leading member is the registry's `lead`
        let l = by(&defs, LEAD);
        assert_eq!(l.model.as_deref(), Some("swift-qwen4-35b-a3b"));
        assert!(defs.iter().all(|d| d.name != "researcher"));
        assert_eq!(
            by(&defs, "writer").model.as_deref(),
            Some("swift-qwen4-35b-a3b")
        );
        assert_eq!(t.lead_model_name(), "swift-qwen4-35b-a3b");
        // the registry offers them in Team mode, the lead never as an agent
        let mut r = crate::orchestration::types::AgentTypeRegistry::new();
        r.set_team(defs);
        r.set_team_enabled(true);
        assert_eq!(
            r.resolve("engineer").unwrap().model.as_deref(),
            Some("claude-haiku")
        );
        assert!(r.resolve(LEAD).is_none());
        assert_eq!(
            r.team_lead().unwrap().model.as_deref(),
            Some("swift-qwen4-35b-a3b")
        );
    }

    #[test]
    fn a_lead_without_a_model_falls_back_to_the_lead_alias() {
        let mut t = starter_template();
        t.members[0].model = String::new();
        assert_eq!(t.lead_model(), None);
        assert_eq!(t.lead_model_name(), "lead");
        assert_eq!(
            by(&t.definitions(None), LEAD).model.as_deref(),
            Some("lead")
        );
        // and a member on `lead` stays on the alias
        let w = t.members.iter_mut().find(|m| m.name == "writer").unwrap();
        w.model = "lead".into();
        assert_eq!(
            by(&t.definitions(None), "writer").model.as_deref(),
            Some("lead")
        );
    }

    #[test]
    fn the_leads_model_falls_back_through_the_routers_lead_alias() {
        use crate::router_mode::{LeadModel, RouterModels};
        let models = |pairs: &[(&str, &str, &str)]| RouterModels {
            layout: Some("daily".into()),
            layout_aliases: pairs
                .iter()
                .map(|(a, m, _)| (a.to_string(), m.to_string()))
                .collect(),
            alias_sources: pairs
                .iter()
                .map(|(a, _, s)| (a.to_string(), s.to_string()))
                .collect(),
            auto_chat: Some("loaded-now".into()),
            ..Default::default()
        };
        let lead_of = |team: &Team, m: &RouterModels| LeadModel::of(m, &team.lead_model_name());
        // the team's own lead model wins over a layout's (deprecated) lead alias
        let mut own = starter_template();
        own.members[0].model = "claude-sonnet".into();
        let m = models(&[
            ("lead", "claude-opus", "layout"),
            ("big", "swift", "layout"),
        ]);
        assert_eq!(lead_of(&own, &m).unwrap().model, "claude-sonnet");
        // an alias as the team's lead model resolves at the router
        own.members[0].model = "big".into();
        assert_eq!(lead_of(&own, &m).unwrap().model, "swift");
        // none set: the layout's lead alias (deprecated)
        let none = starter_template();
        let l = lead_of(&none, &m).unwrap();
        assert_eq!(
            (l.model.as_str(), l.source.as_deref()),
            ("claude-opus", Some("layout"))
        );
        // no lead alias anywhere: big
        let m = models(&[("big", "swift", "layout"), ("lead", "swift", "fallback")]);
        let l = lead_of(&none, &m).unwrap();
        assert_eq!(
            (l.model.as_str(), l.source.as_deref()),
            ("swift", Some("fallback"))
        );
        // nothing for big either: auto (what is loaded now)
        let m = models(&[("lead", "loaded-now", "auto")]);
        assert_eq!(lead_of(&none, &m).unwrap().model, "loaded-now");
    }

    #[test]
    fn problems_are_named() {
        let mut t = starter_template();
        t.lead = "nobody".into();
        assert!(t.problem().unwrap().contains("leads"));
        let mut t = starter_template();
        t.members[3].name = "Bad Name".into();
        assert!(t.problem().unwrap().contains("lower-case"));
        let mut t = starter_template();
        let dup = t.members[2].clone();
        t.members.push(dup);
        assert!(t.problem().unwrap().contains("Two members"));
        let mut t = starter_template();
        t.members[2].prompt = " ".into();
        assert!(t.problem().unwrap().contains("prompt is empty"));
        let mut t = starter_template();
        t.name = "".into();
        assert!(t.problem().is_some());
        // a member named lead that does not lead
        let mut t = starter_template();
        t.lead = "engineer".into();
        assert!(t.problem().unwrap().contains("'lead'"));
        // unknown models are fine (they may load later)
        let mut t = starter_template();
        t.members[1].model = "no-such-model".into();
        assert_eq!(t.problem(), None);
    }

    #[test]
    fn the_store_creates_copies_saves_selects_and_deletes() {
        let tmp = tempfile::tempdir().unwrap();
        let store = TeamStore::new(tmp.path().join("u1"));
        assert!(store.list().is_empty());
        assert_eq!(store.selected(), None);
        let a = store.create("Game dev", None, Some("alice")).unwrap();
        assert!(a.id.starts_with("game-dev-"));
        assert_eq!(a.from.as_deref(), Some(STARTER_ID));
        assert_eq!(a.owner.as_deref(), Some("alice"));
        assert!(!a.builtin);
        assert_eq!(a.members.len(), team::STARTER.len());
        // copy a team of one's own
        let b = store.create("", Some(&a.id), Some("alice")).unwrap();
        assert_eq!(b.name, "Game dev (copy)");
        assert_ne!(a.id, b.id);
        // save: rename and edit; created, owner and from are kept
        let mut edit = a.clone();
        edit.name = "Research".into();
        edit.members[1].model = "fast".into();
        edit.owner = Some("mallory".into());
        let saved = store.save(edit).unwrap();
        assert_eq!(saved.name, "Research");
        assert_eq!(saved.owner.as_deref(), Some("alice"));
        assert!(saved.updated > a.updated || saved.updated >= a.created);
        assert_eq!(store.get(&a.id).unwrap().members[1].model, "fast");
        assert_eq!(
            store
                .list()
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>(),
            ["Game dev (copy)", "Research"]
        );
        // a bad save is refused and changes nothing
        let mut bad = saved.clone();
        bad.lead = "ghost".into();
        assert!(store.save(bad).is_err());
        assert_eq!(store.get(&a.id).unwrap().lead, "lead");
        // templates are read-only
        assert!(store.save(starter_template()).is_err());
        assert!(store.delete(STARTER_ID).is_err());
        // selection
        store.set_selected(Some(&a.id)).unwrap();
        assert_eq!(store.selected_team().unwrap().name, "Research");
        store.set_selected(Some(STARTER_ID)).unwrap();
        assert!(store.selected_team().unwrap().builtin);
        store.set_selected(Some(&b.id)).unwrap();
        assert!(store.delete(&b.id).unwrap());
        assert_eq!(store.selected(), None);
        assert!(!store.delete(&b.id).unwrap());
        // ids can't leave the folder
        assert!(store.get("../u2/x").is_none());
        assert!(store.delete("../../etc").is_ok_and(|d| !d));
        assert!(store.create("x", Some("../other"), None).is_err());
    }

    #[test]
    fn one_store_never_sees_anothers_teams() {
        let tmp = tempfile::tempdir().unwrap();
        let alice = TeamStore::new(tmp.path().join("1"));
        let bob = TeamStore::new(tmp.path().join("2"));
        let a = alice.create("Alice's", None, Some("alice")).unwrap();
        assert!(bob.list().is_empty());
        assert!(bob.get(&a.id).is_none());
        assert!(bob.save(a.clone()).is_err());
        assert!(!bob.delete(&a.id).unwrap());
        assert!(bob.create("mine", Some(&a.id), None).is_err());
        assert!(alice.get(&a.id).is_some());
    }
}
