// Settings → Tools (docs/design/TOOLS.md): tool sets (Off / Ask / Always allow per tool), which
// models use each set, per-tool settings, and Add tool (MCP server, Python script, HTTP / OpenAPI).
import { useMemo, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ChevronDown, ChevronRight, Copy, Pencil, Plug, Plus, RotateCcw, Search, Trash2, Wrench, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ConfirmDialog } from "@/components/ui/dialog";
import { Badge } from "@/components/ui/misc";
import { cn } from "@/lib/utils";
import { isAdmin } from "@/lib/auth";
import { api, settingsApi, type Setting } from "@/lib/api";
import { localEnginesApi, toolChoices, type EngineKind } from "@/features/machine/localEngines";
import { engineChoicesKey, putEnginePreference, useEngineChoices } from "@/features/chat/MediaEngines";
import { ROUTER_CHOSEN, statusText } from "@/lib/engineChoices";
import {
  DEFAULT_SET,
  MODE_LABELS,
  SOURCE_LABELS,
  TOOLS_KEY,
  UNLISTED_LABELS,
  effectiveMode,
  fixFor,
  groupHeader,
  openGroups,
  freshSetName,
  groupTools,
  listedMode,
  modelsUsing,
  otherModels,
  toolMatches,
  toolsApi,
  validSetName,
  type CatalogTool,
  type CustomTool,
  type Mode,
  type ToolSet,
  type ToolsDoc,
  type Unlisted,
} from "./toolsApi";
import { AddToolDialog, type AddKind } from "./AddToolDialog";
import { toolFromHash, toolFromTab } from "@/features/settings/settingsTabs";
import { useSettingsNav } from "@/features/settings/settingsNav";
import { ImageSendTo } from "./ImageSendToPanel";

const field = "h-8 rounded-md border bg-background px-2 text-sm outline-none focus:border-primary disabled:opacity-60";
const MODES: Mode[] = ["off", "ask", "allow"];

/** Settings search hands its words to the Tools tab's filter when it opens the tab. */
let pendingFilter = "";
export function openToolsWithFilter(q: string) {
  pendingFilter = q;
}

const OPEN_KEY = "abhoth.tools.openGroups";
function readOpen(): string[] {
  try {
    const v = JSON.parse(localStorage.getItem(OPEN_KEY) ?? "[]");
    return Array.isArray(v) ? v.filter((x) => typeof x === "string") : [];
  } catch {
    return [];
  }
}
function writeOpen(groups: string[]) {
  try {
    localStorage.setItem(OPEN_KEY, JSON.stringify(groups));
  } catch {
    // private window or blocked storage: open groups are just not remembered
  }
}

/** Opens another settings tab (a fix button's target). */
type OnTab = (tab: string) => void;

