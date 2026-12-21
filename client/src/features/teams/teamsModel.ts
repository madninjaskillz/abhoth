// Teams (docs/design/TEAMS.md): each user's own agent teams, chosen and edited from the mode
// picker. The editor's state and every change it makes are pure functions here (no imports, no
// DOM), so plain node tests them (test/teamsModel.test.ts).

/** One team member (GET/PUT /api/teams/{id}). */
export interface TeamMember {
  name: string;
  description: string;
  /** The role prompt (markdown; may hold {{TASK}}, {{CWD}}, {{PLATFORM}}; the lead's {{TEAM}} and {{NOTES}}). */
  prompt: string;
  /** A router model or an alias (auto, big, fast, image, music, lead); empty: the Lead's model. */
  model: string;
  effort: string;
  watches: string[];
  /** The tools it may use; null: all. */
  tools: string[] | null;
}

export interface Team {
  id: string;
  name: string;
  owner?: string | null;
  /** The member that leads. */
  lead: string;
  members: TeamMember[];
  /** A built-in template (read-only). */
  builtin: boolean;
  from?: string | null;
  created: number;
  updated: number;
}

/** The router's model aliases now (null outside router mode). */
export interface TeamAliases {
  layout?: string | null;
  aliases?: Record<string, string>;
  sources?: Record<string, string>;
  autoChat?: string | null;
  error?: string;
}

/** GET /api/teams. */
export interface TeamsDoc {
  teams: Team[];
  templates: Team[];
  /** The team chosen last (an id of `teams` or `templates`), null: none. */
  selected: string | null;
  kinds: string[];
  tools: string[];
  aliases?: TeamAliases | null;
}

/** GET /api/projects/{pid}/team. */
export interface ProjectTeamDoc {
  team: string | null;
  name: string | null;
  /** The caller's own (or a template): theirs to edit. */
  mine: boolean;
  explicit: boolean;
  readOnly?: boolean;
}

export const STARTER_ID = "builtin:starter";
/** Aliases a member's model may name, in the dropdown's order. `lead`: the team's lead model. */
export const MODEL_ALIASES = ["auto", "big", "fast", "lead", "image", "music"] as const;
export const EFFORTS = ["", "low", "medium", "high"] as const;
export const DEFAULT_KINDS = ["llm", "image", "video", "music", "tts", "stt", "embedding"];

const ALIAS_LINES: Record<string, string> = {
  auto: "auto: whatever chat model is loaded now",
  big: "big: the layout's big model",
  fast: "fast: the layout's fast model",
  lead: "lead: the team's lead model",
  image: "image: the layout's image model",
  music: "music: the layout's music model",
};

/** The leading member, if `lead` names one. */
export function leadMember(t: Team): TeamMember | undefined {
  return t.members.find((m) => m.name.toLowerCase() === t.lead.trim().toLowerCase());
}

/** The team's lead model as the server reads it: the leading member's model; null: the router's (deprecated) `lead` alias. */
export function leadModel(t: Team): string | null {
  const m = leadMember(t)?.model.trim() ?? "";
  return m && m.toLowerCase() !== "lead" ? m : null;
}

/** "lead model: claude-opus" or the fallback words. */
export function leadModelText(t: Team): string {
  const m = leadModel(t);
  return m ?? "the router's lead alias (layout, then default, then big, then auto)";
}

// ── the editor's state ─────────────────────────────────────────────────────────────────────

export interface EditorState {
  team: Team;
  /** The member open in the detail pane (index), null: none. */
  open: number | null;
  /** Changed since loaded or saved. */
  dirty: boolean;
}

const clone = (t: Team): Team => ({ ...t, members: t.members.map((m) => ({ ...m, watches: [...m.watches], tools: m.tools ? [...m.tools] : null })) });

export function startEditing(t: Team): EditorState {
  const team = clone(t);
  const li = team.members.findIndex((m) => m.name === team.lead);
  return { team, open: team.members.length ? (li >= 0 ? li : 0) : null, dirty: false };
}

export type EditorAction =
  | { type: "open"; index: number | null }
  | { type: "rename"; name: string }
  | { type: "add" }
  | { type: "remove"; index: number }
  | { type: "duplicate"; index: number }
  | { type: "move"; index: number; by: -1 | 1 }
  | { type: "set"; index: number; patch: Partial<TeamMember> }
  | { type: "setLead"; name: string }
  | { type: "saved"; team: Team };

/** A member name not yet taken: `base`, `base-2`, `base-3`… */
export function freeName(taken: string[], base: string): string {
  const clean = base.toLowerCase().replace(/[^a-z0-9-]+/g, "-").replace(/^-+/, "").slice(0, 36) || "member";
  if (!taken.includes(clean)) return clean;
  for (let i = 2; ; i++) if (!taken.includes(`${clean}-${i}`)) return `${clean}-${i}`;
}

