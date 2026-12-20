// The subscription engines' sign-in panels (src/sublogin.rs on the router): status lines, a Codex
// device-code sign-in's states and time left, and the check of a pasted Claude token.
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  checkedAgo, loginActive, phaseText, statusText, timeLeft, tokenProblem, type EngineLogin, type LoginRun,
} from "../src/features/router/forms/subscriptionModel.ts";

const base: EngineLogin = { signedIn: false, account: null, checkedAt: 1000, enabled: true, command: "codex", home: "/data/router/codex/home" };
const run = (state: LoginRun["state"], extra: Partial<LoginRun> = {}): LoginRun => ({
  id: 1, state, startedAt: 1000, expiresAt: 1900, by: "router-key:ops#1", ...extra,
});

test("the status line says who is signed in, or why nobody can tell", () => {
  assert.equal(statusText(base), "Signed out");
  assert.equal(
    statusText({ ...base, signedIn: true, account: { kind: "chatgpt", email: "op@example.com", plan: "pro" } }),
    "Signed in as op@example.com (pro)",
  );
  assert.equal(statusText({ ...base, signedIn: true, account: { method: "oauth_token" } }), "Signed in with a saved token");
  assert.equal(statusText({ ...base, signedIn: true, account: { method: "claude.ai", email: "a@b.c", plan: "max", org: "Op" } }), "Signed in as a@b.c (max, Op)");
  assert.equal(statusText({ ...base, signedIn: null, error: "could not start" }), "Unknown: could not start");
});

test("when it was checked", () => {
  assert.equal(checkedAgo(1000, 1010), "checked just now");
  assert.equal(checkedAgo(1000, 1000 + 180), "checked 3 min ago");
  assert.equal(checkedAgo(1000, 1000 + 7200), "checked 2 h ago");
  assert.equal(checkedAgo(2000, 1000), "checked just now", "a clock behind the router's");
});

test("a sign-in is followed until it ends", () => {
  assert.equal(loginActive(null), false);
  assert.equal(loginActive(run("starting")), true);
  assert.equal(loginActive(run("waiting", { url: "https://auth.openai.com/codex/device", code: "ABCD-1234" })), true);
  for (const s of ["signedIn", "failed", "expired", "cancelled"] as const) assert.equal(loginActive(run(s)), false, s);
  assert.match(phaseText(run("waiting")), /approve the code/);
  assert.equal(phaseText(run("failed", { message: "boom" })), "The sign-in failed: boom");
  assert.equal(phaseText(run("expired")), "The code expired.");
  assert.equal(timeLeft(run("waiting"), 1000), "15:00");
  assert.equal(timeLeft(run("waiting"), 1895), "0:05");
  assert.equal(timeLeft(run("waiting"), 1900), null);
});

test("a pasted token is checked before it is sent", () => {
  const t = `sk-ant-oat01-${"a".repeat(40)}`;
  assert.equal(tokenProblem(t), null);
  assert.equal(tokenProblem(`  ${t}\n`), null);
  assert.match(tokenProblem("") ?? "", /Paste/);
  assert.match(tokenProblem(`sk-ant-api03-${"a".repeat(40)}`) ?? "", /API key/);
  assert.match(tokenProblem("hello") ?? "", /does not look like/);
  assert.match(tokenProblem(`${t} more`) ?? "", /one line/);
});
