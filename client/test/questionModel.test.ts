// ask_user questions in the web UI (questionModel.ts imports only types): the options as rows,
// from a newer server's choices or an older one's "label — description" lines, and the answers.
import { test } from "node:test";
import assert from "node:assert/strict";
import { choiceForKey, multiAnswer, questionChoices, recommendedLabel } from "../src/features/chat/questionModel.ts";

test("a newer server's choices keep label and description apart, and the label is the answer", () => {
  const rows = questionChoices({
    options: ["Blue (Recommended) — Calm, and on brand", "Red — Loud"],
    choices: [{ label: "Blue (Recommended)", description: "Calm, and on brand" }, { label: "Red", description: " Loud " }],
  });
  assert.deepEqual(rows, [
    { label: "Blue", recommended: true, description: "Calm, and on brand", value: "Blue (Recommended)" },
    { label: "Red", recommended: false, description: "Loud", value: "Red" },
  ]);
});

test("an older server's lines are split for showing and sent back whole", () => {
  const rows = questionChoices({ options: ["Postgres — the default — battle tested", "SQLite"] });
  assert.equal(rows[0].label, "Postgres");
  assert.equal(rows[0].description, "the default — battle tested");
  assert.equal(rows[0].value, "Postgres — the default — battle tested");
  assert.deepEqual(rows[1], { label: "SQLite", recommended: false, description: "", value: "SQLite" });
  // Empty choices (a server that sends the field but nothing in it) fall back to the lines too.
  assert.equal(questionChoices({ options: ["A", "B"], choices: [] }).length, 2);
});

test("a trailing (Recommended) becomes a badge, in any case or brackets; a label of only that stays", () => {
  assert.deepEqual(recommendedLabel("Use tabs (recommended)"), { label: "Use tabs", recommended: true });
  assert.deepEqual(recommendedLabel("Use tabs [Recommended] "), { label: "Use tabs", recommended: true });
  assert.deepEqual(recommendedLabel("Recommended settings"), { label: "Recommended settings", recommended: false });
  assert.deepEqual(recommendedLabel("(Recommended)"), { label: "(Recommended)", recommended: false });
});

test("several picks join in option order, with typed text last", () => {
  const rows = questionChoices({ options: [], choices: [{ label: "S" }, { label: "M" }, { label: "L" }] });
  assert.equal(multiAnswer(rows, new Set([2, 0])), "S, L");
  assert.equal(multiAnswer(rows, new Set([1]), "  XL too "), "M, XL too");
  assert.equal(multiAnswer(rows, new Set()), "");
});

test("number keys pick the options that exist", () => {
  assert.equal(choiceForKey("1", 3), 0);
  assert.equal(choiceForKey("3", 3), 2);
  assert.equal(choiceForKey("4", 3), null);
  assert.equal(choiceForKey("0", 3), null);
  assert.equal(choiceForKey("a", 3), null);
});
