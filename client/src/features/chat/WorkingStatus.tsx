import { useEffect, useState } from "react";
import { useSession } from "@/store/session";
import { runningSubAgents, workingText } from "@/lib/workingStatus";

/**
 * The main chat's working line: what the running turn is doing now (the server's phase),
 * for how long, and the tokens streamed so far. `fallback` is what the transcript alone
 * shows, used when the server sends no phases.
 */
export function WorkingStatus({ fallback }: { fallback: string }) {
  const busy = useSession((s) => s.busy);
  const phase = useSession((s) => s.phase);
  const pending = useSession((s) => s.permissions.length + s.questions.length);
  const turnStartedAt = useSession((s) => s.turnStartedAt);
  const subAgents = useSession((s) => runningSubAgents(s.agents));
  const [now, setNow] = useState(() => Date.now());
  // The clock: a few times a second while a turn runs, not at all when idle.
  useEffect(() => {
    if (!busy) return;
    setNow(Date.now());
    const t = setInterval(() => setNow(Date.now()), 250);
    return () => clearInterval(t);
  }, [busy]);
  const text = workingText({ busy, fallback, phase, pending, turnStartedAt, subAgents, now: Math.max(now, phase?.since ?? 0) });
  return <span className="tabular-nums" data-testid="working-status" data-phase={phase?.phase ?? ""}>{text || fallback}</span>;
}
