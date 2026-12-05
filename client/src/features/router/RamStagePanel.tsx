// Keep-in-RAM staging (0.16.81): a server's RAM stage area on the Inference page. What sits in
// the tmpfs (size, model, state, checked, last used), the area's use against its cap and the RAM
// left over the floor, and an evict button for copies no running engine needs.
import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { HardDrive, Loader2, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ConfirmDialog } from "@/components/ui/dialog";
import { Badge } from "@/components/ui/misc";
import { cn } from "@/lib/utils";
import { RouterApiError, routerApi } from "./routerApi";
import { agoMs, canEvict, copyRate, fmtGB, stageUsage, stateLabel, type StagedFile } from "./stageModel";

export function RamStagePanel({ server, busy }: { server: string; busy: boolean }) {
  const qc = useQueryClient();
  const q = useQuery({ queryKey: ["router-stage"], queryFn: routerApi.stage, refetchInterval: busy ? 5000 : 30000, retry: false });
  const [evict, setEvict] = useState<StagedFile | null>(null);
  const [msg, setMsg] = useState<string | null>(null);
  const mut = useMutation({
    mutationFn: (path: string) => routerApi.stageEvict(path),
    onSuccess: (r) => { setMsg(r.message); void qc.invalidateQueries({ queryKey: ["router-stage"] }); },
    onError: (e) => setMsg(e instanceof RouterApiError ? e.message : String(e)),
  });
  const v = q.data?.servers.find((s) => s.server === server);
  if (!v || !v.configured) return null;
  const u = stageUsage(v);
  return (
    <div className="rounded-md border" data-testid="ram-stage" data-server={server}>
      <div className="flex flex-wrap items-center gap-2 border-b px-3 py-2 text-xs">
        <HardDrive className="size-3.5 text-muted-foreground" />
        <span className="font-medium">Kept in RAM</span>
        <span className="font-mono text-muted-foreground">{v.area?.path}</span>
        {v.mounted ? (
          <span className="text-muted-foreground" data-testid="ram-stage-usage">
            {fmtGB(u.used)} of {v.area?.size_gib} GiB ({u.pct}%)
          </span>
        ) : (
          <Badge variant="secondary">not mounted (the next start mounts it)</Badge>
        )}
        {u.ramOver != null && (
          <span className={cn("ml-auto", u.underFloor ? "text-destructive" : "text-muted-foreground")}>
            RAM available {fmtGB(v.memAvailable)} · floor {v.area?.min_free_gib} GiB
          </span>
        )}
      </div>
      {v.mounted && (
        <div className="h-1 bg-muted" aria-hidden>
          <div className={cn("h-1", u.pct > 95 ? "bg-destructive" : "bg-primary")} style={{ width: `${u.pct}%` }} />
        </div>
      )}
      {v.error && <div className="px-3 py-2 text-xs text-destructive" role="alert">{v.error}</div>}
      {q.isError && <div className="px-3 py-2 text-xs text-destructive" role="alert">{String(q.error)}</div>}
      <div className="divide-y">
        {(v.files ?? []).map((f) => (
          <div key={f.path} className="flex flex-wrap items-center gap-x-3 gap-y-0.5 px-3 py-1.5 text-xs" data-testid="ram-stage-file" data-state={f.state}>
            <span className="min-w-0 flex-1 truncate font-mono" title={`${f.path}\nfrom ${f.source}${f.sha256 ? `\nsha256 ${f.sha256}` : ""}`}>{f.name}</span>
            <span className="text-muted-foreground">{f.model}</span>
            <span className="tabular-nums">{fmtGB(f.bytes ?? f.sourceBytes)}</span>
            <span className={cn(f.state === "on-disk" ? "text-destructive" : f.state === "in-ram" ? "text-success" : "text-muted-foreground")}>{stateLabel(f)}</span>
            {f.inUse ? <Badge variant="default">in use</Badge> : <span className="text-muted-foreground">used {agoMs(f.lastUsed)}</span>}
            {copyRate(f) && <span className="text-muted-foreground">copied at {copyRate(f)}</span>}
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label={`Evict ${f.name}`}
              title={f.inUse ? "A running engine reads it" : "Evict (the next start copies it again)"}
              disabled={!canEvict(f) || mut.isPending || busy}
              onClick={() => setEvict(f)}
            >
              {mut.isPending && mut.variables === f.path ? <Loader2 className="animate-spin" /> : <Trash2 />}
            </Button>
          </div>
        ))}
        {(v.other ?? []).map((o) => (
          <div key={o.path} className="flex items-center gap-3 px-3 py-1.5 text-xs text-muted-foreground" data-testid="ram-stage-other">
            <span className="min-w-0 flex-1 truncate font-mono">{o.path}{o.target ? ` → ${o.target}` : ""}</span>
            <span>{o.kind === "l" ? "link" : fmtGB(o.bytes)}</span>
            <Badge variant="outline">not managed</Badge>
          </div>
        ))}
      </div>
      {msg && <div className="border-t px-3 py-1.5 text-xs text-muted-foreground">{msg}</div>}
      <ConfirmDialog
        open={!!evict}
        title={`Evict ${evict?.name ?? ""} from RAM?`}
        body={`It frees ${fmtGB(evict?.bytes)}. The next start of ${evict?.model ?? "its model"} copies it again from ${evict?.source ?? "disk"}, which takes minutes.`}
        confirm="Evict"
        destructive
        onCancel={() => setEvict(null)}
        onConfirm={() => { if (evict) mut.mutate(evict.path); setEvict(null); }}
      />
    </div>
  );
}
