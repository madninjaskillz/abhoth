// The agent strip's two views (bars, tabs), the tab model (and closing tabs), and a sub-agent's transcript as chat
// items. Only type imports, so plain node runs the tests.
import type { ChatItem, LiveAgent } from "@/store/session";

// ── the view toggle ──────────────────────────────────────────────────────────

export type AgentView = "bars" | "tabs";

export const VIEW_KEY = "openorca.agentView";

/** Where the choice is kept (localStorage in the browser; tests pass their own). */
export interface ViewStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

function browserStorage(): ViewStorage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null; // blocked site data
  }
}

/** The remembered view; bars when nothing (or something unknown) is stored, or storage is blocked. */
export function loadView(storage: ViewStorage | null = browserStorage()): AgentView {
  try {
    return storage?.getItem(VIEW_KEY) === "tabs" ? "tabs" : "bars";
  } catch {
    return "bars";
  }
}

export function saveView(view: AgentView, storage: ViewStorage | null = browserStorage()): void {
  try {
    storage?.setItem(VIEW_KEY, view);
  } catch {
    /* private window: the choice lasts for this page only */
  }
}

// ── the tab model ────────────────────────────────────────────────────────────

export type TabState = "running" | "waiting" | "done" | "failed" | "idle";

export interface AgentTab {
  id: string;
  letter: string;
  label: string;
  isLead: boolean;
  state: TabState;
  /** 0..100 while running with a known progress; null otherwise. */
  pct: number | null;
  /** The model it runs on (what served it, else what it asks for); null when not known. */
  model: string | null;
  /** "? waiting for Lead" while it waits on an answer to its question; null otherwise. */
  waiting: string | null;
}

/**
 * What a background agent waiting on an answer shows in its tab and bar ("? waiting for Lead",
 * "? waiting for Agent A"); null when it has no open question (BACKGROUND-AGENTS.md).
 */
export function waitingLabel(a: Pick<LiveAgent, "question" | "waitingOn">): string | null {
  if (!a.question) return null;
  return `? waiting for ${a.waitingOn?.trim() || "Lead"}`;
}

/** Placeholders that name no model. */
const noModel = (m: string | null | undefined) => {
  const t = m?.trim() ?? "";
  return t === "" || t.toLowerCase() === "auto" ? null : t;
};

/** An agent's status word as a tab state. */
export function tabState(status: string): TabState {
  switch (status.toLowerCase()) {
    case "running":
      return "running";
    case "pending":
    case "waiting":
      return "waiting";
    case "completed":
    case "completedpartial":
      return "done";
    case "failed":
    case "cancelled":
      return "failed";
    default:
      return "idle";
  }
}

/** An agent's status word for display: the server's enum names (e.g. "CompletedPartial") as words. */
export function statusLabel(status: string): string {
  switch (status.toLowerCase()) {
    case "completedpartial":
      return "partial";
    default:
      return status.replace(/([a-z])([A-Z])/g, "$1 $2");
  }
}

/**
 * One tab per agent, the Lead first (running while the session is busy). `leadModel`: the
 * session's model, for a Lead that names none.
 */
export function buildTabs(agents: LiveAgent[], busy: boolean, leadModel?: string | null): AgentTab[] {
  const lead = agents.find((a) => a.isLead);
  // Helpers by letter, so a tab stays put when its agent finishes (the bars list running ones first).
  const helpers = agents.filter((a) => !a.isLead).sort((a, b) => (a.letter || "").localeCompare(b.letter || ""));
  const ordered = [...(lead ? [lead] : []), ...helpers];
  return ordered.map((a) => {
    const state = a.isLead ? (busy ? "running" : "idle") : tabState(a.status);
    const pct = state === "running" && a.progress != null ? Math.round(Math.max(0, Math.min(1, a.progress)) * 100) : null;
    const model = noModel(a.servedModel) ?? noModel(a.model) ?? noModel(a.requestedModel) ?? (a.isLead ? noModel(leadModel) : null);
    const waiting = a.isLead ? null : waitingLabel(a);
    return { id: a.id, letter: a.letter || "·", label: a.isLead ? "Lead" : a.label || `Agent ${a.letter}`, isLead: a.isLead, state, pct, model, waiting };
  });
}

/** How strongly a tab's progress fill tints it: faint, so the text reads the same on it. */
export const FILL_ALPHA = 0.18;
/** A finished agent's full fill, fainter still. */
export const DONE_FILL_ALPHA = 0.1;

export interface TabFill {
  /** How far across the tab the fill reaches, 0..100. */
  pct: number;
  /** The agent's own colour, faint. */
  background: string;
}

