import { test } from "node:test";
import assert from "node:assert/strict";
import { opensInApp, overall, statusDot, statusText, type LauncherPart } from "../src/lib/parts.ts";

const part = (id: string, status: LauncherPart["status"]): LauncherPart => ({ id, name: id, description: "", url: `/${id}/`, status, detail: "" });

test("the button's dot is the worst part's", () => {
  assert.equal(overall([]), null);
  assert.equal(overall([part("a", "up"), part("b", "up")]), "up");
  assert.equal(overall([part("a", "up"), part("b", "unknown")]), "unknown");
  assert.equal(overall([part("a", "restarting"), part("b", "down"), part("c", "up")]), "down");
});

test("status dots and words", () => {
  assert.equal(statusDot("up"), "bg-success");
  assert.match(statusDot("restarting"), /animate-pulse/);
  assert.equal(statusDot("down"), "bg-destructive");
  assert.equal(statusText("down"), "not reachable");
  assert.equal(statusText("unknown"), "unknown");
});

test("only Glance opens inside the app", () => {
  assert.equal(opensInApp(part("glance", "up")), true);
  assert.equal(opensInApp(part("sothoth", "up")), false);
});
