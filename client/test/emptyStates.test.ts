// Empty engine lists are never dead ends (2026-11 report: "No engines yet: add one under
// Engines" with no way to do it). Every empty state in This Machine and Local Engines offers
// an action, and the desktop's own views never send people to the router admin's screens.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const read = (p: string) => readFileSync(new URL(`../src/features/${p}`, import.meta.url), "utf8");

test("no empty engine list is only a sentence", () => {
  const files = ["machine/MachineApp.tsx", "machine/LocalEnginesPane.tsx", "machine/AddEngine.tsx", "router/forms/InventoryForms.tsx"];
  for (const f of files) {
    const s = read(f);
    assert.doesNotMatch(s, /add one under Engines/, f);
    assert.doesNotMatch(s, /Add one in Servers & layouts/, f);
    assert.doesNotMatch(s, /add one from the Engine store, or a manual one/, f);
  }
});

test("each empty state carries its action", () => {
  const inv = read("router/forms/InventoryForms.tsx");
  for (const id of ["inv-engines-empty", "inv-card-engines-empty"]) assert.match(inv, new RegExp(`data-testid="${id}"`), id);
  assert.match(inv, /data-testid="inv-add-engine"/);
  assert.match(inv, /data-testid="inv-card-add-engine"/);
  const pane = read("machine/LocalEnginesPane.tsx");
  for (const id of ["le-managed-empty", "le-unmanaged-empty"]) assert.match(pane, new RegExp(`<EmptyEngines[^>]*onPick=\{pick\}[^>]*testid="${id}"`), id);
  assert.match(pane, /data-testid="le-cloud-empty-add"/);
  const app = read("machine/MachineApp.tsx");
  assert.match(app, /<EmptyEngines[^>]*onPick=\{onPick\}[^>]*testid="machine-running-empty"/);
  assert.match(app, /<InventoryForms single onAddEngine=/);
  const add = read("machine/AddEngine.tsx");
  for (const id of ["add-engine-detect", "add-engine-store", "add-engine-unmanaged", "detect-again"]) assert.match(add, new RegExp(`data-testid="${id}"`), id);
});

test("the desktop's single-machine view says This PC, the router admin keeps its own words", () => {
  const inv = read("router/forms/InventoryForms.tsx");
  // every "Servers & layouts" sits in the router admin's branch of a `single ?` choice
  for (const line of inv.split("\n").filter((l) => l.includes("Servers & layouts"))) assert.match(line, /single \?/, line.trim());
  assert.match(inv, /single \? "This PC & cards" : "Servers & cards"/);
});
