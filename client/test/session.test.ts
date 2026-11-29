// The session store's handling of the /uncensored switch (snapshot field and live event), run by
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

test("uncensored comes from the snapshot and is off when the server doesn't say", () => {
  const s = sessionStore("unc-snapshot");
  assert.equal(s.getState().uncensored, false);
  s.getState().loadSnapshot(snapshot({ uncensored: true }));
  assert.equal(s.getState().uncensored, true);
  s.getState().loadSnapshot(snapshot());
  assert.equal(s.getState().uncensored, false);
});

test("the uncensored event flips the marker, and the command's answer shows as a notice", () => {
  const s = sessionStore("unc-events");
  s.getState().loadSnapshot(snapshot());
  s.getState().applyEvents([
    { seq: 11, type: "notice", at: "", data: { level: "info", text: "Uncensored on\nImages: generate_image now uses qwen-image-uncensored" } },
    { seq: 12, type: "uncensored", at: "", data: { on: true } },
  ]);
  assert.equal(s.getState().uncensored, true);
  const notice = s.getState().items.at(-1);
  assert.equal(notice?.kind, "notice");
  assert.match(notice?.kind === "notice" ? notice.text : "", /qwen-image-uncensored/);

  s.getState().applyEvents([{ seq: 13, type: "uncensored", at: "", data: { on: false } }]);
  assert.equal(s.getState().uncensored, false);
  // An event already covered by the snapshot is ignored.
  s.getState().applyEvents([{ seq: 5, type: "uncensored", at: "", data: { on: true } }]);
  assert.equal(s.getState().uncensored, false);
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
