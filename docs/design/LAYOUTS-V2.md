# Layouts v2: cards with several roles, an agent team, and layouts built from a prompt (proposal)

Status: draft from the design interview of 2026-12-20. Decisions marked **(decided)** came from
the user; the rest are proposals.

## 1. Goals

1. A card can hold **several roles** at once, e.g. card B = LLM (ninfer, Qwen3 9B) **and**
   image (ComfyUI, Qwen-Image 2.1).
2. A new layout can **start from what is loaded now**.
3. A **team of agents** (lead, researcher, engineer, …), each with its own prompt, tools and
   model — local models, Claude and Codex alike.
4. A layout can be **built from a prompt** ("35B on A, 9B and image gen on B").

## 2. Today (what this builds on)

- `Layout.cards` maps each card to **one** `CardSpec {engine, profile, model, devices}`
  (`crates/orca-router/src/control/schema.rs:1690-1732`). The switch orchestrator assumes one
  switchable engine per card ("never two engines on one card", ROUTER-CONFIG.md:2505).
- Sharing a card exists only through **standing engines** (ComfyUI, TTS, STT), which never
  switch; their `memory_gib` is taken off the card's budget (schema.rs:743-757).
- Fit is a static check: model + profile VRAM ≤ card − reserve − standing
  (`control/validate.rs:1109-1134`).
- Layout definitions live in the router TOML; the router DB keeps the active one.
- The router's **Claude engine** (`crates/orca-router/src/claude/`, feature `claude-engine`)
  already serves `claude-opus/sonnet/haiku` as plain models through the subscription CLI, with
  the client's tools offered to Claude. There is no Codex equivalent.
- Agent types (`orchestration/types.rs`, custom `.md` agents) carry `model` but no engine.
  `RoleModelHook` (`model_choice.rs:97`) is an unused extension point.
- The chat footer's "Build a setup" only knows cards A and B and its save path answers 501.

## 3. Layouts with several roles per card

```toml
[layouts.daily]
A = [{ role = "llm",   engine = "ninfer",  model = "swift-qwen4-35b-a3b" }]
B = [{ role = "llm",   engine = "ninfer",  model = "qwen3-9b", vram_gib = 12 },
     { role = "image", engine = "comfyui", model = "qwen-image-2.1", vram_gib = 18 }]
C = [{ role = "image", engine = "jeveration", model = "jeveration", keep = true },
     { role = "stt",   engine = "whisper", model = "whisper-acft", keep = true }]
D = "same"

[layouts.daily.aliases]
big = "swift-qwen4-35b-a3b"
fast = "qwen3-9b"
image = "qwen-image-2.1"
```

