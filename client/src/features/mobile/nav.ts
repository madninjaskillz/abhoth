// Navigation in the phone layout (D160). Android's back button closes what is open, then
// returns to the first tab, then leaves the app.
//
// In the Android app the back button asks the page first (`window.abhothBack`, called by
// AbhothBridge.kt): history entries are no good there, as the webview skips entries a page added
// without a recent tap (a viewer that opens when a slow result arrives). In a browser the same
// is done through the history.

import { useEffect, useRef, useState } from "react";

export const TABS = ["chat", "shared", "voice", "media", "admin"] as const;
export type Tab = (typeof TABS)[number];
export const HOME: Tab = "chat";

declare global {
  interface Window {
    /** Android's back button: true when the page handled it. */
    abhothBack?: () => boolean;
  }
}

/** The tab a hash names: "#voice", "#shared/<key>" (what a notification opens). */
export function tabOfHash(hash: string): Tab {
  const h = hash.replace(/^#/, "").split("/")[0];
  return (TABS as readonly string[]).includes(h) ? (h as Tab) : HOME;
}

const native = () => typeof window !== "undefined" && window.abhothApp?.platform === "android";

/** What is open, newest last; the back button closes the newest. */
const open: { close: () => void }[] = [];
let tabBack: (() => boolean) | null = null;

/** Android's back button (AbhothBridge.kt): close the newest overlay, else go to the first tab. */
export function handleBack(): boolean {
  const top = open.pop();
  if (top) {
    top.close();
    return true;
  }
  return tabBack ? tabBack() : false;
}

if (typeof window !== "undefined") window.abhothBack = handleBack;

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
    // The browser: at most one entry past the first tab. The app: no entries (handleBack).
    if (tab === HOME && !native()) history.pushState({ tab: t }, "", `#${t}`);
    else history.replaceState({ tab: t }, "", `#${t}`);
    set(t);
  };
  const goRef = useRef(go);
  goRef.current = go;
  useEffect(() => {
    tabBack = () => {
      if (tabOfHash(location.hash) === HOME) return false;
      goRef.current(HOME);
      return true;
    };
    return () => {
      tabBack = null;
    };
  }, []);
  return [tab, go];
}

let marks = 0;

/**
 * An overlay (fullscreen viewer, sheet) that the back button closes. In a browser opening it
 * adds a history entry, back pops it and calls `onClose`, and closing it from the page pops the
 * entry (once per opening, React's immediate remount included).
 */
export function useBackClose(isOpen: boolean, onClose: () => void) {
  const close = useRef(onClose);
  close.current = onClose;
  const mark = useRef<number | null>(null);
  const popped = useRef(false);
  const leaving = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => {
    if (!isOpen) return;
    if (native()) {
      const entry = { close: () => close.current() };
      open.push(entry);
      return () => {
        const i = open.indexOf(entry);
        if (i >= 0) open.splice(i, 1);
      };
    }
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
  }, [isOpen]);
}
