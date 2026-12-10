import { useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";
import { Mascot } from "@/components/Mascot";
import type { Mood } from "@/lib/moods";
import { CHAT_MASCOT_INSET, chatMascotSize, textCovers } from "@/lib/chatMascot";
import { cn } from "@/lib/utils";

/** The text field's styles that decide where its lines break and how wide they are. */
const COPIED = [
  "boxSizing", "paddingTop", "paddingRight", "paddingBottom", "paddingLeft", "borderTopWidth", "borderRightWidth", "borderBottomWidth",
  "borderLeftWidth", "fontFamily", "fontSize", "fontWeight", "fontStyle", "fontVariant", "fontStretch", "letterSpacing", "wordSpacing",
  "lineHeight", "textTransform", "textIndent", "tabSize", "direction", "textAlign",
] as const;

/**
 * The mascot in the chat's input box: at the right end of the text field, behind the text, facing
 * left (towards what is typed). It shows the session's mood (lib/moods.ts chatMascotMood) and
 * fades out while the text in the box (what is typed, or the placeholder in an empty box) reaches
 * it, then back in when that end of the box is clear. It takes no clicks and no room: the field
 * keeps its full width, and typing, the placeholder, attachments and the buttons are as before.
 * `field`: the text field; it must sit in the same positioned parent as this. `text`: what the
 * field draws (its value, else its placeholder).
 */
export function ChatMascot({ field, text, mood }: { field: RefObject<HTMLTextAreaElement>; text: string; mood: Mood | null }) {
  const box = useRef<HTMLDivElement>(null);
  const mirror = useRef<HTMLDivElement>(null);
  const [height, setHeight] = useState(0);
  const [covered, setCovered] = useState(false);
  const size = chatMascotSize(height);
  const schedule = useRef<() => void>(() => {});

  useEffect(() => {
    const el = field.current;
    if (!el) return;
    let frame = 0;
    const check = () => {
      frame = 0;
      const m = box.current;
      const copy = mirror.current;
      if (!m || !copy) return setCovered(false);
      // The copy has the field's box, font and text, so its lines break where the field's do.
      const style = getComputedStyle(el);
      for (const k of COPIED) copy.style[k] = style[k];
      copy.style.width = `${el.offsetWidth}px`;
      // A scrollbar narrows the field's lines; the copy has none.
      const bar = el.offsetWidth - el.clientWidth - parseFloat(style.borderLeftWidth) - parseFloat(style.borderRightWidth);
      if (bar > 0) copy.style.paddingRight = `${parseFloat(style.paddingRight) + bar}px`;
      const node = copy.firstChild;
      if (!node) return setCovered(false);
      const range = document.createRange();
      range.selectNodeContents(node);
      setCovered(textCovers(m.getBoundingClientRect(), range.getClientRects(), el.getBoundingClientRect(), el.scrollTop));
    };
    const later = () => {
      if (!frame) frame = requestAnimationFrame(check);
    };
    schedule.current = later;
    const measure = () => {
      setHeight((h) => (h === el.clientHeight ? h : el.clientHeight));
      later();
    };
    // The field's size (the panel's width, more lines typed) and scrolling move text over it.
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    el.addEventListener("scroll", later, { passive: true });
    measure();
    return () => {
      ro.disconnect();
      el.removeEventListener("scroll", later);
      if (frame) cancelAnimationFrame(frame);
      schedule.current = () => {};
    };
  }, [field]);

  // New text or a new size moves the text's or the mascot's edges: check again.
  useLayoutEffect(() => schedule.current(), [text, size]);

  const shown = size > 0 && !covered;
  return (
    <>
      {/* The field's text again, not drawn, to measure where its lines end. */}
      <div ref={mirror} aria-hidden className="pointer-events-none invisible absolute left-0 top-0 select-none whitespace-pre-wrap break-words" data-testid="chat-mascot-measure">
        {text}
      </div>
      {size > 0 && (
        <div
          ref={box}
          className={cn("chat-mascot pointer-events-none absolute z-0 select-none", !shown && "chat-mascot-hidden")}
          style={{ right: CHAT_MASCOT_INSET.right, bottom: CHAT_MASCOT_INSET.y, width: size, height: size }}
          aria-hidden
          data-testid="chat-mascot"
          data-shown={shown ? "true" : "false"}
          data-mood={mood ?? undefined}
          data-size={size}
        >
          {/* The picture faces right; here it faces left, towards the text. */}
          <Mascot size={size} mood={mood} className="chat-mascot-flip" />
        </div>
      )}
    </>
  );
}
