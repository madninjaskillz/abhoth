# Porting OpenOrca to Rust (Abhoth)

The C# code (`src/`, `tests/`) stays the reference implementation and keeps working. The
Rust port lives in `rust/`, is a separate Cargo workspace, and is invisible to .NET: the
solution file lists its projects explicitly, and nothing under `rust/` is a .NET project.
Progress and gaps are tracked in [`STATUS.md`](STATUS.md).

## Building and testing

```sh
cd rust
cargo build                         # debug build; target/debug/abhoth(.exe)
cargo test --workspace              # unit, ported C# tests, end-to-end --print tests
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

The toolchain is pinned in `rust-toolchain.toml` (rustup picks it up). CI runs the same four
commands in the `rust` job of `.github/workflows/ci.yml`, on Linux and Windows.

Cross-check against the C# build (needs a Release build of the C# CLI):

```sh
dotnet build ../OpenOrca.sln -c Release
cargo build -p orca-cli -p orca-crosscheck -p orca-testkit   # orca-testkit: fake-claude for the bridge scenarios
target/debug/orca-crosscheck --csharp ../src/OpenOrca.Cli/bin/Release/net10.0/openorca.exe \
    --rust target/debug/abhoth.exe [--only <scenario>] [--out <dir>] [--strict]
```

## Crate map

| C# project / area                        | Rust crate            | State     |
|------------------------------------------|-----------------------|-----------|
| OpenOrca.Abstractions (`IOrcaTool`, `ToolResult`, capabilities, risk) | `orca-abstractions` | done |
| OpenOrca.Tools.Common (truncation, paths, text helpers) | `orca-tools-common` | done for current tools |
| OpenOrca.Core/Configuration (`OrcaConfig`, `ConfigManager`) | `orca-core::config` | done, round-trip compatible |
| OpenOrca.Core/Client (OpenAI client, extra body, served models, request parameters, thinking) | `orca-core::client` | done for LM Studio / OpenAI-compatible |
| OpenOrca.Cli/Repl agent loop (`AgentLoopRunner`, `ToolCallDispatcher`, `ToolCallExecutor`, `ToolExecutionPipeline`, `RunEvidence`) | `orca-core::agent` | loop parity done (see STATUS gaps) |
| OpenOrca.Core/Permissions | `orca-core::agent::permissions` | done; prompter trait, CLI installs none yet |
| plugins/tools FileSystem (read, write, edit, list, glob, grep) | `orca-tools-fs` | done |
| plugins/tools Shell (bash, get_process_output, stop_process) | `orca-tools-shell` | done |
| plugins/tools (git, web, image, LSP, MCP proxy, archive, multi_edit, apply_patch, agents, ...) | `orca-tools-*` | phase 3 |
| plugins/commands (slash commands) | `orca-cli::commands` | phase 4 |
| OpenOrca.Tools.Pi (Pi profile toolset) | `orca-tools-pi` | phase 3 |
| OpenOrca.Core Session, Chat (compaction), Hooks | `orca-core::{session,chat,hooks}` | done |
| OpenOrca.Core Orchestration, Slots, Engines, Profiles, Mcp, Live, Attachments | `orca-core::*` | phase 3 |
| OpenOrca.Cli (Program, REPL, rendering, TUI, custom commands, `--print`) | `orca-cli` | `--print` done; REPL/TUI phase 4 |
| OpenOrca.WebUi (host, SignalR hub, bench, git, files, PTY, projects) | `orca-webui` | phase 5 |
| tests/OpenOrca.TestKit (fake model server) | `orca-testkit` | done |
| (new) C#/Rust cross-check | `orca-crosscheck` | done |

## Library mapping

| .NET                                | Rust                                  | Notes / risk |
|-------------------------------------|---------------------------------------|--------------|
| System.Text.Json + JsonDefaults     | serde_json (`preserve_order`) + `orca_core::config::dotnet_json` | .NET escaping (JavaScriptEncoder: `<>&'+` and non-ASCII escaped in records; relaxed encoder for history echo) and indented CRLF output are reproduced by hand. Low risk; covered by byte-compat fixtures. |
| Microsoft.Extensions.AI + OpenAI SDK | reqwest + own SSE parser             | Wire format (key order, float form, message shapes) is checked by the cross-check. Medium risk: the SDK has undocumented quirks (see below). |
| Spectre.Console                     | crossterm + ratatui (phase 4)         | Rendering will not be byte-identical; TUI harness tests compare semantics. |
| ASP.NET Core + SignalR              | axum + tokio-tungstenite websockets   | See "SignalR". |
| Microsoft.Extensions.FileSystemGlobbing | globset (case-insensitive, literal separator) | Done. |
| .NET Regex                          | regex                                 | No lookaround/backreferences: grep with such patterns fails with a clear error; internal patterns are rewritten by hand (`run_evidence` splitter). |
| Process + ConPTY                    | tokio::process; portable-pty for PTY (phase 5) | Kill trees via `taskkill /T /F` / process groups. |
| xUnit                               | cargo test (+ tokio::test)            | Tests are ported with each part. |
| MCP client (ModelContextProtocol)   | rmcp or a small JSON-RPC client (phase 3) | Decide when phase 3 starts; prefer the official crate if mature. |
| Plugin assemblies loaded at runtime | compile-time registration             | See "Plugins". |

Dependencies are pinned exactly in the workspace `Cargo.toml` and `Cargo.lock` is
committed. New crates must be well-known; upgrades are deliberate.

## SignalR to websockets

The React client (`src/OpenOrca.WebUi/client`) stays. It talks to the hub through
`@microsoft/signalr`. Plan: the Rust host speaks plain JSON messages over one websocket
(`/hub/ws`), with the same method names and payloads as the hub's methods and client
callbacks (`{"type": "invoke", "id", "method", "args"}` / `{"type": "result", ...}` /
`{"type": "event", "method", "args"}`). The client gets a thin adapter with the
`HubConnection` surface it uses (`invoke`, `on`, `off`, `start`, `stop`, reconnect events)
so components don't change. Reconnect with resume (the current hub's reconnect handling)
is kept by the server keeping per-connection state for a grace period. Risk: medium
(streams and reconnect semantics); mitigated by porting the WebUi hub tests first.

## Plugins

C# loads `plugins/tools` and `plugins/commands` assemblies at runtime. Rust has no stable
ABI, so tools and commands are compiled in: each tool crate exposes `all_tools(...)` and
the CLI registers them (`orca_cli::build_registry`). Optional groups are Cargo features
(e.g. `image`, `lsp`) so a slimmer binary is possible. External extension stays available
through MCP servers and custom commands (markdown), which C# also supports. Third-party
DLL plugins are not supported by the port (decision D3).

## Phase plan

Sizes are rough (S < 1 day, M 1-3 days, L 3-7 days, XL > 1 week of agent time).

1. **Foundation** (done): workspace, config, OpenAI client, agent loop core, file and
   shell tools, `--print`, e2e tests, cross-check harness, CI job. M-L.
2. **Agent loop parity**: full prompt system (`prompts/default.md`, project instructions,
   model notes), text tool calling (parser, nudges), retries and error recovery, doom-loop
   and retry-loop detection, context management and compaction, sessions (save, resume,
   `-c`/`-r`), interactive permission prompter, hooks, checkpoints, plan mode and sandbox
   policies, test-failure gate, alias repair. L-XL.
3. **Tools**: the rest of plugins/tools (git, web, image, process, archive, multi_edit,
   apply_patch, LSP, MCP proxy, ask_user, task list, think), sub-agents and orchestration
   (spawn_agent(s), slots, engines, profiles), Tools.Pi. XL.
4. **CLI and TUI**: REPL, slash commands, rendering, TUI, custom commands, `--demo`. L-XL.
5. **WebUi host**: axum host, websocket hub + client adapter, bench, git, files, PTY,
   projects, profiles, settings, serving the built React client. XL.
6. **Parity sweep**: run the whole cross-check set and the ported test suites, bench runs
   side by side, then a decision on replacing the C# build (not part of this port). M.
7. **Desktop app** (user request 2026-11-26; done 2026-11-25, D110):
   `abhoth --desktop` runs the web UI as a native desktop app. M-L.
   - **Shape:** start the Rust web host (`orca-webui`) in-process on a loopback port
     (`127.0.0.1:0`) with a random per-launch token, then open the existing React client in a
     native window pointed at it. No second UI codebase: the window is just another client.
   - **Crate choice:** `wry` (webview) + `tao` (windowing/event loop) directly, behind a
     `desktop` Cargo feature of `orca-cli`, rather than full Tauri v2. Both are the Tauri
     project's own building blocks (WebView2 on Windows, WKWebView on macOS, WebKitGTK on
     Linux) but need no `tauri.conf`, build script, bundler or IPC layer, which this design
     doesn't use (everything goes over the existing HTTP/websocket API). `tray-icon` (same
     project) for the tray, `rfd` for native folder dialogs. Pin exact versions when added;
     revisit Tauri only if installers/auto-update are wanted later.
   - **Auth:** reuse the host's local token auth; the window loads `/?token=...` (the host's
     query-token redirect sets the cookie), so the login page never shows. The token never
     leaves the process; the listener binds loopback only.
   - **Window and tray:** single instance (a second `--desktop` focuses the running window,
     via a named lock/pipe in the config home); title "Abhoth"; the Abhoth icon from
     `assets/abhoth`; tray menu Show / Quit; closing the window either quits or hides
     to tray (config `ui.desktopCloseToTray`, default quit). Quit cancels running turns, stops
     the host and releases slot leases like Ctrl+C does under `--hostui`.
   - **Desktop extras:** "Open a folder" uses a native dialog (`rfd`) through a small host
     endpoint enabled only for the desktop window; other features stay browser-identical.
   - **Platforms:** Windows first (WebView2 runtime is present on Windows 11; detect a missing
     runtime and print a clear message). Linux (WebKitGTK dev packages in CI) and macOS build
     in CI where feasible; the `desktop` feature is off for headless builds.
   - **Risks:** webview differences from Chrome (the client targets evergreen browsers;
     WebView2 is Chromium, WebKitGTK may need CSS/JS checks); `unsafe` is forbidden in our
     crates but wry/tao use it internally (acceptable: well-known, pinned third-party code);
     binary size grows (feature-gated); event-loop ownership (tao must own the main thread, so
     the tokio runtime and host run on worker threads); single-instance handling across
     platforms; tests need a display (CI smoke runs only the host + a headless check that the
     window URL and token are built correctly).

## Parity strategy

1. **Ported tests**: each part brings its C# tests (same names in snake_case, same inputs
   and expected values). A test that cannot be ported says why in a comment.
2. **Byte-compat fixtures**: config files written by C# load and save back byte-identical.
3. **Cross-check harness** (`orca-crosscheck`): scripted sessions (`crosscheck/scenarios`)
   run through both binaries against the same fake server; the `--print` JSON, every
   request body and the resulting files must match after normalising temp paths and
   durations. Known gaps (system prompt text, advertised tool list) are masked unless
   `--strict`. New behaviour gets a scenario before or with its port.
4. **Live smoke** (optional): a real OpenAI-compatible server, only with a key already in
   the environment.

