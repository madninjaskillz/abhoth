import { useEffect, useMemo, useRef, useState } from "react";
import { useBackClose } from "@/features/mobile/nav";
import { isApp } from "@/lib/app";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { ArrowLeft, Laptop, Loader2, MessageCircleQuestion, MonitorSmartphone, SendHorizontal, ShieldQuestion, Square, Trash2, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { csrfHeaders, sessionEnded } from "@/lib/auth";
import { cn } from "@/lib/utils";
import { ago, apply, busy, byDevice, pending, rows, waitingCount, type Row, type SessionView, type SyncedSummary } from "./syncedModel";

/**
 * Shared sessions (D160): the sessions the user's desktop apps synced to this web UI host. Read
 * them live, answer their questions and approvals (delivered back to the machine that runs the
 * agent), send a prompt or stop a turn. Only the user's own sessions are ever listed.
 */

async function call<T>(method: string, url: string, body?: unknown): Promise<T> {
  const res = await fetch(url, {
    method,
    credentials: "same-origin",
    headers: { ...(body === undefined ? {} : { "Content-Type": "application/json" }), ...(method === "GET" ? {} : csrfHeaders()) },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const data = await res.json().catch(() => ({}));
  if (res.status === 401) sessionEnded();
  if (!res.ok) throw new Error((data as { error?: string }).error || res.statusText);
  return data as T;
}

export const syncedApi = {
  list: () => call<{ sessions: SyncedSummary[] }>("GET", "/api/synced"),
  relay: (key: string, body: Record<string, unknown>) => call<{ ok: boolean; error?: string }>("POST", `/api/synced/${encodeURIComponent(key)}/relay`, body),
  forget: (key: string) => call<{ ok: boolean }>("DELETE", `/api/synced/${encodeURIComponent(key)}`),
};

/** The list, polled; shared by the header button and the page. */
export function useSyncedList() {
  return useQuery({ queryKey: ["synced"], queryFn: syncedApi.list, refetchInterval: 15000, retry: false });
}

/** The header's badge count (what waits for an answer). */
export function useSyncedWaiting(): { any: boolean; waiting: number } {
  const q = useSyncedList();
  const list = q.data?.sessions ?? [];
  return { any: list.length > 0, waiting: waitingCount(list) };
}

export function SyncedPage({ onClose, initial }: { onClose?: () => void; initial?: string | null }) {
  const list = useSyncedList();
  const [open, setOpen] = useState<string | null>(initial ?? null);
  // The phone layout: Android's back button returns to the list.
  useBackClose(isApp() && !!open, () => setOpen(null));
  const sessions = useMemo(() => list.data?.sessions ?? [], [list.data]);
  const groups = useMemo(() => byDevice(sessions), [sessions]);

  return (
    <div className="flex h-full min-h-0 flex-col" data-testid="synced-page">
      <div className="flex items-center gap-2 border-b px-3 py-2">
        {open ? (
          <button className="rounded p-1 hover:bg-accent md:hidden" onClick={() => setOpen(null)} aria-label="Back to the list">
            <ArrowLeft className="size-4" />
          </button>
        ) : null}
        <MonitorSmartphone className="size-4 text-muted-foreground" />
        <span className="text-sm font-medium">Shared sessions</span>
        <span className="text-xs text-muted-foreground">from your devices</span>
        {onClose && (
          <button className="ml-auto rounded p-1 hover:bg-accent" onClick={onClose} aria-label="Close" data-testid="synced-close">
            <X className="size-4" />
          </button>
        )}
      </div>
      <div className="flex min-h-0 flex-1">
        <aside className={cn("w-full shrink-0 overflow-y-auto border-r md:w-72", open && "hidden md:block")} data-testid="synced-list">
          {list.isLoading && <div className="p-4 text-sm text-muted-foreground">Loading…</div>}
          {list.error && <div className="p-4 text-sm text-destructive">{String((list.error as Error).message)}</div>}
          {list.isSuccess && sessions.length === 0 && (
            <div className="space-y-2 p-4 text-sm text-muted-foreground" data-testid="synced-empty">
              <p>No shared sessions yet.</p>
              <p className="text-xs">In the desktop app, turn on Settings &gt; Sync and sign in with this account. Its sessions then show here, and on your phone.</p>
            </div>
          )}
          {groups.map((g) => (
            <div key={g.deviceId} className="border-b py-1">
              <div className="flex items-center gap-2 px-3 py-1.5 text-xs text-muted-foreground">
                <Laptop className="size-3.5" />
                <span className="truncate font-medium">{g.deviceName}</span>
                <span className={cn("ml-auto size-2 rounded-full", g.online ? "bg-emerald-500" : "bg-muted-foreground/40")} title={g.online ? "Online" : "Offline"} />
              </div>
              {g.sessions.map((s) => (
                <button
                  key={s.key}
                  onClick={() => setOpen(s.key)}
                  className={cn("flex w-full items-center gap-2 px-3 py-2 text-left text-sm hover:bg-accent", open === s.key && "bg-accent")}
                  data-testid="synced-item"
                >
                  <span className="min-w-0 flex-1">
                    <span className="block truncate">{s.title || s.key}</span>
                    <span className="block truncate text-[11px] text-muted-foreground">
                      {s.busy ? "Working…" : ago(s.updated)}
                      {s.model ? ` · ${s.model}` : ""}
                    </span>
                  </span>
                  {s.pendingQuestions + s.pendingPermissions > 0 && (
                    <span className="rounded-full bg-primary px-1.5 text-[11px] font-medium text-primary-foreground" data-testid="synced-waiting">
                      {s.pendingQuestions + s.pendingPermissions}
                    </span>
                  )}
                </button>
              ))}
            </div>
          ))}
        </aside>
        <main className={cn("min-w-0 flex-1", !open && "hidden md:block")}>
          {open ? <SessionPane key={open} sessionKey={open} onGone={() => setOpen(null)} /> : (
            <div className="hidden h-full items-center justify-center text-sm text-muted-foreground md:flex">Pick a session.</div>
          )}
        </main>
      </div>
    </div>
  );
}

function SessionPane({ sessionKey, onGone }: { sessionKey: string; onGone: () => void }) {
  const qc = useQueryClient();
  const [view, setView] = useState<SessionView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [reload, setReload] = useState(0);
  const bottom = useRef<HTMLDivElement>(null);
  const gone = useRef(onGone);
  gone.current = onGone;

  useEffect(() => {
    const es = new EventSource(`/api/synced/${encodeURIComponent(sessionKey)}/stream`, { withCredentials: true });
    es.onmessage = (m) => {
      try {
        const msg = JSON.parse(m.data);
        if (msg.type === "reload") return setReload((n) => n + 1);
        setView((v) => {
          const next = apply(v, msg);
          if (v && !next) gone.current();
          return next;
        });
        setError(null);
      } catch { /* a keep-alive */ }
    };
    es.onerror = () => setError("Reconnecting…");
    return () => es.close();
  }, [sessionKey, reload]);

  const r = useMemo(() => (view ? rows(view) : []), [view]);
  const p = useMemo(() => (view ? pending(view) : { questions: [], permissions: [] }), [view]);
  const running = view ? busy(view) : false;
  useEffect(() => {
    // Not returned: scrollIntoView gives a Promise in newer browsers, which React would call.
    bottom.current?.scrollIntoView({ block: "end" });
  }, [r.length, p.questions.length, p.permissions.length]);

  const relay = async (body: Record<string, unknown>) => {
    const res = await syncedApi.relay(sessionKey, body);
    if (!res.ok) throw new Error(res.error || "Not delivered.");
    void qc.invalidateQueries({ queryKey: ["synced"] });
  };

  if (!view) {
    return <div className="flex h-full items-center justify-center text-sm text-muted-foreground">{error ?? <Loader2 className="size-5 animate-spin" />}</div>;
  }
  const s = view.session;
  return (
    <div className="flex h-full min-h-0 flex-col" data-testid="synced-session">
      <div className="flex items-center gap-2 border-b px-4 py-2 text-sm">
        <span className="min-w-0 truncate font-medium">{s.title}</span>
        <span className="truncate text-xs text-muted-foreground">on {s.deviceName}{s.model ? ` · ${s.model}` : ""}</span>
        <span className={cn("ml-auto shrink-0 rounded px-1.5 py-0.5 text-[11px]", s.online ? "bg-emerald-500/15 text-emerald-600 dark:text-emerald-400" : "bg-muted text-muted-foreground")} data-testid="synced-presence">
          {s.online ? "online" : "offline"}
        </span>
        {!s.online && (
          <button className="rounded p-1 text-muted-foreground hover:bg-accent" title="Forget this session" onClick={() => void syncedApi.forget(sessionKey).then(() => { void qc.invalidateQueries({ queryKey: ["synced"] }); onGone(); })}>
            <Trash2 className="size-4" />
          </button>
        )}
      </div>
      <div className="min-h-0 flex-1 space-y-3 overflow-y-auto px-4 py-3 text-sm" data-testid="synced-transcript">
        {r.map((row, i) => <RowView key={i} row={row} />)}
        {running && <div className="flex items-center gap-2 text-xs text-muted-foreground"><Loader2 className="size-3 animate-spin" /> Working…</div>}
        <div ref={bottom} />
      </div>
      {(p.questions.length > 0 || p.permissions.length > 0) && (
        <div className="space-y-3 border-t bg-primary/5 px-4 py-3" data-testid="synced-pending">
          {p.permissions.map((perm) => <PermissionCard key={perm.id} perm={perm} online={s.online} relay={relay} />)}
          {p.questions.map((q) => <QuestionCard key={q.id} q={q} online={s.online} relay={relay} />)}
        </div>
      )}
      <Composer online={s.online} running={running} relay={relay} />
      {error && <div className="border-t px-4 py-1 text-[11px] text-muted-foreground">{error}</div>}
    </div>
  );
}

function RowView({ row }: { row: Row }) {
  switch (row.kind) {
    case "user":
      return (
        <div className="flex justify-end">
          <div className="max-w-[85%] whitespace-pre-wrap break-words rounded-lg rounded-br-sm border border-primary/25 bg-primary/12 px-3 py-2">{row.text}</div>
        </div>
      );
    case "assistant":
      return <div className={cn("md", row.live && "streaming-caret")}><ReactMarkdown remarkPlugins={[remarkGfm]}>{row.text}</ReactMarkdown></div>;
    case "thinking":
      return <details className="text-xs text-muted-foreground"><summary>Thinking</summary><div className="whitespace-pre-wrap">{row.text}</div></details>;
    case "tool":
      return (
        <details className={cn("rounded border px-2 py-1 text-xs", row.isError && "border-destructive/50")}>
          <summary className="cursor-pointer font-mono">{row.tool}{row.result === undefined ? " …" : ""}</summary>
          {row.text && <pre className="mt-1 max-h-40 overflow-auto whitespace-pre-wrap break-all text-muted-foreground">{row.text}</pre>}
          {row.result && <pre className="mt-1 max-h-60 overflow-auto whitespace-pre-wrap break-all">{row.result}</pre>}
        </details>
      );
    default:
      return <div className="text-xs text-muted-foreground">{row.text}</div>;
  }
}

type RelayFn = (body: Record<string, unknown>) => Promise<void>;

function useSend(relay: RelayFn) {
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const send = async (body: Record<string, unknown>) => {
    if (sending) return false;
    setSending(true);
    setError(null);
    try {
      await relay(body);
      return true;
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      setSending(false);
    }
  };
  return { sending, error, send };
}

function PermissionCard({ perm, online, relay }: { perm: { id: string; tool: string; risk: string }; online: boolean; relay: RelayFn }) {
  const { sending, error, send } = useSend(relay);
  const decide = (decision: string) => void send({ kind: "permission", id: perm.id, decision });
  return (
    <div className="space-y-2 text-sm" data-testid="synced-permission">
      <div className="flex items-center gap-2">
        <ShieldQuestion className="size-4 text-primary" />
        <span>Run <b className="font-mono">{perm.tool}</b>?</span>
        {perm.risk && <span className="text-xs text-muted-foreground">({perm.risk} risk)</span>}
      </div>
      <div className="flex flex-wrap gap-1.5">
        <Button size="sm" disabled={!online || sending} onClick={() => decide("yes")} data-testid="synced-allow">Allow</Button>
        <Button size="sm" variant="outline" disabled={!online || sending} onClick={() => decide("all")}>Allow for this session</Button>
        <Button size="sm" variant="outline" disabled={!online || sending} onClick={() => decide("no")}>Deny</Button>
      </div>
      {!online && <p className="text-xs text-muted-foreground">The device is offline; answer when it is back.</p>}
      {error && <p className="text-xs text-destructive" role="alert">{error}</p>}
    </div>
  );
}

function QuestionCard({ q, online, relay }: { q: { id: string; question: string; options: string[] }; online: boolean; relay: RelayFn }) {
  const { sending, error, send } = useSend(relay);
  const [own, setOwn] = useState("");
  const answer = (a: string) => a.trim() && void send({ kind: "answer", id: q.id, answer: a });
  return (
    <div className="space-y-2 text-sm" data-testid="synced-question">
      <div className="flex items-start gap-2">
        <MessageCircleQuestion className="mt-0.5 size-4 shrink-0 text-primary" />
        <span className="whitespace-pre-wrap font-medium">{q.question}</span>
      </div>
      <div className="flex flex-wrap gap-1.5">
        {q.options.map((o, i) => (
          <Button key={i} size="sm" variant="outline" disabled={!online || sending} onClick={() => answer(o)} data-testid="synced-option">{o}</Button>
        ))}
      </div>
      <form className="flex items-center gap-2" onSubmit={(e) => { e.preventDefault(); answer(own); }}>
        <input className="h-8 min-w-0 flex-1 rounded-md border bg-background px-2 text-sm" placeholder="Your own answer" value={own} onChange={(e) => setOwn(e.target.value)} disabled={!online || sending} />
        <Button size="sm" type="submit" disabled={!online || sending || !own.trim()}><SendHorizontal className="size-4" /></Button>
      </form>
      {error && <p className="text-xs text-destructive" role="alert">{error}</p>}
    </div>
  );
}

function Composer({ online, running, relay }: { online: boolean; running: boolean; relay: RelayFn }) {
  const { sending, error, send } = useSend(relay);
  const [text, setText] = useState("");
  return (
    <div className="border-t px-4 py-2">
      <form className="flex items-end gap-2" onSubmit={(e) => { e.preventDefault(); if (text.trim()) void send({ kind: "prompt", text }).then((ok) => ok && setText("")); }}>
        <textarea
          className="max-h-40 min-h-9 min-w-0 flex-1 resize-none rounded-md border bg-background px-2 py-1.5 text-sm"
          rows={1}
          placeholder={online ? "Send to the agent on this device…" : "The device is offline."}
          value={text}
          disabled={!online || sending}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => { if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); e.currentTarget.form?.requestSubmit(); } }}
          data-testid="synced-prompt"
        />
        {running && (
          <Button type="button" size="sm" variant="outline" disabled={!online || sending} onClick={() => void send({ kind: "cancel" })} title="Stop the turn">
            <Square className="size-4" />
          </Button>
        )}
        <Button type="submit" size="sm" disabled={!online || sending || !text.trim()}><SendHorizontal className="size-4" /></Button>
      </form>
      {error && <p className="mt-1 text-xs text-destructive" role="alert">{error}</p>}
    </div>
  );
}
