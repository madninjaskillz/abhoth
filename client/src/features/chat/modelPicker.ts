// The chat's model picker (StatusStrip.tsx): the router's models for this project's session,
// grouped by what choosing one does. Choosing sends nothing to the router: the next message
// asks for the model, and a model that is not loaded is loaded then (about a minute).
// No imports, so node --test can load it.

/** A model as the router lists it (`GET /v1/abhoth/models`, lib/api.ts RouterModel). */
export interface PickerModel {
  id: string;
  /** local (a GPU card), cloud (Claude and other providers) or relay (another router). */
  kind?: string;
  /** live, cold or switching. */
  status?: string;
  /** What a request does while it is cold: reject, fallback or on_demand. */
  cold?: string;
  /** The cards serving it now (routers from 0.16.86). */
  serving?: string[];
  engine?: string;
  contextWindow?: number;
  /** Other names requests may use for it (`inkling-2-mini` for `inkling2-mini`). */
  aliases?: string[];
}

export interface PickerDoc {
  models: PickerModel[];
  claude?: boolean;
  /** The cards, when this key may see them. */
  cards?: { id: string; model?: string; online: boolean }[];
  /** The session's default model (lmStudio.models[0]). */
  chosen?: string | null;
}

export type RowState = "auto" | "loaded" | "switching" | "load" | "fallback" | "cloud" | "unavailable" | "unknown";

export interface PickerRow {
  id: string;
  state: RowState;
  /** One line on what choosing it does. */
  detail: string;
  disabled: boolean;
  /** The model this conversation asks for now. */
  current: boolean;
  /** The session's default (config.json lmStudio.models). */
  isDefault: boolean;
  /** "64K": the context window the router serves it with (prompt and reply); null: not said. */
  window: string | null;
}

export interface PickerGroup {
  key: "auto" | "loaded" | "load" | "cloud" | "unavailable" | "other";
  title: string;
  rows: PickerRow[];
}

const same = (a?: string | null, b?: string | null) => !!a && !!b && a.toLowerCase() === b.toLowerCase();

/** `name` is model `m`: its id or one of its aliases. */
const names = (m: PickerModel, name?: string | null) => same(m.id, name) || (m.aliases ?? []).some((a) => same(a, name));

/** 65536 -> "64K", 200000 -> "195K", 1048576 -> "1M" (as Settings > Connection shows them). */
export function windowLabel(n: number | null | undefined): string | null {
  if (!n || n <= 0) return null;
  if (n >= 1048576 && n % 1048576 === 0) return `${n / 1048576}M`;
  if (n >= 1024) return `${Math.round(n / 1024)}K`;
  return String(n);
}

/** "card A", "cards A and B", "cards A, B and C". */
export function cardList(ids: string[]): string {
  if (!ids.length) return "";
  if (ids.length === 1) return `card ${ids[0]}`;
  return `cards ${ids.slice(0, -1).join(", ")} and ${ids[ids.length - 1]}`;
}

/** The cards serving `m`: the router's own list, else the cards table (admin keys). */
export function servingCards(m: PickerModel, doc: PickerDoc): string[] {
  if (m.serving?.length) return m.serving;
  return (doc.cards ?? []).filter((c) => c.online && names(m, c.model)).map((c) => c.id);
}

const isCloud = (m: PickerModel) => m.kind === "cloud";

/** One row's state and its line. */
export function rowOf(m: PickerModel, doc: PickerDoc): Pick<PickerRow, "state" | "detail" | "disabled"> {
  if (isCloud(m)) {
    const claude = (m.engine ?? "").startsWith("claude");
    return {
      state: "cloud",
      detail: claude ? "Claude, through the router's Claude Code. Uses no card and loads nothing." : "A cloud model through the router. Uses no card.",
      disabled: false,
    };
  }
  if (m.status === "live") {
    const cards = servingCards(m, doc);
    return { state: "loaded", detail: cards.length ? `Loaded now on ${cardList(cards)}.` : "Loaded now.", disabled: false };
  }
  if (m.status === "switching")
    return { state: "switching", detail: "The cards are switching models now: it may be loading. Sending waits for it or loads it.", disabled: false };
  if (m.cold === "reject") return { state: "unavailable", detail: "Not loaded, and the router doesn't load it on request.", disabled: true };
  if (m.cold === "fallback") return { state: "fallback", detail: "Not loaded: the router answers with a loaded model instead.", disabled: false };
  if (m.cold === "on_demand" || m.status === "cold")
    return {
      state: "load",
      detail: "Not loaded. Your next message loads it onto a card (about a minute), replacing the model on that card.",
      disabled: false,
    };
  return { state: "unknown", detail: "The router doesn't say whether it is loaded.", disabled: false };
}

