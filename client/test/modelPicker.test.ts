// The chat's model picker (modelPicker.ts has no imports): rows, groups and what choosing says.
import { test } from "node:test";
import assert from "node:assert/strict";
import { windowLabel, cardList, choiceNote, loadedNow, pickerGroups, rowOf, scopeNote, selectable, servingCards, type PickerDoc } from "../src/features/chat/modelPicker.ts";

// The router's answer to the desktop's key on 12-12 (inkling on both cards), plus serving cards.
const doc: PickerDoc = {
  claude: true,
  chosen: "inkling2-mini",
  models: [
    { id: "claude-opus", kind: "cloud", engine: "claude-cli", contextWindow: 200000 },
    { id: "claude-sonnet", kind: "cloud", engine: "claude-cli" },
    { id: "flash-next", kind: "relay", status: "cold", cold: "on_demand" },
    { id: "qwen4-35b-a3b", kind: "relay", status: "cold", cold: "on_demand" },
    { id: "inkling2-mini", kind: "local", status: "live", cold: "on_demand", serving: ["A", "B"], contextWindow: 65536 },
    { id: "dense-pi-abl", kind: "local", status: "cold", cold: "reject" },
  ],
};

const ids = (groups: ReturnType<typeof pickerGroups>) => groups.map((g) => [g.key, g.rows.map((r) => r.id)]);

test("groups: auto first, then loaded, loads-when-sent, Claude, not available", () => {
  assert.deepEqual(ids(pickerGroups(doc, "inkling2-mini")), [
    ["auto", ["auto"]],
    ["loaded", ["inkling2-mini"]],
    ["load", ["flash-next", "qwen4-35b-a3b"]],
    ["cloud", ["claude-opus", "claude-sonnet"]],
    ["unavailable", ["dense-pi-abl"]],
  ]);
});

test("auto is whatever is loaded, and names it", () => {
  const auto = pickerGroups(doc, null)[0].rows[0];
  assert.equal(auto.state, "auto");
  assert.match(auto.detail, /^Whatever is loaded \(now inkling2-mini\)/);
  assert.match(auto.detail, /Never loads a model/);
  assert.equal(pickerGroups({ models: [] }, null)[0].rows[0].detail, "Whatever is loaded. Never loads a model.");
});

test("a loaded model says which cards", () => {
  assert.equal(rowOf(doc.models[4], doc).detail, "Loaded now on cards A and B.");
  assert.equal(rowOf({ id: "x", status: "live", serving: ["A"] }, doc).detail, "Loaded now on card A.");
  // an older router (no serving list): the cards table when the key may see it, else no card
  const admin: PickerDoc = { models: [], cards: [{ id: "B", model: "x", online: true }, { id: "A", model: "y", online: true }] };
  assert.deepEqual(servingCards({ id: "x", status: "live" }, admin), ["B"]);
  assert.equal(rowOf({ id: "x", status: "live" }, { models: [] }).detail, "Loaded now.");
  assert.equal(cardList(["A", "B", "C"]), "cards A, B and C");
});

