// Project overrides (D157): every setting is global; the open project overrides a few, listed in
// one short "This project" list.
import { test } from "node:test";
import assert from "node:assert/strict";
import { notYet, overrideOf, resetLabel, rowOverridable, summary, type OverridesDoc } from "../src/features/settings/overridesModel.ts";
import { SETTINGS_TABS, pickTab, tabById, visibleTabs } from "../src/features/settings/settingsTabs.ts";

const doc: OverridesDoc = {
  overridable: [
    { key: "engine", label: "Agent engine", why: "w", tab: "agent", backing: "engine" },
    { key: "profile", label: "Model (inference profile)", why: "w", tab: "general", backing: "profile" },
    { key: "lmStudio.models", label: "Model", why: "w", tab: "connection", backing: "setting" },
    { key: "mode", label: "Agent mode", why: "w", tab: "agent", backing: "mode" },
    { key: "permissions.autoApproveReadOnly", label: "Approve read-only tools", why: "w", tab: "agent", backing: "setting" },
    { key: "permissions.autoApproveAll", label: "Approve every tool", why: "w", tab: "agent", backing: "setting" },
    { key: "toolSet", label: "Tool set", why: "w", tab: "tools", backing: "value" },
  ],
  overrides: [
    { key: "mode", label: "Agent mode", tab: "agent", backing: "mode", value: "plan", display: "plan", globalDisplay: "the profile's own" },
    { key: "permissions.autoApproveAll", label: "Approve every tool", tab: "agent", backing: "setting", value: true, display: "on", globalDisplay: "off" },
  ],
  dormant: [],
};

test("only setting-backed keys get the row button; footer choices and values don't", () => {
  assert.equal(rowOverridable(doc, "lmStudio.models"), true);
  assert.equal(rowOverridable(doc, "permissions.autoApproveAll"), true);
  assert.equal(rowOverridable(doc, "mode"), false);
  assert.equal(rowOverridable(doc, "toolSet"), false);
  assert.equal(rowOverridable(doc, "lmStudio.baseUrl"), false, "a global-only setting");
  assert.equal(rowOverridable(undefined, "lmStudio.models"), false, "no project open");
});

test("the list says what is overridden and how to undo it", () => {
  assert.equal(overrideOf(doc, "permissions.autoApproveAll")?.display, "on");
  assert.equal(overrideOf(doc, "lmStudio.models"), undefined);
  assert.equal(summary(doc, "webshop"), "webshop overrides 2 settings; everything else is global.");
  assert.equal(summary({ ...doc, overrides: [] }, "webshop"), "webshop uses the global settings.");
  assert.equal(resetLabel({ backing: "setting" }), "Reset to global");
  assert.equal(resetLabel({ backing: "mode" }), "Use the global choice");
});

test("the empty list links to the tabs where the rest can be overridden", () => {
  assert.deepEqual(notYet({ ...doc, overrides: [] }), [
    { tab: "connection", labels: ["Model"] },
    { tab: "agent", labels: ["Approve read-only tools", "Approve every tool"] },
  ]);
  assert.deepEqual(notYet(doc), [
    { tab: "connection", labels: ["Model"] },
    { tab: "agent", labels: ["Approve read-only tools"] },
  ]);
});

test("This project is a tab for anyone with an open project, first in the list", () => {
  const user = { admin: false, desktop: false };
  assert.ok(!visibleTabs(user).some((t) => t.id === "this-project"));
  const ids = visibleTabs({ ...user, project: true }).map((t) => t.id);
  assert.equal(ids[0], "this-project");
  assert.equal(tabById("overrides")?.id, "this-project");
  assert.equal(pickTab("project", visibleTabs({ ...user, project: true })), "this-project");
  assert.equal(SETTINGS_TABS.find((t) => t.id === "this-project")?.kind, "pane");
});
