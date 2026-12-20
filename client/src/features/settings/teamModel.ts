// Settings › Team: the agent team the Lead hands work to when the agent mode is Team. Pure (no
// imports, no DOM), so plain node can test it (test/teamModel.test.ts).

/** One team member as the server sends it (GET /api/admin/team) and takes it (PUT). */
export interface TeamAgentDoc {
  name: string;
  description: string;
  /** A router model or a model alias (lead, big, fast, image, music...); empty: the Lead's model. */
  model?: string;
  effort?: string;
  /** The kinds of model this member watches ("llm", "image", ...). */
  watches: string[];
  /** The tools it may use; null: all of them. */
  tools: string[] | null;
  /** The prompt body (markdown; may hold {{TASK}}, {{CWD}}, {{PLATFORM}}). */
  prompt: string;
  /** Read-only: built in as it is, a changed built-in, or one an admin added. */
  source: "starter" | "edited" | "custom";
  /** Read-only: the file it was loaded from. */
  path?: string;
}

export interface TeamDoc {
  agents: TeamAgentDoc[];
  tools: string[];
  kinds: string[];
  mode: string;
  teamMode: boolean;
  /** The model aliases as the router resolves them now; null outside router mode. */
  aliases?: TeamAliases | null;
}

/** The router's model aliases now (LAYOUTS-V2.md 9.1): the active layout's, else the router-wide default. */
export interface TeamAliases {
  layout?: string | null;
  aliases?: Record<string, string>;
  /** alias -> "layout" (the active layout's), "default" (the router-wide [model_aliases]), "fallback"
   *  (lead on big) or "auto" (set to auto or nowhere: whatever is loaded now; nothing loaded: no target). */
  sources?: Record<string, string>;
  /** The chat model `auto` names now (an agent's `model: auto`); null: none is loaded (routers from 0.17.7). */
  autoChat?: string | null;
  /** The router could not be asked. */
  error?: string;
}

/** One alias as Settings › Team shows it, and the router admin link (a hash) that edits its value. */
export interface AliasLine {
  alias: string;
  text: string;
  /** `#setup/layouts/<id>` (the active layout sets it) or `#setup/aliases` (the default, or nothing yet). */
  hash: string;
}

/**
 * `lead → claude-opus (default)`, `lead → swift (from layout daily)`; null when `model` is no alias
 * the router knows and isn't the Lead's (the Lead's alias is shown even unset, so it can be set).
 */
export function aliasLine(a: TeamAliases | null | undefined, model: string | undefined, isLead = false): AliasLine | null {
  const alias = (model ?? "").trim();
  if (!a || !alias) return null;
  const layout = a.layout ?? null;
  const find = (n: string) => Object.entries(a.aliases ?? {}).find(([k]) => k.toLowerCase() === n.toLowerCase());
  if (a.error) return isLead ? { alias, text: `${alias} → ? (the router can't be asked: ${a.error})`, hash: "#setup/aliases" } : null;
  // `model: auto`: the chat model loaded now
  if (alias.toLowerCase() === "auto") {
    if (a.autoChat) return { alias, text: `auto → ${a.autoChat} (loaded now)`, hash: "#setup/aliases" };
    return { alias, text: a.sources && Object.keys(a.sources).length ? "auto → nothing loaded now (the default model)" : "auto (the router picks)", hash: "#setup/aliases" };
  }
  let target = find(alias);
  // set to auto or nowhere (routers from 0.17.7): what is loaded now, or that nothing is
  const autoKey = Object.entries(a.sources ?? {}).find(([k, v]) => k.toLowerCase() === alias.toLowerCase() && v === "auto");
  if (autoKey) {
    const text = target ? `${alias} → ${target[1]} (auto: loaded now)` : `${alias} → nothing loaded now (auto: the default model)`;
    return { alias, text, hash: "#setup/aliases" };
  }
  // `lead` set nowhere runs on `big` (a router before 0.17.5 doesn't say so itself)
  let source = target ? a.sources?.[target[0]] : undefined;
  if (!target && alias.toLowerCase() === "lead" && find("big")) {
    target = find("big");
    source = "fallback";
  }
  // a router before 0.17.7: an unset alias names nothing; the default model runs it
  if (!target) return isLead ? { alias, text: `${alias} → not set (the default model)`, hash: "#setup/aliases" } : null;
  if (source === "fallback") return { alias, text: `${alias} → ${target[1]} (fallback: big)`, hash: "#setup/aliases" };
  if (source === "layout" && layout) return { alias, text: `${alias} → ${target[1]} (from layout ${layout})`, hash: `#setup/layouts/${encodeURIComponent(layout)}` };
  if (source === "default") return { alias, text: `${alias} → ${target[1]} (default)`, hash: "#setup/aliases" };
  // a router before 0.17.5: layout aliases only, no sources
  return { alias, text: `${alias} → ${target[1]}${layout ? ` (layout ${layout})` : ""}`, hash: layout ? `#setup/layouts/${encodeURIComponent(layout)}` : "#setup/aliases" };
}

