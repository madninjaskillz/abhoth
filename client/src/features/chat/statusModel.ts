// The chat's status strip (StatusStrip.tsx): context use, the model that answered, the Lead's mode.
// No imports, so node --test can load it.

/** The fields of the session's status line this needs (store/session.ts LiveStatus). */
export interface StatusLike {
  contextTokens: number;
  contextWindow: number;
  exact: boolean;
  systemTokens: number;
  toolTokens: number;
  historyTokens: number;
  lastPromptTokens?: number | null;
  compactAt: number;
  compactions: number;
  lastCompaction?: { before: number; after: number; at: string } | null;
  model?: string | null;
  servedModel?: string | null;
  engine: string;
  mode?: string | null;
  leadChoice?: string | null;
}

/** 950, 4.1k, 41k, 1.2M. */
export function compactTokens(n: number): string {
  const v = Math.max(0, Math.round(n));
  if (v < 1000) return String(v);
  if (v < 10_000) return `${(v / 1000).toFixed(1).replace(/\.0$/, "")}k`;
  if (v < 1_000_000) return `${Math.round(v / 1000)}k`;
  return `${(v / 1_000_000).toFixed(1).replace(/\.0$/, "")}M`;
}

export type Level = "ok" | "warn" | "full";

/** How full the window is, as the TUI's /context colours it: amber from 70 %, red from 90 %. */
export function contextLevel(used: number, window: number): Level {
  if (window <= 0) return "ok";
  const p = used / window;
  return p >= 0.9 ? "full" : p >= 0.7 ? "warn" : "ok";
}

export interface ContextView {
  /** "41k / 131k" (with "~" when estimated). */
  text: string;
  /** 0..100. */
  percent: number;
  level: Level;
  /** The breakdown, one line each. */
  details: string[];
}

/** The meter, or null when the session can't say (a bridge engine, no window). */
export function contextView(s: StatusLike | null | undefined): ContextView | null {
  if (!s || s.contextWindow <= 0) return null;
  const used = Math.max(0, s.contextTokens);
  const percent = Math.min(100, (used / s.contextWindow) * 100);
  const n = (x: number) => Math.round(x).toLocaleString("en-GB");
  const details = [
    `${n(used)} of ${n(s.contextWindow)} tokens (${percent.toFixed(percent < 10 ? 1 : 0)}%)`,
    s.exact ? "From the server's count of the last request, plus an estimate of what was added since." : "Estimated from the text (no server count yet).",
    `System prompt ~${n(s.systemTokens)} · tools ~${n(s.toolTokens)} · conversation ~${n(s.historyTokens)}`,
  ];
  if (s.lastPromptTokens) details.push(`Last request: ${n(s.lastPromptTokens)} prompt tokens (server)`);
  details.push(s.compactAt > 0 ? `Auto-compaction from ${n(s.compactAt)} tokens` : "Auto-compaction is off");
  if (s.compactions > 0) {
    const c = s.lastCompaction;
    details.push(
      `Compacted ${s.compactions === 1 ? "once" : `${s.compactions} times`}` +
        (c ? `; last ${n(c.before)} → ${n(c.after)} tokens${c.at ? ` at ${timeOf(c.at)}` : ""}` : ""),
    );
  }
  return {
    text: `${s.exact ? "" : "~"}${compactTokens(used)} / ${compactTokens(s.contextWindow)}`,
    percent,
    level: contextLevel(used, s.contextWindow),
    details,
  };
}

