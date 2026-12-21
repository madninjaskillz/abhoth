# Teams: each user's own agent teams, edited from the mode picker (0.17.20)

Team mode (LAYOUTS-V2.md §4, §9) used to run one team for the whole server: the starter team
shipped in `prompts/team/*.md`, edited for everyone in Settings › Team (`<config>/agents/*.md`), and
the Lead's model came from the GPU layout (`[layouts.X.model_aliases] lead`). This makes teams
their own thing:

- a **team** is a named set of members (Lead included), each with its role prompt, model,
  effort, watched model kinds and tools;
- **each user owns their teams** and may keep several ("Game dev", "Research");
- **built-in templates** are read-only; copying one (or one of your own teams) makes a team of
  your own;
- the **mode picker** (the mode chip above the prompt box) chooses the project's team and opens
  its editor;
- **GPU layouts no longer carry team settings.** `big`, `fast`, `image` and `music` stay layout
  (and router-wide) aliases because they describe what is loaded; the Lead's model is the team's.

## 1. The model

```jsonc
// <state>/teams/<user id>/<team id>.json
{
  "id": "game-dev-3f9a1c",          // slug of the name + 6 hex; [a-z0-9-], 1-64; names the file
  "name": "Game dev",
  "owner": "ann",                   // display only: the folder it lives in is what counts
  "lead": "lead",                   // the member that leads
  "members": [
    { "name": "lead", "description": "Plans the work…", "prompt": "TEAM MODE: …{{TEAM}}…",
      "model": "claude-opus", "effort": "high", "watches": ["llm", "image"], "tools": null },
    { "name": "engineer", "description": "Writes, changes and tests code…", "prompt": "…{{TASK}}",
      "model": "big", "effort": "high", "watches": ["llm"], "tools": null }
  ],
  "builtin": false,
  "from": "builtin:starter",        // what it was copied from
  "created": 1798000000, "updated": 1798000500
}
```

`crates/orca-core/src/orchestration/teams.rs` (`Team`, `TeamMember`, `TeamStore`, the templates).

- **Members.** `name` is 1-40 of `a-z 0-9 -` (it names the member's notes folder,
  `.orca/agents/<name>/notes.md`, as before). `description` is what the Lead picks members by
  (required for every member but the lead). `prompt` is markdown with `{{TASK}}`, `{{CWD}}`,
  `{{PLATFORM}}`; the lead's may hold `{{TEAM}}` (the roster) and `{{NOTES}}`; the team rules
  (notes, models) are appended to every member's prompt as before. `tools: null` is all tools.
- **The lead** is one of the members, named by `lead`. At run time it becomes the registry's
  `lead` (the Team mode part of the main agent's system prompt, never an agent to start); the
  others are the agents the Lead can start. A member other than the lead may not be called
  `lead`.
- **Model refs** are a router model (`claude-haiku`, `swift-qwen4-35b-a3b`) or an alias:
  - `auto`: whatever chat model is loaded now;
  - `big`, `fast`, `image`, `music`: the active GPU layout's, else the router-wide default
    (`[model_aliases]`), else auto — unchanged (LAYOUTS-V2.md 9.1);
  - `lead`: the team's lead model (for a member: "run on what the Lead runs on");
  - empty: for a member, the Lead's model (the session's); for the lead, see below.
- **The Lead's model** is the leading member's `model`. When it is empty or `lead`, the team sets
  none and the router's `lead` alias decides, which is **deprecated** and kept only for backward
  compatibility: the active layout's `model_aliases.lead`, then the router-wide default's, then
  `big`, then `auto` (exactly the 0.17.5-0.17.7 resolution, so nothing changes for a team copied
  from the starter until its Lead's model is set). The built-in starter's lead says `lead`.
  - *Deviation from the brief, on purpose:* the brief's chain was team → layout lead → big →
    auto. The router-wide default `lead` (`claude-opus` on DeepThought) sits between layout and
    big because that is what resolving the `lead` alias does today; dropping it would silently
    move every existing Team-mode session from claude-opus to big. It is deprecated alongside
    the layout's `lead`.
- **Validation** (server: `Team::problem`; client: `teamsModel.problems`): a name; 1-40 members;
  valid, unique member names; a lead that names a member; a prompt for each; a description for
  each non-lead; a tools list that names something. **Unknown models are warnings only** (in the
  editor): a model may be loaded later, and the router answers for it then.

## 2. Templates

`teams::templates()`: today one, `builtin:starter` ("Starter team"), generated at run time from
the shipped `prompts/team/*.md` (Lead plus 15 members: their frontmatter's model, effort,
watches and tools, and the body as the prompt). Read-only (PUT and DELETE refuse them); the
editor opens them read-only with **Copy to edit**.

## 3. Storage

- **Web host (and the desktop app, which is a web host with a local admin):** per user,
  server-side, next to the other per-user state in the state home (`<state>/teams/<user id>/`;
  `local/` on a server without accounts), so teams follow the user across devices. One JSON file
  per team, written through a temp file; `selected.json` holds the team the user chose last.
  At most 100 teams per user.
- **CLI:** `<config>/teams/` (the same files); `selected.json` there is read at startup when the
  session is in Team mode. There is no CLI editor: copy a team's JSON from the web host or edit
  the files.
- The legacy Settings › Team files (`<config>/agents/*.md` with `team: true`) and `agent.team.<name>`
  settings still apply, but only to a session **without** a chosen team (the starter team as
  before). A chosen team is authoritative: team files neither replace nor add members, and
  `agent.team` overrides are not applied.

## 4. Selection

- **Per project, per user.** `POST /api/projects/{pid}/team {team}` sets the project's team
  (`project-teams.json`, `<user id>/<team id>`, next to `project-modes.json`) and makes it the
  user's last chosen team (`selected.json`). A project with no choice of its own uses its
  owner's last chosen team; no choice at all is the starter team (and its legacy files).
- **Switching rebuilds the session** the same way a mode switch does: `LiveSession::set_team`
  marks the session to be made again before its next turn (refused during a turn, like the mode);
  the rebuild (`RebuildFn`, now `(profile, mode, team)`) sets `config.agent.selected_team`, makes
  a new orchestrator with the team's definitions (`AgentTypeRegistry::set_owned_team`), and the
  agent tabs adopt it, so background agents carry on (0.17.13). The conversation is kept.
- **Saving a team that sessions use** hands them the new version (`set_preferred_team`, applied
  before their next turn); deleting it drops them back to no chosen team.
- **The Lead's model:** when the session is in Team mode and the team changes (or the team is
  saved again), Team mode is "entered" again on the next turn, so the session moves to the new
  team's lead model ("Team mode: Lead runs on …"), as entering Team mode does (LAYOUTS-V2.md 9.1).
