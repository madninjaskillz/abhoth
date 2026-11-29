import { useEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Cpu } from "lucide-react";
import { csrfHeaders, sessionEnded } from "@/lib/auth";
import type { ImageTarget } from "@/features/tools/imageSendTo";
import { cn } from "@/lib/utils";
import {
  ROUTER_CHOSEN,
  chipText,
  choosableKinds,
  preferenceChange,
  selectedChoice,
  servedBy,
  servedTitle,
  statusText,
  type EngineChoicesDoc,
} from "@/lib/engineChoices";

async function call<T>(method: string, url: string, body?: unknown): Promise<T> {
  const res = await fetch(url, {
    method,
    credentials: "same-origin",
    headers: { ...(body === undefined ? {} : { "Content-Type": "application/json" }), ...(method === "GET" ? {} : csrfHeaders()) },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const data = await res.json().catch(() => undefined);
  if (!res.ok) {
    if (res.status === 401) sessionEnded();
    throw new Error((data as { error?: string } | undefined)?.error ?? res.statusText);
  }
  return data as T;
}

export const engineChoicesKey = ["engine-choices"];

/** Save one kind's engine preference ("" = Router chosen); the Tools settings tab uses it too. */
export function putEnginePreference(kind: string, value: string) {
  return call<{ preferences: Record<string, string> }>("PUT", "/api/engine-preferences", preferenceChange(kind, value));
}

/** Where generate_image sends its work now ("Send images to"; GET /api/image-target). */
export function getImageTarget() {
  return call<ImageTarget>("GET", "/api/image-target");
}

export function useEngineChoices(live: boolean) {
  return useQuery({
    queryKey: engineChoicesKey,
    queryFn: () => call<EngineChoicesDoc>("GET", "/api/engine-choices"),
    staleTime: live ? 0 : 60_000,
    refetchInterval: live ? 15_000 : false,
  });
}

/**
 * The composer's "Engines" chip: one dropdown per media kind the router has two or more engines
 * for (image, speech, transcription, music, video), each "Router chosen" until the user picks one.
 * The pick is the user's default (every project) and a soft hint: the router tries that engine
 * first and falls back when it is down. Hidden when nothing has a choice (one engine per kind,
 * or Local Engines mode, which lists none yet).
 */
export function MediaEngines() {
  const [open, setOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const box = useRef<HTMLSpanElement>(null);
  const qc = useQueryClient();
  const q = useEngineChoices(open);
  const doc = q.data;
  const kinds = choosableKinds(doc);

  useEffect(() => {
    if (!open) return;
    const down = (e: MouseEvent) => {
      if (box.current && !box.current.contains(e.target as Node)) setOpen(false);
    };
    const key = (e: KeyboardEvent) => e.key === "Escape" && setOpen(false);
    document.addEventListener("mousedown", down);
    document.addEventListener("keydown", key);
    return () => {
      document.removeEventListener("mousedown", down);
      document.removeEventListener("keydown", key);
    };
  }, [open]);

  if (!kinds.length) return null;
  const prefs = doc?.preferences ?? {};

  const change = async (kind: string, value: string) => {
    setError(null);
    try {
      const r = await call<{ preferences: Record<string, string> }>("PUT", "/api/engine-preferences", preferenceChange(kind, value));
      qc.setQueryData<EngineChoicesDoc>(engineChoicesKey, (d) => (d ? { ...d, preferences: r.preferences } : d));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };
  const set = kinds.some((k) => prefs[k.kind]);

  return (
    <span ref={box} className="relative inline-flex" data-testid="media-engines">
      <button
        className={cn("inline-flex items-center gap-1 rounded px-1 hover:bg-muted", set && "font-medium text-primary")}
        title="Which engine the agent's image, speech, transcription and music tools ask the router for"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
        data-testid="media-engines-chip"
      >
        <Cpu className="size-3" />
        {chipText(doc)}
      </button>
      {open && (
        <div
          className="absolute bottom-full left-0 z-30 mb-1 w-96 max-w-[calc(100vw-2rem)] space-y-2 rounded-md border bg-panel p-3 text-xs shadow-lg"
          role="dialog"
          aria-label="Media engines"
          data-testid="media-engines-menu"
        >
          <div className="font-medium">Media engines</div>
          <p className="text-[11px] text-muted-foreground">
            The router tries the engine you pick first and falls back to another when it is down. Your default for every project.
          </p>
          {kinds.map((k) => {
            const sel = selectedChoice(k, prefs);
            return (
              <label key={k.kind} className="flex items-center gap-2" data-testid="media-engine-kind" data-kind={k.kind}>
                <span className="w-24 shrink-0">{k.label}</span>
                <select
                  className="min-w-0 flex-1 rounded border bg-background px-1 py-0.5 text-[11px]"
                  value={sel.id ?? ""}
                  onChange={(e) => void change(k.kind, e.target.value)}
                  data-testid={`media-engine-${k.kind}`}
                >
                  <option value="">{ROUTER_CHOSEN}</option>
                  {k.choices.map((c) => (
                    <option key={c.id} value={c.id}>
                      {c.label}
                      {statusText(c.status)}
                    </option>
                  ))}
                  {!sel.listed && sel.id && <option value={sel.id}>{sel.id} (not listed now)</option>}
                </select>
              </label>
            );
          })}
          {(error || doc?.error) && <div className="text-destructive">{error ?? doc?.error}</div>}
        </div>
      )}
    </span>
  );
}

/** A Migo Bridge's card without its server prefix (`STUDIO-GPU0` -> `GPU0`), as the router labels it. */
function localCard(server: string, card: string): string {
  const prefix = `${server.toUpperCase()}-`;
  return card.startsWith(prefix) ? card.slice(prefix.length) : card;
}

/** On a media tool's card: which engine served the call (from its "Served by:" line). */
export function ServedByBadge({ result }: { result?: string | null }) {
  const s = servedBy(result);
  if (!s) return null;
  const miss = s.preferred != null && s.preferred !== "hit";
  return (
    <span
      className={cn("rounded border px-1 text-[10px] font-normal text-muted-foreground", miss && "border-warning/50 text-warning")}
      title={servedTitle(s)}
      data-testid="served-by"
    >
      {s.server}
      {s.card ? `/${localCard(s.server, s.card)}` : ""}
    </span>
  );
}
