// Shared sessions (D160): the sessions a desktop app synced to this web UI host, as the Shared
// page shows them. Only type imports, so plain node runs it (test/syncedModel.test.ts).

export interface SyncedSummary {
  key: string;
  deviceId: string;
  deviceName: string;
  platform: string;
  title: string;
  model: string | null;
  busy: boolean;
  online: boolean;
  pendingQuestions: number;
  pendingPermissions: number;
  updated: number;
}

export interface LiveEventWire {
  seq: number;
  type: string;
  at: string;
  data: Record<string, unknown>;
}

export interface TranscriptItem {
  kind: string;
  text?: string | null;
  toolId?: string | null;
  toolName?: string | null;
  args?: string | null;
  result?: string | null;
  isError?: boolean;
}

export interface SnapshotWire {
  title?: string | null;
  model?: string | null;
  busy?: boolean;
  lastSeq?: number;
  history?: TranscriptItem[];
  currentTurn?: LiveEventWire[];
  pendingPermissions?: { id: string; tool: string; risk: string }[];
  pendingQuestions?: { id: string; question: string; options: string[] }[] | null;
}

/** One row of the transcript as the page draws it. */
export interface Row {
  kind: "user" | "assistant" | "thinking" | "tool" | "notice";
  text: string;
  tool?: string;
  result?: string;
  isError?: boolean;
  /** Still streaming (the current turn's last text). */
  live?: boolean;
}

export interface Pending {
  questions: { id: string; question: string; options: string[] }[];
  permissions: { id: string; tool: string; risk: string }[];
}

export interface SessionView {
  session: SyncedSummary;
  snapshot: SnapshotWire;
  events: LiveEventWire[];
}

const str = (v: unknown) => (typeof v === "string" ? v : "");

/** The finished history plus the current turn, as rows. */
export function rows(view: SessionView): Row[] {
  const out: Row[] = [];
  for (const h of view.snapshot.history ?? []) {
    if (h.kind === "user" || h.kind === "assistant") out.push({ kind: h.kind, text: h.text ?? "" });
    else if (h.kind === "tool") out.push({ kind: "tool", text: h.args ?? "", tool: h.toolName ?? "tool", result: h.result ?? undefined, isError: !!h.isError });
    else if (h.text) out.push({ kind: "notice", text: h.text });
  }
  const turn = [...(view.snapshot.currentTurn ?? []), ...view.events];
  const seen = new Set<number>();
  const tools = new Map<string, Row>();
  for (const e of turn) {
    if (seen.has(e.seq)) continue;
    seen.add(e.seq);
    const last = out[out.length - 1];
    switch (e.type) {
      case "user":
        out.push({ kind: "user", text: str(e.data.text) });
        break;
      case "assistantDelta":
      case "thinkingDelta": {
        const kind = e.type === "assistantDelta" ? "assistant" : "thinking";
        if (last && last.kind === kind && last.live) last.text += str(e.data.text);
        else out.push({ kind, text: str(e.data.text), live: true });
        break;
      }
      case "toolCall": {
        const r: Row = { kind: "tool", text: str(e.data.args), tool: str(e.data.name) || "tool" };
        out.push(r);
        if (str(e.data.id)) tools.set(str(e.data.id), r);
        break;
      }
      case "toolResult": {
        const r = tools.get(str(e.data.id));
        if (r) {
          r.result = str(e.data.result);
          r.isError = !!e.data.isError;
        }
        break;
      }
      case "notice":
        out.push({ kind: "notice", text: str(e.data.text) });
        break;
      case "turnEnd":
        for (const r of out) r.live = false;
        break;
    }
  }
  // Only the text still being written shows the caret.
  out.forEach((r, i) => { if (i < out.length - 1) r.live = false; });
  return out;
}

/** Pending questions and approvals: the snapshot's, with later events applied. */
export function pending(view: SessionView): Pending {
  let questions = [...(view.snapshot.pendingQuestions ?? [])];
  let permissions = [...(view.snapshot.pendingPermissions ?? [])];
  for (const e of view.events) {
    const id = str(e.data.id);
    if (e.type === "question" && !questions.some((q) => q.id === id))
      questions.push({ id, question: str(e.data.question), options: Array.isArray(e.data.options) ? (e.data.options as string[]) : [] });
    else if (e.type === "questionResolved") questions = questions.filter((q) => q.id !== id);
    else if (e.type === "permission" && !permissions.some((p) => p.id === id))
      permissions.push({ id, tool: str(e.data.tool), risk: str(e.data.risk) });
    else if (e.type === "permissionResolved") permissions = permissions.filter((p) => p.id !== id);
  }
  return { questions, permissions };
}

/** Is a turn running (the snapshot's busy flag, then turn starts and ends)? */
export function busy(view: SessionView): boolean {
  let b = !!view.snapshot.busy;
  for (const e of view.events) {
    if (e.type === "turnStart") b = true;
    else if (e.type === "turnEnd") b = false;
  }
  return b;
}

/** A stream message applied to the view (`null`: the session is gone). */
export function apply(view: SessionView | null, msg: { type: string; [k: string]: unknown }): SessionView | null {
  switch (msg.type) {
    case "snapshot":
      return { session: msg.session as SyncedSummary, snapshot: (msg.snapshot ?? {}) as SnapshotWire, events: (msg.events ?? []) as LiveEventWire[] };
    case "event":
      if (!view) return view;
      return { ...view, events: [...view.events, msg.event as LiveEventWire] };
    case "presence":
      if (!view) return view;
      return { ...view, session: { ...view.session, online: !!msg.online } };
    case "removed":
      return null;
    default:
      return view;
  }
}

/** The list grouped by device, online devices first, then by name. */
export function byDevice(list: SyncedSummary[]): { deviceId: string; deviceName: string; online: boolean; sessions: SyncedSummary[] }[] {
  const groups = new Map<string, { deviceId: string; deviceName: string; online: boolean; sessions: SyncedSummary[] }>();
  for (const s of list) {
    const g = groups.get(s.deviceId) ?? { deviceId: s.deviceId, deviceName: s.deviceName, online: false, sessions: [] };
    g.online ||= s.online;
    g.sessions.push(s);
    groups.set(s.deviceId, g);
  }
  return [...groups.values()].sort((a, b) => Number(b.online) - Number(a.online) || a.deviceName.localeCompare(b.deviceName));
}

/** Waiting items in all: the header badge. */
export function waitingCount(list: SyncedSummary[]): number {
  return list.reduce((n, s) => n + s.pendingQuestions + s.pendingPermissions, 0);
}

/** "3 min ago" for a Unix time. */
export function ago(unix: number, now = Date.now() / 1000): string {
  const s = Math.max(0, Math.round(now - unix));
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  return `${Math.floor(s / 86400)} d ago`;
}
