// Restore tabs on launch (desktop.restoreTabs): which project tab comes to the front, and each
// project's editor tabs (files, diffs, HTML previews) reopened as they were. The conversations
// themselves are resumed by the server; terminals are new shells, so they are not kept.
// Plain functions over a storage, so plain node tests them.

export const TABS_KEY = "openorca.tabs";

/** The parts of localStorage used here (tests pass a Map-backed one). */
export interface TabStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

/** An editor tab as kept: enough to open it again. */
export interface SavedTab {
  wt: string;
  path: string;
  diff?: boolean;
  preview?: boolean;
}

export interface SavedProjectTabs {
  tabs: SavedTab[];
  /** The tab in front: "chat" or a tab key (`${wt}|${path}`). */
  center: string;
}

interface TabLike {
  key: string;
  wt: string;
  path: string;
  diff: boolean;
  preview?: boolean;
}

/** A reopened editor tab (the workspace's EditorTab). */
export interface RestoredTab extends TabLike {
  name: string;
  dirty: boolean;
}

/** At most this many editor tabs per project are kept. */
export const MAX_SAVED_TABS = 30;

function readAll(storage: TabStorage | undefined): Record<string, SavedProjectTabs> {
  if (!storage) return {};
  try {
    const v = JSON.parse(storage.getItem(TABS_KEY) ?? "{}");
    return v && typeof v === "object" && !Array.isArray(v) ? v : {};
  } catch {
    return {};
  }
}

/** Keep a project's editor tabs and the one in front (terminals are left out). */
export function saveTabs(storage: TabStorage | undefined, pid: string, tabs: TabLike[], center: string) {
  if (!storage) return;
  const all = readAll(storage);
  const kept = tabs.slice(-MAX_SAVED_TABS).map((t) => ({ wt: t.wt, path: t.path, ...(t.diff ? { diff: true } : {}), ...(t.preview ? { preview: true } : {}) }));
  const front = center === "chat" || kept.some((t) => `${t.wt}|${t.path}` === center) ? center : "chat";
  if (kept.length === 0 && front === "chat") delete all[pid];
  else all[pid] = { tabs: kept, center: front };
  try {
    storage.setItem(TABS_KEY, JSON.stringify(all));
  } catch {
    /* full or blocked: only a convenience */
  }
}

/** A project's kept editor tabs as the workspace holds them (none: nothing kept or unreadable). */
export function restoredTabs(storage: TabStorage | undefined, pid: string): { tabs: RestoredTab[]; center: string } | null {
  const saved = readAll(storage)[pid];
  if (!saved || !Array.isArray(saved.tabs)) return null;
  const seen = new Set<string>();
  const tabs = saved.tabs
    .filter((t) => t && typeof t.wt === "string" && typeof t.path === "string" && t.path !== "")
    .map((t): RestoredTab => ({
      key: `${t.wt}|${t.path}`,
      wt: t.wt,
      path: t.path,
      name: t.path.split("/").pop() || t.path,
      dirty: false,
      diff: !!t.diff,
      ...(t.preview ? { preview: true } : {}),
    }))
    .filter((t) => (seen.has(t.key) ? false : (seen.add(t.key), true)));
  const center = typeof saved.center === "string" && tabs.some((t) => t.key === saved.center) ? saved.center : "chat";
  return { tabs, center };
}

/** Forget a closed project's editor tabs. */
export function forgetTabs(storage: TabStorage | undefined, pid: string) {
  if (!storage) return;
  const all = readAll(storage);
  if (!(pid in all)) return;
  delete all[pid];
  try {
    storage.setItem(TABS_KEY, JSON.stringify(all));
  } catch {
    /* blocked */
  }
}

/**
 * The project tab to show first: the one `--resume <id>` opened (`focus`), else the last one
 * used (if still open), else the primary project, else the first.
 */
export function startTab<P extends { id: string; primary: boolean }>(list: P[], focus: string | null | undefined, remembered: string | null): P | undefined {
  return list.find((p) => p.id === focus) ?? list.find((p) => p.id === remembered) ?? list.find((p) => p.primary) ?? list[0];
}
