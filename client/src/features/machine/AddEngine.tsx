// "Add engine" (Local Engines, This Machine): from the engine store (Abhoth installs and runs
// it), one that already runs (a kind, a name and a URL), or the ones found running on this PC.
// Every empty engine list opens this in place.
import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Check, Loader2, Package, Plus, Radar, Server } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Badge } from "@/components/ui/misc";
import { EndpointForm, LOCAL_ENGINES_KEY } from "./EndpointForm";
import { API_LABELS, KIND_LABELS, addEngineTitle, foundOfKind, localEnginesApi, movingPortNote, type EngineKind, type Found } from "./localEngines";

export type AddHow = "choose" | "store" | "unmanaged" | "detect";

/** The three ways to add an engine, as buttons (empty states use this row). */
export function AddEngineButtons({ onPick, compact }: { onPick: (how: Exclude<AddHow, "choose">) => void; compact?: boolean }) {
  return (
    <div className="flex flex-wrap justify-center gap-2" data-testid="add-engine-buttons">
      <Button size="sm" onClick={() => onPick("detect")} data-testid="add-engine-detect">
        <Radar /> Detect running engines
      </Button>
      <Button size="sm" variant="outline" onClick={() => onPick("store")} data-testid="add-engine-store">
        <Package /> {compact ? "Engine store" : "Install from the engine store"}
      </Button>
      <Button size="sm" variant="outline" onClick={() => onPick("unmanaged")} data-testid="add-engine-unmanaged">
        <Plus /> {compact ? "Add by URL" : "Add one that already runs"}
      </Button>
    </div>
  );
}

/** An empty list with its way out: a sentence and the add buttons. */
export function EmptyEngines({ text, onPick, testid }: { text: string; onPick: (how: Exclude<AddHow, "choose">) => void; testid?: string }) {
  return (
    <div className="space-y-3 rounded-md border border-dashed p-4 text-center text-xs text-muted-foreground" data-testid={testid ?? "engines-empty"}>
      <p>{text}</p>
      <AddEngineButtons onPick={onPick} />
    </div>
  );
}

/**
 * The add flow in a dialog. `onStore`: open the engine store (the caller knows where it is).
 * `kind` (a Tools fix button, "Add a speech engine"): every step is for that kind: Detect lists
 * its engines, the form starts on it, the store opens filtered to it.
 */
export function AddEngineDialog({ how, onClose, onStore, kind }: { how: AddHow; onClose: () => void; onStore: (kind?: EngineKind) => void; kind?: EngineKind | null }) {
  const [step, setStep] = useState<AddHow>(how);
  const le = useQuery({ queryKey: LOCAL_ENGINES_KEY, queryFn: localEnginesApi.get });
  const pick = (h: Exclude<AddHow, "choose">) => {
    if (h === "store") {
      onClose();
      onStore(kind ?? undefined);
    } else setStep(h);
  };
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="max-w-2xl" data-testid="add-engine-dialog" data-step={step} data-kind={kind ?? ""}>
        <DialogTitle>
          {step === "detect"
            ? kind
              ? `${KIND_LABELS[kind] ?? kind} engines running on this PC`
              : "Engines running on this PC"
            : step === "unmanaged"
              ? kind
                ? `${addEngineTitle(kind)} that already runs`
                : "Add an engine that already runs"
              : addEngineTitle(kind)}
        </DialogTitle>
        <DialogDescription>
          {step === "detect"
            ? "Looked for well-known engines on this PC (LM Studio, Ollama, llama.cpp, ComfyUI, KoboldCpp, Whisper…) on their usual ports and on any port an engine app listens on (found by its process), and your LLM server setting. Only asked them what they are: nothing was started or stopped."
            : step === "unmanaged"
              ? "Abhoth only sends it requests; it keeps running however you run it now."
              : kind
                ? `For ${(KIND_LABELS[kind] ?? kind).toLowerCase()}: install one Abhoth runs for you, add one that already runs, or let Abhoth find them.`
                : "Install one Abhoth runs for you, add one that already runs, or let Abhoth find them."}
        </DialogDescription>
        <div className="max-h-[65vh] overflow-y-auto">
          {step === "choose" && <AddEngineButtons onPick={pick} />}
          {step === "detect" && <DetectList kind={kind} onUnmanaged={() => setStep("unmanaged")} onStore={() => pick("store")} />}
          {step === "unmanaged" && le.data && <EndpointForm le={le.data} id={null} group="unmanaged" kind={kind} onDone={onClose} />}
          {step === "unmanaged" && le.isLoading && <Loader2 className="size-4 animate-spin" />}
        </div>
      </DialogContent>
    </Dialog>
  );
}