export function ToolsPane({ onTab }: { onTab?: OnTab } = {}) {
  const qc = useQueryClient();
  // engines come and go: availability is checked when the tab opens and every 15 s
  const q = useQuery({ queryKey: TOOLS_KEY, queryFn: toolsApi.get, refetchOnMount: "always", refetchInterval: 15_000 });
  const [setName, setSetName] = useState<string | null>(null);
  const [filter, setFilter] = useState(() => {
    const f = pendingFilter;
    pendingFilter = "";
    return f;
  });
  // #settings/images, #settings/tools/generate_image…: that tool's entry, open
  const [focus] = useState(() => toolFromTab(useSettingsNav.getState().tab) ?? (typeof window === "undefined" ? null : toolFromHash(window.location.hash)));
  const [adding, setAdding] = useState<{ kind: AddKind; edit?: CustomTool; mcp?: string } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const refresh = () => qc.invalidateQueries({ queryKey: TOOLS_KEY });
  const run = useMutation({
    mutationFn: (f: () => Promise<unknown>) => f(),
    onSuccess: () => setError(null),
    onError: (e: Error) => setError(e.message),
    onSettled: refresh,
  });
  if (q.isLoading) return <div className="p-4 text-sm text-muted-foreground">Loading…</div>;
  if (q.isError || !q.data) return <div className="p-4 text-sm text-destructive">The tools could not be read: {String((q.error as Error)?.message ?? "no answer")}</div>;
  const doc = q.data;
  const set = doc.sets.find((s) => s.name === setName) ?? doc.sets.find((s) => s.name === DEFAULT_SET) ?? doc.sets[0];
  return (
    <div className="space-y-5 p-4 text-sm" data-testid="tools-pane">
      <p className="text-xs text-muted-foreground">
        Each model uses a <b>tool set</b>: Off (the model never sees the tool), Ask (you approve each call) or Always allow, for every tool. A project can use another set
        (below, or in This project). Tool settings below apply in every set.
      </p>
      {error && (
        <div className="rounded-md border border-destructive/40 bg-destructive/10 p-2 text-xs text-destructive" data-testid="tools-error">
          {error}
        </div>
      )}
      <SetBar doc={doc} set={set} onPick={setSetName} run={(f) => run.mutate(f)} />
      <ModelsOfSet doc={doc} set={set} run={(f) => run.mutate(f)} />
      <div className="flex flex-wrap items-center gap-2">
        <div className="relative">
          <Search className="pointer-events-none absolute left-2 top-2 size-4 text-muted-foreground" />
          <input className={cn(field, "w-64 max-w-full pl-8")} placeholder="Filter tools" value={filter} onChange={(e) => setFilter(e.target.value)} data-testid="tools-filter" />
        </div>
        <label className="flex min-w-0 max-w-full flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground">
          Tools this set doesn't list
          <select
            className={cn(field, "min-w-0 max-w-full")}
            value={set.unlisted}
            onChange={(e) => run.mutate(() => toolsApi.updateSet(set.name, { unlisted: e.target.value as Unlisted }))}
            data-testid="tools-unlisted"
          >
            {(Object.keys(UNLISTED_LABELS) as Unlisted[]).map((u) => (
              <option key={u} value={u}>
                {UNLISTED_LABELS[u]}
              </option>
            ))}
          </select>
        </label>
        <div className="ml-auto">
          <Button size="sm" onClick={() => setAdding({ kind: "choose" })} data-testid="tools-add">
            <Plus /> Add tool
          </Button>
        </div>
      </div>
      {adding && <AddToolDialog doc={doc} start={adding} onClose={() => setAdding(null)} onSaved={() => { setAdding(null); refresh(); }} />}
      <ToolList
        doc={doc}
        set={set}
        filter={filter}
        setMode={(tool, mode) => run.mutate(() => toolsApi.updateSet(set.name, { modes: { [tool]: mode } }))}
        onEditCustom={(t) => setAdding({ kind: t.kind, edit: t })}
        onEditMcp={(name) => setAdding({ kind: "mcp", mcp: name })}
        run={(f) => run.mutate(f)}
        focus={focus}
        onTab={onTab}
      />
    </div>
  );
}

