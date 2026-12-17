# Engines, models and cards: a simpler picture (proposal)

Status: **proposal for discussion**, nothing built. Written 2026-12-17 against `origin/main`
032db323 (0.16.88). The live system was read without changes: image `local/abhoth:92`, config
`/mnt/Storage/ai/router/cutover/router.onedocker.toml` (still the `--control` file in
`/opt/stacks/openorca-web/compose.yaml`) plus `/mnt/Storage/ai/router/router.onedocker.json`
(the `--config` file).

The complaint: managing engines and models has grown into something confusing. In chat it is
not obvious which engine runs on which card, which models run where, or what you can switch to.
The router admin needs a rework so that it makes sense.

---

## 1. Today, in plain words

### 1.1 The concepts and how they hang together

A request for `qwen4-35b-a3b` travels through **seven** named layers before it reaches a GPU:

```
route "qwen4-35b-a3b"            the public name (what /v1/models lists)
  └ target {model = "qwen4-35b-a3b"}, then {model = "qwen4-35b-a3b-iq4"}
      └ model "qwen4-35b-a3b"    catalog entry (title, kind, primary engine, aliases…)
          └ artifact [ninfer-merged]   the file for one engine, served id, VRAM, effort params
              └ engine profile "ninfer-qwen4-1card-shm"  lanes, ctx, VRAM, build, options
                  └ engine "ninfer-merged"   driver, image, ports per card, health, builds
                      └ layout "qwen4-ninfer-x2"   per card: {engine, profile, model}
                          └ card A / card B     (on server "deepthought")
```

| Concept | Schema (`crates/orca-router/src/control/schema.rs`) | Live count | Used | Dead or duplicate |
|---|---|---|---|---|
| Server | `Server` :289 | 2 | 1 | `dt-nvd` (VM 900) is **stopped**: the V100s moved to the host. Cards A and B still name it as `satellite` |
| Card | `Card` :545 | 5 (A, B, C, D, DT-CPU) | 5 | — |
| Engine | `Engine` :779 | 14 | 4 LLM engines in layouts or picks, 8 media engines in `cards.*.engines` | `ninfer` (only reached by a route nothing can serve), `comfyui-c` and `jarvis-tts` (keeper twins of `comfyui` and `chatterbox`, not allowed on any card) |
| Engine build | `Engine.builds` :857 | 16 | — | `ninfer-merged` alone has 10 builds |
| Engine profile | `EngineProfile` :1223 | 24 | 15 | 9 unused: `ninfer-2lane`, `ninfer-lanes4-bench`, `llamacpp-3slot`, `llamacpp-inkling-2x128k`, `ninfer-merged-tp-4lane`, `-tp-6lane`, `-tp-rb6`, `ninfer-looped-t2`, `-t3` |
| Model | `Model` :1336 | 28 (8 LLM, 20 media) | 7 LLM | `stage-test` ("RAM stage test (no route)"); `dense-pi-abl` (its only artifact is for engine `ninfer`, which no layout runs) |
| Artifact | `Artifact` :1625 | 26 | — | `qwen4-35b-a3b-iq4` serves **the same served id** `qwen4-35b-a3b` as the Q8 model |
| Layout | `Layout` :1690 | 22 (1 hidden) | 1 live; 22 switchable | `combo-33f183b6` (an auto-made on-demand combo that stayed); `qwen4-tp` and `qwen4-tp-ram` have **identical cards**; 3 "test step" layouts |
| Client profile | `ClientProfile` :1761 | 2 (`claude`, `codex`) | — | not GPU layouts at all |
| Route | `Route` :1806 | 9 | 6 listed in `/v1/models` | `inkling-2-mini` vs `inkling2-mini` and `flash-next` vs `qwen3.8-flash-next` are **duplicate pairs**; `dense-pi-abl` can never be served (`cold = "reject"`, no layout runs its engine) |
| Upstream | `UpstreamDef` :1906 | 1 | 0 | `litellm-legacy`, `enabled = false` |
| RAM stage | `Server.ram_stage` :346, `Artifact.stage` :1659 | 1 server, 2 artifacts | — | the ramdisk still holds the llama.cpp Qwen4 file (staged 5 Dec) though nothing runs llama.cpp |
| Guards | `Guard` :2020 | 5 | — | — |

**What runs now** (`GET :8010/status`, router.db `active_layout`): layout `qwen4-ninfer-x2`. Both
V100-32GB cards run `ninfer-merged` / `ninfer-qwen4-1card-shm` / `qwen4-35b-a3b`, one lane each.
`initial_layout` (config line 161) says `qwen4-ninfer-a-inkling-b`, so a reboot would *change*
what runs. C (V100-16GB) runs ComfyUI, D (M4000) the TTS engines and DT-CPU Whisper/SA3; these
are "standing" engines that are not part of any layout.

