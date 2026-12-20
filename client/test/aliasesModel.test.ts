// Team models (LAYOUTS-V2.md 9.1): the alias dropdowns of the router admin's Layouts editor and
// the router-wide defaults, and Settings › Team's alias line (plain node, no DOM).
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  aliasKind, aliasNames, aliasOptions, aliasEditorHash, defaultAliases, defaultOptionLabel, defaultsEdit, layoutAliases, modelChoices, parseSetupHash, resolveAlias,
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
  assert.deepEqual(aliasNames(data), ["lead", "big", "fast", "image", "music", "custom", "art"]);
  assert.deepEqual(aliasNames(null), ["lead", "big", "fast", "image", "music"]);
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

test("the first option uses the default; a value set by hand is kept", () => {
  const defs = defaultAliases(data);
  const opts = aliasOptions(modelChoices(data, "image"), "", { label: defaultOptionLabel(defs.image) });
  assert.deepEqual(opts[0], ["", "use default (none: the name as given)"]);
  assert.deepEqual(aliasOptions(["a", "b"], "", { label: defaultOptionLabel(defs.lead) })[0], ["", "use default (claude-opus)"]);
  assert.deepEqual(aliasOptions(["a", "b"], "typed", { label: "not set" }).map(([v]) => v), ["", "typed", "a", "b"]);
});

test("an alias resolves to the layout's, then the default, then the name", () => {
  const defs = defaultAliases(data);
  const own = layoutAliases(data, "daily");
  assert.deepEqual(resolveAlias("big", own, defs), { model: "dense", source: "layout" });
  assert.deepEqual(resolveAlias("lead", own, defs), { model: "claude-opus", source: "default" });
  assert.deepEqual(resolveAlias("fast", own, defs), { model: "fast", source: "none" });
  // `lead` set nowhere: big's model, the layout's big first
  assert.deepEqual(resolveAlias("lead", own, {}), { model: "dense", source: "fallback" });
  assert.deepEqual(resolveAlias("lead", {}, { big: "swift" }), { model: "swift", source: "fallback" });
  assert.deepEqual(resolveAlias("lead", {}, {}), { model: "lead", source: "none" });
  assert.equal(defaultOptionLabel(undefined, "lead"), "use default (none: falls back to big)");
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
  assert.deepEqual(aliasLine({ layout: null, aliases: {}, sources: {} }, "lead", true), { alias: "lead", text: "lead → not set (passed on as a model name)", hash: "#setup/aliases" });
  assert.equal(aliasLine(null, "lead", true), null);
  // `lead` falls back to `big`: the router says so, or (an older router) the line works it out
  assert.deepEqual(aliasLine({ layout: "daily", aliases: { lead: "dense", big: "dense" }, sources: { lead: "fallback", big: "layout" } }, "lead", true), { alias: "lead", text: "lead → dense (fallback: big)", hash: "#setup/aliases" });
  assert.deepEqual(aliasLine({ layout: "daily", aliases: { big: "dense" } }, "lead", true), { alias: "lead", text: "lead → dense (fallback: big)", hash: "#setup/aliases" });
  assert.match(aliasLine({ error: "could not connect" }, "lead", true)!.text, /can't be asked: could not connect/);
  assert.equal(routerAdminLink("/sothoth/admin/", "#setup/aliases"), "/sothoth/admin/#setup/aliases");
  assert.equal(routerAdminLink(null, "#setup/aliases"), null);
});
