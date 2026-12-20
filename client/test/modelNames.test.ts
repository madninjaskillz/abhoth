// Short model names for the thinking label and the tabs (modelNames.ts has no imports).
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  clip,
  friendlyModelName,
  prettyModelId,
  sessionModel,
  tabModel,
  thinkingLabel,
  titleIndex,
  withModel,
  THINKING_NAME_MAX,
  TAB_NAME_MAX,
} from "../src/lib/modelNames.ts";

const titles = titleIndex([
  { id: "claude-opus", title: "Claude Opus" },
  { id: "inkling2-mini", title: "Inkling 2 Mini", aliases: ["inkling-2-mini"] },
  { id: "untitled" },
]);

test("ids read as words: no vendor, quantisation, format or date noise", () => {
  assert.equal(prettyModelId("caveling2-mini"), "Caveling 2 Mini");
  assert.equal(prettyModelId("claude-opus-5-5"), "Opus 5.5");
  assert.equal(prettyModelId("claude-sonnet-5-5-20261001"), "Sonnet 5.5");
  assert.equal(prettyModelId("qwen4-35b-a3b"), "Qwen 4 35B A3B");
  assert.equal(prettyModelId("openai/qwen3.8-27b-q4_k_m.gguf"), "Qwen 3.8 27B");
  assert.equal(prettyModelId("inkling2-mini-q8.ninfer"), "Inkling 2 Mini");
  assert.equal(prettyModelId("muse-glimmer-1.5-30b-awq"), "Muse Glimmer 1.5 30B");
  assert.equal(prettyModelId("GLM-5"), "GLM 5");
});

test("the router's title wins over the id, by id or alias; an unlisted id is tidied", () => {
  assert.equal(friendlyModelName("claude-opus", titles), "Claude Opus");
  assert.equal(friendlyModelName("inkling-2-mini", titles), "Inkling 2 Mini");
  assert.equal(friendlyModelName("openai/inkling2-mini", titles), "Inkling 2 Mini");
  assert.equal(friendlyModelName("untitled", titles), "Untitled");
  assert.equal(friendlyModelName("caveling2-mini", titles), "Caveling 2 Mini");
  assert.equal(friendlyModelName("caveling2-mini"), "Caveling 2 Mini");
});

test("no model, or a placeholder, names nothing", () => {
  for (const m of [null, undefined, "", "  ", "auto", "AUTO", "the model"]) assert.equal(friendlyModelName(m, titles), null);
});

test("the thinking label: streaming or done, with or without a model", () => {
  assert.equal(thinkingLabel(true), "thinking…");
  assert.equal(thinkingLabel(false), "thought");
  assert.equal(thinkingLabel(true, null, titles), "thinking…");
  assert.equal(thinkingLabel(false, "auto", titles), "thought");
  assert.equal(thinkingLabel(true, "claude-opus-5-5"), "Opus 5.5 thinking…");
  assert.equal(thinkingLabel(false, "caveling2-mini"), "Caveling 2 Mini thought");
  // The title, not the id.
  assert.equal(thinkingLabel(true, "claude-opus", titles), "Claude Opus thinking…");
  assert.equal(thinkingLabel(false, "inkling-2-mini", titles), "Inkling 2 Mini thought");
});

test("a long name is cut with an ellipsis so the label never wraps", () => {
  const long = "an-extremely-long-experimental-model-name-v2";
  const l = thinkingLabel(true, long);
  const name = l.slice(0, -" thinking…".length);
  assert.ok(name.endsWith("…"), l);
  assert.ok(name.length <= THINKING_NAME_MAX, l);
  assert.equal(clip("short", 10), "short");
  assert.equal(clip("abcdefghijk", 6), "abcde…");
});

test("tabs: the model in brackets, short; the full name and id for the tooltip", () => {
  const m = tabModel("caveling2-mini", titles);
  assert.deepEqual(m, { short: "Caveling 2 Mini", full: "Caveling 2 Mini (caveling2-mini)" });
  assert.equal(withModel("abhoth", m), "abhoth (Caveling 2 Mini)");
  assert.equal(withModel("Lead", tabModel("claude-opus", titles)), "Lead (Claude Opus)");
  assert.equal(withModel("Settings", tabModel(null, titles)), "Settings");
  assert.equal(tabModel("auto", titles), null);
  const long = tabModel("an-extremely-long-experimental-model-name", titles)!;
  assert.ok(long.short.length <= TAB_NAME_MAX && long.short.endsWith("…"), long.short);
  assert.equal(long.full, "An Extremely Long Experimental Model Name (an-extremely-long-experimental-model-name)");
});

test("a session's model: what answered, else what it asks for (auto names nothing)", () => {
  assert.equal(sessionModel({ model: "auto", servedModel: "caveling2-mini" }), "caveling2-mini");
  assert.equal(sessionModel({ model: "claude-opus", servedModel: null }), "claude-opus");
  assert.equal(sessionModel({ model: "auto" }), null);
  assert.equal(sessionModel(null, "qwen4"), "qwen4");
  assert.equal(sessionModel(null), null);
});
