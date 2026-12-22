import { createContext, useContext } from "react";
import { create, createStore, useStore, type StoreApi } from "zustand";

// Wire types: the server's Core/Live records, camelCased by SignalR's JSON protocol.

export interface LiveEvent {
  seq: number;
  type: string;
  at: string;
  data: any; // eslint-disable-line @typescript-eslint/no-explicit-any
}

/** The running turn's phase as the session store keeps it. */
export interface WorkingPhase {
  /** The server's phase key ("sending", "readingPrompt", "loading", "waitingForCard", "note",
   *  "thinking", "writing", "callingTool", "runningTool", "retrying"); null between steps. */
  phase: string | null;
  /** The words to show (orca-core `PhaseTracker::label`). */
  label: string;
  /** When it began (ms since epoch). */
  since: number;
  /** Stream chunks seen in it (about one token each); null when not counted (a phase that
   *  streams nothing, or one picked up from a snapshot part-way). */
  tokens: number | null;
}

/** Phases in which tokens stream. */
const STREAMING_PHASES = new Set(["thinking", "writing"]);

/** A `phase` event's data as a WorkingPhase beginning at `at` (ms). */
export function phaseFromEvent(d: { phase?: string | null; label?: string | null }, at: number): WorkingPhase {
  const phase = typeof d.phase === "string" ? d.phase : null;
  return { phase, label: (d.label ?? "").trim() || "Working", since: at, tokens: phase && STREAMING_PHASES.has(phase) ? 0 : null };
}

/** One more streamed chunk of `kind` ("thinking" or "writing") in the current phase. */
export function countChunk(p: WorkingPhase | null | undefined, kind: "thinking" | "writing"): WorkingPhase | null | undefined {
  if (!p || p.phase !== kind || p.tokens === null) return p;
  return { ...p, tokens: p.tokens + 1 };
}

export interface LiveAgent {
  id: string;
  letter: string;
  label: string;
  type: string;
  status: string;
  progress?: number | null;
  note?: string | null;
  activity?: string | null;
  slot?: string | null;
  /** What it served on when known, else the model it asks for. */
  model?: string | null;
  /** The model id it sends (a gateway alias); null for a bridge. */
  requestedModel?: string | null;
  /** What answered its last request; null = not known. */
  servedModel?: string | null;
  /** Why a helper runs on its model: spawn (set for it), role, schedule, lead, parent, default. */
  modelSource?: string | null;
  isLead: boolean;
  /** A background agent's question while it waits for an answer (BACKGROUND-AGENTS.md). */
  question?: string | null;
  /** Whom it waits on for that answer: "Lead", or the agent that started it ("Agent A"). */
  waitingOn?: string | null;
  /** Started with start_agent: runs on while its caller talks to the user. */
  background?: boolean;
}

export interface LiveSlotLease {
  owner: string;
  kind: string;
  label: string;
  slot?: string | null;
  copy?: string | null;
}

export interface LiveSlots {
  total: number;
  leases: LiveSlotLease[];
}

export interface LivePermission {
  id: string;
  tool: string;
  risk: string;
}

export interface LiveTranscriptItem {
  /** "notice": where a resumed conversation ends (isError: it could not be resumed). */
  /** "wake": a turn the Lead took by itself (text: "Lead (woken by Agent B's question)"). */
  kind: "user" | "assistant" | "tool" | "system" | "notice" | "wake";
  text?: string | null;
  toolId?: string | null;
  toolName?: string | null;
  args?: string | null;
  result?: string | null;
  isError: boolean;
}

export interface LiveQuestion {
  id: string;
  question: string;
  /** Each option as one line ("label — description"): what older servers send, and take back. */
  options: string[];
  /** A short label for the question (a chip). */
  header?: string | null;
  /** Several options may be chosen; the answer joins their labels with ", ". */
  multiSelect?: boolean | null;
  /** The options with label and description apart (newer servers), in the order of `options`. */
  choices?: LiveChoice[] | null;
}

export interface LiveChoice {
  label: string;
  description?: string | null;
}

export interface EngineAuth {
  engine: string;
  message: string;
  loginCommand: string;
}

