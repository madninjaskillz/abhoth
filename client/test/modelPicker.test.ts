// The chat's model picker (modelPicker.ts has no imports): rows, groups and what choosing says.
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  windowLabel,
  cardList,
  choiceNote,
  foldAliases,
  loadedNow,
  modelName,
  pickerGroups,
  rowOf,
  scopeNote,
  selectable,
  servingCards,
  switchText,
  type PickerDoc,
} from "../src/features/chat/modelPicker.ts";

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

test("groups: auto first, then running, switch a card, cloud, not now", () => {
  assert.deepEqual(ids(pickerGroups(doc, "inkling2-mini")), [
    ["auto", ["auto"]],
    ["running", ["inkling2-mini"]],
    ["switch", ["flash-next", "qwen4-35b-a3b"]],
    ["cloud", ["claude-opus", "claude-sonnet"]],
    ["notnow", ["dense-pi-abl"]],
  ]);
  assert.deepEqual(
    pickerGroups(doc, null).map((g) => g.title),
    ["", "Running", "Switch a card (your message waits)", "Cloud", "Not now"],
  );
});

test("auto is whatever is loaded, and names it", () => {
  const auto = pickerGroups(doc, null)[0].rows[0];
  assert.equal(auto.state, "auto");
  assert.match(auto.detail, /^Whatever is loaded \(now inkling2-mini\)/);
  assert.match(auto.detail, /Never loads a model/);
  assert.equal(pickerGroups({ models: [] }, null)[0].rows[0].detail, "Whatever is loaded. Never loads a model.");
});

test("a loaded model says which cards, its engine and its effort levels", () => {
  assert.equal(rowOf(doc.models[4], doc).detail, "On A + B");
  assert.equal(rowOf({ id: "x", status: "live", serving: ["A"] }, doc).detail, "On A");
  assert.equal(
    rowOf({ id: "q", status: "live", serving: ["A", "B"], engine: "ninfer", effortLevels: ["none", "low", "high"] }, doc).detail,
    "On A + B · ninfer · effort none…high",
  );
  // an older router (no serving list): the cards table when the key may see it, else no card
  const admin: PickerDoc = { models: [], cards: [{ id: "B", model: "x", online: true }, { id: "A", model: "y", online: true }] };
  assert.deepEqual(servingCards({ id: "x", status: "live" }, admin), ["B"]);
  assert.equal(rowOf({ id: "x", status: "live" }, { models: [] }).detail, "Loaded now");
  assert.equal(cardList(["A", "B", "C"]), "cards A, B and C");
});

