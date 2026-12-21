// Team models (LAYOUTS-V2.md 9.1): the model aliases agents name (lead, big, fast, image, music),
// their router-wide defaults (`[model_aliases]`) and each layout's own values
// (`[layouts.X.model_aliases]`). An alias resolves to the active layout's value, else the default,
// else (lead) big's, else "auto": whatever of its kind is loaded now. "auto" may also be set
// explicitly at either level. Pure functions only (tested with plain node).
import type { FormEdit, Json, Obj } from "./formModel";

/**
 * The aliases always offered: they describe what the GPU layout has loaded. `lead` moved to the
 * teams (docs/design/TEAMS.md: the team's lead model); a `lead` still set here is shown, marked
 * deprecated, as the fallback for teams that set no lead model.
 */
export const LAYOUT_ALIASES = ["big", "fast", "image", "music"] as const;
/** @deprecated the old name: every alias the starter team used, `lead` included. */
export const TEAM_ALIASES = ["lead", ...LAYOUT_ALIASES] as const;

/** `lead` in a layout or the defaults: deprecated (the team sets its lead model). */
export const deprecatedAlias = (alias: string): boolean => alias.toLowerCase() === "lead";

/** What an alias is for, by its name (others: any model). */
const ALIAS_KIND: Record<string, string> = { lead: "llm", big: "llm", fast: "llm", image: "image", music: "music" };

export function aliasKind(alias: string): string | null {
  return ALIAS_KIND[alias] ?? null;
}

const o = (v: Json | undefined): Obj => (v && typeof v === "object" && !Array.isArray(v) ? (v as Obj) : {});
const s = (v: Json | undefined): string => (typeof v === "string" ? v : "");

/** An alias table (`{lead: "x"}`) with only its non-empty string values. */
export function aliasMap(v: Json | undefined): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [k, t] of Object.entries(o(v))) if (s(t).trim()) out[k] = s(t).trim();
  return out;
}

/** The router-wide defaults (`[model_aliases]`). */
export const defaultAliases = (data: Obj | null): Record<string, string> => aliasMap(data?.model_aliases);

/** A layout's own aliases. */
export const layoutAliases = (data: Obj | null, layout: string): Record<string, string> => aliasMap(o(o(data?.layouts)[layout]).model_aliases);

/** Every alias to show: the layout's four, then any the defaults or a layout define (`lead` only when set: deprecated). */
export function aliasNames(data: Obj | null): string[] {
  const names: string[] = [...LAYOUT_ALIASES];
  const add = (m: Record<string, string>) => Object.keys(m).forEach((k) => names.includes(k) || names.push(k));
  add(defaultAliases(data));
  for (const lid of Object.keys(o(data?.layouts))) add(layoutAliases(data, lid));
  return names;
}

/** The kind of a `[models.X]` entry (unset: llm); null for a component (a text encoder, a VAE). */
function modelKind(m: Json | undefined): string | null {
  const mo = o(m);
  if (mo.role !== undefined) return null;
  return s(mo.kind) || "llm";
}

/**
 * The names `router.json` serves by itself (the gateway document's data): its deployments and the
 * routes of the Claude and Codex engines when they are on. Chat models, all of them.
 */
export function servedNames(gateway: Obj | null): string[] {
  const out: string[] = [];
  const add = (n: string) => n && !out.includes(n) && out.push(n);
  for (const d of Array.isArray(gateway?.deployments) ? gateway!.deployments : []) add(s(o(d).name));
  for (const engine of ["claude", "codex"]) {
    const e = o(gateway?.[engine]);
    if (e.enabled === true) Object.keys(o(e.routes)).forEach(add);
  }
  return out;
}

/**
 * The models an alias may name, for its kind: `[models]` of that kind; for chat also the routes,
 * the Cloud providers' models and what router.json serves (`extra`). Sorted, no duplicates.
 */
export function modelChoices(data: Obj | null, alias: string, extra: string[] = []): string[] {
  const kind = aliasKind(alias);
  const out = new Set<string>();
  for (const [id, m] of Object.entries(o(data?.models))) {
    const k = modelKind(m);
    if (k && (!kind || k === kind)) out.add(id);
  }
  if (!kind || kind === "llm") {
    Object.keys(o(data?.routes)).forEach((r) => out.add(r));
    for (const u of Object.values(o(data?.upstreams))) for (const m of Array.isArray(o(u).models) ? (o(u).models as Json[]) : []) if (s(m)) out.add(s(m));
    extra.forEach((n) => out.add(n));
  }
  return [...out].sort((a, b) => a.localeCompare(b));
}

/** The reserved alias value: whatever of the alias's kind is loaded now (never a Claude or Codex model). */
export const AUTO = "auto";
export const AUTO_LABEL = "auto (whatever is loaded)";
export const isAuto = (v: string | undefined): boolean => (v ?? "").trim().toLowerCase() === AUTO;

