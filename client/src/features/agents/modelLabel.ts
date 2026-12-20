// The model an agent bar shows: the one that actually served it, not the alias in the config.
// No imports, so plain node runs the tests.

/** The parts of an agent the label needs (LiveAgent from the session store). */
export interface ModelAgent {
  slot?: string | null;
  model?: string | null;
  /** The model id it sends (a gateway alias such as "qwen3.8-27b"); null for a bridge. */
  requestedModel?: string | null;
  /** What answered its last request; null = not known yet (or the server only echoed the alias). */
  servedModel?: string | null;
  /** Why a helper runs on its model (spawn, role, schedule, lead, parent, default); none for the Lead. */
  modelSource?: string | null;
}

/** Words for why an agent runs on its model ("from lead", "set for this agent"); null = not said. */
export function modelSourceText(source: string | null | undefined): string | null {
  switch (source) {
    case "spawn":
      return "set for this agent";
    case "role":
      return "its agent type's model";
    case "schedule":
      return "provider schedule";
    case "lead":
      return "from lead";
    case "parent":
      return "from the agent that started it";
    case "default":
      return "default model";
    default:
      return null;
  }
}

/** The parts of the live server layout the label needs (LiveLayout from the profiles API). */
export interface ModelLayout {
  layout?: string | null;
  cards?: Record<string, { engine?: string | null; model?: string | null; options?: { alias?: string | null } | null } | null> | null;
}

export interface ModelLabel {
  /** Shown on the bar. */
  text: string;
  /** Explains where the name comes from (the tooltip). */
  tip: string;
  /** served = its last reply said; layout = the live server layout; config = only the config's name. */
  source: "served" | "layout" | "config";
  /** The card it ran on, when the slot says. */
  card: string | null;
  /** Why it runs on that model ("from lead", "set for this agent"); null for the Lead. */
  why: string | null;
}

/** "B3" → "B"; "A" → "A"; "waiting", "—", "claude" → null (only when the layout has that card). */
export function cardOfSlot(slot: string | null | undefined, layout?: ModelLayout | null): string | null {
  const m = /^([A-Za-z])\d*$/.exec((slot ?? "").trim());
  if (!m) return null;
  const card = m[1].toUpperCase();
  return layout?.cards && !layout.cards[card] ? null : card;
}

/** "glimmer · card B": the model and the card its lane is on (just the model when no card is known). */
export function placeText(label: Pick<ModelLabel, "text" | "card">): string {
  if (!label.text) return label.card ? `card ${label.card}` : "";
  return label.card ? `${label.text} · card ${label.card}` : label.text;
}

/** The name a live card serves: its engine's alias, else its model file. */
export function cardModel(c: { engine?: string | null; model?: string | null; options?: { alias?: string | null } | null } | null | undefined): string | null {
  if (!c || c.engine === "off") return null;
  return c.options?.alias || c.model || null;
}

/**
 * What the bar shows. <paramref name="localModel"/> is the model the Lead asks for: an agent asking
 * for the same one runs on the local server, so the live layout may stand in for a reply not seen yet.
 */
export function modelLabel(agent: ModelAgent, layout?: ModelLayout | null, localModel?: string | null): ModelLabel {
  const l = baseLabel(agent, layout, localModel);
  const why = modelSourceText(agent.modelSource);
  return why ? { ...l, why, tip: `${l.tip} (${why})` } : { ...l, why: null };
}

function baseLabel(agent: ModelAgent, layout?: ModelLayout | null, localModel?: string | null): Omit<ModelLabel, "why"> {
  const requested = agent.requestedModel ?? null;
  const card = cardOfSlot(agent.slot, layout);
  const onCard = card ? ` (card ${card})` : "";
  const served = agent.servedModel || null;
  if (served) {
    const tip = requested && requested !== served ? `requested ${requested} → served by ${served}${onCard}` : `served by ${served}${onCard}`;
    return { text: served, tip, source: "served", card };
  }
  const local = !!requested && (card !== null || !localModel || requested === localModel);
  if (local && layout?.cards) {
    let live: string | null = null;
    if (card) live = cardModel(layout.cards[card]);
    else {
      const all = [...new Set(Object.values(layout.cards).map(cardModel).filter((m): m is string => !!m))];
      live = all.length ? all.join(" / ") : null;
    }
    if (live) {
      const where = layout.layout ? `live layout ${layout.layout}` : "live layout";
      return { text: live, tip: `requested ${requested} → ${where}: ${live}${onCard} (no reply seen yet)`, source: "layout", card };
    }
  }
  const name = agent.model || requested || "";
  return { text: name, tip: name ? `model ${name}` : "model —", source: "config", card };
}
