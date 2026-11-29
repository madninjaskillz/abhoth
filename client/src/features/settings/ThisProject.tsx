import { createContext, useContext, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { FolderGit2, RotateCcw } from "lucide-react";
import { overridesApi, settingsApi, type Project } from "@/lib/api";
import { Button } from "@/components/ui/button";
import { isAdmin } from "@/lib/auth";
import { notYet, resetLabel, summary, FOOTER_CHOICES, type OverridesDoc } from "./overridesModel";

/** The open project whose overrides the settings show (none: no project, or one that can't be driven). */
export interface ProjectCtx {
  pid: string;
  name: string;
  doc: OverridesDoc | undefined;
}
export const ProjectOverrides = createContext<ProjectCtx | null>(null);
export const useProjectOverrides = () => useContext(ProjectOverrides);

/** The open project's overrides, for the dialog's context. */
export function useOverridesDoc(project: Project | undefined) {
  const can = !!project && !project.readOnly && project.exists;
  const q = useQuery({ queryKey: ["overrides", project?.id], queryFn: () => overridesApi.get(project!.id), enabled: can });
  return can && project ? { pid: project.id, name: project.name, doc: q.data } : null;
}

/** Set, reset and discard, refreshing the list and the rows. */
export function useOverrideOps(pid: string) {
  const qc = useQueryClient();
  const [error, setError] = useState<string | null>(null);
  const done = (d: OverridesDoc) => {
    setError(null);
    qc.setQueryData(["overrides", pid], d);
  };
  const fail = (e: unknown) => setError(e instanceof Error ? e.message : String(e));
  const set = useMutation({ mutationFn: ({ key, value }: { key: string; value: unknown }) => overridesApi.set(pid, key, value), onSuccess: done, onError: fail });
  const reset = useMutation({ mutationFn: (key: string) => overridesApi.reset(pid, key), onSuccess: done, onError: fail });
  return { set, reset, error, busy: set.isPending || reset.isPending };
}

/**
 * The "This project" tab: what the open project overrides, each with Reset to global; values it
 * kept from before for settings that are global now, with Make global or Discard.
 */
export function ThisProjectPane({ onTab }: { onTab: (tab: string) => void }) {
  const ctx = useProjectOverrides();
  if (!ctx)
    return (
      <div className="p-4 text-sm text-muted-foreground" data-testid="this-project-none">
        Open a project to see what it overrides. Every setting is global; a project overrides only its model, agent mode, engine and approvals.
      </div>
    );
  return <ProjectList ctx={ctx} onTab={onTab} />;
}

function ProjectList({ ctx, onTab }: { ctx: ProjectCtx; onTab: (tab: string) => void }) {
  const { pid, name, doc } = ctx;
  const ops = useOverrideOps(pid);
  const qc = useQueryClient();
  const admin = isAdmin();
  const [globalError, setGlobalError] = useState<string | null>(null);
  const makeGlobal = useMutation({
    mutationFn: async ({ key, value }: { key: string; value: unknown }) => {
      const r = await settingsApi.set(null, key, value);
      if (!r.ok) throw new Error(r.error ?? "Refused.");
      return overridesApi.reset(pid, key);
    },
    onSuccess: (d) => {
      setGlobalError(null);
      qc.setQueryData(["overrides", pid], d);
      void qc.invalidateQueries({ queryKey: ["settings"] });
    },
    onError: (e) => setGlobalError(e instanceof Error ? e.message : String(e)),
  });
  if (!doc) return <div className="p-4 text-sm text-muted-foreground">Loading…</div>;
  const rest = notYet(doc);
  return (
    <div className="space-y-4 px-4 py-3" data-testid="this-project">
      <div>
        <h3 className="flex items-center gap-1.5 text-sm font-semibold">
          <FolderGit2 className="size-4 text-muted-foreground" /> {name}
        </h3>
        <p className="text-xs text-muted-foreground" data-testid="this-project-summary">
          {summary(doc, name)} Only a few settings can be overridden per project; the rest apply everywhere.
        </p>
      </div>
      {doc.overrides.length > 0 && (
        <ul className="divide-y rounded-md border" data-testid="this-project-list">
          {doc.overrides.map((o) => (
            <li key={o.key} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2" data-testid="this-project-override" data-key={o.key}>
              <div className="min-w-0 flex-1">
                <div className="text-sm font-medium">{o.label}</div>
                <div className="text-xs text-muted-foreground">
                  <span className="font-mono text-foreground">{o.display}</span> here; global: <span className="font-mono">{o.globalDisplay}</span>
                  {FOOTER_CHOICES.includes(o.backing) && " · picked in the chat footer"}
                </div>
              </div>
              {!FOOTER_CHOICES.includes(o.backing) && (
                <Button size="sm" variant="ghost" onClick={() => onTab(o.tab)}>
                  Show setting
                </Button>
              )}
              <Button size="sm" variant="outline" disabled={ops.busy} onClick={() => ops.reset.mutate(o.key)} data-testid="this-project-reset">
                <RotateCcw /> {resetLabel(o)}
              </Button>
            </li>
          ))}
        </ul>
      )}
      {doc.overrides.length === 0 && rest.length > 0 && (
        <div className="rounded-md border border-dashed p-3 text-xs text-muted-foreground" data-testid="this-project-empty">
          Override one from its row (<b className="text-foreground">Override for this project</b>), or pick the model and mode in the chat footer.
          <div className="mt-2 flex flex-wrap gap-1.5">
            {rest.map((t) => (
              <Button key={t.tab} size="sm" variant="outline" onClick={() => onTab(t.tab)}>
                {t.labels.length > 2 ? `${t.labels[0]} and ${t.labels.length - 1} more` : t.labels.join(", ")}
              </Button>
            ))}
          </div>
        </div>
      )}
      {ops.error && <div className="text-xs text-destructive" data-testid="this-project-error">{ops.error}</div>}
      {doc.dormant.length > 0 && (
        <section data-testid="this-project-dormant">
          <h4 className="text-[11px] font-semibold uppercase tracking-wide text-muted-foreground">Settings this project used to override</h4>
          <p className="pb-1.5 text-xs text-muted-foreground">
            These are global now, so this project's old values aren't used. Make one global (every project gets it) or discard it.
          </p>
          <ul className="divide-y rounded-md border">
            {doc.dormant.map((d) => (
              <li key={d.key} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2" data-testid="this-project-dormant-row" data-key={d.key}>
                <div className="min-w-0 flex-1">
                  <div className="text-sm font-medium">{d.label}</div>
                  <div className="text-xs text-muted-foreground">
                    was <span className="font-mono text-foreground">{d.display}</span>
                    {d.globalDisplay !== null && (
                      <>
                        ; global: <span className="font-mono">{d.globalDisplay}</span>
                      </>
                    )}
                  </div>
                </div>
                {admin && d.known && (
                  <Button size="sm" variant="outline" disabled={makeGlobal.isPending} onClick={() => makeGlobal.mutate({ key: d.key, value: d.value })} data-testid="this-project-make-global">
                    Make global
                  </Button>
                )}
                <Button size="sm" variant="ghost" disabled={ops.busy} onClick={() => ops.reset.mutate(d.key)} data-testid="this-project-discard">
                  Discard
                </Button>
              </li>
            ))}
          </ul>
          {globalError && <div className="pt-1 text-xs text-destructive">{globalError}</div>}
        </section>
      )}
    </div>
  );
}