## C# behaviours to preserve (found while porting)

- **Wire format** (OpenAI .NET SDK): body key order is `temperature, top_p, messages,
  max_completion_tokens, presence_penalty, stream, stream_options, tools, tool_choice`, then
  the extra-body fields (top_k, additional properties, session field), then `model`. Whole
  floats are written without a fraction (`0`, not `0.0`). `max_completion_tokens`, not
  `max_tokens`.
- **History echo**: assistant tool-call arguments are re-serialized indented with platform
  line breaks (relaxed encoder: only non-BMP characters escaped as surrogate pairs);
  unparseable arguments are echoed as `null`. A tool-call-only assistant turn has content
  `""`. A streamed reply whose first content delta was empty is sent back as a two-part
  content array (`[{"type":"text","text":""}, {"type":"text","text":...}]`).
- **Tool records** (`--print` `tool_calls`): arguments indented with JavaScriptEncoder
  escaping (`&` as `&`), except the first of several calls in one response, which is
  recorded compact. Prelude failures (unknown tool, denied, missing arguments, read-before-
  edit) are not recorded; denied/blocked results have no `ERROR: ` prefix, executed-tool
  errors do.
- **Read-before-edit**: write/edit of an existing file not read this session (or changed on
  disk since) is refused with the exact C# message.
- **Empty-args downgrade**: a native tool call with empty arguments for a tool with required
  parameters drops that response and switches to text tool calling (no `tools` sent).
- **Wind-down**: after tools ran, a verification step is requested when files changed and
  no passing build/test run came after (`agent.verificationMode`), a retry when the
  verification reply used no tools, and a summary request only when the final message is
  not a substantive wrap-up (40+ chars, 8+ words); summary continuations on `length`.
- **Prompt constants** are raw string literals: they carry the source checkout's line
  breaks (CRLF on Windows), so the port sends them with platform line breaks.
- Text output uses `Environment.NewLine` wherever C# uses `AppendLine`; lengths and limits
  count UTF-16 units; `--print` omits null `tool_calls` / `files_modified`.
- `nativeToolCalling` defaults to false in config; cmd.exe fed through stdin prints its
  banner and exits 0 (same in both).

## Decisions log

- **D1** Separate Cargo workspace under `rust/`, edition 2024, toolchain pinned. Crates
  follow the C# project split so tests and parity checks map one to one.
- **D2** Exact version pins and a committed lockfile; only well-known crates.
- **D3** Tools and commands are compiled in (Cargo features for optional groups) instead of
  runtime plugin loading; MCP and markdown custom commands remain the extension points.
- **D4** SignalR is replaced by a JSON-over-websocket protocol with a client-side adapter
  that keeps the `HubConnection` surface; the React client stays.
- **D5** Wire and output quirks of the C# build are reproduced, not fixed, while the C#
  build is the reference: parity first, improvements later behind explicit decisions.
- **D6** Grep uses the `regex` crate: patterns needing lookaround/backreferences fail with
  an error instead of pulling in a backtracking engine (fancy-regex can be added later).
- **D7** The cross-check masks the system prompt text and the tools list until phase 2
  ports the prompt system and phase 3 the remaining tools.
