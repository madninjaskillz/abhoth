// Team models (LAYOUTS-V2.md 9.1): the alias dropdowns of the router admin's Layouts editor and
// the router-wide defaults, and Settings › Team's alias line (plain node, no DOM).
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  aliasKind, aliasNames, deprecatedAlias, aliasOptions, aliasEditorHash, defaultAliases, defaultOptionLabel, defaultsEdit, defaultsSummary, defaultsValue, layoutAliases, modelChoices, parseSetupHash, resolveAlias, resolvedText,
  servedNames, withLayoutAliases,
} from "../src/features/router/forms/aliasesModel.ts";
import { aliasLine, routerAdminLink } from "../src/features/settings/teamModel.ts";
import type { Obj } from "../src/features/router/forms/formModel.ts";

const data: Obj = {
  model_aliases: { lead: "claude-opus", big: "swift", custom: "swift" },
  models: {
    swift: { title: "Swift" },
    dense: { kind: "llm" },
    "qwen-image": { kind: "image" },
    jeveration: { kind: "image" },
    "clip-l": { kind: "image", role: "text_encoder" },
    sa3: { kind: "music" },
    kokoro: { kind: "tts" },
  },
  routes: { "dense-27b": { targets: [] } },
  upstreams: { openai: { kind: "openai", models: ["gpt-9"] } },
  layouts: {
    daily: { cards: {}, model_aliases: { big: "dense", image: "qwen-image", art: "jeveration" } },
    music: { cards: {} },
  },
};

const gateway: Obj = {
  deployments: [{ name: "swift" }, { name: "inkling-2-mini" }],
  claude: { enabled: true, routes: { "claude-opus": "opus", "claude-sonnet": "sonnet" } },
  codex: { enabled: false, routes: { "gpt-codex": "default" } },
};

test("every starter alias is offered, then the ones the config defines", () => {
  // `lead` only where it is still set (deprecated: the team sets its lead model)
  assert.deepEqual(aliasNames(data), ["big", "fast", "image", "music", "lead", "custom", "art"]);
  assert.deepEqual(aliasNames(null), ["big", "fast", "image", "music"]);
  assert.equal(deprecatedAlias("lead"), true);
  assert.equal(deprecatedAlias("big"), false);
  assert.equal(aliasKind("lead"), "llm");
  assert.equal(aliasKind("image"), "image");
  assert.equal(aliasKind("custom"), null);
});

test("the dropdowns are filtered by the alias's kind", () => {
  const served = servedNames(gateway);
  assert.deepEqual(served, ["swift", "inkling-2-mini", "claude-opus", "claude-sonnet"]);
  // chat: chat models, routes, Cloud models and router.json's names (the Claude engine's)
  assert.deepEqual(modelChoices(data, "lead", served), ["claude-opus", "claude-sonnet", "dense", "dense-27b", "gpt-9", "inkling-2-mini", "swift"]);
  assert.deepEqual(modelChoices(data, "fast", served), modelChoices(data, "big", served));
  // image: image models only, never a component
  assert.deepEqual(modelChoices(data, "image", served), ["jeveration", "qwen-image"]);
  assert.deepEqual(modelChoices(data, "music", served), ["sa3"]);
  // an alias of no known kind: anything
  assert.ok(modelChoices(data, "custom", served).includes("kokoro"));
  assert.ok(modelChoices(data, "custom", served).includes("claude-opus"));
});

test("a layout's options: use default (X), then auto, then the models; a value set by hand is kept", () => {
  const defs = defaultAliases(data);
  const opts = aliasOptions(modelChoices(data, "image"), "", { label: defaultOptionLabel(defs.image) });
  assert.deepEqual(opts[0], ["", "use default (auto)"]);
  assert.deepEqual(opts[1], ["auto", "auto (whatever is loaded)"]);
  assert.deepEqual(aliasOptions(["a", "b"], "", { label: defaultOptionLabel(defs.lead) })[0], ["", "use default (claude-opus)"]);
  assert.deepEqual(aliasOptions(["a", "b"], "typed", { label: "x" }).map(([v]) => v), ["", "auto", "typed", "a", "b"]);
  // a default set to auto reads so
  assert.equal(defaultOptionLabel("auto", "big"), "use default (auto)");
  assert.equal(defaultOptionLabel(undefined, "lead", { big: "swift" }), "use default (falls back to big: swift)");
});

test("the defaults' options: auto (also what unset means) first, then the models; chosen, it is written as auto", () => {
  const opts = aliasOptions(["a", "b"], "", null);
  assert.deepEqual(opts, [["auto", "auto (whatever is loaded)"], ["a", "a"], ["b", "b"]]);
  // an explicit "auto" is not listed twice
  assert.deepEqual(aliasOptions(["a"], "AUTO", null).map(([v]) => v), ["auto", "a"]);
  assert.equal(defaultsValue({}, "fast"), "auto");
  assert.equal(defaultsValue({ fast: "auto" }, "fast"), "auto");
  assert.equal(defaultsValue({ fast: "x" }, "fast"), "x");
  assert.deepEqual(defaultsEdit({ big: "auto", fast: "" }), { path: ["model_aliases"], value: { big: "auto" } });
});