function SetBar({ doc, set, onPick, run }: { doc: ToolsDoc; set: ToolSet; onPick: (n: string) => void; run: (f: () => Promise<unknown>) => void }) {
  const [naming, setNaming] = useState<{ how: "new" | "copy" | "rename"; name: string } | null>(null);
  const [confirm, setConfirm] = useState(false);
  const isDefault = set.name === DEFAULT_SET;
  const submit = () => {
    if (!naming || !validSetName(naming.name)) return;
    const n = naming.name;
    if (naming.how === "rename") run(() => toolsApi.updateSet(set.name, { rename: n }).then(() => onPick(n)));
    else run(() => toolsApi.createSet(n, naming.how === "copy" ? set.name : undefined).then(() => onPick(n)));
    setNaming(null);
  };
  return (
    <div className="space-y-2 rounded-md border p-3" data-testid="tools-setbar">
      <div className="flex flex-wrap items-center gap-2">
        <Wrench className="size-4 text-muted-foreground" />
        <span className="font-medium">Tool set</span>
        <select className={cn(field, "min-w-40")} value={set.name} onChange={(e) => onPick(e.target.value)} data-testid="tools-set">
          {doc.sets.map((s) => (
            <option key={s.name} value={s.name}>
              {s.name}
              {s.name === doc.defaultSet ? " (default)" : ""}
            </option>
          ))}
        </select>
        <Button size="sm" variant="outline" onClick={() => setNaming({ how: "new", name: freshSetName("New set", doc.sets) })} data-testid="tools-set-new">
          <Plus /> New
        </Button>
        <Button size="sm" variant="outline" onClick={() => setNaming({ how: "copy", name: freshSetName(`${set.name} copy`, doc.sets) })} data-testid="tools-set-copy">
          <Copy /> Copy
        </Button>
        <Button size="sm" variant="outline" disabled={isDefault} onClick={() => setNaming({ how: "rename", name: set.name })} data-testid="tools-set-rename">
          <Pencil /> Rename
        </Button>
        <Button size="sm" variant="outline" disabled={isDefault} onClick={() => setConfirm(true)} data-testid="tools-set-delete">
          <Trash2 /> Delete
        </Button>
        <label className="ml-auto flex items-center gap-2 text-xs text-muted-foreground">
          Models without a set use
          <select className={field} value={doc.defaultSet} onChange={(e) => run(() => toolsApi.assign({ defaultSet: e.target.value }))} data-testid="tools-default-set">
            {doc.sets.map((s) => (
              <option key={s.name} value={s.name}>
                {s.name}
              </option>
            ))}
          </select>
        </label>
      </div>
      {naming && (
        <div className="flex flex-wrap items-center gap-2" data-testid="tools-set-naming">
          <span className="text-xs text-muted-foreground">{naming.how === "rename" ? "New name" : naming.how === "copy" ? `Copy of ${set.name} named` : "Name"}</span>
          <input
            autoFocus
            className={cn(field, "w-56")}
            value={naming.name}
            onChange={(e) => setNaming({ ...naming, name: e.target.value })}
            onKeyDown={(e) => e.key === "Enter" && submit()}
            data-testid="tools-set-name"
          />
          <Button size="sm" disabled={!validSetName(naming.name)} onClick={submit} data-testid="tools-set-name-ok">
            {naming.how === "rename" ? "Rename" : "Create"}
          </Button>
          <Button size="sm" variant="ghost" onClick={() => setNaming(null)}>
            Cancel
          </Button>
        </div>
      )}
      {set.builtIn && <div className="text-xs text-muted-foreground">A starting point: it is saved the first time you change it.</div>}
      {set.name === "Pi" && (
        <div className="text-xs text-muted-foreground">For the Pi-tuned model: with the Pi tool profile its tool list stays exactly Pi's unless you switch a tool on or off here.</div>
      )}
      <ConfirmDialog
        open={confirm}
        title={`Delete the set ${set.name}?`}
        body="Models assigned to it go back to the default set."
        confirm="Delete"
        destructive
        onConfirm={() => {
          setConfirm(false);
          run(() => toolsApi.deleteSet(set.name).then(() => onPick(DEFAULT_SET)));
        }}
        onCancel={() => setConfirm(false)}
      />
    </div>
  );
}

