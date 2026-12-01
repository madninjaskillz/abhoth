// The chat's status strip, above the prompt box: the Lead's mode (switchable where the profile
// picker allows it), the model that answered, and how full the context is. Values come from the
// session's `status` events (orca-core live::LiveStatus), so remote tabs show the server's.
import { useEffect, useRef, useState, type ReactNode } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Check, Cpu, FoldVertical, Loader2, Users } from "lucide-react";
import { api } from "@/lib/api";
import { useProject, useSession } from "@/store/session";
import { cn } from "@/lib/utils";
import { MODE_HELP, useProfiles } from "@/features/profiles/Profiles";
import { contextView, modeView, modelView, type Level } from "./statusModel";

const barColour: Record<Level, string> = { ok: "bg-success", warn: "bg-warning", full: "bg-destructive" };
const textColour: Record<Level, string> = { ok: "", warn: "text-warning", full: "text-destructive" };

export function StatusStrip() {
  const { id: pid, remote } = useProject();
  const status = useSession((s) => s.status);
  const busy = useSession((s) => s.busy);
  // The project's chosen profile and mode (local tabs: a remote tab's live on its server).
  const info = useQuery({ queryKey: ["info"], queryFn: api.info, staleTime: 60000, enabled: !remote });
  const profiles = useProfiles(!remote && !!info.data?.profiles);
  const d = remote ? undefined : profiles.data;
  const profileName = d?.available ? d.projects?.[pid] ?? null : null;
  const prof = profileName ? d?.profiles?.[profileName] : null;
  const chosenMode = d?.available ? d.projectModes?.[pid] ?? prof?.defaultMode ?? null : null;

  const ctx = contextView(status);
  const model = modelView(status, prof ? (prof.source === "composed" ? `built: ${prof.title ?? profileName}` : profileName) : null);
  const mode = modeView(status, prof?.bridge ? null : chosenMode);
  if (!ctx && !model && !mode) return null;

  // Switching: as the profile picker allows (not a remote tab, not the TUI's own session, not a bridge).
  const primary = info.data?.primary === pid;
  const canSwitch = !remote && !!d?.available && !!d.profiles && !primary && !prof?.bridge;
  const why = busy ? "Change this when the current turn has finished" : undefined;

  return (
    <div className="mb-1.5 flex min-w-0 items-center gap-1.5 text-[11px] text-muted-foreground" data-testid="status-strip">
      {mode && (
        <ModeChip
          text={mode.text}
          title={mode.title}
          current={d?.projectModes?.[pid] ?? null}
          defaultMode={prof?.defaultMode ?? "auto"}
          modes={d?.allModes ?? ["auto", "hands-on", "orchestrator", "peer"]}
          pid={pid}
          switchable={canSwitch}
          disabledWhy={why}
        />
      )}
      {model && (
        <Pop
          testId="status-model"
          className="min-w-0 flex-1"
          label={
            <>
              <Cpu className="size-3 shrink-0" aria-hidden />
              <span className="truncate font-mono" data-testid="status-model-text">
                {model.asked && <span className="hidden sm:inline">{model.asked} → </span>}
                {model.main}
              </span>
            </>
          }
          title={model.title}
        >
          {model.title.split("\n").map((l) => (
            <div key={l}>{l}</div>
          ))}
        </Pop>
      )}
      {!model && <span className="flex-1" />}
      {ctx && (
        <Pop
          testId="status-context"
          className="shrink-0"
          align="right"
          label={
            <>
              {status && status.compactions > 0 && <FoldVertical className="size-3 shrink-0 text-primary" aria-label="compacted" />}
              <span className="relative h-1.5 w-10 overflow-hidden rounded-full bg-muted sm:w-16" aria-hidden>
                <span className={cn("absolute inset-y-0 left-0 rounded-full", barColour[ctx.level])} style={{ width: `${Math.max(2, ctx.percent)}%` }} />
              </span>
              <span className={cn("tabular-nums", textColour[ctx.level])} data-testid="status-context-text" data-level={ctx.level}>
                {ctx.text}
              </span>
            </>
          }
          title={ctx.details.join("\n")}
        >
          <div className="mb-1 font-medium text-foreground">Context</div>
          {ctx.details.map((l) => (
            <div key={l}>{l}</div>
          ))}
        </Pop>
      )}
    </div>
  );
}

/** Close a popover on a press outside it or Escape. */
function useDismiss(open: boolean, close: () => void) {
  const ref = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    if (!open) return;
    const onPress = (e: PointerEvent) => {
      if (!ref.current?.contains(e.target as Node)) close();
    };
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && close();
    document.addEventListener("pointerdown", onPress, true);
    document.addEventListener("keydown", onKey, true);
    return () => {
      document.removeEventListener("pointerdown", onPress, true);
      document.removeEventListener("keydown", onKey, true);
    };
  }, [open, close]);
  return ref;
}

