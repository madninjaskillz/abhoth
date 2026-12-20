# Local Engines, Cloud, and a local Sothoth (D156)

**Names ([NAMES.md](../NAMES.md)):** Sothoth Router (router), Migo Bridge (bridge), Nodens
Supervisor (supervisor). Builds on [MACHINE.md](MACHINE.md) (D155) and ROUTER-CONFIG.md.

## 1. What the user asked for (2026-11-27)

- A **Local Engines** settings tab listing every engine this PC uses:
  - **managed**: Abhoth installs and runs it (This Machine's inventory: store packages, cards,
    lifecycle);
  - **unmanaged**: already running, here or elsewhere. The minimum is a **kind** (llm, tts,
    stt, image, music, embedding, video), a **name** and a **URL**, plus an optional API style
    and key.
- Models belong to engines. An unmanaged engine's model may be **Engine default** (no model
  list: the engine's own default is used).
- Each engine has **Expose on Migo Bridge** (only used while Migo Bridge is on). An engine on
  another machine may be exposed too, off by default, labelled "relayed through this PC".
- Local Engines replaces the plain LLM server and image server settings. The connection is
  **Sothoth Router** or **Local Engines**.
- Non-LLM engines have **Expose as tool**: one agent tool per kind (`generate_image`, `speak`,
  `transcribe`, `make_music`), each with a default engine; the others are picked by model name.
- **Cloud**: a pseudo-server type in the Sothoth Router's inventory with no cards, whose engines
  are cloud providers (Anthropic, OpenAI-compatible, OpenRouter…), each with a key (a secret,
  never shown), a base URL and models. The router routes to them like any engine. The same Cloud
  group appears in Local Engines, and config.json's `providers` move into it.
- Every host (the desktop app and the web UI on a server) gets Local Engines, for admins.
- In the end, Local Engines is a **local Sothoth**: with no router server, the PC's own
  inventory (This PC, Cloud and unmanaged URLs) is routed by an embedded Sothoth.

## 2. Where things are kept

Everything stays in the machine folder (`<home>/machine/`, MACHINE.md 2.2). New files sit
beside the existing ones, so a version without Local Engines still reads the folder:

| File | Holds | New |
|---|---|---|
| `router.toml` | the inventory (server, cards, managed engines, models) | `[upstreams.*]` mirrors of the endpoints (2.1, phase 2) |
| `engines.toml` | manual engines | |
| `endpoints.json` | unmanaged engines and Cloud providers (2.1) | yes |
| `share.json` | Expose on Migo Bridge | `endpoints` map |
| `tools.json` | Expose as tool, and each kind's default engine | yes |
| `secrets/<id>` | endpoint keys (mode 600; the API never returns them) | yes |

### 2.1 Endpoints (`endpoints.json`)

```json
{
  "rev": "…",
  "endpoints": {
    "lm-studio": { "title": "LM Studio", "group": "unmanaged", "kind": "llm",
                   "url": "http://127.0.0.1:1234/v1", "api": "openai", "key": "secret:lm-studio",
                   "models": [] },
    "anthropic": { "title": "Anthropic", "group": "cloud", "kind": "llm",
                   "url": "https://api.anthropic.com/v1", "api": "anthropic", "key": "secret:anthropic",
                   "models": ["claude-sonnet-5-5"] },
    "comfy-nas": { "title": "ComfyUI on the NAS", "group": "unmanaged", "kind": "image",
                   "url": "http://nas:8188", "api": "comfyui", "models": [] }
  }
}
```

- `group`: `unmanaged` or `cloud` (Cloud providers are listed under Cloud, on the router too).
- `api`: how to talk to it. LLM: `openai` (default), `anthropic`, `ollama`. Media: the router's
  `media_api` values (`openai-images`, `comfyui`, `openai-speech`, `wyoming`, `openai-stt`,
  `sa3`, `synth`).
- `models: []` is **Engine default**: requests carry the model the caller asked for, else none.
- From phase 2, each endpoint is mirrored into `router.toml` as `[upstreams.<id>]` with only fields older
  versions already parse (`kind`, `base_url`, `key`, `models`), like manual engines are mirrored
  as external engines. The router tooling (checks, remote config, the Cloud group on a router)
  sees them; `endpoints.json` keeps what the router schema has no field for.

## 3. Phases (each its own release, with tests and screenshots)

