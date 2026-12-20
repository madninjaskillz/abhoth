// The chat's status strip: context meter, model and Lead mode (statusModel.ts has no imports).
import { test } from "node:test";
import assert from "node:assert/strict";
import { MODE_LINES, compactTokens, contextLevel, contextView, modeSwitch, modeView, modelLock, modelView, type StatusLike } from "../src/features/chat/statusModel.ts";

const base: StatusLike = {
  contextTokens: 41_200,
  contextWindow: 131_072,
  exact: true,
  systemTokens: 3_000,
  toolTokens: 5_000,
  historyTokens: 33_200,
  lastPromptTokens: 40_000,
  compactAt: 110_000,
  compactions: 0,
  model: "qwen3.8-27b",
  servedModel: "qwen3.8-27b",
  engine: "native",
  mode: "auto",
  leadChoice: null,
};

test("token counts are short", () => {
  assert.equal(compactTokens(950), "950");
  assert.equal(compactTokens(4_100), "4.1k");
  assert.equal(compactTokens(4_000), "4k");
  assert.equal(compactTokens(41_200), "41k");
  assert.equal(compactTokens(131_072), "131k");
  assert.equal(compactTokens(1_200_000), "1.2M");
  assert.equal(compactTokens(-5), "0");
});

test("the meter turns amber at 70 % and red at 90 %", () => {
  assert.equal(contextLevel(60, 100), "ok");
  assert.equal(contextLevel(70, 100), "warn");
  assert.equal(contextLevel(90, 100), "full");
  assert.equal(contextLevel(5, 0), "ok");
});

test("the context meter: used / window, ~ when estimated, compactions in the details", () => {
  const v = contextView(base)!;
  assert.equal(v.text, "41k / 131k");
  assert.equal(v.level, "ok");
  assert.ok(v.percent > 31 && v.percent < 32);
  assert.ok(v.details.some((l) => l.includes("System prompt ~3,000")));
  assert.ok(!v.details.some((l) => l.startsWith("Compacted")));
  const est = contextView({ ...base, exact: false, compactions: 2, lastCompaction: { before: 120_000, after: 30_000, at: "" } })!;
  assert.equal(est.text, "~41k / 131k");
  assert.ok(est.details.some((l) => l.startsWith("Compacted 2 times; last 120,000 → 30,000")));
  assert.equal(contextView({ ...base, contextWindow: 0 }), null);
  assert.equal(contextView(null), null);
});

test("the model: what answered; what was asked for when the router chose", () => {
  assert.equal(modelView(base)!.text, "qwen3.8-27b");
  assert.equal(modelView({ ...base, model: "auto" })!.text, "auto → qwen3.8-27b");
  assert.equal(modelView({ ...base, model: "auto" })!.asked, "auto");
  assert.equal(modelView({ ...base, model: "auto" })!.main, "qwen3.8-27b");
  assert.equal(modelView(base)!.asked, null);
  assert.equal(modelView({ ...base, servedModel: null })!.text, "qwen3.8-27b");
  assert.equal(modelView({ ...base, model: "QWEN3.8-27B" })!.text, "qwen3.8-27b");
  assert.match(modelView(base, "merged-x2-df2")!.title, /Profile merged-x2-df2/);
  assert.equal(modelView({ ...base, engine: "claude" })!.text, "Claude Code");
});

test("the Lead's mode: the project's choice, the per-request choice in auto, none for a bridge", () => {
  assert.equal(modeView(base)!.text, "auto");
  assert.equal(modeView({ ...base, leadChoice: "delegate" })!.text, "auto → delegate");
  assert.equal(modeView({ ...base, mode: "peer" })!.text, "peer");
  // Chosen in the picker, not applied yet: the choice shows, the title says so.
  const pending = modeView({ ...base, leadChoice: "delegate" }, "hands-on")!;
  assert.equal(pending.text, "hands-on");
  assert.match(pending.title, /next prompt/);
  assert.equal(modeView({ ...base, engine: "codex" }), null);
  assert.equal(modeView(null, "orchestrator")!.text, "orchestrator");
  assert.equal(modeView(null), null);
});

test("modelLock: local and remote tabs pick; bench runs, bridges and unstarted sessions do not", () => {
  // A remote tab has no flag of its own here: its picker goes to its server (remote.rs).
  assert.equal(modelLock({ engine: "native", started: true }), null);
  assert.equal(modelLock({ engine: null, started: true }), null);
  assert.match(modelLock({ readOnly: true, engine: "native", started: true }) ?? "", /bench run/);
  assert.match(modelLock({ engine: "claude", started: true }) ?? "", /bridge engine/);
  assert.match(modelLock({ engine: "codex", started: true }) ?? "", /bridge engine/);
  assert.match(modelLock({ engine: null, started: false }) ?? "", /once the session has started/);
  // A bench run says so even before it has a status.
  assert.match(modelLock({ readOnly: true, started: false }) ?? "", /bench run/);
});

test("the mode chip switches on a local tab without profiles or layouts (router mode)", () => {
  // Nothing about profiles goes in: the mode is a config setting with its own endpoint.
  const local = { remote: false, readOnly: false, primary: false, bridge: false };
  assert.deepEqual(modeSwitch(local), { switchable: true, why: null });
});

test("a mode chip that can't switch says why", () => {
  const local = { remote: false, readOnly: false, primary: false, bridge: false };
  const remote = modeSwitch({ ...local, remote: true });
  assert.equal(remote.switchable, false);
  assert.match(remote.why!, /another server/);
  const bench = modeSwitch({ ...local, readOnly: true });
  assert.equal(bench.switchable, false);
  assert.match(bench.why!, /bench run/);
  const bridge = modeSwitch({ ...local, bridge: true });
  assert.equal(bridge.switchable, false);
  assert.match(bridge.why!, /Claude Code and Codex/);
  const primary = modeSwitch({ ...local, primary: true });
  assert.equal(primary.switchable, false);
  assert.match(primary.why!, /startup session.*--mode/);
  // every refusal has a reason
  for (const k of ["remote", "readOnly", "primary", "bridge"] as const) {
    const r = modeSwitch({ ...local, [k]: true });
    assert.ok(!r.switchable && r.why && r.why.length > 10, k);
  }
});

test("every mode has a one-line description; team points at Settings › Team", () => {
  for (const m of ["auto", "hands-on", "orchestrator", "team", "peer"]) assert.ok(MODE_LINES[m], m);
  assert.equal(MODE_LINES.team, "A Lead hands work to the agent team (Settings › Team)");
});
