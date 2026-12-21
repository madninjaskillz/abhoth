// The agent strip's view toggle, the tab model and a sub-agent's transcript as chat items
// (agentTabs.ts has only type imports, so plain node runs it).
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  AUTO_CLOSE_KEY, VIEW_KEY, applyDelta, applyEntry, autoClosable, buildTabs, canStop, fromWire, isBusy, loadAutoClose, loadView,
  openTabs, saveAutoClose, saveView, selectedTab, statusLabel, tabFill, faint, DONE_FILL_ALPHA, FILL_ALPHA, tabState, transcriptItems, waitingLabel, watchTabs,
  type AgentEntry, type AgentTranscriptWire, type ViewStorage,
} from "../src/features/agents/agentTabs.ts";

const memory = (): ViewStorage & { data: Map<string, string> } => {
  const data = new Map<string, string>();
  return { data, getItem: (k) => data.get(k) ?? null, setItem: (k, v) => void data.set(k, v) };
};
const throwing: ViewStorage = {
  getItem: () => { throw new Error("blocked"); },
  setItem: () => { throw new Error("blocked"); },
};

test("the view defaults to bars and remembers tabs", () => {
  const s = memory();
  assert.equal(loadView(s), "bars");
  saveView("tabs", s);
  assert.equal(s.data.get(VIEW_KEY), "tabs");
  assert.equal(loadView(s), "tabs");
  saveView("bars", s);
  assert.equal(loadView(s), "bars");
  s.data.set(VIEW_KEY, "garbage");
  assert.equal(loadView(s), "bars");
});

test("blocked storage falls back to bars and never throws", () => {
  assert.equal(loadView(throwing), "bars");
  assert.doesNotThrow(() => saveView("tabs", throwing));
  assert.equal(loadView(null), "bars");
});

const agent = (id: string, letter: string, status: string, extra: Record<string, unknown> = {}) => ({
  id, letter, label: `task ${letter}`, type: "general", status, isLead: false, ...extra,
});
const lead = { id: "lead", letter: "L", label: "Lead", type: "main", status: "idle", isLead: true };

test("tabs: Lead first, one per helper, with compact states", () => {
  const tabs = buildTabs([agent("a1", "A", "running", { progress: 0.42 }), lead, agent("b1", "B", "completed"),
    agent("c1", "C", "failed"), agent("d1", "D", "pending"), agent("e1", "E", "running")], true);
  assert.deepEqual(tabs.map((t) => t.id), ["lead", "a1", "b1", "c1", "d1", "e1"]);
  // By letter, whatever order the bars list them in (running first), so tabs don't jump.
  assert.deepEqual(buildTabs([agent("b1", "B", "running"), lead, agent("a1", "A", "completed")], false).map((t) => t.id), ["lead", "a1", "b1"]);
  assert.equal(tabs[0].state, "running");
  assert.equal(tabs[0].label, "Lead");
  assert.equal(tabs[1].pct, 42);
  assert.deepEqual(tabs.slice(1).map((t) => t.state), ["running", "done", "failed", "waiting", "running"]);
  assert.equal(tabs[5].pct, null);
  assert.equal(buildTabs([lead], false)[0].state, "idle");
});

test("tabs carry their agent's model: served, else asked for; the Lead falls back to the session's", () => {
  const tabs = buildTabs(
    [
      lead,
      agent("a1", "A", "running", { model: "muse-glimmer", requestedModel: "big", servedModel: "muse-glimmer-1.5-30b" }),
      agent("b1", "B", "pending", { model: null, requestedModel: "caveling2-mini" }),
      agent("c1", "C", "pending", { model: "auto" }),
    ],
    true,
    "claude-opus",
  );
  assert.deepEqual(tabs.map((t) => t.model), ["claude-opus", "muse-glimmer-1.5-30b", "caveling2-mini", null]);
  // The Lead's own model wins over the session's; no model anywhere names none.
  assert.equal(buildTabs([{ ...lead, model: "qwen4" }], false, "claude-opus")[0].model, "qwen4");
  assert.equal(buildTabs([lead], false)[0].model, null);
  // A switch shows at once: the tab follows the agent list it is built from.
  assert.equal(buildTabs([lead], false, "caveling2-mini")[0].model, "caveling2-mini");
});

