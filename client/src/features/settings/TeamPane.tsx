import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ExternalLink, Plus, Users } from "lucide-react";
import { api, teamApi } from "@/lib/api";
import { Button } from "@/components/ui/button";
import { ConfirmDialog } from "@/components/ui/dialog";
import { cn } from "@/lib/utils";
import {
  EFFORTS, aliasLine, badgeText, bodyOf, emptyForm, formOf, modelText, nameError, removeLabel, routerAdminLink, toggle,
  type AliasLine, type TeamAgentDoc, type TeamDoc, type TeamForm,
} from "./teamModel";

const field = "h-8 w-full rounded-md border bg-background px-2 text-sm outline-none focus:border-primary disabled:opacity-60";
const area = "w-full rounded-md border bg-background p-2 font-mono text-xs outline-none focus:border-primary";
const label = "text-xs font-medium text-muted-foreground";
const errText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** Settings › Team: the agents the Lead hands work to when the agent mode is Team. */
export function TeamPane() {
  const q = useQuery({ queryKey: ["admin-team"], queryFn: teamApi.get });
  // the router admin (Parts menu's Sothoth entry), where the aliases are edited
  const parts = useQuery({ queryKey: ["parts-launcher"], queryFn: api.partsLauncher, staleTime: 15000, retry: false });
  const adminUrl = parts.data?.parts.find((p) => p.id === "sothoth")?.url ?? null;
  // null: the list; "": a new agent; a name: that member.
  const [open, setOpen] = useState<string | null>(null);
  if (q.isError) return <div className="p-4 text-xs text-destructive" data-testid="team-error">{errText(q.error)}</div>;
  if (!q.data) return <div className="p-4 text-sm text-muted-foreground">Loading…</div>;
  const doc = q.data;
  const member = open ? doc.agents.find((a) => a.name === open) : undefined;
  if (open !== null && (open === "" || member))
    return <Editor key={open} doc={doc} agent={member} onClose={() => setOpen(null)} />;
  return (
    <div className="space-y-4 px-4 py-3" data-testid="team">
      <div className="flex flex-wrap items-start gap-2">
        <div className="min-w-0 flex-1">
          <h3 className="flex items-center gap-1.5 text-sm font-semibold">
            <Users className="size-4 text-muted-foreground" /> Team
          </h3>
          <p className="text-xs text-muted-foreground" data-testid="team-mode">
            Used when the agent mode is Team. The agent mode now: <span className="font-mono text-foreground">{doc.mode || "default"}</span>.
            {!doc.teamMode && " It isn't Team, so these agents aren't used until you pick Team in the chat footer."}
          </p>
        </div>
        <Button size="sm" variant="outline" onClick={() => setOpen("")} data-testid="team-new">
          <Plus /> New agent
        </Button>
      </div>
      {doc.agents.length === 0 ? (
        <div className="rounded-md border border-dashed p-3 text-xs text-muted-foreground">No agents yet.</div>
      ) : (
        <ul className="divide-y rounded-md border" data-testid="team-list">
          {doc.agents.map((a) => (
            <li key={a.name}>
              <button className="w-full px-3 py-2 text-left hover:bg-muted/50" onClick={() => setOpen(a.name)} data-testid="team-member" data-name={a.name}>
                <div className="flex items-center gap-2 text-sm font-medium">
                  <span className="font-mono">{a.name}</span>
                  <Badge source={a.source} />
                </div>
                {a.description && <div className="text-xs text-muted-foreground">{a.description}</div>}
                <div className="text-xs text-muted-foreground">
                  Model: <span className="font-mono text-foreground">{modelText(a)}</span>
                  {a.watches.length > 0 && (
                    <>
                      {" · watches "}
                      <span className="font-mono">{a.watches.join(", ")}</span>
                    </>
                  )}
                </div>
              </button>
              <AliasRow line={aliasLine(doc.aliases, a.model, a.name === "lead")} adminUrl={adminUrl} />
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

/** `lead → claude-opus (from layout daily)`, with a link to the router admin's editor for it. */
function AliasRow({ line, adminUrl }: { line: AliasLine | null; adminUrl: string | null }) {
  if (!line) return null;
  const href = routerAdminLink(adminUrl, line.hash);
  return (
    <div className="flex flex-wrap items-center gap-2 px-3 pb-2 text-xs text-muted-foreground" data-testid="team-alias" data-alias={line.alias}>
      <span className="font-mono">{line.text}</span>
      {href && (
        <a className="inline-flex items-center gap-1 text-primary hover:underline" href={href} target="_blank" rel="noreferrer" data-testid="team-alias-edit">
          Change in the router <ExternalLink className="size-3" />
        </a>
      )}
    </div>
  );
}

function Badge({ source }: { source: TeamAgentDoc["source"] }) {
  return (
    <span
      className={cn(
        "rounded border px-1 text-[10px] font-normal uppercase tracking-wide",
        source === "starter" ? "text-muted-foreground" : "border-primary/50 text-primary",
      )}
      data-testid="team-badge"
    >
      {badgeText(source)}
    </span>
  );
}

function Editor({ doc, agent, onClose }: { doc: TeamDoc; agent?: TeamAgentDoc; onClose: () => void }) {
  const qc = useQueryClient();
  const isNew = !agent;
  const [f, setF] = useState<TeamForm>(() => (agent ? formOf(agent) : emptyForm()));
  const [error, setError] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);
  const set = (p: Partial<TeamForm>) => setF((x) => ({ ...x, ...p }));
  const reload = () => qc.invalidateQueries({ queryKey: ["admin-team"] });
  const save = useMutation({
    mutationFn: async () => {
      const r = await teamApi.put(f.name.trim(), bodyOf(f));
      if (!r.ok) throw new Error(r.error ?? "Refused.");
    },
    onSuccess: async () => {
      setError(null);
      await reload();
      onClose();
    },
    onError: (e) => setError(errText(e)),
  });
  const remove = useMutation({
    mutationFn: () => teamApi.remove(agent!.name),
    onSuccess: async () => {
      setError(null);
      setConfirming(false);
      await reload();
      onClose();
    },
    onError: (e) => {
      setConfirming(false);
      setError(errText(e));
    },
  });
  const nameProblem = isNew ? nameError(f.name.trim(), doc.agents.map((a) => a.name)) : null;
  const removeText = agent ? removeLabel(agent.source) : null;
  const busy = save.isPending || remove.isPending;
  return (
    <div className="space-y-3 px-4 py-3" data-testid="team-editor">
      <div className="flex items-center gap-2">
        <Button size="sm" variant="ghost" onClick={onClose} data-testid="team-back">
          ← Team
        </Button>
        <h3 className="flex items-center gap-2 text-sm font-semibold">
          {isNew ? "New agent" : <span className="font-mono">{agent.name}</span>}
          {agent && <Badge source={agent.source} />}
        </h3>
      </div>
      {agent?.path && <div className="font-mono text-[11px] text-muted-foreground">{agent.path}</div>}
      {isNew && (
        <label className="block space-y-1">
          <span className={label}>Name</span>
          <input className={cn(field, "font-mono")} value={f.name} onChange={(e) => set({ name: e.target.value })} placeholder="art-lead" data-testid="team-name" />
          {f.name && nameProblem && <span className="text-xs text-destructive">{nameProblem}</span>}
        </label>
      )}
      <label className="block space-y-1">
        <span className={label}>Description</span>
        <input className={field} value={f.description} onChange={(e) => set({ description: e.target.value })} placeholder="What it does, in one line" data-testid="team-description" />
      </label>
      <div className="flex flex-wrap gap-3">
        <label className="block min-w-48 flex-1 space-y-1">
          <span className={label}>Model</span>
          <input className={cn(field, "font-mono")} value={f.model} onChange={(e) => set({ model: e.target.value })} placeholder="lead, big, fast, image, music or a model name" data-testid="team-model" />
          <span className="block text-[11px] text-muted-foreground">Empty: the Lead's model.</span>
        </label>
        <label className="block space-y-1">
          <span className={label}>Effort</span>
          <select className="h-8 rounded-md border bg-background px-1.5 text-sm" value={f.effort} onChange={(e) => set({ effort: e.target.value })} data-testid="team-effort">
            {EFFORTS.map((x) => (
              <option key={x} value={x}>
                {x || "default"}
              </option>
            ))}
          </select>
        </label>
      </div>
      <fieldset className="space-y-1">
        <legend className={label}>Watches</legend>
        <div className="flex flex-wrap gap-x-3 gap-y-1" data-testid="team-watches">
          {doc.kinds.map((k) => (
            <label key={k} className="inline-flex items-center gap-1 text-xs">
              <input type="checkbox" checked={f.watches.includes(k)} onChange={(e) => set({ watches: toggle(f.watches, k, e.target.checked, doc.kinds) })} /> {k}
            </label>
          ))}
        </div>
      </fieldset>
      <fieldset className="space-y-1">
        <legend className={label}>Tools</legend>
        <label className="inline-flex items-center gap-1 text-xs">
          <input type="checkbox" checked={f.allTools} onChange={(e) => set({ allTools: e.target.checked })} data-testid="team-all-tools" /> All tools
        </label>
        {!f.allTools && (
          <div className="grid max-h-48 grid-cols-2 gap-x-3 gap-y-0.5 overflow-y-auto rounded-md border p-2 sm:grid-cols-3" data-testid="team-tools">
            {doc.tools.map((t) => (
              <label key={t} className="inline-flex min-w-0 items-center gap-1 font-mono text-xs">
                <input type="checkbox" checked={f.tools.includes(t)} onChange={(e) => set({ tools: toggle(f.tools, t, e.target.checked, doc.tools) })} />
                <span className="truncate">{t}</span>
              </label>
            ))}
          </div>
        )}
      </fieldset>
      <label className="block space-y-1">
        <span className={label}>Prompt</span>
        <textarea className={cn(area, "h-64")} value={f.prompt} onChange={(e) => set({ prompt: e.target.value })} data-testid="team-prompt" />
        <span className="block text-[11px] text-muted-foreground">
          Markdown. <span className="font-mono">{"{{TASK}}"}</span>, <span className="font-mono">{"{{CWD}}"}</span> and <span className="font-mono">{"{{PLATFORM}}"}</span> are filled in.
        </span>
      </label>
      {error && <div className="text-xs text-destructive" data-testid="team-editor-error">{error}</div>}
      <div className="flex flex-wrap items-center gap-2">
        <Button size="sm" disabled={busy || !!nameProblem} onClick={() => save.mutate()} data-testid="team-save">
          Save
        </Button>
        <Button size="sm" variant="ghost" onClick={onClose}>
          Cancel
        </Button>
        {removeText && (
          <Button size="sm" variant="outline" className="ml-auto" disabled={busy} onClick={() => setConfirming(true)} data-testid="team-remove">
            {removeText}
          </Button>
        )}
      </div>
      {agent && removeText && (
        <ConfirmDialog
          open={confirming}
          title={agent.source === "custom" ? `Delete ${agent.name}?` : `Reset ${agent.name} to built-in?`}
          body={agent.source === "custom" ? "This agent is removed from the team." : "Your changes to this agent are dropped and it goes back to its built-in definition."}
          confirm={removeText}
          destructive={agent.source === "custom"}
          onConfirm={() => remove.mutate()}
          onCancel={() => setConfirming(false)}
        />
      )}
    </div>
  );
}