- **Roles (decided):** llm, image, tts, stt, music, embedding, video — all kinds in v1.
- **Compatibility:** a single `CardSpec` (today's form) reads as a list of one; `"same"`,
  `"off"`, `"held"` keep their meaning for the whole card. `devices = ["A","B"]` (tensor
  parallel) stays a property of one role.
- **Standing engines become roles with `keep = true`**: they live in every layout until removed,
  and a switch never touches them. The separate standing system is folded in.
- **VRAM:** each role may declare `vram_gib`; the engine is started with a matching cap
  (ninfer/vxd memory fraction, PyTorch `JEV_MEM_FRACTION`-style, ComfyUI `--reserve-vram`).
  **Over budget only warns (decided)**: the plan shows the warning, the switch tries, and a
  role that fails to start rolls back like any failed switch today.
- **Ports:** one per role (`card` + `role` + `engine`), not one per card. The router's
  placement table gains a role dimension.
- **Naming:** the existing `cards.X.engines` allowlist is renamed `cards.X.allowed` in the v2
  schema to avoid confusing it with roles.

### 3.1 Switching role by role

- The plan diffs **roles**, not cards: a role identical in both layouts keeps running (no
  restart, no lost KV cache).
- Order per card: stop roles that go away → start new roles. Across cards the existing waves
  stay, so chat never goes dark.
- Guards (in-flight work, never leave LLM capacity empty, quiet hours) apply per role.

### 3.2 Start from what's loaded

"New layout" opens pre-filled from live state: the supervisor's snapshot already knows every
container, its card(s), model, and memory use. Each running engine becomes a role with its
measured VRAM as the suggested `vram_gib`.

### 3.3 Editor

A grid of **all** cards (no A/B hard-coding). Each card shows its roles as chips and a memory
bar (declared caps vs. card size, live use overlaid). Saving goes through the router's audited
config-edit path; the dead compose/save_profile path is removed.

## 4. The agent team

> **0.17.20: teams are each user's own** (docs/design/TEAMS.md). Several named teams per user,
> chosen and edited from the mode chip's Team section; the starter team below is the built-in,
> read-only template. Settings › Team and the `<config>/agents` team files below apply only to a
> session with no chosen team.

### 4.1 Definitions

```yaml
# <config>/agents/researcher.md (frontmatter) — editable in files and in Settings › Team (decided)
name: researcher
description: Reads code, docs and the web; never edits.
model: claude-sonnet      # any router model, or an alias: big, fast, image, …
tools: [read, grep, web_search, web_fetch]
effort: medium
```

- **Global team, models via aliases (decided).** Layouts map aliases (`big`, `fast`, `image`,
  `music`, …) to real models, so switching layout never breaks the team. An agent may also name
  a model directly (`claude-opus`).
- **Everything runs through the router (decided):** local models, `claude-*` from the Claude
  engine, and `codex-*` from a new Codex engine (4.2). Agents always use **Abhoth's tools**,
  approvals and loop guards, whatever model they run on (decided).
- Implementation: `AgentTypeDefinition` gains `effort` and alias resolution; `RoleModelHook`
  resolves aliases against the active layout.
- **Delegation (decided):** the lead reads each agent's description and delegates as it sees
  fit, as orchestrator mode does now.
- **Notes (decided):** each agent keeps notes per project (`.orca/agents/<name>/notes.md`), so
  e.g. the Art Lead's style guide travels with the game.
- **Visibility (decided):** unchanged — agents get their own tabs and progress bars as today.

### 4.2 Codex engine in the router (decided: build our own)

A sibling of the Claude engine: runs `codex` under the operator's subscription login and serves
routes like `codex-gpt = <model>` as plain models. Client tools are offered to Codex as dynamic
tools (as the Abhoth Codex bridge already does over `codex app-server`), so Codex never uses its
own shell or edit tools. `pranc1ngpegasus/codex-gateway` and `getlatentic/agent-harness` are
reference reading only; nothing third-party is run. Configured in the same "Claude & slots"
admin page (renamed "Subscriptions").

Built in 0.17.2 (phase 5): `crates/orca-router/src/codex/`, feature `codex-engine`, ROUTER.md 21 (shape,
config, the operator's login step).

### 4.3 Starter team

| Agent | Does | Default model |
|---|---|---|
| Lead | plans, delegates, reports; replaces orchestrator mode | lead (9.1) |
| Researcher | reads code, docs and the web; never edits | fast |
| Engineer | writes and tests code | big |
| Reviewer | checks another agent's work before it is reported done | claude-sonnet |
| Art Lead | plans a game's art, briefs the art specialists, keeps a style guide | big |
| — Pixel Artist | sprites, tilesets, palettes (image tools) | image |
| — 3D Artist | concept sheets, textures, Blender scripts | image |
| — UI/Icon Artist | interface art, icons, logos | image |
| Music Lead | drives the music tools (Stable Audio 3, Reaper) for themes, loops, stems | big |
| Sound Designer | SFX and ambience | music |
| Game Designer | mechanics, levels, balancing, design docs | big |
| Writer | narrative, dialogue, store and web copy | fast |
| Web/UI Designer | layouts, CSS, design systems, accessibility | big |
| QA / Playtester | runs builds, plays, files bugs with repro steps | fast |
| Ops | layouts, deploys, GPU/engine health; owns the layout tools (5) | big |

Art and music agents make original work: their prompts tell them not to copy existing
franchises' characters, art or music.

### 4.4 Agents know what models and engines they can use

Each agent declares the kinds it cares about; the Art Lead and artists `image, video`, the Music
Lead and Sound Designer `music, tts`, Engineer and Researcher `llm`, Ops everything:

```yaml
watches: [image, video]
```

- **Model cards.** Every model in the router gets a short, structured card: what it is good and
  bad at, prompt style, sizes and aspect ratios, speed (learned, like load times), edit or
  inpaint support, and licence notes. Models carry it in the router TOML (`[models.X.card]`); it
  is shown in the picker as well. **Drafted for every current model from its docs and our
  benchmarks, then edited by the user in the admin; measured fields update from real use
  (decided).**
- **In the prompt, always current.** At the start of every turn the agent gets a compact
  "Available to you" block for its kinds, built from the router's live placement:

  ```
  Image — loaded: jeveration (card C, 512², ~0.7 s, edits: yes, strong: quick concepts)
          on demand: qwen-image-2.1 (~40 s to load; best text rendering, 1328²)
          down: comfyui
  ```

  It is small (one line per model) and rebuilt per turn, so a layout switch mid-task is picked
  up on the next turn. Aliases are shown resolved ("image → jeveration").
- **A tool for detail.** `models_available(kind)` returns the full cards, what's loaded,
  loadable on demand, and estimated load time, so an agent can choose ("needs text in the image:
  ask for qwen-image-2.1") and pass `model` to `image_gen` / `music_gen`.
- **Asking for a different model.** An agent that needs an unloaded model either names it and
  lets on-demand loading handle it, or (Ops, or anyone with the layout tools) changes the layout.
  Art and music agents report the cost ("loading qwen-image takes ~40 s and stops the 9B on B")
  to the lead, which decides or asks the user **(decided)**. They never switch on their own.
- **Engines too.** The same block lists engine capabilities that change behaviour: for example
  ComfyUI workflows available (upscale, ControlNet, video), Reaper tools present, Blender
  connected.

## 5. Building a layout from a prompt

Agent tools (given to Ops, and to the lead on request):

- `layout_state` — cards, roles running now, live memory, available engines and models.
- `layout_draft` — write a draft layout; runs the router's check and plan and returns fit
  warnings and the switch estimate.
- `layout_apply` — save and switch.

**Full control (decided):** the agent may save and switch on its own when asked. The router's
guards still apply; it may **force** past them only when the user explicitly says so in that
request (decided). Every apply is audited under the acting user.

## 6. Relation to ENGINES-UI-REWORK.md

The two plans are complementary rather than competing:

| ENGINES-UI-REWORK | This plan |
|---|---|
| **Model + Setup**: what a model is and how it runs (engine, build, lanes, VRAM, file) | unchanged; roles reference a model, and its setup supplies the defaults incl. `vram_gib` |
| **Preset** (layouts cut to a few) | becomes the multi-role layout of §3 |
| **Always-on service** | becomes a role with `keep = true` |
| `client_profiles` Claude/Codex → plain CLI-backed models | same; §4.2 adds Codex |
| Learned load times, switch preview (0.16.93–94) | kept; estimates per role |

Proposal: keep Model/Setup from the old plan, replace its Preset/Always-on parts with §3, and
add §4–5.

## 7. Phasing

1. **Schema**: roles as lists, `keep`, `vram_gib`, per-role ports, `allowed` rename;
   migrate standing engines. Validation and plan only — no behaviour change yet.
2. **Role-by-role switching** in the orchestrator, with caps passed to engines. (Riskiest.)
3. **Editor** for all cards + "start from what's loaded".
4. **Team**: aliases, agent definitions with models, Settings › Team, starter agents, model
   cards, the per-turn "Available to you" block and `models_available` (§4.4). Can run in
   parallel with 1–3; the block works with today's one-role layouts and gains roles later.
5. **Codex engine** in the router. Parallel with 1–3. Done (ROUTER.md 21).
6. **Layout tools** for agents (§5).

## 8. Decided in the interview, and still open

- Layouts never override an agent's model; a per-layout difference is an alias **(decided)**.
- Cards on machines that join through the bridge get roles the same way and appear in the
  editor grid **(decided)**.
- Open: what VRAM cap mechanism each engine actually supports (survey per engine, before
  phase 2).

## 9. Phase 4 as built (0.17.3)

- **Team mode.** A fifth agent mode, `team` (`agent.leadMode`), next to auto, hands-on,
  orchestrator and peer, which are unchanged. In Team mode the starter team and team files are
  offered as agent types, and the main agent's system prompt gets the Lead's prompt with a roster
  of the members (description, model with its alias resolved, watched kinds). The Lead delegates
  with spawn_agent / spawn_agents by agent name. Outside Team mode nothing changes.
- **Definitions.** `.md` frontmatter gains `effort`, `watches`, `team: true` and `tools: all`.
  The starter team is built in (`crates/orca-core/src/orchestration/prompts/team/`); a file of the
  same name in `<config>/agents/` replaces a member. `agent.team.<name>` in config.json may
  override `model`, `effort` and `watches`. Tool names of the other tool profile map to their
  twins (`read_file` = `read`).
- **Aliases.** The layout's model aliases are `[layouts.X.model_aliases]` (`big = "..."`), because
  `aliases` already names the layout itself. The router returns the aliases in force in
  `/v1/abhoth/models` (`layoutAliases`); an agent's model, a spawn's `model` and the media tools'
  `model` are resolved against them, else used as given. Defaults and the Lead's alias: 9.1.
- **Artists' model.** An agent needs a chat model to run, so the artists and the sound designer
  run on `fast`; their prompts name `image` / `music` as the model to pass to the media tools.
- **Notes.** `.orca/agents/<name>/notes.md` is put in the member's first message; its prompt says
  to append to it. Read-only members (researcher, reviewer) put notes in their reply instead.
- **Availability.** `GET /v1/abhoth/available[?kind=]` (router) gives every model's state
  (loaded, on demand, down), cards, speed measured since the router started (chat and media),
  load estimates, aliases and media engine status. Members with `watches` get the compact
  "Available to you" block in their first message and every follow-up; `models_available(kind)`
  returns the full detail (router mode only).
- **Cards.** `[models.X.card]` (summary, strengths, weaknesses, prompt_tips, sizes, edits,
  licence). Drafts for the current models: `docs/design/model-cards-draft.toml`, to review.
- **Background agents (0.17.12).** The Lead starts members with `start_agent` and goes on
  talking to the user; members ask (`ask_lead`), tell (`tell_lead`) and report through the Lead's
  inbox, the idle Lead is woken to answer, and questions bubble up through sub-leads. See
  BACKGROUND-AGENTS.md.
- **Settings › Team** lists the team, edits members (saved as `<config>/agents/<name>.md`), makes
  new ones, and resets an edited starter member.

### 9.1 The Lead's model per layout, and alias defaults (0.17.5)

> **Deprecated in 0.17.20 for `lead`** (docs/design/TEAMS.md): the Lead's model is the team's
> (its leading member's model). A layout's or the defaults' `lead` alias is only the fallback for a
> team that sets none (team → layout `lead` → default `lead` → `big` → `auto`). The router admin
> no longer offers `lead` ("Team models" became "Model aliases": big, fast, image, music) and
> shows a `lead` still set as deprecated. `big`, `fast`, `image` and `music` are unchanged.

- **Decided:** layouts never override an agent directly; every difference between layouts goes
  through an alias.
- **`lead` alias.** The starter Lead's model is `lead` (it was `big`), so the Lead's model can
  differ from the members' `big`. The other members are unchanged.
- **Defaults.** `[model_aliases]` in router.toml holds the router-wide default of each alias
  (`lead = "claude-opus"`); a layout's `model_aliases` overrides it alias by alias. Resolution:
  the active layout's value, then the default, then (for `lead` only) `big`, then auto (0.17.7).
  A layout that doesn't mention `lead` still resolves it, and with no active layout the defaults
  apply.
- **auto (0.17.7, decided).** An alias set nowhere means "whatever is loaded now", and `auto`
  may be assigned explicitly in the defaults or a layout (a layout's `big = "auto"` beats a
  default `big = "glimmer"`). Chat aliases: the chat model serving now, the active layout's main
  one first (most cards, then listed first), never `claude-*` / `codex-*`. Media aliases: a
  loaded model of the kind; the router's unnamed-media placement when sent without a model.
  Nothing loaded: said so (`fast -> nothing loaded now (auto)`); chat falls back to the default
  model. An agent's `model: auto` means the loaded chat model too. Resolved in the router, once,
  so every client agrees; sources show `auto`. `auto` is reserved: no model or route may be
  named so. ROUTER-CONFIG.md 4.16.
- **Validation.** An alias (default or a layout's) naming a model the router doesn't know is a
  config error, as a layout card's model is. Known: `[models]` ids and their aliases, routes, the
  Cloud upstreams' models, and what router.json serves (deployments, the Claude and Codex
  engines' routes when on).
- **Source shown.** `/v1/abhoth/models` and `/v1/abhoth/available` add `aliasSources`
  (`layout` | `default` | `fallback` | `auto`) and `autoChat`; the "Available to you" block and `models_available` list
  `lead -> claude-opus (default)`, `big -> swift (layout daily)`; Settings › Team shows
  `lead → <model> (from layout <name> | default)` under the Lead (and under each member whose
  model is an alias), with "Change in the router", which opens the router admin at
  `#setup/layouts/<name>` or `#setup/aliases`.
- **Editor.** Router admin › Setup › Layouts: **Team models: defaults** above the layout list,
  and a **Team models** section in each layout's dialog, one dropdown per alias (lead, big, fast,
  image, music, and any other the config uses), filtered by kind (chat for lead/big/fast, image,
  music): in a layout "use default (X)", "auto (whatever is loaded)", the models; in the
  defaults "auto (whatever is loaded)" (also unset), the models. Both go through the forms' audited config edit and
  review. ROUTER-CONFIG.md 4.16.
- **Fallback (0.17.6, decided).** `lead` set neither by the layout nor the defaults resolves as
  `big`, shown as `lead -> swift (fallback: big)`; the client does the same with an older router.
- **Team mode runs the Lead's model (0.17.6, decided).** When a session enters Team mode (the
  mode picker, a profile or `--mode team`), it moves to the Lead's model: its definition's model
  (`agent.team.lead.model`, an edited `lead.md`, else `lead`) resolved by the router, with the
  notice "Team mode: Lead runs on claude-opus (default)". A model picked by hand afterwards wins
  for that session until it leaves Team mode; entering Team mode again applies the Lead's model
  again. A restored tab already in Team mode with a pick keeps it. The web client switches at the
  first turn after the mode changes (as a pick in the model picker); the CLI starts on it (it
  sets the mode only at startup; `/model` picks another). Router mode only.

### 9.2 Lanes per model (0.17.11)

Before 0.17.11 only agents on the session's model leased (and only with client-side `slots`, so
never in router mode); a Team member on its own model went straight to the router, with no
queue, no balancing across cards, no cache stickiness and no check that its model was loaded.
In router mode every agent now leases for the model it actually runs on: its type's, the
spawn's, the Lead's or the default, aliases and `auto` resolved by the router.

- **Models on cards lease a lane.** The router's slot registry (`/slots/list`) has one slot per
  lane of every card; `/v1/abhoth/available` says which cards serve which model. A model's lanes
  are the slots of its cards (Glimmer on A and B with one lane each: `A1`, `B1`). The agent leases
  one through the usual allocator (`slots::model_lanes`, one allocator per model, rebuilt when a
  layout switch changes the model's cards), so the rules are the ones same-model agents always
  had: least-loaded card first (every lease counts, other users' too), the heavy task of a batch
  counts twice, a follow-up asks for its last lane again, a nested spawn of the same model borrows
  its spawner's lane, and an agent with no free lane shows "waiting for slot" until one frees.
  Its requests carry the lease key (`x-abhoth-slot-key`), and the router's lease-aware placement
  sends them to the leased card (sticky KV cache). A lane on a card that serves another model is
  never kept.
- **Models without lanes** (`claude-*`, `codex-*`, Cloud providers) queue for a session of their
  engine: the router's `maxSessions` (new in `/v1/abhoth/available`: the Claude or Codex engine's
  `maxSessions`, a Cloud upstream's `lanes`), shared by every model of that engine; without it, 4 per
  model. The agent shows "waiting for slot" while it queues.
- **Not loaded: decided at spawn.** A model that is `down`, or `on_demand` only by switching a
  card away from a loaded model (`replaces`), fails the agent before its first request, with a
  message naming the model, the cost (card, what it stops, the load estimate) and what is loaded
  now. Agents never switch a card on their own (4.4): they report it to the Lead. A model the
  router loads on a free card (nothing replaced) runs when the session sends a router key (else
  it is refused: the switch needs the permission), and the agent is told it loads and how long
  that takes. Every request of an agent on a loaded model carries `x-abhoth-no-switch`, so a later
  layout change can't make it switch either.
- **Shown.** The agent's transcript says what it leased ("leased muse-glimmer-1.5-30b · card B
  (lane B1)", "running on claude-haiku (claude-cli engine: up to 32 at once)"); the bar and the
  tab show "muse-glimmer-1.5-30b · card B".
- Client-side `slots` (CLI with local copies) are unchanged: agents on the session's model lease
  copies as before, and agents on other models take no slot.
