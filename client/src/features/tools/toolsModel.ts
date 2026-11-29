// The Tools tab's model (docs/design/TOOLS.md): tool sets, what a tool's mode comes out as,
// which models use a set. Pure, so plain node can test it (test/toolsModel.test.ts). The rules
// mirror orca_core::agent::tool_sets.

export type Mode = "off" | "ask" | "allow";
export type Unlisted = "default" | "on" | Mode;
export type Risk = "ReadOnly" | "Moderate" | "Dangerous";
export type Source = "built-in" | "media" | "mcp" | "script" | "http";

export interface CatalogTool {
  name: string;
  description: string;
  risk: Risk;
  source: Source;
  group: string;
  settingsKeys: string[];
  mediaKind: string | null;
  advertisedByDefault: boolean;
  /** The old lists (permissions.disabledTools / alwaysApprove): what they say about it. */
  legacy: Mode | null;
  /** Media tools: whether an engine does the work now; if not, why and where to fix it. */
  availability?: Availability | null;
}

export interface Availability {
  available: boolean;
  reason?: string | null;
  fix?: { kind: "add-engine" | "router" | "use-router"; engineKind: string } | null;
}

const KIND_NAMES: Record<string, string> = { image: "an image", tts: "a speech", stt: "a transcription", music: "a music", video: "a video" };

/**
 * The fix button under a tool that can't work now: Local Engines → Add engine (that kind), the
 * Sothoth Router's admin pages for an admin when this app links them (`routerTabs`; else where
 * to add one, or a line to ask the router's admin), or back to the router for
 * a custom image server that won't answer. `tab`: the settings tab it opens; null = no button.
 */
export function fixFor(a: Availability | null | undefined, admin: boolean, routerTabs = admin): { label: string; tab: string | null; action?: "use-router" } | null {
  const f = a?.fix;
  if (!f) return null;
  const what = KIND_NAMES[f.engineKind] ?? "an";
  if (f.kind === "add-engine") return { label: `Add ${what} engine`, tab: `local-engines/add/${f.engineKind}` };
  if (f.kind === "use-router") return { label: "Use Sothoth Router instead", tab: null, action: "use-router" };
  if (admin && routerTabs) return { label: "Open Sothoth Router admin", tab: "inference" };
  return admin
    ? { label: `Add ${what} engine on your Sothoth Router (its Engine store).`, tab: null }
    : { label: `Ask your router admin to add ${what} engine.`, tab: null };
}

export interface ToolSet {
  name: string;
  modes: Record<string, string>;
  unlisted: Unlisted;
  /** Shown before the user edits it (not in config.json yet). */
  builtIn: boolean;
}

export interface CustomSetting {
  name: string;
  type: "text" | "int" | "bool" | "secret";
  description?: string;
  default?: unknown;
}

export interface CustomFunction {
  name: string;
  description?: string;
  parameters: { type?: string; properties?: Record<string, JsonSchema>; required?: string[] };
  http?: Record<string, unknown>;
}

export interface JsonSchema {
  type?: string;
  description?: string;
  enum?: unknown[];
  default?: unknown;
  items?: JsonSchema;
  properties?: Record<string, JsonSchema>;
}

export interface CustomTool {
  id: string;
  kind: "script" | "http";
  title?: string;
  description?: string;
  code?: string;
  spec?: string;
  baseUrl?: string;
  operations?: string[];
  timeoutSeconds: number;
  network: boolean;
  settings?: CustomSetting[];
  /** Secret values come back as {secret: true}. */
  values?: Record<string, unknown>;
  functions?: CustomFunction[];
}

export interface McpServer {
  command: string;
  args: string[];
  envKeys: string[];
  enabled: boolean;
}

export interface ToolsDoc {
  tools: CatalogTool[];
  sets: ToolSet[];
  defaultSet: string;
  modelSets: Record<string, string>;
  models: string[];
  approvals: { readOnly: boolean; moderate: boolean; all: boolean };
  toolProfile: string;
  custom: CustomTool[];
  mcpServers: Record<string, McpServer>;
  projectKey: string;
  /** Projects and their tool set override (null: by the model). */
  projects: { id: string; name: string; set: string | null }[];
}

export const DEFAULT_SET = "Default";

export const MODE_LABELS: Record<Mode, string> = { off: "Off", ask: "Ask", allow: "Always allow" };

export const UNLISTED_LABELS: Record<Unlisted, string> = {
  default: "As before (core tools on, the Approvals settings decide)",
  on: "On (every tool; the Approvals settings decide)",
  off: "Off",
  ask: "Ask",
  allow: "Always allow",
};