/** Detect: what answers on this PC, each added with one click (Engine default; edit later). */
export function DetectList({ onUnmanaged, onStore, kind }: { onUnmanaged?: () => void; onStore?: () => void; kind?: EngineKind | null }) {
  const qc = useQueryClient();
  const q = useQuery({ queryKey: ["local-engines-detect"], queryFn: localEnginesApi.detect, staleTime: 0, gcTime: 0 });
  const [added, setAdded] = useState<Record<string, boolean>>({});
  const [error, setError] = useState("");
  const [everyKind, setEveryKind] = useState(false);
  const add = useMutation({
    mutationFn: async (fs: Found[]) => {
      for (const f of fs) {
        await localEnginesApi.save(f.id, f.endpoint, "");
        setAdded((a) => ({ ...a, [f.id]: true }));
      }
    },
    onError: (e) => setError((e as Error).message),
    onSettled: () => qc.invalidateQueries({ queryKey: LOCAL_ENGINES_KEY }),
  });
  if (q.isLoading || q.isFetching)
    return (
      <div className="flex items-center gap-2 py-4 text-xs text-muted-foreground" data-testid="detect-looking">
        <Loader2 className="size-3.5 animate-spin" /> Looking on this PC…
      </div>
    );
  if (q.isError) return <div className="py-2 text-xs text-destructive">{(q.error as Error).message}</div>;
  const { shown: found, hidden } = foundOfKind(q.data?.found ?? [], everyKind ? null : kind);
  const left = found.filter((f) => !added[f.id]);
  return (
    <div className="space-y-2" data-testid="detect-list">
      {found.length === 0 && (
        <div className="space-y-3 rounded-md border border-dashed p-4 text-center text-xs text-muted-foreground" data-testid="detect-none">
          <p>
            {hidden > 0 && kind
              ? `No ${(KIND_LABELS[kind] ?? kind).toLowerCase()} engine answered (${hidden} of other kinds did). Start yours and look again, add it by its URL, or install one from the engine store.`
              : `Nothing answered on the usual ports or the ports engine apps listen on (${(q.data?.checked ?? []).join(", ")}). Start your engine and look again, or add it by its URL.`}
          </p>
          <div className="flex flex-wrap justify-center gap-2">
            <Button size="sm" variant="outline" onClick={() => q.refetch()} data-testid="detect-again">
              <Radar /> Look again
            </Button>
            {onUnmanaged && (
              <Button size="sm" variant="outline" onClick={onUnmanaged}>
                <Plus /> Add by URL
              </Button>
            )}
            {onStore && (
              <Button size="sm" variant="outline" onClick={onStore}>
                <Package /> Engine store
              </Button>
            )}
          </div>
        </div>
      )}
      {found.map((f) => (
        <div key={f.id} className="flex flex-wrap items-center gap-2 rounded-md border p-2.5" data-testid="detect-found" data-id={f.id}>
          <Server className="size-4 text-muted-foreground" />
          <span className="font-medium" data-testid="detect-label">{f.label || f.endpoint.title}</span>
          <Badge variant="secondary">{KIND_LABELS[f.endpoint.kind] ?? f.endpoint.kind}</Badge>
          <span className="text-xs text-muted-foreground">{API_LABELS[f.endpoint.api] ?? f.endpoint.api}</span>
          {f.source === "setting" && <Badge variant="outline">from your LLM server setting</Badge>}
          <span className="w-full font-mono text-xs text-muted-foreground sm:w-auto">{f.endpoint.url}</span>
          {f.seenModels.length > 0 && <span className="w-full truncate text-xs text-muted-foreground">{f.seenModels.slice(0, 6).join(", ")}{f.seenModels.length > 6 ? "…" : ""}</span>}
          {movingPortNote(f) && (
            <span className="w-full text-xs text-amber-600 dark:text-amber-400" data-testid="detect-port-may-move">
              {movingPortNote(f)}
            </span>
          )}
          <span className="ml-auto">
            {added[f.id] ? (
              <Badge variant="success">
                <Check className="mr-1 size-3" />
                added
              </Badge>
            ) : (
              <Button size="sm" onClick={() => add.mutate([f])} disabled={add.isPending} data-testid="detect-add">
                Add
              </Button>
            )}
          </span>
        </div>
      ))}
      {left.length > 1 && (
        <Button size="sm" variant="outline" onClick={() => add.mutate(left)} disabled={add.isPending} data-testid="detect-add-all">
          Add all {left.length}
        </Button>
      )}
      {hidden > 0 && (
        <Button size="sm" variant="ghost" onClick={() => setEveryKind(true)} data-testid="detect-every-kind">
          Show the other {hidden} found
        </Button>
      )}
      {found.length > 0 && (
        <Button size="sm" variant="ghost" onClick={() => q.refetch()} data-testid="detect-again">
          <Radar /> Look again
        </Button>
      )}
      {error && <div className="text-xs text-destructive">{error}</div>}
    </div>
  );
}