- **D8** The run-evidence command splitter is hand-written (the C# regex uses lookaround).
- **D9** The turn loop lives in `agent::turn` (one module for `AgentLoopRunner` +
  `ToolCallDispatcher` + `ToolCallExecutor`), with the per-turn state in a `LoopState` struct;
  the session keeps the cross-turn state (failover index, sticky native-tools support,
  retry and doom histories). Retry/failover delays are session fields so tests can zero them.
- **D10** Stream-start errors other than a context overflow end the turn with an error, as in
  C#; only idle timeouts and empty replies go through retry and failover.
- **D11** Tool policies (input size, plan, sandbox, orchestrator Lead) run before execution in
  the C# order; a blocked call returns its message as the result and is neither recorded nor
  counted for retry detection.
- **D12** Permissions: `evaluate_permission` returns Allow / Deny / Ask, and a
  `PermissionPrompter` trait answers Ask (approve / deny / approve-all, the scope stored
  lowercase for the session). With no prompter, calls needing approval fail closed, matching
  C# `--print`.
- **D13** `--print` reports `LastAssistantResponse` (the last reply text), not the wrap-up
  buffer, matching C#.
- **D14** The text tool-call parser's file-path regex and single-quote JSON repair are
  hand-written (the C# patterns use lookaround).
- **D15** Cross-check scenarios can pass extra CLI args (`args`) and plant config-home files
  (`home_files`); scenario numbers are unique prefixes.
- **D16** New pinned deps: `sha2 =0.10.8` (prompt hashes), `windows-version =0.1.1`
  (PLATFORM string as .NET prints it), `async-trait =0.1.92` (the compactor trait object).
- **D17** Loop messages re-export `PromptConstants` from `agent::prompt_constants` instead of
  keeping copies.
- **D18** Context management keeps the session's `Vec<ChatMessage>`; each compaction check
  works on a `Conversation` copy and writes the result back, so a cancelled compaction loses
  nothing. Usage reported for a history changed in place since the request is discarded.
- **D19** Session files keep the C# JSON shape (read and written both ways); `--print` does not
  auto-save, as in C#.
- **D20** The client's stop hook is a per-chunk `UpdateEnd` event with a Stop return
  (`stream_with_control`); `agent::streaming` ports `StreamingResponseProcessor` (runaway cancel,
  per-step reasoning cap, `ThinkTagFilter`, tool-less retry of a content-free stream).
- **D21** A stream that dies mid-response returns `ChatError::Interrupted` carrying the partial
  reply; tool calls from an unfinished stream are dropped, as in C#.
- **D22** "Empty reply" means no content items at all (usage included), matching C#; the
  tool-less retry ignores the retry's usage, as C# does.
- **D23** The fake server records non-chat requests (compared by the cross-check) and can stream
  reasoning in chunks, open with a null-content role chunk, and die mid-stream. Runaway scenarios
  use the null role chunk (C# counts the usual empty first chunk as text).
- **D24** `ServerIdentity` keeps one cache entry per server with a single in-flight probe; the
  startup probes (`AgentSession.startup_probes`) are off for library use and on in the CLI.
- **D30** Git and GitHub tools share `orca-tools-git`; `github` has a `program` field (default
  `gh`) so tests can point it at a missing program.
- **D31** Child command lines are built as C# builds them: on Windows the argument string is
  passed through unchanged, elsewhere it is split with .NET's rules
  (`orca_tools_common::process`).
- **D32** HTML-to-text is a direct port of the C# regex code; the script/style stripper (a
  backreference in C#) is hand-written; `HtmlDecode` uses the 253-entity table.
- **D33** New pinned deps: `hyper =1.13.0` (already in the tree; reason phrases in HTTP
  errors) and reqwest's `charset` feature (`encoding_rs` pinned at 0.8.34).
- **D34** Connection errors are worded like .NET (OS message plus `(host:port)`).
- **D25** Utility and Interactive tools share `orca-tools-utility`; Archive and Network are
  separate crates. Optional tool groups are CLI Cargo features, all on by default (`archive`,
  `network`, `mcp`, `lsp`, `image`). The registry keeps the C# order: plugin assemblies by file
  name, tool classes by name within each.
- **D26** `cd` changes the session's working directory (not the process's): its result carries
  the new directory (`ToolResult::with_cwd_change`) and the session applies it. Tools that wait
  on the user (ask_user) get no timeout. ask_user goes through a `UserPrompter` trait; without a
  terminal it fails with the C# `--print` message.
- **D27** `TaskStore` is one shared store per process (like the C# static class); the tool holds
  an `Arc` so tests can use their own.
- **D28** Archive uses `zip =9.8.2` (deflate only). Network runs the system `ping` and the OS
  resolver (raw ICMP needs `unsafe`, which the workspace forbids).
- **D29** `agent::tool_exposure` ports `ToolExposure.FilterAdvertised` (core list, extraTools,
  extendedTools, mcp_* always, lsp_* with `lsp.enabled`, image tools with `imageGen.enabled`);
  every tool stays executable. Tool schemas are rewritten on the wire as the C# OpenAI adapter
  does (fixed key order, `additionalProperties: false`).
- **D40** MCP uses the official SDK `rmcp =3.11.0` (protocol 2025-11-25); on Windows server
  commands are wrapped in `cmd.exe /c` as in C#.
- **D41** Image tools use `image =0.25.10` (PNG, JPEG, WebP, GIF, BMP only); format detected
  from content; resize uses Catmull-Rom.
- **D42** The C# LSP client sends PascalCase field names (`TextDocument`), so against a real
  server hover/definition/diagnostics never work (a C# bug, left unchanged). Rust speaks
  correct LSP; the cross-check compares only the LSP error paths.
- **D43** MCP image content is base64-decoded in Rust (C# keeps the base64 text as bytes, a C#
  bug).
- **D44** Cross-check extensions: fake MCP/LSP server placeholders, binary input files,
  pixel-hash image comparison, recorded images-API requests. The recorded-arguments rule for
  the first of several calls applies only to calls C# starts early (read-only tools).
- **D35** `Tool::prepare_arguments` lets a tool validate its own arguments (Pi's validation
  texts); `affected_file_paths` takes the `ToolContext`, so tools can return absolute paths.
- **D36** Pi's subagent, progress and lead_mode tools take their host behaviour from optional
  hooks; without a host they answer C#'s "not available in this session" errors. The CLI wires
  progress to the Lead's "Progress recorded: N%." text.
- **D37** `job screenshot` is not ported (Win32 window capture needs `unsafe`); it validates its
  arguments and returns an error. The pure helpers are ported.
- **D38** `orca-tools-pi` depends only on `orca-abstractions`; the Pi profile registers its
  tools over same-named ones and `tool_exposure` uses `FilterPiProfile` for the advertised set
  (Pi tools, agent tools with `pi.agentTools`, mcp_*, extraTools). Cross-check scenarios can set
  `"strict": true` to compare tools and the whole system prompt (all Pi scenarios do).
- **D39** New pinned dep: `unicode-normalization =0.1.23` (Pi edit fuzzy matching).
- **D45** A `ChatBackend` trait plus an optional router on `OpenAiClient`: the slot runtime
  (`slots::SlotRuntime`, lazy Lead lease, Strata prefix pin, idle release) sits behind the
  existing client, so `AgentSession` is unchanged.
- **D46** A tokio task-local replaces C#'s AsyncLocal ambient client
  (`SlotRuntime::with_ambient`), so an agent's compaction call stays on its own copy.
- **D47** A monotonic clock replaces `DateTimeOffset` in the allocator and idle release; tests
  inject a clock.
- **D48** Engines (Claude Code / Codex bridges) use a small `CancelToken` and `EngineError`
  (Unavailable, Failed, Cancelled) instead of adding `tokio-util`.
- **D49** Cross-check config placeholders `<SERVER>`, `<SERVER_ROOT>`, `<HOME_JSON>`,
  `<WORK_JSON>` (no fixed ports or paths); profile/mode/engine errors on stderr are compared.
- **D65** `orca-webui` (axum) hosts `--hostui`; chat sessions sit behind a `LiveSession` trait
  and sub-agent features behind an `AgentHost` trait (wired after the orchestration merge).
- **D66** Hub protocol: JSON over one websocket (`/hub/ws`) with the C# method names, numbered
  messages, acks and pings; reconnect resumes (`?resume=&last=`) and replays missed events
  within a 30 s grace period.
- **D67** The React client picks its transport from `/api/info` (`"hub":"ws"` selects the
  websocket adapter `hubConnection.ts`), so one client build works with both hosts.
- **D68** The built client is embedded with rust-embed (an optional folder can be served
  instead); SPA fallback and token auth (header, cookie, query token redirect) as in C#.
- **D69** The file-change watcher polls.
- **D70** The settings page takes its schema from the caller (the config schema comes with the
  REPL port).
- **D71** Extra projects run as in-process sessions (C# uses worker processes).
- **D72** The native session runs on its own thread and sends approvals to the browser; only
  headless mode is supported (`--tui`, `--hostui-login` are refused).
- **D57** The REPL uses crossterm only (no ratatui): the C# UI is a scrolling transcript with a
  bottom status panel, not a full-screen app.
- **D58** Slash commands are compiled in behind an async `Command` trait with a
  `CommandContext` and C#'s sentinels (`__clear__`, `__ask_toggle__`, `__plan_toggle__`).
- **D59** `/review` and `/workflow` go through an `AgentHost` trait (wired with
  orchestration); `/engine` switches only to native in interactive mode.
- **D60** Custom markdown commands send the rendered template and run a turn for both `/name`
  and `/customcommand name` (C# drops the template for `/name` and never runs a turn for
  `/customcommand`): a deliberate fix of a C# bug, so no cross-check scenario.
- **D61** Cancel drops the turn future when the console Ctrl+C signal or the raw-mode key
  watcher fires; open tool calls are closed afterwards. The unfinished markdown block streams
  as plain text and is replaced by the rendered block when complete.
- **D62** Images live in `ChatMessage.parts`; the image rewrite is in `OpenAiClient`, keyed on
  `lmStudio.vision`, with a vision probe and a resend without images. The Windows clipboard is
  read through PowerShell (no `unsafe`).
- **D63** `orca-crosscheck` (test tooling only) uses `unsafe_code = "deny"` with one audited
  `SetConsoleCtrlHandler(NULL, FALSE)` call so Ctrl+C reaches child processes in PTY
  scenarios. Shipped crates keep `forbid`. Interactive scenarios (95-107) run in a PTY
  (`portable-pty` + `vt100`) and compare screens, requests and session files.
- **D64** `/config` saves from a fresh load plus the profile overlay (profile values are not
  written into config.json); `/profile switch` saves `profiles.active` and restarts with
  `--profile` and `--resume`.
- **D73** Bench runs are kept by id in one state object; changes go out on the C#
  `/api/bench/events` stream (the React client is unchanged); cancelling a run drops its task.
- **D74** Bench times: UK summer time computed by hand, .NET timestamp text and rounding.
- **D75** `results.jsonl` rows keep the C# keys and order; Rust writes `+`/non-ASCII unescaped
  and whole floats as `200.0` (both builds read either form).
- **D76** Each bench run is an in-process Rust session configured from its own `config.json`
  (C# starts a worker process per run).
- **D77** Usage lines (`Slot usage ...`, `Provider usage ...`) go to a log target passed in
  explicitly, not through the global `tracing` subscriber, so each in-process bench run writes
  its own run home's log (where the bench metrics parser reads them).
- **D78** The file log copies the C# name, location and format
  (`<config home>/logs/openorca-{date}.log`, `HH:mm:ss.fff [INF] Category: msg`, `.1`/`.2`
  fallbacks), local time via `chrono`.
- **D79** `Usage` has `reasoning_tokens`; `ChatResponse` has `usage_reported` and `timings`
  (llama.cpp / Strata). Cache-write tokens are 0 (no Anthropic client; see D92).
- **D80** The cross-check compares every scenario's usage log lines (times masked) unless the
  scenario sets `usage_log: false`.
- **D50** Agent model/endpoint selection sits behind `AgentClientProvider` (`default_client`,
  `client_for_model`, `provider_route`, `acquire`/`release`, `note_type`);
  `DefaultClientProvider` has no slots. A named provider's client always sends that
  provider's model (`PinnedModelClient`), as in C#.
- **D51** Each sub-agent tool call runs on a short-lived copy of the Lead's session seeded from
  a shared pipeline; files read, approved scopes, history records and modified files flow back
  to the Lead before it records the spawn call.
- **D52** Sub-agent requests put `model` right after `messages` (as C# does); the main loop keeps
  it last (`model_from_client` request option). `PermissionPrompter` requires `Sync`.
- **D53** The per-request lead mode lives in the orchestrator (`set_lead_request_mode`); the auto
  lead policy applies only when the Lead has the `lead_mode` tool. A hand-written cancel token
  and a task-local spawn depth replace C#'s CancellationToken / AsyncLocal.
- **D54** Agent scenarios set `"leadMode": "hands-on"`; the cross-check masks the sub-agent
  "TOOLS AVAILABLE:" list and numbers random sub-agent ids as `<AGENTn>` in usage lines.
- **D55** Early read-only runs execute only the pre-hook and the tool; permission, validation,
  recording and formatting happen when the loop reaches the call, so history order matches
  call order. An early run whose call is never executed is not recorded (C# may, by timing).
- **D56** Pair voting: a winning alternate's message starts with an empty text part as C# sends
  it (`empty_first_part`); alternates and voters use their own clients. Fake-server replies can
  carry `for_model` and scenarios can set `unordered_requests`.
- **D50a** (orch wiring) `SlotClientProvider` implements `AgentClientProvider`: sub-agents lease
  sticky slots (balanced placement), Haiku agents take none, a waiting agent gets the next free
  slot, nested spawns borrow the spawner's slot. Only openai-compatible named providers get a
  client (`ProviderRoutes`); Anthropic/Ollama agents fall back to the local model with a
  warning (superseded by D92/D93). Named-provider usage lines go to the process log. The web UI republishes agent bars
  on each event rather than streaming agent text live.
- **D81** (`rust-port/rest`) `/benchmark` runs `BenchmarkRunner`'s three scripted prompts per
  model in a temp folder and restores the session afterwards (also on Ctrl+C); the cross-check
  masks the benchmark run folders.
- **D82** `UncensoredGate` is process-wide: the `/uncensored` field goes only to servers that
  read it (or can't be told apart); a 400 `speed_projection_not_supported` retries once without
  it and remembers the server. The web host forwards the one-time notice on the live bus.
  Retired in 0.16.99 with `/uncensored` itself (an old `agent.uncensored` section is ignored).
- **D83** Web UI settings changes go to a shared config copy that the session picks up before
  its next turn (saved like `/config`); project sessions switch profile/mode by being made again
  (`RebuildFn`) on the same conversation, the primary session keeps C#'s 409.
- **D84** ask_user in the browser goes through a `QuestionBroker` (`q0001` ids, pending
  questions in the snapshot, withdrawn on cancel).
- **D85** Sign-in mode ports LoginAuth/AccountStore/SessionStore/LoginThrottle/Totp as
  `orca_webui::login` with pinned hmac 0.12.1, pbkdf2 0.12.2, qrcode 0.14.1 (PNG drawn with
  `image`), sha1 0.10.7.
- **D86** Sessions keep `engine` / `engineSessionId` (C# `ConversationToSession`); `--print`,
  `-c`/`-r` and the REPL carry them so a bridge engine resumes its CLI session.
- **D87** (merge) `NativeOptions` carries the sub-agent host; a project session rebuilt for
  another profile/mode gets the agent tools again, while its agent tabs keep showing the first
  session's orchestrator (C# restarts the worker process, so its tabs restart empty).
- **D88** (user request 2026-11-25) The Rust build is **Abhoth**: binary `abhoth`, product name
  in `orca_core::brand::PRODUCT_NAME` (TUI header, `--version`, a new `--help`, /doctor, /export,
  token and sign-in pages, TOTP issuer, user-facing messages). The system prompt's opening "You
  are OpenOrca," becomes "You are Abhoth," at build time (`brand::self_named`); prompt files on
  disk keep the C# text and hashes. Wire names stay (`X-OpenOrca-*` headers, the bridges' MCP
  server `openorca`, log categories, slot owner labels, User-Agent). The React client is Abhoth
  outright (the C# build is being retired): `public/brand/` holds the Abhoth images under the old
  file names plus `branding.json` (name, optional glow) read by `lib/brand.ts` before the first
  render; brand files and index.html are served `no-cache`. (D150: the images are now
  content-hashed assets under `src/assets/brand`; only `branding.json` stays in `public/brand/`.)
- **D89** State moves to `~/.abhoth`; `ABHOTH_*` env vars win over `OPENORCA_*`. At startup, with
  no home in the environment, `~/.openorca` is copied once (staged then renamed; logs,
  checkpoints and config backups skipped; a `.migrated-from-openorca` marker) and left as is for
  the C# build. Moving the old folder is left to the cutover (CUTOVER.md).
- **D90** The cross-check reads the Rust build's "Abhoth"/"abhoth" as "OpenOrca"/"openorca" in
  every compared string (outputs, requests, files, screens), so the rebrand is not a difference.
  Both builds still get the same `OPENORCA_HOME`.
- **D91** (`rust-port/ghapp`) The GitHub App device flow ports as `orca_webui::git::github_app`
  (+ `github_app_endpoints`), JSON shapes as the React client reads them. The clock is a
  `Clock` trait (tests use `ManualClock`); a finished device flow is forgotten on the next poll a
  minute later (C# runs a one-minute timer). Timestamps without an offset from GitHub are read
  as UTC (C# uses the local offset). `ProjectManager::git_token` is async and asks the service
  (refreshing near expiry), replacing the sync `github_app_token` hook. Config reads
  `ABHOTH_GITHUB_APP_*` then `OPENORCA_GITHUB_APP_*`, and `ABHOTH_GITHUB_URL` / `_API_URL`; the
  setup hint names the `ABHOTH_*` variables.
- **D92** (`rust-port/ghapp`) Anthropic client (`orca_core::client::anthropic`), written against
  the public Messages API (no SDK): `x-api-key`, `anthropic-version: 2023-06-01`, top-level
  `system` blocks, `tool_use` / `tool_result` blocks (a tool's images inside its result,
  consecutive same-role turns merged), automatic `cache_control`, `output_config.effort`, no
  sampling or extra-body fields, the "claude" model-id guard, 32000 default output cap, `/v1`
  stripped from base URLs, as `AnthropicChatClient`. Used for `lmStudio.provider: "anthropic"`
  (the main client routes to it) and named providers of type anthropic. Signed thinking goes
  back (`ChatMessage::reasoning_signature`, not saved in sessions, dropped with the reasoning);
  a turn with several thinking blocks keeps no signature, so its reasoning is not sent. Usage:
  **fix** - `prompt` is input + cache read + cache creation (C#'s adapter reports the uncached
  input only, so its ledger counts Anthropic's uncached input as 0); `Usage` gains
  `cache_creation_tokens` (the ledger's cache write and ` cache_write=N` in the usage line,
  as C# logs it; supersedes the D79 note). `stop_reason` maps to the OpenAI finish reasons.
- **D93** (`rust-port/ghapp`) Ollama client (`orca_core::client::ollama`, OllamaSharp's role):
  `POST /api/chat`, NDJSON streaming, native tools (arguments as objects; Ollama gives calls no
  ids, so they are `call_0`, `call_1`, ...), sampling settings and extra fields named like
  Ollama options under `options`, `num_predict` from the output cap. **Fix**: the provider's
  `contextWindow` goes as `num_ctx` unless the request sets one (C# sends none, so Ollama
  truncated prompts to its small default window). An unknown provider type is refused with
  C#'s message; agents scheduled on it run on the local model as before (D50a).
- **D94** (`rust-port/ghapp`) Tool-call arguments keep the model's number digits (`1.0`, `2.50`,
  `1e3`) where they are re-serialized: the echo into history (`echo_arguments`) and the
  `--print` tool-call record. A small reader (`RawArguments`) keeps each number's source text
  and writes it through serde_json's `RawValue` (the `raw_value` feature, now on); strings and
  key order still go through serde_json. serde_json's `arbitrary_precision` was not used: it
  breaks `#[serde(flatten)]` (`OrcaConfig.extra`) and changes `Number` equality workspace-wide.
  The Anthropic and Ollama clients send arguments as parsed objects (digits normalized; those
  APIs read values). Cross-check scenario 124.
- **D100** (`rust-port/bridge`) Bridge engines run in the REPL through
  `orca_core::engines::EngineHost`, the front-end-neutral part of C# `EngineHost` (switch,
  startup check with native fallback, one CLI process per session, `--resume` of the
  conversation's CLI session, the progress.js bucket, auth listeners); the native loop stays in
  the front end. `engines::session_sink::SessionBridgeSink` is the shared half of
  `EngineEventRenderer` (session state, approvals through the session's rules and prompter, host
  tools); each front end supplies a `BridgeView`. A readiness check that fails outright reads as
  an `Error` readiness with its message (C# lets the exception escape to the command loop).
- **D101** The REPL has no agent footer yet, so a bridge's name goes on the status line after the
  profile (C#: the Lead bar), its progress.js bars on the info row (`[D] label 37%`), and there is
  no thinking indicator during bridge turns (the Rust native loop has none either).
- **D102** Bridge scenarios in the cross-check run `orca-testkit`'s `fake-claude` (`<FAKE_CLAUDE>`
  in config): `--version`, `auth status --json` (`FAKE_CLAUDE_LOGGED_OUT`) and stream-json turns
  scripted by `FAKE_CLAUDE_SCRIPT` (`<CWD>`, `<RESUMED>` filled in). Scenarios 119-122: `--print`,
  REPL turns with the saved engine fields and `/engine`, `-c` resuming the CLI session, the login
  offer.
- **D103** Bridge engines under `--hostui` (and in bench runs, whose config picks the engine):
  the web session (`orca_webui::native`) holds an `EngineHost`; `SetEngine`, the project's
  preferred engine, `engine` / `engineAuth` events, the engine in the snapshot and the Lead bar
  (engine id as slot, `claude-code` as model, the CLI's progress.js bars as `bar:<key>` agents
  of kind `progress`) follow `LiveSessionAdapter`. The agent host's own `agents` events go through
  the same decoration. A CLI that can't run (`✗ message`) and a startup check that falls back to
  native are also published as notices (C# shows them in its console only). A profile/mode
  rebuild keeps the session's engine.
- **D104** Foreground sub-agents ask the Lead's prompter (console or browser) for approvals:
  `AgentSession::set_prompter` shares it through the sub-agent pipeline (C#: one
  `PermissionManager`), one prompt at a time; background agents are still refused.
- **D105** The OpenOrca profile registers `lead_mode` in `agent.leadMode` "auto" when the Lead has
  `spawn_agents` (`ToolWiring`); the cross-check no longer masks the `LEAD MODE (auto)` prompt
  section (scenario 123).
- **D110** `abhoth --desktop` (feature `desktop`, phase 7): wry 0.57.4 + tao 0.37.0 (0.38 needs
  gtk 0.19 while wry's webkit2gtk needs 0.18) + tray-icon 0.26.1 without its GTK default
  (`ksni` on Linux) + rfd 0.18.0. `main()` hands the main thread to the window's event loop; the
  host runs `main_with_args` with `--hostui=127.0.0.1:0` on its own thread and runtime and hands
  back the URL through `hostui::set_desktop_link` (the token is never printed). Single instance:
  `desktop.lock` (`File::try_lock`) in the state home plus a loopback focus listener whose port
  and key are in `desktop.json`. Tray: Show / Quit (double-click shows). Closing the window quits
  (close-to-tray would need a config.json key the C# build doesn't know; later). The folder
  dialog is `POST /api/desktop/pick-folder`, routed only when `WebUiOptions::desktop` is set
  (`/api/info` then says `desktop: true` and the folder picker shows a button). Links leaving the
  app open in the system browser. WebView2 data lives in `<home>/webview`. A second binary,
  `abhoth-desktop` (Windows GUI subsystem, no console), is the shortcut target. CI builds and
  unit-tests the feature on Windows only.
- **D111** The text tool-call parser also takes `args` for the arguments (bare JSON and tagged
  calls). qwen3.8-27b (Pi-tuned) answers with `{"name": "bash", "args": {...}}` as plain text
  now and then; C# treats that as the final answer and ends the turn (seen in the live smoke on
  both builds). Fixing it in Rust rather than copying it; no cross-check scenario sends `args`.
- **D112** grep compiles patterns with fancy-regex 0.20.2: lookahead/lookbehind and
  backreferences work as in .NET; patterns without them run on the regex crate as before. A line
  that hits the backtracking limit counts as no match.
- **D120** (parity sweep) The cross-check compares config-home files a scenario names
  (`compare_home`, e.g. `memory/`) and applies `file_masks` (`[regex, replacement]`) to them and
  to the work files; work file contents are normalised like the rest (paths, D90 product name).
  Planted work files are dated 10.5 minutes back (was 10), so "10m ago" holds however fast a
  binary starts.
- **D121** The agent tools register as C# does on Windows: `report_progress`, `spawn_agents`,
  `spawn_agent` (the plugin's source files in NTFS order); it shows in the tools array and the
  AVAILABLE TOOLS lines (strict scenarios 213-215).
- **D122** The first of several calls in a response keeps its raw argument text in the record only
  when C# would start it early (`agent.earlyReadOnlyTools` on, native tools, `IsEarlyEligible`).
- **D123** write_file errors use .NET's text for a refused path ("Access to the path '...' is
  denied.", `io_message_for`) and drop Rust's "(os error N)" suffix.
- **D124** REPL: once a tool has run in a turn, the model's text is collected and rendered once at
  the end (C# `SummaryBuffer` / `RenderFinalSummary`); `AgentObserver::on_wrap_up` clears it when
  the final summary is requested or replaces it with the standing wrap-up. Before this the
  wrap-up and the summary both streamed, on one line.
- **D125** `/model` (and the picker) sets `AgentSession::primary_model_override`, sent as the
  request model from the next request on (C# sends `lmStudio.models[0]` with every request).
  `/init` writes its template with CRLF on Windows (the C# raw string keeps the CRLF of its
  source file).
- **D126** The planner phase and sub-agents started by slash commands (`/review`, `/workflow`,
  `/agent`) share the Lead's files read / scopes and hand their tool calls, modified files and
  mutations back right away (`seed_sub_agents` / `take_sub_agent_work`), so `--print` lists the
  planner's calls as C# does. Named-provider usage lines log under the orchestrator's category
  (`AgentOrchestrator`), as C# builds those clients with its logger.
- **D127** C# REPL bugs not reproduced, kept out of the cross-check (unit/e2e tested in Rust):
  custom markdown commands answer "Unknown command" in C# (`CommandHandler` has no
  `CustomCommand` case; Rust runs them); `/memory <unknown>` crashes C# (unescaped `[...]` in the
  usage markup; Rust prints the usage); `/retry` in C# drops the last prompt and still sends
  `lmStudio.models[0]` without usage logging (Rust resends the prompt to the next model and names
  it in the request).
- **D128** `--print -r <id>` leaves the session file as it was even with `session.autoSave` on (as
  C#); the REPL saves it back with `parentSessionId`, `engine` and `engineSessionId` kept
  (scenarios 230, 231).
- **D106** Agent badges (`AgentBadge.DecorateMarkup`) in markdown prose, tool-result previews
  and the attached-notes line: `render::agent_badge` with a process-wide "known letter" check
  wired to the orchestrator in `wire_agents`. The mention scan is hand-written (Rust's regex
  has no lookbehind) with the same rule: `Agent [A-KM-Z]` not inside a word. `/agents` with no
  single running agent opens the arrow-key picker (`AgentCommands.Pick`: running first, newest
  first, "← back"); its rows carry progress, activity and elapsed time as in C#.
- **D107** The REPL footer (`AgentPanelLayout` / `AgentPanelRenderer`): the Lead bar (from 14
  rows), a bridge's progress.js bars under it, then a bar per running or just-finished agent,
  repainted by a thread every 250 ms and at once on agent events, changed rows only; the panel
  is shared state so that thread can resize the reserved rows. This replaces D101 (bars on the
  info row). Not ported: bar selection (↓ / Ctrl+G, the agent view) and its key hints. A
  streamed reply's live tail is erased row by row instead of with `ESC[J`, which would also
  wipe the bars; the footer does not grow while a tail is on screen (as C#).
- **D108** End-to-end coverage: scenario 235 shows a foreground sub-agent's approval prompt in
  the terminal on both builds (C# prompts too; `spawn_agent` itself needs approval in both, so
  the scenario always-approves it). Bridges under `--hostui` are covered by a Rust integration
  test (`hostui_bridge_e2e`: the real `abhoth --hostui` with a temp home, `SetEngine` over the
  hub, one turn played by fake-claude), as the cross-check does not drive the web host.
- **D113** Desktop close-to-tray (user decision 2026-11-25): closing the window hides it to the
  tray by default; the host, sessions and agents keep running. Tray Show, a tray double-click, a
  second launch, or (macOS) the Dock icon bring it back; tray Quit exits. `desktop.closeToTray`
  (bool, default true; Rust-only `DesktopConfig`, written to config.json only when it differs
  from the default, so a C# config stays byte-identical after a Rust save; a C# save drops it)
  switches back to quit-on-close. It is read from config.json at each close, so the settings
  page's change applies at once. Without a tray icon (none built, e.g. no StatusNotifier host on
  Linux) closing quits. The settings schema has a "Desktop" section with it, so `/config` and the
  web settings show it. No first-hide balloon: tray-icon 0.26 has no notification API and
  `Shell_NotifyIcon` directly would need `unsafe`.
- **D114** The desktop feature builds and unit-tests in CI on ubuntu-latest, macos-latest and
  windows-latest (job `rust-desktop`). Ubuntu packages: `libwebkit2gtk-4.1-dev` (wry),
  `libgtk-3-dev` and `libdbus-1-dev` (tao, which has its `dbus` default), `libwayland-dev` (rfd's
  Wayland backend), `pkg-config`. No appindicator (the tray is ksni over zbus) and no `libxdo`
  (muda without default features). On Linux the web view is built into tao's default GTK box
  (`build_gtk`), so it works on Wayland and follows the window's size; `build` on a raw handle is
  X11-only. Checked locally only by a Linux `cargo check` of a scratch crate with the same
  wry/tao/tray-icon code and a stub pkg-config; orca-cli itself needs a Linux C toolchain
  (aws-lc-sys), and macOS needs the Apple SDK (objc2-exception-helper).
- **D115** Windows installer: a per-user MSI from WiX v5 (`dotnet tool install --global wix
  --version 5.0.2`, no admin), `installer/abhoth.wxs` + `installer/build.ps1`. It installs
  `abhoth.exe` and `abhoth-desktop.exe` to `%LOCALAPPDATA%\Programs\Abhoth`, a Start-menu
  shortcut "Abhoth" to `abhoth-desktop.exe` with the mascot icon, and adds the folder to the
  user PATH unless `ADDTOPATH=0`. Uninstall from Settings > Apps or `msiexec /x`; upgrades
  replace older versions (MajorUpgrade, fixed UpgradeCode); the state home is not touched. No
  dialogs (msiexec's progress only). Chosen over Inno Setup because WiX installs as a .NET tool
  without admin and builds the same way in CI; pinned to 5.0.2 (newer majors add the Open
  Source Maintenance Fee terms, which need checking before an upgrade). The
  workflow `abhoth-installer.yml` (tag `abhoth-v*` or by hand) builds it and uploads the MSI
  and its SHA-256 as an artifact. Not signed. **Retired by D136** (the MSI, `installer/` and the
  workflow are gone).
- **D130** Abhoth no longer reads files outside `rust/` at build time, so the same tree builds
  in openorca and in the split abhoth repo. `orca-webui/build.rs` finds the client's `dist`
  (`../../client/dist` in the abhoth layout, then `../../../src/OpenOrca.WebUi/client/dist`;
  `ABHOTH_CLIENT_DIST` overrides) and hands it to rust-embed through its
  `interpolate-folder-path` feature. The six bridge fixtures are copied from the C# tests to
  `crates/orca-core/tests/data/engines`.
- **D131** (user decision) Abhoth moves to its own private repo `abhoth` at cutover, with
  history: `tools/split-abhoth-repo.sh` runs git-filter-repo, mapping `rust/` to the root and
  `src/OpenOrca.WebUi/client/` to `client/`, and checks the layout, the Anthropic key prefix across all history
  and the build. The repo is created and pushed by the user at cutover (CUTOVER.md step 1).
- **D132** Linux build checks for the port's branches: the main CI runs only for `main`, so a
  Windows-only crossterm call on `feature/rust-port` reached the Linux web image unnoticed. The
  workflow `rust-port-linux.yml` runs clippy and the tests on ubuntu for `feature/rust-port` and
  `rust-port/**`, and `tools/linux-check.sh` runs `cargo check --workspace --all-targets` in WSL
  (rustup per-user, its own target dir) before a merge or deploy. It caught the bug above.
- **D133** The `~/.openorca` copy (D89) also runs when `~/.abhoth` holds nothing but `logs`:
  `abhoth-desktop` opened its file log before migrating, and the `version_flag` test ran
  `abhoth --version` with the default home, so the user's `~/.abhoth` already had a `logs`
  folder and the migration would have been skipped. `abhoth-desktop` now migrates first, that
  test uses a temp home, and a logs-only home gets the copy and keeps its logs.
- **D134** `abhoth router` (crate `orca-router`) replaces LiteLLM and qfn-lb on DeepThought,
  reusing orca-core's slot claim types. Its own decisions are logged as D-R1.. in
  `ROUTER.md` section 10; it ships as a separate small image (`deploy/router`).
- **D135** The web host ignores a closed stdout/stderr: its startup lines and the per-event
  activity lines go through `say!` / `say_err!` (write, ignore the error) instead of
  `println!`, which panics on a broken pipe. A harness that read only the URL line and dropped
  the pipe killed the host at its next activity line (seen on the CI runners); the tests drain
  stdout now too.
- **D136** (user decision) Velopack replaces the MSI (D115). CI's `package` job (ci.yml, on the
  self-hosted Linux runners) cross-builds the Windows exes with cargo-xwin and packs a Windows
  Setup.exe and a Linux AppImage with `vpk` (pinned, 1.2.161); on an `abhoth-v*` tag it first
  downloads the previous release from GitHub (`vpk download github`) so the new one carries a
  delta package, and publishes the Release with the feed files (`releases.<channel>.json`,
  full/delta `.nupkg`). The repo is public, so the apps read the feed without a token.
  `orca-cli` uses the Velopack Rust SDK (`velopack` =1.2.161, desktop feature only; module
  `updater`): both exes call `VelopackApp::run` first (the install/update hooks put
  `%LOCALAPPDATA%\Abhoth\current` on the user PATH through PowerShell, keeping REG_EXPAND_SZ;
  the uninstall hook takes it off; each hook exits at once). The desktop app applies an update
  downloaded earlier at start; the console exe never restarts itself. A background thread
  checks GitHub Releases at start and every 6 hours, downloads a newer release and adds
  "Update available: restart into <version>" to the tray menu, which stops the host and hands
  over to Velopack's updater. Outside a Velopack install it is all a no-op.
- **D137** (user decision) The Start-menu shortcut starts the desktop app in its install folder
  (`%LOCALAPPDATA%\Abhoth\current`), which used to open that folder as a project. A launch whose
  working folder is inside the install root (`desktop::start_folder`) now opens the last opened
  project instead, or the user's home folder when there is none. `ProjectStore` keeps the last
  opened folder in `last-project` next to projects.json, written on every `add` (the folder a
  session starts in, or one added in the UI), and offers it only while it is listed and exists.
  A launch from any other folder is unchanged.
  Per user (D140 accounts): `last-project.json` keeps one entry per opener (`""` = no user,
  the folder a session starts in; else the user id) with a sequence number. Adding a project
  records it for its owner, and the client posts `/api/projects/{pid}/opened` whenever a tab
  becomes active, recording it for the signed-in user. The desktop app takes the newest entry
  of the user it signs in as (the first admin) and the owner-less one. The single-folder
  `last-project` of 0.16.2-0.16.4 is read as the oldest owner-less entry.
- **D109** User-visible "openorca" text reads Abhoth (`brand::PRODUCT_NAME` / `BINARY_NAME`):
  the `--hostui-set-password` usage line, the requester names of profile switches (TUI, web UI,
  bench runner), the slot request labels (`Abhoth lead`, `Abhoth A: <label>`), the file log's
  "--- Abhoth log opened" header, the web git stash message, the "can't close the primary
  project" error, the bench suite text for the native engine, and the web client's notices
  (`brandName()`). The cross-check masks Abhoth as OpenOrca, so these still compare with C#.
  Kept, for compatibility or because they name the C# project: `OPENORCA_*` variables, the
  `~/.openorca` home and its migration marker, `X-OpenOrca-*` headers, cookie / token names
  and localStorage keys, the in-page event and preview message names (`openorca:files`,
  `openorca-preview`) and the Monaco theme id, the bridges' MCP server name `openorca`
  (CUTOVER step 6), the tool profile id and engine alias `openorca`, the `OpenOrca.*` log
  categories, the log file names (`openorca-<date>.log`, read by the bench runner and C#
  tools), the `openorca-prompt` stamps and generated prompt header (hashes shared with C#),
  progress.js bucket names and temp folders, HTTP user agents (not shown to people), the bench
  mirror `openorca.git` and the suite text about past OpenOrca commits (the repository's name),
  and the demo client's reply (it describes the
  C# solution).
- **D109a** Cross-check: a scenario's `stderr_last` moves `[stderr] ` lines to the end of every
  compared text. C#'s bash tool reads stdout and stderr on separate async readers, so its
  stderr line sometimes lands before cmd's banner; Rust's order is stable. Set on 08-bash,
  63-pi-bash and 233-bash-errors (the scenarios whose commands write to stderr).
- **D116** Fresh install: `--hostui` and `--desktop` start without a model (C# and the REPL /
  `--print` still refuse with "no model configured"). The web sessions get a client with no
  default model (`client_from_config_or_unset`, `wire_host_client`); a native turn without a
  model publishes an error notice ("No model is configured yet. Open Settings, LLM Server ...")
  and ends with outcome `error`. Before each turn, a session without a model looks at its own
  settings and, if they still name none, at config.json's `lmStudio` (the settings page without
  a project writes only the file); once a model is named, `NativeOptions::client_factory` makes
  the client again from that config, so the user needn't restart. Sub-agents wired at start
  keep the startup config until the next start. The desktop app shows a native error box
  (`rfd::MessageDialog`) for anything that stops it: lock, window, web view, a host that fails
  to start or stops on its own (its error, sent by the host thread as `HostStopped`).
- **D117** `abhoth.exe` and `abhoth-desktop.exe` carry `assets/abhoth/icons/abhoth.ico` and
  version info (product "Abhoth", version from Cargo): `crates/orca-cli/build.rs` writes an .rc
  and compiles it with embed-resource 3.0.12, a build dependency only on Windows hosts, and
  only when the target is Windows too. Linux builds don't compile it (checked with
  `tools/linux-check.sh` in WSL).
- **D140** (user decision 2026-11-25) Web UI accounts. They replace the URL-token mode and the
  single sign-in account (D85).
  - **Storage.** `orca_webui::login` keeps users, sessions, API keys, recovery codes and an
    audit table in SQLite at `<home>/abhoth.db`. It uses rusqlite 0.43.0 (bundled) with WAL,
    and migrations numbered by `PRAGMA user_version`; a newer schema is refused.
  - **Passwords and secrets.** Passwords are Argon2id (argon2 0.5.3, m=19 MiB, t=2, p=1), 12 to
    1024 characters with no composition rules. Session cookies, API keys and recovery codes are
    stored as SHA-256 hashes; they are high-entropy, so no salt is needed.
  - **Sessions.** Sessions live on the server: HttpOnly, SameSite=Lax cookies, `__Host-` and
    Secure over HTTPS. They end after 12 hours idle or 7 days. A half-signed-in session (2FA
    pending) lasts 5 minutes.
  - **Requests and brakes.** Cookie requests that change state need the CSRF header
    (`X-OpenOrca-CSRF`) and an Origin from this site; websockets need that Origin too. A
    cross-site Origin is refused on any request. `LoginThrottle` brakes sign-in, the setup
    code, 2FA codes and password confirmations. Unknown users get the same work and the same
    answer as a wrong password. Every comparison is constant-time or done on hashes.
  - **First run.** With no users, pages redirect to `/setup` and the API answers 403 with
    `setup: true`. Setup needs the setup code, which is the launch token. A plain
    `--hostui=0.0.0.0` would otherwise give the server to the first visitor. The launch URL
    stores the code in an HttpOnly cookie, so the printed URL and the desktop window go straight
    to the form. Creation is a single `INSERT ... WHERE NOT EXISTS (SELECT 1 FROM users)`, so
    two concurrent setups can't both win. Headless setups use `abhoth admin create` or
    `ABHOTH_ADMIN_USER` with `ABHOTH_ADMIN_PASSWORD_FILE`. `abhoth admin
    reset-password|reset-2fa|list` manage users. `--hostui-set-password` and
    `--hostui-reset-2fa` map onto these commands.
  - **The launch token.** It used to be the only credential. On a local server it now stands for
    the first active admin: the printed URL turns into a session cookie and leaves the address
    bar, and `X-OpenOrca-Token` still works for scripts. With `--hostui-login` (exposed) the
    token only opens the setup, and plain HTTP is refused except from this machine.
  - **Desktop.** The window loads the per-launch token and gets a session marked `desktop`.
    That session lasts while the process that made it runs, and the next desktop start drops
    older ones. Loopback grants nothing by itself, because behind the Docker proxy every request
    is loopback.
  - **Migration.** While the database has no users, `webui/account.json` (D85) is imported as
    the first admin, with its PBKDF2 hash and TOTP. The hash is re-hashed with Argon2id at the
    next sign-in, and the file is left alone for the rollback.
  - **Ownership.** `projects.json` entries gain an optional `owner` (user id). An owner-less
    entry (the primary project, bench tabs, everything from before D140) belongs to the admins
    and keeps its old id. A user's project id hashes the owner in, so two users opening one
    folder get two sessions.
  - **Enforcement.** One middleware checks `/api/projects/{pid}/...` against the owner and
    answers 404 for someone else's project. The hub checks each method's project and sends a
    project's events only to connections allowed to see it; a connection is resumed only by the
    same user and session, and is closed when its session, password, rights or account change.
    Clone jobs belong to their starter. Users who aren't admins browse and open folders only in
    the projects locations, never in the state home; symlinks are resolved first.
  - **Admin only.** Global and per-project settings (both write config.json), the bench, the
    shared GitHub App sign-in, profile save/delete/switch, the desktop folder dialog, and
    `/api/admin/*`.
  - **Per-session tool state.** Agent tools that kept process-wide state now keep it per web
    session (`ToolScope`): background processes (`orca_tools_shell::all_tools_in`), the task
    list and Pi jobs. One user's agent can't list, read or stop another's. Sub-agents share
    their Lead's registry and so its scope. The CLI and REPL keep the process-wide state
    (C# parity).
  - **Limit, documented in the README.** Users are not separated from the OS: agents and the
    terminal run as the server's user.
- **D141** The agent loop's log lines match C#'s: category, wording and level, so
  `bench/run.py report` and the parity analysis read Rust logs with no special cases (the
  2026-11-25 parity bench counted 0 requests for Rust: `requests` counts a C#-only line).
  `agent::log_lines` holds the C# categories as `tracing` targets: `AgentLoopRunner` (with
  the `StreamingResponseProcessor` and `ToolCallDispatcher` lines, which C# writes under the
  loop's logger), `ToolCallExecutor`, and `Program` for the tool pipeline (C# builds
  `ToolExecutionPipeline`'s logger from `Program`'s). Counts are .NET's (UTF-16 lengths,
  `True`/`False`, `F1` seconds, 200/500/300-character previews).
  - **Inventory** (50 C# runs of the parity bench; C# log calls in `AgentLoopRunner`,
    `ToolCallExecutor`, `ToolExecutionPipeline`, `ToolCallDispatcher`,
    `StreamingResponseProcessor`, `ConversationCompactor`, `ToolCallParser`,
    `ErrorRecoveryHandler`, `MaxTokensNegotiator`, `AgentOrchestrator`):

    | C# line kind (real logs: 54 kinds) | Rust before | now |
    |---|---|---|
    | `=== Agent loop iteration i/n ===`, `Injecting task reminder`, `Conversation has N messages`, `Native tool calling: True, tool count: N`, `Starting streaming request to LLM...`, `First token received`, `Native FunctionCallContent received: name (id: ...)`, `Streaming complete: N tokens, ...`, `Native function calls: N`, `Executing N native / text-parsed tool call(s)` | missing | added |
    | `Parsed function calls from text`, `No tool calls found ...`, `Last N chars`, `Skipping code-block nudge`, `Skipping forced verification`, `Final message already contains a wrap-up`, `Verification complete — requesting final summary`, `No tool calls — ending agent loop`, `Captured next-prompt suggestion` | missing | added |
    | `Program: ExecuteToolAsync called`, `Tool resolved`, `Tool X completed: isError=`, `[WRN] Tool X error:`, `Pi profile: registered ...` | missing | added |
    | `ToolCallExecutor: Preparing tool`, `Tool X returned N chars in Ns`, `Added tool result message` | missing | added |
    | `ReplLoop: Single-prompt JSON mode`, `LmStudioClientFactory: Creating LM Studio client` | missing | added |
    | `MaxTokens already set to N — skipping negotiation` | reworded | C# wording |
    | context and compaction lines, usage lines, slot lease / Strata notes, Lead mode, Pi bash, prompt template, probe failures, nudge triggers, early runs (16 kinds) | present | C# categories now (`AgentLoopRunner`, `Program`, `PromptManager`, `Slots`, `ToolCallExecutor`) |
    | plugin / tool / command registration (7 kinds) | n/a | not ported: Rust links its tools in; no plugins or command registry to log |
    | `  [role] contents: TextContent, ...` (one line per message per request) | missing | not ported: it names .NET content types Rust does not have; the count line stays |

    So 54 kinds, 37 missing; 29 added, 8 left out (above), 1 reworded. From the source only
    (paths the bench never hit), also added or brought to C#'s wording: `requesting
    verification before finishing`, `Verification response had no tool calls`, `Nudging model
    (attempt n)`, `Truncated tool call detected`, `Summary truncated`, `Delegated work ...`,
    the doom-loop pair (`ToolCallExecutor: Doom loop detected: ...` and `Doom loop detected for
    tool '...'`), `Tool X has failed N times with same error — warning appended / forcing stop`,
    `Force-breaking agent loop`, `Injecting user message to redirect model`, `Blocked tool`,
    `Injected tool results as user message`, `Attached N image(s)`, the `<think>` tag lines,
    `Text-parsed tool call`, `Stuck probing:`, `Extending iteration budget`, `Iteration budget N
    reached without progress`, `No tokens received from LLM — empty response`, `Native tool
    call(s) have empty args`, `Conversation ended on N tool call(s) without results`,
    `Reasoning cap:`, `Thinking runaway:`, `Stream died mid-response`, `Streaming idle timeout`,
    the native-tools retry pair, `Iteration-exhaustion summary request failed`, `Unknown tool
    requested`, `argument validation failed`, `Permission denied for tool`, `Tool X timed out
    after Ns`, `Adaptive reasoning: no thinking`, and `Sub-agent #n type iteration i/n`
    (analyze.py's sub-agent turns).
  - **Not added** (the behaviour itself is not ported, or differs): the non-streaming fallback
    and raw error-probe lines, parameter alias / inference, checkpoint failures, sequential
    dependency and same-file queueing (Rust runs a round's calls in order), streaming-tool
    lines, `Generation cancelled by user`, `HTTP error communicating with LLM server` / `Error
    in agent loop iteration` (Rust returns the error to the caller), the `<next-prompt` capture
    warning, and the pipeline's missing-argument and directory-restriction warnings.
  - Rust-only lines and the compactor's keep their module categories (`compactor`,
    `orchestrator`, ...); the bench patterns for those match on wording only. A fizzbuzz run
    of each build now differs only in C#'s plugin-loading lines. Tests: `crates/orca-cli/tests/event_log.rs`
    runs turns against the fake server with the file log layer and counts each kind with the
    bench's own patterns.
- **D142** (user decision 2026-11-25) The desktop app needs no setup screen. When `abhoth-desktop`
  starts and `abhoth.db` has no users, it makes a local admin named after the OS user
  (`USERNAME`/`USER`, cut down to the username characters, else `admin`) with **no password**
  (`password_hash` empty; `User::local_only`). The creation is the same atomic insert as the
  setup, so a restart makes nothing new. An imported `account.json` (D140) or an
  `ABHOTH_ADMIN_USER` admin comes first, and then there is nothing to make. `--hostui` (Docker,
  servers) never does this and still shows the setup.
  - **Signing in.** This account signs in only through the desktop's per-launch token.
    Password sign-in and 2FA refuse it, with the same answer and the same hashing work as for an
    unknown user. The Account page lets it set a first password without a current one.
  - **Exposed servers.** If the same home is later served with `--hostui-login`, a home whose
    only users have no password counts as not set up. Pages redirect to `/setup`, the API answers
    403, and the launch token opens nothing. The setup screen names the local admin
    (`setupUser`) and sets its password, with the setup code as usual, instead of making a
    second admin. `abhoth admin reset-password <name>` does the same from the command line.
- **D143** (user requests 2026-11-25) Settings in tabs, and the desktop app's own title bar.
  - **Tabs.** The settings dialog groups the server's settings by topic, from one list of tabs
    with visibility rules (`client/src/features/settings/settingsTabs.ts`): General (Session,
    default profile), Models (LLM Server, Context), Agent & tools (Permissions), Images (Image
    Generation), Desktop, then Account (everyone) and Users (admins). The server settings tabs
    are admin-only, as the server already enforces; a section the client doesn't know lands in
    Advanced, so a new schema section never disappears. The account menu's Account and Users
    rows open their tab (the D140 dialogs became the tabs' panes). One search covers all tabs and
    labels each match with its tab; `#settings/<tab>` in the URL opens and names the tab; the
    tab list follows the ARIA tabs pattern (arrows, Home/End) and is a dropdown at phone width.
    Settings still save one at a time, so "unsaved" only marks a typed value not yet committed
    (a tab dot, a count, a question before closing).
  - **Title bar.** On Windows the window is frameless (`with_decorations(false)` plus tao's
    undecorated shadow, which keeps WS_CAPTION/WS_THICKFRAME: DWM shadow, Windows 11 rounded
    corners, Aero Snap with Win+arrows and edge drags, native resizing on the left, right and
    bottom; tao fits a maximised window to the monitor's work area, taskbar included). The page
    draws the bar (mascot, app and project name, minimise, maximise/restore, close) only when
    the desktop bridge says the window is frameless; it stays clickable over dialogs. Close
    does what the OS close button does (to the tray with `desktop.closeToTray`). The top edge
    and corners resize from a thin strip in the bar (`drag_resize_window`), because the webview
    covers the frame there. Double-click is counted in the page: the drag's move loop eats the
    first click's release, so the browser's dblclick is unreliable.
  - **IPC.** `crates/orca-cli/src/desktop_chrome.rs`: the bridge (`window.abhothDesktop`) is
    injected into the app origin's top frame only, keeps a per-launch nonce in a closure and
    posts JSON commands over wry IPC; the handler checks the sender's origin and the nonce and
    accepts a fixed command list. The HTML preview's sandboxed frame has an opaque origin and
    no bridge.
  - **"Use system title bar"** (`desktop.systemTitleBar`, default off) switches at once (the
    page tells the window after saving it) and is re-read on each page load.
  - **Not done.** The Windows 11 snap-layouts flyout on hovering maximise: it needs
    `WM_NCHITTEST` to answer `HTMAXBUTTON` on the top-level window, but the mouse over the button
    is in WebView2's child window, so the parent never sees the hit test. The workarounds (a
    native overlay window over the button, or faking Win+Z) are fragile; Win+Z and edge snapping
    work. Linux and macOS keep the OS title bar (frameless there is untested); the bridge is
    still there and the setting has no effect.
- **D144** (user request 2026-11-25) One title row in the desktop app, Chrome/VS Code style. In
  the frameless window the app's header is the title row: mascot, project tabs, "+", a drag
  space, connection, settings, account, then minimise / maximise / close. Presses on empty space
  move the window like CSS `app-region: drag` (`client/src/lib/titleRow.ts`: the hit test walks
  from the pressed element up to the row and refuses anything clickable, `data-no-drag`, or a
  dialog in a portal); a second press there maximises or restores. The row always keeps a drag
  space (`DRAG_MIN`, 48 px) and the window buttons: the tabs scroll and the other buttons fold into
  the menu first. The top-edge resize strip stays. The "Abhoth · project" text is gone (the
  active tab names the project); the window's own title (taskbar, Alt+Tab) is set over IPC
  (`title`, control characters dropped, 200 characters at most). The separate bar remains for
  pages without the header (sign-in, setup); with the system title bar, and in a browser, the
  header is as before.
- **D145** (user decisions 2026-11-25) `abhoth router` becomes the inference control plane:
  design in [`ROUTER-CONFIG.md`](ROUTER-CONFIG.md), nothing built yet. One TOML file (servers →
  cards by GPU UUID → engines with command-template lifecycles → layouts → routes) replaces
  LiteLLM, qfn-lb, pig-slots and DeepThought's layout tooling (`layoutctl.py`, `profiles.json`,
  the profiles API, `ondemand.py`, `gateway.json`) in one cutover, with an importer, plans
  (dry runs), an observe-mode trial and a rollback that relies on a 30-day legacy state mirror.
  Hosts are driven over a forced-command SSH key whose root-owned allowlist the router cannot
  change; cold models follow a per-route policy (reject/fallback by default, on-demand only for
  authenticated chat requests, so a health probe can never switch a GPU); cloud and chained
  router upstreams get per-user/per-key budgets; Responses-in, chat ⇄ Anthropic, tool-call
  normalisation and reasoning mapping are adapter chains with a golden corpus; only admins
  (D140) see and edit the config. Supersedes ROUTER.md's WON'T items for switching, cloud
  providers, budgets and the admin UI. About 41 agent-days (cutover set about 32).
- **D147** (user decision 2026-11-26) "Clone from GitHub" without a GitHub App: each Abhoth user's
  own GitHub credentials. The shared GitHub App sign-in (admin-only since D140) stays as an
  option for admins.
  - **Sources, in order** (`orca_webui::git::github_user`): a token the user pasted for this
    session (memory only); a token they saved, or got with "Sign in with GitHub"; then, only in
    the desktop app or a local `--hostui` and only for admins, this machine's own sign-ins:
    `gh auth token`, then `git credential fill` for github.com (Git Credential Manager or any
    helper); otherwise anonymous (public repositories). Each candidate is checked with
    `GET /user`; one GitHub refuses (401) is skipped with a note, one that can't be checked
    (offline) is used. The UI shows the source ("Using your GitHub CLI sign-in as @login"), lists
    the token's repositories (`GET /user/repos`, owner, collaborator and organization member),
    and takes owner/repo by name (the only way in when anonymous).
  - **Machine credentials** are read only when the web UI is reachable from this machine alone:
    the desktop window, or a `--hostui` bound to loopback, not `--hostui-login` and with no
    trusted proxy (`machine_credentials_allowed`). Elsewhere `gh` and git's helpers are never
    run for it, and an anonymous clone gets `-c credential.helper=` so the server's own
    sign-ins don't leak to users.
  - **Storage.** Nothing from the machine is stored. A saved token (opt-in checkbox) or a
    device-flow token goes to `<state>/github-user-tokens.json`, one entry per user id, mode
    600, written atomically; on Windows each token is sealed with DPAPI (current user), elsewhere
    the file permissions are the protection (no keyring on a headless server). The one audited
    `unsafe` block for DPAPI is `git/secret_box.rs`; orca-webui's `unsafe_code` is `deny` (not
    `forbid`) for it, as orca-crosscheck does.
  - **Projects** cloned this way store the link `@github-user:<uid>` in `project-tokens.json`,
    not a token; fetch, pull and push resolve it at run time to that user's credentials (machine
    sources only if that user is an admin). Tokens reach git only through the token-file
    credential helper (`TokenFile`), never the URL, arguments or `.git/config`; git's output is
    scrubbed.
  - **Device flow** (`github.oauthClientId` in config.json, or `ABHOTH_GITHUB_OAUTH_CLIENT_ID`;
    `DEFAULT_OAUTH_CLIENT_ID` ships the Abhoth OAuth app's client ID): `POST
    /login/device/code` with scope `repo read:org`, polling `/login/oauth/access_token` at
    GitHub's interval (slow_down respected). A flow belongs to the user who started it. With no
    client ID the button is hidden and `/device` answers 400.
  - **API**: `/api/github/user` (status), `/token` (POST `{token, save}`, DELETE forgets),
    `/recheck`, `/device`, `/device/{flow}`, `/repos`, `/branches`, `/clone`; open to every
    signed-in user, scoped to the caller.
  - **Tests**: `tests/github_user_clone.rs` (fake github.com with `git http-backend`, a fake
    `gh` and a fake credential helper): the source order and fall-through, a private clone and
    fetch with the gh token, no machine reads on a non-local server, per-user isolation of
    pasted, saved and device-flow tokens, and no token in responses, the audit log, git URLs,
    `.git/config` or the project token file.
- **D148** (user decision 2026-11-26) **One image, one container**: "for ease we'd suggest users
  do a single docker, so we should do the same." The root `Dockerfile` builds `abhoth` (web UI,
  router, supervisor) and `docker-compose.yml` runs it as one service.
  - **One process, not an init:** `abhoth --hostui ... --with-router "<router flags>"
    --with-supervisor <config>` (`orca_cli::together`). The router and the supervisor run the
    same code as `abhoth router` / `abhoth supervisor run`, each on its own OS thread and tokio
    runtime, so agent work on the web UI's runtime cannot starve the gateway, and each keeps its
    own ports and config. A part that stops with a non-zero code (bad config, port in use,
    panic) exits the process with that code, so the restart policy restarts all three; a restart
    of one is a restart of all (accepted; replaced by self-healing parts, below). With `--hostui`, SIGTERM now stops the process
    cleanly (the web UI only listened for Ctrl-C), after the other parts have had up to 10 s.
    `abhoth supervisor run|check` is new (feature `supervisor`, on by default).
  - **Self-healing parts** (user request 2026-11-26, after a supervisor that could not read a
    secret crash-looped the whole container): a failed router or supervisor (startup error,
    error or stop later on, panic) is restarted in the process with exponential backoff (1 s,
    doubling, 60 s cap, reset after 5 minutes up), each run on a fresh runtime that is shut down
    before the next (so its listeners are closed and the ports can be bound again). It never
    takes the web UI or the other part down, and it is retried for good rather than exiting
    after N failures: a container restart fixes neither a missing secret nor a port someone
    else holds, and would take the web UI down with it. The web UI stopping still exits the
    process. Status: `GET /api/parts` and `parts` in `/api/info` (admins); the health check
    stays strict (unhealthy while a part is down; nothing restarts the container on that). The
    router's calendar is now re-installable (it was a set-once global, so a restarted router
    would have failed to start). Panics unwind (no `panic = "abort"` profile).
  - **The image:** tini as PID 1 (reaps orphaned tool processes); `/data/web`, `/data/router`,
    `/data/supervisor`, `/data/projects` (one `/data` volume is enough) and read-only `/run/secrets`; `ROUTER_ARGS`,
    `SUPERVISOR_CONFIG`, `ABHOTH_SUPERVISOR_URL` (the Glance feed, defaulted when the supervisor
    is on), `STATE_DIR` (the web state, `/state` in the old image) in the shared
    `deploy/docker/entrypoint.sh`; a health check over every part that is on
    (`deploy/abhoth/healthcheck.sh`); `FEATURES=claude-engine` kept. hostd stays on the host
    (root, fans and clocks); the container reaches its socket through a `/run/abhoth` mount.
  - **The separate images stay** (`deploy/docker`, `deploy/router`, the `abhoth-supervisor`
    binary) for split setups.
  - **CI:** the `image` job builds the image on a GitHub-hosted runner (the self-hosted ones have
    no Docker), checks it starts healthy and that a failing part stops the container. Releases
    do not push images yet; the proposal is a tag-only step pushing `ghcr.io/<owner>/abhoth:<version>`
    with the job's `GITHUB_TOKEN` (`packages: write`).
- **D149** (user request 2026-11-26) **Router mode**: "a lot of settings make sense when using
  LM Studio or similar, but when using a router, that's managed differently … even better if
  there is router autodiscovery." Design and the per-setting table in
  [`docs/design/ROUTER-MODE.md`](docs/design/ROUTER-MODE.md).
  - **Connection** (`lmStudio.connection`: `"router"`, or absent / `"server"`, the default;
    written only when set, so existing configs are byte-identical): in router mode the router
    supplies the chosen model's context window, vision, tool calling and sampling defaults
    (`orca_core::router_mode`), and client-side backups, pair mode, slots, the LM Studio /
    Ollama window probes, the `max_tokens` negotiation (it sends real chats) and inference
    profiles are off. Applied over config.json like a profile, never saved (overlay `router`).
  - **Router:** `GET /.well-known/abhoth-router` (identify; unauthenticated, no secrets),
    `GET /v1/abhoth/models` (per-model metadata for this caller, Claude availability, the cards
    when visible), mDNS `_abhoth-router._tcp` (`--mdns auto|on|off`, `--name`, `--key-url`;
    `mdns-sd` 0.21.7, no default features). Both paths are in `probe_safety.rs`'s sweep: no
    method on any listener can switch.
  - **App:** Settings → Models → Connection (find routers on the LAN, check a URL, "Use router
    mode" when the configured URL is a router, the default model picker, the router's models
    and capabilities); the rows the router owns are left out (schema `routerMode`). Admin
    endpoints `/api/settings/connection[/identify|/discover|/models|/use]`.
  - **On the real network** (2026-11-26): the router in the single Docker container with host
    networking on TrueNAS SCALE advertises fine beside the host's own mDNS responder (both bind
    5353 with address reuse); a Windows PC on the same LAN finds it within the 2.5 s browse, on
    its LAN address (the Docker bridge addresses are ranked last), verified by its
    identification document. No fallback was needed; a pasted URL works where multicast does not.
- **D150** (user request 2026-11-26) **Mascot moods**: "could we use them on responses based on
  the outcome?" Design and the table in [`docs/design/MOODS.md`](docs/design/MOODS.md).
  - Six faces (happy, sad, angry, surprised, wink, sleepy) at the end of each response, beside
    "working…" and in the empty chat; branding spots keep the neutral mascot. A setting (the
    Moods checkbox) turns them off.
  - The mood comes from structured turn state only: `turnEnd` gains an optional `reason`
    (`orca_core::live::reasons`, from the typed error: HTTP 401/403/429/402, no model, engine
    unavailable or failed, iteration limit), plus the turn's denied permissions and notice levels.
  - Cache busting: the brand images are Vite-hashed assets (`/assets/abhoth-…-<hash>`), so the
    OpenOrca build's cached orca at `/brand/mascot-256.webp` can no longer show.
- **D151** (user request 2026-11-26) **The router's own admin pages**: "you might run the router
  without abhoth on the server, so it should have its own webui — but that should be accessible
  if you are connected to the router and have admin." Design in
  [`docs/design/ROUTER-ADMIN.md`](docs/design/ROUTER-ADMIN.md).
  - **Where:** `http://<router>:8010/admin/` (the gateway's port), the client's second Vite
    bundle (`client/dist-router`, checked in like `dist`) embedded in the router; relative URLs,
    so it works behind any proxy prefix. Needs `--control router.toml`; with
    `control.enabled = false` an admin-only plane (editing, keys, sign-in; no switching).
  - **Auth:** router admin keys in `router.db` (hash only; `abhoth router admin-key
    create|list|revoke`), or a web-server admin's key; sign-in gives an HttpOnly SameSite=Strict
    session cookie (Secure over HTTPS, 8 h / 2 h idle) with a CSRF header for changes; 10 failed
    sign-ins per address per 15 min; audited, keys never logged. Bearer keys, the signed acting
    user and loopback still work; loopback with forwarding headers is no longer admin.
  - **Forms:** `router.toml` servers, cards, engines (profiles = lanes), layouts as edits applied
    with `toml_edit` (comments kept) and checked by the router; `router.json` model list,
    upstreams, Claude block, slots, checked with the router's loader, backed up, written
    atomically, audited and hot reloaded. Diff and problems shown before every save; an invalid
    file is never written; nothing switches. The raw editors stay under Advanced.
  - **App:** in router mode with an admin key, Settings → Models → Connection shows "Router
    admin" (the pages in a dialog through the app's server, which adds the key; or "Open in
    browser"). The built-in router's Router config tab has the same forms.
- **D152** (user request 2026-11-26) **The router inventory**: servers → cards → engines allowed
  per kind of model (llm, tts, stt, image, music, embedding), an engine catalog, models with a
  primary engine and the servers that hold their files, a guided setup, Hugging Face search and
  downloads, and the router picking the card. Follow-up: capability-driven engines (catalog,
  probe, overrides, `inherits`), engine lists computed with reasons. Design in
  [`docs/design/ROUTER-INVENTORY.md`](docs/design/ROUTER-INVENTORY.md).
  - **Config:** `servers.x.model_dir`, `cards.x.engines`, `engines.x.caps`, `models.x.{kind,
    primary, prefer, allow, deny, format, arch, quant, servers, context, size_gib, licence,
    source}`, `[hf]`, `[inventory]`. Old files load unchanged; start-up migrates in place
    (toml_edit, backup, checked, atomic), placement identical.
  - **Placement:** `control::inventory::place` per card: files on the server, card allows the
    engine for the kind, VRAM fit, primary first; routes with `layout_from = "auto"` get per-card
    picks (`OnDemandModel.per_card`); a route `pick` is a pin; all guards unchanged.
  - **Folder browsing** (0.16.16; the 0.16.15 tag failed CI): builtins `list-dir` / `path-stat` / `mkdir` (control::browse),
    `inventory/browse|stat|mkdir` admin routes (501 `enabled: false` when a strict host lacks
    them), `servers.x.browse_roots`, a `PathField` + `FolderBrowser` in the client for the model
    folder, model files and the download folder (`StartReq.dir`).
  - **Hugging Face:** router-side API calls; downloads on the server through its executor
    (`download` / `download-status` builtins: `.part` + Range resume, SHA-256, cancel), token in a
    secret file sent on stdin only; a finished download marks the model present on the server.
  - **UI:** an Inventory tab in both the app's Router config and `/admin/` (servers & cards with
    GPU detection, engines with capability pages and forks, models with computed engines and
    reasons, Hugging Face add, downloads); phone width.
- **D153** (user request 2026-11-26) **Media engines under the router**: "the comfyui models and
  other models - and relevant engines, should be managed by abhoth". The router starts, stops and
  routes image, video, speech, transcription and music engines (ComfyUI, Chatterbox, whisper,
  Kokoro, Stable Audio) on GPU **and CPU cards**, built from **engine packages** (a JSON manifest
  with install methods: compose, docker, pip, binary, git, existing) with a metadata-only store
  and a wizard; **bridges** (headless `abhoth bridge`, dialling the router) add servers such as
  the PC and truenas.local. Plan, decisions and phases in
  [`docs/design/ROUTER-MEDIA-PLAN.md`](docs/design/ROUTER-MEDIA-PLAN.md).
  - **Phase 1 (0.16.17), inventory only:** the `video` kind; component models (`role` = the
    ComfyUI folder: diffusion, text_encoder, vae, lora…, `needs`, `aliases`); `servers.x.comfy_root`;
    CPU cards (`device = "cpu"`, `cores`, `ram_gib`, fit against RAM, never in a switch); the
    `cpu-info` builtin and CPU detection; the `external` driver (an engine started outside the
    router: probed, never started, stopped or observed); catalog `comfyui`, `chatterbox`, more
    whisper and sa3 formats; read-only media probes (ComfyUI `/queue` first, then
    `/system_stats` and `/models/<folder>`; SA3 `/health`; `x-abhoth-no-switch`, every 10 min);
    presence per server and "needs met"; component downloads go flat into their ComfyUI folder.
    The observe loop only asks an engine about cards it has a port on.
  - **0.16.22 (fixes):** the Card form is device-aware: a CPU card shows cores, a RAM budget,
    reserve and pinned CPUs, never asks for a GPU UUID, is never managed or switchable, and never
    appears in layouts; the cards list, Overview tiles and Find GPUs show CPU cards as CPUs. The
    `gpus-visible` ready check leaves CPU cards out (0.16.17 waited the whole ready timeout at
    start-up). Find GPUs on a server without nvidia-smi still offers its CPU.
  - **Phase 3 (0.16.27), the media routes:** `/v1/audio/speech`, `/v1/audio/transcriptions`
    (a Wyoming client in the router), `/v1/audio/music` (waiting or a job, sticky to its server),
    `/v1/images/*` (to the shim) and `/comfyui/*` with its WebSocket, on `:8010`; placement over
    every card listing the kind, DeepThought before bridges, failover with a 30 s cool-off, so
    speech falls back to truenas.local through the bridge tunnel. `engines.x.media_api` names an
    engine's surface. Saving `router.toml` now also refreshes the bridges' base config.
  - **Phase 4 (0.16.29), images in the router:** `/v1/images/generations` and `/edits` render on
    the ComfyUI engines (recipes from `needs` by role plus `models.x.recipe`; 1 MP buckets; FIFO
    wait for an idle ComfyUI with the files; one retry per other ComfyUI; edits by upload);
    `/compat/image-api/health`; `/comfyui/prompt` checks a workflow's model files against probes.
- **D160** (user decisions 2026-11-29) **Shared sessions and the Android app**: "the phone sees
  the same sessions the user has in the desktop app and the web UI"; the web UI host is the
  session hub; router only on the phone. Design in
  [`docs/design/SESSION-SYNC.md`](docs/design/SESSION-SYNC.md).
  - **Hub** (`orca-webui` `synced.rs`): per-user synced sessions (memory and disk), the device
    link (`/api/synced/link`, a key only), list, pending items, one session, an SSE stream, and
    relays (answer, approve, prompt, cancel) delivered back to the device that runs the agent;
    same user only, audited without content.
  - **Device sign-in:** the public SSO client `abhoth-device` (PKCE, loopback redirects only) and
    `POST /api/oauth/device-token` → a device key (kind `device`, the owner's rights, revocable in
    Account > API keys and, for admins, Service keys > Devices). An API key's `/api/auth/state`
    says signed in.
  - **Desktop** (`sync_client.rs`): Settings > Shared sessions, on by default in router mode with
    the router's `keyUrl` as the hub; uploads every project session and delivers relayed answers.
  - **Web UI:** the Shared sessions page (header button with a waiting badge, `#shared`).
  - **Phone** (`mobile/`, Tauri 2, its own workspace): the hub's own client through a local proxy
    that adds the device key; connect page, update check; APK built in `android.yml`.
  - **Phone layout** (2026-11-29, `SESSION-SYNC.md` 5.1): bottom bar (Chat, Shared, Voice, Media,
    Sothoth), back button through the history, system bars from the Android side; push to talk
    and talk mode over the router's speech to text and text to speech; media kept on the phone,
    fullscreen with share and save to the gallery; offline page and revoked-key sign-out; the
    router's model and media API for key holders at `/api/router/v1` (`router_user.rs`).
  - **Notifications** (user decisions 2026-11-29, `SESSION-SYNC.md` 6): FCM HTTP v1 from the
    hub, data-only `{kind, id, session, title, device}` with generic titles; off until the
    service account's JSON is at `$ABHOTH_FCM_CREDENTIALS`; phones register with their device
    key; Migo Bridge changes waiting on a desktop join the pending items (kind `config`) and are
    approved from the phone; key requests notify admins. A signed release APK (the user's
    release key, in GitHub secrets) on every release.
- **D161** (user request 2026-12-01) **Remote tabs: connect a tab to a session on the server**:
  "if I set up a project on the web UI of the server, I should be able to add that project on my
  desktop app; when I type into it, users of the website see my prompt, and the other way round."
  Design in [`docs/design/SESSION-SYNC.md`](docs/design/SESSION-SYNC.md) section 7.
  - **Desktop** (`orca-webui` `remote.rs`): the [+] tab's "On `<server>`" lists the projects of
    the server the app is signed in to (Settings > Shared sessions: its hub and key); Connect adds
    a tab (`remote-<hub hash>-<id>`, kept in `<state>/remote-tabs.json`). Hub calls for it go to
    the server's own `/hub/ws` over one link per server, with the key; the server's events come
    back under the tab's id; the tab's file, git and attachment requests are passed to the
    server's `/api/projects/<id>/…`. Closing the tab only disconnects it.
  - **One session, many viewers:** the session runs on the server; every browser and desktop
    attached gets the history on join and every event live (the hub already broadcast a project's
    events to all its connections). Prompts from anyone queue in arrival order; a prompt says
    where it came from (`source` `web`, `desktop`, `phone`), shown as "from the …".
  - **Restarts:** the link resumes within the server's grace period; after a server restart the
    tab reloads its snapshot, and a call made while the server is down waits up to 90 s.
  - **Not in a remote tab:** the terminal and the HTML preview (they are the server's).