test("an alias resolves to the layout's, then the default, then (lead) big's, then auto", () => {
  const defs = defaultAliases(data);
  const own = layoutAliases(data, "daily");
  assert.deepEqual(resolveAlias("big", own, defs), { model: "dense", source: "layout" });
  assert.deepEqual(resolveAlias("lead", own, defs), { model: "claude-opus", source: "default" });
  assert.deepEqual(resolveAlias("fast", own, defs), { model: "auto", source: "auto" });
  // `lead` set nowhere: big's model, the layout's big first
  assert.deepEqual(resolveAlias("lead", own, {}), { model: "dense", source: "fallback" });
  assert.deepEqual(resolveAlias("lead", {}, { big: "swift" }), { model: "swift", source: "fallback" });
  assert.deepEqual(resolveAlias("lead", {}, {}), { model: "auto", source: "auto" });
  assert.equal(defaultOptionLabel(undefined, "lead"), "use default (auto)");
  // explicit auto: a layout's beats the default, a default's applies where the layout is silent
  assert.deepEqual(resolveAlias("big", { big: "auto" }, { big: "glimmer" }), { model: "auto", source: "layout" });
  assert.deepEqual(resolveAlias("big", {}, { big: "Auto" }), { model: "auto", source: "default" });
  assert.deepEqual(resolveAlias("lead", { big: "auto" }, {}), { model: "auto", source: "fallback" });
  assert.equal(resolvedText(resolveAlias("big", { big: "auto" }, {})), "from this layout: auto (whatever is loaded)");
  assert.equal(resolvedText(resolveAlias("fast", {}, {})), "not set anywhere: auto (whatever is loaded)");
  assert.equal(defaultsSummary(["lead", "big", "fast"], { big: "swift", fast: "auto" }), "lead → (fallback: big, swift) · big → swift · fast → auto (whatever is loaded)");
  assert.deepEqual(layoutAliases(data, "music"), {});
});

test("saving writes the layout's non-empty aliases and the defaults as one table", () => {
  const v = withLayoutAliases({ title: "Daily", cards: {} }, { big: "dense", lead: "", image: "  " });
  assert.deepEqual(v, { title: "Daily", cards: {}, model_aliases: { big: "dense" } });
  // all set back to "use default": the table goes
  assert.deepEqual(withLayoutAliases({ cards: {}, model_aliases: { big: "x" } }, { big: "" }), { cards: {} });
  assert.deepEqual(defaultsEdit({ lead: "claude-opus", big: "" }), { path: ["model_aliases"], value: { lead: "claude-opus" } });
  assert.deepEqual(defaultsEdit({ lead: "" }), { path: ["model_aliases"], value: null });
});

test("links into the Setup tab open the layout or the defaults", () => {
  assert.deepEqual(parseSetupHash("#setup/layouts/daily"), { tab: "setup", focus: { kind: "layout", id: "daily" } });
  assert.deepEqual(parseSetupHash("#setup/aliases"), { tab: "setup", focus: { kind: "aliases" } });
  assert.deepEqual(parseSetupHash("#setup"), { tab: "setup", focus: null });
  assert.deepEqual(parseSetupHash("#store"), { tab: "store", focus: null });
  assert.equal(aliasEditorHash("layout", "daily"), "#setup/layouts/daily");
  assert.equal(aliasEditorHash("default", "daily"), "#setup/aliases");
});

test("Settings › Team shows where the Lead's model comes from", () => {
  const a = { layout: "daily", aliases: { lead: "claude-opus", big: "dense" }, sources: { lead: "default", big: "layout" } };
  assert.deepEqual(aliasLine(a, "lead", true), { alias: "lead", text: "lead → claude-opus (default)", hash: "#setup/aliases" });
  assert.deepEqual(aliasLine(a, "big"), { alias: "big", text: "big → dense (from layout daily)", hash: "#setup/layouts/daily" });
  // a model that is no alias: nothing; the Lead's alias unset: say so, with the defaults' link
  assert.equal(aliasLine(a, "claude-sonnet"), null);
  assert.deepEqual(aliasLine({ layout: null, aliases: {}, sources: {} }, "lead", true), { alias: "lead", text: "lead → not set (the default model)", hash: "#setup/aliases" });
  // auto (0.17.7): set to auto or nowhere, what is loaded now or that nothing is; `model: auto` itself
  const auto = { layout: "daily", aliases: { big: "muse-glimmer-1.5-30b" }, sources: { big: "auto", fast: "auto" }, autoChat: "muse-glimmer-1.5-30b" };
  assert.equal(aliasLine(auto, "big")!.text, "big → muse-glimmer-1.5-30b (auto: loaded now)");
  assert.equal(aliasLine(auto, "fast")!.text, "fast → nothing loaded now (auto: the default model)");
  assert.equal(aliasLine(auto, "auto")!.text, "auto → muse-glimmer-1.5-30b (loaded now)");
  assert.equal(aliasLine({ ...auto, autoChat: null }, "auto")!.text, "auto → nothing loaded now (the default model)");
  assert.equal(aliasLine(null, "lead", true), null);
  // `lead` falls back to `big`: the router says so, or (an older router) the line works it out
  assert.deepEqual(aliasLine({ layout: "daily", aliases: { lead: "dense", big: "dense" }, sources: { lead: "fallback", big: "layout" } }, "lead", true), { alias: "lead", text: "lead → dense (fallback: big)", hash: "#setup/aliases" });
  assert.deepEqual(aliasLine({ layout: "daily", aliases: { big: "dense" } }, "lead", true), { alias: "lead", text: "lead → dense (fallback: big)", hash: "#setup/aliases" });
  assert.match(aliasLine({ error: "could not connect" }, "lead", true)!.text, /can't be asked: could not connect/);
  assert.equal(routerAdminLink("/sothoth/admin/", "#setup/aliases"), "/sothoth/admin/#setup/aliases");
  assert.equal(routerAdminLink(null, "#setup/aliases"), null);
});
