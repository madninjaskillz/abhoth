// The chat's model picker (StatusStrip.tsx): the router's models for this project's session,
// grouped by what choosing one costs: Running (loaded now), Switch a card (your message waits
// while the router loads it), Cloud (no card), Not now (can't be served now, with the reason).
// Choosing sends nothing to the router: the next message asks for the model, and a model that
// is not loaded is loaded then, on the card the router picks.
// No imports, so node --test can load it.

/** A model as the router lists it (`GET /v1/abhoth/models`, lib/api.ts RouterModel). */
export interface PickerModel {
  id: string;
  /** The catalog's display name ("Qwen4 35B-A3B"; routers from 0.16.89). */
  title?: string;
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
  effortLevels?: string[];
  /** Other names requests may use for it (`inkling-2-mini` for `inkling2-mini`). */
  aliases?: string[];
  /** Would a request from this key be served now (routers from 0.16.89)? */
  canLoad?: boolean;
  /** Why not, in plain words. */
  whyNot?: string;
  /** The card a load would take now (the router picks it when the message comes). */
  loadsOn?: string;
  /** The catalog model on that card that would unload. */
  replaces?: string;
}

/** A card as the router lists it (lib/api.ts RouterCard). */
export interface PickerCard {
  id: string;
  model?: string;
  modelTitle?: string;
  engine?: string;
  online: boolean;
}

export interface PickerDoc {
  models: PickerModel[];
  claude?: boolean;
  /** The cards (routers from 0.16.89: for every key; before, for admin keys only). */
  cards?: PickerCard[];
  /** The session's default model (lmStudio.models[0]). */
  chosen?: string | null;
}

export type RowState = "auto" | "loaded" | "switching" | "load" | "fallback" | "cloud" | "unavailable" | "unknown";