export interface EngineResult {
  ok: boolean;
  engine: string;
  message?: string | null;
  auth?: EngineAuth | null;
}

/** The status line (orca-core live::LiveStatus): context use, the model that answered, the Lead's mode. */
export interface LiveStatus {
  /** Size of the next request; 0 = not known (a bridge engine). */
  contextTokens: number;
  /** The serving model's window; 0 = not known. */
  contextWindow: number;
  /** Based on the server's own count (plus an estimate of newer messages); else an estimate. */
  exact: boolean;
  systemTokens: number;
  toolTokens: number;
  historyTokens: number;
  lastPromptTokens?: number | null;
  /** Where auto-compaction starts; 0 = off. */
  compactAt: number;
  compactions: number;
  lastCompaction?: { before: number; after: number; at: string } | null;
  /** The model id asked for (may be "auto" or an alias). */
  model?: string | null;
  /** The model that answered the last request, when the server said. */
  servedModel?: string | null;
  engine: string;
  /** auto, hands-on, orchestrator or peer; null for a bridge. */
  mode?: string | null;
  /** In auto mode, what the Lead chose for this request: delegate, hands-on or answer. */
  leadChoice?: string | null;
}

export interface LiveSnapshot {
  status?: LiveStatus | null;
  engine?: string | null;
  pendingQuestions?: LiveQuestion[] | null;
  sessionId?: string | null;
  title?: string | null;
  workingDirectory: string;
  mode: "tui" | "headless" | "worker";
  model?: string | null;
  busy: boolean;
  queued: number;
  lastSeq: number;
  history: LiveTranscriptItem[];
  currentTurn: LiveEvent[];
  agents: { agents: LiveAgent[] };
  slots?: LiveSlots | null;
  pendingPermissions: LivePermission[];
}

// The chat transcript as rendered.

export type ChatItem =
  | { kind: "user"; key: number; text: string; source: string }
  | { kind: "assistant"; key: number; text: string; streaming: boolean }
  | {
      kind: "thinking";
      key: number;
      text: string;
      streaming: boolean;
      /** The model the turn ran on, from the block's first chunk; absent when the server didn't say. */
      model?: string;
    }
  | {
      kind: "tool";
      key: number;
      toolId?: string | null;
      name: string;
      args: string;
      result?: string;
      isError?: boolean;
      elapsedMs?: number | null;
      done: boolean;
    }
  | { kind: "system"; key: number; text: string }
  | { kind: "notice"; key: number; level: string; text: string }
  | ({ kind: "turnEnd"; key: number; elapsedMs: number; tokens: number } & TurnEndSignals);

/**
 * How a turn ended, from its events (the mascot's mood: lib/moods.ts). `outcome` and `reason`
 * are the server's; the counts are the turn's permission answers and notice levels.
 */
export interface TurnEndSignals {
  outcome: string;
  reason?: string | null;
  denied: number;
  errors: number;
  warnings: number;
  pending: number;
}

/** What the running turn has seen so far (reset when a turn starts). */
export interface TurnTally {
  denied: number;
  errors: number;
  warnings: number;
}

const emptyTally: TurnTally = { denied: 0, errors: 0, warnings: 0 };

export type ConnectionState = "connecting" | "connected" | "reconnecting" | "disconnected" | "unauthorized";

export interface SessionState {
  /** True once a snapshot has been loaded for this project. */
  loaded: boolean;
  sessionId?: string | null;
  workingDirectory: string;
  mode: "tui" | "headless" | "worker" | "";
  model?: string | null;
  /** "native", "claude" or "codex". */
  engine: string;
  /** A bridge that needs a login (from the session, or from asking for the engine). */
  engineAuth?: EngineAuth | null;
  /** ask_user questions waiting for an answer. */
  questions: LiveQuestion[];
  busy: boolean;
  queued: number;
  lastSeq: number;
  items: ChatItem[];
  agents: LiveAgent[];
  slots?: LiveSlots | null;
  permissions: LivePermission[];
  /** The status line (context use, model, mode); null until the session sends one. */
  status?: LiveStatus | null;
  /** Bumped when the agent may have changed files (git panel refreshes). */
  fileEpoch: number;
  /** The running turn's permission answers and notice levels (for its turn-end mood). */
  tally: TurnTally;
  /** When the running turn started here (ms since epoch; 0 when not known). */
  turnStartedAt: number;
  /** What the running turn is doing now (the server's `phase` events); null when it sends none. */
  phase?: WorkingPhase | null;

