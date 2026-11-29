# Graceful restarts

Sothoth (the router) and the web UI share one container on DeepThought. Deploys and config
restarts used to kill the requests in flight, and for 10–30 s nothing answered. Clients took
that as fatal and ended the agent's turn with
`Error: request to http://…:8010/v1/chat/completions failed: error sending request for url …`.
Restarts are now meant to go unnoticed. Two halves make that work: the client rides out a
restart, and the server drains before it stops.

## 1. The client rides it out (`orca_core::client::reconnect`)

`OpenAiClient`, used by the desktop app, the web UI host and the CLI, sends a request again for
up to **90 s** (`ClientSettings::reconnect_window`, `reconnect::DEFAULT_WINDOW`) when the
failure means the server isn't there right now:

- the request could not be sent or got no answer: connection refused or reset, DNS, a connect
  timeout, "error sending request", a connection closed before the answer;
- a **502/503/504 that is not the API server's own JSON error**: a proxy in front of a server
  that is down. A JSON body with `error` or `detail` (Sothoth's "card reserved", a model
  loading) comes from a server that is up, and is passed on as before;
- a stream that broke **before anything of the reply arrived**.

Backoff is 0.5 s, 1 s, 2 s, 4 s, then 5 s. The UI shows a quiet info line ("Model server not
answering (Sothoth restarting?) — retrying for up to 90 s…", repeated about every 30 s), not an
error. Once the window is over, the turn ends with `ChatError::Unreachable`: "The model server
at host:port has not answered for 90 s: it is restarting or down. Send the prompt again once it
is back." Its `turnEnd` reason is `unreachable`. The raw reqwest text is only the last-error
detail.

Not retried: timeouts while waiting for an answer (the model may still be generating), auth,
rate limits, and other HTTP errors. A slot copy (`direct`) has no window; it fails over to
another copy at once, as before.

### A stream that dies mid-reply (the agent loop, `agent::turn`)

**Choice: discard and ask again.** The partial reply is taken back from the UI
(`AgentObserver::on_retract`, which sends the live event `assistantRetract {assistant,
thinking}` in UTF-16 units; the replay buffer and the web client cut the same text). The same
request is then sent again from the same conversation state, at once, and the client waits for
the server as above. Nothing of the partial reply was ever added to the conversation, so no
text is doubled. This happens up to 3 times per turn without a healthy stream in between;
after that the earlier rules apply.

Continuing from the partial text (assistant prefill) was rejected. OpenAI-compatible servers
handle a trailing assistant message differently, and a cut can land inside a tool call's
arguments.

**Tool calls never run twice.** A call only runs once its reply is complete, and a broken
reply is never executed. One exception is kept from before: a broken *text-mode* reply that
already holds a complete `<tool_call>` runs that call and is not asked again. Early read-only
runs (`agent.earlyReadOnlyTools`) of a broken reply are aborted, and they have no side effects
anyway. A request after a tool ran carries the tool's result, so retrying it re-runs nothing.

### Media tools

`generate_image`, `edit_image`, `speak`, `transcribe`, `make_music` and `make_video` call
`reconnect::send_media`. It retries only a request that **never reached** the server
(connection refused, DNS, connect timeout), or a 502–504 page from a proxy. A request that may
have reached the engine is not sent again: a second render job would run. A multipart upload
(`edit_image`, `transcribe`) cannot be copied, so it is sent once.

## 2. The server drains (`orca_router::drain`, `orca_webui::drain`)

On SIGTERM (`docker stop`, a deploy, `app.update`), with `ABHOTH_DRAIN_SECONDS` (default 120):

1. **Web UI:** no new turn starts. A prompt is refused with "Abhoth is restarting for an
   update…", and a queued one is not started. The turns already running get until the limit,
   minus 30 s, to finish, and Sothoth still serves them meanwhile.
2. **Sothoth:** stops accepting. The listeners close, so new connections are refused and
   clients retry until the next process answers. Requests and streams in flight run to their
   end. The admin event streams end, and their pages reconnect. Sothoth then stops, at the
   limit at the latest.
3. A web UI turn still running at the limit is told "Abhoth restarted for an update while this
   turn ran, so it was stopped. Send "continue" once it is back." Then the process exits.

Standalone `abhoth-router` / `abhoth-sothoth` does step 2 on SIGTERM or Ctrl-C.

**Docker must allow for it.** The compose service needs `stop_grace_period` of at least the
limit plus a margin (`150s` on DeepThought). Otherwise Docker sends SIGKILL after its default
10 s. `docker stop` by hand: `docker stop -t 150 …`. The deploy scripts' template is
`onedocker/DEPLOY-TEMPLATE.md` on DeepThought.

## 3. Fewer restarts (hot reload)

Already live: `router.json` (watcher, SIGHUP, `POST /admin/reload`), router-created API keys
(SQLite, per request), Abhoth keys (cached up to 60 s), and avatars.

New: hand edits to the control config (`sothoth.toml` / `router.toml`) are read again within
2 s (`reload::watch_control`), as admin saves already were. Each newly loaded revision reapplies
the overlay. The overlay now reads the config as last loaded instead of the start-up copy, so
these take effect without a restart:

- cloud providers and routes;
- standing engines, media engines and bridges after a hand edit (an admin save already did
  this).

These still need a restart:

| Area | Why |
|---|---|
| listeners and ports: gateway, lb, slots, profiles, Wyoming; mDNS | rebinding sockets |
| `control.enabled` | the control plane is wired once at start |
| `[access]`: `require_keys`, `anonymous_lan`, accounts URL/token, SSO | `Access` is built once; making it swappable is medium work |
| new on-demand models (`restartNeeded` on the inventory) | the on-demand pick and the orchestrator keep the start-up config |
| layouts, cards, engine args used for switching | the orchestrator's config; it must only change between switches |
| servers and hosts | host and wake wiring |
| reconcile interval, guards, calendar on/off | read once (cheap to medium to change) |

Restarts are still safe: the client retries and the server drains.

## Tests

- `crates/orca-cli/tests/graceful_restart.rs`: a fake Sothoth (a TCP proxy) that refuses
  connections for 20 s; one that restarts mid-stream; one that stays down. They check that the
  turn completes, that the tool ran once with its one result sent back, that no text shows
  twice, and that a server that stays down ends the turn with a clear error.
- `crates/orca-cli/tests/stream_guards.rs`: a broken stream is asked again (three times, then
  the earlier rule), including one that broke after reasoning only.
- `crates/orca-router/tests/drain.rs` (unix): SIGTERM refuses new connections, finishes the
  stream in flight and exits; a stream longer than the limit is cut at the limit.
- `orca_core::live` (`assistantRetract` in the replay buffer) and `client/test/session.test.ts`
  (the reducer).