export const SOURCE_LABELS: Record<Source, string> = {
  "built-in": "Built-in",
  media: "Media",
  mcp: "MCP",
  script: "Script",
  http: "HTTP",
};

function parseMode(s: string | undefined): Mode | null {
  const t = (s ?? "").trim().toLowerCase();
  if (t === "off" || t === "disabled" || t === "never") return "off";
  if (t === "ask") return "ask";
  if (t === "allow" || t === "always") return "allow";
  return null;
}

/** The server's spelling of a server name in tool names (`mcp_{server}_{tool}`). */
export function mcpNamePart(server: string): string {
  return [...server].map((c) => (/[A-Za-z0-9]/.test(c) ? c.toLowerCase() : "_".repeat(c.length))).join("");
}

/** The set's own mode for a tool: by name, then its MCP server (`mcp:<server>`). */
export function listedMode(set: ToolSet, tool: string): Mode | null {
  const lower = tool.toLowerCase();
  for (const [k, v] of Object.entries(set.modes)) if (k.toLowerCase() === lower) return parseMode(v);
  for (const [k, v] of Object.entries(set.modes)) {
    if (!k.startsWith("mcp:")) continue;
    if (lower.startsWith(`mcp_${mcpNamePart(k.slice(4))}_`)) return parseMode(v);
  }
  return null;
}

/** Ask or Always allow by the Approvals settings and the tool's risk. */
export function byApprovals(risk: Risk, a: ToolsDoc["approvals"]): Mode {
  if (a.all) return "allow";
  if (risk === "ReadOnly" && a.readOnly) return "allow";
  if (risk === "Moderate" && a.moderate) return "allow";
  return "ask";
}

export interface Effective {
  mode: Mode;
  /** Where it comes from: the set, the old lists, or the set's rule for unlisted tools. */
  from: "set" | "legacy" | "unlisted";
}

/** What a tool comes out as in a set (TOOLS.md 3.1). */
export function effectiveMode(tool: CatalogTool, set: ToolSet, approvals: ToolsDoc["approvals"]): Effective {
  const listed = listedMode(set, tool.name);
  if (listed) return { mode: listed, from: "set" };
  if (set.name.toLowerCase() === DEFAULT_SET.toLowerCase() && tool.legacy) return { mode: tool.legacy, from: "legacy" };
  switch (set.unlisted) {
    case "off":
    case "ask":
    case "allow":
      return { mode: set.unlisted, from: "unlisted" };
    case "on":
      return { mode: byApprovals(tool.risk, approvals), from: "unlisted" };
    default:
      return { mode: tool.advertisedByDefault ? byApprovals(tool.risk, approvals) : "off", from: "unlisted" };
  }
}

/** The models assigned to a set, sorted. */
export function modelsUsing(doc: Pick<ToolsDoc, "modelSets">, set: string): string[] {
  return Object.entries(doc.modelSets)
    .filter(([, s]) => s.toLowerCase() === set.toLowerCase())
    .map(([m]) => m)
    .sort((a, b) => a.localeCompare(b));
}

/** The set a model uses (assignment, else the default set), as the agent picks it without a project override. */
export function setForModel(doc: Pick<ToolsDoc, "modelSets" | "defaultSet" | "sets">, model: string): string {
  const known = (n: string) => doc.sets.some((s) => s.name.toLowerCase() === n.toLowerCase());
  const by = (m: string) => Object.entries(doc.modelSets).find(([k]) => k.toLowerCase() === m.toLowerCase())?.[1];
  const tail = model.includes("/") ? model.slice(model.lastIndexOf("/") + 1) : null;
  const s = by(model) ?? (tail ? by(tail) : undefined);
  if (s && known(s)) return s;
  return known(doc.defaultSet) ? doc.defaultSet : DEFAULT_SET;
}

/** Tools grouped for display: groups in first-seen order, tools by name. */
export function groupTools(tools: CatalogTool[]): { group: string; tools: CatalogTool[] }[] {
  const out: { group: string; tools: CatalogTool[] }[] = [];
  for (const t of tools) {
    let g = out.find((x) => x.group === t.group);
    if (!g) out.push((g = { group: t.group, tools: [] }));
    g.tools.push(t);
  }
  for (const g of out) g.tools.sort((a, b) => a.name.localeCompare(b.name));
  return out;
}

/** Whether a tool matches the filter text (name, description, group). */
export function toolMatches(t: CatalogTool, q: string): boolean {
  const s = q.trim().toLowerCase();
  if (!s) return true;
  return [t.name, t.description, t.group, SOURCE_LABELS[t.source]].some((x) => x.toLowerCase().includes(s));
}

