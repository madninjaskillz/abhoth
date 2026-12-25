import { test } from "node:test";
import assert from "node:assert/strict";
import { FITTED, actualScale, clampView, maxScale, toggledScale, zoomTo } from "../src/features/chat/zoomModel.ts";

const box = { w: 1000, h: 800 };
const fitted = { w: 1000, h: 500 };
const natural = { w: 4000, h: 2000 };

test("the point under the cursor stays put while zooming", () => {
  const v = zoomTo(FITTED, 4, 200, 100, fitted, natural, box);
  assert.equal(v.scale, 4);
  // the image point at (200, 100) from the centre is drawn at x + 200 * scale
  assert.equal(v.x + 200 * 4, 200);
  assert.equal(v.y + 100 * 4, 100);
});

test("zoom stops at fitted and at the maximum, and fitted is centred", () => {
  const v = zoomTo({ scale: 3, x: 500, y: 200 }, 0.2, 50, 50, fitted, natural, box);
  assert.deepEqual(v, FITTED);
  assert.equal(zoomTo(FITTED, 1e6, 0, 0, fitted, natural, box).scale, maxScale(fitted, natural));
  assert.equal(maxScale(fitted, natural), 32);
  assert.equal(maxScale({ w: 16, h: 16 }, { w: 16, h: 16 }), 8);
});

test("dragging can't leave a gap, and a side that fits stays centred", () => {
  // at 1.5: 1500 x 750 in 1000 x 800
  assert.deepEqual(clampView({ scale: 1.5, x: 9999, y: 9999 }, fitted, box), { scale: 1.5, x: 250, y: 0 });
  assert.deepEqual(clampView({ scale: 1.5, x: -9999, y: 0 }, fitted, box), { scale: 1.5, x: -250, y: 0 });
});

test("double click: real size, 2x for an image already at it, and back", () => {
  assert.equal(actualScale(fitted, natural), 4);
  assert.equal(toggledScale(FITTED, fitted, natural), 4);
  assert.equal(toggledScale(FITTED, { w: 64, h: 64 }, { w: 64, h: 64 }), 2);
  assert.equal(toggledScale({ scale: 4, x: 0, y: 0 }, fitted, natural), 1);
});
