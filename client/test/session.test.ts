// The session store's handling of snapshots and live events, run by
// plain node: session.ts needs react and zustand from node_modules, nothing bundled.
import { test } from "node:test";
import assert from "node:assert/strict";
import { sessionStore, type LiveSnapshot } from "../src/store/session.ts";

const snapshot = (extra: Partial<LiveSnapshot> = {}): LiveSnapshot => ({
  workingDirectory: "C:/p",
  mode: "headless",
  busy: false,
  queued: 0,
  lastSeq: 10,
  history: [],
  currentTurn: [],
  agents: { agents: [] },
  pendingPermissions: [],
  ...extra,
});

test("a retract takes back the tail of the streamed reply, and the retried stream carries on", () => {
  const s = sessionStore("retract");
  s.getState().loadSnapshot(snapshot());
  s.getState().applyEvents([
    { seq: 11, type: "thinkingDelta", at: "", data: { text: "Let me think" } },
    { seq: 12, type: "assistantDelta", at: "", data: { text: "Hello wor" } },
    { seq: 13, type: "assistantRetract", at: "", data: { assistant: 9, thinking: 12 } },
    { seq: 14, type: "notice", at: "", data: { level: "info", text: "asking again" } },
    { seq: 15, type: "assistantDelta", at: "", data: { text: "Hello world" } },
  ]);
  const items = s.getState().items;
  assert.deepEqual(
    items.map((i) => i.kind),
    ["notice", "assistant"],
  );
  const last = items.at(-1);
  assert.equal(last?.kind === "assistant" ? last.text : "", "Hello world");
});

test("a retract stops at text from before the broken stream", () => {
  const s = sessionStore("retract-partial");
  s.getState().loadSnapshot(snapshot());
  s.getState().applyEvents([
    { seq: 11, type: "assistantDelta", at: "", data: { text: "Earlier. Broken" } },
    { seq: 12, type: "assistantRetract", at: "", data: { assistant: 7, thinking: 0 } },
  ]);
  const last = s.getState().items.at(-1);
  assert.equal(last?.kind === "assistant" ? last.text : "", "Earlier.");
});

test("/clear's event empties the chat and says where the old conversation is", async () => {
  const { addLocalNotice } = await import("../src/store/session.ts");
  const s = sessionStore("clear-events");
  s.getState().loadSnapshot(
    snapshot({ sessionId: "old00001", history: [{ kind: "user", text: "hi" }, { kind: "assistant", text: "hello" }] } as Partial<LiveSnapshot>),
  );
  assert.equal(s.getState().items.length, 2);
  s.getState().applyEvents([{ seq: 11, type: "cleared", at: "", data: { sessionId: "new00002" } }]);
  const items = s.getState().items;
  assert.equal(items.length, 1);
  assert.equal(items[0].kind, "notice");
  assert.match((items[0] as { text: string }).text, /old00001/);
  assert.equal(s.getState().sessionId, "new00002");
  // A command's answer here (/help) is a local notice.
  addLocalNotice("clear-events", "info", "Chat commands");
  assert.equal(s.getState().items.length, 2);
  assert.equal((s.getState().items[1] as { text: string }).text, "Chat commands");
});
