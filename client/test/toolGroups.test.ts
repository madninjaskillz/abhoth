// The Tools tab's collapsible groups: their headers, and which start open.
import { test } from "node:test";
import assert from "node:assert/strict";
import { fixFor, groupHeader, openGroups } from "../src/features/tools/toolsModel.ts";

test("a group's header counts its tools and sums up their modes", () => {
  assert.deepEqual(groupHeader("Media", ["allow", "ask", "allow", "allow", "ask", "allow"]), { title: "Media · 6 tools", modes: "4 Always · 2 Ask" });
  assert.deepEqual(groupHeader("Git", ["off"]), { title: "Git · 1 tool", modes: "1 Off" });
  assert.deepEqual(groupHeader("Empty", []), { title: "Empty · 0 tools", modes: "" });
});

test("groups start collapsed; remembered, filtered and deep-linked ones open", () => {
  const groups = [
    { group: "Files", tools: [{ name: "read_file" }] },
    { group: "Media", tools: [{ name: "generate_image" }, { name: "speak" }] },
  ];
  assert.deepEqual([...openGroups(groups, [], "", null)], []);
  assert.deepEqual([...openGroups(groups, ["Files", "Gone"], "", null)], ["Files"]);
  assert.deepEqual([...openGroups(groups, [], "", "generate_image")], ["Media"]);
  assert.deepEqual([...openGroups(groups, [], "img", null)].sort(), ["Files", "Media"]);
});

test("a tool with no engine says why, and its fix goes to the right place", () => {
  const none = { available: false, reason: "No speech engine in Local Engines.", fix: { kind: "add-engine" as const, engineKind: "tts" } };
  assert.deepEqual(fixFor(none, true), { label: "Add a speech engine", tab: "local-engines/add/tts" });
  const router = { available: false, reason: "No video engine: the Sothoth Router has none.", fix: { kind: "router" as const, engineKind: "video" } };
  assert.deepEqual(fixFor(router, true), { label: "Open Sothoth Router admin", tab: "inference" });
  assert.deepEqual(fixFor(router, true, false), { label: "Add a video engine on your Sothoth Router (its Engine store).", tab: null });
  assert.deepEqual(fixFor(router, false), { label: "Ask your router admin to add a video engine.", tab: null });
  const shim = { available: true, reason: "Images go to http://x:8189/v1: retired.", fix: { kind: "use-router" as const, engineKind: "image" } };
  assert.deepEqual(fixFor(shim, true), { label: "Use Sothoth Router instead", tab: null, action: "use-router" });
  assert.equal(fixFor({ available: true }, true), null);
  assert.equal(fixFor(null, true), null);
});

test("deep links name the tool or the engine kind to add", async () => {
  const { toolFromTab, addEngineKind } = await import("../src/features/settings/settingsTabs.ts");
  assert.equal(toolFromTab("tools/generate_image"), "generate_image");
  assert.equal(toolFromTab("images"), "generate_image");
  assert.equal(toolFromTab("tools"), null);
  assert.equal(addEngineKind("local-engines/add/tts"), "tts");
  assert.equal(addEngineKind("local-engines"), null);
});
