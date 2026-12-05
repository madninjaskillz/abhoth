import { create } from "zustand";
import type { LiveEvent } from "@/store/session";
import {
  applyDelta, applyEntry, emptyTranscript, fromWire, loadAutoClose, loadView, saveAutoClose, saveView,
  type AgentDelta, type AgentEntry, type AgentTranscriptState, type AgentTranscriptWire, type AgentView, type TabState,
} from "./agentTabs";

const TAB_KEY = "openorca.agentTab";
const CLOSED_KEY = "openorca.agentTabsClosed";
/** Closed tabs kept per project (oldest forgotten first). */
const MAX_CLOSED = 200;

/** The chosen tabs survive a reload of this browser tab (sessionStorage; nothing when it is blocked). */
function loadSelected(): Record<string, string | null> {
  try {
    const raw = typeof sessionStorage === "undefined" ? null : sessionStorage.getItem(TAB_KEY);
    const v = raw ? JSON.parse(raw) : null;
    return v && typeof v === "object" ? v : {};
  } catch {
    return {};
  }
}

function saveSelected(v: Record<string, string | null>) {
  try {
    sessionStorage.setItem(TAB_KEY, JSON.stringify(v));
  } catch {
    /* blocked: the choice lasts for this page */
  }
}

/** Closed tabs, per project, survive a reload of this browser tab like the chosen ones. */
function loadClosed(): Record<string, string[]> {
  try {
    const raw = typeof sessionStorage === "undefined" ? null : sessionStorage.getItem(CLOSED_KEY);
    const v = raw ? JSON.parse(raw) : null;
    if (!v || typeof v !== "object") return {};
    return Object.fromEntries(Object.entries(v).filter(([, ids]) => Array.isArray(ids))) as Record<string, string[]>;
  } catch {
    return {};
  }
}

function saveClosed(v: Record<string, string[]>) {
  try {
    sessionStorage.setItem(CLOSED_KEY, JSON.stringify(v));
  } catch {
    /* blocked: closed tabs stay closed for this page */
  }
}

const without = (ids: string[] | undefined, drop: string[]) => (ids ?? []).filter((x) => !drop.includes(x));

/**
 * The strip's view and "close finished tabs automatically" (remembered per browser), each
 * project's chosen tab (null = the main chat) and its closed tabs. Closing a tab only hides it:
 * the agent stays in the bars view and in the strip's Closed menu, which opens it again.
 */
export const useAgentUi = create<{
  view: AgentView;
  setView: (v: AgentView) => void;
  selected: Record<string, string | null>;
  select: (pid: string, agentId: string | null) => void;
  autoClose: boolean;
  setAutoClose: (on: boolean) => void;
  closed: Record<string, string[]>;
  /** Hide tabs (the open one goes back to the main chat). */
  close: (pid: string, agentIds: string[]) => void;
  /** Show closed tabs again. */
  reopen: (pid: string, agentIds: string[]) => void;
  /** Finished while the user was reading them: closed once another tab is chosen. */
  closeOnLeave: Record<string, string[]>;
  markCloseOnLeave: (pid: string, agentId: string) => void;
  /** Each project's helpers' tab states as last seen (what auto-close compares against). */
  seen: Record<string, Record<string, TabState>>;
  setSeen: (pid: string, seen: Record<string, TabState>) => void;
}>((set) => ({
  view: loadView(),
  setView: (view) => {
    saveView(view);
    set({ view });
  },
  selected: loadSelected(),
  select: (pid, agentId) =>
    set((s) => {
      const selected = { ...s.selected, [pid]: agentId };
      saveSelected(selected);
      // Leaving a tab whose agent finished while it was open closes it now.
      const prev = s.selected[pid];
      const leaving = prev && prev !== agentId && s.closeOnLeave[pid]?.includes(prev) ? prev : null;
      if (!leaving) return { selected };
      const closed = { ...s.closed, [pid]: [...without(s.closed[pid], [leaving]), leaving].slice(-MAX_CLOSED) };
      saveClosed(closed);
      return { selected, closed, closeOnLeave: { ...s.closeOnLeave, [pid]: without(s.closeOnLeave[pid], [leaving]) } };
    }),
  autoClose: loadAutoClose(),
  setAutoClose: (on) => {
    saveAutoClose(on);
    set(on ? { autoClose: on } : { autoClose: on, closeOnLeave: {} });
  },
  closed: loadClosed(),
  close: (pid, ids) =>
    set((s) => {
      if (!ids.length) return s;
      const closed = { ...s.closed, [pid]: [...without(s.closed[pid], ids), ...ids].slice(-MAX_CLOSED) };
      saveClosed(closed);
      const out: Partial<typeof s> = { closed, closeOnLeave: { ...s.closeOnLeave, [pid]: without(s.closeOnLeave[pid], ids) } };
      const cur = s.selected[pid];
      if (cur && ids.includes(cur)) {
        out.selected = { ...s.selected, [pid]: null };
        saveSelected(out.selected);
      }
      return out;
    }),
  reopen: (pid, ids) =>
    set((s) => {
      if (!ids.length) return s;
      const closed = { ...s.closed, [pid]: without(s.closed[pid], ids) };
      saveClosed(closed);
      return { closed };
    }),
  closeOnLeave: {},
  markCloseOnLeave: (pid, id) =>
    set((s) => (s.closeOnLeave[pid]?.includes(id) ? s : { closeOnLeave: { ...s.closeOnLeave, [pid]: [...(s.closeOnLeave[pid] ?? []), id] } })),
  seen: {},
  setSeen: (pid, seen) => set((s) => ({ seen: { ...s.seen, [pid]: seen } })),
}));

