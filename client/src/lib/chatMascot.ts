/**
 * The large mascot in the chat's top-right corner (features/chat/ChatMascot.tsx): how big it is
 * for the transcript's size, and whether anything in the transcript covers it (then it fades
 * out). Pure (no DOM), so plain node can test it (test/chatMascot.test.ts).
 */

/** A rectangle in viewport pixels (a DOMRect has these fields). */
export interface Box {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

/** Content this close to the mascot counts as covering it (px). */
export const CHAT_MASCOT_PAD = 8;

/** The mascot's gap from the transcript's top and right edges (px; the right clears a scrollbar). */
export const CHAT_MASCOT_INSET = { top: 12, right: 24 };

/** Below this transcript width the empty chat's text starts under the mascot instead of beside it. */
export const CHAT_MASCOT_NARROW = 640;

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

/**
 * The mascot's size (px) for a transcript `width` x `height`: big on a desktop, smaller on narrow
 * panels and phones; 0 (not shown) when the transcript is too short to hold it.
 */
export function chatMascotSize(width: number, height: number): number {
  if (width <= 0 || height <= 0) return 0;
  let size = width >= 1000 ? 220 : width >= 720 ? 180 : width >= 480 ? 140 : 104;
  const room = height - CHAT_MASCOT_INSET.top - 36;
  if (room < size) size = room;
  return size >= 72 ? Math.floor(size) : 0;
}

/** How far down the empty chat's text starts, so a narrow panel does not put it over the mascot. */
export function emptyChatTop(width: number, size: number): string {
  return size > 0 && width < CHAT_MASCOT_NARROW ? `${size + CHAT_MASCOT_INSET.top + 16}px` : "3rem";
}

/**
 * Room above the first message (px) so a short chat starts under the mascot (user messages sit on
 * the right, so the first one would cover it at once). It scrolls away with the chat; once the
 * chat is longer than the panel, messages pass over the corner and the mascot fades out.
 */
export function chatMascotSpace(size: number): number {
  // The transcript's own top padding (16 px) is already there.
  return size > 0 ? size + CHAT_MASCOT_INSET.top + CHAT_MASCOT_PAD - 16 + 4 : 0;
}

/** Whether a CSS colour draws anything ("transparent" and alpha 0 do not). */
export function paints(color: string | null | undefined): boolean {
  if (!color) return false;
  const c = color.trim().toLowerCase();
  if (c === "transparent" || c === "none" || c === "") return false;
  const m = c.match(/^rgba?\(([^)]*)\)$/);
  if (!m) return true;
  // rgba(r, g, b, a) or rgb(r g b / a)
  const parts = m[1].split(/[\s,/]+/).filter(Boolean);
  if (parts.length < 4) return true;
  const a = parts[3].endsWith("%") ? parseFloat(parts[3]) / 100 : parseFloat(parts[3]);
  return !(a <= 0);
}

/** Elements that are drawn content wherever they sit (not just their text). */
export const SOLID_TAGS = new Set(["IMG", "VIDEO", "CANVAS", "SVG", "PRE", "TABLE", "INPUT", "TEXTAREA", "IFRAME", "HR", "SELECT", "BUTTON"]);
