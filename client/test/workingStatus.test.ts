// The chat's working line: the server's phase events in the session store, and the text the
// row shows for each (label, time, tokens, sub-agents). Plain node; nothing bundled.
import { test } from "node:test";
import assert from "node:assert/strict";
import { sessionStore, type LiveAgent, type LiveEvent, type LiveSnapshot } from "../src/store/session.ts";
import { formatElapsed, formatTokens, runningSubAgents, workingText } from "../src/lib/workingStatus.ts";
import { phaseFromItems } from "../src/lib/moods.ts";

const snapshot = (extra: Partial<LiveSnapshot> = {}): LiveSnapshot => ({
  workingDirectory: "C:/p", mode: "headless", busy: false, queued: 0, lastSeq: 10,
  history: [], currentTurn: [], agents: { agents: [] }, pendingPermissions: [], ...extra,
});
const T0 = Date.parse("2026-12-10T10:00:00Z");
const at = (ms: number) => new Date(T0 + ms).toISOString();
let seq = 10;
const ev = (type: string, ms: number, data: unknown = {}): LiveEvent => ({ seq: ++seq, type, at: at(ms), data } as LiveEvent);
const phase = (key: string | null, label: string, ms: number) => ev("phase", ms, { phase: key, label });

test("each phase event replaces the last and starts its own clock", () => {
  const s = sessionStore("ws-phases");
  s.getState().loadSnapshot(snapshot());
  s.getState().applyEvents([ev("turnStart", 0), phase("sending", "Sending to qwen", 10)]);
  assert.deepEqual(s.getState().phase, { phase: "sending", label: "Sending to qwen", since: T0 + 10, tokens: null });
  s.getState().applyEvents([phase("loading", "Loading flash onto card A", 300)]);
  assert.equal(s.getState().phase?.label, "Loading flash onto card A");
  assert.equal(s.getState().phase?.since, T0 + 300);
  // Between steps the server sends a phase without a key.
  s.getState().applyEvents([phase(null, "Working", 900)]);
  assert.deepEqual(s.getState().phase, { phase: null, label: "Working", since: T0 + 900, tokens: null });
});

test("streamed chunks are counted in the phase they belong to", () => {
  const s = sessionStore("ws-tokens");
  s.getState().loadSnapshot(snapshot());
  s.getState().applyEvents([
    ev("turnStart", 0), phase("thinking", "Thinking", 100),
    ev("thinkingDelta", 110, { text: "a" }), ev("thinkingDelta", 120, { text: "b" }),
    // A reply chunk is not a thinking token.
    ev("assistantDelta", 130, { text: "x" }),
  ]);
  assert.equal(s.getState().phase?.tokens, 2);
  s.getState().applyEvents([phase("writing", "Writing the reply", 200), ev("assistantDelta", 210, { text: "y" })]);
  assert.equal(s.getState().phase?.tokens, 1);
  // A tool phase streams nothing: no count.
  s.getState().applyEvents([phase("runningTool", "Running bash · ls", 300), ev("assistantDelta", 310, { text: "z" })]);
  assert.equal(s.getState().phase?.tokens, null);
});

test("the phase goes with the turn", () => {
  const s = sessionStore("ws-end");
  s.getState().loadSnapshot(snapshot());
  s.getState().applyEvents([ev("turnStart", 0), phase("writing", "Writing the reply", 10), ev("turnEnd", 500, { reason: "completed" })]);
  assert.equal(s.getState().phase, null);
  s.getState().applyEvents([ev("turnStart", 600), phase("readingPrompt", "Reading the prompt (48k tokens)", 610), ev("busy", 700, { busy: false, queued: 0 })]);
  assert.equal(s.getState().phase, null);
  // A new turn starts without the last one's phase.
  s.getState().applyEvents([phase("thinking", "Thinking", 800), ev("turnStart", 900)]);
  assert.equal(s.getState().phase, null);
});

test("a tab opened mid-turn picks the phase up from the replay, without a token count", () => {
  const s = sessionStore("ws-snapshot");
  s.getState().loadSnapshot(snapshot({
    busy: true,
    currentTurn: [ev("turnStart", 0), phase("thinking", "Thinking", 100), ev("thinkingDelta", 110, { text: "merged text of many chunks" })],
  }));
  assert.deepEqual(s.getState().phase, { phase: "thinking", label: "Thinking", since: T0 + 100, tokens: null });
  // An idle session's replay leaves none.
  s.getState().loadSnapshot(snapshot({ busy: false, currentTurn: [phase("thinking", "Thinking", 100)] }));
  assert.equal(s.getState().phase, null);
});

test("the line shows label, time, tokens and rate", () => {
  const base = { busy: true, fallback: "Working", now: T0 + 12_300 };
  assert.equal(workingText({ ...base, busy: false }), "");
  assert.equal(
    workingText({ ...base, phase: { phase: "loading", label: "Loading flash onto card A", since: T0, tokens: null } }),
    "Loading flash onto card A · 12.3s",
  );
  // The engine reading a long prompt (prefill): the server's words, timed, no token count.
  assert.equal(
    workingText({ ...base, phase: { phase: "readingPrompt", label: "Reading the prompt (48k tokens)", since: T0 + 300, tokens: null } }),
    "Reading the prompt (48k tokens) · 12.0s",
  );
  assert.equal(
    workingText({ ...base, phase: { phase: "thinking", label: "Thinking", since: T0 + 2_300, tokens: 600 } }),
    "Thinking · 10.0s · ~600 tokens · 60.0 tok/s",
  );
  assert.equal(
    workingText({ ...base, phase: { phase: "runningTool", label: "Running bash · cargo test", since: T0 - 60_000, tokens: null }, subAgents: 2 }),
    "Running bash · cargo test · 1m 12s · 2 sub-agents",
  );
  // A question or permission prompt is what the turn waits on, whatever the phase.
  assert.equal(workingText({ ...base, pending: 1, phase: { phase: "runningTool", label: "Running ask_user", since: T0, tokens: null } }), "Waiting for your answer");
});

test("without phases the line says what the transcript shows, timed from the turn's start", () => {
  const items = [
    { kind: "user" as const, key: 1, text: "go" },
    { kind: "tool" as const, key: 2, name: "bash", args: "{}", done: false },
  ];
  const fallback = phaseFromItems(items as any);
  assert.equal(fallback, "Running bash");
  assert.equal(workingText({ busy: true, fallback, turnStartedAt: T0, now: T0 + 4_200 }), "Running bash · 4.2s");
  assert.equal(workingText({ busy: true, fallback: "Working", now: T0 }), "Working");
  // A finished tool is not running.
  assert.equal(phaseFromItems([{ ...items[1], done: true }] as never), "Working");
});

test("times, counts and sub-agents", () => {
  assert.equal(formatElapsed(0), "0.0s");
  assert.equal(formatElapsed(59_940), "59.9s");
  assert.equal(formatElapsed(65_000), "1m 05s");
  assert.equal(formatTokens(null, 1000), "");
  assert.equal(formatTokens(0, 1000), "");
  assert.equal(formatTokens(1, 100), " · ~1 token");
  assert.equal(formatTokens(30, 2000), " · ~30 tokens · 15.0 tok/s");
  const agent = (o: Partial<LiveAgent>): LiveAgent => ({ id: "a", letter: "A", label: "x", type: "explore", status: "running", isLead: false, ...o });
  assert.equal(runningSubAgents([agent({ isLead: true }), agent({}), agent({ status: "pending" }), agent({ status: "completed" }), agent({ type: "progress" })]), 2);
});