/** A strip item that shows its details on a tap (phones have no hover) and as a tooltip. */
function Pop({ label, title, children, className, align = "left", testId }: { label: ReactNode; title: string; children: ReactNode; className?: string; align?: "left" | "right"; testId: string }) {
  const [open, setOpen] = useState(false);
  const ref = useDismiss(open, () => setOpen(false));
  return (
    <span ref={ref} className={cn("relative flex min-w-0", className)}>
      <button
        type="button"
        className={cn("flex min-w-0 max-w-full items-center gap-1 rounded px-1 py-0.5 hover:bg-accent hover:text-foreground", open && "bg-accent text-foreground")}
        title={open ? undefined : title}
        onClick={() => setOpen((o) => !o)}
        aria-expanded={open}
        data-testid={testId}
      >
        {label}
      </button>
      {open && (
        <div
          className={cn(
            "absolute bottom-full z-50 mb-1 w-72 max-w-[calc(100vw-2rem)] space-y-0.5 rounded-md border bg-panel p-2 text-[11px] leading-snug text-muted-foreground shadow-lg",
            align === "right" ? "right-0" : "left-0",
          )}
          data-testid={`${testId}-details`}
        >
          {children}
        </div>
      )}
    </span>
  );
}

/** The Lead's mode; a tap opens the project's mode choices (the profile picker's), when it can switch. */
function ModeChip({
  text, title, current, defaultMode, modes, pid, switchable, disabledWhy,
}: {
  text: string;
  title: string;
  current: string | null;
  defaultMode: string;
  modes: string[];
  pid: string;
  switchable: boolean;
  disabledWhy?: string;
}) {
  const qc = useQueryClient();
  const [open, setOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const ref = useDismiss(open, () => setOpen(false));
  const pick = async (m: string | null) => {
    setSaving(true);
    setError(null);
    try {
      const r = await api.setProjectMode(pid, m);
      if (!r.ok) setError(r.message ?? "Not changed.");
      else setOpen(false);
      await qc.invalidateQueries({ queryKey: ["profiles"] });
    } catch (e) {
      setError((e as { data?: { message?: string } }).data?.message ?? (e instanceof Error ? e.message : String(e)));
    } finally {
      setSaving(false);
    }
  };
  const chip = "flex shrink-0 items-center gap-1 rounded-full border border-primary/30 bg-primary/10 px-1.5 py-0.5 font-medium text-primary";
  if (!switchable) {
    return (
      <span className={chip} title={title} data-testid="status-mode">
        <Users className="size-3" aria-hidden />
        <span data-testid="status-mode-text">{text}</span>
      </span>
    );
  }
  return (
    <span ref={ref} className="relative flex shrink-0">
      <button
        type="button"
        className={cn(chip, "hover:bg-primary/20", open && "bg-primary/20")}
        title={open ? undefined : `${title}. Tap to change.`}
        onClick={() => setOpen((o) => !o)}
        aria-haspopup="menu"
        aria-expanded={open}
        data-testid="status-mode"
      >
        <Users className="size-3" aria-hidden />
        <span data-testid="status-mode-text">{text}</span>
      </button>
      {open && (
        <div className="absolute bottom-full left-0 z-50 mb-1 w-64 max-w-[calc(100vw-2rem)] rounded-md border bg-panel p-1 text-xs shadow-lg" role="menu" data-testid="status-mode-menu">
          <div className="px-2 pb-1 pt-0.5 text-[11px] text-muted-foreground">
            Lead mode for this project{disabledWhy ? ` · ${disabledWhy}` : ". The session restarts on the same conversation with the next prompt."}
          </div>
          {[null, ...modes].map((m) => {
            const selected = (m ?? null) === current;
            return (
              <button
                key={m ?? ""}
                type="button"
                role="menuitemradio"
                aria-checked={selected}
                disabled={!!disabledWhy || saving}
                className="flex w-full items-center gap-2 rounded px-2 py-1.5 text-left text-foreground hover:bg-accent disabled:opacity-50"
                onClick={() => void pick(m)}
                data-testid={`status-mode-${m ?? "default"}`}
              >
                <Check className={cn("size-3.5 shrink-0", !selected && "invisible")} />
                {m ?? `default: ${defaultMode}`}
              </button>
            );
          })}
          <div className="px-2 pt-1 text-[10px] leading-snug text-muted-foreground">{MODE_HELP}</div>
          {saving && <Loader2 className="m-2 size-3.5 animate-spin" />}
          {error && <div className="px-2 py-1 text-destructive">{error}</div>}
        </div>
      )}
    </span>
  );
}