function timeOf(iso: string): string {
  const d = new Date(iso);
  return isNaN(d.getTime()) ? iso : d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

const same = (a?: string | null, b?: string | null) => !!a && !!b && a.toLowerCase() === b.toLowerCase();

/** A bridge's name in place of a model. */
const ENGINE_NAMES: Record<string, string> = { claude: "Claude Code", codex: "Codex" };

/** A bridge engine runs the turns on another CLI with its own model (no model to pick here). */
export function isBridgeEngine(engine: string | null | undefined): boolean {
  return !!engine && engine in ENGINE_NAMES;
}

/**
 * Why this tab's model cannot be picked, or null when it can. A remote tab (a shared session on
 * another server) can: its picker goes through this server to that server's `…/models` and
 * `…/model` (remote.rs), which apply their own rule: whoever may send that session prompts may
 * change its model. A bench run is only watched; a bridge engine uses its own model.
 */
export function modelLock(p: { readOnly?: boolean; engine?: string | null; started: boolean }): string | null {
  if (p.readOnly) return "A bench run: it can be watched, not driven, so its model is fixed.";
  if (isBridgeEngine(p.engine)) return "Turns run on a bridge engine, which uses its own model.";
  if (!p.started) return "The model can be changed once the session has started.";
  return null;
}

export interface ModelView {
  /** "qwen3.8-27b", or "auto → qwen3.8-27b" when the router chose. */
  text: string;
  /** What was asked for when another model answered ("auto"): hidden at phone width. */
  asked: string | null;
  /** The model shown last (what answered, else what is asked for). */
  main: string;
  title: string;
}

/** The model that answered; what was asked for when the router picked another (auto, a stale name). */
export function modelView(s: StatusLike | null | undefined, profile?: string | null): ModelView | null {
  if (!s) return null;
  const bridge = ENGINE_NAMES[s.engine];
  if (bridge) return { text: bridge, asked: null, main: bridge, title: `Turns run on ${bridge} (its own model and context).` };
  const asked = s.model ?? null;
  const served = s.servedModel ?? null;
  const chose = asked && served && !same(asked, served) ? asked : null;
  const main = served ?? asked ?? "no model";
  const text = chose ? `${chose} → ${main}` : main;
  const lines = [
    served ? `Answered by ${served}` : "No answer yet (the model asked for is shown)",
    asked ? `Asked for ${asked}` : "",
    profile ? `Profile ${profile}` : "",
  ].filter(Boolean);
  return { text, asked: chose, main, title: lines.join("\n") };
}

export interface ModeView {
  /** "auto → delegate", "hands-on", "peer". */
  text: string;
  /** The configured mode (auto, hands-on, orchestrator, peer). */
  mode: string;
  title: string;
}

const CHOICE_HELP: Record<string, string> = {
  delegate: "it hands the work to helpers",
  "hands-on": "it does the work itself",
  answer: "it answers without changing anything",
};

/**
 * The Lead's mode: the one chosen for the project (the picker) when known, else the session's; in
 * auto mode, what the Lead chose for the last request too. Null for a bridge (no mode applies).
 */
export function modeView(s: StatusLike | null | undefined, chosen?: string | null): ModeView | null {
  if (s && ENGINE_NAMES[s.engine]) return null;
  const mode = chosen ?? s?.mode ?? null;
  if (!mode) return null;
  const choice = mode === "auto" && s?.mode === "auto" ? s?.leadChoice ?? null : null;
  const pending = !!chosen && !!s?.mode && chosen !== s.mode;
  return {
    text: choice ? `${mode} → ${choice}` : mode,
    mode,
    title:
      `Lead mode: ${mode}` +
      (choice ? `; for the last request ${choice} (${CHOICE_HELP[choice] ?? choice})` : "") +
      (pending ? ` (applies from the next prompt; running ${s?.mode})` : ""),
  };
}

/** One line per mode, under each choice in the mode menu. */
export const MODE_LINES: Record<string, string> = {
  auto: "The Lead decides when to hand work to helpers",
  "hands-on": "The Lead does the work itself",
  orchestrator: "The Lead plans and delegates to helpers",
  team: "A Lead hands work to the agent team (Settings › Team)",
  peer: "Parallel pieces go to equal helpers",
};

/** What decides whether the mode chip can be switched. Profiles and layouts are not among
 *  them: the mode is a config setting (agent.leadMode / agent.peerMode), saved per project. */
export interface ModeSwitchInput {
  /** The tab is on another server. */
  remote: boolean;
  /** A bench run: watched, not driven. */
  readOnly: boolean;
  /** The server's startup session: its mode is set where it was started. */
  primary: boolean;
  /** Claude Code / Codex run their own loop: no modes. */
  bridge: boolean;
}

/** Whether the mode chip opens its menu, and if not, why (shown on hover and on a tap). */
export function modeSwitch(i: ModeSwitchInput): { switchable: boolean; why: string | null } {
  const why = i.remote
    ? "This tab runs on another server: change its mode there."
    : i.readOnly
      ? "A bench run can be watched, not driven: its mode is the bench's."
      : i.bridge
        ? "Claude Code and Codex run their own agent loop: the Lead modes don't apply."
        : i.primary
          ? "This is the server's startup session: its mode is set where the server was started (--mode). Open another project to choose a mode there."
          : null;
  return { switchable: why === null, why };
}
