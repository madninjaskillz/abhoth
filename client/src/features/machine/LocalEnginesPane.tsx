// Settings → Local Engines (LOCAL-ENGINES.md, D156): every engine this machine uses, managed
// (This Machine's inventory) or not (a kind, a name and a URL), and the Cloud providers.
import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Cloud, Cpu, Pencil, Plus, Radar, Search, Server, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ConfirmDialog } from "@/components/ui/dialog";
import { Badge } from "@/components/ui/misc";
import { cn } from "@/lib/utils";
import { openMachine } from "./machineNav";
import { addEngineKind } from "@/features/settings/settingsTabs";
import { useSettingsNav } from "@/features/settings/settingsNav";
import { AddEngineDialog, EmptyEngines, type AddHow } from "./AddEngine";
import { EndpointForm, LOCAL_ENGINES_KEY } from "./EndpointForm";
import {
  API_LABELS,
  KIND_LABELS,
  isLocalUrl,
  localEnginesApi,
  sothothLine,
  toolChoices,
  type EndpointGroup,
  type EndpointView,
  type EngineKind,
  type LocalEngines,
  type ManagedEngine,
} from "./localEngines";

const field = "h-8 w-full rounded-md border bg-background px-2 text-sm outline-none focus:border-primary disabled:opacity-60";
const QK = LOCAL_ENGINES_KEY;