The switch history (`router.db` `jobs`, 26 Nov to 13 Dec): 233 switches done, mean **52 s**
(5 s to 293 s). By target: `qwen4-ninfer-x2` 37 s on average (111 runs), `merged-dense-tp`
141 s, `inkling-a-qwen4-b` 99 s. There were also 70 refusals (most were "card A is held by
tp-tp", guards such as the video pipeline, and "cards-free would leave no card serving") and 38
rollbacks (most were RAM-restore timeouts). The router already measures all of this, but
**the learned `estimates` table is empty**: the estimate a switch shows is the static
`start_estimate_seconds`.

### 1.2 Where the confusion comes from

**A. The same word means different things.**
- "**Profile**" has four meanings: engine profile (`engines.X.profiles`), client profile
  (`[client_profiles]`), the legacy `profiles.json` where "profiles" *were the layouts*
  (ROUTER-CONFIG.md 4.3: "layouts … profiles.json `profiles`"), and the `:8098` "profiles API"
  compat listener, which still serves `engineProfiles` today.
- "**Model**" has four meanings: the catalog `[models]`, the public route name (the
  `model` field clients send), the engine's *served id*, and the router.json "Model list" tab.
  For example, the catalog key `inkling2-mini` is served as `inkling-2-mini`, and both
  spellings exist as routes.
- "**Engine**" means both the program (`ninfer-merged`) and the *kind* reported in status: `GET
  /status` says `"engine":"ninfer"` for cards that run `ninfer-merged`.
- "**On demand**" has four meanings: a card flag (`cards.A.on_demand`), a route cold policy
  (`cold = "on_demand"`), a route block (`routes.X.on_demand.pick`), and the global
  `[on_demand]` section. router.json has a fifth: `onDemand.enabled = false`.

**B. Layouts are combinatorial.** Each two-card combination needs its own layout:
`qwen4-ninfer-a-inkling-b`, `qwen4shm-a-inkling-b`, `qwen4-iq4-a-inkling-b`,
`inkling-a-qwen4-b`, `inkling-a-caveling-b`… 22 layouts for 7 LLMs. On demand already composes
layouts on the fly (`layout_from = "pick"`, the leftover `combo-33f183b6`), so most hand-made
layouts are frozen snapshots of "model X on card A, model Y on card B".

**C. The engine profile is where the real choice lives, and it is model-specific in all but
name.** `ninfer-merged-inkling-4x128k` and `ninfer-merged-caveling-4x128k` are the same
settings (4 lanes, 131072 ctx, 7 GiB, build `merged-025`), named after a model. 15 profiles on
one engine, 9 of them unused anywhere.

**D. Effort and thinking rules sit in four places.** They are on the engine
(`engines.ninfer-merged.params`), on the artifact (`models.qwen4-35b-a3b.artifacts.*.params`),
on the layout (`layouts.*.client."agent.reasoning.lead"`) and in router.json Model list
(`effort_levels`, `thinking_off_effort`). The route can carry `params` too
(`Route.params` :1831).

**E. Two config files, one of them stale.** `router.onedocker.json` still says
`"layout": "merged-inkling-x2"`, and its upstreams A and B serve `inkling-2-mini` with 4 lanes.
It also has `onDemand.enabled: false`. The TOML wins (status shows qwen4, on demand enabled),
but the admin "Model list" tab edits this JSON and shows that stale picture. Only its
`claude` block (claude-opus, -sonnet, -haiku) is really live.

**F. Status endpoints disagree.**
- `GET /v1/abhoth/view` (the filtered status view for everyone; the app's supervisor mode reads it, `client/src/features/router/routerModel.ts:258`) says **every model is `cold`**,
  `qwen4-35b-a3b` included, while it serves on both cards. This is a bug:
  `control_api/live.rs:603` builds every `RouteView` with `serving_now: vec![]`, and
  `user_view.rs:103` decides live/cold from that field alone. `discovery.rs:451`
  (`/v1/abhoth/models`, which the chat model picker reads) also looks at the proxy's
  `serving`, so it gets it right. Two endpoints, two answers.
- `GET /status` lists `claude` as a *card*.
- Anonymous LAN users get `canSwitchOnDemand: false` on every route in the view, while
  `/v1/abhoth/models` offers the same models as loadable. They get the serving card letters
  (`serving: ["A","B"]`) but no card table (`"cards": null`): no GPU, engine or what else is
  on each card.

**G. Dead and leftover entries** (table above): a stopped VM server, 9 unused profiles,
`stage-test`, an unservable route, two duplicate route pairs, a hidden combo layout, twin
"keeper" engines, a disabled LiteLLM upstream and a RAM-stage copy nobody uses. There are also
38 config backups in `backups/` and 20-odd `router.*.toml` versions beside the live file in
`cutover/`.

**H. The admin UI shows each concept in several places.** There are 11 top-level tabs with 3–6
sub-tabs each (`client/src/features/router/admin/RouterAdminApp.tsx:29-41`). Full list in
1.4.

### 1.3 What a chat user sees today

All paths are in `client/src/`. Nine surfaces touch models, engines or cards:

| # | Surface | Where | Shows | Can do | Source |
|---|---|---|---|---|---|
| 1 | **Model chip + picker** | `features/chat/StatusStrip.tsx:251`, groups in `features/chat/modelPicker.ts` | "asked → served", the context meter. The picker groups models into Auto · Loaded now · Loads when you send · Claude · Not available now | choose the model for this conversation (from the next message); `/model` opens it | `GET /v1/abhoth/models` (`crates/orca-router/src/discovery.rs`) |
| 2 | **Profile picker** | `features/profiles/Profiles.tsx:457` (chat footer) | profile (= layout + client tuning), "(switch server)" when it doesn't fit, a tooltip "A: model on engineProfile · B: same as A" | choose a profile; **build…** composes a layout per card (engine → engine profile → model); "about" shows the layout table | `/api/profiles*` → orca-core profiles service → router **compat `:8098` profiles shim** |
| 3 | **Server switch dialog** | `Profiles.tsx:38,114` | plan, refusals, estimate in minutes, step log | switch the whole layout (admin) | `/api/profiles/plan|switch|jobs` |
| 4 | **Server/layout control** in the app header | `Profiles.tsx:221`, `App.tsx:482` | health dot, live layout name, "A strata×3, B strata×2" | switch (admin only) | same |
| 5 | **Mode chip** | `StatusStrip.tsx:160` | Lead mode ("auto → delegate") | change the mode; it also sits in the profile picker | `/api/projects/{pid}/mode` |
| 6 | **Engine picker** | `features/chat/EnginePicker.tsx` | Native / Claude / Codex | switch the agent engine (with login) | SignalR `SetEngine` |
| 7 | **Media engines chip** | `features/chat/MediaEngines.tsx:62` | per media kind: "Router chosen" or an engine on a server/card | a soft preference | `/api/engine-choices` → router `/v1/abhoth/engines` |
| 8 | **Served-by badge** on media tool cards | `MediaEngines.tsx:159` | "server/GPU0", amber on a miss | — | parsed from tool-result text |
| 9 | **Agent bars** | `features/agents/AgentBars.tsx`, `modelLabel.ts:49` | `slot · model`, tooltip "served by Y (card B)" | — | live snapshot + layout |

Problems, seen from the chat:

- **Two pickers for one decision.** The model picker (1) loads a model on demand, one card at a
  time. The profile picker (2) switches whole layouts through the legacy profiles API. Neither
  mentions the other, and they use different names for the same thing: the profile picker shows
  layout keys (`qwen4-ninfer-x2`, `built: …`), the model picker shows route names.
- **"Engine" means three things in one footer:** Native/Claude/Codex (6), ninfer/llama.cpp in
  the profile builder (2), and media engines (7). All three use the same CPU icon.
- **Cards are almost invisible.**
  - The model picker says "Loaded now on cards A and B" only when the router fills `serving`.
    For an anonymous LAN user the `cards` table is empty (live: `"cards": null`).
  - Card names differ by surface: "A/B" in profiles, `GPU0` in the served-by badge.
  - The builder's card description is hard-coded text: "Card A is the fast V100-SXM3, B the
    V100-PCIe" (`Profiles.tsx:419`).
- **The switch cost is a fixed sentence.** The picker always says "loads it onto a card (about
  a minute), replacing the model on that card" (`modelPicker.ts`). The router knows which card
  (the one idle longest, ties to B: `crates/orca-router/src/ondemand.rs:310`), what it unloads,
  and from `jobs` history how long that target takes (37 s to 141 s), but the chat never asks.
- **The picker can promise what the router refuses.**
  - `inkling2-mini` and `dense-pi-abl-v3fork` have on-demand access `admins`. A user sees them
    under "Loads when you send" and gets a refusal after sending.
  - For anonymous LAN users `/v1/abhoth/view` says `canSwitchOnDemand: false` for every model,
    yet the picker groups them as loadable.
  - `dense-pi-abl` shows under "Not available now" forever.
- **Cold local models are labelled `kind: "relay"`** (`discovery.rs:290`; live: flash-next,
  inkling2-mini, caveling2-mini…), as if another router served them.
- **The load itself is hidden.** An on-demand switch streams "Switching card B to X…" and "X
  is live on card B after N s" as `reasoning_content` (`ondemand.rs:1069,1192,1400`). The chat
  folds that into the collapsed *Thinking* block, so a 50-second load looks like a slow think.
  A refusal (`ondemand_unavailable`, `retry_after`) shows as a bare error.
- **Effort is silent.** `effortLevels` reaches the client (live:
  qwen4 `["none","low","medium","high"]`), but nothing shows it, and the router clamps the
  effort sent (`crates/orca-router/src/effort.rs`) without saying so.

### 1.4 The router admin today

11 tabs (`RouterAdminApp.tsx:29-41`), about 20 sub-tabs and about 25 dialogs:

| Tab | What it holds | File |
|---|---|---|
| Overview (headed "Inference") | jobs, guards, a tile per card, RAM stage, layout list, plan + switch | `features/router/RouterPanes.tsx:46` |
| Inventory | Servers & cards · Migo machines · Cloud · Engines (caps) · Models · Downloads | `forms/InventoryForms.tsx:33` |
| Engine store | Packages · Installed (+ standing engines) · Stores · wizard | `forms/EngineStore.tsx:39` |
| Migo | bridge tokens | `forms/BridgesForms.tsx:15` |
| Servers & layouts | Servers & cards · Migo machines · Engines (launch + profiles) · Layouts | `forms/SetupForms.tsx:48` |
| Model list | **router.json**: Models · Upstreams · Claude & slots · Text | `forms/GatewayForms.tsx:44` |
| Routes | cold policy, fallbacks, access (cannot add or remove a route) | `RouterPanes.tsx:200` |
| Avatars | one long page of 12 sections | `forms/AvatarsForms.tsx:91` |
| Advanced | router.toml text editor | `ConfigEditor.tsx:17` |
| Jobs & audit | Jobs · Audit · Leases | `RouterPanes.tsx:373` |
| Admin keys | — | `forms/AdminKeys.tsx:14` |

Duplicates:
- **Servers & cards** are edited in two tabs with different fields. Engine ticks are only in
  Inventory; `managed` and `on_demand` only in Servers & layouts.
- **Engines** appear in five places, and title, description and source can be edited in two
  dialogs.
- **Migo machines** appear in three places.
- **Layouts** appear in three places.
- **"Models"** names three unrelated things: Inventory › Models (`[models]`), Model list
  (router.json) and Routes (`[routes]`).
- **RAM stage** is split three ways (read-only in the model dialog, Evict on Overview, editable
  only in Advanced).
- **Settings with no form at all:** `initial_layout`, `[on_demand]`, `ram_stage`, adding a
  route, effort rules (outside router.json).
- **Text that points to the wrong place:** "switching is on the Inference page"
  (`SetupForms.tsx:436`), "Engines can be added in Inventory" (`EngineStore.tsx:61`, they are
  added in Servers & layouts), and "edited in the Config page" (`live.rs:849`).

Editing has **five save paths**. The audited one is A: form → `POST config/edit` → review dialog
with a diff and a reason → `PUT config` with If-Match → backup + audit + reload, in
`control_api/form.rs:62` and `live.rs:624,684`. The others are:
- B: the Advanced text editor, which has its own save dialog;
- C: router.json Model list, a parallel flow with its own backups;
- D: Routes, which save at once and never show a diff;
- E: several actions that write with no review (engine-store install, a finished download,
  cloud keys written *before* the review, Avatars, bridge settings).

---

## 2. A simpler mental model

### 2.1 What a person needs to know

Three nouns, one verb:

> **Cards** run **engines**, each engine **serves a model**.
> You **switch** a card to another model. The router works out the engine and settings.

```
Card A  V100-SXM3 32 GB   ▸ ninfer · Qwen4 35B-A3B (Q8) · 1 lane · 256k
Card B  V100-PCIe 32 GB   ▸ ninfer · Qwen4 35B-A3B (Q8) · 1 lane · 256k
Card C  V100-SXM2 16 GB   ▸ ComfyUI · images, video            (always on)
Card D  Quadro M4000 8 GB ▸ Kokoro, Chatterbox · speech         (always on)
CPU     EPYC 96 cores     ▸ Whisper, Stable Audio 3              (always on)
```

Everything else is either internal, or advanced tuning reached from that picture.

### 2.2 The proposed concepts

| New concept | What it is | Replaces |
|---|---|---|
| **Card** | a GPU (or the CPU) on a server | `cards` (unchanged) |
| **Engine** | a program that can serve models. Builds become a field of a *setup* | `engines` minus `profiles` |
| **Model** | one thing a person can ask for, by one name. It has one or more **setups** | `models` + `routes` (merged) |
| **Setup** (internal noun, shown as "how it runs") | engine + build + lanes/ctx/VRAM + file + effort rules for one model, and which cards it fits | `artifacts` + model-specific `engine profiles` + artifact/engine `params` |
| **Preset** (optional) | a saved named combination for several cards ("Qwen4 on both"), used for boot and one-click switches | `layouts`, cut to the few that matter |
| **Always-on service** | engines that are not switched (ComfyUI, TTS, STT, SA3) | standing engines + `cards.*.engines` |

**Merged:**
- `routes` → `models`. A model *is* its public name. Aliases, access, the cold policy,
  `allow_user_switch` and fallbacks move onto it. A route's alternatives (Q8 then iq4) become
  the model's setups, tried in order.
- `artifacts` + model-specific engine profiles → **setups** on the model. A model then says
  "on ninfer-merged, build all-025, 1 lane, 256k, 26 GiB, file X" in one place.
- The four places for effort and thinking rules → **one `effort` block** on the setup. The
  engine keeps a default, and the router already resolves by the model that runs (0.16.79).

**Becomes internal (still there, not shown by default):**
- Engine profiles that are generic (`strata-1slot/2slot/3slot`) become **engine presets** that
  setups refer to. Only Advanced shows them.
- Layouts made by on-demand picks are never written to config. The plan stays in `router.db`.
- `served_id` is shown only in Advanced. The model's name is what clients see, and the router
  rewrites it (it already does).
- Placement, slots, leases and affinity stay as they are, under Advanced.

**Removed (after migration):**
- `client_profiles`: the Claude and Codex bridges are not GPU things. They become plain
  models backed by a CLI upstream, like `claude-opus` already is.
- router.json's model list and upstreams for local cards. router.json keeps only what
  router.toml cannot express yet (the `claude` block). The aim is to fold that into the TOML
  too.
- Compat listeners `:8092/:8098/:8099` once nothing calls them (check the request log first).
- Dead entries listed in 1.1 (cleanup, phase 1).

**Kept exactly (capabilities):**
- Switching a whole set of cards at once, tensor parallel over A+B (`devices = ["A","B"]`,
  `"held"`), on-demand switching with queueing, min-stay and idle grace, RAM staging (`stage`
  on a setup), guards and leases, effort and thinking rules, and the plan → switch → rollback
  job.

### 2.3 Example: Qwen4 before and after

Today `qwen4-35b-a3b` takes a route (with 2 targets and an on_demand pick), 3 models
(`qwen4-35b-a3b`, `-iq4`, `stage-test`), 5 artifacts, 3 engine profiles across 2 engines, and
8 layouts.

After:

```toml
[models.qwen4-35b-a3b]
title   = "Qwen4 35B-A3B"
kind    = "llm"
access  = "users"
switch  = "users"          # who may load it on demand ("admins" | "users" | "no")
aliases = []

  [[models.qwen4-35b-a3b.setups]]       # tried in this order
  name   = "ninfer · 1 card"
  engine = "ninfer-merged"
  build  = "all-025"
  file   = "/mnt/Archive/models/qwen4-35b-a3b-ninfer-v100/qwen4_35b_a3b_q8_0_vision.ninfer"
  cards  = 1                # or 2 = tensor parallel over two cards
  lanes  = 1
  ctx    = 262144
  vram_gib = 26
  effort = { levels = ["none","low","medium","high"], thinking_off = "drop" }

  [[models.qwen4-35b-a3b.setups]]
  name   = "ninfer · 1 card · 4-bit experts"
  engine = "ninfer-merged"
  build  = "qwen4"
  file   = "…iq4…"
  lanes  = 1
  ctx    = 262144

  [[models.qwen4-35b-a3b.setups]]
  name   = "llama.cpp · A+B · RAM-staged"
  engine = "llamacpp"
  build  = "b12981"
  cards  = 2
  lanes  = 3
  ctx    = 131072
  stage  = { from = "/mnt/Storage/ai/llamacpp-models/qwen4-35b-a3b", ram = ["…-00002-of-00002.gguf"] }
  effort = { levels = ["none","low","high","xhigh"], thinking_off = "enable_thinking" }
```

A two-card state such as "Qwen4 on A, Inkling on B" is no longer a layout someone has to
write. It is what you get after switching card B to Inkling. A **preset** keeps it only if
someone saves it on purpose ("Save these cards as a preset").

---

## 3. Chat side

### 3.1 Principles

1. **One place says what runs where: the card strip.** It is always one click away and looks
   the same in chat, Settings and the admin.
2. **One picker: models.** Choosing a model that is not loaded *is* a switch, and the picker
   says exactly what that switch does before you send. Layout/profile switching leaves the
   footer. Admins get presets inside the same picker ("Switch all cards…").
3. **Costs come from the router, not from fixed text.** A new user-scoped preview,
   `GET /v1/abhoth/plan?model=X`, returns the card, what unloads, who is mid-reply there, an
   estimate learned from past switches, and whether *this user* may do it. It reuses the
   existing `Plan` (`control_api/model.rs:198`, with cards before/after, drains and
   `estimate_seconds`) and is filtered like `UserView`.
4. **"Engine" in chat means the inference engine only.** Native/Claude/Codex is renamed
   **"Runs on"** (agent runtime). Media engines are grouped under the media kind.
5. A load is **a status, not a thought**. The router keeps streaming its notes, and the chat
   draws them as a progress row above the reply.

### 3.2 Idle: the card strip

A slim row in the status strip. Each card is a chip: letter, what runs, a load dot. Clicking
the chip opens the card panel.

```
┌─ status strip ───────────────────────────────────────────────────────────────────────────┐
│ ● A  Qwen4 35B · ninfer   ● B  Qwen4 35B · ninfer   ○ C  images   ○ D  speech   │ Qwen4 35B-A3B ▾ │ 41k/256k │
└──────────────────────────────────────────────────────────────────────────────────────────┘
  ● green = serving, idle    ◐ = busy (n replies)    ◌ = switching    ✕ = offline     ○ = always-on service
```

On phones it collapses to `A·B Qwen4 ▾`.

The **card panel** (popover):

```
┌ Cards on DeepThought ─────────────────────────────────────────────┐
│ A  V100-SXM3 32 GB   Qwen4 35B-A3B (Q8)   ninfer   1 lane  256k    │
│    idle 8 h · 405 replies today                                    │
│ B  V100-PCIe 32 GB   Qwen4 35B-A3B (Q8)   ninfer   1 lane  256k    │
│    idle 5 h                                                        │
│ C  V100-SXM2 16 GB   ComfyUI: images, video          always on     │
│ D  Quadro M4000 8 GB Kokoro, Chatterbox: speech      always on     │
│ CPU EPYC 96 cores    Whisper, Stable Audio 3         always on     │
│                                                                    │
│ Claude Opus / Sonnet / Haiku: cloud, no card                       │
└────────────────────────────────────────────────────────────────────┘
```

### 3.3 The model picker (one list, grouped by cost)

```
┌ Model for this conversation ──────────────────────────────────────────────┐
│  auto            whatever is loaded (now Qwen4 35B-A3B)                    │
│ RUNNING                                                                    │
│ ✓ Qwen4 35B-A3B          A + B · ninfer · 256k · effort none…high          │
│ SWITCH A CARD (your message waits)                                         │
│   Inkling 2 Mini         takes card B from Qwen4 · ~50 s · 128k            │
│   Caveling 2 Mini        takes card B from Qwen4 · ~50 s · 128k            │
│   Swift Qwen4 35B-A3B    takes card B from Qwen4 · ~1 min 40 s             │
│   Qwen3.8 Flash Next     takes card A from Qwen4 · ~1 min · strata         │
│ CLOUD                                                                      │
│   Claude Opus · Sonnet · Haiku     no card                                 │
│ NOT NOW                                                                    │
│   Dense 27B (abliterated)   admins only can load it                ⓘ       │
│ ───────────────────────────────────────────────────────────────────────── │
│ Applies from your next message. Admins: Switch all cards… ›                │
└────────────────────────────────────────────────────────────────────────────┘
```

Hovering or focusing a "switch" row shows the preview (from `/v1/abhoth/plan`):

```
  Inkling 2 Mini → card B (idle longest)
  · unloads Qwen4 35B-A3B from B. A keeps serving Qwen4.
  · nobody is mid-reply on B.
  · usually takes 47–50 s (last 2 loads). Stays at least 5 min once loaded.
```

Every name is the model **title** with its id in small type. Aliases fold into one row
(`inkling2-mini` = `inkling-2-mini`).

### 3.4 Switching (an admin switching all cards, or a preset)

```
┌ status strip ─────────────────────────────────────────────────────────────────────────┐
│ ◌ A  Qwen4 → Inkling 2 Mini   ◌ B  Qwen4 → Inkling 2 Mini   │ step 3/5 · ~25 s left │ Cancel │
└───────────────────────────────────────────────────────────────────────────────────────┘
  1 ✓ drain A, B (0 replies running)      2 ✓ stop ninfer on A, B
  3 ◌ start ninfer-merged on A, B …       4 ○ health check      5 ○ test reply
```

Messages sent meanwhile queue, and a "queued (1)" note shows on the composer.

### 3.5 On-demand load (a user sends to a model that isn't loaded)

The progress row sits **above** the reply, not inside the Thinking block:

```
 You  ▸ write me a haiku about GPUs
 ┌─────────────────────────────────────────────────────────────┐
 │ ◌ Loading Inkling 2 Mini on card B  ▓▓▓▓▓▓░░░░  ~20 s left   │
 │   Qwen4 35B-A3B was unloaded from B · A still runs Qwen4     │
 └─────────────────────────────────────────────────────────────┘
 Inkling 2 Mini · card B  ▸ Silicon rivers hum…
```

When done, it collapses to a one-line marker in the transcript: "Inkling 2 Mini loaded on card
B in 49 s". The reply header names the model and card that answered. Today `turnEnd` names
neither.

If the router queues ("card B busy, waiting up to 5 min"), the row says so with the position. A
refusal turns the row amber and says why in plain words, with what to do next:

```
 ┌──────────────────────────────────────────────────────────────────┐
 │ ⚠ Can't load Dense 27B now: the Video Game News pipeline holds    │
 │   the cards until ~09:30. Send to Qwen4 35B-A3B instead? [Use it] │
 └──────────────────────────────────────────────────────────────────┘
```

### 3.6 A model you can't use right now

A disabled row with the reason, always in the same short phrases (from the router, not
guessed):

| Reason | Row text |
|---|---|
| access | "Only admins can load it." |
| guard | "Blocked until 09:30: Video Game News pipeline." |
| busy / min-stay | "Card B was switched 2 min ago; free in 3 min." |
| doesn't fit | "Needs both cards (tensor parallel): an admin switch." |
| no setup can run | "No card can run it (engine ninfer not installed)." |
| offline | "Card A is offline (taken out by an admin)." |

### 3.7 What this needs from the router

- `GET /v1/abhoth/models`: add `title`, `cards` (the strip's data for every user who may chat:
  id, label, GPU, engine *id*, model, lanes, ctx, state, no URLs), `canLoad` + `whyNot`, and
  `kind` fixed (`local`, not `relay`, for cold local models).
- `GET /v1/abhoth/plan?model=X` (new, user-scoped): card, unloads, drains, estimate (learned),
  blockers in plain words.
- The on-demand stream note gets a machine-readable companion (an SSE comment line or an
  `x-abhoth-switch` event with job id, card, step and estimate) so the chat can draw the row
  without parsing prose. The prose stays for other clients.

---

## 4. Router side

### 4.1 Information architecture: 6 tabs instead of 11

| Tab | For | Holds (today's home) |
|---|---|---|
| **Cards** (home) | "what runs where, change it" | the card picture from 2.1 with live load, a **Switch…** per card and for all cards, presets, the running job with its steps, RAM stage per server with Evict, card offline/online, guards blocking switches. (Overview, Setup › Layouts, the Inventory card line, the model dialog's "where it runs now") |
| **Models** | "what can be asked for" | one row per model: name, kind, where it runs now, setups, access, who may switch to it, aliases. The model page holds setups (engine, build, file, lanes/ctx, VRAM, effort, stage, the cards it fits), a **Try on card…** that opens the plan, and Hugging Face add and downloads. (Inventory › Models, Routes, Model list, artifacts, model-specific profiles) |
| **Engines** | "programs that serve models" | installed engines (store + hand-made in one list), builds, capabilities, engine presets (generic profiles), launch settings, health. Always-on services are here with their card. (Engine store, Inventory › Engines, Setup › Engines, standing engines) |
| **Machines** | "where things run" | servers, cards (one dialog with *all* card fields), Migo machines and tokens, cloud providers. (Inventory › Servers & cards, Setup › Servers & cards, Migo, three Migo panes, Cloud) |
| **Activity** | "what happened" | jobs with their timing, audit with diffs, leases, switch history and the learned switch times. (Jobs & audit) |
| **Settings** | "rarely touched" | on-demand rules, placement, access/admin keys, boot preset (`initial_layout`), and Advanced (TOML text). Avatars move to their own admin page or under Settings › Avatars. |

Rules:
- **One concept, one home.** Other places *link* to it ("Edit in Models ›") and do not embed
  a second editor.
- Every page that names a card shows the same `CardChip` (letter, GPU, what runs on it), so
  "card A" looks the same everywhere.

### 4.2 Editing: one save path

Keep the audited flow and make it the **only** one: form or text → `POST config/edit` (or
`config/check`) → **ReviewDialog** with errors, warnings, consequences, the diff and a reason →
`PUT config` with If-Match → backup + audit + reload.

- Routes, engine-store installs, finished downloads and cloud keys all go through it. A
  background writer (store, downloads) produces a **pending change** that shows as a banner
  ("2 changes waiting for review"); it does not save silently. A cloud key file is written only
  when the reviewed save goes through.
- One ReviewDialog component for forms and text (today Advanced has its own).
- Consequences that matter in plain words: "Card B would go cold for ~40 s", "route X loses its
  only setup", "boot preset no longer exists".
- **Switching never needs an edit.** A switch is an action (plan → confirm → job), not a
  config change. That holds today, and it stays.

### 4.3 Schema changes (TOML `version = 2`)

| v1 | v2 |
|---|---|
| `[routes.X]` + `[models.X]` | `[models.X]` only. Route fields (`cold`, `access`, `fallback`, `hidden`, `allow_user_switch`, `default_max_tokens`, `adapters`, `unsupported`) move onto the model. Upstream-only names (cloud) are models with `upstream = "…"` |
| `models.X.artifacts.<engine>` + `engines.E.profiles.P` | `[[models.X.setups]]` with `engine`, `build`, `file`, `lanes`, `ctx`, `vram_gib`, `options`, `env`, `effort`, `stage`, `cards` (1 or 2), `fits` (card list). `preset = "strata-2slot"` may point at an engine preset instead of repeating lanes/ctx |
| `engines.E.profiles` | `engines.E.presets` (generic tuning only; may be empty) |
| `params` on engine, artifact, route + router.json `effort_levels` | `engines.E.effort` (default) and `setups[].effort` (override). Layout `client."agent.reasoning.*"` moves to the model (`default_effort`) |
| `layouts` | `[presets.X]` (same per-card shape, `{model, setup}` instead of `{engine, profile, model}`). Only kept ones. `initial_layout` → `servers.S.boot_preset` |
| `routes.X.on_demand.pick` | gone: on demand uses the model's first setup that fits a free card. `on_demand.cards` → `setups[].fits` |
| `cards.C.on_demand`, `[on_demand]` | `cards.C.switchable` (rename), `[switching]` (rename of the global section) |
| `client_profiles` | dropped. Bridges become models with a CLI upstream |
| `cards.C.engines` (allowed engines per kind) | kept, as "what may run here" for always-on services and placement |
| `same_as` routes | `aliases` on the model |

### 4.4 Migration

1. **The loader reads both versions.** A v1 file is converted in memory to v2
   (`control/migrate_v2.rs`), and validation runs on the v2 form, so one code path serves both.
   Nothing on disk changes until someone saves.
2. **`abhoth sothoth config upgrade --dry-run`** prints the v2 TOML and a report:
   - each route → model (with the duplicate pairs `inkling-2-mini`/`inkling2-mini` and
     `flash-next`/`qwen3.8-flash-next` folded into one model + alias);
   - each artifact × the profiles that fit it → a setup (unused profiles left as engine
     presets or dropped, as the report lists);
   - each layout → a preset, or dropped when its cards equal another preset's
     (`qwen4-tp` = `qwen4-tp-ram`) or it is an auto `combo-*`;
   - effort/thinking from 4 places → one block, and conflicts are listed for a person to choose;
   - dead entries (section 1.1) listed, not removed, unless `--prune`.
3. The admin shows a banner "This config is v1. Review the upgrade" that opens the same
   ReviewDialog with the full diff. Saving it writes v2, with the usual backup and audit.
4. **Backward compatibility on the wire:** model names, aliases and the `/v1/models` list stay
   the same; old route names become aliases. The admin API keeps `routes` and `layouts`
   read-only views (built from v2) for one release, so the chat client and scripts
   (`service:agents-bench` switches layouts by name) keep working. A preset keeps its old
   layout name, and on-demand combos keep their `on-demand:B=model` job names.
5. router.json: the converter moves `claude.*` into `[models.claude-*]` with a CLI upstream
   and empties the rest. Until that lands, the Model list tab is cut to the Claude block only,
   with a note that local cards come from router.toml.

---

## 5. Phasing

Ordered by user value. Sizes: S ≈ a day, M ≈ 2–4 days, L ≈ a week or more.

| # | Step | Size | Ships |
|---|---|---|---|
| 1 | **Fix the truth.** `serving_now` in `live.rs:603` (so `/v1/abhoth/view` says live); `kind: local` not `relay` for cold local models (`discovery.rs:290`); the engine id, not its kind, in `/status`; per-user `canLoad`/`whyNot` on `/v1/abhoth/models`; a read-only `cards` block for every user who may chat (letter, GPU, engine, model, state; no URLs or keys) | S | chat can say what runs where, and stops offering what it will refuse |
| 2 | **Chat card strip + the existing model picker upgraded** (3.2, 3.3): titles, cards per row, "not now" reasons. The footer profile picker and the header layout control become "Switch all cards…" inside the picker (admins) | M | the main complaint, for chat |
| 3 | **Switch preview in chat.** A user-scoped `GET /v1/abhoth/plan?model=X` that reuses `Plan` (`control_api/model.rs:198`): the card it takes over, what unloads, who is mid-reply, the estimate. Learn estimates from `jobs` history (median of the last N runs per target) and fill the empty `estimates` table | M | switch costs visible before you click |
| 4 | **Loading and failure states in chat** (3.4): per-step progress from the job, queue position, rollback reason in plain words | S–M | no more silent waits |
| 5 | **Config cleanup** (no schema change, one reviewed save): remove the dead entries in 1.1, fold the duplicate routes into aliases, drop `combo-33f183b6`, fix `initial_layout`, remove the `dt-nvd` satellite. Needs the user's yes, item by item | S | less noise everywhere |
| 6 | **Admin IA, step 1**: the Cards tab replaces Overview and absorbs layouts. Fix the wrong-place texts, one card dialog, Migo machines in one place | M | |
| 7 | **One save path**: Routes, store, downloads and cloud keys go through review (pending-change banner) | M | |
| 8 | **Schema v2**: in-memory converter, loader, validation; `config upgrade --dry-run` | L | |
| 9 | **Admin IA, step 2**: Models (routes + models + setups), Engines (store + caps + launch), Machines, Settings; the v2 upgrade banner | L | |
| 10 | **router.json retirement**: Claude block into TOML; remove the compat listeners after the request log shows no callers | M | |

Steps 1–4 touch no config and can ship in any order after step 1. Step 5 is independent.

Step 3 shipped in 0.16.93-0.16.94: `GET /v1/abhoth/plan`, estimates learned from `router.db`
(`load_times`, filled once from past jobs), the preview on the picker's switch rows (focus, hover
or the row's info button, for touch), and switches of several cards going card by card so chat
never goes fully dark (ROUTER-CONFIG.md 5.4). Step 4's progress row is next: the router's stream
note still has no machine-readable companion.

---

## 6. Open questions

1. **Do layouts survive as user-facing "presets", or go away entirely?** Your scripts and
   benches (`service:agents-bench`) switch layouts by name, and tensor-parallel setups need both
   cards at once.
   *Recommendation:* keep them as **presets**: few, named, for boot and one-click switches. Old
   names stay as aliases. Cut the 22 down to the handful you use, and drop on-demand combos.
2. **Can any signed-in user load a model on demand, or only admins?** Today it is per route
   (flash, qwen4, caveling, swift: users; inkling, dense-v3fork: admins), and anonymous LAN
   users can't.
   *Recommendation:* one rule per model (`switch = users|admins|no`), defaulting to users. The
   picker never offers what the user can't do.
3. **Should a user choose *which* card a load takes, or always let the router choose?** Today
   it takes the card idle longest, and B on a tie.
   *Recommendation:* the router chooses, and the preview shows which card. Admins get "on card
   A/B" in the preview. A user's choice would fight with min-stay and fairness.
4. **The Native / Claude / Codex picker:** rename it to "Runs on" and keep it in the footer, or
   fold Claude into the model picker only (Claude is already a model there)?
   *Recommendation:* fold. "Claude Opus" in the model picker means the router's Claude. The
   Claude Code / Codex *runtimes* move to Settings, because they change the agent and not the
   model.
5. **Config cleanup:** may phase 5 remove these from the live config (one reviewed save, with a
   backup)?
   - the `dt-nvd` server and the cards' satellite;
   - 9 unused engine profiles;
   - `stage-test`;
   - the `dense-pi-abl` route and model;
   - the duplicate routes `inkling-2-mini` and `qwen3.8-flash-next` (they become aliases);
   - `combo-33f183b6`;
   - `qwen4-tp` (the same cards as `qwen4-tp-ram`);
   - the `comfyui-c` / `jarvis-tts` twins;
   - the disabled `litellm-legacy` upstream;
   - and should `initial_layout` change to `qwen4-ninfer-x2` (what runs) or stay as
     `qwen4-ninfer-a-inkling-b`?

   *Recommendation:* yes to all, item by item in the review. Set `initial_layout` to what you
   want after a reboot; I can't tell which that is.
6. **Schema v2: a converted file on disk, or the old format read forever?**
   *Recommendation:* read v1 forever (the in-memory converter costs little), but write v2 on
   the next reviewed save. Hand-edits then happen in one format.
7. **router.json:** fold the Claude block into router.toml and stop reading router.json for
   local cards?
   *Recommendation:* yes, in phase 10. Until then, cut the "Model list" tab to the Claude block
   so the stale `inkling-2-mini` upstreams stop showing.
8. **Compat listeners `:8092 / :8098 / :8099`:** the chat's profile picker still uses `:8098`.
   *Recommendation:* keep them until phase 2 replaces the profile picker. Then check the request
   log for 2 weeks and remove what has no callers.
