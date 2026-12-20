// A model's short, friendly name for labels: the thinking block ("Qwen4 thinking…") and the
// tabs ("Lead (Claude Opus)", "abhoth (Caveling 2 Mini)"). The router's title when it lists the
// model, else the id tidied: no provider prefix, file extension, quantisation or date.
// No imports, so node --test can load it.

/** A listed model's names and title (`GET /v1/abhoth/models`, PickerModel). */
export interface TitledModel {
  id: string;
  title?: string;
  aliases?: string[];
}

/** Ids (and aliases), lower-cased, to the router's titles. */
export type TitleIndex = Map<string, string>;

export function titleIndex(models: readonly TitledModel[] | null | undefined): TitleIndex {
  const out: TitleIndex = new Map();
  for (const m of models ?? []) {
    const t = m.title?.trim();
    if (!t) continue;
    for (const n of [m.id, ...(m.aliases ?? [])]) if (n) out.set(n.trim().toLowerCase(), t);
  }
  return out;
}

/** Placeholders that name no model ("auto" before the router picks one). */
const NO_MODEL = new Set(["", "auto", "default", "the model"]);

/** A model id worth naming, trimmed; null for none or a placeholder. */
export function realModel(id: string | null | undefined): string | null {
  const m = id?.trim() ?? "";
  return NO_MODEL.has(m.toLowerCase()) ? null : m;
}

// Quantisation, format and packaging words dropped from an id (after a -, _ or .).
const NOISE =
  /[-_.](?:gguf|ninfer|safetensors|awq|gptq|exl2|mlx|hf|fp8|fp16|bf16|int4|int8|nvfp4|mxfp4|\d+bit|i?q\d(?:_k)?(?:_[msl0-9]+)?|instruct|it)(?=$|[-_.])/gi;
// A release date at the end: -20250514, -2025-05-14.
const DATE = /[-_](?:\d{8}|\d{4}-\d{2}-\d{2})$/;
// Claude's family names: "claude-opus-5-5" reads "Opus 5.5".
const CLAUDE = /^claude[-_](?=(?:opus|sonnet|haiku|fable)\b)/i;

function word(t: string): string {
  if (/[A-Z]/.test(t.slice(1))) return t; // already cased: "GLM", "MoE"
  const lower = t.toLowerCase();
  if (/^\d+(?:\.\d+)?[bkmt]$/.test(lower)) return lower.toUpperCase(); // 35b -> 35B
  if (/^a\d+(?:\.\d+)?b$/.test(lower)) return lower.toUpperCase(); // a3b -> A3B
  const split = /^([a-z]+)(\d+(?:\.\d+)?)$/.exec(lower); // caveling2 -> Caveling 2
  if (split) return `${cap(split[1])} ${split[2]}`;
  return cap(t);
}

const cap = (t: string) => (t ? t[0].toUpperCase() + t.slice(1) : t);

/** An id as words: "caveling2-mini" -> "Caveling 2 Mini", "claude-opus-5-5" -> "Opus 5.5". */
export function prettyModelId(id: string): string {
  let s = id.trim();
  const slash = s.lastIndexOf("/");
  if (slash >= 0 && slash < s.length - 1) s = s.slice(slash + 1);
  let prev = "";
  while (prev !== s) {
    prev = s;
    s = s.replace(NOISE, "").replace(DATE, "");
  }
  s = s.replace(CLAUDE, "");
  const tokens = s.split(/[-_\s]+/).filter(Boolean);
  // Short number runs are a version: "5", "5" -> "5.5".
  const out: string[] = [];
  for (const t of tokens) {
    const last = out[out.length - 1];
    if (/^\d{1,2}$/.test(t) && last && /(?:^|\s|\.)\d{1,2}$/.test(last) && !/\d\.\d+$/.test(last)) {
      out[out.length - 1] = `${last}.${t}`;
    } else {
      out.push(word(t));
    }
  }
  return out.join(" ") || id.trim();
}

/** The name to show for `id`: the router's title, else the tidied id; null for no model. */
export function friendlyModelName(id: string | null | undefined, titles?: TitleIndex | null): string | null {
  const m = realModel(id);
  if (!m) return null;
  const key = m.toLowerCase();
  const slash = key.lastIndexOf("/");
  const title = titles?.get(key) ?? (slash >= 0 ? titles?.get(key.slice(slash + 1)) : undefined);
  return title ?? prettyModelId(m);
}

/** At most `max` characters, else cut with an ellipsis. */
export function clip(s: string, max: number): string {
  if (s.length <= max) return s;
  return `${s.slice(0, Math.max(1, max - 1)).trimEnd()}\u2026`;
}

/** The longest model name a thinking label shows (it never wraps on a phone). */
export const THINKING_NAME_MAX = 22;
/** The longest model name a tab shows in its brackets. */
export const TAB_NAME_MAX = 16;

/** The thinking block's label: "Opus 5.5 thinking…" while it streams, "Opus 5.5 thought" after. */
export function thinkingLabel(streaming: boolean, model?: string | null, titles?: TitleIndex | null): string {
  const verb = streaming ? "thinking\u2026" : "thought";
  const name = friendlyModelName(model, titles);
  return name ? `${clip(name, THINKING_NAME_MAX)} ${verb}` : verb;
}

/** A tab's model part: the short name for its brackets and the full one for its tooltip. */
export interface TabModel {
  /** "Caveling 2 Mini" (clipped to TAB_NAME_MAX). */
  short: string;
  /** "Caveling 2 Mini (caveling2-mini)": the name and, when it differs, the id. */
  full: string;
}

export function tabModel(model: string | null | undefined, titles?: TitleIndex | null): TabModel | null {
  const m = realModel(model);
  const name = friendlyModelName(m, titles);
  if (!m || !name) return null;
  return { short: clip(name, TAB_NAME_MAX), full: name === m ? m : `${name} (${m})` };
}

/** "Lead (Claude Opus)": a label with its model in brackets (the label alone without one). */
export function withModel(label: string, model: TabModel | null): string {
  return model ? `${label} (${model.short})` : label;
}

/** The model a session runs on, from its status line: what answered, else what it asks for. */
export function sessionModel(status: { model?: string | null; servedModel?: string | null } | null | undefined, fallback?: string | null): string | null {
  return realModel(status?.servedModel) ?? realModel(status?.model) ?? realModel(fallback);
}