/** The live models' names (what `auto` answers with now). */
export function loadedNow(doc: PickerDoc): string[] {
  return doc.models.filter((m) => !isCloud(m) && m.status === "live").map((m) => m.id);
}

/**
 * The picker's groups: auto, loaded now, loaded when you send, Claude / cloud, not available.
 * `current`: the model this conversation asks for (the status line's); a name the router does
 * not list for this key gets its own row so it can be seen and left.
 */
export function pickerGroups(doc: PickerDoc, current: string | null | undefined): PickerGroup[] {
  const mk = (id: string, r: Pick<PickerRow, "state" | "detail" | "disabled">, window?: number, m?: PickerModel): PickerRow => ({
    id,
    ...r,
    current: m ? names(m, current) : same(id, current),
    isDefault: m ? names(m, doc.chosen) : same(id, doc.chosen),
    window: windowLabel(window),
  });
  const live = loadedNow(doc);
  const groups: PickerGroup[] = [
    {
      key: "auto",
      title: "",
      rows: [
        mk("auto", {
          state: "auto",
          detail: `Whatever is loaded${live.length ? ` (now ${live.join(", ")})` : ""}. Never loads a model.`,
          disabled: false,
        }),
      ],
    },
  ];
  const buckets: Record<"loaded" | "load" | "cloud" | "unavailable", PickerRow[]> = { loaded: [], load: [], cloud: [], unavailable: [] };
  for (const m of doc.models) {
    if (same(m.id, "auto")) continue;
    const r = rowOf(m, doc);
    const b = r.state === "loaded" ? "loaded" : r.state === "cloud" ? "cloud" : r.state === "unavailable" ? "unavailable" : "load";
    buckets[b].push(mk(m.id, r, m.contextWindow, m));
  }
  const byName = (a: PickerRow, b: PickerRow) => a.id.localeCompare(b.id);
  const add = (key: PickerGroup["key"], title: string, rows: PickerRow[]) => rows.length && groups.push({ key, title, rows: rows.sort(byName) });
  add("loaded", "Loaded now", buckets.loaded);
  add("load", "Loads when you send", buckets.load);
  add("cloud", doc.claude ? "Claude (cloud)" : "Cloud", buckets.cloud);
  add("unavailable", "Not available now", buckets.unavailable);
  if (current && !same(current, "auto") && !doc.models.some((m) => names(m, current)))
    groups.push({
      key: "other",
      title: "Not offered to this key",
      rows: [mk(current, { state: "unknown", detail: "The router doesn't list it for this key: requests may be refused.", disabled: true })],
    });
  return groups;
}

/** The rows in the order the keyboard walks them (disabled ones skipped). */
export function selectable(groups: PickerGroup[]): PickerRow[] {
  return groups.flatMap((g) => g.rows).filter((r) => !r.disabled);
}

/** What choosing `id` will do, said before the next message (null: nothing worth saying). */
export function choiceNote(row: PickerRow | undefined): string | null {
  if (!row) return null;
  switch (row.state) {
    case "load":
      return `${row.id} isn't loaded: your next message loads it (about a minute) and takes a card from the model on it. If every card is busy, the router refuses the message and says why.`;
    case "switching":
      return `${row.id} may be loading now: your next message waits for it.`;
    case "fallback":
      return `${row.id} isn't loaded: a loaded model answers instead.`;
    default:
      return null;
  }
}

/** The footer line on scope and default. */
export function scopeNote(defaultModel: string | null | undefined): string {
  const d = defaultModel ? `Default for new sessions: ${defaultModel}` : "No default model is set (the router picks)";
  return `Applies to this conversation from your next message; not saved. ${d}, changed in Settings > Connection.`;
}
