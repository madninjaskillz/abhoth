/**
 * The mascot in the chat's input box (features/chat/ChatMascot.tsx): how big it is for the box,
 * and whether the text in the box covers it (then it fades out). Pure (no DOM), so plain node can
 * test it (test/chatMascot.test.ts).
 */

/** A rectangle in viewport pixels (a DOMRect has these fields). */
export interface Box {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

/** Text this close to the mascot counts as covering it (px). */
export const CHAT_MASCOT_PAD = 8;

/** The mascot's gap from the text field's right edge and from its top and bottom (px). */
export const CHAT_MASCOT_INSET = { right: 4, y: 2 };

/** The mascot's size (px) never goes above this, however tall the input grows. */
export const CHAT_MASCOT_MAX = 96;

/** Below this size its face cannot be read: it is not shown. */
export const CHAT_MASCOT_MIN = 24;

/** An empty box (nothing drawn: a collapsed element, an empty text line) covers nothing. */
export function isEmpty(b: Box): boolean {
  return !(b.right > b.left && b.bottom > b.top);
}

/** Whether `b` touches `a`, or comes within `pad` px of it. Empty boxes never do. */
export function overlaps(a: Box, b: Box, pad = 0): boolean {
  if (isEmpty(a) || isEmpty(b)) return false;
  return b.left < a.right + pad && b.right > a.left - pad && b.top < a.bottom + pad && b.bottom > a.top - pad;
}

/** Whether any of `boxes` covers the mascot (within `pad`). */
export function anyOverlap(mascot: Box, boxes: Iterable<Box>, pad = CHAT_MASCOT_PAD): boolean {
  for (const b of boxes) if (overlaps(mascot, b, pad)) return true;
  return false;
}

/** `b` grown by `pad` on every side. */
export function grow(b: Box, pad: number): Box {
  return { left: b.left - pad, top: b.top - pad, right: b.right + pad, bottom: b.bottom + pad };
}

/** The part of `b` inside `clip` (an empty box when they do not meet). */
export function clipTo(b: Box, clip: Box): Box {
  return { left: Math.max(b.left, clip.left), top: Math.max(b.top, clip.top), right: Math.min(b.right, clip.right), bottom: Math.min(b.bottom, clip.bottom) };
}

/**
 * The mascot's size (px) for a text field `height` px tall: as tall as the field less its inset
 * (one line of input gives a small mascot, a few lines a bigger one), never above
 * CHAT_MASCOT_MAX; 0 (not shown) when the field is too short to hold it.
 */
export function chatMascotSize(height: number): number {
  if (!(height > 0)) return 0;
  const size = Math.min(CHAT_MASCOT_MAX, Math.floor(height - 2 * CHAT_MASCOT_INSET.y));
  return size >= CHAT_MASCOT_MIN ? size : 0;
}

/**
 * Whether the text in the input box covers the mascot. `lines`: each drawn line of the text (the
 * typed text, or the placeholder while the box is empty), in viewport px as laid out, before
 * scrolling; `scrollTop`: how far the field has scrolled; `field`: the field's own box (lines
 * scrolled out of it are not drawn, so they cover nothing).
 */
export function textCovers(mascot: Box, lines: Iterable<Box>, field: Box, scrollTop = 0, pad = CHAT_MASCOT_PAD): boolean {
  for (const l of lines) {
    const shown = clipTo({ left: l.left, right: l.right, top: l.top - scrollTop, bottom: l.bottom - scrollTop }, field);
    if (overlaps(mascot, shown, pad)) return true;
  }
  return false;
}

/**
 * The input box's placeholder. A narrow box (a phone) gets a short one: the long one wraps there
 * and runs under the mascot, which would then never show in an empty box.
 */
export function composerPlaceholder(busy: boolean, narrow: boolean, brand: string): string {
  if (busy) return narrow ? "Queue a prompt…" : "Queue a prompt — it runs after the current turn…";
  return narrow ? `Ask ${brand}…` : `Ask ${brand}…  (Enter to send, Shift+Enter for a new line)`;
}
