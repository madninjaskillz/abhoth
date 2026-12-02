// The big mascot in the chat's corner: its size for the panel, when content covers it (it fades
// out), what counts as drawn, and the face it shows. Plain node.
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  CHAT_MASCOT_INSET, CHAT_MASCOT_NARROW, CHAT_MASCOT_PAD, SOLID_TAGS, anyOverlap, chatMascotSize, chatMascotSpace, emptyChatTop, grow, isEmpty, overlaps, paints, type Box,
} from "../src/lib/chatMascot.ts";
import { chatMascotMood } from "../src/lib/moods.ts";

const box = (left: number, top: number, w: number, h: number): Box => ({ left, top, right: left + w, bottom: top + h });
// A 220 px mascot in the top right of a 1200 px wide transcript.
const mascot = box(1200 - 24 - 220, 12, 220, 220);

test("a box over the mascot covers it", () => {
  assert.equal(overlaps(mascot, box(1000, 100, 50, 20)), true);
});

test("text beside or below the mascot does not cover it", () => {
  assert.equal(overlaps(mascot, box(16, 12, 700, 20)), false, "a short line to the left");
  assert.equal(overlaps(mascot, box(1000, 300, 150, 20)), false, "below");
});

test("content within the pad counts as covering, beyond it does not", () => {
  const left = mascot.left;
  assert.equal(overlaps(mascot, box(left - 40, 50, 40 - CHAT_MASCOT_PAD + 1, 20), CHAT_MASCOT_PAD), true);
  assert.equal(overlaps(mascot, box(left - 40, 50, 40 - CHAT_MASCOT_PAD - 1, 20), CHAT_MASCOT_PAD), false);
  // Touching edges with no pad is not an overlap.
  assert.equal(overlaps(mascot, box(left - 10, 50, 10, 20)), false);
});

test("empty boxes (collapsed elements, empty lines) never cover it", () => {
  assert.equal(isEmpty(box(1000, 100, 0, 20)), true);
  assert.equal(overlaps(mascot, box(1000, 100, 0, 20), 50), false);
  assert.equal(overlaps(mascot, box(1000, 100, 30, 0), 50), false);
});

test("any one of several boxes covering it is enough", () => {
  const clear = [box(16, 12, 500, 20), box(16, 40, 500, 20)];
  assert.equal(anyOverlap(mascot, clear), false);
  assert.equal(anyOverlap(mascot, [...clear, box(16, 70, 1150, 20)]), true, "a long line running under it");
  assert.equal(anyOverlap(mascot, []), false);
});

test("grow widens a box on every side", () => {
  assert.deepEqual(grow(box(10, 10, 10, 10), 5), { left: 5, top: 5, right: 25, bottom: 25 });
});

test("the mascot is big on a desktop and smaller on narrow panels and phones", () => {
  assert.equal(chatMascotSize(1400, 900), 220);
  assert.equal(chatMascotSize(800, 900), 180);
  assert.equal(chatMascotSize(500, 900), 140);
  assert.equal(chatMascotSize(360, 700), 104);
  const sizes = [1400, 1000, 800, 720, 600, 480, 400, 320].map((w) => chatMascotSize(w, 2000));
  for (let i = 1; i < sizes.length; i++) assert.ok(sizes[i] <= sizes[i - 1], `${sizes}`);
});

test("a short transcript shrinks the mascot, and one too short hides it", () => {
  assert.equal(chatMascotSize(1400, 200), 200 - CHAT_MASCOT_INSET.top - 36);
  assert.equal(chatMascotSize(1400, 100), 0);
  assert.equal(chatMascotSize(0, 0), 0);
});

test("a narrow empty chat starts its text under the mascot; a wide one beside it", () => {
  assert.equal(emptyChatTop(1200, 220), "3rem");
  assert.equal(emptyChatTop(CHAT_MASCOT_NARROW - 1, 104), `${104 + CHAT_MASCOT_INSET.top + 16}px`);
  assert.equal(emptyChatTop(360, 0), "3rem", "no mascot, no gap");
});

test("a short chat starts below the mascot: the space clears it and its pad", () => {
  for (const size of [220, 180, 140, 104]) {
    const space = chatMascotSpace(size);
    // The transcript pads 16 px; the first message starts at 16 + space.
    assert.ok(16 + space >= CHAT_MASCOT_INSET.top + size + CHAT_MASCOT_PAD, `${size}`);
    assert.ok(16 + space <= CHAT_MASCOT_INSET.top + size + CHAT_MASCOT_PAD + 16, `${size}: not much more`);
  }
  assert.equal(chatMascotSpace(0), 0, "no mascot, no space");
});

test("transparent colours draw nothing; real ones do", () => {
  for (const c of ["transparent", "rgba(0, 0, 0, 0)", "rgb(0 0 0 / 0)", "rgba(10, 20, 30, 0%)", "", null, undefined]) assert.equal(paints(c), false, String(c));
  for (const c of ["rgb(1, 2, 3)", "rgba(1, 2, 3, 0.12)", "rgb(1 2 3 / 25%)", "hsl(280 80% 88%)", "#fff"]) assert.equal(paints(c), true, c);
});

test("pictures, code blocks, tables and controls are solid content", () => {
  for (const t of ["IMG", "PRE", "TABLE", "VIDEO", "SVG", "BUTTON"]) assert.ok(SOLID_TAGS.has(t), t);
  assert.ok(!SOLID_TAGS.has("P") && !SOLID_TAGS.has("DIV") && !SOLID_TAGS.has("SPAN"));
});

test("the corner mascot's face: live while working, the last turn's when idle, sleepy before any", () => {
  assert.equal(chatMascotMood({ on: true, busy: false, live: null, last: null }), "sleepy");
  assert.equal(chatMascotMood({ on: true, busy: false, live: null, last: "happy" }), "happy");
  assert.equal(chatMascotMood({ on: true, busy: false, live: null, last: "sad" }), "sad");
  assert.equal(chatMascotMood({ on: true, busy: true, live: null, last: "happy" }), null, "neutral while a turn runs");
  assert.equal(chatMascotMood({ on: true, busy: true, live: "surprised", last: "happy" }), "surprised");
  assert.equal(chatMascotMood({ on: true, busy: true, live: "sleepy", last: null }), "sleepy");
  assert.equal(chatMascotMood({ on: false, busy: false, live: null, last: "angry" }), null, "moods off: neutral");
});
