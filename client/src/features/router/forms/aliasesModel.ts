// Team models (LAYOUTS-V2.md 9.1): the model aliases agents name (lead, big, fast, image, music),
// their router-wide defaults (`[model_aliases]`) and each layout's own values
// (`[layouts.X.model_aliases]`). An alias resolves to the active layout's value, else the default,
// else the name as given. Pure functions only (tested with plain node).
import type { FormEdit, Json, Obj } from "./formModel";

/** The aliases the starter team uses, always offered. */
export const TEAM_ALIASES = ["lead", "big", "fast", "image", "music"] as const;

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

/** Every alias to show: the starter team's, then any the defaults or a layout define. */
export function aliasNames(data: Obj | null): string[] {
  const names: string[] = [...TEAM_ALIASES];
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

/**
 * The dropdown's options for an alias: first "use default (X)" (or, for the defaults themselves,
 * "not set"), then the models of its kind. A value the list lacks (set by hand) is kept.
 */
export function aliasOptions(choices: string[], current: string, fallback: { label: string }): [string, string][] {
  const opts: [string, string][] = [["", fallback.label]];
  const all = current && !choices.includes(current) ? [current, ...choices] : choices;
  for (const m of all) opts.push([m, m]);
  return opts;
}

/** The first option's words in a layout: what the alias falls back to. */
export function defaultOptionLabel(def: string | undefined, alias?: string): string {
  if (def) return `use default (${def})`;
  return alias === "lead" ? "use default (none: falls back to big)" : "use default (none: the name as given)";
}

/** What an alias resolves to under a layout, and where from. `lead` set nowhere: `big`'s model. */
export function resolveAlias(alias: string, own: Record<string, string>, defaults: Record<string, string>): { model: string; source: "layout" | "default" | "fallback" | "none" } {
  if (own[alias]) return { model: own[alias], source: "layout" };
  if (defaults[alias]) return { model: defaults[alias], source: "default" };
  if (alias === "lead") {
    const big = resolveAlias("big", own, defaults);
    if (big.source !== "none") return { model: big.model, source: "fallback" };
  }
  return { model: alias, source: "none" };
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