1. **Local Engines tab** (0.16.37). A native settings tab (not a frame), admins, every host
   (the machine is spawned on every web host, not only the desktop app):
   - lists managed engines (from the inventory and This Machine's status), unmanaged
     endpoints and Cloud providers, each with its kind, state, Expose on Migo Bridge and (for
     non-LLM kinds) Expose as tool with a default per kind;
   - add, edit and remove unmanaged endpoints and Cloud providers (kind, name, URL, API, key,
     models or Engine default), with **Check** (a probe of `/models` or the health path);
   - managed engines link to This Machine (Inventory, Engine store) for the deep edits;
   - `/api/machine/v1` lists the endpoints' models and passes a request for one of them to its
     endpoint, with its key.
   This Machine and Migo Bridge stay as they are. Two choices are kept but not yet acted on,
   and the page says so: Expose on Migo Bridge for an unmanaged engine (Migo Bridge offers
   endpoints with the local Sothoth, phase 6), and Expose as tool (phase 4).

   Shipped in 0.16.37: `machine/endpoints.json`, `tools.json`, `secrets/`, the `endpoints` map
   in `share.json`; `/api/machine/local-engines`, `PUT|DELETE /api/machine/endpoints/<id>`,
   `POST /api/machine/endpoints/check`, `PUT /api/machine/tools`; `machine` in `/api/info`;
   the machine on every `--hostui` host (`--hostui-no-machine` turns it off).
1b. **Add engine and Detect** (0.16.38). Every empty engine list (Local Engines, This Machine's
   inventory, Running, a card's "what it may run") offers its action in place: install from the
   engine store, add one that already runs, or **Detect running engines**. Detect asks the
   well-known local ports what they are (LM Studio 1234, Ollama 11434, llama.cpp 8080, KoboldCpp
   5001, text-generation-webui 5000, Jan 1337, ComfyUI 8188 and ComfyUI Desktop 8000, Kokoro
   8880, Wyoming 10300/10200): read-only GETs (a TCP connect for Wyoming) to 127.0.0.1 with
   1.5 s timeouts, skipping ports managed engines or added endpoints use; nothing is started or
   stopped. The LLM server setting is migrated to the `llm-server` endpoint the first time Local
   Engines are read (its key moved to `secrets/`; config.json keeps its copy), and Detect offers
   it again if it was removed.
   **By process** (0.16.49): apps that pick their own port (Comfy Desktop, for one) are found from
   the ports this PC listens on (loopback and all interfaces) and the process behind each
   (`listeners.rs`: Windows `GetExtendedTcpTable` and the process image and command line;
   Linux `/proc/net/tcp` and `/proc/<pid>/fd`; macOS `lsof`). Known engine apps go first, then
   runtimes engines run under (python, node, Docker's forwarders); system processes and this
   process never; at most 24 ports. Each gets signature GETs in order: `/system_stats`
   (ComfyUI), `/api/tags` (Ollama), `/api/v1/model` (KoboldCpp), `/props` (llama.cpp),
   `/v1/models` (OpenAI-compatible). A find is labelled by its process ("ComfyUI (Comfy
   Desktop) on port 7791"), warned as a port that may move, and saved with `findBy` (process
   name, a command-line needle, the signature GET): **Find again** on its row looks for that
   process on whatever port it listens on now and saves the move. Comfy Desktop keeps no port in
   its settings (`%APPDATA%\Comfy Desktop\installations.json` has launch arguments only), so the
   process is the only reliable way back to it.
1c. **Settings scope: global, with a short list of project overrides (D157).** The settings
   page edits only the global settings (config.json); its old Project / Server defaults switch
   is gone (the project side saved to the same config.json anyway, and edited a running
   session). A project overrides only what belongs to a project, and the **This project** tab
   lists those overrides, each with **Reset to global**. Overridable, and why:
   - *Agent engine* (built-in, Claude Code, Codex) and *Agent mode*: already picked per project
     in the chat footer; the work in a repo decides them, not the machine.
   - *Model*: the inference profile (footer), or `lmStudio.models` without profiles. Projects
     need different models (a big coder for one repo, a fast model for notes).
   - *Approvals* (`permissions.autoApproveReadOnly|Moderate|All`, `alwaysApprove`): how much
     runs without asking depends on the folder (a scratch folder vs a production repo).
   - Registered by features: *Tool set* (tool sets per model; a project may pick another set).
   Everything else (servers, keys, timeouts, context, the desktop, Migo Bridge...) is global.
   Overridable rows get **Override for this project**; an overridden row shows the project's
   value under the global one, with its own editor.

   Storage: the engine, profile and mode keep `project-engines|profiles|modes.json` (older
   versions read them; they *are* the overrides). Config settings and registered values go in
   `project-overrides.json` (`{pid: {settings: {key: value}}}`) next to `projects.json`. A
   session gets them over the global config (`LiveSession::set_overrides`; re-applied after a
   profile switch) and never saves them to config.json. Registration:
   `orca_webui::projects::overrides::register(Overridable::new(key, label, why, tab,
   Backing::Value))`, read back with `state.projects.overrides.value(pid, key)`; the page lists
   it with no other change.

   Migration: per-project values for the overridable settings already are overrides (the
   footer's files). A stored value for a key that is not overridable is never applied: when
   the page reads the project's overrides it is dropped if it equals the global value, else
   kept under its old key (an older version still reads it) and listed once under **Settings
   this project used to override** with **Make global** (admins: sets the global value, then
   drops it) or **Discard**. Today no build wrote such values (the old project scope saved to
   config.json), so the list is normally empty; it is there for keys demoted later.
   API: `GET /api/projects/{pid}/overrides`, `PUT|DELETE /api/projects/{pid}/overrides/{key}`
   (anyone who may use the project; nothing there writes config.json).
2. **Cloud on the Sothoth Router.** The gateway routes `[upstreams.*]` of kind `openai` and
   `anthropic` as virtual cards (as the Claude engine's virtual card does): a deployment per
   listed model, placement, failover, `/v1/models`, leases and the request log as for any card.
   Anthropic goes through its OpenAI-compatible endpoint (`/v1/chat/completions`). The router
   admin's Inventory gets a **Cloud** group beside Servers & cards and Migo machines: add a
   provider (kind, base URL, key into `[secrets]`, models, prices, limits).

   Shipped: `control/cloud.rs` adds, in the control plane's overlay, a card `cloud-<id>` per
   enabled provider with models (url = the base URL without `/v1`, lanes = `limits.concurrency`
   or 8, the key from its secret's file or environment variable, read into the snapshot and
   never written to router.json) and a deployment per model (its own name, or `<id>/<model>`
   when a card already serves that name, so a local model never turns into a paid one). Cloud
   cards are never probed, switched, slot-polled, picked for `/` or passed through raw;
   discovery shows their models as `cloud`. The admin page's **Cloud** tab (Inventory) adds,
   edits and removes providers through the usual edit, review and audited save; a typed key
   goes to `PUT /admin/api/inventory/cloud-key/<id>` (a 0600 file under the router's state
   dir, never echoed) and router.toml gets `[secrets.<id>-key] file = …`. Prices (`$/MTok`)
   become LiteLLM's `input_cost_per_token` / `output_cost_per_token` in the model info.
3. **Migration** (on the first load of a version with Local Engines; nothing is deleted):
   - server mode's `lmStudio.baseUrl`, `apiKey`, `models` → an unmanaged `llm` endpoint
     `llm-server` (Engine default when `models` is empty), the default LLM engine;
   - each `providers.<name>` (other than the synthesized `lmstudio`) → an endpoint (`cloud` when
     its URL is not on this PC or the LAN, else `unmanaged`);
   - `imageGen.baseUrl`, `apiKey`, `model` → an unmanaged `image` endpoint `image-server`
     (`openai-images`), exposed as the `generate_image` tool when `imageGen.enabled`;
   - the connection becomes `local` unless it was `router`.
   The old keys stay in config.json, kept as a copy of the default LLM engine (and image
   engine), so an older version still works. Tested against real-shaped placeholder configs.
   Shipped (3): `local_engines::migrate`, in steps that each run once (`endpoints.json`'s
   `migrated` list; a folder from 0.16.37/38 already ran `llm-server`). A provider key moves to
   `secrets/`; one in `apiKeyEnv` stays in the environment (the endpoint then has no key). An
   image server still on its default URL and off is not migrated. config.json is not written.
   The connection keeps its stored value: the non-router mode already is "not router" (blank),
   so an older version reads it unchanged; it is labelled Local Engines when the local Sothoth
   (6) routes it.
4. **Tools.** `generate_image`, `speak`, `transcribe`, `make_music`, `make_video`, one per kind, each sent to
   its kind's default engine, or to the engine serving the `model` named in the call. In
   router mode they go to the Sothoth Router's media routes; in Local Engines mode to the
   machine (`/api/machine/v1/images|audio/*`).
   Shipped (4): `orca_core::media_route` picks the target: router mode, the router's OpenAI
   base with the connection's key and 🟩B's preference (`engine_prefs::prefer`, no tool
   parameter); otherwise the host's `LocalMedia` (orca-cli `MachineMedia` over the machine
   folder: exposed engines, the kind's default, a `local:<id>` preference, the engine listing
   the `model` named). The tools call the engine directly (`openai-speech`, `openai-stt`,
   `sa3`, `openai-images`); Wyoming, synth and ComfyUI engines are refused with a reason until
   the local Sothoth (6). Offered when an engine of the kind is exposed, or, in router mode,
   when the router's `/v1/abhoth/engines` lists one (asked at session start, kept 5 minutes).
   The answer ends with `Served by: …` (the router's, or `<id> (Local Engines)`). 🟨C's Tools
   tab lists them from the registry (`tool_sets::media_kind`), with Send to as their setting.
5. **Images tab removed.** `imageGen.enabled` → Expose as tool on the image engine;
   `imageGen.timeoutSeconds` → the engine's timeout; `imageGen.outputDirectory` → Agent & tools,
   *Image tool*. (The engine's "model while /uncensored is on" went with `/uncensored` in
   0.16.99: pick the model you want instead.) `#settings/images` opens Local Engines.
   Shipped (5): the image tools resolve like the others; router mode keeps an `imageGen` server
   of its own (on, at another address). Without Local Engines (the CLI) `imageGen` is used as
   before; its keys are under Agent & tools, *Image server without Local Engines* (Advanced).
6. **A local Sothoth** (0.16.44). See 4. The non-router connection is called **Local Engines**
   (saved blank, as the old "server" mode was, so older versions read it); edits of the LLM
   server and the image engine are mirrored into config.json's `lmStudio.*` and `imageGen.*`,
   and the media tools no longer refuse Wyoming, synth or ComfyUI engines.
7. **One place for tool settings** (0.16.43). Settings → Tools → `generate_image` has every image
   setting (Send to: Sothoth Router, a Local Engine or a custom URL; model;
   timeout; output folder; the URL and key only for Custom). Agent & tools' image groups are
   gone; `#settings/images` opens Tools → generate_image.

## 4. The local Sothoth (phase 6, shipped)

When the connection is not a Sothoth Router, the app's machine (MACHINE.md) runs a **local
Sothoth**: the router's own gateway (`orca_router::server::app`, Mode::Gateway) on a loopback
port with a per-process key, so chat, `/v1/models`, the media routes and the media tools go
through the same code a Sothoth Router uses: failover, placement, `x-abhoth-prefer`, an
unknown media model placed as `auto`, and the request log (`machine/sothoth/requests.jsonl`).
`ABHOTH_NO_LOCAL_SOTHOTH=1` turns it off.

- **What it routes** (`crates/orca-cli/src/local_sothoth.rs`, `build`): managed LLMs placed
  with the inventory's `inventory::place` and reached over this PC's bridge
  (`/abhoth-local/<engine>/<card>`, forwarded with `bridges::forward`); unmanaged LLM servers
  as cards `ep-<id>`, pooled by model name so two servers of one model fail over (the Engine
  default server's models come from its `/models`, asked every 60 s, and config.json's
  `lmStudio.models`); Cloud providers as `cloud-<id>` (a name a local engine has is
  `<id>/<model>`); exposed unmanaged media engines (http:// or tcp://) as servers of their own
  in the media inventory. Its config is written to `machine/sothoth/router.json` and
  `inventory.json` for reading (keys stay in `secrets/`).
- **This PC's engines** join it as a bridge: the machine's supervisor connects to the local
  hub with a minted token, offering its LLM engines and the media engines exposed as tools.
- **Access**: every call needs the process key (Bearer or x-api-key); `/admin` is not served;
  the bridge socket takes its token. It listens on 127.0.0.1 only, so it is exempt from a
  Sothoth Router's `require_keys` as any loopback caller is.
- **Sessions** get it as a router-mode overlay (`orca_core::local_sothoth::apply`): base URL
  and key point at it for the session, never saved; config.json keeps the LLM server. A web
  host starts its machine before its first session and waits up to 15 s for it.
- **Media tools**: `media_route::target` sends Local Engines' calls to it with the kind's
  default engine (or the user's pick) as `x-abhoth-prefer`; `generate_image` does the same.
- `/api/machine/v1` is a pass-through to it (except `GET models`, still answered locally);
  `GET /api/machine/local-sothoth` is its status (Local Engines and the connection panel show it).

Not yet: unmanaged media engines on https:// or with a path in the URL (a note says so);
image generation on an unmanaged ComfyUI needs recipe models in the inventory.

## 5. Risks

- **Two sources for a model list** (the inventory's models and an endpoint's models): an id in
  both is refused by the check, with the place it is already used.
- **Keys**: written once to `secrets/<id>` (mode 600 where the OS has modes), never returned;
  the page shows whether one is set. Remote config (MACHINE.md 8) may not read or write them.
- **Relayed endpoints** (an unmanaged endpoint on another machine exposed through Migo Bridge)
  carry that machine's traffic through this PC: off by default, and labelled.