function ModelsOfSet({ doc, set, run }: { doc: ToolsDoc; set: ToolSet; run: (f: () => Promise<unknown>) => void }) {
  const others = useQuery({ queryKey: ["tools-models"], queryFn: otherModels, staleTime: 60_000 });
  const [model, setModel] = useState("");
  const using = modelsUsing(doc, set.name);
  const known = useMemo(() => [...new Set([...doc.models, ...(others.data ?? [])])].sort(), [doc.models, others.data]);
  const isDefault = set.name === doc.defaultSet;
  return (
    <div className="space-y-2" data-testid="tools-models">
      <div className="text-xs font-medium uppercase tracking-wide text-muted-foreground">Models using {set.name}</div>
      <div className="flex flex-wrap items-center gap-1.5">
        {using.map((m) => (
          <span key={m} className="inline-flex items-center gap-1 rounded-md border bg-secondary/40 px-2 py-0.5 font-mono text-xs" data-testid="tools-model">
            {m}
            <button className="text-muted-foreground hover:text-foreground" title={`Remove ${m}`} onClick={() => run(() => toolsApi.assign({ modelSets: { [m]: null } }))}>
              <X className="size-3" />
            </button>
          </span>
        ))}
        {using.length === 0 && <span className="text-xs text-muted-foreground">{isDefault ? "Every model without a set of its own." : "None yet."}</span>}
        {using.length > 0 && isDefault && <span className="text-xs text-muted-foreground">and every model without a set of its own.</span>}
      </div>
      <ProjectsOfSet doc={doc} set={set} run={run} />
      <div className="flex flex-wrap items-center gap-2">
        <input list="tools-known-models" className={cn(field, "w-72")} placeholder="Model name (router, Local Engines or Cloud)" value={model} onChange={(e) => setModel(e.target.value)} data-testid="tools-model-input" />
        <datalist id="tools-known-models">
          {known.map((m) => (
            <option key={m} value={m}>
              {doc.modelSets[m] ? `uses ${doc.modelSets[m]}` : ""}
            </option>
          ))}
        </datalist>
        <Button
          size="sm"
          variant="outline"
          disabled={!model.trim()}
          onClick={() => {
            const m = model.trim();
            setModel("");
            run(() => toolsApi.assign({ modelSets: { [m]: set.name } }));
          }}
          data-testid="tools-model-assign"
        >
          Use {set.name}
        </Button>
      </div>
    </div>
  );
}

/** Projects that override their tool set with this one (the This project `toolSet` override). */
function ProjectsOfSet({ doc, set, run }: { doc: ToolsDoc; set: ToolSet; run: (f: () => Promise<unknown>) => void }) {
  const [pick, setPick] = useState("");
  const using = doc.projects.filter((p) => p.set?.toLowerCase() === set.name.toLowerCase());
  const others = doc.projects.filter((p) => !using.includes(p));
  if (doc.projects.length === 0) return null;
  return (
    <div className="flex flex-wrap items-center gap-1.5 text-xs" data-testid="tools-projects">
      <span className="text-muted-foreground">Projects that use it whatever the model:</span>
      {using.map((p) => (
        <span key={p.id} className="inline-flex items-center gap-1 rounded-md border px-2 py-0.5">
          {p.name}
          <button className="text-muted-foreground hover:text-foreground" title={`${p.name}: back to the model's set`} onClick={() => run(() => toolsApi.projectSet(p.id, null))}>
            <X className="size-3" />
          </button>
        </span>
      ))}
      {using.length === 0 && <span className="text-muted-foreground">none.</span>}
      {others.length > 0 && (
        <select
          className={cn(field, "h-7 text-xs")}
          value={pick}
          onChange={(e) => {
            const id = e.target.value;
            setPick("");
            if (id) run(() => toolsApi.projectSet(id, set.name));
          }}
          data-testid="tools-project-add"
        >
          <option value="">Add a project…</option>
          {others.map((p) => (
            <option key={p.id} value={p.id}>
              {p.name}
              {p.set ? ` (uses ${p.set})` : ""}
            </option>
          ))}
        </select>
      )}
    </div>
  );
}

