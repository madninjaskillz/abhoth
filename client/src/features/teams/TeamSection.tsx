// The mode picker's Team section (docs/design/TEAMS.md): which team this project's Team mode runs
// on, "Edit team…" and "New team" (from a template or a copy of one of the user's teams).
import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Loader2, Pencil, Plus } from "lucide-react";
import { teamsApi } from "@/lib/api";
import { cn } from "@/lib/utils";
import { currentTeamId, newTeamName, newTeamSources, teamChoices } from "./teamsModel";

const field = "h-7 min-w-0 flex-1 rounded-md border bg-background px-1.5 text-xs outline-none focus:border-primary disabled:opacity-60";
const errText = (e: unknown) => (e as { data?: { message?: string } }).data?.message ?? (e instanceof Error ? e.message : String(e));

export function TeamSection({ pid, onEdit, inTeamMode }: { pid: string; onEdit: (teamId: string) => void; inTeamMode: boolean }) {
  const qc = useQueryClient();
  const doc = useQuery({ queryKey: ["teams"], queryFn: teamsApi.list, staleTime: 15000, retry: false });
  const project = useQuery({ queryKey: ["project-team", pid], queryFn: () => teamsApi.project(pid), staleTime: 15000, retry: false });
  const [making, setMaking] = useState(false);
  const [source, setSource] = useState<string>("builtin:starter");
  const [name, setName] = useState("");
  const [error, setError] = useState<string | null>(null);
  const current = currentTeamId(project.data, doc.data);
  const refresh = () => Promise.all([qc.invalidateQueries({ queryKey: ["teams"] }), qc.invalidateQueries({ queryKey: ["project-team", pid] })]);
  const choose = useMutation({
    mutationFn: (id: string) => teamsApi.choose(pid, id),
    onSuccess: async (r) => {
      setError(r.ok ? null : r.message ?? "Not changed.");
      await refresh();
    },
    onError: (e) => setError(errText(e)),
  });
  const create = useMutation({
    mutationFn: () => teamsApi.create(name.trim() || newTeamName(doc.data, source), source),
    onSuccess: async (r) => {
      setMaking(false);
      setName("");
      await teamsApi.choose(pid, r.team.id).catch(() => undefined);
      await refresh();
      onEdit(r.team.id);
    },
    onError: (e) => setError(errText(e)),
  });
  if (doc.isError) return <div className="px-2 py-1 text-[11px] text-muted-foreground" data-testid="mode-team-error">Teams: {errText(doc.error)}</div>;
  const choices = teamChoices(doc.data);
  return (
    <div className="mt-1 space-y-1 border-t px-2 pb-1 pt-1.5" data-testid="mode-team">
      <div className="text-[11px] text-muted-foreground">
        Team{inTeamMode ? "" : " (used when the mode is team)"}
      </div>
      <div className="flex items-center gap-1">
        <select
          className={field}
          value={current}
          disabled={!doc.data || choose.isPending}
          onChange={(e) => choose.mutate(e.target.value)}
          aria-label="Team"
          data-testid="mode-team-select"
        >
          {choices.map((c) => (
            <option key={c.id} value={c.id}>
              {c.label}
            </option>
          ))}
        </select>
        {choose.isPending && <Loader2 className="size-3.5 animate-spin" />}
      </div>
      <div className="flex gap-1">
        <button
          type="button"
          className="flex items-center gap-1 rounded px-1.5 py-1 text-foreground hover:bg-accent"
          onClick={() => onEdit(current)}
          data-testid="mode-team-edit"
        >
          <Pencil className="size-3" /> Edit team…
        </button>
        <button
          type="button"
          className={cn("flex items-center gap-1 rounded px-1.5 py-1 text-foreground hover:bg-accent", making && "bg-accent")}
          onClick={() => setMaking((m) => !m)}
          data-testid="mode-team-new"
        >
          <Plus className="size-3" /> New team
        </button>
      </div>
      {making && (
        <div className="space-y-1 rounded-md border p-1.5" data-testid="mode-team-new-form">
          <select className={cn(field, "w-full")} value={source} onChange={(e) => setSource(e.target.value)} aria-label="Start from" data-testid="mode-team-source">
            {newTeamSources(doc.data).map((c) => (
              <option key={c.id} value={c.id}>
                {c.label}
              </option>
            ))}
          </select>
          <div className="flex gap-1">
            <input
              className={field}
              placeholder={newTeamName(doc.data, source)}
              value={name}
              onChange={(e) => setName(e.target.value)}
              aria-label="Team name"
              data-testid="mode-team-new-name"
            />
            <button
              type="button"
              className="rounded bg-primary px-2 text-primary-foreground disabled:opacity-50"
              disabled={create.isPending}
              onClick={() => create.mutate()}
              data-testid="mode-team-create"
            >
              Create
            </button>
          </div>
        </div>
      )}
      {error && <div className="text-destructive" data-testid="mode-team-message">{error}</div>}
    </div>
  );
}