export function LocalEnginesPane() {
  const q = useQuery({ queryKey: QK, queryFn: localEnginesApi.get, refetchInterval: 5000 });
  const [editing, setEditing] = useState<{ id: string | null; group: EndpointGroup } | null>(null);
  // a Tools fix button ("Add a speech engine") opens Add engine
  const [addKind, setAddKind] = useState(() => addEngineKind(useSettingsNav.getState().tab) as EngineKind | null);
  const [adding, setAdding] = useState<AddHow | null>(() => (addKind ? "choose" : null));
  const pick = (h: Exclude<AddHow, "choose">) => (h === "store" ? openMachine("store") : setAdding(h));
  if (q.isLoading) return <div className="p-4 text-sm text-muted-foreground">Loading…</div>;
  if (q.isError || !q.data) return <div className="p-4 text-sm text-destructive">Local Engines could not be read: {String((q.error as Error)?.message ?? "no answer")}</div>;
  const le = q.data;
  if (le.error) return <div className="p-4 text-sm text-destructive">{le.error}</div>;
  const unmanaged = le.endpoints.filter((e) => e.group !== "cloud");
  const cloud = le.endpoints.filter((e) => e.group === "cloud");
  return (
    <div className="space-y-5 p-4 text-sm" data-testid="local-engines">
      <p className="text-xs text-muted-foreground">
        Every engine this machine uses. <b>Managed</b> engines are installed and run by Abhoth (This Machine). <b>Unmanaged</b> engines already run, here or elsewhere: a kind, a name and a URL is
        enough. <b>Cloud</b> providers take a key.
      </p>
      <SothothStatus />
      <div className="flex flex-wrap gap-2">
        <Button size="sm" onClick={() => setAdding("choose")} data-testid="le-add-engine">
          <Plus /> Add engine
        </Button>
        <Button size="sm" variant="outline" onClick={() => setAdding("detect")} data-testid="le-detect">
          <Radar /> Detect running engines
        </Button>
      </div>
      {adding && (
        <AddEngineDialog
          how={adding}
          kind={addKind}
          onClose={() => {
            setAdding(null);
            setAddKind(null);
          }}
          onStore={(k) => openMachine("store", k)}
        />
      )}
      {le.clashes.length > 0 && (
        <div className="rounded-md border border-warning/40 bg-warning/10 p-2 text-xs" data-testid="local-engines-clashes">
          {le.clashes.map((c) => (
            <div key={c}>{c}</div>
          ))}
        </div>
      )}
      <Section icon={<Cpu />} title="On this PC (managed)" blurb="Run by Abhoth on this machine's cards. Install, start and set them up on This Machine." testid="le-managed">
        {le.managed.length === 0 && <EmptyEngines text="No engines that Abhoth runs yet." onPick={pick} testid="le-managed-empty" />}
        {le.managed.map((m) => (
          <ManagedRow key={m.id} m={m} le={le} />
        ))}
        <div>
          <Button size="sm" variant="outline" onClick={() => openMachine("inventory")} data-testid="le-open-machine">
            Open This Machine
          </Button>
        </div>
      </Section>
      <Section icon={<Server />} title="Unmanaged" blurb="Engines that already run (LM Studio, Ollama, a ComfyUI on the NAS…). Abhoth only sends requests to them." testid="le-unmanaged">
        {unmanaged.length === 0 && !editing && <EmptyEngines text="None yet." onPick={pick} testid="le-unmanaged-empty" />}
        {unmanaged.map((e) => (
          <EndpointRow key={e.id} e={e} le={le} onEdit={() => setEditing({ id: e.id, group: "unmanaged" })} />
        ))}
        {editing?.group === "unmanaged" && <EndpointForm le={le} id={editing.id} group="unmanaged" onDone={() => setEditing(null)} />}
        {editing?.group !== "unmanaged" && (
          <div>
            <Button size="sm" variant="outline" onClick={() => setEditing({ id: null, group: "unmanaged" })} data-testid="le-add-unmanaged">
              <Plus /> Add an unmanaged engine
            </Button>
          </div>
        )}
      </Section>
      <Section icon={<Cloud />} title="Cloud" blurb="Hosted providers (Anthropic, OpenAI, OpenRouter…). Keys are stored on this machine and never shown again." testid="le-cloud">
        {cloud.length === 0 && editing?.group !== "cloud" && (
          <div className="space-y-2 rounded-md border border-dashed p-3 text-center text-xs text-muted-foreground" data-testid="le-cloud-empty">
            <p>No Cloud providers yet.</p>
            <Button size="sm" variant="outline" onClick={() => setEditing({ id: null, group: "cloud" })} data-testid="le-cloud-empty-add">
              <Cloud /> Add a Cloud provider
            </Button>
          </div>
        )}
        {cloud.map((e) => (
          <EndpointRow key={e.id} e={e} le={le} onEdit={() => setEditing({ id: e.id, group: "cloud" })} />
        ))}
        {editing?.group === "cloud" && <EndpointForm le={le} id={editing.id} group="cloud" onDone={() => setEditing(null)} />}
        {editing?.group !== "cloud" && (
          <div>
            <Button size="sm" variant="outline" onClick={() => setEditing({ id: null, group: "cloud" })} data-testid="le-add-cloud">
              <Plus /> Add a Cloud provider
            </Button>
          </div>
        )}
      </Section>
      <ToolDefaults le={le} />
    </div>
  );
}

function Section({ icon, title, blurb, testid, children }: { icon: React.ReactNode; title: string; blurb: string; testid: string; children: React.ReactNode }) {
  return (
    <section className="space-y-2" data-testid={testid}>
      <div>
        <h3 className="flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wide text-muted-foreground [&_svg]:size-3.5">
          {icon}
          {title}
        </h3>
        <p className="text-xs text-muted-foreground">{blurb}</p>
      </div>
      {children}
    </section>
  );
}

function useToggle() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: async (f: () => Promise<unknown>) => f(),
    onSettled: () => qc.invalidateQueries({ queryKey: QK }),
  });
}

function Toggle({ label, checked, disabled, title, onChange, testid }: { label: string; checked: boolean; disabled?: boolean; title?: string; onChange: (v: boolean) => void; testid: string }) {
  return (
    <label className="flex items-center gap-1.5 text-xs" title={title}>
      <input type="checkbox" checked={checked} disabled={disabled} onChange={(e) => onChange(e.target.checked)} data-testid={testid} />
      <span className={disabled ? "text-muted-foreground" : ""}>{label}</span>
    </label>
  );
}