const key = (pid: string, agentId: string) => `${pid}|${agentId}`;

/**
 * Transcripts of the sub-agents whose tabs were opened, kept live from the project's events.
 * Events for agents nobody opened are dropped; ones that arrive while a transcript loads are
 * held and folded in after it (repeats drop by entry number and stream position).
 */
export const useAgentTranscripts = create<{ map: Record<string, AgentTranscriptState> }>(() => ({ map: {} }));

const loading = new Map<string, LiveEvent[]>();

export function agentTranscriptKey(pid: string, agentId: string) {
  return key(pid, agentId);
}

/** Opened transcripts of a project (to reload after a reconnect). */
export function openedAgents(pid: string): string[] {
  const prefix = pid + "|";
  return Object.keys(useAgentTranscripts.getState().map)
    .filter((k) => k.startsWith(prefix))
    .map((k) => k.slice(prefix.length));
}

function put(k: string, s: AgentTranscriptState) {
  useAgentTranscripts.setState((st) => ({ map: { ...st.map, [k]: s } }));
}

function fold(s: AgentTranscriptState, ev: LiveEvent): AgentTranscriptState {
  if (ev.type === "agentEntry") return applyEntry(s, ev.data as AgentEntry);
  if (ev.type === "agentDelta") return applyDelta(s, ev.data as AgentDelta);
  return s;
}

export function beginLoad(pid: string, agentId: string) {
  const k = key(pid, agentId);
  loading.set(k, []);
  if (!useAgentTranscripts.getState().map[k]) put(k, emptyTranscript());
}

export function finishLoad(pid: string, agentId: string, wire: AgentTranscriptWire | null, error?: string) {
  const k = key(pid, agentId);
  const held = loading.get(k) ?? [];
  loading.delete(k);
  if (!wire) {
    put(k, { ...emptyTranscript(), loaded: true, error: error ?? "This agent's transcript is not available (it may belong to a session that has since stopped)." });
    return;
  }
  let s = fromWire(wire);
  for (const ev of held) s = fold(s, ev);
  put(k, s);
}

/** A project's live events: the agent ones go to the transcripts that are open. */
export function routeAgentEvents(pid: string, events: LiveEvent[]) {
  let map: Record<string, AgentTranscriptState> | null = null;
  for (const ev of events) {
    if (ev.type !== "agentEntry" && ev.type !== "agentDelta") continue;
    const k = key(pid, (ev.data as { agentId?: string })?.agentId ?? "");
    const held = loading.get(k);
    if (held) {
      held.push(ev);
      continue;
    }
    const cur: AgentTranscriptState | undefined = (map ?? useAgentTranscripts.getState().map)[k];
    if (!cur || !cur.loaded || cur.error) continue;
    const next = fold(cur, ev);
    if (next !== cur) map = { ...(map ?? useAgentTranscripts.getState().map), [k]: next };
  }
  if (map) useAgentTranscripts.setState({ map });
}

/** Forget a project's transcripts (its session restarted or the tab closed). */
export function dropAgentTranscripts(pid: string) {
  const prefix = pid + "|";
  useAgentTranscripts.setState((st) => ({ map: Object.fromEntries(Object.entries(st.map).filter(([k]) => !k.startsWith(prefix))) }));
}