test("status words map to tab states", () => {
  assert.equal(tabState("completedpartial"), "done");
  assert.equal(tabState("cancelled"), "failed");
  assert.equal(tabState("idle"), "idle");
});

test("the chosen tab holds while listed; the Lead or a vanished agent means the main chat", () => {
  const tabs = buildTabs([lead, agent("a1", "A", "completed")], false);
  assert.equal(selectedTab(tabs, "a1"), "a1");
  assert.equal(selectedTab(tabs, "lead"), null);
  assert.equal(selectedTab(tabs, "gone"), null);
  assert.equal(selectedTab(tabs, null), null);
});

const entry = (n: number, kind: AgentEntry["kind"], text: string, extra: Partial<AgentEntry> = {}): AgentEntry =>
  ({ agentId: "a1", n, at: "", kind, text, isError: false, ...extra });

const wire = (extra: Partial<AgentTranscriptWire> = {}): AgentTranscriptWire => ({
  agentId: "a1", letter: "A", label: "task A", type: "general", status: "running", task: "do it",
  entries: [
    entry(0, "task", "Do the thing"),
    entry(1, "assistant", "Looking."),
    entry(2, "tool", "read a.cs", { tool: "read_file", args: '{"path":"a.cs"}' }),
    entry(3, "toolResult", "class A {}"),
  ],
  dropped: 0, streaming: "Half a", streamEnd: 20, canMessage: true, canCancel: true,
  ...extra,
});

test("a transcript becomes chat items: the Lead's prompt, replies, tool cards, the streaming reply", () => {
  const s = fromWire(wire());
  const items = transcriptItems(s);
  assert.deepEqual(items.map((i) => i.kind), ["user", "assistant", "tool", "assistant"]);
  assert.equal(items[0].kind === "user" && items[0].source, "lead");
  const tool = items[2];
  assert.ok(tool.kind === "tool" && tool.done && tool.name === "read_file" && tool.result === "class A {}");
  assert.ok(items[3].kind === "assistant" && items[3].streaming && items[3].text === "Half a");
  assert.equal(s.nextN, 4);
});

test("live entries already in the fetched transcript are skipped; new ones append", () => {
  let s = fromWire(wire());
  const before = s.items.length;
  s = applyEntry(s, entry(3, "toolResult", "again"));
  assert.equal(s.items.length, before);
  s = applyEntry(s, entry(4, "message", "use B instead", { from: "user" }));
  const last = s.items.at(-1);
  assert.ok(last?.kind === "user" && last.text === "use B instead" && last.source === "web");
  s = applyEntry(s, entry(5, "message", "fix the test", { from: "lead" }));
  const lead2 = s.items.at(-1);
  assert.ok(lead2?.kind === "user" && lead2.source === "lead");
});

test("deltas take only what is past the fetched stream; an entry ends the streaming reply", () => {
  let s = fromWire(wire());
  s = applyDelta(s, { agentId: "a1", text: "Half a", end: 20 }); // already in the snapshot
  assert.equal(s.streaming, "Half a");
  s = applyDelta(s, { agentId: "a1", text: "a sentence", end: 29 }); // 9 new characters
  assert.equal(s.streaming, "Half a sentence");
  s = applyEntry(s, entry(4, "assistant", "Half a sentence."));
  assert.equal(s.streaming, "");
  assert.equal(transcriptItems(s).at(-1)?.kind, "assistant");
  s = applyDelta(s, { agentId: "a1", text: "Next", end: 33 });
  assert.equal(s.streaming, "Next");
});

test("progress markers are dropped from the agent's text", () => {
  let s = fromWire(wire({ entries: [entry(0, "assistant", "[progress 40%] Reading the store.")], streaming: "[progress 50%] Now hub", streamEnd: 5 }));
  const items = transcriptItems(s);
  assert.ok(items[0].kind === "assistant" && items[0].text === "Reading the store.");
  assert.ok(items[1].kind === "assistant" && items[1].text === "Now hub");
  s = { ...s, streaming: "[progress 60%] " };
  assert.equal(transcriptItems(s).length, 1);
});

