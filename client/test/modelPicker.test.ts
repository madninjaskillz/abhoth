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
  scopeLabel,
  selectable,
  defaultPlace,
  defaultSave,
  defaultName,
  defaultOptions,
  modelFor,
  NO_DEFAULT,
  DEFAULT_KEY,
  servingCards,
  switchText,
  estimateText,
  previewLines,
  previewText,
  secsText,
  type ModelPlan,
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

test("a cold model says it switches a card, and no time until the router has timed a load", () => {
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

test("the footer says it is this conversation only, the default's scope, and where it is changed", () => {
  const global = defaultPlace({ overridden: false, admin: true, remote: false });
  assert.equal(
    scopeNote("Inkling2 Mini", global),
    "Applies to this conversation from your next message; not saved. Default for new chats everywhere: Inkling2 Mini; tap the star on a model to make it the default (or Settings > Models & Providers).",
  );
  const project = defaultPlace({ overridden: true, admin: false, remote: false });
  assert.match(scopeNote("Qwen4", project), /Default for new chats in this project: Qwen4; tap the star .*Settings > This project\)\.$/);
  // Not an admin, no project override: shown, not settable here.
  assert.match(scopeNote("Qwen4", defaultPlace({ overridden: false, admin: false, remote: false })), /everywhere: Qwen4, set by an admin in Settings > Models & Providers\.$/);
  assert.match(scopeNote("Qwen4", defaultPlace({ overridden: false, admin: true, remote: true })), /Default for new chats: Qwen4, set on that server/);
  // No default: says plainly that it follows what is loaded and can change.
  assert.match(scopeNote(null, global), /No default for new chats: they use whatever's loaded, which can change;/);
  assert.match(scopeNote(null, project), /No default for new chats in this project:/);
  assert.match(scopeNote(null), /set by an admin/);
  assert.equal(choiceNote(undefined), null);
});

test("where Set default saves: the project's override, else the global default (admins only)", () => {
  assert.deepEqual(defaultPlace({ overridden: false, admin: true, remote: false }), { scope: "global", canSet: true });
  assert.deepEqual(defaultPlace({ overridden: false, admin: false, remote: false }), { scope: "global", canSet: false });
  assert.deepEqual(defaultPlace({ overridden: true, admin: false, remote: false }), { scope: "project", canSet: true });
  assert.deepEqual(defaultPlace({ overridden: true, admin: true, remote: true }), { scope: null, canSet: false });
  // The same call Settings makes: lmStudio.models = [id].
  assert.equal(DEFAULT_KEY, "lmStudio.models");
  assert.deepEqual(defaultSave("qwen4-35b-a3b", "global"), { via: "settings", key: "lmStudio.models", value: ["qwen4-35b-a3b"] });
  assert.deepEqual(defaultSave("qwen4-35b-a3b", "project"), { via: "override", key: "lmStudio.models", value: ["qwen4-35b-a3b"] });
  assert.equal(scopeLabel("global"), "Default for new chats everywhere");
  assert.equal(scopeLabel("project"), "Default for new chats in this project");
});

test("the default is marked on its row (by id or alias), and on that row only", () => {
  const rows = (d: PickerDoc) => pickerGroups(d, null).flatMap((g) => g.rows).filter((r) => r.isDefault).map((r) => r.id);
  assert.deepEqual(rows(doc), ["inkling2-mini"]);
  // After Set default on qwen, the router answers chosen = its id: the mark moves.
  assert.deepEqual(rows({ ...doc, chosen: "qwen4-35b-a3b" }), ["qwen4-35b-a3b"]);
  const aliased: PickerDoc = { ...doc, chosen: "inkling-2-mini", models: doc.models.map((m) => (m.id === "inkling2-mini" ? { ...m, aliases: ["inkling-2-mini"] } : m)) };
  assert.deepEqual(rows(aliased), ["inkling2-mini"]);
  assert.deepEqual(rows({ ...doc, chosen: null }), []);
  assert.equal(modelFor(aliased.models, "INKLING-2-MINI")?.id, "inkling2-mini");
});

test("Settings' default model choices: titles with ids, aliases folded, live first, and a plain empty choice", () => {
  const titled: PickerDoc = {
    ...doc,
    models: [
      ...doc.models.map((m) => (m.id === "qwen4-35b-a3b" ? { ...m, title: "Qwen4 35B-A3B" } : m.id === "inkling2-mini" ? { ...m, title: "Inkling2 Mini", aliases: ["inkling-2-mini"] } : m)),
      { id: "inkling-2-mini", kind: "local", status: "live", title: "Inkling2 Mini" },
    ],
  };
  const o = defaultOptions(titled.models);
  assert.deepEqual(o.map((x) => x.label), [
    "Inkling2 Mini (inkling2-mini)",
    "Claude Opus (claude-opus)",
    "Claude Sonnet (claude-sonnet)",
    "dense-pi-abl",
    "flash-next",
    "Qwen4 35B-A3B (qwen4-35b-a3b)",
  ]);
  assert.equal(o[0].status, "live");
  assert.equal(o[1].status, "cloud");
  assert.equal(defaultName(titled, "inkling-2-mini"), "Inkling2 Mini");
  assert.equal(defaultName(titled, "gone-model"), "gone-model");
  assert.equal(defaultName(titled, null), null);
  assert.match(NO_DEFAULT, /whatever's loaded \(can change\)/);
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

// ── the switch preview (0.16.93): GET /v1/abhoth/plan, with times learned from past loads ──

// What the router answered for Inkling 2 Mini with Swift on both cards (17 Dec 2026's loads).
const inkling: ModelPlan = {
  model: "inkling2-mini",
  title: "Inkling 2 Mini",
  status: "cold",
  allowed: true,
  card: "B",
  unloads: [{ card: "B", model: "swift-qwen4-35b-a3b", title: "Swift" }],
  keepsServing: [{ card: "A", model: "swift-qwen4-35b-a3b", title: "Swift" }],
  restarts: ["B"],
  midReply: 0,
  order: [["B"]],
  estimate: { seconds: 45, low: 40, high: 50, samples: 2, source: "history" },
  minStaySeconds: 300,
};

test("the preview says where it goes, what unloads, who is mid-reply and how long it usually takes", () => {
  assert.equal(previewText(inkling), "Inkling 2 Mini → card B · unloads Swift from B, A keeps serving · nobody mid-reply · usually 40–50 s");
  assert.deepEqual(previewLines(inkling), [
    "Inkling 2 Mini → card B",
    "unloads Swift from B, A keeps serving",
    "nobody mid-reply",
    "usually 40–50 s (from the last 2 loads). Stays at least 5 min once loaded.",
  ]);
  // replies running on the card it takes: a count, and they finish first
  const busy = { ...inkling, midReply: 2, waits: ["2 replies running on card B finish first", "another switch is running"] };
  assert.match(previewText(busy), / · 2 replies running there finish first · /);
  assert.ok(previewLines(busy).includes("Would wait: another switch is running."));
});

test("estimates read as guesses, with where they come from", () => {
  const e = (seconds: number, low: number, high: number, samples: number, source: string, staggered = false) => ({ seconds, low, high, samples, source, staggered });
  assert.equal(estimateText(e(45, 40, 50, 2, "history")), "usually 40–50 s (from the last 2 loads)");
  assert.equal(estimateText(e(42, 42, 42, 1, "history")), "about 42 s (from 1 load)");
  assert.equal(estimateText(e(44, 44, 44, 1, "similar")), "about 44 s (timed on another card)");
  assert.equal(estimateText(e(90, 90, 90, 0, "config")), "about 1 min 30 s (a guess: not timed yet)");
  assert.equal(estimateText(e(90, 90, 90, 0, "config"), true), "about 1 min 30 s (a guess)");
  assert.equal(estimateText(e(199, 190, 210, 1, "history", true)), "about 3 min 10 s – 3 min 30 s (from 1 load, card by card)");
  assert.equal(secsText(109), "1 min 49 s");
  assert.equal(secsText(120), "2 min");
});

test("a switch row says how long once the router has timed it, and no time before", () => {
  const m = { id: "inkling2-mini", title: "Inkling 2 Mini", kind: "local", status: "cold", cold: "on_demand", canLoad: true, loadsOn: "B", replaces: "swift" };
  const d: PickerDoc = { models: [], cards: [{ id: "B", model: "swift", modelTitle: "Swift", online: true }] };
  assert.equal(switchText(m, d), "Takes card B: Swift unloads there.");
  assert.doesNotMatch(switchText(m, d), /\d+ ?s|min/);
  const timed = { ...m, loadEstimate: { seconds: 45, low: 40, high: 50, samples: 2, source: "history" } };
  assert.equal(switchText(timed, d), "Takes card B: Swift unloads there. Usually 40–50 s.");
  const guessed = { ...m, loadEstimate: { seconds: 90, low: 90, high: 90, samples: 0, source: "config" } };
  assert.equal(switchText(guessed, d), "Takes card B: Swift unloads there. About 1 min 30 s (a guess).");
});

test("a switch over both cards goes card by card, or says why it can't", () => {
  const both: ModelPlan = {
    ...inkling,
    model: "swift",
    title: "Swift",
    unloads: [
      { card: "B", model: "inkling2-mini", title: "Inkling 2 Mini" },
      { card: "A", model: "qwen4", title: "Qwen4 35B-A3B" },
    ],
    keepsServing: [],
    restarts: ["B", "A"],
    order: [["B"], ["A"]],
    estimate: { seconds: 199, low: 199, high: 199, samples: 1, source: "history", staggered: true },
  };
  const lines = previewLines(both);
  assert.equal(lines[0], "Swift → card B (cards B, then A, one at a time)");
  assert.equal(lines[1], "unloads Inkling 2 Mini from B and Qwen4 35B-A3B from A, one card keeps serving while the other switches");
  const tp: ModelPlan = { ...both, order: [["A", "B"]], together: "one server spans cards A and B (tensor parallel), so they restart together" };
  assert.ok(previewLines(tp).includes("All at once: one server spans cards A and B (tensor parallel), so they restart together."));
  // not allowed: just why
  assert.equal(previewText({ ...inkling, allowed: false, whyNot: "Only admins can load it." }), "Can't load Inkling 2 Mini now: Only admins can load it.");
  // live: nothing to switch
  assert.equal(previewText({ ...inkling, status: "live", serving: ["A", "B"] }), "Inkling 2 Mini is loaded on cards A and B: nothing to switch.");
});
