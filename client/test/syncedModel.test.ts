// Shared sessions (D160): the Shared page's transcript rows, pending items and stream messages.
import { test } from "node:test";
import assert from "node:assert/strict";
import { ago, apply, busy, byDevice, pending, rows, waitingCount, type SessionView, type SyncedSummary } from "../src/features/synced/syncedModel.ts";

const summary = (o: Partial<SyncedSummary> = {}): SyncedSummary => ({
  key: "d1:p1", deviceId: "d1", deviceName: "PC", platform: "windows", title: "openorca", model: "m",
  busy: false, online: true, pendingQuestions: 0, pendingPermissions: 0, updated: 0, ...o,
});
const ev = (seq: number, type: string, data: Record<string, unknown> = {}) => ({ seq, type, at: "", data });

test("history and the live turn become rows; deltas merge and tool results pair", () => {
  const view: SessionView = {
    session: summary(),
    snapshot: {
      history: [{ kind: "user", text: "hi" }, { kind: "assistant", text: "hello" }, { kind: "tool", toolName: "bash", args: "ls", result: "a" }],
      currentTurn: [ev(5, "user", { text: "more" }), ev(6, "assistantDelta", { text: "Wor" })],
    },
    events: [ev(6, "assistantDelta", { text: "Wor" }), ev(7, "assistantDelta", { text: "king" }), ev(8, "toolCall", { id: "t1", name: "read_file", args: "{}" }), ev(9, "toolResult", { id: "t1", result: "x", isError: true })],
  };
  const r = rows(view);
  assert.deepEqual(r.map((x) => x.kind), ["user", "assistant", "tool", "user", "assistant", "tool"]);
  assert.equal(r[4].text, "Working", "a repeated seq is skipped");
  assert.equal(r[4].live, false, "text before a tool call is finished");
  assert.equal(r[5].result, "x");
  assert.equal(r[5].isError, true);
  const more = rows({ ...view, events: [...view.events, ev(10, "assistantDelta", { text: "Then" })] });
  assert.deepEqual(more.map((x) => !!x.live), [false, false, false, false, false, false, true], "only the last text has the caret");
  const done = rows({ ...view, events: [...view.events, ev(10, "turnEnd")] });
  assert.ok(done.every((x) => !x.live));
});

test("pending items follow the snapshot and later events; busy follows turns", () => {
  const view: SessionView = {
    session: summary(),
    snapshot: { busy: false, pendingPermissions: [{ id: "p1", tool: "bash", risk: "high" }], pendingQuestions: null },
    events: [ev(1, "turnStart"), ev(2, "question", { id: "q1", question: "Which?", options: ["A", "B"] }), ev(3, "permissionResolved", { id: "p1" })],
  };
  assert.deepEqual(pending(view), { questions: [{ id: "q1", question: "Which?", options: ["A", "B"] }], permissions: [] });
  assert.equal(busy(view), true);
  assert.equal(busy({ ...view, events: [...view.events, ev(4, "turnEnd")] }), false);
});

test("stream messages: snapshot, event, presence, removed", () => {
  let v = apply(null, { type: "event", event: ev(1, "user") });
  assert.equal(v, null, "an event before the snapshot is dropped");
  v = apply(null, { type: "snapshot", session: summary(), snapshot: { lastSeq: 3 }, events: [] });
  assert.equal(v?.snapshot.lastSeq, 3);
  v = apply(v, { type: "event", event: ev(4, "user", { text: "x" }) });
  assert.equal(v?.events.length, 1);
  v = apply(v, { type: "presence", online: false });
  assert.equal(v?.session.online, false);
  assert.equal(apply(v, { type: "removed" }), null);
});

test("devices group their sessions, online first; the badge counts what waits", () => {
  const list = [
    summary({ key: "d2:a", deviceId: "d2", deviceName: "Laptop", online: false, pendingQuestions: 1 }),
    summary({ key: "d1:a", pendingPermissions: 2 }),
    summary({ key: "d1:b" }),
  ];
  const g = byDevice(list);
  assert.deepEqual(g.map((d) => [d.deviceName, d.online, d.sessions.length]), [["PC", true, 2], ["Laptop", false, 1]]);
  assert.equal(waitingCount(list), 3);
  assert.equal(ago(1000, 1030), "just now");
  assert.equal(ago(1000, 1000 + 7200), "2 h ago");
});
