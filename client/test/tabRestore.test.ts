// Restore tabs on launch: the project tab shown first, each project's editor tabs kept and
// reopened, the resumed chat (with its notice) from a snapshot, and the large working mascot.
// Plain node.
import { test } from "node:test";
import assert from "node:assert/strict";
import { MAX_SAVED_TABS, TABS_KEY, forgetTabs, restoredTabs, saveTabs, startTab, type TabStorage } from "../src/store/tabRestore.ts";
import { sessionStore, type ChatItem, type LiveSnapshot } from "../src/store/session.ts";
import { BAR_MASCOT_SIZE, WORKING_MASCOT_SIZE, workingRow } from "../src/lib/moods.ts";

const memory = (): TabStorage & { data: Map<string, string> } => {
  const data = new Map<string, string>();
  return { data, getItem: (k) => data.get(k) ?? null, setItem: (k, v) => void data.set(k, v) };
};
const throwing: TabStorage = {
  getItem: () => { throw new Error("blocked"); },
  setItem: () => { throw new Error("blocked"); },
};
const tab = (wt: string, path: string, extra: { diff?: boolean; preview?: boolean } = {}) => ({ key: `${wt}|${path}`, wt, path, diff: !!extra.diff, ...(extra.preview ? { preview: true } : {}) });

test("the first tab: the one --resume opened, else the last used, else the primary, else the first", () => {
  const list = [{ id: "a", primary: false }, { id: "p", primary: true }, { id: "b", primary: false }];
  assert.equal(startTab(list, "b", "a")?.id, "b");
  assert.equal(startTab(list, null, "a")?.id, "a");
  assert.equal(startTab(list, "gone", "gone")?.id, "p");
  assert.equal(startTab([{ id: "x", primary: false }], null, null)?.id, "x");
  assert.equal(startTab([], null, null), undefined);
});

test("editor tabs and the one in front come back as they were", () => {
  const s = memory();
  saveTabs(s, "p1", [tab("/w", "src/main.rs"), tab("/w", "index.html", { preview: true }), tab("/w", "lib.rs", { diff: true })], "/w|index.html");
  const back = restoredTabs(s, "p1");
  assert.ok(back);
  assert.deepEqual(back.tabs.map((t) => [t.key, t.name, t.dirty, t.diff, !!t.preview]), [
    ["/w|src/main.rs", "main.rs", false, false, false],
    ["/w|index.html", "index.html", false, false, true],
    ["/w|lib.rs", "lib.rs", false, true, false],
  ]);
  assert.equal(back.center, "/w|index.html");
  // Other projects are separate.
  assert.equal(restoredTabs(s, "p2"), null);
});

test("a terminal in front is not kept (shells start new): the chat is", () => {
  const s = memory();
  saveTabs(s, "p1", [tab("/w", "a.ts")], "term:2");
  assert.equal(restoredTabs(s, "p1")?.center, "chat");
  saveTabs(s, "p1", [], "chat");
  assert.equal(restoredTabs(s, "p1"), null, "nothing to keep: the entry goes");
});

test("kept tabs are capped, de-duplicated and survive junk", () => {
  const s = memory();
  const many = Array.from({ length: MAX_SAVED_TABS + 5 }, (_, i) => tab("/w", `f${i}.txt`));
  saveTabs(s, "p1", many, "chat");
  const back = restoredTabs(s, "p1");
  assert.equal(back?.tabs.length, MAX_SAVED_TABS);
  assert.equal(back?.tabs[0].path, "f5.txt", "the newest are kept");

  s.data.set(TABS_KEY, JSON.stringify({ p1: { tabs: [{ wt: "/w", path: "a" }, { wt: "/w", path: "a" }, { path: 3 }, null], center: "/w|nope" } }));
  const odd = restoredTabs(s, "p1");
  assert.deepEqual(odd?.tabs.map((t) => t.key), ["/w|a"]);
  assert.equal(odd?.center, "chat");
  s.data.set(TABS_KEY, "{not json");
  assert.equal(restoredTabs(s, "p1"), null);
});

test("a closed project's tabs are forgotten; blocked storage is harmless", () => {
  const s = memory();
  saveTabs(s, "p1", [tab("/w", "a")], "chat");
  forgetTabs(s, "p1");
  assert.equal(restoredTabs(s, "p1"), null);
  saveTabs(throwing, "p1", [tab("/w", "a")], "chat");
  assert.equal(restoredTabs(throwing, "p1"), null);
  forgetTabs(undefined, "p1");
  assert.equal(restoredTabs(undefined, "p1"), null);
});

const snapshot = (history: LiveSnapshot["history"]): LiveSnapshot => ({
  sessionId: "tab00001",
  workingDirectory: "/w",
  mode: "worker",
  busy: false,
  queued: 0,
  lastSeq: 0,
  history,
  currentTurn: [],
  agents: { agents: [] },
  pendingPermissions: [],
});
const item = (kind: LiveSnapshot["history"][number]["kind"], text: string, isError = false) => ({ kind, text, isError });

test("a resumed tab shows the old chat, then the notice where it ends", () => {
  const store = sessionStore("resume-test");
  store.getState().loadSnapshot(snapshot([item("user", "Remember PELICAN."), item("assistant", "Noted."), item("notice", "Resumed.")]));
  const s = store.getState();
  assert.equal(s.sessionId, "tab00001");
  const shown = s.items.map((i: ChatItem) => [i.kind, "text" in i ? i.text : "", i.kind === "notice" ? i.level : ""]);
  assert.deepEqual(shown, [
    ["user", "Remember PELICAN.", ""],
    ["assistant", "Noted.", ""],
    ["notice", "Resumed.", "info"],
  ]);
});

test("a session that could not be resumed shows a warning notice", () => {
  const store = sessionStore("resume-failed");
  store.getState().loadSnapshot(snapshot([item("notice", "The last conversation could not be read.", true)]));
  const [only] = store.getState().items;
  assert.equal(only.kind, "notice");
  assert.equal(only.kind === "notice" && only.level, "warning");
});

test("the working mascot is large while a turn runs and gone when idle", () => {
  assert.ok(WORKING_MASCOT_SIZE >= 48, "big enough to read the face");
  assert.ok(WORKING_MASCOT_SIZE > BAR_MASCOT_SIZE * 2);
  assert.deepEqual(workingRow(false, []), { show: false, size: 0, label: "" });
  assert.deepEqual(workingRow(true, []), { show: true, size: WORKING_MASCOT_SIZE, label: "Working" });
  const streaming = (kind: "assistant" | "thinking"): ChatItem => ({ kind, key: 1, text: "x", streaming: true });
  // Shown for the whole turn, including while the reply streams.
  assert.equal(workingRow(true, [streaming("assistant")]).label, "Writing the reply");
  assert.equal(workingRow(true, [streaming("thinking")]).label, "Thinking");
  assert.equal(workingRow(true, [streaming("assistant")]).size, WORKING_MASCOT_SIZE);
  const done: ChatItem = { kind: "assistant", key: 2, text: "x", streaming: false };
  assert.equal(workingRow(true, [done]).label, "Working");
});