test("a cold model says it switches a card, and no made-up time", () => {
  const r = rowOf(doc.models[2], doc);
  assert.equal(r.state, "load");
  assert.equal(r.disabled, false);
  assert.equal(r.detail, "Switches a card to it (the router picks the card).");
  assert.doesNotMatch(r.detail, /minute|\d+ ?s\b/);
  const g = pickerGroups(doc, "inkling2-mini");
  const note = choiceNote(g.flatMap((x) => x.rows).find((x) => x.id === "flash-next"));
  assert.match(note ?? "", /^flash-next isn't loaded: your next message waits while it loads\. Switches a card/);
});

test("when the router says which card a load takes, the row names it and what unloads", () => {
  const withCards: PickerDoc = {
    ...doc,
    cards: [
      { id: "A", model: "inkling2-mini", modelTitle: "Inkling 2 Mini", online: true },
      { id: "B", model: "inkling2-mini", modelTitle: "Inkling 2 Mini", online: true },
    ],
  };
  const m = { id: "qwen4-35b-a3b", title: "Qwen4 35B-A3B", kind: "local", status: "cold", cold: "on_demand", canLoad: true, loadsOn: "B", replaces: "inkling2-mini" };
  assert.equal(switchText(m, withCards), "Takes card B: Inkling 2 Mini unloads there.");
  // no title for the model on the card: the router's name for it
  assert.match(switchText({ ...m, replaces: "other" }, { models: [] }), /: other unloads there/);
  // an empty card: nothing unloads
  assert.equal(switchText({ ...m, replaces: undefined }, { models: [] }), "Takes card B.");
  const row = pickerGroups({ ...withCards, models: [...doc.models.filter((x) => x.id !== "qwen4-35b-a3b"), m] }, null)
    .find((g) => g.key === "switch")!
    .rows.find((r) => r.id === "qwen4-35b-a3b")!;
  assert.equal(row.name, "Qwen4 35B-A3B");
  assert.equal(row.detail, "Takes card B: Inkling 2 Mini unloads there.");
});

test("not now: only models that can't be served now, with the router's reason", () => {
  const d: PickerDoc = {
    models: [
      // an admin-only route is still loadable by everyone: it stays under Switch a card
      { id: "inkling2-mini", kind: "local", status: "cold", cold: "on_demand", canLoad: true },
      { id: "dense-pi-abl", kind: "local", status: "cold", cold: "on_demand", canLoad: false, whyNot: "No card can run it." },
      { id: "flash", kind: "local", status: "cold", cold: "on_demand", canLoad: false, whyNot: "Card A is offline, and no other card can run it." },
      { id: "fb", kind: "local", status: "cold", cold: "fallback", canLoad: false, whyNot: "Not loaded: a loaded model answers instead." },
    ],
  };
  const g = pickerGroups(d, null);
  assert.deepEqual(ids(g), [
    ["auto", ["auto"]],
    ["switch", ["inkling2-mini"]],
    ["notnow", ["dense-pi-abl", "fb", "flash"]],
  ]);
  const rows = g.flatMap((x) => x.rows);
  const r = (id: string) => rows.find((x) => x.id === id)!;
  assert.equal(r("dense-pi-abl").detail, "No card can run it.");
  assert.equal(r("dense-pi-abl").disabled, true);
  assert.equal(r("flash").detail, "Card A is offline, and no other card can run it.");
  // a fallback model can still be chosen: a loaded model answers
  assert.equal(r("fb").disabled, false);
  assert.equal(r("fb").state, "fallback");
});

test("a model the router won't load on request can't be chosen", () => {
  const r = rowOf(doc.models[5], doc);
  assert.equal(r.state, "unavailable");
  assert.equal(r.detail, "Not loaded, and the router doesn't load it on request.");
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
  assert.match(r.detail, /No card/);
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
  assert.deepEqual(ink.aliases, ["inkling-2-mini"]);
});

test("aliases fold into one row even when the router lists both names", () => {
  // an older router lists the served-id route too
  const models = [
    { id: "inkling2-mini", title: "Inkling 2 Mini", status: "live", serving: ["B"], aliases: ["inkling-2-mini"] },
    { id: "inkling-2-mini", status: "live", serving: ["B"], aliases: ["inkling-2-mini-old"] },
    { id: "flash-next", status: "cold", cold: "on_demand", aliases: ["qwen3.8-flash-next"] },
    { id: "qwen3.8-flash-next", status: "cold", cold: "on_demand" },
  ];
  const folded = foldAliases(models);
  assert.deepEqual(
    folded.map((m) => [m.id, m.aliases]),
    [
      ["inkling2-mini", ["inkling-2-mini", "inkling-2-mini-old"]],
      ["flash-next", ["qwen3.8-flash-next"]],
    ],
  );
  // the input is left as it was
  assert.deepEqual(models[0].aliases, ["inkling-2-mini"]);
  const g = pickerGroups({ models }, "qwen3.8-flash-next");
  const rows = g.flatMap((x) => x.rows);
  assert.equal(rows.length, 3, "auto + one row per model");
  assert.ok(rows.find((r) => r.id === "flash-next")!.current, "a session on an alias marks the model's row");
  assert.match(g[0].rows[0].detail, /\(now Inkling 2 Mini\)/);
});

test("rows are named by the model's title, with the id beside it", () => {
  assert.equal(modelName({ id: "qwen4-35b-a3b", title: " Qwen4 35B-A3B " }), "Qwen4 35B-A3B");
  assert.equal(modelName({ id: "claude-opus" }), "Claude Opus");
  assert.equal(modelName({ id: "dense-pi-abl" }), "dense-pi-abl");
  const rows = pickerGroups({ models: [{ id: "b-model", title: "Zed" }, { id: "a-model", title: "Alpha", status: "live" }, { id: "c", title: "Beta", status: "live" }] }, null).flatMap((g) => g.rows);
  // sorted by the name shown
  assert.deepEqual(rows.map((r) => r.name), ["auto", "Alpha", "Beta", "Zed"]);
});