function stateBadge(states: ManagedEngine["states"]) {
  if (states.some((s) => s.state === "running")) return <Badge variant="success">running</Badge>;
  if (states.some((s) => s.state === "starting")) return <Badge variant="warning">starting</Badge>;
  if (states.some((s) => s.state === "failed")) return <Badge variant="destructive">failed</Badge>;
  return <Badge variant="outline">stopped</Badge>;
}

function ManagedRow({ m, le }: { m: ManagedEngine; le: LocalEngines }) {
  const t = useToggle();
  const toolKind = m.kinds.find((k) => le.tools[k]);
  return (
    <div className="rounded-md border p-2.5" data-testid="le-row" data-id={m.id}>
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium">{m.title}</span>
        {m.kinds.map((k) => (
          <Badge key={k} variant="secondary">
            {KIND_LABELS[k] ?? k}
          </Badge>
        ))}
        {stateBadge(m.states)}
        <span className="text-xs text-muted-foreground">{m.cards.join(", ")}</span>
      </div>
      <div className="mt-1 text-xs text-muted-foreground">{m.models.length ? m.models.join(", ") : "No models yet"}</div>
      <div className="mt-2 flex flex-wrap gap-4">
        <Toggle
          label="Expose on Migo Bridge"
          checked={m.shared}
          title={le.bridgeMode ? undefined : "Used while Migo Bridge is on"}
          onChange={(v) => t.mutate(() => localEnginesApi.share({ engines: { [m.id]: v } }))}
          testid="le-share"
        />
        {toolKind && (
          <Toggle label={`Expose as tool (${le.tools[toolKind]})`} checked={m.tool} onChange={(v) => t.mutate(() => localEnginesApi.tools({ exposed: { [m.id]: v } }))} testid="le-tool" />
        )}
      </div>
    </div>
  );
}

function EndpointRow({ e, le, onEdit }: { e: EndpointView; le: LocalEngines; onEdit: () => void }) {
  const t = useToggle();
  const qc = useQueryClient();
  const [confirm, setConfirm] = useState(false);
  const remove = useMutation({ mutationFn: () => localEnginesApi.remove(e.id), onSettled: () => qc.invalidateQueries({ queryKey: QK }) });
  const [findNote, setFindNote] = useState("");
  const find = useMutation({
    mutationFn: () => localEnginesApi.find(e.id),
    onSuccess: (r) => setFindNote(r.ok ? (r.moved ? `Found it on port ${r.port}: saved.` : "Still on the same port.") : (r.error ?? "Not found.")),
    onError: (err) => setFindNote((err as Error).message),
    onSettled: () => qc.invalidateQueries({ queryKey: QK }),
  });
  const tool = le.tools[e.kind];
  const relayed = !isLocalUrl(e.url);
  return (
    <div className="rounded-md border p-2.5" data-testid="le-row" data-id={e.id}>
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium">{e.title}</span>
        <Badge variant="secondary">{KIND_LABELS[e.kind] ?? e.kind}</Badge>
        <span className="text-xs text-muted-foreground">{API_LABELS[e.api] ?? e.api}</span>
        {e.keySet && <Badge variant="outline">key set</Badge>}
        <span className="ml-auto flex gap-1">
          {e.findBy && (
            <Button size="sm" variant="ghost" onClick={() => find.mutate()} disabled={find.isPending} title={`Look for ${e.findBy.process} on whatever port it listens on now`} data-testid="le-find-again">
              <Search /> Find again
            </Button>
          )}
          <Button size="icon-sm" variant="ghost" aria-label={`Edit ${e.title}`} onClick={onEdit} data-testid="le-edit">
            <Pencil />
          </Button>
          <Button size="icon-sm" variant="ghost" aria-label={`Remove ${e.title}`} onClick={() => setConfirm(true)} data-testid="le-remove">
            <Trash2 />
          </Button>
        </span>
      </div>
      <div className="mt-1 break-all font-mono text-xs text-muted-foreground">{e.url}</div>
      {findNote && (
        <div className="mt-1 text-xs text-muted-foreground" data-testid="le-find-note">
          {findNote}
        </div>
      )}
      <div className="mt-1 text-xs text-muted-foreground">{e.models.length ? e.models.join(", ") : "Engine default"}</div>
      <div className="mt-2 flex flex-wrap gap-4">
        {e.group !== "cloud" && (
          <Toggle
            label={relayed ? "Expose on Migo Bridge (relayed through this PC)" : "Expose on Migo Bridge"}
            checked={e.shared}
            disabled
            title="Migo Bridge offers unmanaged engines from a later release; the choice is kept until then."
            onChange={(v) => t.mutate(() => localEnginesApi.share({ endpoints: { [e.id]: v } }))}
            testid="le-share"
          />
        )}
        {tool && <Toggle label={`Expose as tool (${tool})`} checked={e.tool} onChange={(v) => t.mutate(() => localEnginesApi.tools({ exposed: { [e.id]: v } }))} testid="le-tool" />}
      </div>
      <ConfirmDialog
        open={confirm}
        title={`Remove ${e.title}?`}
        body="Its key (if any) is deleted from this machine too."
        confirm="Remove"
        destructive
        onConfirm={() => {
          setConfirm(false);
          remove.mutate();
        }}
        onCancel={() => setConfirm(false)}
      />
    </div>
  );
}

