# Tools: modes, per-tool settings, and user-built tools

**Names ([NAMES.md](../NAMES.md)):** Sothoth Router (router), Migo Bridge (bridge), Nodens
Supervisor (supervisor). Related: [LOCAL-ENGINES.md](LOCAL-ENGINES.md) (media tools, Expose as
tool, `machine/tools.json`).

## 1. What the user asked for (2026-11-29)

- A **Tools** setting that lists every tool. Each tool is **Off**, **Ask** (request permission)
  or **Always allow**.
- Some tools have their own settings. Example: the image tool can go through the Sothoth Router
  or to one of the configured image engines.
- An **Add tool** button, so users can build their own tools. Python was the first guess; look at
  what other harnesses do.

## 2. What other harnesses do (survey, 2026-11)

| Harness | Permission model | User-built tools |
|---|---|---|
| **Claude Code** | `permissions.allow / ask / deny` rules, `Tool(specifier)` (e.g. `Bash(git *)`), deny > ask > allow; session modes (default, acceptEdits, plan, bypass); `PreToolUse` hooks can allow or block a call. | MCP servers (stdio, HTTP; user, project and `.mcp.json` scopes), skills (folders of instructions and scripts), slash commands, plugins. |
| **Open WebUI** | Tools are switched on per model or per chat; no per-call approval. | **Python Tools**: a `class Tools` whose typed, docstringed methods become the JSON schema; `Valves` (admin settings) and `UserValves` (per user), set in the UI, never in code; built-in code editor. They run **in the server process** with full rights, which its docs warn about. Functions (Pipes, Filters, Actions) extend the server itself. OpenAPI tool servers and MCP (through `mcpo` or native HTTP). |
| **LibreChat** | Per agent: which tools and actions it has. | **Actions**: paste or import an OpenAPI spec, each operation becomes a tool, auth (API key or OAuth) stored with the action. MCP servers in `librechat.yaml` and from the UI. |
| **Cline / Roo Code** | Auto-approve by category (read, edit, run commands with an allowed-command list, browser, MCP); per MCP tool `alwaysAllow`; Roo modes restrict tool groups. | MCP marketplace; "add a tool that…" makes the agent **write and install an MCP server** for you. |
| **Continue** | Per tool **Automatic / Ask First / Excluded**. | MCP servers as config blocks (`config.yaml`), from the Hub. |
| **Goose** | Global mode (autonomous, manual, smart approval, chat only) and per tool **Always allow / Ask before / Never allow**. | **Extensions** = MCP servers (built-in, stdio command, streamable HTTP), added from the UI or a deep link. |
| **LM Studio** | A confirm dialog per tool call with "always allow this tool". | MCP (`mcp.json`, Cursor's format) and **plugins** (TypeScript SDK: tools providers). |
| **Cursor** | Per MCP tool toggles; auto-run with allow and deny lists for commands. | MCP (`mcp.json`, stdio, SSE, HTTP). |
| **MCP** | Tool annotations (`readOnlyHint`, `destructiveHint`, `openWorldHint`) are hints only; the host decides. | stdio (a command the host starts) and Streamable HTTP (SSE is deprecated). The common way to add tools everywhere. |

What this tells us:

1. **Three modes per tool is the norm.** Continue and Goose both have exactly Off / Ask / Allow,
   on top of a global default. Claude Code adds argument rules (`Bash(git *)`), which Abhoth
   already has as `permissions.allowPatterns` / `denyPatterns`.
2. **MCP is the way to add tools.** Every harness supports it; most user-built tools are MCP
   servers. It should be the first "Add tool" choice.
3. **OpenAPI import** (LibreChat) covers web APIs with no code.
4. **Script tools** (Open WebUI) are popular because they are one file with a typed function,
   a docstring and settings ("valves") set in the UI. Open WebUI's mistake is running them
   in-process; we run them in a separate process with limits.
5. **"Let the agent write it"** (Cline) is cheap on top of script tools: the agent writes the
   file and the user reviews it in the editor before it is saved.

## 3. Decisions

### 3.1 Tool sets and modes (user decision, 2026-11-29)

Tools are chosen **per model**, through **tool sets**:

- A **tool set** is a named collection that gives each tool a mode: **Off**, **Ask** (request
  permission) or **Always allow**. Users create, copy, rename and delete sets. Examples shipped
  as starting points: **Default**, **Full**, **Pi** and **Chat only**.
- Each set also says what happens to tools it does not list (`unlisted`):
  - `default`: today's rules (the advertised list and the Approvals settings by risk);
  - `on`: offered, with the Approvals settings deciding whether it asks;
  - `off`, `ask`, `allow`: that mode.
- Each **model** is assigned a set: Local Engines LLM models, Sothoth Router models and Cloud
  models alike, by model name. A model with no assignment uses the **default set**.
- A **project** can override the set (only through the "This project" override list; no per-tool
  per-project modes). The override is the registered value `toolSet` in 🟦A's
  `project-overrides.json` (`Backing::Value`, D157): This project lists it with Reset to global,
  and the Tools tab's "Projects using this set" sets it (`PUT /api/admin/tools/projects/{pid}`
  `{set}`). The session gets it as the runtime-only `project.toolSet` (never in config.json;
  `LiveSession::set_project_tool_set`).
