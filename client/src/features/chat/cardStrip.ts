// The chat's card strip (StatusStrip.tsx CardStrip): one chip per card saying what runs there,
// and the card panel behind it. From the router's model list (`GET /v1/abhoth/models` `cards`,
// routers from 0.16.89). No imports, so node --test can load it.

/** A card as the router lists it (lib/api.ts RouterCard). */
export interface StripCard {
  id: string;
  engine?: string;
  model?: string;
  online: boolean;
  server?: string;
  label?: string;
  device?: string;
  memoryGib?: number;
  engineTitle?: string;
  modelTitle?: string;
  /** serving, busy, switching, offline, service, off ("" or absent: not known). */
  state?: string;
  busy?: number;
  lanes?: number;
  context?: number;
  heldBy?: string;
  services?: string[];
  serviceKinds?: string[];
  note?: string;
}

export interface StripDoc {
  models: { id: string; title?: string; kind?: string; engine?: string }[];
  cards?: StripCard[];
}

/** The dot: green serving, amber busy, pulsing switching, red offline, hollow always-on, grey off. */
export type Dot = "serving" | "busy" | "switching" | "offline" | "service" | "off";

export interface Chip {
  id: string;
  dot: Dot;
  /** "Qwen4 35B-A3B · ninfer", "images", "off". */
  text: string;
  /** The tooltip / screen reader line. */
  title: string;
}

/** "image" -> "images", "tts" -> "speech". */
const KIND_WORDS: Record<string, string> = {
  image: "images",
  video: "video",
  tts: "speech",
  stt: "transcription",
  music: "music",
  embedding: "embeddings",
};

export function kindsText(kinds: string[] | undefined): string {
  const words: string[] = [];
  for (const k of kinds ?? []) {
    const w = KIND_WORDS[k] ?? k;
    if (!words.includes(w)) words.push(w);
  }
  return words.join(", ");
}

/** 262144 -> "256K", 131072 -> "128K", 1048576 -> "1M". */
export function ctxLabel(n?: number | null): string | null {
  if (!n || n <= 0) return null;
  if (n >= 1048576 && n % 1048576 === 0) return `${n / 1048576}M`;
  if (n >= 1024) return `${Math.round(n / 1024)}K`;
  return String(n);
}

/** What a card is: "V100-SXM3 32 GB", "CPU · 64 GB RAM". */
export function cardLabel(c: StripCard): string {
  const label = c.label?.trim() ?? "";
  const mem = c.memoryGib && c.memoryGib > 0 ? `${Math.round(c.memoryGib)} GB` : "";
  if (c.device === "cpu") return [label || "CPU", mem && `${mem} RAM`].filter(Boolean).join(" · ");
  if (!label) return mem ? `GPU ${mem}` : "GPU";
  return mem && !/\d\s*G(i)?B/i.test(label) ? `${label} ${mem}` : label;
}

/** One server over several cards: "A+B · 64 GB" on the card whose server spans the others
 *  (the cards that say `heldBy` it), with their memory together; null for a card on its own. */
export function spanLabel(doc: StripDoc, c: StripCard): string | null {
  const held = (doc.cards ?? []).filter((h) => h.heldBy === c.id && h.id !== c.id);
  if (!held.length) return null;
  const all = [c, ...held];
  const gib = all.every((x) => x.memoryGib && x.memoryGib > 0) ? all.reduce((a, x) => a + (x.memoryGib ?? 0), 0) : 0;
  return `${all.map((x) => x.id).join("+")}${gib ? ` · ${Math.round(gib)} GB` : ""}`;
}

/** The card's state word, from the router's (older routers: online or not). */
export function dotOf(c: StripCard): Dot {
  switch (c.state) {
    case "serving":
    case "busy":
    case "switching":
    case "offline":
    case "service":
    case "off":
      return c.state;
  }
  if (c.online) return (c.busy ?? 0) > 0 ? "busy" : "serving";
  return c.model ? "offline" : "off";
}

const modelOf = (c: StripCard) => c.modelTitle ?? c.model ?? "";
const engineOf = (c: StripCard) => c.engine ?? c.engineTitle ?? "";

