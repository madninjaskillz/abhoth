// Navigation in the phone layout (D160) through the browser history, so Android's back button
// (the webview goes back while it can) closes what is open, then returns to the first tab, then
// leaves the app.

import { useEffect, useRef, useState } from "react";

export const TABS = ["chat", "shared", "voice", "media", "admin"] as const;
export type Tab = (typeof TABS)[number];
export const HOME: Tab = "chat";

/** The tab a hash names: "#voice", "#shared/<key>" (what a notification opens). */
export function tabOfHash(hash: string): Tab {
  const h = hash.replace(/^#/, "").split("/")[0];
  return (TABS as readonly string[]).includes(h) ? (h as Tab) : HOME;
}

export function useTab(): [Tab, (t: Tab) => void] {
  const [tab, set] = useState<Tab>(() => tabOfHash(location.hash));
  useEffect(() => {
    const on = () => set(tabOfHash(location.hash));
    window.addEventListener("popstate", on);
    window.addEventListener("hashchange", on);
    return () => {
      window.removeEventListener("popstate", on);
      window.removeEventListener("hashchange", on);
    };
  }, []);
  const go = (t: Tab) => {
    if (t === tab) return;
    // At most one entry past the first tab: back from any tab goes to the first, then out.
    if (tab === HOME) history.pushState({ tab: t }, "", `#${t}`);
    else history.replaceState({ tab: t }, "", `#${t}`);
    set(t);
  };
  return [tab, go];
}

let marks = 0;

/**
 * An overlay (fullscreen viewer, sheet) that Android's back button closes: opening it adds a
 * history entry; back pops it and calls `onClose`; closing it from the page pops the entry.
 * The entry outlives React's immediate remount (StrictMode), so it is added once per opening.
 */
export function useBackClose(open: boolean, onClose: () => void) {
  const close = useRef(onClose);
  close.current = onClose;
  const mark = useRef<number | null>(null);
  const popped = useRef(false);
  const leaving = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => {
    if (!open) return;
    if (leaving.current) {
      // Remounted at once: the same opening, its entry still there.
      clearTimeout(leaving.current);
      leaving.current = null;
    } else {
      mark.current = ++marks;
      popped.current = false;
      history.pushState({ ...(history.state ?? {}), ov: mark.current }, "", location.href);
    }
    const on = () => {
      if (history.state?.ov === mark.current) return;
      popped.current = true;
      close.current();
    };
    window.addEventListener("popstate", on);
    return () => {
      window.removeEventListener("popstate", on);
      leaving.current = setTimeout(() => {
        leaving.current = null;
        if (!popped.current && history.state?.ov === mark.current) history.back();
      }, 0);
    };
  }, [open]);
}