test("a cold model says choosing it loads it on send, about a minute, taking a card", () => {
  const r = rowOf(doc.models[2], doc);
  assert.equal(r.state, "load");
  assert.equal(r.disabled, false);
  assert.match(r.detail, /next message loads it/);
  assert.match(r.detail, /about a minute/);
  assert.match(r.detail, /replacing the model on that card/);
  const g = pickerGroups(doc, "inkling2-mini");
  const note = choiceNote(g.flatMap((x) => x.rows).find((x) => x.id === "flash-next"));
  assert.match(note ?? "", /isn't loaded: your next message loads it/);
});

test("a model the router won't load on request can't be chosen", () => {
  const r = rowOf(doc.models[5], doc);
  assert.equal(r.state, "unavailable");
  assert.equal(r.disabled, true);
  assert.ok(!selectable(pickerGroups(doc, null)).some((x) => x.id === "dense-pi-abl"));
});

test("switching and fallback models", () => {
  assert.equal(rowOf({ id: "s", status: "switching", cold: "on_demand" }, doc).state, "switching");
  assert.equal(rowOf({ id: "f", status: "cold", cold: "fallback" }, doc).state, "fallback");
  assert.equal(rowOf({ id: "u" }, doc).state, "unknown");
});

test("Claude rows use no card", () => {
  const r = rowOf(doc.models[0], doc);
  assert.equal(r.state, "cloud");
  assert.match(r.detail, /Claude Code/);
  assert.match(r.detail, /no card/);
  assert.equal(pickerGroups({ ...doc, claude: false }, null).find((g) => g.key === "cloud")?.title, "Cloud");
});

test("current and default are marked; a name the router doesn't list gets its own disabled row", () => {
  const rows = pickerGroups(doc, "flash-next").flatMap((g) => g.rows);
  assert.deepEqual(rows.filter((r) => r.current).map((r) => r.id), ["flash-next"]);
  assert.deepEqual(rows.filter((r) => r.isDefault).map((r) => r.id), ["inkling2-mini"]);
  const other = pickerGroups(doc, "old-model").at(-1)!;
  assert.equal(other.key, "other");
  assert.equal(other.rows[0].id, "old-model");
  assert.equal(other.rows[0].disabled, true);
  // auto as the current model: no extra row
  assert.ok(!pickerGroups(doc, "AUTO").some((g) => g.key === "other"));
  assert.equal(pickerGroups(doc, "AUTO")[0].rows[0].current, true);
});

test("the keyboard walks the selectable rows in display order", () => {
  assert.deepEqual(selectable(pickerGroups(doc, null)).map((r) => r.id), ["auto", "inkling2-mini", "flash-next", "qwen4-35b-a3b", "claude-opus", "claude-sonnet"]);
  assert.deepEqual(loadedNow(doc), ["inkling2-mini"]);
});

test("the footer says it is this conversation only, and where the default is", () => {
  assert.equal(
    scopeNote("inkling2-mini"),
    "Applies to this conversation from your next message; not saved. Default for new sessions: inkling2-mini, changed in Settings > Connection.",
  );
  assert.match(scopeNote(null), /router picks/);
  assert.equal(choiceNote(undefined), null);
});

test("each row shows the window the router serves the model with, when it says", () => {
  const rows = pickerGroups(doc, null).flatMap((g) => g.rows);
  const w = (id: string) => rows.find((r) => r.id === id)?.window;
  assert.equal(w("inkling2-mini"), "64K");
  assert.equal(w("claude-opus"), "195K");
  assert.equal(w("flash-next"), null);
  assert.equal(w("auto"), null);
  assert.equal(windowLabel(131072), "128K");
  assert.equal(windowLabel(1048576), "1M");
  assert.equal(windowLabel(0), null);
});

test("a served-id alias is the same model: one row, auto names it once, a session on the alias marks that row", () => {
  // Routers from this change fold `inkling-2-mini` (the engine's served id) into inkling2-mini.
  const folded: PickerDoc = {
    ...doc,
    chosen: "inkling-2-mini",
    models: doc.models.map((m) => (m.id === "inkling2-mini" ? { ...m, aliases: ["inkling-2-mini"] } : m)),
  };
  const groups = pickerGroups(folded, "inkling-2-mini");
  assert.match(groups[0].rows[0].detail, /\(now inkling2-mini\)/);
  const rows = groups.flatMap((g) => g.rows);
  assert.equal(rows.filter((r) => r.id.startsWith("inkling")).length, 1);
  const ink = rows.find((r) => r.id === "inkling2-mini")!;
  assert.ok(ink.current && ink.isDefault);
  assert.ok(!groups.some((g) => g.key === "other"), "the alias is not 'not offered'");
});
