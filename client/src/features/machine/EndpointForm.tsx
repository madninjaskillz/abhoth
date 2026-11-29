// The form for an unmanaged engine or a Cloud provider (Local Engines, Add engine).
import { useMemo, useState } from "react";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Button } from "@/components/ui/button";
import { API_LABELS, CLOUD_PRESETS, KIND_LABELS, idFrom, localEnginesApi, parseModels, type CheckResult, type Endpoint, type EndpointGroup, type EngineKind, type LocalEngines } from "./localEngines";

const field = "h-8 w-full rounded-md border bg-background px-2 text-sm outline-none focus:border-primary disabled:opacity-60";
export const LOCAL_ENGINES_KEY = ["local-engines"];
const QK = LOCAL_ENGINES_KEY;

export function EndpointForm({ le, id, group, onDone, kind: startKind }: { le: LocalEngines; id: string | null; group: EndpointGroup; onDone: () => void; kind?: EngineKind | null }) {
  const qc = useQueryClient();
  const old = id ? le.endpoints.find((e) => e.id === id) : undefined;
  const [title, setTitle] = useState(old?.title ?? (group === "cloud" ? CLOUD_PRESETS[0].title : ""));
  const [kind, setKind] = useState<EngineKind>(old?.kind ?? startKind ?? "llm");
  const [url, setUrl] = useState(old?.url ?? (group === "cloud" ? CLOUD_PRESETS[0].url : ""));
  const [apiStyle, setApi] = useState(old?.api ?? (group === "cloud" ? CLOUD_PRESETS[0].api : startKind ? (le.apis[startKind]?.[0] ?? "openai") : "openai"));
  const [models, setModels] = useState((old?.models ?? []).join("\n"));
  const [engineDefault, setEngineDefault] = useState(old ? old.models.length === 0 : group !== "cloud");
  const [key, setKey] = useState("");
  const [clearKey, setClearKey] = useState(false);
  const [timeout, setTimeoutS] = useState(old?.timeoutSeconds ? String(old.timeoutSeconds) : "");
  const [uncensored, setUncensored] = useState(old?.uncensoredModel ?? "");
  const [checked, setChecked] = useState<CheckResult | null>(null);
  const [error, setError] = useState("");
  const taken = useMemo(() => new Set([...le.endpoints.map((e) => e.id), ...le.managed.map((m) => m.id)]), [le]);
  const apis = le.apis[kind] ?? [];
  const endpoint = (): Endpoint => ({
    title: title.trim(),
    group,
    kind,
    url: url.trim(),
    api: apis.includes(apiStyle) ? apiStyle : apis[0] ?? "",
    models: engineDefault ? [] : parseModels(models),
    timeoutSeconds: timeout.trim() ? Number(timeout) : null,
    uncensoredModel: kind === "image" && uncensored.trim() ? uncensored.trim() : null,
  });
  const keyArg = () => (clearKey ? "" : key.trim() ? key.trim() : undefined);
  const save = useMutation({
    mutationFn: () => localEnginesApi.save(id ?? idFrom(title, taken), endpoint(), le.rev, keyArg()),
    onSuccess: () => {
      qc.invalidateQueries({ queryKey: QK });
      onDone();
    },
    onError: (e) => setError((e as Error).message),
  });
  const check = useMutation({
    mutationFn: () => localEnginesApi.check(endpoint(), id ?? undefined, key.trim() || undefined),
    onSuccess: (r) => setChecked(r),
    onError: (e) => setChecked({ ok: false, error: (e as Error).message }),
  });
  const preset = (p: (typeof CLOUD_PRESETS)[number]) => {
    setTitle(p.title);
    setUrl(p.url);
    setApi(p.api);
  };
  return (
    <form
      className="space-y-2 rounded-md border border-primary/40 bg-accent/30 p-3"
      onSubmit={(ev) => {
        ev.preventDefault();
        setError("");
        save.mutate();
      }}
      data-testid="le-form"
    >
      <div className="text-xs font-medium">{old ? `Edit ${old.title}` : group === "cloud" ? "Add a Cloud provider" : "Add an unmanaged engine"}</div>
      {group === "cloud" && !old && (
        <div className="flex flex-wrap gap-1">
          {CLOUD_PRESETS.map((p) => (
            <Button key={p.title} type="button" size="sm" variant={title === p.title ? "secondary" : "ghost"} onClick={() => preset(p)}>
              {p.title}
            </Button>
          ))}
        </div>
      )}
      <div className="grid gap-2 sm:grid-cols-2">
        <label className="space-y-1 text-xs">
          <span>Name</span>
          <input className={field} value={title} onChange={(e) => setTitle(e.target.value)} placeholder={group === "cloud" ? "Anthropic" : "LM Studio"} data-testid="le-title" />
        </label>
        <label className="space-y-1 text-xs">
          <span>Kind</span>
          <select
            className={field}
            value={kind}
            onChange={(e) => {
              const k = e.target.value as EngineKind;
              setKind(k);
              setApi(le.apis[k]?.[0] ?? "");
            }}
            data-testid="le-kind"
          >
            {le.kinds.map((k) => (
              <option key={k} value={k}>
                {KIND_LABELS[k] ?? k}
              </option>
            ))}
          </select>
        </label>
        <label className="space-y-1 text-xs sm:col-span-2">
          <span>URL</span>
          <input className={field} value={url} onChange={(e) => setUrl(e.target.value)} placeholder={kind === "llm" ? "http://127.0.0.1:1234/v1" : "http://127.0.0.1:8188"} data-testid="le-url" />
        </label>
        <label className="space-y-1 text-xs">
          <span>API</span>
          <select className={field} value={apis.includes(apiStyle) ? apiStyle : apis[0]} onChange={(e) => setApi(e.target.value)} data-testid="le-api">
            {apis.map((a) => (
              <option key={a} value={a}>
                {API_LABELS[a] ?? a}
              </option>
            ))}
          </select>
        </label>
        <label className="space-y-1 text-xs">
          <span>Key {old?.keySet ? "(set; type a new one to replace it)" : group === "cloud" ? "" : "(optional)"}</span>
          <input
            className={field}
            type="password"
            autoComplete="off"
            value={key}
            disabled={clearKey}
            onChange={(e) => setKey(e.target.value)}
            placeholder={old?.keySet ? "••••••••" : ""}
            data-testid="le-key"
          />
          {old?.keySet && (
            <label className="flex items-center gap-1 text-[11px] text-muted-foreground">
              <input type="checkbox" checked={clearKey} onChange={(e) => setClearKey(e.target.checked)} /> Remove the stored key
            </label>
          )}
        </label>
        <div className="space-y-1 text-xs sm:col-span-2">
          <label className="flex items-center gap-1.5">
            <input type="checkbox" checked={engineDefault} onChange={(e) => setEngineDefault(e.target.checked)} data-testid="le-engine-default" />
            Engine default (send whatever model is asked for; no list)
          </label>
          {!engineDefault && (
            <textarea
              className="min-h-[60px] w-full rounded-md border bg-background p-2 font-mono text-xs outline-none focus:border-primary"
              value={models}
              onChange={(e) => setModels(e.target.value)}
              placeholder="One model per line"
              data-testid="le-models"
            />
          )}
        </div>
        <label className="space-y-1 text-xs">
          <span>Timeout (seconds, optional)</span>
          <input className={field} inputMode="numeric" value={timeout} onChange={(e) => setTimeoutS(e.target.value.replace(/[^0-9]/g, ""))} data-testid="le-timeout" />
        </label>
        {kind === "image" && (
          <label className="space-y-1 text-xs">
            <span>Model while /uncensored is on</span>
            <input className={field} value={uncensored} onChange={(e) => setUncensored(e.target.value)} data-testid="le-uncensored" />
          </label>
        )}
      </div>
      {checked && (
        <div className={checked.ok ? "text-xs text-success" : "text-xs text-destructive"} data-testid="le-check-result">
          {checked.ok ? (checked.models?.length ? `Answers. Models: ${checked.models.slice(0, 12).join(", ")}${checked.models.length > 12 ? "…" : ""}` : "Answers.") : `No: ${checked.error}`}
          {checked.ok && !!checked.models?.length && !engineDefault && !models.trim() && (
            <button type="button" className="ml-2 text-primary hover:underline" onClick={() => setModels((checked.models ?? []).join("\n"))}>
              Use these
            </button>
          )}
        </div>
      )}
      {error && <div className="text-xs text-destructive" data-testid="le-error">{error}</div>}
      <div className="flex gap-2">
        <Button type="submit" size="sm" disabled={!url.trim() || save.isPending} data-testid="le-save">
          Save
        </Button>
        <Button type="button" size="sm" variant="outline" disabled={!url.trim() || check.isPending} onClick={() => check.mutate()} data-testid="le-check">
          Check
        </Button>
        <Button type="button" size="sm" variant="ghost" onClick={onDone}>
          Cancel
        </Button>
      </div>
    </form>
  );
}
