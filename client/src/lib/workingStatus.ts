// The chat's "working" line: what the running turn is doing now, for how long and (while
// tokens stream) how many and how fast. The phase is the server's (orca-core live::phase, a
// `phase` event whenever it changes), built from real signals only: a request went out, the
// server took it, the router is loading the model, reasoning or reply text arrives, a tool
// runs, a request is asked again. The CLI's status line shows the same words.
//
// A session that sends no phases (an older server, another server's shared session) falls
// back to what the transcript itself shows: a streaming reply, a tool without a result.

import type { LiveAgent, WorkingPhase } from "@/store/session";

/** "4.2s", or "1m 05s" from a minute on (the CLI's format). */
export function formatElapsed(ms: number): string {
  const s = Math.max(0, ms) / 1000;
  if (s >= 60) return `${Math.floor(s / 60)}m ${String(Math.floor(s % 60)).padStart(2, "0")}s`;
  return `${s.toFixed(1)}s`;
}

/** " · ~142 tokens · 11.5 tok/s" (the rate from half a second on); empty without a count. */
export function formatTokens(tokens: number | null | undefined, ms: number): string {
  if (!tokens || tokens <= 0) return "";
  const s = ms / 1000;
  const rate = s > 0.5 ? ` · ${(tokens / s).toFixed(1)} tok/s` : "";
  return ` · ~${tokens} token${tokens === 1 ? "" : "s"}${rate}`;
}

/** Sub-agents running now (the Lead and a bridge's progress bars are not sub-agents). */
export function runningSubAgents(agents: LiveAgent[]): number {
  return agents.filter((a) => !a.isLead && a.type !== "progress" && (a.status === "running" || a.status === "pending")).length;
}

export interface WorkingInput {
  busy: boolean;
  /** What the transcript alone shows (lib/moods phaseFromItems): the label without a phase. */
  fallback: string;
  /** The server's phase; null or undefined when it sends none. */
  phase?: WorkingPhase | null;
  /** Permission prompts and questions waiting for the user. */
  pending?: number;
  /** When the turn started (ms; 0 = not known): the clock of a turn without phases. */
  turnStartedAt?: number;
  subAgents?: number;
  now: number;
}

/** The working line's text: label, time, tokens, sub-agents. Empty when idle. */
export function workingText(w: WorkingInput): string {
  if (!w.busy) return "";
  if ((w.pending ?? 0) > 0) return "Waiting for your answer";
  const agents = w.subAgents ? ` · ${w.subAgents} sub-agent${w.subAgents === 1 ? "" : "s"}` : "";
  if (w.phase) {
    const ms = Math.max(0, w.now - w.phase.since);
    return `${w.phase.label} · ${formatElapsed(ms)}${formatTokens(w.phase.tokens, ms)}${agents}`;
  }
  const label = w.fallback || "Working";
  const time = w.turnStartedAt ? ` · ${formatElapsed(w.now - w.turnStartedAt)}` : "";
  return `${label}${time}${agents}`;
}