test("a status entry is a notice; errors show as errors; dropped entries are mentioned", () => {
  let s = fromWire(wire({ entries: [], dropped: 12, streaming: "", streamEnd: 0 }));
  assert.equal(s.nextN, 12);
  assert.ok(s.items[0].kind === "notice" && /12 earlier/.test(s.items[0].text));
  s = applyEntry(s, entry(12, "status", "failed: boom", { isError: true }));
  const n = s.items.at(-1);
  assert.ok(n?.kind === "notice" && n.level === "error");
});

test("status words read as words (CompletedPartial is not run together)", () => {
  assert.equal(statusLabel("CompletedPartial"), "partial");
  assert.equal(statusLabel("completedpartial"), "partial");
  assert.equal(statusLabel("Completed"), "Completed");
  assert.equal(statusLabel("running"), "running");
  assert.equal(statusLabel("SomethingNew"), "Something New");
});

// ── closing tabs ─────────────────────────────────────────────────────────────

const helper = (id: string, status: string, type = "worker") =>
  ({ id, letter: id.toUpperCase(), label: `job ${id}`, type, status, isLead: false }) as const;
const leadAgent = { id: "lead", letter: "L", label: "Lead", type: "main", status: "idle", isLead: true } as const;

test("auto-close is on by default and remembers off", () => {
  const s = memory();
  assert.equal(loadAutoClose(s), true);
  saveAutoClose(false, s);
  assert.equal(s.data.get(AUTO_CLOSE_KEY), "0");
  assert.equal(loadAutoClose(s), false);
  saveAutoClose(true, s);
  assert.equal(loadAutoClose(s), true);
  assert.equal(loadAutoClose(throwing), true);
  assert.equal(loadAutoClose(null), true);
});

test("busy, finished and stoppable", () => {
  for (const st of ["running", "Running", "pending", "waiting"]) assert.equal(isBusy(st), true, st);
  for (const st of ["completed", "CompletedPartial", "failed", "cancelled", "idle"]) assert.equal(isBusy(st), false, st);
  for (const st of ["completed", "CompletedPartial", "Cancelled"]) assert.equal(autoClosable(st), true, st);
  for (const st of ["failed", "running", "waiting", "idle"]) assert.equal(autoClosable(st), false, st);
  assert.equal(canStop(helper("a", "running")), true);
  assert.equal(canStop(helper("a", "running", "progress")), false, "an external engine's bar");
  assert.equal(canStop(leadAgent), false);
});

test("closed tabs are hidden, the Lead's never", () => {
  const tabs = buildTabs([leadAgent, helper("a", "running"), helper("b", "completed")], false);
  assert.deepEqual(openTabs(tabs, ["b", "lead"]).map((t) => t.id), ["lead", "a"]);
  assert.deepEqual(openTabs(tabs, undefined).map((t) => t.id), ["lead", "a", "b"]);
});

test("a tab closes when its agent finishes, only on the change", () => {
  let w = watchTabs({}, [leadAgent, helper("a", "running"), helper("b", "completed"), helper("c", "running")], [], true);
  assert.deepEqual(w.close, [], "first sight closes nothing (already finished ones keep their tabs)");
  w = watchTabs(w.seen, [leadAgent, helper("a", "completed"), helper("b", "completed"), helper("c", "failed")], [], true);
  assert.deepEqual(w.close, ["a"], "completed closes; failed stays so its error stays visible");
  w = watchTabs(w.seen, [leadAgent, helper("a", "completed"), helper("b", "completed"), helper("c", "failed")], [], true);
  assert.deepEqual(w.close, [], "no change, nothing more (a reopened tab stays open)");
  const cancelled = watchTabs({ d: "waiting" }, [helper("d", "cancelled")], [], true);
  assert.deepEqual(cancelled.close, ["d"]);
  const partial = watchTabs({ d: "running" }, [helper("d", "CompletedPartial")], [], true);
  assert.deepEqual(partial.close, ["d"]);
  const off = watchTabs({ d: "running" }, [helper("d", "completed")], [], false);
  assert.deepEqual(off.close, [], "auto-close off");
  assert.equal(off.seen.d, "done");
  const already = watchTabs({ d: "running" }, [helper("d", "completed")], ["d"], true);
  assert.deepEqual(already.close, []);
});

