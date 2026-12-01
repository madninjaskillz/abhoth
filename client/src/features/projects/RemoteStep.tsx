import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Check, Cloud, Loader2, RefreshCw } from "lucide-react";
import { api, type RemoteProject, type RemoteStatus } from "@/lib/api";
import { Button } from "@/components/ui/button";
import { openSettings } from "@/features/settings/settingsNav";
import { cn } from "@/lib/utils";

/**
 * The [+] tab's "On <server>" step (desktop app, remote.rs): the projects of the server this app
 * is signed in to (Settings > Shared sessions). Connecting opens a tab that shows and drives that
 * project's session on the server: its history first, then everything as it happens, whoever
 * types (the web UI, this app, another desktop). Its tools work on the server's files.
 */
export function RemoteStep({ status, onAdded }: { status: RemoteStatus; onAdded: (p: { id: string }) => void }) {
  const qc = useQueryClient();
  const list = useQuery({ queryKey: ["remote-projects"], queryFn: api.remoteProjects, enabled: status.ready, retry: false });
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  if (!status.ready) {
    return (
      <div className="flex flex-col gap-2 text-xs" data-testid="remote-signed-out">
        <p className="text-muted-foreground">{status.problem ?? "This app is not signed in to a server."}</p>
        <p className="text-muted-foreground">
          Sign in under Settings &gt; Shared sessions (Sign in with Abhoth); then the server's projects are listed here.
        </p>
        <div className="flex justify-end">
          <Button size="sm" variant="outline" onClick={() => openSettings("sync")}>Open Shared sessions</Button>
        </div>
      </div>
    );
  }

  const connect = async (p: RemoteProject) => {
    if (p.attached) {
      onAdded({ id: p.attached });
      return;
    }
    setBusy(p.id);
    setError(null);
    try {
      const { id } = await api.remoteAttach(p.id);
      await qc.invalidateQueries({ queryKey: ["projects"] });
      void qc.invalidateQueries({ queryKey: ["remote-projects"] });
      onAdded({ id });
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };

  const projects = list.data?.projects ?? [];
  return (
    <div className="flex flex-col gap-2 text-xs" data-testid="remote-step">
      <div className="flex items-center gap-2 text-muted-foreground">
        <Cloud className="size-3.5 shrink-0" />
        <span className="min-w-0 flex-1">
          Open a session that runs on <span className="font-medium text-foreground">{status.host}</span>. Everyone connected to it (the web
          UI, other desktops) sees the same conversation, and prompts from anyone queue in turn. Its tools work on that server's files.
        </span>
        <Button size="sm" variant="ghost" className="h-7 px-2" onClick={() => void list.refetch()} aria-label="Refresh" disabled={list.isFetching}>
          <RefreshCw className={cn(list.isFetching && "animate-spin")} />
        </Button>
      </div>
      {list.isLoading && (
        <div className="flex items-center gap-2 py-4 text-muted-foreground">
          <Loader2 className="size-4 animate-spin" /> Asking {status.host}…
        </div>
      )}
      {list.error && <div className="text-destructive" data-testid="remote-error">{list.error instanceof Error ? list.error.message : String(list.error)}</div>}
      {list.isSuccess && projects.length === 0 && <div className="py-4 text-muted-foreground">No projects are open on {status.host}.</div>}
      {projects.length > 0 && (
        <ul className="max-h-72 divide-y overflow-y-auto rounded-md border" data-testid="remote-projects">
          {projects.map((p) => (
            <li key={p.id} className="flex items-center gap-2 px-2.5 py-2" data-testid="remote-project" data-remote-id={p.id}>
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-1.5">
                  <span className="truncate font-medium">{p.name}</span>
                  {p.primary && <span className="rounded border px-1 text-[9px] uppercase text-muted-foreground">server</span>}
                  {p.readOnly && <span className="rounded border px-1 text-[9px] uppercase text-muted-foreground">watch only</span>}
                </div>
                <div className="truncate font-mono text-[11px] text-muted-foreground" title={p.path}>{p.path}</div>
              </div>
              <Button
                size="sm"
                variant={p.attached ? "ghost" : "default"}
                disabled={busy !== null}
                onClick={() => void connect(p)}
                data-testid="remote-connect"
              >
                {busy === p.id ? <Loader2 className="animate-spin" /> : p.attached ? <Check /> : null}
                {p.attached ? "Open tab" : "Connect"}
              </Button>
            </li>
          ))}
        </ul>
      )}
      {error && <div className="text-destructive" data-testid="remote-attach-error">{error}</div>}
    </div>
  );
}