/**
 * The dropdown's options for an alias. In a layout: "use default (X)" (`fallback`), then
 * "auto (whatever is loaded)", then the models of its kind. For the defaults (`fallback` null),
 * auto is also what unset means, so it is the one first option (chosen: written as "auto").
 * A value the list lacks (set by hand) is kept.
 */
export function aliasOptions(choices: string[], current: string, fallback: { label: string } | null): [string, string][] {
  const opts: [string, string][] = fallback ? [["", fallback.label]] : [];
  opts.push([AUTO, AUTO_LABEL]);
  const all = current && !isAuto(current) && !choices.includes(current) ? [current, ...choices] : choices;
  for (const m of all) if (!isAuto(m)) opts.push([m, m]);
  return opts;
}

/** The defaults editor's value for an alias: unset reads as auto (they are one option). */
export const defaultsValue = (values: Record<string, string>, alias: string): string => (isAuto(values[alias]) || !values[alias] ? AUTO : values[alias]);

/** The first option's words in a layout: what the alias falls back to (`defs`: the router-wide defaults). */
export function defaultOptionLabel(def: string | undefined, alias?: string, defs: Record<string, string> = {}): string {
  if (def) return `use default (${isAuto(def) ? "auto" : def})`;
  if (alias === "lead" && defs.big) return `use default (falls back to big: ${isAuto(defs.big) ? "auto" : defs.big})`;
  return "use default (auto)";
}

/** What an alias resolves to under a layout, and where from. `lead` set nowhere: `big`'s model; set nowhere at all: auto.
 *  `model` "auto" means whatever of its kind is loaded now. */
export function resolveAlias(alias: string, own: Record<string, string>, defaults: Record<string, string>): { model: string; source: "layout" | "default" | "fallback" | "auto" } {
  if (own[alias]) return { model: isAuto(own[alias]) ? AUTO : own[alias], source: "layout" };
  if (defaults[alias]) return { model: isAuto(defaults[alias]) ? AUTO : defaults[alias], source: "default" };
  if (alias === "lead") {
    const big = resolveAlias("big", own, defaults);
    if (big.source !== "auto") return { model: big.model, source: "fallback" };
  }
  return { model: AUTO, source: "auto" };
}

/** The layout dialog's line under an alias. */
export function resolvedText(r: ReturnType<typeof resolveAlias>): string {
  const m = r.model === AUTO ? "auto (whatever is loaded)" : r.model;
  if (r.source === "layout") return r.model === AUTO ? `from this layout: ${m}` : "from this layout";
  if (r.source === "default") return `from the default: ${m}`;
  if (r.source === "fallback") return `not set: falls back to big (${m})`;
  return "not set anywhere: auto (whatever is loaded)";
}

/** The defaults summary: `big → swift · fast → auto (whatever is loaded)`. */
export function defaultsSummary(names: string[], defs: Record<string, string>): string {
  return names
    .map((a) => {
      const r = resolveAlias(a, {}, defs);
      const m = r.model === AUTO ? "auto (whatever is loaded)" : r.model;
      return `${a} → ${r.source === "fallback" ? `(fallback: big, ${m})` : m}`;
    })
    .join(" · ");
}

/** A layout's value with its `model_aliases` set to the non-empty entries of `aliases` (none: removed). */
export function withLayoutAliases(value: Obj, aliases: Record<string, string>): Obj {
  const m = aliasMap(aliases as Obj);
  const out: Obj = { ...value };
  if (Object.keys(m).length) out.model_aliases = m;
  else delete out.model_aliases;
  return out;
}

/** The edit that saves the router-wide defaults (none left: the table is removed). */
export function defaultsEdit(aliases: Record<string, string>): FormEdit {
  const m = aliasMap(aliases as Obj);
  return { path: ["model_aliases"], value: Object.keys(m).length ? m : null };
}

/**
 * A link into the admin's Setup tab (`#setup/layouts/<id>`, `#setup/aliases`), split: the tab,
 * and what to open in it.
 */
export function parseSetupHash(hash: string): { tab: string; focus: SetupFocus | null } {
  const [tab, what, id] = hash.replace(/^#/, "").split("/");
  if (tab !== "setup") return { tab, focus: null };
  if (what === "aliases") return { tab, focus: { kind: "aliases" } };
  if (what === "layouts") return { tab, focus: id ? { kind: "layout", id: decodeURIComponent(id) } : { kind: "layouts" } };
  return { tab, focus: null };
}

export type SetupFocus = { kind: "aliases" } | { kind: "layouts" } | { kind: "layout"; id: string };

/** The link that opens the editor of an alias's value: the layout's when it comes from one. */
export function aliasEditorHash(source: string | undefined, layout: string | null | undefined): string {
  return source === "layout" && layout ? `#setup/layouts/${encodeURIComponent(layout)}` : "#setup/aliases";
}
