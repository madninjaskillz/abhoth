// The Avatars tab's edit state (plain functions, no DOM): the page polls the server every few
// seconds, and a poll must never overwrite what the user is typing.

/** Deep equality for plain JSON values (key order as the server sends it). */
export function same(a: unknown, b: unknown): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

/** An editor over a server copy: `base` is what the server had when editing began. */
export interface Edit<T> {
  sel: string | null;
  base: T | null;
  draft: T | null;
}

export function dirty<T>(e: Edit<T>): boolean {
  return e.draft !== null && !same(e.draft, e.base);
}

/**
 * The editor when the server's copy of the selected item arrives (a poll, a refresh, a new
 * selection). A new selection, or an editor with no unsaved change, takes the server copy; an
 * editor with unsaved changes keeps them (and the base they started from) untouched.
 */
export function syncEdit<T>(e: Edit<T>, sel: string | null, server: T | null): Edit<T> {
  if (e.sel === sel && dirty(e)) return e;
  if (e.sel === sel && same(e.base, server) && same(e.draft, server)) return e;
  return { sel, base: server ? structuredClone(server) : null, draft: server ? structuredClone(server) : null };
}

/** After a save: the saved copy is both the base and the draft. */
export function savedEdit<T>(sel: string, saved: T): Edit<T> {
  return { sel, base: structuredClone(saved), draft: structuredClone(saved) };
}

/**
 * A settings form's save: only the fields this form changed (edited vs what it started from) go
 * over the server's latest settings, so two forms on the page (or another admin) never put back
 * each other's older values.
 */
export function mergeSettings<T extends object>(latest: T, initial: T, edited: T): T {
  const out = { ...latest } as Record<string, unknown>;
  const ini = initial as Record<string, unknown>;
  for (const [k, v] of Object.entries(edited)) {
    if (!same(v, ini[k])) out[k] = v;
  }
  return out as T;
}

/** The ESPHome add-on's secrets line for the avatar firmware (the key filled in when known). */
export function streamSecretLine(streamUrl: string, key?: string): string {
  const url = key ? streamUrl.replace("<key>", key) : streamUrl;
  return `avatar_stream_url: "${url}"`;
}

type Detail = Record<string, unknown>;
const secs = (v: unknown) => (typeof v === "number" ? `${(v / 1000).toFixed(1)} s` : "");
const str = (v: unknown) => (typeof v === "string" ? v : v == null ? "" : JSON.stringify(v));

/** One audit row as a short line (the full detail stays a click away). */
export function auditLine(action: string, detail: unknown): string {
  const d = (detail && typeof detail === "object" ? detail : {}) as Detail;
  const t = (d.timings ?? d.turn ?? d) as Detail;
  const models = Array.isArray(t.models) && t.models.length ? ` · ${(t.models as string[]).join(" → ")}` : "";
  const tools = Array.isArray(t.tools) && t.tools.length ? ` · tools ${(t.tools as string[]).join(", ")}` : "";
  const text = d.heard || d.said ? ` · heard "${str(d.heard)}" · said "${str(d.said)}"` : d.textExpired ? " · (text expired)" : "";
  switch (action) {
    case "turn":
      return `${str(t.source)} ${str(t.path)}${models}${tools} · first audio ${secs(t.firstAudioMs) || "-"} · total ${secs(t.totalMs)}${text}${d.error ? ` · error ${str(d.error)}` : ""}`;
    case "stream.turn":
      return `device speech · STT ${secs(d.sttMs)} · speech end to first audio ${secs(d.speechEndToFirstAudioMs) || "-"}${models}`;
    case "ha.call":
    case "ha.call.dry":
      return `${action === "ha.call.dry" ? "(dry run) " : ""}${str(d.service)} ${str(d.target)}${d.ok === false || d.error ? ` · failed ${str(d.error)}` : ""}`;
    case "look":
      return `camera ${str(d.entity) || str(d.camera)} · ${str(d.model)} · grab ${secs(d.grabMs)} · total ${secs(d.totalMs)}${d.ok === false ? " · failed" : ""}`;
    case "proactive":
    case "proactive.dry": {
      const rooms = Array.isArray(d.rooms) ? (d.rooms as Detail[]).map((r) => `${str(r.area)}${r.ok === false ? " (failed)" : ""}`).join(", ") : "";
      return `${action === "proactive.dry" ? "(dry run) " : ""}${str(d.what)} · rooms ${rooms || "none"}${d.text ? ` · "${str(d.text)}"` : ""}`;
    }
    case "trigger":
      return `${d.dryRun ? "(dry run) " : ""}room ${str(d.room) || "own"} · "${str(d.prompt)}"`;
    case "timer.set":
      return `${str(d.label) || "timer"} for ${str(d.seconds)} s`;
    case "timer.done":
      return `${str(d.label) || "timer"} done${d.spoken === false ? ` · not spoken ${str(d.error)}` : ""}`;
    default:
      return typeof detail === "string" ? detail : JSON.stringify(detail ?? "").slice(0, 160);
  }
}
