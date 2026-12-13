// The chat's status strip, above the prompt box: the Lead's mode (switchable where the profile
// picker allows it), the model that answered, and how full the context is. Values come from the
// session's `status` events (orca-core live::LiveStatus), so remote tabs show the server's.
import { useEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type ReactNode } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Check, ChevronDown, Cpu, FoldVertical, Loader2, Users } from "lucide-react";
import { api } from "@/lib/api";
import { useProject, useSession } from "@/store/session";
import { cn } from "@/lib/utils";
import { MODE_HELP, useProfiles } from "@/features/profiles/Profiles";
import { contextView, modeView, modelLock, modelView, type Level, type ModelView } from "./statusModel";
import { choiceNote, pickerGroups, scopeNote, selectable, type PickerRow } from "./modelPicker";
import { useModelPickerRequest } from "./pickerRequest";

const barColour: Record<Level, string> = { ok: "bg-success", warn: "bg-warning", full: "bg-destructive" };
const textColour: Record<Level, string> = { ok: "", warn: "text-warning", full: "text-destructive" };

export function StatusStrip() {
  const { id: pid, remote, readOnly } = useProject();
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
  // The model picker: local and remote tabs alike (a remote tab's goes to its own server).
  const lock = modelLock({ readOnly, engine: status?.engine, started: true });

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
      {model && !lock && <ModelChip pid={pid} view={model} asked={status?.model ?? null} host={remote ?? null} />}
      {model && lock && (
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
          title={`${model.title}\n${lock}`}
        >
          {model.title.split("\n").map((l) => (
            <div key={l}>{l}</div>
          ))}
          <div className="mt-1 text-muted-foreground" data-testid="status-model-lock">
            {lock}
          </div>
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

/**
 * The model, as a control: a tap (or Enter) opens the router's models for this session, grouped
 * by what choosing one does. Choosing asks for it from the next message (POST …/model, as
 * `/model <name>` in the CLI); it is not saved, and nothing is loaded until a message is sent.
 */
function ModelChip({ pid, view, asked, host }: { pid: string; view: ModelView; asked: string | null; host: string | null }) {
  const qc = useQueryClient();
  const [open, setOpen] = useState(false);
  const [saving, setSaving] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const button = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const close = (focus = true) => {
    setOpen(false);
    if (focus) button.current?.focus();
  };
  const ref = useDismiss(open, () => close(false));
  // `/model` typed in the chat opens the list (its rows take the focus when they arrive).
  const requested = useModelPickerRequest((s) => s.asked[pid] ?? 0);
  useEffect(() => {
    if (!requested) return;
    setNote(null);
    setOpen(true);
  }, [requested]);
  // Escape (closed by useDismiss) gives the focus back to the chip, for the keyboard.
  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && setTimeout(() => button.current?.focus());
    document.addEventListener("keydown", onKey, true);
    return () => document.removeEventListener("keydown", onKey, true);
  }, [open]);
  // Read only while open (a cached read-only GET through this server: it loads nothing).
  const models = useQuery({
    queryKey: ["project-models", pid],
    queryFn: () => api.projectModels(pid),
    enabled: open,
    staleTime: 10000,
    retry: false,
  });
  const groups = models.data ? pickerGroups(models.data, asked) : [];
  const rows = selectable(groups);

  // Focus the current model's row (else the first) when the list arrives.
  useEffect(() => {
    if (!open || !rows.length) return;
    const el = list.current;
    if (!el || el.contains(document.activeElement)) return;
    const at = Math.max(0, rows.findIndex((r) => r.current));
    el.querySelectorAll<HTMLButtonElement>("[data-model-row]:not([disabled])")[at]?.focus();
  }, [open, rows.length]); // eslint-disable-line react-hooks/exhaustive-deps

  const pick = async (row: PickerRow | null) => {
    setSaving(row?.id ?? "");
    setError(null);
    try {
      const r = await api.setProjectModel(pid, row?.id ?? null);
      if (!r.ok) {
        setError(r.message ?? "Not changed.");
        return;
      }
      setNote(choiceNote(row ?? undefined));
      close();
      void qc.invalidateQueries({ queryKey: ["project-models", pid] });
    } catch (e) {
      setError((e as { data?: { error?: string; message?: string } }).data?.error ?? (e instanceof Error ? e.message : String(e)));
    } finally {
      setSaving(null);
    }
  };

  /** Arrow keys walk the rows; Home/End jump; Escape closes (useDismiss), Tab leaves. */
  const onKey = (e: ReactKeyboardEvent) => {
    const items = [...(list.current?.querySelectorAll<HTMLButtonElement>("[data-model-row]:not([disabled])") ?? [])];
    if (!items.length) return;
    const i = items.indexOf(document.activeElement as HTMLButtonElement);
    const go = (n: number) => {
      e.preventDefault();
      items[(n + items.length) % items.length]?.focus();
    };
    if (e.key === "ArrowDown") go(i + 1);
    else if (e.key === "ArrowUp") go(i < 0 ? items.length - 1 : i - 1);
    else if (e.key === "Home") go(0);
    else if (e.key === "End") go(items.length - 1);
    else if (e.key === "Tab") close(false);
  };

  const defaultModel = models.data?.chosen ?? null;
  const onDefault = !asked || !defaultModel || asked.toLowerCase() === defaultModel.toLowerCase();
  return (
    <span ref={ref} className="relative flex min-w-0 flex-1">
      <button
        ref={button}
        type="button"
        className={cn(
          "flex min-w-0 max-w-full items-center gap-1 rounded-full border border-border bg-background/40 px-1.5 py-0.5 text-foreground/80 hover:border-primary/50 hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-primary",
          open && "border-primary/50 bg-accent text-foreground",
        )}
        title={open ? undefined : `${view.title}\n${host ? `Click to change the model (on ${host}).` : "Click to change the model."}`}
        aria-label={`Model: ${view.main}. Change model`}
        aria-haspopup="listbox"
        aria-expanded={open}
        onClick={() => {
          setNote(null);
          setOpen((o) => !o);
        }}
        onKeyDown={(e) => {
          if (e.key === "ArrowDown" || e.key === "ArrowUp") {
            e.preventDefault();
            setOpen(true);
          }
        }}
        data-testid="status-model"
      >
        <Cpu className="size-3 shrink-0" aria-hidden />
        <span className="truncate font-mono" data-testid="status-model-text">
          {view.asked && <span className="hidden sm:inline">{view.asked} → </span>}
          {view.main}
        </span>
        <ChevronDown className={cn("size-3 shrink-0 opacity-70 transition-transform", open && "rotate-180")} aria-hidden />
      </button>
      {note && !open && (
        <span className="ml-2 hidden min-w-0 truncate self-center text-[10px] text-warning md:inline" title={note} data-testid="status-model-note">
          {note}
        </span>
      )}
      {open && (
        <div
          ref={list}
          className="absolute bottom-full left-0 z-50 mb-1 flex max-h-[min(70vh,28rem)] w-[22rem] max-w-[calc(100vw-2rem)] flex-col rounded-md border bg-panel text-xs text-foreground shadow-lg"
          role="listbox"
          aria-label="Models"
          onKeyDown={onKey}
          data-testid="status-model-menu"
        >
          <div className="border-b px-2.5 py-1.5">
            <div className="font-medium">Model for this conversation{host && <span className="font-normal text-muted-foreground"> on {host}</span>}</div>
            <div className="text-[11px] leading-snug text-muted-foreground">
              {view.title.split("\n").map((l) => (
                <div key={l}>{l}</div>
              ))}
            </div>
          </div>
          <div className="min-h-0 flex-1 overflow-y-auto p-1">
            {models.isLoading && (
              <div className="flex items-center gap-2 px-2 py-2 text-muted-foreground">
                <Loader2 className="size-3.5 animate-spin" /> Asking the router for its models…
              </div>
            )}
            {models.isError && (
              <div className="px-2 py-2 text-destructive" data-testid="status-model-error">
                The model list: {(models.error as { data?: { error?: string } }).data?.error ?? (models.error as Error).message}
              </div>
            )}
            {groups.map((g) => (
              <div key={g.key} role="group" aria-label={g.title || "auto"} data-testid={`status-model-group-${g.key}`}>
                {g.title && <div className="px-2 pb-0.5 pt-2 text-[10px] font-medium uppercase tracking-wide text-muted-foreground">{g.title}</div>}
                {g.rows.map((r) => (
                  <button
                    key={r.id}
                    type="button"
                    role="option"
                    aria-selected={r.current}
                    aria-disabled={r.disabled || undefined}
                    disabled={r.disabled || saving !== null}
                    data-model-row
                    data-state={r.state}
                    className="flex w-full items-start gap-2 rounded px-2 py-1.5 text-left hover:bg-accent focus-visible:bg-accent focus-visible:outline-none disabled:cursor-not-allowed disabled:opacity-50"
                    onClick={() => (r.current ? close() : void pick(r))}
                    data-testid={`status-model-row-${r.id}`}
                  >
                    <Check className={cn("mt-0.5 size-3.5 shrink-0 text-primary", !r.current && "invisible")} aria-hidden />
                    <span className="min-w-0 flex-1">
                      <span className="flex items-center gap-1.5">
                        <span className={cn("size-1.5 shrink-0 rounded-full", dot[r.state])} aria-hidden />
                        <span className="truncate font-mono">{r.id}</span>
                        {r.isDefault && <span className="rounded bg-muted px-1 text-[10px] text-muted-foreground">default</span>}
                        {r.window && (
                          <span className="ml-auto shrink-0 font-mono text-[10px] text-muted-foreground" title={`Context window ${r.window} tokens (prompt and reply), as the router serves it`}>
                            {r.window}
                          </span>
                        )}
                        {saving === r.id && <Loader2 className="size-3 animate-spin" />}
                      </span>
                      <span className="block text-[11px] leading-snug text-muted-foreground">{r.detail}</span>
                    </span>
                  </button>
                ))}
              </div>
            ))}
          </div>
          <div className="space-y-1 border-t px-2.5 py-1.5 text-[11px] leading-snug text-muted-foreground">
            {!onDefault && defaultModel && (
              <button
                type="button"
                data-model-row
                className="rounded px-1 text-primary hover:underline focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-primary"
                disabled={saving !== null}
                onClick={() => void pick(null)}
                data-testid="status-model-reset"
              >
                Back to the default ({defaultModel})
              </button>
            )}
            <div data-testid="status-model-scope">{scopeNote(defaultModel)}</div>
            {error && <div className="text-destructive">{error}</div>}
          </div>
        </div>
      )}
    </span>
  );
}

const dot: Record<PickerRow["state"], string> = {
  auto: "bg-primary",
  loaded: "bg-success",
  switching: "bg-warning",
  load: "bg-muted-foreground/60",
  fallback: "bg-muted-foreground/60",
  cloud: "bg-sky-400",
  unavailable: "bg-destructive/70",
  unknown: "bg-muted-foreground/40",
};
