// The composer's "Engines" menu (plain functions, tested in node): which media engine the agent's
// tools prefer per kind. The server answers GET /api/engine-choices with the Sothoth Router's
// /v1/abhoth/engines (router mode) or nothing yet (local mode); the choice is a soft hint the
// router tries first (x-abhoth-prefer), saved as the user's default by PUT /api/engine-preferences.

export type EngineStatus = "up" | "down" | "cooling";

export interface EngineChoice {
  /** The hint value: server/card/engine. */
  id: string;
  label: string;
  server: string;
  card: string;
  engine: string;
  bridge: boolean;
  status: EngineStatus;
}

export interface EngineKind {
  kind: string;
  label: string;
  choices: EngineChoice[];
}

export interface EngineChoicesDoc {
  mode: "router" | "local";
  kinds: EngineKind[];
  /** kind -> engine id; a kind that is missing is "Router chosen". */
  preferences: Record<string, string>;
  error?: string | null;
}

/** What the menu's per-kind select shows for "no preference". */
export const ROUTER_CHOSEN = "Router chosen";

/** The kinds worth a dropdown: at least two engines to choose between (LLMs are not listed). */
export function choosableKinds(doc: EngineChoicesDoc | null | undefined): EngineKind[] {
  if (!doc || doc.mode !== "router") return [];
  return doc.kinds.filter((k) => k.choices.length >= 2);
}

/** A preference whose engine is no longer listed still shows (as "not listed") so it can be cleared. */
export function selectedChoice(kind: EngineKind, prefs: Record<string, string>): { id: string | null; listed: boolean } {
  const id = prefs[kind.kind] ?? null;
  if (!id) return { id: null, listed: true };
  return { id, listed: kind.choices.some((c) => c.id === id) };
}

export function statusText(s: EngineStatus): string {
  return s === "up" ? "" : s === "cooling" ? " (just failed)" : " (down)";
}

/** The chip's text: "Engines" or "Engines · 2 set". */
export function chipText(doc: EngineChoicesDoc | null | undefined): string {
  const kinds = choosableKinds(doc);
  const set = kinds.filter((k) => doc?.preferences[k.kind]).length;
  return set ? `Engines · ${set} set` : "Engines";
}

/** The change a select makes (null = back to "Router chosen"). */
export function preferenceChange(kind: string, value: string): Record<string, string | null> {
  return { [kind]: value === "" ? null : value };
}

export interface ServedBy {
  engine: string;
  server: string;
  card: string | null;
  /** "hit", "miss(down)", … when the call asked for an engine. */
  preferred: string | null;
  failovers: number;
}

/**
 * A media tool's "Served by: comfyui on deepthought, card C (preferred: hit, failovers: 1)" line
 * (orca_core::engine_prefs::served_line), or null.
 */
export function servedBy(result: string | null | undefined): ServedBy | null {
  if (!result) return null;
  const line = result.split(/\r?\n/).find((l) => l.startsWith("Served by: "));
  if (!line) return null;
  const m = /^Served by: (\S+) on (\S+?)(?:, card (\S+?))?(?: \((.*)\))?$/.exec(line.trim());
  if (!m) return null;
  const notes = new Map<string, string>();
  for (const part of (m[4] ?? "").split(", ")) {
    const i = part.indexOf(": ");
    if (i > 0) notes.set(part.slice(0, i), part.slice(i + 2));
  }
  return {
    engine: m[1],
    server: m[2],
    card: m[3] ?? null,
    preferred: notes.get("preferred") ?? null,
    failovers: Number(notes.get("failovers") ?? 0) || 0,
  };
}

/** The tool card's tooltip for a served-by line. */
export function servedTitle(s: ServedBy): string {
  let t = `Served by ${s.engine} on ${s.server}${s.card ? ` (card ${s.card})` : ""}`;
  if (s.preferred === "hit") t += ": your chosen engine";
  else if (s.preferred) {
    const why = /^miss\((.*)\)$/.exec(s.preferred)?.[1] ?? s.preferred;
    const reason: Record<string, string> = {
      down: "it did not answer, so the router fell back",
      cooling: "it failed moments ago, so the router used another",
      pinned: "the request was pinned to another server",
      unavailable: "it is not available for this request",
      invalid: "the saved choice is not a valid engine id",
    };
    t += `: not your chosen engine (${reason[why] ?? why})`;
  }
  if (s.failovers) t += `; ${s.failovers} failover${s.failovers === 1 ? "" : "s"}`;
  return t;
}