export const newMember = (name: string): TeamMember => ({
  name,
  description: "",
  prompt: "You are the team's {{ROLE}}.\n\n## Task\n{{TASK}}".replace("{{ROLE}}", name),
  model: "",
  effort: "",
  watches: ["llm"],
  tools: null,
});

export function editorReducer(s: EditorState, a: EditorAction): EditorState {
  const t = s.team;
  const names = t.members.map((m) => m.name);
  const withMembers = (members: TeamMember[], open: number | null, extra: Partial<Team> = {}): EditorState => ({
    team: { ...t, ...extra, members },
    open,
    dirty: true,
  });
  switch (a.type) {
    case "open":
      return { ...s, open: a.index };
    case "rename":
      return { ...s, team: { ...t, name: a.name }, dirty: true };
    case "add": {
      const m = newMember(freeName(names, "member"));
      return withMembers([...t.members, m], t.members.length);
    }
    case "remove": {
      if (a.index < 0 || a.index >= t.members.length) return s;
      const gone = t.members[a.index];
      const members = t.members.filter((_, i) => i !== a.index);
      const open = members.length ? Math.min(a.index, members.length - 1) : null;
      // removing the lead leaves the team without one until another is chosen
      return withMembers(members, open, gone.name === t.lead ? { lead: "" } : {});
    }
    case "duplicate": {
      const src = t.members[a.index];
      if (!src) return s;
      const base = src.name === "lead" ? "lead-copy" : src.name;
      const copy: TeamMember = { ...src, watches: [...src.watches], tools: src.tools ? [...src.tools] : null, name: freeName(names, base) };
      const members = [...t.members.slice(0, a.index + 1), copy, ...t.members.slice(a.index + 1)];
      return withMembers(members, a.index + 1);
    }
    case "move": {
      const j = a.index + a.by;
      if (a.index < 0 || j < 0 || j >= t.members.length) return s;
      const members = [...t.members];
      [members[a.index], members[j]] = [members[j], members[a.index]];
      return withMembers(members, s.open === a.index ? j : s.open === j ? a.index : s.open);
    }
    case "set": {
      const cur = t.members[a.index];
      if (!cur) return s;
      const next = { ...cur, ...a.patch };
      const members = t.members.map((m, i) => (i === a.index ? next : m));
      // renaming the lead keeps it the lead
      const lead = a.patch.name !== undefined && cur.name === t.lead ? next.name : t.lead;
      return withMembers(members, s.open, { lead });
    }
    case "setLead":
      return { ...s, team: { ...t, lead: a.name }, dirty: true };
    case "saved":
      return { ...startEditing(a.team), open: s.open !== null && s.open < a.team.members.length ? s.open : startEditing(a.team).open };
  }
}

// ── validation ─────────────────────────────────────────────────────────────────────────────

export interface Problem {
  level: "error" | "warning";
  /** The member it's about (null: the team). */
  member: string | null;
  text: string;
}

/** Why a member name can't be used (null: it can). */
export function memberNameError(name: string, others: string[]): string | null {
  if (!name) return "Give the member a name.";
  if (name.length > 40) return "Names are at most 40 characters.";
  if (!/^[a-z0-9][a-z0-9-]*$/.test(name)) return "Use only a-z, 0-9 and '-' (not first).";
  if (others.includes(name)) return `Two members are called ${name}.`;
  return null;
}

/** Is `model` something the router knows: an alias, a listed model, or empty (the Lead's)? */
export function knownModel(model: string, models: string[]): boolean {
  const m = model.trim();
  if (!m) return true;
  if ((MODEL_ALIASES as readonly string[]).includes(m.toLowerCase())) return true;
  return models.some((x) => x.toLowerCase() === m.toLowerCase());
}

/**
 * What stops a save (errors) and what is worth knowing (warnings: a model the router doesn't
 * list now, since it may load later). `models`: the router's models; null: not known (no warnings).
 */
export function problems(t: Team, models: string[] | null): Problem[] {
  const out: Problem[] = [];
  if (!t.name.trim()) out.push({ level: "error", member: null, text: "Give the team a name." });
  if (!t.members.length) out.push({ level: "error", member: null, text: "A team needs at least one member: its lead." });
  const lead = leadMember(t);
  if (t.members.length && !lead) out.push({ level: "error", member: null, text: "Choose the member that leads the team." });
  t.members.forEach((m, i) => {
    const others = t.members.filter((_, j) => j !== i).map((x) => x.name);
    const ne = memberNameError(m.name, others);
    if (ne) out.push({ level: "error", member: m.name, text: ne });
    if (!m.prompt.trim()) out.push({ level: "error", member: m.name, text: `${m.name || "A member"}'s prompt is empty.` });
    const isLead = lead?.name === m.name;
    if (!isLead && !m.description.trim()) out.push({ level: "error", member: m.name, text: `${m.name}'s description is empty: the Lead picks members by it.` });
    if (!isLead && m.name === "lead") out.push({ level: "error", member: m.name, text: "Only the leading member may be called 'lead'." });
    if (m.tools && !m.tools.some((x) => x.trim())) out.push({ level: "error", member: m.name, text: `${m.name} has no tools: choose all tools, or name at least one.` });
    if (models && !knownModel(m.model, models))
      out.push({ level: "warning", member: m.name, text: `${m.name}: the router doesn't list ${m.model.trim()} now (it may load later).` });
  });
  return out;
}