/** The router admin's page for a hash, from the Parts menu's Sothoth entry (`/sothoth/admin/`). */
export function routerAdminLink(adminUrl: string | null | undefined, hash: string): string | null {
  if (!adminUrl) return null;
  return `${adminUrl.split("#")[0]}${hash}`;
}

/** The editor's state. */
export interface TeamForm {
  name: string;
  description: string;
  model: string;
  effort: string;
  watches: string[];
  allTools: boolean;
  tools: string[];
  prompt: string;
}

export const EFFORTS = ["", "low", "medium", "high"] as const;

export const emptyForm = (): TeamForm => ({ name: "", description: "", model: "", effort: "", watches: [], allTools: true, tools: [], prompt: "" });

export function formOf(a: TeamAgentDoc): TeamForm {
  return {
    name: a.name,
    description: a.description ?? "",
    model: a.model ?? "",
    effort: a.effort ?? "",
    watches: [...(a.watches ?? [])],
    allTools: a.tools === null || a.tools === undefined,
    tools: [...(a.tools ?? [])],
    prompt: a.prompt ?? "",
  };
}

/** Why a name can't be used (null: it can): 1-40 of a-z, 0-9 and '-'. */
export function nameError(name: string, taken: string[] = []): string | null {
  if (!name) return "Give the agent a name.";
  if (name.length > 40) return "Names are at most 40 characters.";
  if (!/^[a-z0-9-]+$/.test(name)) return "Use only a-z, 0-9 and '-'.";
  if (taken.includes(name)) return `There is already an agent called ${name}.`;
  return null;
}

/** The PUT body for the form (source and path are the server's, so they are left out). */
export function bodyOf(f: TeamForm): Omit<TeamAgentDoc, "source" | "path"> {
  const model = f.model.trim();
  const effort = f.effort.trim();
  return {
    name: f.name.trim(),
    description: f.description.trim(),
    ...(model ? { model } : {}),
    ...(effort ? { effort } : {}),
    watches: [...f.watches],
    tools: f.allTools ? null : [...f.tools],
    prompt: f.prompt,
  };
}

/** The badge by a member's name. */
export function badgeText(source: TeamAgentDoc["source"]): string {
  return source === "starter" ? "starter" : source === "edited" ? "edited" : "custom";
}

/** What removing a member does (null: it can't be removed; a starter is already built-in). */
export function removeLabel(source: TeamAgentDoc["source"]): string | null {
  return source === "edited" ? "Reset to built-in" : source === "custom" ? "Delete" : null;
}

/** The model line in the list. */
export const modelText = (a: TeamAgentDoc) => (a.model?.trim() ? a.model.trim() : "the Lead's model");

/** Adds or removes one item from a list, keeping the order of `all` when given. */
export function toggle(list: string[], item: string, on: boolean, all?: string[]): string[] {
  const next = on ? (list.includes(item) ? list : [...list, item]) : list.filter((x) => x !== item);
  return all ? all.filter((x) => next.includes(x)).concat(next.filter((x) => !all.includes(x))) : next;
}
