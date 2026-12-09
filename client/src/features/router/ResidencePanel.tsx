// Where a card lives (ROUTER-CONFIG.md 4.13): host Docker or its VM. A move is planned first
// (the plan names every card it takes offline) and runs only when confirmed.
import { useState } from "react";
import { useMutation, useQuery } from "@tanstack/react-query";
import { Loader2, Play, Square } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Badge } from "@/components/ui/misc";
import { RouterApiError, routerApi } from "./routerApi";
import { placeLabel, type CardView, type Job, type MovePlan, type ResidenceAnswer, type ServerView, type VmPlan } from "./routerModel";
import { JobSteps } from "./widgets";

const errText = (e: unknown) => (e instanceof RouterApiError ? e.message : e instanceof Error ? e.message : String(e));

export type ResidenceAsk =
  | { kind: "move"; card: string; to: string }
  | { kind: "vm"; server: string; action: "start" | "stop" };

/** The card menu's entries: one per place the card is not in now. */
export function residenceTargets(card: CardView): string[] {
  const r = card.residence;
  if (!r || r.moving) return [];
  return r.options.filter((o) => o !== r.observed);
}

/** One line under a card: where it lives, and what the setting says when they differ. */
export function ResidenceLine({ card }: { card: CardView }) {
  const r = card.residence;
  if (!r) return null;
  return (
    <span className="text-[11px] text-muted-foreground" data-testid="card-residence">
      runs in {placeLabel(r.observed)}
      {r.moving ? " · moving…" : r.desired && r.desired !== r.observed ? ` · set to ${placeLabel(r.desired)}` : ""}
    </span>
  );
}

/** The VMs a server hosts: status, the cards in each, start and stop. */
export function VmBar({ server, all, busy, onAsk }: { server: ServerView; all: ServerView[]; busy: boolean; onAsk: (a: ResidenceAsk) => void }) {
  const vms = all.filter((s) => s.vm && s.vm.host === server.id);
  if (!vms.length) return null;
  return (
    <div className="space-y-1.5" data-testid="vm-bar">
      {vms.map((s) => {
        const vm = s.vm!;
        return (
          <div key={s.id} className="flex flex-wrap items-center gap-2 rounded-md border bg-background/40 px-3 py-2 text-xs" data-vm={s.id}>
            <span className="font-medium">VM {s.title || s.id}</span>
            <span className="text-muted-foreground">#{vm.id}</span>
            <Badge variant={vm.status === "running" ? "success" : vm.status === "stopped" ? "secondary" : "warning"}>{vm.status}</Badge>
            <span className="text-muted-foreground">{vm.cards.length ? `cards ${vm.cards.join(", ")}` : "no cards"}</span>
            <span className="text-muted-foreground" title={vm.lifecycle === "auto" ? `Started when a card that lives in it needs it; stopped ${vm.stopAfterSeconds} s after the last card leaves it. Never stopped because engines are idle.` : "Started and stopped only when you ask."}>· {vm.lifecycle}</span>
            {vm.stopsAt && <span className="text-warning">· stops {new Date(vm.stopsAt).toLocaleTimeString()}</span>}
            {vm.error && <span className="truncate text-destructive" title={vm.error}>· {vm.error}</span>}
            <span className="ml-auto flex gap-1">
              {vm.status !== "running" && <Button size="sm" variant="outline" disabled={busy} onClick={() => onAsk({ kind: "vm", server: s.id, action: "start" })}><Play /> Start</Button>}
              {vm.status !== "stopped" && <Button size="sm" variant="outline" disabled={busy} onClick={() => onAsk({ kind: "vm", server: s.id, action: "stop" })}><Square /> Stop</Button>}
            </span>
          </div>
        );
      })}
    </div>
  );
}

/** Plan, then confirm, then follow the job. */
export function ResidenceDialog({ ask, onClose }: { ask: ResidenceAsk; onClose: () => void }) {
  const run = (confirm: boolean): Promise<ResidenceAnswer<MovePlan | VmPlan>> =>
    ask.kind === "move" ? routerApi.cardResidence(ask.card, ask.to, confirm, "from the admin page") : routerApi.vmAction(ask.server, ask.action, confirm);
  const plan = useQuery({ queryKey: ["router-residence-plan", ask], queryFn: () => run(false), retry: false, gcTime: 0 });
  const [job, setJob] = useState<Job | null>(null);
  const [done, setDone] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const go = useMutation({
    mutationFn: () => run(true),
    onSuccess: (r) => { if (r.job) setJob(r.job); else setDone(true); },
    onError: (e) => setError(errText(e)),
  });
  const live = useQuery({
    queryKey: ["router-job", job?.id],
    queryFn: () => routerApi.job(job!.id),
    enabled: !!job,
    refetchInterval: (q) => (q.state.data && q.state.data.state !== "running" && q.state.data.state !== "queued" ? false : 2000),
  });
  const shown = live.data ?? job;
  const p = plan.data?.plan;
  const title = ask.kind === "move" ? `Move card ${ask.card} to ${placeLabel(ask.to)}` : `${ask.action === "start" ? "Start" : "Stop"} VM ${ask.server}`;
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="max-h-[88vh] max-w-2xl overflow-y-auto" data-testid="residence-dialog">
        <DialogTitle>{title}</DialogTitle>
        <DialogDescription>Nothing changes until you confirm. Every card listed goes offline while this runs.</DialogDescription>
        {plan.isLoading && <div className="flex items-center gap-2 text-xs text-muted-foreground"><Loader2 className="size-3.5 animate-spin" /> Asking the host…</div>}
        {plan.isError && <div className="text-xs text-destructive" role="alert">{errText(plan.error)}</div>}
        {shown ? <JobSteps job={shown} /> : p && (
          <div className="space-y-2 text-xs" data-testid="residence-plan">
            <p>{p.summary}</p>
            {p.already ? <p className="text-muted-foreground">Nothing to do.</p> : (
              <ul className="list-disc space-y-1 pl-5 text-muted-foreground">
                {"restartsVm" in p && p.restartsVm && <li>VM #{p.vmId} restarts: every card in it goes down with it.</li>}
                {p.affected.length > 0 && <li>Offline during this: <span className="font-mono text-foreground">{p.affected.join(", ")}</span></li>}
                {p.interrupts.length > 0
                  ? <li className="text-warning">Serving now and interrupted: <span className="font-mono">{p.interrupts.join(", ")}</span></li>
                  : <li>No card that is serving now is interrupted.</li>}
                {"stopsVmAfter" in p && p.stopsVmAfter && <li>No card lives in the VM afterwards: lifecycle auto stops it.</li>}
              </ul>
            )}
          </div>
        )}
        {done && <div className="text-xs text-muted-foreground">Done.</div>}
        {error && <div className="text-xs text-destructive" role="alert">{error}</div>}
        <div className="flex justify-end gap-2 pt-2">
          <Button size="sm" variant="ghost" onClick={onClose}>{shown || done ? "Close" : "Cancel"}</Button>
          {!shown && !done && (
            <Button size="sm" variant={p && p.interrupts.length ? "destructive" : "default"} disabled={!p || p.already || go.isPending} onClick={() => { setError(null); go.mutate(); }} data-testid="residence-run">
              {go.isPending && <Loader2 className="animate-spin" />} {ask.kind === "move" ? "Move card" : ask.action === "start" ? "Start VM" : "Stop VM"}
            </Button>
          )}
        </div>
      </DialogContent>
    </Dialog>
  );
}
