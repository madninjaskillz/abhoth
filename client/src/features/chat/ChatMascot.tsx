import { useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";
import { Mascot } from "@/components/Mascot";
import type { Mood } from "@/lib/moods";
import { CHAT_MASCOT_INSET, CHAT_MASCOT_PAD, SOLID_TAGS, chatMascotSize, grow, overlaps, paints, type Box } from "@/lib/chatMascot";
import { cn } from "@/lib/utils";

/**
 * The large mascot in the chat's top-right corner, behind the transcript and not scrolling with
 * it. It shows the session's mood (lib/moods.ts chatMascotMood) and fades out while any message
 * text, code block, card or picture covers it, then back in when the corner is clear.
 * `scroller`: the transcript's scrolling element. `onShown`: whether it is visible now.
 */
export function ChatMascot({
  scroller,
  mood,
  onShown,
  onSize,
}: {
  scroller: RefObject<HTMLDivElement>;
  mood: Mood | null;
  onShown?: (shown: boolean) => void;
  onSize?: (width: number, size: number) => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  const [dims, setDims] = useState({ w: 0, h: 0 });
  const [covered, setCovered] = useState(false);
  const size = chatMascotSize(dims.w, dims.h);
  const schedule = useRef<() => void>(() => {});

  useEffect(() => {
    const el = scroller.current;
    if (!el) return;
    let frame = 0;
    const check = () => {
      frame = 0;
      const m = box.current;
      setCovered(m ? contentCovers(el, m.getBoundingClientRect()) : false);
    };
    const later = () => {
      if (!frame) frame = requestAnimationFrame(check);
    };
    schedule.current = later;
    const measure = () => {
      setDims((d) => (d.w === el.clientWidth && d.h === el.clientHeight ? d : { w: el.clientWidth, h: el.clientHeight }));
      later();
    };
    // The panel's size, the transcript's height (pictures loading, blocks opening), new or
    // streaming messages, and scrolling can all move content over the corner.
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    const watchContent = () => el.querySelectorAll(":scope > *").forEach((c) => ro.observe(c));
    watchContent();
    const mo = new MutationObserver(() => {
      watchContent();
      later();
    });
    mo.observe(el, { childList: true, subtree: true, characterData: true, attributes: true, attributeFilter: ["open", "class", "style"] });
    el.addEventListener("scroll", later, { passive: true });
    measure();
    return () => {
      ro.disconnect();
      mo.disconnect();
      el.removeEventListener("scroll", later);
      if (frame) cancelAnimationFrame(frame);
      schedule.current = () => {};
    };
  }, [scroller]);

  // A new size moves the mascot's edges: check again.
  useLayoutEffect(() => schedule.current(), [size]);

  const shown = size > 0 && !covered;
  useEffect(() => onShown?.(shown), [shown, onShown]);
  useEffect(() => onSize?.(dims.w, size), [dims.w, size, onSize]);

  if (size === 0) return null;
  return (
    <div
      ref={box}
      className={cn("chat-mascot pointer-events-none absolute z-0 select-none", !shown && "chat-mascot-hidden")}
      style={{ top: CHAT_MASCOT_INSET.top, right: CHAT_MASCOT_INSET.right, width: size, height: size }}
      aria-hidden
      data-testid="chat-mascot"
      data-shown={shown ? "true" : "false"}
      data-mood={mood ?? undefined}
      data-size={size}
    >
      <Mascot size={size} mood={mood} />
    </div>
  );
}

/** Whether anything drawn in the transcript `root` covers the mascot's `rect` (viewport px). */
export function contentCovers(root: HTMLElement, rect: Box): boolean {
  const zone = grow(rect, CHAT_MASCOT_PAD);
  // Top-level blocks first (the empty chat, each message); only those in the corner are walked.
  const blocks = root.querySelectorAll<HTMLElement>(":scope > *:not([data-transcript-items]), :scope > [data-transcript-items] > *");
  for (const b of blocks) {
    if (overlaps(zone, b.getBoundingClientRect())) {
      if (drawnIn(b, zone)) return true;
    }
  }
  return false;
}

/**
 * Whether `root` draws anything in `zone`: a line of text, or a box with a background or border
 * (a message bubble, code block, tool card, picture). Empty space in a wide block does not count,
 * so a short reply beside the mascot leaves it showing.
 */
function drawnIn(root: HTMLElement, zone: Box): boolean {
  const range = document.createRange();
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, {
    acceptNode(node) {
      if (node.nodeType === Node.TEXT_NODE) return /\S/.test(node.nodeValue ?? "") ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_REJECT;
      const el = node as Element;
      // Boxes away from the corner are skipped whole (a long reply is mostly away from it).
      if (!overlaps(zone, el.getBoundingClientRect())) return NodeFilter.FILTER_REJECT;
      const style = getComputedStyle(el);
      if (style.display === "none" || style.visibility === "hidden" || style.opacity === "0") return NodeFilter.FILTER_REJECT;
      return isSolid(el, style) ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_SKIP;
    },
  });
  // The root itself (a bubble) counts too.
  const rootStyle = getComputedStyle(root);
  if (isSolid(root, rootStyle) && overlaps(zone, root.getBoundingClientRect())) return true;
  for (let n = walker.nextNode(); n; n = walker.nextNode()) {
    if (n.nodeType !== Node.TEXT_NODE) return true;
    range.selectNodeContents(n);
    for (const r of range.getClientRects()) if (overlaps(zone, r)) return true;
  }
  return false;
}

function isSolid(el: Element, style: CSSStyleDeclaration): boolean {
  if (SOLID_TAGS.has(el.tagName.toUpperCase())) return true;
  if (paints(style.backgroundColor) || style.backgroundImage !== "none") return true;
  const sides = [
    [style.borderTopWidth, style.borderTopColor],
    [style.borderRightWidth, style.borderRightColor],
    [style.borderBottomWidth, style.borderBottomColor],
    [style.borderLeftWidth, style.borderLeftColor],
  ];
  return sides.some(([w, c]) => parseFloat(w) > 0 && style.borderStyle !== "none" && paints(c));
}
