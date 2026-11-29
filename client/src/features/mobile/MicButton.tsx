import { useEffect, useRef, useState } from "react";
import { Loader2, Mic, Square } from "lucide-react";
import { transcribe } from "@/lib/app";
import { listen, micAvailable, micError, type Recording } from "./recorder";
import { cn } from "@/lib/utils";

/**
 * Push to talk in the chat's composer (D160): hold the mic and speak, let go and the words go
 * into the box (the router's speech to text). A short tap starts it instead; tap again to stop.
 */
export function MicButton({ onText, onError, className }: { onText: (t: string) => void; onError: (e: string | null) => void; className?: string }) {
  const [state, setState] = useState<"idle" | "listening" | "working">("idle");
  const rec = useRef<Recording | null>(null);
  const downAt = useRef(0);
  const pressStarted = useRef(false);
  const [level, setLevel] = useState(0);

  useEffect(() => {
    if (state !== "listening") return;
    const t = setInterval(() => setLevel(rec.current?.level() ?? 0), 80);
    return () => clearInterval(t);
  }, [state]);
  useEffect(() => () => rec.current?.cancel(), []);

  if (!micAvailable()) return null;

  const start = async () => {
    onError(null);
    try {
      rec.current = await listen();
      setState("listening");
    } catch (e) {
      onError(micError(e));
      setState("idle");
    }
  };
  const stop = async () => {
    const r = rec.current;
    rec.current = null;
    if (!r) return;
    setState("working");
    try {
      const wav = await r.stop();
      if (wav) {
        const t = await transcribe(wav);
        if (t) onText(t);
        else onError("Nothing was heard.");
      }
    } catch (e) {
      onError(`Speech to text: ${String((e as Error)?.message ?? e)}`);
    } finally {
      setState("idle");
    }
  };

  return (
    <button
      type="button"
      className={cn(
        "relative inline-flex size-11 shrink-0 touch-none select-none items-center justify-center rounded-full transition-colors",
        state === "listening" ? "bg-destructive text-destructive-foreground" : "text-muted-foreground hover:bg-accent active:bg-accent",
        className,
      )}
      style={state === "listening" ? { boxShadow: `0 0 0 ${4 + level * 10}px hsl(var(--destructive) / 0.3)` } : undefined}
      aria-label={state === "listening" ? "Stop and transcribe" : "Hold to talk"}
      title={state === "listening" ? "Stop and transcribe" : "Hold to talk (or tap to start and stop)"}
      data-testid="mic"
      disabled={state === "working"}
      onContextMenu={(e) => e.preventDefault()}
      onPointerDown={(e) => {
        e.preventDefault();
        downAt.current = performance.now();
        pressStarted.current = state === "idle";
        if (state === "idle") void start();
      }}
      onPointerUp={() => {
        const held = performance.now() - downAt.current;
        // Held: push to talk ends on release. A tap toggles: the second tap stops.
        if (pressStarted.current ? held > 450 : state === "listening") void stop();
      }}
    >
      {state === "working" ? <Loader2 className="size-5 animate-spin" /> : state === "listening" ? <Square className="size-4" /> : <Mic className="size-5" />}
    </button>
  );
}
