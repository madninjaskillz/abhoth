// The team editor (docs/design/TEAMS.md): a dialog with the member list on the left and the open
// member on the right (name, description, model, effort, watched kinds, tools, prompt), the lead
// selector, and save / rename / copy / delete. Its state changes are teamsModel's reducer.
import { useMemo, useReducer, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ArrowDown, ArrowUp, Copy, Crown, Loader2, Plus, Trash2 } from "lucide-react";
import { teamsApi } from "@/lib/api";
import { Button } from "@/components/ui/button";
import { ConfirmDialog, Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { cn } from "@/lib/utils";
import { useRouterModels } from "@/features/chat/useRouterModels";
import {
  DEFAULT_KINDS, EFFORTS, bodyOf, editorReducer, hasErrors, leadMember, leadModelText, modelOptions, newTeamName, problems, startEditing, toggle,
  type Team, type TeamsDoc,
} from "./teamsModel";

const field = "h-8 w-full rounded-md border bg-background px-2 text-sm outline-none focus:border-primary disabled:opacity-60";
const label = "text-xs font-medium text-muted-foreground";
const errText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** Opens `teamId` (one of the user's teams, or a read-only template) for project `pid`'s models. */
export function TeamEditor({ pid, teamId, onClose, onOpenTeam }: { pid: string; teamId: string; onClose: () => void; onOpenTeam: (id: string) => void }) {
  const doc = useQuery({ queryKey: ["teams"], queryFn: teamsApi.list });
  const team = useQuery({ queryKey: ["team", teamId], queryFn: () => teamsApi.get(teamId), staleTime: 0 });
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="flex h-[min(46rem,calc(100vh-2rem))] max-w-5xl flex-col" data-testid="team-editor">
        {team.isError ? (
          <div className="text-sm text-destructive">{errText(team.error)}</div>
        ) : !team.data || !doc.data ? (
          <Loader2 className="m-4 size-4 animate-spin" />
        ) : (
          <Editor key={`${team.data.id}:${team.data.updated}`} pid={pid} initial={team.data} doc={doc.data} onClose={onClose} onOpenTeam={onOpenTeam} />
        )}
      </DialogContent>
    </Dialog>
  );
}

function Editor({ pid, initial, doc, onClose, onOpenTeam }: { pid: string; initial: Team; doc: TeamsDoc; onClose: () => void; onOpenTeam: (id: string) => void }) {
  const qc = useQueryClient();
  const [s, dispatch] = useReducer(editorReducer, initial, startEditing);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);
  const routerModels = useRouterModels(pid, true);
  const models = useMemo(() => (routerModels.data ? routerModels.data.models.map((m) => m.id) : null), [routerModels.data]);
  const t = s.team;
  const readOnly = t.builtin;
  const found = problems(t, models);
  const lead = leadMember(t);
  const m = s.open !== null ? t.members[s.open] : undefined;
  const kinds = doc.kinds?.length ? doc.kinds : DEFAULT_KINDS;
  const refresh = () => Promise.all([qc.invalidateQueries({ queryKey: ["teams"] }), qc.invalidateQueries({ queryKey: ["project-team", pid] })]);

  const save = useMutation({
    mutationFn: () => teamsApi.save(bodyOf(t)),
    onSuccess: async (r) => {
      setError(null);
      setNotice(r.sessions ? `Saved. ${r.sessions === 1 ? "A session uses" : `${r.sessions} sessions use`} it: the change applies from the next prompt.` : "Saved.");
      dispatch({ type: "saved", team: r.team });
      qc.setQueryData(["team", r.team.id], r.team);
      await refresh();
    },
    onError: (e) => setError(errText(e)),
  });
  const copy = useMutation({
    mutationFn: () => teamsApi.create(newTeamName(doc, t.id), t.id),
    onSuccess: async (r) => {
      await refresh();
      onOpenTeam(r.team.id);
    },
    onError: (e) => setError(errText(e)),
  });
  const remove = useMutation({
    mutationFn: () => teamsApi.remove(t.id),
    onSuccess: async () => {
      await refresh();
      onClose();
    },
    onError: (e) => setError(errText(e)),
  });
  const close = () => {
    if (s.dirty && !window.confirm("Leave without saving your changes?")) return;
    onClose();
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-3">
      <div className="flex flex-wrap items-center gap-2 pr-6">
        <DialogTitle className="sr-only">Team {t.name}</DialogTitle>
        <input
          className={cn(field, "max-w-xs text-base font-semibold")}
          value={t.name}
          disabled={readOnly}
          onChange={(e) => dispatch({ type: "rename", name: e.target.value })}
          aria-label="Team name"
          data-testid="team-name"
        />
        {readOnly && <span className="rounded border px-1 text-[10px] uppercase text-muted-foreground">built-in template · read-only</span>}
        <label className="ml-auto flex items-center gap-1.5 text-xs">
          <Crown className="size-3.5 text-primary" />
          Lead
          <select
            className={cn(field, "h-7 w-40")}
            value={lead?.name ?? ""}
            disabled={readOnly}
            onChange={(e) => dispatch({ type: "setLead", name: e.target.value })}
            data-testid="team-lead"
          >
            {!lead && <option value="">(choose the lead)</option>}
            {t.members.map((x) => (
              <option key={x.name} value={x.name}>
                {x.name}
              </option>
            ))}
          </select>
        </label>
      </div>
      <DialogDescription className="text-xs">
        The lead plans and hands work to the other members; its model is the team's lead model ({leadModelText(t)}). big, fast, image and music follow the
        active GPU layout. Owned by {t.owner ?? (readOnly ? "everyone (template)" : "you")}.
      </DialogDescription>

      <div className="grid min-h-0 flex-1 grid-cols-[14rem_minmax(0,1fr)] gap-3">
        <div className="flex min-h-0 flex-col gap-1">
          <ul className="min-h-0 flex-1 overflow-y-auto rounded-md border" data-testid="team-members">
            {t.members.map((x, i) => (
              <li key={i}>
                <button
                  className={cn("flex w-full items-center gap-1.5 px-2 py-1.5 text-left text-sm hover:bg-muted/50", s.open === i && "bg-accent")}
                  onClick={() => dispatch({ type: "open", index: i })}
                  data-testid="team-member"
                  data-name={x.name}
                >
                  {x.name === lead?.name && <Crown className="size-3 shrink-0 text-primary" aria-label="lead" />}
                  <span className="truncate font-mono text-xs">{x.name || "(no name)"}</span>
                  <span className="ml-auto truncate text-[10px] text-muted-foreground">{x.model || "lead's"}</span>
                  {found.some((p) => p.member === x.name && p.level === "error") && <span className="size-1.5 shrink-0 rounded-full bg-destructive" />}
                  {found.some((p) => p.member === x.name && p.level === "warning") && <span className="size-1.5 shrink-0 rounded-full bg-warning" />}
                </button>
              </li>
            ))}
          </ul>
          {!readOnly && (
            <div className="flex flex-wrap gap-1">
              <Button size="sm" variant="outline" onClick={() => dispatch({ type: "add" })} data-testid="team-add-member">
                <Plus /> Add
              </Button>
              {s.open !== null && (
                <>
                  <Button size="sm" variant="ghost" title="Duplicate" onClick={() => dispatch({ type: "duplicate", index: s.open! })} data-testid="team-duplicate-member">
                    <Copy />
                  </Button>
                  <Button size="sm" variant="ghost" title="Move up" onClick={() => dispatch({ type: "move", index: s.open!, by: -1 })} data-testid="team-move-up">
                    <ArrowUp />
                  </Button>
                  <Button size="sm" variant="ghost" title="Move down" onClick={() => dispatch({ type: "move", index: s.open!, by: 1 })} data-testid="team-move-down">
                    <ArrowDown />
                  </Button>
                  <Button size="sm" variant="ghost" title="Remove" onClick={() => dispatch({ type: "remove", index: s.open! })} data-testid="team-remove-member">
                    <Trash2 />
                  </Button>
                </>
              )}
            </div>
          )}
        </div>

        <div className="min-h-0 overflow-y-auto pr-1">
          {!m ? (
            <div className="p-4 text-sm text-muted-foreground">Choose a member, or add one.</div>
          ) : (
            <MemberForm
              key={s.open}
              index={s.open!}
              member={m}
              isLead={m.name === lead?.name}
              readOnly={readOnly}
              kinds={kinds}
              models={models ?? []}
              aliases={doc.aliases}
              dispatch={dispatch}
            />
          )}
        </div>
      </div>

      {found.length > 0 && (
        <ul className="max-h-24 space-y-0.5 overflow-y-auto text-xs" data-testid="team-problems">
          {found.map((p, i) => (
            <li key={i} className={p.level === "error" ? "text-destructive" : "text-warning"} data-level={p.level}>
              {p.level === "error" ? "✕" : "!"} {p.text}
            </li>
          ))}
        </ul>
      )}
      {error && <div className="text-xs text-destructive" data-testid="team-error">{error}</div>}
      {notice && !s.dirty && <div className="text-xs text-success" data-testid="team-notice">{notice}</div>}

      <div className="flex flex-wrap items-center gap-2">
        {!readOnly && (
          <Button size="sm" variant="ghost" className="text-destructive" onClick={() => setDeleting(true)} data-testid="team-delete">
            <Trash2 /> Delete team
          </Button>
        )}
        <Button size="sm" variant="outline" onClick={() => copy.mutate()} disabled={copy.isPending} data-testid="team-copy">
          <Copy /> {readOnly ? "Copy to edit" : "Copy"}
        </Button>
        <span className="flex-1" />
        <Button size="sm" variant="ghost" onClick={close}>
          Close
        </Button>
        {!readOnly && (
          <Button size="sm" onClick={() => save.mutate()} disabled={!s.dirty || hasErrors(found) || save.isPending} data-testid="team-save">
            {save.isPending && <Loader2 className="animate-spin" />} Save
          </Button>
        )}
      </div>
      <ConfirmDialog
        open={deleting}
        title={`Delete ${t.name}?`}
        body="The team goes for good. Projects using it go back to the starter team."
        confirm="Delete"
        destructive
        onConfirm={() => {
          setDeleting(false);
          remove.mutate();
        }}
        onCancel={() => setDeleting(false)}
      />
    </div>
  );
}

