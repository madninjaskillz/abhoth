// Settings › Team's pure logic (src/features/settings/teamModel.ts).
import { test } from "node:test";
import assert from "node:assert/strict";
import { badgeText, bodyOf, emptyForm, formOf, modelText, nameError, removeLabel, toggle, type TeamAgentDoc } from "../src/features/settings/teamModel.ts";
import { SETTINGS_TABS, searchTabs, tabById, visibleTabs } from "../src/features/settings/settingsTabs.ts";

const artLead: TeamAgentDoc = {
  name: "art-lead",
  description: "Makes the pictures",
  model: "image",
  watches: ["image"],
  tools: ["generate_image", "edit_image"],
  prompt: "Do {{TASK}} in {{CWD}}",
  source: "edited",
  path: "/x/art-lead.md",
};

test("names: 1-40 of a-z, 0-9 and '-', not taken", () => {
  assert.equal(nameError("art-lead"), null);
  assert.equal(nameError("a1-b2"), null);
  assert.equal(nameError("x".repeat(40)), null);
  assert.ok(nameError(""));
  assert.ok(nameError("x".repeat(41)));
  assert.ok(nameError("Art"));
  assert.ok(nameError("art lead"));
  assert.ok(nameError("art_lead"));
  assert.match(nameError("art-lead", ["art-lead"])!, /already/);
});

test("the PUT body: trimmed, no source or path, tools null for all", () => {
  const f = formOf(artLead);
  assert.deepEqual(bodyOf(f), {
    name: "art-lead",
    description: "Makes the pictures",
    model: "image",
    watches: ["image"],
    tools: ["generate_image", "edit_image"],
    prompt: "Do {{TASK}} in {{CWD}}",
  });
  const all = bodyOf({ ...f, allTools: true, model: "  ", effort: "high", description: " d " });
  assert.equal(all.tools, null);
  assert.equal("model" in all, false, "an empty model is the Lead's: left out");
  assert.equal(all.effort, "high");
  assert.equal(all.description, "d");
  assert.equal("source" in all || "path" in all, false);
});

test("a member with tools null opens with All tools", () => {
  const f = formOf({ ...artLead, tools: null, model: undefined });
  assert.equal(f.allTools, true);
  assert.deepEqual(f.tools, []);
  assert.equal(f.model, "");
  assert.deepEqual(bodyOf(emptyForm()), { name: "", description: "", watches: [], tools: null, prompt: "" });
});

test("badges, remove labels and the model line", () => {
  assert.equal(badgeText("starter"), "starter");
  assert.equal(badgeText("edited"), "edited");
  assert.equal(badgeText("custom"), "custom");
  assert.equal(removeLabel("starter"), null);
  assert.equal(removeLabel("edited"), "Reset to built-in");
  assert.equal(removeLabel("custom"), "Delete");
  assert.equal(modelText(artLead), "image");
  assert.equal(modelText({ ...artLead, model: "" }), "the Lead's model");
});

test("toggle keeps the given order", () => {
  const all = ["llm", "image", "video", "music"];
  assert.deepEqual(toggle(["music"], "image", true, all), ["image", "music"]);
  assert.deepEqual(toggle(["image", "music"], "image", false, all), ["music"]);
  assert.deepEqual(toggle(["image"], "image", true, all), ["image"]);
  assert.deepEqual(toggle(["a"], "b", true), ["a", "b"]);
});

test("the Team tab (a pointer to the mode chip's Team section): admins, in This app, found by search", () => {
  const t = tabById("team")!;
  assert.equal(t.kind, "pane");
  assert.equal(t.group, "app");
  assert.ok(SETTINGS_TABS.some((x) => x.id === "team"));
  assert.equal(visibleTabs({ admin: false, desktop: false }).some((x) => x.id === "team"), false);
  const tabs = visibleTabs({ admin: true, desktop: false });
  for (const w of ["team", "teams", "art lead", "music lead", "agents"]) assert.ok(searchTabs(tabs, [], w).some((h) => h.tab.id === "team"), w);
});