export interface PickerRow {
  id: string;
  /** What the row is called: the model's title, else its id. */
  name: string;
  /** Other names it answers to, folded into this row. */
  aliases: string[];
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

export type GroupKey = "auto" | "running" | "switch" | "cloud" | "notnow" | "other";

export interface PickerGroup {
  key: GroupKey;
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

/** "claude-opus" -> "Claude Opus": a readable name for a model the catalog gives no title. */
export function modelName(m: Pick<PickerModel, "id" | "title">): string {
  if (m.title?.trim()) return m.title.trim();
  if (/^claude-[a-z]+$/i.test(m.id)) return m.id.split("-").map((w) => w[0].toUpperCase() + w.slice(1)).join(" ");
  return m.id;
}

/**
 * One row per model: a listed name that is another listed model's alias (an engine's served id,
 * `inkling-2-mini` for `inkling2-mini`) folds into that model's row. Routers from 0.16.87 fold
 * these themselves; this also covers older ones that list an alias with the same title.
 */
export function foldAliases(models: PickerModel[]): PickerModel[] {
  const out: PickerModel[] = models.map((m) => ({ ...m, aliases: [...(m.aliases ?? [])] }));
  const gone = new Set<number>();
  out.forEach((m, i) => {
    if (gone.has(i)) return;
    out.forEach((o, j) => {
      if (i === j || gone.has(j) || gone.has(i)) return;
      // `o` is an alias of `m`: listed under m's aliases
      if ((m.aliases ?? []).some((a) => same(a, o.id))) {
        gone.add(j);
        for (const a of o.aliases ?? []) if (!names(m, a)) m.aliases!.push(a);
      }
    });
  });
  return out.filter((_, i) => !gone.has(i));
}

/** The cards serving `m`: the router's own list, else the cards table. */
export function servingCards(m: PickerModel, doc: PickerDoc): string[] {
  if (m.serving?.length) return m.serving;
  return (doc.cards ?? []).filter((c) => c.online && names(m, c.model)).map((c) => c.id);
}

const isCloud = (m: PickerModel) => m.kind === "cloud";

/** "none…high". */
const effortRange = (l?: string[]) => (l && l.length > 1 ? `effort ${l[0]}…${l[l.length - 1]}` : null);

/** The title of the model on `card` (what a load there unloads), else the router's id for it. */
function onCard(doc: PickerDoc, card: string, model?: string): string | null {
  const c = (doc.cards ?? []).find((x) => x.id === card);
  const id = model ?? c?.model;
  if (!id) return null;
  if (c && same(c.model, id) && c.modelTitle) return c.modelTitle;
  const m = doc.models.find((x) => names(x, id));
  return m ? modelName(m) : id;
}

/** What a load does, as far as the router says: the card it takes and what unloads there. */
export function switchText(m: PickerModel, doc: PickerDoc): string {
  if (!m.loadsOn) return "Switches a card to it (the router picks the card).";
  const gone = onCard(doc, m.loadsOn, m.replaces);
  return gone ? `Takes card ${m.loadsOn}: ${gone} unloads there.` : `Takes card ${m.loadsOn}.`;
}

/** One row's state and its line. */
export function rowOf(m: PickerModel, doc: PickerDoc): Pick<PickerRow, "state" | "detail" | "disabled"> {
  if (isCloud(m)) {
    const claude = (m.engine ?? "").startsWith("claude");
    return {
      state: "cloud",
      detail: claude ? "Claude, through the router's Claude Code. No card." : "A cloud model through the router. No card.",
      disabled: false,
    };
  }
  if (m.status === "live") {
    const cards = servingCards(m, doc);
    const parts = [cards.length ? `On ${cards.join(" + ")}` : "Loaded now", m.engine, effortRange(m.effortLevels)].filter(Boolean);
    return { state: "loaded", detail: parts.join(" · "), disabled: false };
  }
  if (m.status === "switching") return { state: "switching", detail: "A card is switching to it now: your message waits for it.", disabled: false };
  if (m.cold === "fallback") return { state: "fallback", detail: m.whyNot ?? "Not loaded: a loaded model answers instead.", disabled: false };
  if (m.canLoad === false || m.cold === "reject")
    return { state: "unavailable", detail: m.whyNot ?? "Not loaded, and the router doesn't load it on request.", disabled: true };
  if (m.cold === "on_demand" || m.status === "cold") return { state: "load", detail: switchText(m, doc), disabled: false };
  return { state: "unknown", detail: "The router doesn't say whether it is loaded.", disabled: false };
}

/** The live models' names (what `auto` answers with now). */
export function loadedNow(doc: PickerDoc): string[] {
  return foldAliases(doc.models)
    .filter((m) => !isCloud(m) && m.status === "live")
    .map(modelName);
}

export const GROUP_TITLES: Record<Exclude<GroupKey, "auto" | "other">, string> = {
  running: "Running",
  switch: "Switch a card (your message waits)",
  cloud: "Cloud",
  notnow: "Not now",
};

/**
 * The picker's groups: auto, Running, Switch a card, Cloud, Not now. `current`: the model this
 * conversation asks for (the status line's); a name the router does not list for this key gets
 * its own row so it can be seen and left.
 */
export function pickerGroups(doc: PickerDoc, current: string | null | undefined): PickerGroup[] {
  const models = foldAliases(doc.models);
  const mk = (id: string, r: Pick<PickerRow, "state" | "detail" | "disabled">, window?: number, m?: PickerModel): PickerRow => ({
    id,
    name: m ? modelName(m) : id,
    aliases: m?.aliases ?? [],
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
  const buckets: Record<"running" | "switch" | "cloud" | "notnow", PickerRow[]> = { running: [], switch: [], cloud: [], notnow: [] };
  for (const m of models) {
    if (same(m.id, "auto")) continue;
    const r = rowOf(m, doc);
    const b =
      r.state === "loaded" ? "running" : r.state === "cloud" ? "cloud" : r.state === "load" || r.state === "switching" ? "switch" : "notnow";
    buckets[b].push(mk(m.id, r, m.contextWindow, m));
  }
  const byName = (a: PickerRow, b: PickerRow) => a.name.localeCompare(b.name);
  const add = (key: keyof typeof buckets, rows: PickerRow[]) => rows.length && groups.push({ key, title: GROUP_TITLES[key], rows: rows.sort(byName) });
  add("running", buckets.running);
  add("switch", buckets.switch);
  add("cloud", buckets.cloud);
  add("notnow", buckets.notnow);
  if (current && !same(current, "auto") && !models.some((m) => names(m, current)))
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

/** What choosing `row` will do, said before the next message (null: nothing worth saying). */
export function choiceNote(row: PickerRow | undefined): string | null {
  if (!row) return null;
  switch (row.state) {
    case "load":
      return `${row.name} isn't loaded: your next message waits while it loads. ${row.detail} If no card can switch now, the router says why.`;
    case "switching":
      return `${row.name} may be loading now: your next message waits for it.`;
    case "fallback":
      return `${row.name} isn't loaded: a loaded model answers instead.`;
    default:
      return null;
  }
}

/** The setting that holds the default model for new chats (its first entry; the rest is failover). */
export const DEFAULT_KEY = "lmStudio.models";

/**
 * Where the default model lives for this conversation's project. `project`: the project overrides
 * `lmStudio.models` (Settings > This project), so its default is its own; `global`: config.json,
 * every project that doesn't override it; null: not known here (a remote tab: the other server's).
 */
export type DefaultScope = "project" | "global";

export interface DefaultPlace {
  scope: DefaultScope | null;
  /** "Set default" is offered: the project's own override (anyone who uses it), or the global one (admins). */
  canSet: boolean;
}

export function defaultPlace(o: { overridden: boolean; admin: boolean; remote: boolean }): DefaultPlace {
  if (o.remote) return { scope: null, canSet: false };
  if (o.overridden) return { scope: "project", canSet: true };
  return { scope: "global", canSet: o.admin };
}

/**
 * What "Set default" saves. A project's default is its override (PUT …/overrides/lmStudio.models);
 * the global one goes through the project's settings (PUT /api/projects/{pid}/settings, as
 * Settings does): this session's default changes now, and config.json is saved for new chats.
 */
export function defaultSave(id: string, scope: DefaultScope): { via: "override" | "settings"; key: string; value: string[] } {
  return { via: scope === "project" ? "override" : "settings", key: DEFAULT_KEY, value: id ? [id] : [] };
}

/** "Default for new chats in this project" / "…everywhere". */
export function scopeLabel(scope: DefaultScope | null): string {
  return scope === "project" ? "Default for new chats in this project" : scope === "global" ? "Default for new chats everywhere" : "Default for new chats";
}

/** The listed model `id` names (its id or an alias), after folding. */
export function modelFor(models: PickerModel[], id: string | null | undefined): PickerModel | undefined {
  if (!id) return undefined;
  return foldAliases(models).find((m) => names(m, id));
}

/** A default's readable name: the model's title, else the id as given. */
export function defaultName(doc: Pick<PickerDoc, "models">, id: string | null | undefined): string | null {
  if (!id) return null;
  const m = modelFor(doc.models, id);
  return m ? modelName(m) : id;
}

/** The empty choice: no default, so new chats take whatever is loaded. */
export const NO_DEFAULT = "None: use whatever's loaded (can change)";

/**
 * The default model's choices in Settings: the picker's names and alias folding, the id beside a
 * title; live models first, then cloud, switching and the rest, each by name.
 */
export function defaultOptions(models: PickerModel[]): { id: string; label: string; status?: string }[] {
  const rank = (m: PickerModel) => (m.status === "live" ? 0 : isCloud(m) ? 1 : m.status === "switching" ? 2 : 3);
  return foldAliases(models)
    .filter((m) => !same(m.id, "auto"))
    .map((m) => {
      const name = modelName(m);
      return { m, name, id: m.id, label: name === m.id ? m.id : `${name} (${m.id})`, status: m.status ?? (isCloud(m) ? "cloud" : undefined) };
    })
    .sort((a, b) => rank(a.m) - rank(b.m) || a.name.localeCompare(b.name))
    .map(({ id, label, status }) => ({ id, label, status }));
}

/** The footer line on scope and default: what a pick does, the default and where it is changed. */
export function scopeNote(defaultModel: string | null | undefined, place: DefaultPlace = { scope: "global", canSet: false }): string {
  const where = place.scope === "project" ? "Settings > This project" : "Settings > Models & Providers";
  const d = defaultModel
    ? `${scopeLabel(place.scope)}: ${defaultModel}`
    : `No default for new chats${place.scope === "project" ? " in this project" : ""}: they use whatever's loaded, which can change`;
  const how = place.canSet
    ? `; tap the star on a model to make it the default (or ${where})`
    : place.scope === null
      ? `, set on that server in ${where}`
      : `, set by an admin in ${where}`;
  return `Applies to this conversation from your next message; not saved. ${d}${how}.`;
}