  loadSnapshot: (s: LiveSnapshot) => void;
  applyEvents: (events: LiveEvent[]) => void;
}

let nextKey = 1;

function closeStreaming(items: ChatItem[]): ChatItem[] {
  const last = items[items.length - 1];
  if (last && (last.kind === "assistant" || last.kind === "thinking") && last.streaming) {
    return [...items.slice(0, -1), { ...last, streaming: false }];
  }
  return items;
}

/** Cut `assistant` and `thinking` characters off the trailing assistant/thinking items. */
export function retractText(items: ChatItem[], assistant: number, thinking: number): ChatItem[] {
  const left: Record<string, number> = { assistant, thinking };
  const out = items.slice();
  while (out.length > 0) {
    const last = out[out.length - 1];
    if (last.kind !== "assistant" && last.kind !== "thinking") break;
    const n = left[last.kind];
    if (!n) break;
    if (last.text.length <= n) {
      left[last.kind] = n - last.text.length;
      out.pop();
    } else {
      left[last.kind] = 0;
      out[out.length - 1] = { ...last, text: last.text.slice(0, last.text.length - n) };
    }
  }
  return out;
}

/** Fold one event into the transcript (pure; also used for a snapshot's current turn). */
function reduce(state: SessionState, ev: LiveEvent): Partial<SessionState> {
  const d = ev.data ?? {};
  switch (ev.type) {
    case "turnStart":
      // A prompt from the queue (browser, bench) started: one fewer waiting.
      return {
        busy: true,
        queued: d.source && d.source !== "tui" ? Math.max(0, state.queued - 1) : state.queued,
        tally: emptyTally,
        turnStartedAt: Date.parse(ev.at) || Date.now(),
        phase: null,
      };
    case "user":
      return { items: [...closeStreaming(state.items), { kind: "user", key: nextKey++, text: d.text ?? "", source: d.source ?? "" }] };
    case "assistantDelta":
    case "thinkingDelta": {
      const kind = ev.type === "assistantDelta" ? "assistant" : "thinking";
      const items = state.items;
      const last = items[items.length - 1];
      // One more chunk of the phase it belongs to (the working line's token count).
      const phase = countChunk(state.phase, kind === "assistant" ? "writing" : "thinking");
      // A thinking block names its model on its first chunk (kept: a later switch doesn't change it).
      const model = kind === "thinking" && typeof d.model === "string" && d.model ? (d.model as string) : undefined;
      if (last && last.kind === kind && last.streaming) {
        const named = model && last.kind === "thinking" && !last.model ? { model } : {};
        return { items: [...items.slice(0, -1), { ...last, text: last.text + (d.text ?? ""), ...named }], phase };
      }
      const item: ChatItem =
        kind === "thinking"
          ? { kind, key: nextKey++, text: d.text ?? "", streaming: true, ...(model ? { model } : {}) }
          : { kind, key: nextKey++, text: d.text ?? "", streaming: true };
      return { items: [...closeStreaming(items), item], phase };
    }
    case "assistantRetract":
      // A stream broke mid-reply and is asked again: drop the text it had shown (UTF-16 units,
      // as JS strings count), from the end, as the server's replay buffer does.
      return { items: retractText(state.items, d.assistant ?? 0, d.thinking ?? 0) };
    case "toolCall":
      return {
        items: [
          ...closeStreaming(state.items),
          { kind: "tool", key: nextKey++, toolId: d.id, name: d.name ?? "tool", args: d.args ?? "", done: false },
        ],
      };
    case "toolResult": {
      const items = closeStreaming(state.items);
      let at = -1;
      for (let i = items.length - 1; i >= 0; i--) {
        const it = items[i];
        if (it.kind === "tool" && !it.done && (d.id ? it.toolId === d.id : it.name === d.name)) {
          at = i;
          break;
        }
      }
      const patch = { result: d.result ?? "", isError: !!d.isError, elapsedMs: d.elapsedMs, done: true };
      if (at < 0) {
        return {
          items: [...items, { kind: "tool", key: nextKey++, toolId: d.id, name: d.name ?? "tool", args: "", ...patch }],
          fileEpoch: state.fileEpoch + 1,
        };
      }
      const copy = items.slice();
      copy[at] = { ...(copy[at] as Extract<ChatItem, { kind: "tool" }>), ...patch };
      return { items: copy, fileEpoch: state.fileEpoch + 1 };
    }
    case "notice": {
      const level = d.level ?? "info";
      const t = state.tally;
      return {
        items: [...closeStreaming(state.items), { kind: "notice", key: nextKey++, level, text: d.text ?? "" }],
        tally: { ...t, errors: t.errors + (level === "error" ? 1 : 0), warnings: t.warnings + (level === "warning" ? 1 : 0) },
      };
    }
    case "turnEnd":
      return {
        busy: false,
        items: [
          ...closeStreaming(state.items),
          {
            kind: "turnEnd",
            key: nextKey++,
            elapsedMs: d.elapsedMs ?? 0,
            tokens: d.tokens ?? 0,
            outcome: d.outcome ?? "done",
            reason: d.reason ?? null,
            ...state.tally,
            pending: state.permissions.length + state.questions.length,
          },
        ],
        fileEpoch: state.fileEpoch + 1,
        tally: emptyTally,
        turnStartedAt: 0,
        phase: null,
      };
    case "phase":
      return { phase: phaseFromEvent(d, Date.parse(ev.at) || Date.now()) };
    case "busy":
      return d.busy ? { busy: true, queued: d.queued ?? 0 } : { busy: false, queued: d.queued ?? 0, phase: null };
    case "agents":
      return { agents: d.agents ?? [] };
    case "slots":
      return { slots: d };
    case "status":
      return { status: d };
    case "permission":
      return state.permissions.some((p) => p.id === d.id) ? {} : { permissions: [...state.permissions, d] };
    case "permissionResolved":
      return {
        permissions: state.permissions.filter((p) => p.id !== d.id),
        tally: d.decision === "no" ? { ...state.tally, denied: state.tally.denied + 1 } : state.tally,
      };
    case "question":
      return state.questions.some((q) => q.id === d.id) ? {} : { questions: [...state.questions, d] };
    case "questionResolved":
      return { questions: state.questions.filter((q) => q.id !== d.id) };
    case "engine":
      return { engine: d.engine ?? "native", engineAuth: null };
    case "cleared": {
      // /clear: a new conversation (the old one stays saved under its id).
      const was = state.sessionId;
      const text = was
        ? `New conversation. The previous one is still saved (session ${was}).`
        : "New conversation.";
      return {
        items: [{ kind: "notice", key: nextKey++, level: "info", text }],
        sessionId: d.sessionId ?? null,
        tally: emptyTally,
        phase: null,
      };
    }
    case "engineAuth":
      return { engineAuth: { engine: d.engine, message: d.message ?? "", loginCommand: d.loginCommand ?? "" } };
    default:
      return {};
  }
}