function ToolList({
  doc,
  set,
  filter,
  focus,
  onTab,
  setMode,
  onEditCustom,
  onEditMcp,
  run,
}: {
  doc: ToolsDoc;
  set: ToolSet;
  filter: string;
  setMode: (tool: string, mode: Mode | null) => void;
  onEditCustom: (t: CustomTool) => void;
  onEditMcp: (name: string) => void;
  run: (f: () => Promise<unknown>) => void;
  focus?: string | null;
  onTab?: OnTab;
}) {
  const shown = doc.tools.filter((t) => t.source !== "mcp" && toolMatches(t, filter));
  const groups = groupTools(shown);
  const servers = Object.keys(doc.mcpServers);
  const [remembered, setRemembered] = useState(readOpen);
  const open = openGroups(groups, remembered, filter, focus ?? null);
  const toggle = (g: string) => {
    const next = open.has(g) ? remembered.filter((x) => x !== g) : [...remembered.filter((x) => x !== g), g];
    setRemembered(next);
    writeOpen(next);
  };
  return (
    <div className="space-y-2" data-testid="tools-list">
      {groups.map((g) => {
        const h = groupHeader(
          g.group,
          g.tools.map((t) => effectiveMode(t, set, doc.approvals).mode),
        );
        const isOpen = open.has(g.group);
        return (
        <section key={g.group} className="space-y-1" data-testid="tools-group" data-group={g.group} data-open={isOpen ? "yes" : "no"}>
          <button
            className="flex w-full items-center gap-2 rounded-md px-1 py-1 text-left hover:bg-secondary/40"
            aria-expanded={isOpen}
            onClick={() => toggle(g.group)}
            data-testid="tools-group-toggle"
          >
            {isOpen ? <ChevronDown className="size-4 text-muted-foreground" /> : <ChevronRight className="size-4 text-muted-foreground" />}
            <span className="text-xs font-medium uppercase tracking-wide">{h.title}</span>
            <span className="text-xs text-muted-foreground">{h.modes}</span>
          </button>
          {isOpen && (
          <div className="divide-y rounded-md border">
            {g.tools.map((t) => (
              <ToolRow
                key={t.name}
                t={t}
                doc={doc}
                set={set}
                setMode={setMode}
                custom={doc.custom.find((c) => c.functions?.some((f) => f.name === t.name))}
                onEditCustom={onEditCustom}
                focused={focus === t.name}
                onTab={onTab}
              />
            ))}
          </div>
          )}
        </section>
        );
      })}
      {servers.length > 0 && (
        <section className="space-y-1" data-testid="tools-mcp">
          <h3 className="text-xs font-medium uppercase tracking-wide text-muted-foreground">MCP servers</h3>
          {servers.map((name) => (
            <McpServerBlock key={name} name={name} doc={doc} set={set} filter={filter} setMode={setMode} onEdit={() => onEditMcp(name)} run={run} />
          ))}
        </section>
      )}
      {groups.length === 0 && servers.length === 0 && <div className="text-xs text-muted-foreground">No tool matches “{filter}”.</div>}
    </div>
  );
}

function ModeControl({ value, onChange, testid, dim }: { value: Mode; onChange: (m: Mode) => void; testid?: string; dim?: boolean }) {
  return (
    <div className={cn("inline-flex shrink-0 overflow-hidden rounded-md border", dim && "opacity-70")} role="radiogroup" data-testid={testid}>
      {MODES.map((m) => (
        <button
          key={m}
          role="radio"
          aria-checked={value === m}
          className={cn(
            "px-2 py-0.5 text-xs transition-colors",
            value === m ? (m === "off" ? "bg-muted text-foreground" : m === "ask" ? "bg-primary/20 text-primary" : "bg-success/20 text-success") : "text-muted-foreground hover:bg-accent",
          )}
          onClick={() => value !== m && onChange(m)}
          data-mode={m}
        >
          {MODE_LABELS[m]}
        </button>
      ))}
    </div>
  );
}

const RISK_VARIANT = { ReadOnly: "secondary", Moderate: "warning", Dangerous: "destructive" } as const;
const RISK_LABEL = { ReadOnly: "read-only", Moderate: "changes files", Dangerous: "runs things" } as const;

