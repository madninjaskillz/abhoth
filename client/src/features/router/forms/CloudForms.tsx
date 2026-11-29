// The router inventory's Cloud group (D156): providers in router.toml's `[upstreams.*]` (OpenAI,
// Anthropic, OpenRouter, any OpenAI-compatible API), each routed by the gateway as a card
// `cloud-<id>` with a deployment per listed model. The key goes into a 0600 file on the router
// host (never into router.toml, never shown again); router.toml points `[secrets.<id>-key]` at it.
import { useState } from "react";
import { Cloud, KeyRound, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/misc";
import { routerApi } from "../routerApi";
import type { FormEdit } from "./formModel";
import { Check2, Field, FormDialog, Grid, Select, Text, errText } from "./formKit";
import {
  CLOUD_KINDS, cloudEdits, cloudFormError, cloudFormOf, removeCloudEdits,
  type CloudForm, type CloudProvider, type Inventory,
} from "./inventoryModel";

type Submit = (edits: FormEdit[], done?: () => void) => void;

export function CloudPane({ inv, raw, submit, busy }: { inv: Inventory; raw: Record<string, unknown>; submit: Submit; busy: boolean }) {
  const [editing, setEditing] = useState<CloudProvider | "new" | null>(null);
  const list = inv.cloud ?? [];
  return (
    <div className="space-y-3" data-testid="inv-cloud-pane">
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div>
          <h3 className="text-sm font-semibold">Cloud providers</h3>
          <p className="text-xs text-muted-foreground">
            Paid APIs routed like an engine: each listed model is a model name on this router, placed and failed over as any card's, logged and limited per key.
            A model a card already serves keeps its name; the provider's copy is <span className="font-mono">provider/model</span>.
          </p>
        </div>
        <Button size="sm" variant="outline" onClick={() => setEditing("new")} data-testid="inv-cloud-add"><Plus /> Add provider</Button>
      </div>
      {list.length === 0 && (
        <div className="rounded-md border border-dashed p-4 text-center text-xs text-muted-foreground" data-testid="inv-cloud-empty">
          No Cloud providers. Add OpenAI, Anthropic, OpenRouter or any OpenAI-compatible API with its key and the models to offer.
          <div className="mt-2"><Button size="sm" onClick={() => setEditing("new")} data-testid="inv-cloud-add-empty"><Plus /> Add a Cloud provider</Button></div>
        </div>
      )}
      {list.map((p) => (
        <div key={p.id} className="rounded-md border" data-testid="inv-cloud" data-provider={p.id}>
          <div className="flex flex-wrap items-center gap-2 px-3 py-2">
            <Cloud className="size-4 text-muted-foreground" />
            <div className="min-w-0 flex-1">
              <div className="flex flex-wrap items-center gap-1.5 text-sm font-medium">
                {p.id}
                <Badge variant="secondary">{p.kind === "anthropic" ? "Anthropic" : "OpenAI API"}</Badge>
                {!p.enabled && <Badge variant="secondary">off</Badge>}
                {p.enabled && !p.routed && <span className="text-xs font-normal text-warning">not routed: list a model</span>}
              </div>
              <div className="truncate font-mono text-xs text-muted-foreground">{p.baseUrl}</div>
              <div className="flex flex-wrap items-center gap-1 pt-1 text-xs">
                <span className={p.keySet ? "inline-flex items-center gap-1 text-muted-foreground" : "inline-flex items-center gap-1 text-warning"} data-testid="inv-cloud-key">
                  <KeyRound className="size-3" /> {p.keySet ? "key set" : "no key readable"}
                </span>
                <span className="text-muted-foreground">· card <span className="font-mono">{p.card}</span>{p.concurrency ? ` · ${p.concurrency} at a time` : ""}</span>
              </div>
              {p.models.length > 0 && (
                <div className="flex flex-wrap gap-1 pt-1">
                  {p.models.map((m) => <span key={m} className="rounded bg-muted px-1.5 py-0.5 font-mono text-[11px]">{m}</span>)}
                </div>
              )}
            </div>
            <div className="flex gap-1">
              <Button size="sm" variant="ghost" onClick={() => setEditing(p)} data-testid="inv-cloud-edit">Edit</Button>
              <Button
                size="sm"
                variant="ghost"
                className="text-destructive"
                disabled={busy}
                onClick={() => submit(removeCloudEdits(p), () => void routerApi.removeCloudKey(p.id).catch(() => undefined))}
                data-testid="inv-cloud-remove"
              >
                Remove
              </Button>
            </div>
          </div>
        </div>
      ))}
      {editing && (
        <CloudDialog
          provider={editing === "new" ? undefined : editing}
          taken={Object.keys((raw.upstreams as Record<string, unknown> | undefined) ?? {})}
          busy={busy}
          submit={submit}
          onClose={() => setEditing(null)}
        />
      )}
    </div>
  );
}

function CloudDialog({ provider, taken, busy, submit, onClose }: { provider?: CloudProvider; taken: string[]; busy: boolean; submit: Submit; onClose: () => void }) {
  const [f, setF] = useState<CloudForm>(() => cloudFormOf(provider));
  const [preset, setPreset] = useState(provider ? "" : "openai");
  const [key, setKey] = useState("");
  const [err, setErr] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const set = (k: keyof CloudForm) => (v: string) => setF({ ...f, [k]: v });
  const pick = (id: string) => {
    setPreset(id);
    const p = CLOUD_KINDS.find((x) => x.id === id);
    if (p) setF({ ...f, kind: p.kind, baseUrl: p.baseUrl || f.baseUrl, id: f.id || (id === "other" ? "" : id) });
  };
  const go = async () => {
    const e = cloudFormError(f, taken, !provider, !!key.trim(), !!provider?.keySet);
    if (e) return setErr(e);
    setSaving(true);
    try {
      // the key goes to its own file first (never into router.toml); the review shows the rest
      const file = key.trim() ? (await routerApi.setCloudKey(f.id, key.trim())).file : null;
      submit(cloudEdits(f, file, provider?.keyRef), onClose);
    } catch (x) {
      setErr(errText(x));
    } finally {
      setSaving(false);
    }
  };
  return (
    <FormDialog
      title={provider ? `Cloud provider ${provider.id}` : "Add a Cloud provider"}
      description="Its models become model names on this router. The key is stored on the router host in a file only the router can read, and never shown again."
      onClose={onClose}
      onSubmit={() => void go()}
      busy={busy || saving}
      error={err}
      testid="inv-cloud-dialog"
    >
      <Grid>
        {!provider && (
          <Field label="Provider">
            <Select value={preset} onChange={pick} options={CLOUD_KINDS.map((k) => [k.id, k.label] as [string, string])} testid="inv-cloud-preset" />
          </Field>
        )}
        <Field label="Name" hint="short, lower case: the card is cloud-<name>">
          <Text value={f.id} onChange={set("id")} placeholder="openai" mono testid="inv-cloud-id" disabled={!!provider} />
        </Field>
        <Field label="API">
          <Select value={f.kind} onChange={(v) => setF({ ...f, kind: v as CloudForm["kind"] })} options={[["openai", "OpenAI-compatible"], ["anthropic", "Anthropic (its OpenAI-compatible endpoint)"]]} />
        </Field>
        <Field label="Base URL">
          <Text value={f.baseUrl} onChange={set("baseUrl")} placeholder="https://api.example.com/v1" mono testid="inv-cloud-url" />
        </Field>
        <Field label="API key" hint={provider?.keySet ? "leave blank to keep the stored key" : "stored in a 0600 file on the router host"}>
          <input
            type="password"
            autoComplete="off"
            className="h-8 w-full rounded-md border bg-background px-2 font-mono text-sm outline-none focus:border-primary"
            value={key}
            onChange={(e) => setKey(e.target.value)}
            placeholder={provider?.keySet ? "•••• (kept)" : "paste the key"}
            data-testid="inv-cloud-key-input"
          />
        </Field>
        <Field label="Concurrent requests" hint="blank: 8">
          <Text value={f.concurrency} onChange={set("concurrency")} placeholder="8" mono />
        </Field>
        <Field label="Models" hint="the provider's own ids, one per line" wide>
          <textarea
            className="h-20 w-full resize-y rounded-md border bg-background px-2 py-1 font-mono text-xs outline-none focus:border-primary"
            value={f.models}
            onChange={(e) => setF({ ...f, models: e.target.value })}
            placeholder={"gpt-example\nanother-model"}
            data-testid="inv-cloud-models"
          />
        </Field>
        <Field label="Routing">
          <Check2 checked={f.enabled} onChange={(v) => setF({ ...f, enabled: v })} label="On (route its models)" />
        </Field>
      </Grid>
    </FormDialog>
  );
}