- **Which set is active**, worked out on every request (so a failover to another model changes
  it): the project override, else the current model's set, else `tools.defaultSet`, else
  **Default**. (The project override wins over the model's set because it is an override; the
  model's set wins over the default.)

In config.json (all written only when not empty, so older files round-trip unchanged):

```json
"tools": {
  "defaultSet": "Default",
  "sets": {
    "Default":   { "modes": { "bash": "ask" }, "unlisted": "default" },
    "Chat only": { "modes": {}, "unlisted": "off" }
  },
  "modelSets": { "qwen3-coder-pi": "Pi", "claude-sonnet": "Full" }
}
```

What the modes do:

- **Off**: the tool is not offered to the model at all (not in the native tool list or the system
  prompt), and a call to it anyway is refused.
- **Ask**: the existing approval prompt, also when an auto-approve setting would allow it (an
  explicit Ask beats the global flags). "Yes to all" in the prompt still works for the session.
- **Always allow**: runs without asking. `permissions.denyPatterns` still win, and the sandbox,
  plan mode and the directory restriction still apply.
- An explicit Ask or Always allow on a tool that is not advertised by default (archive, network,
  a custom tool) **adds it** to what the model sees. That is how a set turns a tool on.
- MCP tools: a mode on the server (`mcp:<server>`) covers all its tools; a mode on a tool
  (`mcp_<server>_<tool>`) beats it.

**Migration.** The existing approval and tool-list settings *are* the Default set: a Default set
with no modes of its own behaves exactly as before (`permissions.disabledTools` is Off,
`permissions.alwaysApprove` is Always allow, the auto-approve flags decide the rest). When the
Tools tab first saves a mode in Default, the tool is taken out of those two lists so there is one
answer. The old keys stay readable (Advanced, `/config`) and still apply to tools Default doesn't
list. Other sets don't read the two lists.

**The Pi-tuned model** gets the **Pi** set: `unlisted: default` with no modes, so under the Pi
tool profile its list is exactly Pi's (stable) unless the user switches a tool on or off in it.
Custom tools join a set's list only when that set enables them.

### 3.2 Per-tool settings (global, not per set)

- A built-in tool's settings are **existing config keys**, grouped under the tool
  (`orca_core::agent::tool_modes::settings_keys`): the Tools tab shows them with the same
  editors as the other tabs, so there is one place they are stored. Examples: `bash` →
  `shell.*`; `generate_image` → its destination and `imageGen.*` defaults; `web_search` → the
  search settings.
- **Where a media tool sends its work** (Router chosen, a specific Sothoth Router target, a
  specific Local Engine) is **one setting per kind**, 🟩B's engine preference
  (`orca_core::engine_prefs`, `<config dir>/engine-preferences.json`), shared with the composer's
  Engines menu: absent = Router chosen, `server[/card][/engine]` = a router target (sent as
  `x-abhoth-prefer`), `local:<engine id>` = a Local Engine. The Tools tab reads
  `GET /api/engine-choices` and writes `PUT /api/engine-preferences`; there is no second copy.
- A user-built tool declares its settings itself (3.4), Open WebUI's valves: name, type
  (`text`, `int`, `bool`, `secret`), description, default. Values live with the tool; secrets
  are stored masked and are never returned by the API or shown again.

### 3.3 The tool list

`GET /api/tools` lists every tool the agent could have, from the **tool registry** (the same
registry sessions use), so new tools appear without changes here: 🟦A's `generate_image`,
`speak`, `transcribe`, `make_music`, engines exposed as tools, MCP tools, custom tools. Each entry:
name, description, risk, source (`built-in`, `media`, `mcp`, `script`, `http`), group, mode
(effective), whether the mode is explicit, and its settings keys.

### 3.4 Add tool

Builder types, in order of value:

1. **MCP server** (stdio command, or a URL for Streamable HTTP): name, command and arguments
   (or URL), environment (values may be secrets). **Test** connects and lists the tools. Stored
   in config.json's existing `mcpServers`.
2. **Script (Python)**: a file like Open WebUI's, but run out of process:

   ```python
   """Weather: current conditions for a city."""

   SETTINGS = {"api_key": {"type": "secret", "description": "Weather API key"}}

   def weather(city: str, units: str = "metric") -> str:
       """Current weather for a city.

       :param city: City name, e.g. "Leeds"
       :param units: "metric" or "imperial"
       """
       key = settings["api_key"]
       ...
   ```

   Every public top-level function is a tool; its type hints and defaults become the JSON
   schema (`str` → string, `int` → integer, `float` → number, `bool` → boolean, `list` → array,
   `dict` → object, `Literal[...]` → enum), its docstring the description and `:param x:` lines
   the parameter descriptions. The editor shows the schema preview as you type (parsed with
   Python's `ast`, so nothing in the file runs) and has a **Test** button that calls a function
   with arguments you fill in.
3. **HTTP / OpenAPI**: paste an OpenAPI 3 document (JSON; YAML is converted first), pick operations;
   each becomes a tool (operationId, summary, path, query and JSON body parameters). A base URL
   and an auth header (secret) are the tool's settings.
4. **"Describe it"** (later): the agent drafts a script tool from a description into the editor;
   nothing is saved until the user saves it.

### 3.5 Script tool safety

- Runs in a **separate process**: `python3 -I` (isolated: no user site-packages, no `PYTHON*`
  environment) in a fresh temporary folder, never in the server process.
- **Clean environment**: only `PATH`, `HOME` (the temporary folder), `LANG` and the tool's own
  settings, passed in on stdin, never in the code.
- **Timeout** (default 30 s, at most 300 s), output capped at 256 KB, the process tree killed on
  timeout.
- **Network and file system**: on Linux, when `bwrap` (bubblewrap) is installed, the script runs
  with the network off (unless the tool's "needs network" is set) and only its temporary folder
  writable. Elsewhere these limits can't be enforced, and the editor says so.
- Default mode for a new custom tool is **Ask**; only admins can add or change tools.
- Packages: the standard library only in this version. `uv` with a per-tool venv is the
  follow-up (`requirements:` like Open WebUI's frontmatter).

### 3.6 The Tools tab

- A **set picker** (New, Copy, Rename, Delete; Default can't be deleted) and the set's editor:
  every tool with its Off / Ask / Always allow control, its description, and "unlisted tools".
- **Models using this set**: the assignments (add a model by name or from the known models,
  remove one), and which set is the default.
- Per-tool **settings** expanders (global).
- **Add tool** (3.4).

## 4. Stages

1. **Tools tab**: tool sets, model assignments, the project override key, descriptions, config
   expanders, the agent loop obeying the active set, migration.
2. **Add tool → MCP server** (stdio exists; add the form, Test, and Streamable HTTP).
3. **Add tool → Script (Python)**: editor, schema preview, Test, sandboxed run.
4. **Add tool → HTTP / OpenAPI**.

## 5. Shipped

All four stages shipped together (2026-11-29):

- **Core** (`orca_core::agent::tool_sets`): sets, built-in starting points (Default, Full, Pi,
  Chat only), `active_set(config, model)`, MCP server keys. `permissions::evaluate_in_set` is the
  permission check (the session, early tool runs); `tool_exposure::is_advertised_for(name, config,
  model)` decides what the model is offered. The session works both out from the model each
  request goes to, so a failover changes the set.
- **Config** (config.json, written only when not empty): `tools.defaultSet`, `tools.sets`,
  `tools.modelSets`, `tools.custom` (with `functions` worked out when saved). `project.toolSet`
  is runtime-only.
- **Web API** (admins): `GET /api/admin/tools`; sets `POST|PUT|DELETE /api/admin/tools/sets[/name]`;
  `PUT /api/admin/tools/assign`; `PUT /api/admin/tools/projects/{pid}`; custom tools
  `POST /api/admin/tools/custom/describe|test`, `PUT|DELETE /api/admin/tools/custom/{id}`; MCP
  `PUT|DELETE /api/admin/tools/mcp/{name}`, `POST /api/admin/tools/mcp/{name}/test`. Changes are
  saved to config.json and running sessions take them before their next turn
  (`LiveSession::reload_tools`: sets, assignments and custom tools re-registered).
- **Tools tab** (`client/src/features/tools/`): set picker (New, Copy, Rename, Delete), models and
  projects using the set, the default set, unlisted tools, every tool with Off / Ask / Always
  allow and its settings (media tools: Send to, 🟩B's engine preference), MCP servers with a
  server-wide mode and Test, Add tool (MCP server, Python script with Monaco, schema preview,
  settings and Test; HTTP / OpenAPI with operation picking and Test).
- **Script runs** (`orca-cli/src/custom_tools.rs`): `python3 -I` (`ABHOTH_PYTHON` overrides), a
  fresh folder, a clean environment, settings on stdin, timeout (1-300 s), 256 KB output cap;
  `bwrap` with the network off when it is installed *and* can make namespaces (probed once; not
  inside the Docker image, where the editor says the script isn't sandboxed).
- **Not yet**: MCP over HTTP (a URL server needs a bridge such as `mcp-remote` for now), packages
  for scripts (`uv`), "Describe it and let the agent write it", YAML OpenAPI documents. MCP servers
  connect in the primary session (as before); project sessions don't start them yet.