function MemberForm({
  index, member: m, isLead, readOnly, kinds, models, aliases, dispatch,
}: {
  index: number;
  member: Team["members"][number];
  isLead: boolean;
  readOnly: boolean;
  kinds: string[];
  models: string[];
  aliases: TeamsDoc["aliases"];
  dispatch: (a: Parameters<typeof editorReducer>[1]) => void;
}) {
  const set = (patch: Partial<Team["members"][number]>) => dispatch({ type: "set", index, patch });
  const options = modelOptions(m.model, models, aliases, isLead);
  return (
    <div className="space-y-2" data-testid="team-member-form" data-name={m.name}>
      <div className="grid grid-cols-2 gap-2">
        <label className="space-y-0.5">
          <span className={label}>Name</span>
          <input className={cn(field, "font-mono")} value={m.name} disabled={readOnly} onChange={(e) => set({ name: e.target.value.toLowerCase() })} data-testid="member-name" />
        </label>
        <label className="space-y-0.5">
          <span className={label}>{isLead ? "Model (the team's lead model)" : "Model"}</span>
          <select className={field} value={m.model} disabled={readOnly} onChange={(e) => set({ model: e.target.value })} data-testid="member-model">
            {options.map((o) => (
              <option key={o.value} value={o.value}>
                {o.label}
              </option>
            ))}
          </select>
        </label>
      </div>
      <label className="block space-y-0.5">
        <span className={label}>Description {isLead ? "(optional for the lead)" : "(the Lead picks members by it)"}</span>
        <input className={field} value={m.description} disabled={readOnly} onChange={(e) => set({ description: e.target.value })} data-testid="member-description" />
      </label>
      <div className="grid grid-cols-[8rem_minmax(0,1fr)] gap-2">
        <label className="space-y-0.5">
          <span className={label}>Effort</span>
          <select className={field} value={m.effort} disabled={readOnly} onChange={(e) => set({ effort: e.target.value })} data-testid="member-effort">
            {EFFORTS.map((e) => (
              <option key={e} value={e}>
                {e || "default"}
              </option>
            ))}
          </select>
        </label>
        <div className="space-y-0.5">
          <span className={label}>Watches (told which of these models it can use)</span>
          <div className="flex flex-wrap gap-x-3 gap-y-1 pt-1 text-xs" data-testid="member-watches">
            {kinds.map((k) => (
              <label key={k} className="flex items-center gap-1">
                <input type="checkbox" checked={m.watches.includes(k)} disabled={readOnly} onChange={(e) => set({ watches: toggle(m.watches, k, e.target.checked, kinds) })} />
                {k}
              </label>
            ))}
          </div>
        </div>
      </div>
      <label className="block space-y-0.5">
        <span className={label}>Tools (comma-separated; empty: all tools)</span>
        <input
          className={cn(field, "font-mono text-xs")}
          value={m.tools ? m.tools.join(", ") : ""}
          disabled={readOnly}
          placeholder="all tools"
          onChange={(e) => {
            const v = e.target.value;
            set({ tools: v.trim() ? v.split(",").map((x) => x.trim()) : null });
          }}
          data-testid="member-tools"
        />
      </label>
      <label className="block space-y-0.5">
        <span className={label}>Prompt (markdown: {"{{TASK}}"}, {"{{CWD}}"}, {"{{PLATFORM}}"}{isLead ? ", {{TEAM}} (the roster), {{NOTES}}" : ""})</span>
        <textarea
          className="h-[22rem] w-full resize-y rounded-md border bg-background p-2 font-mono text-xs outline-none focus:border-primary disabled:opacity-60"
          value={m.prompt}
          disabled={readOnly}
          spellCheck={false}
          onChange={(e) => set({ prompt: e.target.value })}
          data-testid="member-prompt"
        />
      </label>
    </div>
  );
}
