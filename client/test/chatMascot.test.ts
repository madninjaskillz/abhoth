// The mascot in the chat's input box: its size for the box, when the text covers it (it fades
// out), and the face it shows. Plain node.
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  CHAT_MASCOT_INSET, CHAT_MASCOT_MAX, CHAT_MASCOT_MIN, CHAT_MASCOT_PAD, anyOverlap, chatMascotSize, clipTo, composerPlaceholder, grow, isEmpty, overlaps, textCovers, type Box,
} from "../src/lib/chatMascot.ts";
import { chatMascotMood } from "../src/lib/moods.ts";

const box = (left: number, top: number, w: number, h: number): Box => ({ left, top, right: left + w, bottom: top + h });
// A 220 px box in the top right of a 1200 px wide area.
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

test("one line of input gives a small mascot, more lines a bigger one, up to a limit", () => {
  assert.equal(chatMascotSize(36), 36 - 2 * CHAT_MASCOT_INSET.y);
  assert.equal(chatMascotSize(80), 80 - 2 * CHAT_MASCOT_INSET.y);
  assert.equal(chatMascotSize(240), CHAT_MASCOT_MAX);
  const sizes = [20, 28, 36, 60, 100, 240].map((h) => chatMascotSize(h));
  for (let i = 1; i < sizes.length; i++) assert.ok(sizes[i] >= sizes[i - 1], `${sizes}`);
});

test("a field too short for a readable face shows no mascot", () => {
  assert.equal(chatMascotSize(CHAT_MASCOT_MIN + 2 * CHAT_MASCOT_INSET.y - 1), 0);
  assert.equal(chatMascotSize(0), 0);
  assert.equal(chatMascotSize(Number.NaN), 0);
});

// A one-line field 600 px wide at (100, 500), and the mascot at its right end.
const field = box(100, 500, 600, 36);
const inField = box(100 + 600 - CHAT_MASCOT_INSET.right - 32, 502, 32, 32);

test("short text leaves the mascot showing; text that reaches it covers it", () => {
  assert.equal(textCovers(inField, [box(104, 508, 200, 20)], field), false, "a short prompt");
  assert.equal(textCovers(inField, [box(104, 508, 560 - CHAT_MASCOT_PAD - 1, 20)], field), false, "just short of the pad");
  assert.equal(textCovers(inField, [box(104, 508, 560 - CHAT_MASCOT_PAD + 1, 20)], field), true, "within the pad");
  assert.equal(textCovers(inField, [box(104, 508, 590, 20)], field), true, "a long line (or a long placeholder)");
  assert.equal(textCovers(inField, [], field), false, "no text at all");
});

test("in a tall field, only a line at the mascot's height covers it", () => {
  const tall = box(100, 400, 600, 136);
  const m = box(100 + 600 - CHAT_MASCOT_INSET.right - 96, 400 + 136 - 2 - 96, 96, 96);
  assert.equal(textCovers(m, [box(104, 406, 590, 20)], tall), false, "a full first line, above it");
  assert.equal(textCovers(m, [box(104, 406, 590, 20), box(104, 426, 590, 20), box(104, 446, 100, 20)], tall), true, "the second line runs into it");
  assert.equal(textCovers(m, [box(104, 406, 100, 20), box(104, 426, 100, 20), box(104, 446, 100, 20)], tall), false, "short lines beside it");
});

test("lines scrolled out of the field cover nothing; scrolled into it they do", () => {
  // The fourth line is laid out below the field's bottom edge until the field scrolls.
  const line = box(104, 500 + 36 + 30, 590, 20);
  assert.equal(textCovers(inField, [line], field), false, "below the field: not drawn");
  assert.equal(textCovers(inField, [line], field, 60), true, "scrolled into view");
  assert.equal(textCovers(inField, [box(104, 508, 590, 20)], field, 60), false, "scrolled out above");
});

test("clipping keeps the part inside, or nothing", () => {
  assert.deepEqual(clipTo(box(0, 0, 100, 100), box(50, 50, 100, 100)), { left: 50, top: 50, right: 100, bottom: 100 });
  assert.equal(isEmpty(clipTo(box(0, 0, 10, 10), box(50, 50, 10, 10))), true);
});

test("the input box mascot's face: live while working, the last turn's when idle, sleepy before any", () => {
  assert.equal(chatMascotMood({ on: true, busy: false, live: null, last: null }), "sleepy");
  assert.equal(chatMascotMood({ on: true, busy: false, live: null, last: "happy" }), "happy");
  assert.equal(chatMascotMood({ on: true, busy: false, live: null, last: "sad" }), "sad");
  assert.equal(chatMascotMood({ on: true, busy: true, live: null, last: "happy" }), null, "neutral while a turn runs");
  assert.equal(chatMascotMood({ on: true, busy: true, live: "surprised", last: "happy" }), "surprised");
  assert.equal(chatMascotMood({ on: true, busy: true, live: "sleepy", last: null }), "sleepy");
  assert.equal(chatMascotMood({ on: false, busy: false, live: null, last: "angry" }), null, "moods off: neutral");
});

test("a narrow input box gets a short placeholder; a wide one the full hint", () => {
  assert.equal(composerPlaceholder(false, false, "Abhoth"), "Ask Abhoth…  (Enter to send, Shift+Enter for a new line)");
  assert.equal(composerPlaceholder(false, true, "Abhoth"), "Ask Abhoth…");
  assert.equal(composerPlaceholder(true, false, "Abhoth"), "Queue a prompt — it runs after the current turn…");
  assert.equal(composerPlaceholder(true, true, "Abhoth"), "Queue a prompt…");
});