/** A colour at the given opacity: #rrggbb gets an alpha byte; anything else is mixed with transparent. */
export function faint(color: string, alpha: number): string {
  const a = Math.max(0, Math.min(1, alpha));
  if (/^#[0-9a-f]{6}$/i.test(color)) return `${color}${Math.round(a * 255).toString(16).padStart(2, "0")}`;
  return `color-mix(in srgb, ${color} ${Math.round(a * 100)}%, transparent)`;
}

/**
 * The tab's background fill, left to right, in a faint tint of the agent's colour: as far as
 * its progress while running with a known percent, full when done; none while its percent is
 * unknown, queued, failed or stopped (those keep their own marks).
 */
export function tabFill(tab: Pick<AgentTab, "state" | "pct">, color: string): TabFill | null {
  if (tab.state === "done") return { pct: 100, background: faint(color, DONE_FILL_ALPHA) };
  if (tab.state === "running" && tab.pct != null) return { pct: Math.max(0, Math.min(100, tab.pct)), background: faint(color, FILL_ALPHA) };
  return null;
}

/**
 * The tab to show: the chosen one while it is still listed, else the Lead (null = the main
 * chat). A finished agent stays listed with the recent ones, so its tab outlives the job.
 */
export function selectedTab(tabs: AgentTab[], chosen: string | null | undefined): string | null {
  if (!chosen) return null;
  const t = tabs.find((x) => x.id === chosen);
  return t && !t.isLead ? t.id : null;
}

// ── closing tabs ─────────────────────────────────────────────────────────────

export const AUTO_CLOSE_KEY = "openorca.agentTabsAutoClose";

/** "Close finished agent tabs automatically": on unless this browser stored "0". */
export function loadAutoClose(storage: ViewStorage | null = browserStorage()): boolean {
  try {
    return storage?.getItem(AUTO_CLOSE_KEY) !== "0";
  } catch {
    return true;
  }
}

export function saveAutoClose(on: boolean, storage: ViewStorage | null = browserStorage()): void {
  try {
    storage?.setItem(AUTO_CLOSE_KEY, on ? "1" : "0");
  } catch {
    /* private window: the choice lasts for this page only */
  }
}

/** Still working (running, queued, or waiting on an approval): closing its tab asks to stop it first. */
export function isBusy(status: string): boolean {
  const s = tabState(status);
  return s === "running" || s === "waiting";
}

/**
 * Finished in a way that closes its tab by itself: completed (also partly) or cancelled. A failed
 * agent's tab stays open so its error stays in sight until the user closes it.
 */
export function autoClosable(status: string): boolean {
  const s = status.toLowerCase();
  return s === "completed" || s === "completedpartial" || s === "cancelled";
}

/** Abhoth can stop it: not the Lead, and not an external engine's progress bar (Claude Code, Codex). */
export function canStop(agent: Pick<LiveAgent, "isLead" | "type">): boolean {
  return !agent.isLead && agent.type !== "progress";
}

/** The tabs still open (the Lead's is never closed). */
export function openTabs(tabs: AgentTab[], closed: readonly string[] | undefined): AgentTab[] {
  if (!closed?.length) return tabs;
  return tabs.filter((t) => t.isLead || !closed.includes(t.id));
}

export interface TabWatch {
  /** Each helper's tab state as last seen. */
  seen: Record<string, TabState>;
  /** Tabs to close: their agent just finished (completed or cancelled) and auto-close is on. */
  close: string[];
  /** Closed tabs to show again: their finished agent started again (a follow-up). */
  reopen: string[];
}

/**
 * Compare the agents with how they were last seen. Only a change closes or reopens a tab, so a
 * tab the user reopened stays open, and agents that were already finished when the page loaded
 * keep their tabs.
 */
export function watchTabs(seen: Record<string, TabState>, agents: LiveAgent[], closed: readonly string[], autoClose: boolean): TabWatch {
  const next: Record<string, TabState> = { ...seen };
  const close: string[] = [];
  const reopen: string[] = [];
  for (const a of agents) {
    if (a.isLead) continue;
    const prev = seen[a.id];
    const cur = tabState(a.status);
    next[a.id] = cur;
    if (prev === undefined || prev === cur) continue;
    const wasBusy = prev === "running" || prev === "waiting";
    const busyNow = cur === "running" || cur === "waiting";
    const isClosed = closed.includes(a.id);
    if (wasBusy && autoClose && !isClosed && autoClosable(a.status)) close.push(a.id);
    else if (!wasBusy && busyNow && isClosed && (prev === "done" || prev === "failed")) reopen.push(a.id);
  }
  return { seen: next, close, reopen };
}

// ── a sub-agent's transcript ─────────────────────────────────────────────────

/** Wire types: the server's LiveAgentEntry / LiveAgentDelta / LiveAgentTranscript. */
export interface AgentEntry {
  agentId: string;
  n: number;
  at: string;
  kind: "task" | "assistant" | "tool" | "toolResult" | "message" | "status";
  text: string;
  isError: boolean;
  tool?: string | null;
  args?: string | null;
  from?: string | null;
}

export interface AgentDelta {
  agentId: string;
  text: string;
  end: number;
}

export interface AgentTranscriptWire {
  agentId: string;
  letter: string;
  label: string;
  type: string;
  status: string;
  task: string;
  entries: AgentEntry[];
  dropped: number;
  streaming: string;
  streamEnd: number;
  canMessage: boolean;
  canCancel: boolean;
  result?: string | null;
  /** Its open question while it waits on an answer (the tab's input box answers it). */
  question?: string | null;
}

export interface AgentTranscriptState {
  loaded: boolean;
  error?: string | null;
  status: string;
  canMessage: boolean;
  canCancel: boolean;
  dropped: number;
  /** The number the next entry must have (entries below it are already in). */
  nextN: number;
  streamEnd: number;
  streaming: string;
  items: ChatItem[];
  /** Keys for items, per transcript (so React keys stay stable). */
  nextKey: number;
}

export const emptyTranscript = (): AgentTranscriptState => ({
  loaded: false,
  status: "",
  canMessage: false,
  canCancel: false,
  dropped: 0,
  nextN: 0,
  streamEnd: 0,
  streaming: "",
  items: [],
  nextKey: 1,
});

/** Fold one entry in (entries already in are skipped). */
export function applyEntry(s: AgentTranscriptState, e: AgentEntry): AgentTranscriptState {
  if (e.n < s.nextN) return s;
  let items = s.items;
  let key = s.nextKey;
  let streaming = s.streaming;
  switch (e.kind) {
    case "task":
      items = [...items, { kind: "user", key: key++, text: e.text, source: "lead" }];
      break;
    case "message":
      // The user's own messages read like the main chat's; the Lead's follow-ups are marked.
      items = [...items, { kind: "user", key: key++, text: e.text, source: e.from === "lead" ? "lead" : "web" }];
      break;
    case "assistant":
      items = [...items, { kind: "assistant", key: key++, text: stripProgress(e.text), streaming: false }];
      streaming = "";
      break;
    case "tool":
      items = [...items, { kind: "tool", key: key++, toolId: `n${e.n}`, name: e.tool || "tool", args: e.args ?? e.text, done: false }];
      streaming = "";
      break;
    case "toolResult": {
      let at = -1;
      for (let i = items.length - 1; i >= 0; i--) {
        const it = items[i];
        if (it.kind === "tool" && !it.done) {
          at = i;
          break;
        }
      }
      if (at < 0) {
        items = [...items, { kind: "tool", key: key++, name: "tool", args: "", result: e.text, isError: e.isError, done: true }];
      } else {
        items = items.slice();
        items[at] = { ...(items[at] as Extract<ChatItem, { kind: "tool" }>), result: e.text, isError: e.isError, done: true };
      }
      break;
    }
    default:
      items = [...items, { kind: "notice", key: key++, level: e.isError ? "error" : "info", text: e.text }];
      streaming = "";
  }
  return { ...s, items, nextKey: key, streaming, nextN: e.n + 1 };
}

/** Fold streamed text in: only the part past what is already there (by the stream's total). */
export function applyDelta(s: AgentTranscriptState, d: AgentDelta): AgentTranscriptState {
  if (d.end <= s.streamEnd) return s;
  const take = Math.min(d.text.length, d.end - s.streamEnd);
  return { ...s, streaming: s.streaming + d.text.slice(d.text.length - take), streamEnd: d.end };
}

/** A fetched transcript as state (live entries and deltas fold in after it). */
export function fromWire(t: AgentTranscriptWire): AgentTranscriptState {
  let s: AgentTranscriptState = {
    ...emptyTranscript(),
    loaded: true,
    status: t.status,
    canMessage: t.canMessage,
    canCancel: t.canCancel,
    dropped: t.dropped,
  };
  if (t.dropped > 0) {
    s = { ...s, items: [{ kind: "notice", key: s.nextKey, level: "info", text: `${t.dropped} earlier entries are no longer kept.` }], nextKey: s.nextKey + 1 };
  }
  for (const e of t.entries) s = applyEntry(s, e);
  // The first entry may have been dropped: start where the fetched ones start.
  if (t.entries.length === 0) s = { ...s, nextN: t.dropped };
  return { ...s, streaming: t.streaming ?? "", streamEnd: t.streamEnd ?? 0 };
}

/** "[progress 40%]" markers are for the bars (the tab shows the percentage); drop them from the text. */
export function stripProgress(text: string): string {
  return text.replace(/\[progress\s+\d{1,3}\s*%\]\s*/gi, "");
}

/** The items to draw: the entries, then the reply still streaming. */
export function transcriptItems(s: AgentTranscriptState): ChatItem[] {
  const live = s.streaming ? stripProgress(s.streaming) : "";
  return live ? [...s.items, { kind: "assistant", key: -1, text: live, streaming: true }] : s.items;
}