export const hasErrors = (p: Problem[]) => p.some((x) => x.level === "error");

/** The PUT body: the team as edited, names and lists tidied. */
export function bodyOf(t: Team): Team {
  return {
    ...t,
    name: t.name.trim(),
    lead: t.lead.trim(),
    members: t.members.map((m) => ({
      ...m,
      name: m.name.trim(),
      description: m.description.trim(),
      model: m.model.trim(),
      effort: m.effort.trim(),
      tools: m.tools ? m.tools.map((x) => x.trim()).filter(Boolean) : null,
    })),
  };
}

// ── the model dropdown ─────────────────────────────────────────────────────────────────────

export interface ModelOption {
  value: string;
  label: string;
}

/**
 * A member's model choices: the Lead's model (empty), the aliases (with what each names now),
 * the router's models, and the current value when it is none of those (so it isn't lost).
 */
export function modelOptions(current: string, models: string[], aliases: TeamAliases | null | undefined, isLead: boolean): ModelOption[] {
  const now = (a: string) => {
    if (!aliases) return "";
    if (a === "auto") return aliases.autoChat ? ` → ${aliases.autoChat}` : "";
    const hit = Object.entries(aliases.aliases ?? {}).find(([k]) => k.toLowerCase() === a);
    return hit ? ` → ${hit[1]}` : "";
  };
  const out: ModelOption[] = [
    { value: "", label: isLead ? "router's lead alias (deprecated fallback)" : "the Lead's model" },
  ];
  for (const a of MODEL_ALIASES) {
    if (isLead && a === "lead") continue;
    out.push({ value: a, label: `${ALIAS_LINES[a]}${a === "lead" ? "" : now(a)}` });
  }
  const seen = new Set(out.map((o) => o.value.toLowerCase()));
  for (const m of [...models].sort((a, b) => a.localeCompare(b))) {
    if (seen.has(m.toLowerCase())) continue;
    seen.add(m.toLowerCase());
    out.push({ value: m, label: m });
  }
  const c = current.trim();
  if (c && !seen.has(c.toLowerCase())) out.push({ value: c, label: `${c} (not listed now)` });
  return out;
}

/** Adds or removes one item, keeping the order of `all`. */
export function toggle(list: string[], item: string, on: boolean, all: string[]): string[] {
  const next = on ? (list.includes(item) ? list : [...list, item]) : list.filter((x) => x !== item);
  return all.filter((x) => next.includes(x)).concat(next.filter((x) => !all.includes(x)));
}

// ── the mode picker's Team section ─────────────────────────────────────────────────────────

export interface TeamChoice {
  id: string;
  label: string;
  builtin: boolean;
}

/** The team dropdown: the user's teams, then the templates. */
export function teamChoices(doc: TeamsDoc | undefined): TeamChoice[] {
  if (!doc) return [];
  return [
    ...doc.teams.map((t) => ({ id: t.id, label: t.name, builtin: false })),
    ...doc.templates.map((t) => ({ id: t.id, label: `${t.name} (built-in)`, builtin: true })),
  ];
}

/** The team in use for a project: its own choice, else the user's last chosen, else the starter. */
export function currentTeamId(project: ProjectTeamDoc | undefined, doc: TeamsDoc | undefined): string {
  return project?.team ?? doc?.selected ?? STARTER_ID;
}

/** "New team" sources: the templates, then the user's teams to copy. */
export function newTeamSources(doc: TeamsDoc | undefined): TeamChoice[] {
  if (!doc) return [];
  return [
    ...doc.templates.map((t) => ({ id: t.id, label: `${t.name} (template)`, builtin: true })),
    ...doc.teams.map((t) => ({ id: t.id, label: `Copy of ${t.name}`, builtin: false })),
  ];
}

/** A default name for a new team made from `source`. */
export function newTeamName(doc: TeamsDoc | undefined, sourceId: string): string {
  const src = [...(doc?.templates ?? []), ...(doc?.teams ?? [])].find((t) => t.id === sourceId);
  const taken = new Set((doc?.teams ?? []).map((t) => t.name));
  const base = src ? (src.builtin ? "My team" : `${src.name} (copy)`) : "My team";
  if (!taken.has(base)) return base;
  for (let i = 2; ; i++) if (!taken.has(`${base} ${i}`)) return `${base} ${i}`;
}
