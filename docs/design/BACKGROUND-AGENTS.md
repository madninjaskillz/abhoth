# Background agents (0.17.12)

Agents that run while the agent that started them (the Lead, or a sub-lead such as the Art Lead)
goes on talking to the user, and that talk to it while they work. Before this, `spawn_agent`
blocked its caller's turn until the agent replied, and an agent's only way to reach its caller was
its final reply.

Code: `crates/orca-core/src/orchestration/background.rs` (the state, the inbox, the waker),
`crates/orca-tools-agent/src/background.rs` (the tools), `orchestrator.rs` (the hooks in the run
loop), `agent/turn.rs` (the Lead's inbox), `orca-webui/src/native.rs` (waking the Lead),
`orca-cli/src/agent_host.rs` (the agent tabs). Tests: `orca-tools-agent/tests/background_agents.rs`,
`orca-core/tests/background_agents.rs`, `orca-cli/tests/agent_host.rs`.

## 1. Tools

For an agent that starts others (the Lead, and any agent below the spawn depth limit):

| Tool | What it does |
| --- | --- |
| `start_agent(task, agent_type?, label?, model?, to?)` | Same arguments as `spawn_agent`. Returns at once with the agent's letter; the agent gets its own tab and bar. `to` resumes a finished agent of yours in the background. |
| `message_agent(to, text)` | Delivered at the agent's next step boundary ("[Message from the Lead while you work]"). A finished agent is resumed with it. If it is waiting on a question, the message answers it. |
| `answer_agent(to, answer)` | Answers the agent's open question; it goes on at once. |
| `check_agents()` | Each of your agents: running / ? waiting on an answer (with the question) / done / failed, progress, last update, model. Also hands over the inbox. |
| `wait_for_agents(letters?, timeout_seconds?)` | Optional blocking: returns when they have all finished, a question arrives, or the timeout (default 300 s, max 1800 s). |
| `stop_agent(to)` | Stops it and every agent it started. No report follows. |

For a background agent only (never offered to the Lead or to a `spawn_agent` agent):

| Tool | What it does |
| --- | --- |
| `tell_lead(text)` | A note for its caller. Never blocks, never wakes it. |
| `ask_lead(question, timeout_seconds?)` | Pauses until its caller answers (default 15 min, max 1 h). On timeout it is told to go on with its best judgement; stopping it cancels the wait. Its bar and tab show "? waiting for Lead" (or "? waiting for Agent A"). |
| `report_progress` | As before, and its caller also gets the latest figure (coalesced: one per agent). |

`spawn_agent` stays for quick lookups whose answer the caller needs before it can go on, for
sub-leads and in the other Lead modes. **The Team mode Lead has no blocking spawn tools** (since
0.17.16): `spawn_agent`, `spawn_agents` and the Pi profile's `subagent` are left out of its tool
list with either tool profile, so it is never stuck waiting while the user talks to it. It starts
every agent with `start_agent` (`to` for a follow-up to a finished agent), and a quick lookup is
`start_agent` then `wait_for_agents`. A call to one of them anyway (from history after a mode
switch) does not run: it fails with an error pointing to `start_agent` and `wait_for_agents`
(`policies::check_lead_mode`). Its agents keep them. Tests: `orca-core/tests/lead_policies.rs`
(`team_lead_*`, `other_lead_modes_keep_the_spawn_tools`).

**Advertising.** The Lead gets the six caller tools in Team mode (`agent.leadMode = "team"`, with
either tool profile: the Pi profile too since 0.17.13), or
when named in `tools.extraTools`, a tool set or extended tools; the default tool list (C# parity)
is unchanged. A background agent gets `tell_lead`/`ask_lead`, and the caller tools while below
`agent.maxSpawnDepth` and they are enabled for the session.

## 2. The inbox

Every caller has an inbox: questions, notes, progress, and final reports from its background
agents. It is handed over as one compact block at the next step boundary:

```
[Agent inbox: news from your background agents]
- Agent B (Palette) asks: warm or cool? (answer with answer_agent)
- Agent C (Sprites): the tileset is 16 px, not 32
- Agent C (Sprites) progress: 60% (writing)
- Agent D (Docs) finished (completed):
  <its report, up to 6000 characters>
```

- **The Lead**: at the start of its next turn the block goes before the user's message (marked
  `[User message]`), and between its steps it arrives as a message of its own. The chat's history
  hides it; the user sees their own words.
- **A sub-lead** (a background agent that started others) gets it between its steps, and when it
  ends its reply while its agents still run it waits for them (the idle sub-lead), waking at a
  question or a report (at most 12 wakes).
- Notes about agents the user messaged directly (5) go in the same block, so the web UI's Lead
  now hears of them too.
- A question answered (by its caller or by the user) leaves the inbox.

## 3. Waking the idle Lead

When a background agent asks a question or finishes and the Lead is idle, the Lead takes a short
turn by itself. In the chat it shows as a dashed chip, "Lead (woken by Agent B's question)",
not as the user's message; the Lead gets the inbox and "[Lead woken by Agent B's question. The
user did not write this; …]" telling it to answer what it can, ask the user what only they can
decide, and start no new work.

