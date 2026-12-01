// Settings → Shared sessions (desktop app, D160): sync this app's sessions to the web UI host
// (the session hub) so the web UI and the phone can follow them and answer their questions.
// Sign in with Abhoth gives this device its own key (the hub's Account > API keys lists it;
// revoking it there stops the sync). The key never reaches this page.
import { useEffect, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Copy, Link2, Loader2, LogIn, LogOut } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/misc";
import { csrfHeaders } from "@/lib/auth";
import { syncStatusLine, type SyncView } from "./syncModel";

const QK = ["settings-sync"];

async function call(method: string, path: string, body?: unknown): Promise<SyncView & { url?: string }> {
  const res = await fetch(`/api/settings/sync${path}`, {
    method,
    credentials: "same-origin",
    headers: { ...(body === undefined ? {} : { "Content-Type": "application/json" }), ...(method === "GET" ? {} : csrfHeaders()) },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error((data as { error?: string }).error || res.statusText);
  return data as SyncView & { url?: string };
}

export function SyncPanel() {
  const qc = useQueryClient();
  const q = useQuery({ queryKey: QK, queryFn: () => call("GET", ""), refetchInterval: 4000 });
  const [hub, setHub] = useState("");
  const [edited, setEdited] = useState(false);
  useEffect(() => {
    if (!edited && q.data) setHub(q.data.hubUrl ?? "");
  }, [q.data, edited]);
  const save = useMutation({
    mutationFn: (body: Record<string, unknown>) => call("PUT", "", body),
    onSuccess: (v) => {
      qc.setQueryData(QK, v);
      setEdited(false);
    },
  });
  // The hub's sign-in page, once asked for: shown with a Copy button in case no browser opened.
  const [started, setStarted] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const signIn = useMutation({
    mutationFn: () => call("POST", "/sign-in"),
    // The desktop window opens other sites in the system browser; a browser tab opens a new one.
    onSuccess: (v) => {
      if (!v.url) throw new Error("The server gave no sign-in address.");
      setStarted(v.url);
      setCopied(false);
      window.open(v.url, "_blank", "noopener");
    },
  });
  useEffect(() => {
    if (q.data?.signedIn) setStarted(null);
  }, [q.data?.signedIn]);
  const copy = async (url: string) => {
    try {
      await navigator.clipboard.writeText(url);
      setCopied(true);
    } catch {
      setCopied(false);
    }
  };
  const signOut = useMutation({ mutationFn: () => call("POST", "/sign-out"), onSuccess: (v) => qc.setQueryData(QK, v) });

  if (q.isLoading) return <div className="py-4 text-sm text-muted-foreground">Loading…</div>;
  if (q.isError || !q.data) return <div className="py-4 text-sm text-destructive">{(q.error as Error)?.message ?? "No answer"}</div>;
  const s = q.data;
  const line = syncStatusLine(s);
  const err = save.error ?? signIn.error ?? signOut.error;
  return (
    <section className="mt-3 space-y-3 rounded-md border p-3 text-sm" data-testid="settings-sync" data-state={s.status.state}>
      <label className="flex items-center gap-2">
        <input type="checkbox" checked={s.enabled} onChange={(e) => save.mutate({ enabled: e.target.checked })} data-testid="sync-enabled" />
        <span>Sync sessions to {s.hub ? <span className="font-mono">{s.hub}</span> : "the web UI host"}</span>
      </label>
      <div className="flex flex-wrap items-center gap-2 text-xs">
        <Badge>{line.badge}</Badge>
        <span className={line.bad ? "text-destructive" : "text-muted-foreground"} data-testid="sync-status">{line.text}</span>
      </div>
      <form className="flex flex-wrap items-center gap-2" onSubmit={(e) => { e.preventDefault(); save.mutate({ hubUrl: hub }); }}>
        <span className="text-xs text-muted-foreground">Web UI host</span>
        <input
          className="h-8 min-w-0 flex-1 rounded-md border bg-background px-2 font-mono text-xs"
          placeholder={s.defaultHub ?? "https://host:8093"}
          value={hub}
          onChange={(e) => { setHub(e.target.value); setEdited(true); }}
          data-testid="sync-hub"
        />
        <Button size="sm" variant="outline" type="submit" disabled={!edited || save.isPending}><Link2 className="size-4" /> Save</Button>
      </form>
      {s.defaultHub && <p className="text-xs text-muted-foreground">Empty: the router's web UI ({s.defaultHub}).</p>}
      <div className="flex flex-wrap items-center gap-2">
        {s.signedIn ? (
          <>
            <span className="text-xs">Signed in as <b>{s.username}</b> ({s.deviceName}).</span>
            <Button size="sm" variant="outline" onClick={() => signOut.mutate()} disabled={signOut.isPending} data-testid="sync-sign-out">
              <LogOut className="size-4" /> Sign out
            </Button>
          </>
        ) : (
          <Button size="sm" onClick={() => signIn.mutate()} disabled={!s.hub || signIn.isPending} data-testid="sync-sign-in">
            {signIn.isPending ? <Loader2 className="size-4 animate-spin" /> : <LogIn className="size-4" />} Sign in with Abhoth
          </Button>
        )}
      </div>
      {started && !s.signedIn && (
        <div className="space-y-1 rounded-md bg-muted/50 p-2 text-xs" data-testid="sync-sign-in-started">
          <p>Your browser opened the sign-in page. Sign in there and allow this device; this panel updates when it is done.</p>
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-muted-foreground">No browser opened? Open this link in one on this computer:</span>
            <input
              readOnly
              className="h-7 min-w-0 flex-1 rounded-md border bg-background px-2 font-mono text-xs"
              value={started}
              onFocus={(e) => e.currentTarget.select()}
              data-testid="sync-sign-in-url"
            />
            <Button size="sm" variant="outline" type="button" onClick={() => void copy(started)} data-testid="sync-sign-in-copy">
              <Copy className="size-4" /> {copied ? "Copied" : "Copy link"}
            </Button>
          </div>
        </div>
      )}
      <p className="text-xs text-muted-foreground">
        The web UI host keeps each session's messages, state and pending questions, and sends answers given there (or on your phone) back to this app. It works while the web UI host is up.
      </p>
      {err && <p className="text-xs text-destructive" role="alert">{(err as Error).message}</p>}
    </section>
  );
}