/** One chip per card. */
export function cardChips(doc: StripDoc): Chip[] {
  return (doc.cards ?? []).map((c) => {
    const dot = dotOf(c);
    const services = kindsText(c.serviceKinds) || (c.services ?? []).join(", ");
    const runs = modelOf(c) ? [modelOf(c), engineOf(c)].filter(Boolean).join(" · ") : "";
    const text =
      dot === "service" ? services || "always on" : runs || (dot === "offline" ? "offline" : dot === "off" ? "nothing loaded" : services || "");
    return { id: c.id, dot, text, title: `Card ${c.id}: ${cardState(c)}${runs ? ` · ${runs}` : services ? ` · ${services}` : ""}` };
  });
}

/** "idle", "busy: 2 replies", "switching models", "offline", "always on", "nothing loaded". */
export function cardState(c: StripCard): string {
  const dot = dotOf(c);
  const n = c.busy ?? 0;
  switch (dot) {
    case "serving":
      return c.heldBy ? `serving with card ${c.heldBy}` : n > 0 ? `busy: ${n} ${n === 1 ? "reply" : "replies"}` : "idle";
    case "busy":
      return `busy: ${n} ${n === 1 ? "reply" : "replies"}`;
    case "switching":
      return "switching models";
    case "offline":
      return "offline";
    case "service":
      return "always on";
    default:
      return "nothing loaded";
  }
}

/** One line per card for the panel. */
export interface PanelRow {
  id: string;
  dot: Dot;
  /** "V100-SXM3 32 GB"; a server over several cards adds its span: "V100-SXM3 32 GB · A+B · 64 GB". */
  label: string;
  /** "Qwen4 35B-A3B (Q8)" or "ComfyUI: images, video". */
  runs: string;
  /** "ninfer-merged". */
  engine: string;
  /** "1 lane", "4 lanes". */
  lanes: string | null;
  /** "256K". */
  context: string | null;
  /** "idle", "busy: 2 replies", "always on". */
  state: string;
  /** The admin's note (admin keys only). */
  note: string | null;
}

export function panelRows(doc: StripDoc): PanelRow[] {
  return (doc.cards ?? []).map((c) => {
    const services = (c.services ?? []).join(", ");
    const kinds = kindsText(c.serviceKinds);
    const svc = services ? (kinds ? `${services}: ${kinds}` : services) : kinds;
    const runs = modelOf(c) ? (svc ? `${modelOf(c)} · ${svc}` : modelOf(c)) : svc || "nothing loaded";
    return {
      id: c.id,
      dot: dotOf(c),
      label: [cardLabel(c), spanLabel(doc, c)].filter(Boolean).join(" · "),
      runs,
      engine: modelOf(c) ? engineOf(c) : "",
      lanes: modelOf(c) && c.lanes ? `${c.lanes} ${c.lanes === 1 ? "lane" : "lanes"}` : null,
      context: modelOf(c) ? ctxLabel(c.context) : null,
      state: cardState(c),
      note: c.note ?? null,
    };
  });
}

/** The panel's title: "Cards on DeepThought" (one server), else "Cards". */
export function panelTitle(doc: StripDoc): string {
  const servers = [...new Set((doc.cards ?? []).map((c) => c.server).filter(Boolean))];
  return servers.length === 1 ? `Cards on ${servers[0]}` : "Cards";
}

/** "Claude Opus / Sonnet / Haiku: cloud, no card", or null when there is no cloud model. */
export function cloudLine(doc: StripDoc): string | null {
  const cloud = doc.models.filter((m) => m.kind === "cloud");
  if (!cloud.length) return null;
  const titles = cloud.map((m) => m.title?.trim() || m.id.replace(/^claude-/i, "Claude ").replace(/(^|\s)([a-z])/g, (_, s, ch) => s + ch.toUpperCase()));
  const claude = titles.every((t) => t.startsWith("Claude "));
  const list = claude ? `Claude ${titles.map((t) => t.slice(7)).join(" / ")}` : titles.join(", ");
  return `${list}: cloud, no card`;
}

/**
 * The strip folded for a phone: "A·B Qwen4" when the language cards run one model,
 * "A Qwen4 · B Inkling 2 Mini" when they differ, the always-on cards left out. Null: no card
 * runs a model.
 */
export function phoneSummary(doc: StripDoc): string | null {
  const llm = (doc.cards ?? []).filter((c) => modelOf(c) && dotOf(c) !== "service");
  if (!llm.length) return null;
  const titles = [...new Set(llm.map(modelOf))];
  if (titles.length === 1) return `${llm.map((c) => c.id).join("·")} ${titles[0].split(/\s+/)[0]}`;
  return llm.map((c) => `${c.id} ${modelOf(c).split(/\s+/)[0]}`).join(" · ");
}
