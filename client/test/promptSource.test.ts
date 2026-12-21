// The label under a user message in a shared session (remote tabs, remote.rs).
import { test } from "node:test";
import assert from "node:assert/strict";
import { promptSourceLabel } from "../src/features/chat/promptSource.ts";

test("prompts typed where you are get no label", () => {
  assert.equal(promptSourceLabel("web", false), null);
  assert.equal(promptSourceLabel("desktop", true), null);
  assert.equal(promptSourceLabel("", true), null);
  assert.equal(promptSourceLabel(undefined, false), null);
});

test("prompts from elsewhere in a shared session say where from", () => {
  // The web UI shows the desktop's prompts, the desktop's remote tab shows the web UI's.
  assert.equal(promptSourceLabel("desktop", false), "from the desktop");
  assert.equal(promptSourceLabel("web", true), "from the web");
  assert.equal(promptSourceLabel("phone", true), "from the phone");
  assert.equal(promptSourceLabel("tui", false), "from the tui");
});

test("a turn the Lead took by itself says no message came from you", () => {
  assert.match(promptSourceLabel("wake", false) ?? "", /woke it/);
  assert.match(promptSourceLabel("wake", true) ?? "", /woke it/);
});