/** Whether the local Sothoth routes these engines now (Local Engines connection). */
function SothothStatus() {
  const q = useQuery({ queryKey: ["local-sothoth"], queryFn: localEnginesApi.sothoth, refetchInterval: 5000, retry: false });
  const line = sothothLine(q.data);
  if (!line.text) return null;
  return (
    <div
      className={cn("rounded-md border p-2 text-xs", line.tone === "ok" ? "border-success/40 bg-success/10" : line.tone === "warn" ? "border-warning/40 bg-warning/10" : "text-muted-foreground")}
      data-testid="local-sothoth-status"
      data-running={q.data?.running ? "yes" : "no"}
    >
      {line.text}
      {(q.data?.notes ?? []).length > 0 && (
        <ul className="mt-1 list-disc pl-4 text-muted-foreground">
          {q.data!.notes!.slice(0, 6).map((n) => (
            <li key={n}>{n}</li>
          ))}
        </ul>
      )}
    </div>
  );
}

function ToolDefaults({ le }: { le: LocalEngines }) {
  const t = useToggle();
  const kinds = (Object.keys(le.tools) as EngineKind[]).filter((k) => le.tools[k]);
  return (
    <section className="space-y-2" data-testid="le-tools">
      <div>
        <h3 className="text-[11px] font-semibold uppercase tracking-wide text-muted-foreground">Agent tools</h3>
        <p className="text-xs text-muted-foreground">
          One tool per kind, through the built-in Sothoth Router: a call prefers the kind's default engine (or your pick in the composer's Engines menu), fails over to another
          exposed engine of the kind, and a model the kind doesn't have is placed as <i>auto</i>. ComfyUI, Wyoming, synth and Stable Audio engines work as well as OpenAI-style ones.
        </p>
      </div>
      <div className="grid gap-2 sm:grid-cols-2">
        {kinds.map((k) => {
          const choices = toolChoices(le, k);
          return (
            <label key={k} className="space-y-1 text-xs">
              <span className="font-mono">{le.tools[k]}</span> <span className="text-muted-foreground">({KIND_LABELS[k]})</span>
              <select
                className={field}
                value={le.defaults[k] ?? ""}
                disabled={choices.length === 0}
                onChange={(e) => t.mutate(() => localEnginesApi.tools({ defaults: { [k]: e.target.value } }))}
                data-testid={`le-default-${k}`}
              >
                {choices.length === 0 && <option value="">No engine exposed as this tool</option>}
                {choices.map((c) => (
                  <option key={c.id} value={c.id}>
                    {c.title}
                  </option>
                ))}
              </select>
            </label>
          );
        })}
      </div>
    </section>
  );
}