- The config field is `agent.selected_team` (`#[serde(skip)]`: never read from or written to
  config.json).

## 5. APIs (web host)

All scoped to the signed-in user (`Principal.user_id`); **an admin has no special access** to
other users' teams. Another user's team id is simply "No such team" (404).

| Method | Path | Body / answer |
|---|---|---|
| GET | `/api/teams` | `{teams, templates, selected, kinds, tools, aliases}` |
| POST | `/api/teams` | `{name, from}` → `{ok, team}` (from: a template id, default `builtin:starter`, or one of the caller's team ids) |
| GET | `/api/teams/{id}` | the team (a template id works too) |
| PUT | `/api/teams/{id}` | the whole team → `{ok, team, sessions}` (rename = a new `name`) |
| DELETE | `/api/teams/{id}` | `{ok, removed, sessions}` |
| GET | `/api/projects/{pid}/team` | `{team, name, mine, explicit, readOnly}` |
| POST | `/api/projects/{pid}/team` | `{team}` (null: none) → `{ok, team, message}`; 409 when the session refuses (a turn is running; the server's own startup session) |

`/api/admin/team` (Settings › Team) is gone. Audit events: `team.create`, `team.save`,
`team.delete`, `team.project`.

## 6. UI

- **Mode picker** (`StatusStrip` › `ModeChip`): under the modes, a **Team** section
  (`features/teams/TeamSection.tsx`): a team dropdown (your teams, then the built-in templates),
  **Edit team…**, and **New team** (from a template or a copy of one of your teams; it is chosen
  for the project and opened in the editor). It says "(used when the mode is team)" in other
  modes.
- **Editor** (`features/teams/TeamEditor.tsx`, a dialog): the team's name (rename); the **Lead**
  selector; the member list (the lead crowned, each member's model, red/amber dots for errors and
  warnings) with **Add**, **Duplicate**, **Move up/down** and **Remove**; the open member's name,
  **model** dropdown (the Lead's / the aliases with what each names now / the router's models from
  `/api/projects/{pid}/models`, and the current value kept when unlisted), description, effort,
  watched kinds, tools and a markdown **prompt** textarea. Errors block **Save**; unknown models
  only warn. **Copy** (or **Copy to edit** on a template) and **Delete team**. Its state changes
  are pure (`teamsModel.editorReducer`).
- **Settings › Team** is a pointer to the mode chip.
- **Router admin › Setup › Layouts:** "Team models" became **Model aliases** (big, fast, image,
  music, and any other the config uses) in the defaults and in each layout. A `lead` still set is
  shown, marked **deprecated** (only a fallback for teams that set no lead model), so it can be
  cleared; it is not offered otherwise. The router itself is unchanged and still resolves `lead`.

## 7. Tests

- orca-core `orchestration::teams`: the starter template from the shipped prompts; definitions
  carry the team's prompts, models, efforts and lead (a member on `lead` follows the team's lead
  model); the lead-model fallback chain through the router's `lead` alias (team → layout → default
  → big → auto); validation; the store's create/copy/save/select/delete and path safety; one
  store never sees another's teams.
- orca-cli `agent_host::team_mode_runs_on_the_chosen_teams_lead_and_members`: the Lead's prompt
  and roster, and a member's prompt and model in its request, come from the chosen team; the
  starter team and a legacy team file are not used.
- orca-webui `accounts::teams_are_each_users_own`: CRUD over HTTP, templates read-only, another
  user (and an admin) can't list, read, change, delete, copy or choose a user's team; choosing a
  team hands the session it and remembers it; saving hands running sessions the new version;
  deleting drops them back.
- orca-webui `native_extras::choosing_a_team_rebuilds_the_session_with_it_before_the_next_turn`.
- client `test/teamsModel.test.ts`: add member, change model, edit prompt, duplicate, reorder,
  remove, the lead (choose, rename, remove), validation (unknown models warn), saved, the model
  dropdown, the Team section's choices.
