// "Send images to": where generate_image and edit_image send their work (imageSendTo.ts has the
// rules), on their entries in Settings → Tools, the one place the image tool's settings are.
import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { AlertTriangle } from "lucide-react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { settingsApi } from "@/lib/api";
import { localEnginesApi, toolChoices } from "@/features/machine/localEngines";
import { engineChoicesKey, getImageTarget, putEnginePreference, useEngineChoices } from "@/features/chat/MediaEngines";
import { statusText } from "@/lib/engineChoices";
import { CUSTOM, ROUTER, changesFor, currentValue, problemText, sendToOptions, type ImageTarget } from "./imageSendTo";

const field = "h-8 rounded-md border bg-background px-2 text-sm outline-none focus:border-primary disabled:opacity-60";
export const imageTargetKey = ["image-target"];
const GROUPS = ["Sothoth Router engines", "Local Engines"] as const;

export function ImageSendTo({ heading = false }: { heading?: boolean }) {
  const qc = useQueryClient();
  const target = useQuery({ queryKey: imageTargetKey, queryFn: getImageTarget, staleTime: 5000 });
  const choices = useEngineChoices(false);
  const le = useQuery({ queryKey: ["local-engines"], queryFn: localEnginesApi.get, retry: false });
  const [url, setUrl] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const refresh = () =>
    Promise.all([
      qc.invalidateQueries({ queryKey: imageTargetKey }),
      qc.invalidateQueries({ queryKey: engineChoicesKey }),
      qc.invalidateQueries({ queryKey: ["settings"] }),
    ]);
  const pick = useMutation({
    mutationFn: async ({ t, value }: { t: ImageTarget; value: string }) => {
      const c = changesFor(t, value);
      if (c.imageGenEnabled !== null) await settingsApi.set(null, "imageGen.enabled", c.imageGenEnabled);
      await putEnginePreference("image", c.preference);
    },
    onSuccess: () => setError(null),
    onError: (e: Error) => setError(e.message),
    onSettled: refresh,
  });
  const saveUrl = useMutation({
    mutationFn: (u: string) => settingsApi.set(null, "imageGen.baseUrl", u.trim()),
    onSuccess: () => {
      setUrl(null);
      setError(null);
    },
    onError: (e: Error) => setError(e.message),
    onSettled: refresh,
  });
  const [key, setKey] = useState("");
  const saveKey = useMutation({
    mutationFn: (k: string) => settingsApi.set(null, "imageGen.apiKey", k.trim()),
    onSuccess: () => {
      setKey("");
      setError(null);
    },
    onError: (e: Error) => setError(e.message),
    onSettled: refresh,
  });
  const t = target.data;
  if (!t) return target.isError ? <div className="text-xs text-destructive">Send images to: {(target.error as Error).message}</div> : null;
  const routerTargets = choices.data?.kinds.find((k) => k.kind === "image")?.choices.map((c) => ({ id: c.id, label: c.label + statusText(c.status) })) ?? [];
  const locals = le.data && !le.data.error ? toolChoices(le.data, "image") : [];
  const options = sendToOptions(t, routerTargets, locals);
  const value = currentValue(t, choices.data?.preferences.image);
  const known = options.some((o) => o.value === value);
  const warn = problemText(t);
  return (
    <div className={cn("space-y-2 text-xs", heading && "rounded-md border p-3")} data-testid="image-send-to" data-send-to={t.sendTo}>
      {heading && <h3 className="text-[11px] font-semibold uppercase tracking-wide text-muted-foreground">Image tool</h3>}
      <label className="flex flex-wrap items-center gap-2">
        <span className="w-40 text-muted-foreground">Send images to</span>
        <select className={field} value={value} disabled={pick.isPending} onChange={(e) => pick.mutate({ t, value: e.target.value })} data-testid="image-send-to-select">
          {options
            .filter((o) => !o.group && o.value !== CUSTOM)
            .map((o) => (
              <option key={o.value} value={o.value}>
                {o.label}
              </option>
            ))}
          {GROUPS.map((g) => {
            const os = options.filter((o) => o.group === g);
            return os.length === 0 ? null : (
              <optgroup key={g} label={g}>
                {os.map((o) => (
                  <option key={o.value} value={o.value}>
                    {o.label}
                  </option>
                ))}
              </optgroup>
            );
          })}
          {options.some((o) => o.value === CUSTOM) && <option value={CUSTOM}>Custom server (URL)</option>}
          {!known && <option value={value}>{value} (not listed)</option>}
        </select>
      </label>
      <p className="text-muted-foreground">
        {t.mode === "router"
          ? "The Sothoth Router serves images with your router key and fails over between its engines. Migo Bridge mode is not needed for this."
          : "To use another image server, add it in Local Engines (Add engine) and turn on Expose as tool; then pick it here."}
      </p>
      {value === CUSTOM && (
        <div className="flex flex-wrap items-center gap-2">
          <span className="w-40 text-muted-foreground">Image server URL</span>
          <input
            className={cn(field, "w-80 max-w-full font-mono")}
            value={url ?? t.custom.url}
            onChange={(e) => setUrl(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && url !== null) saveUrl.mutate(url);
            }}
            placeholder="http://host:port/v1"
            data-testid="image-send-to-url"
          />
          <Button size="sm" variant="outline" disabled={url === null || saveUrl.isPending} onClick={() => url !== null && saveUrl.mutate(url)}>
            Save
          </Button>
          <span className="w-40 text-muted-foreground">Its API key</span>
          <input
            type="password"
            autoComplete="off"
            className={cn(field, "w-80 max-w-full font-mono")}
            value={key}
            onChange={(e) => setKey(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && key) saveKey.mutate(key);
            }}
            placeholder="(unchanged; none if it needs none)"
            data-testid="image-send-to-key"
          />
          <Button size="sm" variant="outline" disabled={!key || saveKey.isPending} onClick={() => saveKey.mutate(key)}>
            Save
          </Button>
        </div>
      )}
      {warn && (
        <div className="flex flex-wrap items-center gap-2 rounded-md border border-warning/40 bg-warning/10 p-2" data-testid="image-send-to-warning">
          <AlertTriangle className="size-4 shrink-0 text-warning" />
          <span className="min-w-0 flex-1 break-all">{warn}</span>
          {t.mode === "router" && (
            <Button size="sm" onClick={() => pick.mutate({ t, value: ROUTER })} disabled={pick.isPending} data-testid="image-use-router">
              Use Sothoth Router instead
            </Button>
          )}
        </div>
      )}
      {error && <div className="text-destructive">{error}</div>}
    </div>
  );
}