function fromHistory(h: LiveTranscriptItem): ChatItem | null {
  switch (h.kind) {
    case "user":
      return { kind: "user", key: nextKey++, text: h.text ?? "", source: "" };
    case "wake":
      // A turn the Lead took by itself ("Lead (woken by Agent B's question)").
      return { kind: "user", key: nextKey++, text: h.text ?? "", source: "wake" };
    case "assistant":
      return { kind: "assistant", key: nextKey++, text: h.text ?? "", streaming: false };
    case "system":
      return { kind: "system", key: nextKey++, text: h.text ?? "" };
    case "notice":
      return { kind: "notice", key: nextKey++, level: h.isError ? "warning" : "info", text: h.text ?? "" };
    case "tool":
      return {
        kind: "tool",
        key: nextKey++,
        toolId: h.toolId,
        name: h.toolName ?? "tool",
        args: h.args ?? "",
        result: h.result ?? undefined,
        isError: h.isError,
        done: h.result != null,
      };
    default:
      return null;
  }
}

const makeSessionStore = () =>
  createStore<SessionState>((set, get) => ({
  loaded: false,
  workingDirectory: "",
  mode: "",
  busy: false,
  queued: 0,
  lastSeq: 0,
  items: [],
  agents: [],
  engine: "native",
  questions: [],
  permissions: [],
  fileEpoch: 0,
  tally: emptyTally,
  turnStartedAt: 0,

  loadSnapshot: (s) => {
    let state: SessionState = {
      ...get(),
      loaded: true,
      sessionId: s.sessionId,
      workingDirectory: s.workingDirectory,
      mode: s.mode,
      model: s.model,
      engine: s.engine ?? "native",
      questions: s.pendingQuestions ?? [],
      busy: s.busy,
      queued: s.queued,
      lastSeq: s.lastSeq,
      items: s.history.map(fromHistory).filter((x): x is ChatItem => x !== null),
      agents: s.agents?.agents ?? [],
      slots: s.slots,
      permissions: s.pendingPermissions ?? [],
      status: s.status ?? null,
      phase: null,
    };
    for (const ev of s.currentTurn ?? []) state = { ...state, ...reduce(state, ev) };
    // The replayed text is merged, so its chunks cannot be counted: the phase picked up
    // part-way shows its time only.
    if (state.phase) state = { ...state, phase: s.busy ? { ...state.phase, tokens: null } : null };
    // Still streaming if the turn is running.
    if (!s.busy) state = { ...state, items: closeStreaming(state.items) };
    state = { ...state, busy: s.busy, lastSeq: s.lastSeq, fileEpoch: get().fileEpoch + 1 };
    set(state);
  },

  applyEvents: (events) => {
    let state = get();
    let changed: Partial<SessionState> = {};
    for (const ev of events) {
      if (ev.seq <= state.lastSeq) continue; // already in the snapshot
      const patch = reduce(state, ev);
      state = { ...state, ...patch, lastSeq: ev.seq };
      changed = { ...changed, ...patch, lastSeq: ev.seq };
    }
    if (Object.keys(changed).length > 0) set(changed);
  },
}));

