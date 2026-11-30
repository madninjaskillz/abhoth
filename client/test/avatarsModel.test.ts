// The Avatars tab's edit state: polls never overwrite unsaved edits; settings saves merge.
import { test } from "node:test";
import assert from "node:assert/strict";
import { auditLine, dirty, mergeSettings, savedEdit, streamSecretLine, syncEdit, type Edit } from "../src/features/router/forms/avatarsModel.ts";

type A = { id: string; listening: { followUpSeconds: number }; name: string };
const den = (f = 10, name = "Den"): A => ({ id: "den", listening: { followUpSeconds: f }, name });
const empty: Edit<A> = { sel: null, base: null, draft: null };

test("selecting an avatar loads the server copy, clean", () => {
  const e = syncEdit(empty, "den", den());
  assert.deepEqual(e.draft, den());
  assert.equal(dirty(e), false);
  assert.notEqual(e.draft, e.base, "draft and base are separate copies");
});

test("a poll does not overwrite an unsaved edit (the reported bug)", () => {
  let e = syncEdit(empty, "den", den());
  e = { ...e, draft: den(11) };
  assert.equal(dirty(e), true);
  const polled = syncEdit(e, "den", den(10));
  assert.equal(polled, e, "kept as it was");
  assert.equal(polled.draft!.listening.followUpSeconds, 11);
  // Even when the server copy changed meanwhile (someone else saved), the edit stays.
  assert.equal(syncEdit(e, "den", den(10, "Den 2")).draft!.listening.followUpSeconds, 11);
});

test("a clean editor follows the server, and keeps its identity when nothing changed", () => {
  const e = syncEdit(empty, "den", den());
  assert.equal(syncEdit(e, "den", den()), e);
  assert.equal(syncEdit(e, "den", den(12)).draft!.listening.followUpSeconds, 12);
});

test("another selection takes that avatar even with unsaved edits (the page asks first)", () => {
  const e = { ...syncEdit(empty, "den", den()), draft: den(11) };
  const k = syncEdit(e, "kitchen", { ...den(), id: "kitchen" });
  assert.equal(k.sel, "kitchen");
  assert.equal(dirty(k), false);
});

test("after a save the editor is clean, and the next poll keeps the saved value", () => {
  const e = savedEdit("den", den(11));
  assert.equal(dirty(e), false);
  assert.equal(syncEdit(e, "den", den(11)).draft!.listening.followUpSeconds, 11);
});

test("an edit undone by hand is clean again", () => {
  const e = { ...syncEdit(empty, "den", den()), draft: den(10) };
  assert.equal(dirty(e), false);
});

test("settings saves put only their own changes over the latest settings", () => {
  const initial = { haUrl: "a", publicUrl: "p", briefing: { enabled: false } };
  const latest = { haUrl: "a", publicUrl: "p", briefing: { enabled: true } }; // saved by the other box
  const edited = { ...initial, publicUrl: "p2" };
  assert.deepEqual(mergeSettings(latest, initial, edited), { haUrl: "a", publicUrl: "p2", briefing: { enabled: true } });
});

test("audit lines read as sentences (live row shapes)", () => {
  assert.equal(
    auditLine("turn", { source: "trigger", path: "model", models: ["qwen3.8-flash-next"], tools: ["look"], firstAudioMs: null, totalMs: 4031 }),
    "trigger model · qwen3.8-flash-next · tools look · first audio - · total 4.0 s",
  );
  assert.match(auditLine("turn", { source: "assist", path: "fast", totalMs: 90, heard: "lights on", said: "Den lights on." }), /heard "lights on" · said "Den lights on\."/);
  assert.equal(auditLine("look", { camera: "ha", model: "m", grabMs: 9, totalMs: 1878, ok: true }), "camera ha · m · grab 0.0 s · total 1.9 s");
  assert.equal(auditLine("ha.call.dry", { service: "light.turn_on", target: "light.den_lamp" }), "(dry run) light.turn_on light.den_lamp");
  assert.equal(
    auditLine("proactive.dry", { what: "rule: someone at the front", rooms: [{ area: "den", ok: true }], dryRun: true }),
    "(dry run) rule: someone at the front · rooms den",
  );
  assert.equal(auditLine("trigger", { room: "occupied", dryRun: true, prompt: "Doorbell." }), '(dry run) room occupied · "Doorbell."');
  assert.match(auditLine("stream.turn", { sttMs: 135, speechEndToFirstAudioMs: 2165, turn: { models: ["q"] } }), /STT 0\.1 s · speech end to first audio 2\.2 s · q/);
  assert.equal(auditLine("settings", "saved"), "saved");
  assert.match(auditLine("turn", { source: "assist", path: "model", totalMs: 900, textExpired: true }), /\(text expired\)$/);
});

test("the ESPHome secret line", () => {
  assert.equal(streamSecretLine("ws://r:8010/avatars/den/stream?key=<key>"), 'avatar_stream_url: "ws://r:8010/avatars/den/stream?key=<key>"');
  assert.equal(streamSecretLine("ws://r:8010/avatars/den/stream?key=<key>", "nya_x"), 'avatar_stream_url: "ws://r:8010/avatars/den/stream?key=nya_x"');
});