function ToolRow({
  t,
  doc,
  set,
  setMode,
  custom,
  onEditCustom,
  focused,
  onTab,
}: {
  t: CatalogTool;
  doc: ToolsDoc;
  set: ToolSet;
  setMode: (tool: string, mode: Mode | null) => void;
  custom?: CustomTool;
  onEditCustom: (c: CustomTool) => void;
  focused?: boolean;
  onTab?: OnTab;
}) {
  const qc = useQueryClient();
  const av = t.availability;
  const off = !!av && !av.available;
  const info = useQuery({ queryKey: ["info"], queryFn: api.info, staleTime: 60000 });
  const fix = fixFor(av, isAdmin(), !!info.data?.router);
  const useRouter = useMutation({
    mutationFn: async () => {
      await settingsApi.set(null, "imageGen.enabled", false);
      await putEnginePreference("image", "");
    },
    onSettled: () => Promise.all([qc.invalidateQueries({ queryKey: TOOLS_KEY }), qc.invalidateQueries({ queryKey: ["image-target"] })]),
  });
  const [open, setOpen] = useState(!!focused);
  const scrollTo = (el: HTMLDivElement | null) => {
    if (el && focused) el.scrollIntoView({ block: "start" });
  };
  const eff = effectiveMode(t, set, doc.approvals);
  const listed = listedMode(set, t.name) !== null;
  const hasSettings = t.settingsKeys.length > 0 || !!t.mediaKind || !!custom;
  return (
    <div ref={scrollTo} className="px-2.5 py-2" data-testid="tool-row" data-tool={t.name} data-mode={eff.mode} data-available={off ? "no" : "yes"}>
      <div className="flex flex-wrap items-center gap-2">
        <button className={cn("text-muted-foreground", !hasSettings && "invisible")} onClick={() => setOpen(!open)} aria-label="Settings" data-testid="tool-expand">
          {open ? <ChevronDown className="size-4" /> : <ChevronRight className="size-4" />}
        </button>
        <span className={cn("font-mono text-[13px]", off && "text-muted-foreground line-through decoration-muted-foreground/50")}>{t.name}</span>
        {t.source !== "built-in" && <Badge variant="outline">{SOURCE_LABELS[t.source]}</Badge>}
        <Badge variant={RISK_VARIANT[t.risk]}>{RISK_LABEL[t.risk]}</Badge>
        <span className="min-w-0 flex-1 truncate text-xs text-muted-foreground" title={t.description}>
          {t.description}
        </span>
        {!listed && <span className="text-[11px] text-muted-foreground">{eff.from === "legacy" ? "old list" : "by default"}</span>}
        {listed && (
          <button className="text-muted-foreground hover:text-foreground" title="Back to the set's default" onClick={() => setMode(t.name, null)} data-testid="tool-reset">
            <RotateCcw className="size-3.5" />
          </button>
        )}
        {/* kept when there's no engine: the choice works as soon as one appears */}
        <div className={cn(off && "opacity-50")} title={off ? "Kept for when an engine appears" : undefined}>
          <ModeControl value={eff.mode} dim={!listed || off} onChange={(m) => setMode(t.name, m)} testid="tool-mode" />
        </div>
      </div>
      {av?.reason && !(open && fix?.action === "use-router") && (
        <div className={cn("ml-6 mt-1 flex flex-wrap items-center gap-2 text-xs", off ? "text-muted-foreground" : "text-warning")} data-testid="tool-unavailable">
          <span>{av.reason}{off ? " The agent isn't offered it until then." : ""}</span>
          {fix && (fix.tab || fix.action) ? (
            <Button
              size="sm"
              variant="outline"
              disabled={useRouter.isPending}
              onClick={() => (fix.action === "use-router" ? useRouter.mutate() : fix.tab && onTab?.(fix.tab))}
              data-testid="tool-fix"
            >
              {fix.label}
            </Button>
          ) : (
            fix && <span>{fix.label}</span>
          )}
        </div>
      )}
      {open && hasSettings && (
        <div className="ml-6 mt-2 space-y-2 rounded-md bg-secondary/30 p-2" data-testid="tool-settings">
          {t.mediaKind === "image" ? <ImageSendTo /> : t.mediaKind && <MediaDestination kind={t.mediaKind} />}
          {t.settingsKeys.length > 0 && <ConfigKeys keys={t.settingsKeys} />}
          {custom && (
            <div className="flex items-center gap-2 text-xs">
              <span className="text-muted-foreground">
                {custom.kind === "script" ? "Python script" : "HTTP tool"} <b>{custom.title || custom.id}</b>
              </span>
              <Button size="sm" variant="outline" onClick={() => onEditCustom(custom)} data-testid="tool-edit-custom">
                <Pencil /> Edit
              </Button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}

/**
 * Where a media tool sends its work: THE per-kind engine preference (orca_core::engine_prefs,
 * shared with the composer's Engines menu): Router chosen, a Sothoth Router target, or
 * `local:<engine id>` for a Local Engine exposed as a tool.
 */
function MediaDestination({ kind }: { kind: string }) {
  const qc = useQueryClient();
  const choices = useEngineChoices(false);
  const le = useQuery({ queryKey: ["local-engines"], queryFn: localEnginesApi.get, retry: false });
  const [error, setError] = useState<string | null>(null);
  const save = useMutation({
    mutationFn: (value: string) => putEnginePreference(kind, value),
    onSuccess: () => setError(null),
    onError: (e: Error) => setError(e.message),
    onSettled: () => qc.invalidateQueries({ queryKey: engineChoicesKey }),
  });
  const routerTargets = choices.data?.kinds.find((k) => k.kind === kind)?.choices ?? [];
  const locals = le.data && !le.data.error ? toolChoices(le.data, kind as EngineKind) : [];
  const value = choices.data?.preferences[kind] ?? "";
  const known = value === "" || routerTargets.some((c) => c.id === value) || locals.some((c) => `local:${c.id}` === value);
  return (
    <label className="flex flex-wrap items-center gap-2 text-xs" data-testid="tool-destination">
      <span className="w-40 text-muted-foreground">Send to</span>
      <select className={field} value={value} onChange={(e) => save.mutate(e.target.value)}>
        <option value="">{ROUTER_CHOSEN}</option>
        {routerTargets.length > 0 && (
          <optgroup label="Sothoth Router">
            {routerTargets.map((c) => (
              <option key={c.id} value={c.id}>
                {c.label}
                {statusText(c.status)}
              </option>
            ))}
          </optgroup>
        )}
        {locals.length > 0 && (
          <optgroup label="Local Engines">
            {locals.map((c) => (
              <option key={c.id} value={`local:${c.id}`}>
                {c.title}
              </option>
            ))}
          </optgroup>
        )}
        {!known && <option value={value}>{value} (not listed)</option>}
      </select>
      <span className="text-muted-foreground">The same choice as the composer's Engines menu.</span>
      {error && <span className="text-destructive">{error}</span>}
    </label>
  );
}

/** Config settings that belong to a tool, edited as on the other tabs. */
function ConfigKeys({ keys }: { keys: string[] }) {
  const qc = useQueryClient();
  const doc = useQuery({ queryKey: ["settings", null], queryFn: () => settingsApi.get(null) });
  const save = useMutation({
    mutationFn: ({ key, value }: { key: string; value: unknown }) => settingsApi.set(null, key, value),
    onSettled: () => qc.invalidateQueries({ queryKey: ["settings", null] }),
  });
  const all = (doc.data?.sections ?? []).flatMap((s) => s.settings);
  const settings = keys.map((k) => all.find((s) => s.key === k)).filter((s): s is Setting => !!s);
  return (
    <div className="space-y-1.5">
      {settings.map((s) => (
        <label key={s.key} className="flex flex-wrap items-center gap-2 text-xs" title={s.description}>
          <span className="w-40 text-muted-foreground">{s.label}</span>
          {s.type === "bool" ? (
            <input type="checkbox" checked={!!s.value} onChange={(e) => save.mutate({ key: s.key, value: e.target.checked })} />
          ) : (
            <input
              className={cn(field, "w-64")}
              type={s.type === "secret" ? "password" : s.type === "int" || s.type === "float" ? "number" : "text"}
              defaultValue={s.type === "secret" ? "" : s.display}
              placeholder={s.type === "secret" ? (s.set ? "(set)" : "(not set)") : s.defaultDisplay}
              onBlur={(e) => {
                const v = e.target.value;
                if (s.type === "secret" ? v !== "" : v !== s.display) save.mutate({ key: s.key, value: v });
              }}
            />
          )}
          <span className="text-muted-foreground">{s.description}</span>
        </label>
      ))}
    </div>
  );
}

function McpServerBlock({
  name,
  doc,
  set,
  filter,
  setMode,
  onEdit,
  run,
}: {
  name: string;
  doc: ToolsDoc;
  set: ToolSet;
  filter: string;
  setMode: (tool: string, mode: Mode | null) => void;
  onEdit: () => void;
  run: (f: () => Promise<unknown>) => void;
}) {
  const s = doc.mcpServers[name];
  const tools = doc.tools.filter((t) => t.source === "mcp" && t.group === name && toolMatches(t, filter));
  const key = `mcp:${name}`;
  const serverMode = (set.modes[key] as Mode | undefined) ?? null;
  const [confirm, setConfirm] = useState(false);
  const [testing, setTesting] = useState<string | null>(null);
  return (
    <div className="rounded-md border" data-testid="mcp-server" data-server={name}>
      <div className="flex flex-wrap items-center gap-2 px-2.5 py-2">
        <Plug className="size-4 text-muted-foreground" />
        <span className="font-medium">{name}</span>
        <code className="min-w-0 flex-1 truncate text-xs text-muted-foreground">{[s.command, ...s.args].join(" ")}</code>
        {!s.enabled && <Badge variant="outline">disabled</Badge>}
        <Button
          size="sm"
          variant="outline"
          onClick={() => {
            setTesting("Connecting…");
            toolsApi
              .testMcp(name)
              .then((r) => {
                setTesting(r.ok ? `Connected: ${r.tools?.length ?? 0} tools.` : r.error ?? "Failed.");
                run(() => Promise.resolve());
              })
              .catch((e: Error) => setTesting(e.message));
          }}
          data-testid="mcp-test"
        >
          Test
        </Button>
        <Button size="sm" variant="outline" onClick={onEdit}>
          <Pencil /> Edit
        </Button>
        <Button size="sm" variant="ghost" onClick={() => setConfirm(true)} aria-label={`Remove ${name}`}>
          <Trash2 />
        </Button>
        <span className="text-[11px] text-muted-foreground">all its tools</span>
        <ModeControl value={serverMode ?? "ask"} dim={!serverMode} onChange={(m) => setMode(key, m)} testid="mcp-mode" />
      </div>
      {testing && <div className="px-2.5 pb-2 text-xs text-muted-foreground">{testing}</div>}
      {tools.length === 0 ? (
        <div className="border-t px-2.5 py-2 text-xs text-muted-foreground">Its tools are listed once it is tested (or a session connects it).</div>
      ) : (
        <div className="divide-y border-t">
          {tools.map((t) => (
            <ToolRow key={t.name} t={t} doc={doc} set={set} setMode={setMode} onEditCustom={() => {}} />
          ))}
        </div>
      )}
      <ConfirmDialog
        open={confirm}
        title={`Remove the MCP server ${name}?`}
        body="Its tools leave every set."
        confirm="Remove"
        destructive
        onConfirm={() => {
          setConfirm(false);
          run(() => toolsApi.deleteMcp(name));
        }}
        onCancel={() => setConfirm(false)}
      />
    </div>
  );
}