// One store per project (tab), created when the tab is first shown.
const stores = new Map<string, StoreApi<SessionState>>();

export function sessionStore(projectId: string): StoreApi<SessionState> {
  let s = stores.get(projectId);
  if (!s) {
    s = makeSessionStore();
    stores.set(projectId, s);
  }
  return s;
}

/** A notice shown in this browser only (a chat command's answer, such as /help). */
export function addLocalNotice(projectId: string, level: "info" | "warning" | "error", text: string) {
  sessionStore(projectId).setState((s) => ({ items: [...closeStreaming(s.items), { kind: "notice", key: nextKey++, level, text }] }));
}

export function existingSessionStore(projectId: string): StoreApi<SessionState> | undefined {
  return stores.get(projectId);
}

export function dropSessionStore(projectId: string) {
  stores.delete(projectId);
}

export interface ProjectContextValue {
  id: string;
  root: string;
  /** A bench run: no composer, no cancel. */
  readOnly?: boolean;
  /** A tab connected to a session on another server: that server's host (no terminal there). */
  remote?: string;
}

/** The link to another server, per remote tab (hub events `remote` [pid, state, text]). */
export interface RemoteLink {
  state: "connected" | "connecting" | "error";
  text: string;
}

export const useRemoteLinks = create<{ links: Record<string, RemoteLink>; set: (pid: string, l: RemoteLink) => void }>((set) => ({
  links: {},
  set: (pid, l) => set((s) => ({ links: { ...s.links, [pid]: l } })),
}));

export const ProjectContext = createContext<ProjectContextValue | null>(null);

export function useProject(): ProjectContextValue {
  const p = useContext(ProjectContext);
  if (!p) throw new Error("useProject outside a project");
  return p;
}

/** The current project's session state (inside a ProjectContext). */
export function useSession<T>(selector: (s: SessionState) => T): T {
  const { id } = useProject();
  return useStore(sessionStore(id), selector);
}

// The one hub connection, shared by every project.
export const useConnection = create<{ connection: ConnectionState; setConnection: (c: ConnectionState) => void }>((set) => ({
  connection: "connecting",
  setConnection: (connection) => set({ connection }),
}));
