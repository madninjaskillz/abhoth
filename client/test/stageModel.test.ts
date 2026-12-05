// Keep-in-RAM staging: the admin view's words and numbers (plain node).
import { test } from "node:test";
import assert from "node:assert/strict";
import { agoMs, canEvict, copyRate, fmtGB, stageSummary, stageUsage, stateLabel, type StagedFile } from "../src/features/router/stageModel.ts";

const file = (extra: Partial<StagedFile> = {}): StagedFile => ({
  path: "/mnt/ramdisk/qwen4/S2.gguf", dir: "/mnt/ramdisk/qwen4", name: "S2.gguf", model: "qwen4-35b-a3b", engine: "llamacpp",
  source: "/mnt/Archive/models/qwen4-35b-a3b/S2.gguf", sourceBytes: 21_800_000_000, state: "in-ram", bytes: 21_800_000_000,
  verified: true, inUse: false, ...extra,
});

test("usage is the tmpfs against its cap, and RAM over the floor", () => {
  const u = stageUsage({ server: "dt", configured: true, area: { path: "/mnt/ramdisk", size_gib: 23, min_free_gib: 16, copy_streams: 4 }, usedBytes: 21_800_000_000, memAvailable: 185 * 1024 ** 3 });
  assert.equal(u.cap, 23 * 1024 ** 3);
  assert.equal(u.pct, 88);
  assert.equal(u.ramOver, 169 * 1024 ** 3);
  assert.equal(u.underFloor, false);
  const low = stageUsage({ server: "dt", configured: true, area: { path: "/r", size_gib: 10, min_free_gib: 16, copy_streams: 4 }, memAvailable: 8 * 1024 ** 3 });
  assert.equal(low.underFloor, true);
  assert.equal(stageUsage({ server: "x", configured: false }).pct, 0);
});

test("states read as words; only an idle copy that is there can be evicted", () => {
  assert.equal(stateLabel(file()), "in RAM, SHA-256 checked");
  assert.equal(stateLabel(file({ verified: false })), "in RAM (no SHA256SUMS to check)");
  assert.equal(stateLabel(file({ state: "copying", copiedBytes: 12_300_000_000 })), "copying 12.3 GB of 21.8 GB");
  assert.match(stateLabel(file({ state: "on-disk" })), /from disk/);
  assert.match(stateLabel(file({ state: "missing" })), /next start copies it/);
  assert.equal(canEvict(file()), true);
  assert.equal(canEvict(file({ inUse: true })), false);
  assert.equal(canEvict(file({ state: "missing" })), false);
  assert.equal(canEvict(file({ state: "on-disk" })), false);
});

test("times, sizes, rates and the model page's line", () => {
  const now = 1_000_000_000_000;
  assert.equal(agoMs(null, now), "never");
  assert.equal(agoMs(now - 30_000, now), "just now");
  assert.equal(agoMs(now - 10 * 60_000, now), "10 min ago");
  assert.equal(agoMs(now - 5 * 3600_000, now), "5 h ago");
  assert.equal(agoMs(now - 3 * 86400_000, now), "3 d ago");
  assert.equal(fmtGB(21_800_000_000), "21.8 GB");
  assert.equal(fmtGB(undefined), "–");
  assert.equal(copyRate(file({ copySeconds: 100 })), "218 MB/s");
  assert.equal(copyRate(file()), null);
  assert.equal(stageSummary({ from: "/mnt/Archive/models/q", ram: ["S2.gguf"] }), "kept in RAM: S2.gguf (copied from /mnt/Archive/models/q before the engine starts)");
  assert.match(stageSummary({ from: "/a", ram: ["*"] }), /every file of the set/);
});