test("a closed tab shows again when its finished agent starts again", () => {
  const w = watchTabs({ a: "done", b: "running" }, [helper("a", "running"), helper("b", "running")], ["a", "b"], true);
  assert.deepEqual(w.reopen, ["a"]);
  const still = watchTabs({ b: "running" }, [helper("b", "waiting")], ["b"], true);
  assert.deepEqual(still.reopen, [], "closed while busy (an external engine's bar): stays closed");
});

test("a background agent waiting on an answer says so, and for whom", () => {
  assert.equal(waitingLabel({ question: "Which palette?", waitingOn: "Lead" }), "? waiting for Lead");
  assert.equal(waitingLabel({ question: "Which palette?", waitingOn: "Agent A" }), "? waiting for Agent A");
  assert.equal(waitingLabel({ question: "Which palette?" }), "? waiting for Lead");
  assert.equal(waitingLabel({ question: null, waitingOn: "Lead" }), null);
  assert.equal(waitingLabel({}), null);
  const tabs = buildTabs([lead, agent("a1", "A", "running", { question: "Ship it?", waitingOn: "Lead", background: true }),
    agent("b1", "B", "running")], true);
  assert.deepEqual(tabs.map((t) => t.waiting), [null, "? waiting for Lead", null]);
  // still running (its bar keeps its colour), just waiting on an answer
  assert.equal(tabs[1].state, "running");
});

test("a tab's progress fill: its width follows the percent, in a faint tint of the agent's colour", () => {
  const blue = "#3b8eea";
  assert.deepEqual(tabFill({ state: "running", pct: 40 }, blue), { pct: 40, background: "#3b8eea2e" });
  assert.equal(tabFill({ state: "running", pct: 0 }, blue)?.pct, 0);
  assert.equal(tabFill({ state: "running", pct: 140 }, blue)?.pct, 100);
  // Done: a full fill, fainter.
  assert.deepEqual(tabFill({ state: "done", pct: null }, blue), { pct: 100, background: "#3b8eea1a" });
  // No percent yet, queued, failed or stopped, idle: no fill.
  assert.equal(tabFill({ state: "running", pct: null }, blue), null);
  assert.equal(tabFill({ state: "waiting", pct: null }, blue), null);
  assert.equal(tabFill({ state: "failed", pct: null }, blue), null);
  assert.equal(tabFill({ state: "idle", pct: null }, blue), null);
  // Faint: well under half opacity; other colour forms are mixed with transparent.
  assert.ok(FILL_ALPHA <= 0.25 && DONE_FILL_ALPHA < FILL_ALPHA);
  assert.equal(faint("rgb(1 2 3)", 0.18), "color-mix(in srgb, rgb(1 2 3) 18%, transparent)");
});

test("the fill tracks progress through buildTabs, and a question keeps its label", () => {
  const [t] = buildTabs([agent("a1", "A", "running", { progress: 0.37 })], false);
  assert.equal(tabFill(t, "#3b8eea")?.pct, 37);
  const [q] = buildTabs([agent("a1", "A", "running", { progress: 0.5, question: "Which one?" })], false);
  assert.equal(q.waiting, "? waiting for Lead");
  assert.equal(tabFill(q, "#3b8eea")?.pct, 50);
  const [d] = buildTabs([agent("a1", "A", "Completed", { progress: 1 })], false);
  assert.equal(tabFill(d, "#3b8eea")?.pct, 100);
  const [f] = buildTabs([agent("a1", "A", "Failed", { progress: 0.6 })], false);
  assert.equal(tabFill(f, "#3b8eea"), null);
});
