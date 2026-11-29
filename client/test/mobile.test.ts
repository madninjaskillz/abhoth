// The phone layout's pure parts (D160): the WAV the router's speech to text takes, the tab a
// link opens, and which router models are chat models.
import { test } from "node:test";
import assert from "node:assert/strict";
import { encodeWav, resample, RATE } from "../src/features/mobile/recorder.ts";
import { tabOfHash } from "../src/features/mobile/nav.ts";
import { chatModels, extOf, kindOfMime } from "../src/lib/app.ts";

test("speech is 16 kHz mono 16-bit PCM WAV", async () => {
  const wav = encodeWav(new Float32Array([0, 1, -1, 0.5]));
  const b = new DataView(await wav.arrayBuffer());
  const s = (o: number, n: number) => String.fromCharCode(...new Uint8Array(b.buffer, o, n));
  assert.equal(s(0, 4), "RIFF");
  assert.equal(s(8, 4), "WAVE");
  assert.equal(b.getUint16(22, true), 1);
  assert.equal(b.getUint32(24, true), RATE);
  assert.equal(b.getUint16(34, true), 16);
  assert.equal(b.getUint32(40, true), 8);
  assert.deepEqual([b.getInt16(44, true), b.getInt16(46, true), b.getInt16(48, true)], [0, 32767, -32768]);
  assert.equal(wav.type, "audio/wav");
});

test("a 48 kHz microphone is resampled to 16 kHz", () => {
  const x = new Float32Array(4800).map((_, i) => i / 4800);
  const y = resample(x, 48000);
  assert.equal(y.length, 1600);
  assert.ok(Math.abs(y[800] - 0.5) < 0.001);
  assert.equal(resample(x, RATE), x);
});

test("a link opens its tab; a notification's #shared/<key> opens Shared", () => {
  assert.equal(tabOfHash("#voice"), "voice");
  assert.equal(tabOfHash("#shared/abc%2F1"), "shared");
  assert.equal(tabOfHash(""), "chat");
  assert.equal(tabOfHash("#bench"), "chat");
});

test("chat models leave out the media models; files get their extension and kind", () => {
  assert.deepEqual(chatModels([{ id: "qwen" }, { id: "flux", kind: "image" }, { id: "m", kind: "llm" }]), ["qwen", "m"]);
  assert.equal(extOf("image/png"), "png");
  assert.equal(extOf("video/mp4"), "mp4");
  assert.equal(extOf("audio/mpeg"), "mp3");
  assert.equal(kindOfMime("video/mp4"), "video");
  assert.equal(kindOfMime("audio/mpeg"), "music");
});