/** A new set's name: `base`, else `base 2`, `base 3`... */
export function freshSetName(base: string, sets: ToolSet[]): string {
  const taken = new Set(sets.map((s) => s.name.toLowerCase()));
  if (!taken.has(base.toLowerCase())) return base;
  for (let n = 2; ; n++) if (!taken.has(`${base} ${n}`.toLowerCase())) return `${base} ${n}`;
}

export function validSetName(n: string): boolean {
  return n.length > 0 && n.length <= 40 && n.trim() === n && !n.includes("/");
}

/** A custom tool id from a title: `My Weather!` -> `my_weather`. */
export function idFromTitle(title: string): string {
  const s = title
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "_")
    .replace(/^_+|_+$/g, "")
    .slice(0, 64);
  if (!s) return "tool";
  return /^[a-z]/.test(s) ? s : `t_${s}`.slice(0, 64);
}

/** The argument form's starting values from a function's schema (its defaults). */
export function sampleArgs(f: CustomFunction): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [k, p] of Object.entries(f.parameters.properties ?? {})) {
    if (p.default !== undefined) out[k] = p.default;
    else if (p.enum?.length) out[k] = p.enum[0];
    else if (p.type === "integer" || p.type === "number") out[k] = 0;
    else if (p.type === "boolean") out[k] = false;
    else if (p.type === "array") out[k] = [];
    else if (p.type === "object") out[k] = {};
    else out[k] = "";
  }
  return out;
}

/** A shell-like command line split into a command and arguments ("quoted parts" stay whole). */
export function splitCommand(line: string): { command: string; args: string[] } {
  const parts: string[] = [];
  let cur = "";
  let quote: string | null = null;
  let had = false;
  for (const c of line) {
    if (quote) {
      if (c === quote) quote = null;
      else cur += c;
    } else if (c === '"' || c === "'") {
      quote = c;
      had = true;
    } else if (/\s/.test(c)) {
      if (cur || had) parts.push(cur);
      cur = "";
      had = false;
    } else cur += c;
  }
  if (cur || had) parts.push(cur);
  return { command: parts[0] ?? "", args: parts.slice(1) };
}

/** `KEY=value` lines into an env map (blank and # lines skipped). */
export function parseEnv(text: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    if (!line || line.startsWith("#")) continue;
    const i = line.indexOf("=");
    if (i <= 0) continue;
    out[line.slice(0, i).trim()] = line.slice(i + 1).trim();
  }
  return out;
}

export const SCRIPT_TEMPLATE = `"""Text helpers (an example: replace it with your own).

Every public top-level function is a tool. Type hints and defaults become its arguments, the
docstring its description, and ":param x:" lines describe the arguments.
"""

import random

# Settings you fill in on the Tools tab (secrets are never shown again); read them from \`settings\`.
SETTINGS = {
    "sides": {"type": "int", "description": "Sides on a die", "default": 6},
}


def word_count(text: str) -> dict:
    """Count the words, lines and characters in a text.

    :param text: The text to count
    """
    return {"words": len(text.split()), "lines": len(text.splitlines()), "chars": len(text)}


def roll_dice(count: int = 1) -> list:
    """Roll dice.

    :param count: How many dice to roll
    """
    sides = int(settings.get("sides", 6))
    return [random.randint(1, sides) for _ in range(max(1, min(count, 100)))]
`;

/** A collapsed group's header: "Media · 6 tools" and its modes, "4 Always · 2 Ask" (most first). */
export function groupHeader(group: string, modes: Mode[]): { title: string; modes: string } {
  const n = modes.length;
  const short: Record<Mode, string> = { allow: "Always", ask: "Ask", off: "Off" };
  const counts = (["allow", "ask", "off"] as Mode[]).map((m) => ({ m, c: modes.filter((x) => x === m).length })).filter((x) => x.c > 0);
  counts.sort((a, b) => b.c - a.c);
  return { title: `${group} · ${n} ${n === 1 ? "tool" : "tools"}`, modes: counts.map((x) => `${x.c} ${short[x.m]}`).join(" · ") };
}

/**
 * Which groups show open: the ones the viewer opened (remembered), every group while the
 * filter has text (only matching groups are listed then), and the group of a deep-linked tool.
 */
export function openGroups(groups: { group: string; tools: { name: string }[] }[], remembered: string[], filter: string, focus: string | null): Set<string> {
  const out = new Set(remembered.filter((g) => groups.some((x) => x.group === g)));
  for (const g of groups) if (filter.trim() || (focus && g.tools.some((t) => t.name === focus))) out.add(g.group);
  return out;
}