- **Debounce**: arrivals within 3 s make one wake ("Agents B, C and D").
- **Never mid-turn**: while a turn runs (the user's or a wake), news waits; the end of the turn
  checks again.
- **No cap**: every question or report wakes the Lead, however many wake turns it has taken
  since the user's last message (removed in 0.17.24; it was 6). A sub-lead's idle waits are
  bounded only by its step budget (it was 12).
- Notes and progress never wake it; questions and reports do. A stop by the user or by the Lead
  wakes no one.
- Web UI only (`native.rs`, the `wake` prompt source). The terminal REPL has no wake: its Lead
  gets the inbox with the user's next message.

## 4. Nesting

Any depth up to the spawn depth limit. Each agent's news goes to its caller: the Pixel Artist
asks the Art Lead; the Art Lead answers, or asks its own caller with `ask_lead`, up to the Lead,
which answers or asks the user. Each level's inbox and wake rules apply. An agent may address
only the agents it started (and theirs, below). If a caller has finished, its agents' news goes
to the nearest caller still running, else the Lead ("via Agent A").

## 5. Direct chat

The user types in an agent's tab: it is a message (delivered at its next step, or resuming a
finished agent), or the answer while it waits on a question (the tab shows the question above its
input box, "Answer Agent B's question…"). The agent's caller gets a note in its inbox ("the user
answered its question directly in its tab: …"). Stopping it from its tab tells its caller too.

## 6. Lifetime, slots, sessions

- **Stopping the Lead's turn** (Esc, the stop button) leaves background agents running; only
  their tab's Stop, `stop_agent` (by their caller), or the process ending stops them.
- **Time limit**: time spent waiting on an answer, on its agents or idle is not counted against
  an agent's time limit.
- **Slots**: background agents lease their lane through the same slot provider as spawned agents
  (per-model lanes, 0.17.11), and show "waiting for slot" until one is free. A nested agent runs
  in its caller's spawner scope: with no free lane of its model it shares its caller's lane, as a
  nested spawn does, so sub-leads waiting on their agents can't hold every lane.
- **Rebuilt sessions** (a mode or model switch makes the session again): the new orchestrator
  adopts the earlier one's background agents (`continue_from`): news for the Lead is forwarded to
  the new session's Lead (and wakes it), the inbox moves over, and the new tools can address the
  earlier agents.
- **Approvals**: in the web UI a background agent's approvals come to the browser as usual;
  elsewhere background agents run non-interactively.

## 7. Team mode

The Lead's prompt (`prompts/team/lead.md`) now says: start members with `start_agent`, tell the
user who is on what, and end the turn; answer questions with `answer_agent`, asking the user
when it needs them; send fixes with `message_agent`. The Art Lead and Music Lead start their
artists with `start_agent` and pass questions they can't answer up with `ask_lead`.
