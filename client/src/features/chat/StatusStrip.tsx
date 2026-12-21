// The chat's status strip, above the prompt box: the Lead's mode (switchable on any local tab,
// with or without profiles; otherwise it says why), the model that answered, and how full the
// context is. Values come from the session's `status` events (orca-core live::LiveStatus), so remote tabs show the server's.
import { useEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type ReactNode } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Check, ChevronDown, Cpu, FoldVertical, Info, Loader2, Star, Users } from "lucide-react";
import { api, overridesApi, settingsApi } from "@/lib/api";
import { useProject, useSession } from "@/store/session";
import { cn } from "@/lib/utils";
import { SwitchAllCardsDialog, useProfiles } from "@/features/profiles/Profiles";
import { isAdmin } from "@/lib/auth";
import { MODE_LINES, contextView, modeSwitch, modeView, modelLock, modelView, type Level, type ModelView } from "./statusModel";
import { DEFAULT_KEY, choiceNote, defaultName, defaultPlace, defaultSave, pickerGroups, previewLines, previewText, scopeLabel, scopeNote, selectable, type PickerRow } from "./modelPicker";
import { cardChips, cloudLine, panelRows, panelTitle, phoneSummary, type Dot } from "./cardStrip";
import { useModelPickerRequest } from "./pickerRequest";
import { useRouterModels } from "./useRouterModels";
import { TeamEditor } from "@/features/teams/TeamEditor";
import { TeamSection } from "@/features/teams/TeamSection";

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
  // The project's mode choice: its own endpoint, mapped with or without a profiles API (router mode has none).
  const modeDoc = useQuery({ queryKey: ["project-mode", pid], queryFn: () => api.projectMode(pid), staleTime: 60000, enabled: !remote, retry: false });
  const current = remote ? null : modeDoc.data ? modeDoc.data.mode : d?.available ? d.projectModes?.[pid] ?? null : null;
  const chosenMode = current ?? prof?.defaultMode ?? null;

  const ctx = contextView(status);
  const model = modelView(status, prof ? (prof.source === "composed" ? `built: ${prof.title ?? profileName}` : profileName) : null);
  const mode = modeView(status, prof?.bridge ? null : chosenMode);
  if (!ctx && !model && !mode) return null;

  // Switching: any local tab but a bench run, the server's startup session or a bridge engine.
  const primary = modeDoc.data?.primary ?? info.data?.primary === pid;
  const sw = modeSwitch({ remote: !!remote, readOnly: !!readOnly || !!modeDoc.data?.readOnly, primary, bridge: !!prof?.bridge });
  const why = busy ? "Change this when the current turn has finished" : undefined;
  // The model picker: local and remote tabs alike (a remote tab's goes to its own server).
  const lock = modelLock({ readOnly, engine: status?.engine, started: true });

  return (
    <div className="mb-1.5 flex min-w-0 items-center gap-1.5 text-[11px] text-muted-foreground" data-testid="status-strip">
      {mode && (
        <ModeChip
          text={mode.text}
          title={mode.title}
          current={current}
          defaultMode={prof?.defaultMode ?? "auto"}
          modes={modeDoc.data?.allModes ?? d?.allModes ?? ["auto", "hands-on", "orchestrator", "team", "peer"]}
          pid={pid}
          switchable={sw.switchable}
          notSwitchableWhy={sw.why}
          disabledWhy={why}
        />
      )}
      {model && <CardStrip pid={pid} />}
      {model && !lock && (
        <ModelChip pid={pid} view={model} asked={status?.model ?? null} host={remote ?? null} switchAll={!remote && !!info.data?.profiles && isAdmin()} busy={busy} />
      )}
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
              <span className="relative hidden h-1.5 w-16 overflow-hidden rounded-full bg-muted sm:block" aria-hidden>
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
  text, title, current, defaultMode, modes, pid, switchable, notSwitchableWhy, disabledWhy,
}: {
  text: string;
  title: string;
  current: string | null;
  defaultMode: string;
  modes: string[];
  pid: string;
  switchable: boolean;
  /** Why the chip can't be switched (shown on hover and on a tap, never a dead chip). */
  notSwitchableWhy?: string | null;
  disabledWhy?: string;
}) {
  const qc = useQueryClient();
  const [open, setOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // The team editor (docs/design/TEAMS.md), opened from the menu's Team section: kept here so
  // it stays open when the menu closes.
  const [editing, setEditing] = useState<string | null>(null);
  const ref = useDismiss(open, () => setOpen(false));
  const pick = async (m: string | null) => {
    setSaving(true);
    setError(null);
    try {
      const r = await api.setProjectMode(pid, m);
      if (!r.ok) setError(r.message ?? "Not changed.");
      else setOpen(false);
      await Promise.all([qc.invalidateQueries({ queryKey: ["project-mode", pid] }), qc.invalidateQueries({ queryKey: ["profiles"] })]);
    } catch (e) {
      setError((e as { data?: { message?: string } }).data?.message ?? (e instanceof Error ? e.message : String(e)));
    } finally {
      setSaving(false);
    }
  };
  const chip = "flex shrink-0 items-center gap-1 rounded-full border border-primary/30 bg-primary/10 px-1.5 py-0.5 font-medium text-primary";
  if (!switchable) {
    const why = notSwitchableWhy ?? "The mode can't be changed here.";
    return (
      <Pop
        testId="status-mode"
        className="shrink-0"
        label={
          <span className={chip}>
            <Users className="size-3" aria-hidden />
            <span data-testid="status-mode-text">{text}</span>
          </span>
        }
        title={`${title}\n${why}`}
      >
        <div>{title}</div>
        <div className="mt-1 text-muted-foreground" data-testid="status-mode-why">
          {why}
        </div>
      </Pop>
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
        <div className="absolute bottom-full left-0 z-50 mb-1 max-h-[80vh] w-64 max-w-[calc(100vw-2rem)] overflow-y-auto rounded-md border bg-panel p-1 text-xs shadow-lg" role="menu" data-testid="status-mode-menu">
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
                <Check className={cn("mt-0.5 size-3.5 shrink-0 self-start", !selected && "invisible")} />
                <span className="min-w-0">
                  <span className="block">{m ?? `default: ${defaultMode}`}</span>
                  <span className="block text-[10px] leading-snug text-muted-foreground" data-testid={`status-mode-line-${m ?? "default"}`}>
                    {m ? MODE_LINES[m] ?? "" : `The profile's or config's own (${defaultMode})`}
                  </span>
                </span>
              </button>
            );
          })}
          {saving && <Loader2 className="m-2 size-3.5 animate-spin" />}
          {error && <div className="px-2 py-1 text-destructive">{error}</div>}
          <TeamSection
            pid={pid}
            inTeamMode={(current ?? defaultMode) === "team"}
            onEdit={(id) => {
              setOpen(false);
              setEditing(id);
            }}
          />
        </div>
      )}
      {editing && <TeamEditor pid={pid} teamId={editing} onClose={() => setEditing(null)} onOpenTeam={setEditing} />}
    </span>
  );
}

const dotClass: Record<Dot, string> = {
  serving: "bg-success",
  busy: "bg-warning",
  switching: "animate-pulse bg-primary",
  offline: "bg-destructive",
  service: "border border-muted-foreground/70 bg-transparent",
  off: "bg-muted-foreground/40",
};

const dotWord: Record<Dot, string> = {
  serving: "serving",
  busy: "busy",
  switching: "switching",
  offline: "offline",
  service: "always on",
  off: "nothing loaded",
};

/** The folded strip's one dot: the state that most needs seeing. */
function worst(dots: Dot[]): Dot {
  for (const d of ["offline", "switching", "busy", "serving"] as Dot[]) if (dots.includes(d)) return d;
  return dots[0] ?? "off";
}

function CardDot({ dot }: { dot: Dot }) {
  return <span className={cn("inline-block size-2 shrink-0 rounded-full", dotClass[dot])} role="img" aria-label={dotWord[dot]} />;
}

/**
 * What runs on which card: a chip per card (letter, model and engine, a state dot) on wide
 * screens, folded to "A·B Qwen4" on narrow ones. A tap opens the card panel.
 */
function CardStrip({ pid }: { pid: string }) {
  const models = useRouterModels(pid, true, true);
  const [open, setOpen] = useState(false);
  const ref = useDismiss(open, () => setOpen(false));
  const doc = models.data;
  const chips = doc ? cardChips(doc) : [];
  if (!doc || !chips.length) return null;
  const rows = panelRows(doc);
  const cloud = cloudLine(doc);
  const folded = phoneSummary(doc) ?? chips.map((c) => c.id).join("·");
  const toggle = () => setOpen((o) => !o);
  return (
    <span ref={ref} className="relative flex min-w-0 shrink-0 lg:shrink" data-testid="card-strip">
      <button
        type="button"
        className={cn(
          "flex min-w-0 max-w-[7.5rem] items-center gap-1 rounded-full border border-border bg-background/40 px-1.5 py-0.5 hover:bg-accent hover:text-foreground lg:hidden",
          open && "bg-accent text-foreground",
        )}
        title="What runs on each card"
        aria-label={`Cards: ${folded}. Show the cards`}
        aria-expanded={open}
        onClick={toggle}
        data-testid="card-strip-folded"
      >
        <CardDot dot={worst(chips.filter((c) => c.dot !== "service").map((c) => c.dot))} />
        <span className="truncate">{folded}</span>
        <ChevronDown className="size-3 shrink-0 opacity-70" aria-hidden />
      </button>
      <span className="hidden min-w-0 items-center gap-1 lg:flex">
        {chips.map((c) => (
          <button
            key={c.id}
            type="button"
            className={cn("flex min-w-0 max-w-[12rem] items-center gap-1 rounded px-1 py-0.5 hover:bg-accent hover:text-foreground", open && "bg-accent/60")}
            title={c.title}
            aria-expanded={open}
            onClick={toggle}
            data-testid={`card-chip-${c.id}`}
          >
            <CardDot dot={c.dot} />
            <span className="font-semibold text-foreground">{c.id}</span>
            <span className={cn("truncate", c.dot === "service" && "opacity-70")}>{c.text}</span>
          </button>
        ))}
      </span>
      {open && (
        <div
          className="fixed inset-x-2 bottom-32 z-50 rounded-md border bg-panel p-2 sm:absolute sm:inset-x-auto sm:bottom-full sm:left-0 sm:mb-1 sm:w-[30rem] sm:max-w-[calc(100vw-2rem)] text-[11px] leading-snug text-muted-foreground shadow-lg"
          role="dialog"
          aria-label={panelTitle(doc)}
          data-testid="card-panel"
        >
          <div className="mb-1 text-xs font-medium text-foreground">{panelTitle(doc)}</div>
          <div className="space-y-1">
            {rows.map((r) => (
              <div key={r.id} className="grid grid-cols-[2.6rem_1fr] gap-x-1.5" data-testid={`card-panel-${r.id}`}>
                <span className="flex items-center gap-1 pt-px font-semibold text-foreground">
                  <CardDot dot={r.dot} />
                  {r.id}
                </span>
                <span className="min-w-0">
                  <span className="flex flex-wrap items-baseline gap-x-2">
                    <span className="text-foreground">{r.runs}</span>
                    {r.engine && <span className="font-mono">{r.engine}</span>}
                    {r.lanes && <span>{r.lanes}</span>}
                    {r.context && <span className="font-mono">{r.context}</span>}
                  </span>
                  <span className="block">
                    {r.label} · {r.state}
                    {r.note && <span className="text-warning"> · {r.note}</span>}
                  </span>
                </span>
              </div>
            ))}
          </div>
          {cloud && <div className="mt-1.5 border-t pt-1.5">{cloud}</div>}
          <div className="mt-1.5 border-t pt-1.5 text-[10px]">
            To use another model, choose it in the model list: the router switches a card to it when you send.
          </div>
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
function ModelChip({
  pid, view, asked, host, switchAll, busy,
}: {
  pid: string;
  view: ModelView;
  asked: string | null;
  host: string | null;
  /** Offer "Switch all cards…" (admins, local tabs with the layouts API). */
  switchAll: boolean;
  busy: boolean;
}) {
  const [allCards, setAllCards] = useState(false);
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
  // Read while open (shared with the card strip, which keeps it fresh).
  const models = useRouterModels(pid, open);
  const groups = models.data ? pickerGroups(models.data, asked) : [];
  // Where the default lives: this project's override of lmStudio.models, else the global one.
  const overrides = useQuery({
    queryKey: ["overrides", pid],
    queryFn: () => overridesApi.get(pid),
    enabled: open && !host,
    staleTime: 15000,
    retry: false,
  });
  const place = defaultPlace({ overridden: !!overrides.data?.overrides.some((o) => o.key === DEFAULT_KEY), admin: isAdmin(), remote: !!host });
  const [starring, setStarring] = useState<string | null>(null);
  const [starNote, setStarNote] = useState<string | null>(null);
  const rows = selectable(groups);
  // The switch preview (GET /v1/abhoth/plan through this server): for the "Switch a card" row
  // that has the focus or the pointer, or whose info button was tapped (touch).
  const [peek, setPeek] = useState<string | null>(null);
  useEffect(() => {
    if (!open) setPeek(null);
  }, [open]);
  const plan = useQuery({
    queryKey: ["model-plan", pid, peek],
    queryFn: () => api.projectPlan(pid, peek!),
    enabled: open && !!peek,
    staleTime: 10000,
    retry: false,
  });
  const previewable = (r: PickerRow) => r.state === "load" || r.state === "switching";
  // An opened preview is scrolled into view (the last rows' would open below the fold).
  useEffect(() => {
    if (!peek || !plan.data) return;
    list.current?.querySelector(`#model-preview-${CSS.escape(peek)}`)?.scrollIntoView({ block: "nearest" });
  }, [peek, plan.data]);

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

  /** "Set default": the project's override, or the global default (this session now, config.json for new chats). */
  const makeDefault = async (row: PickerRow) => {
    if (!place.scope) return;
    const plan = defaultSave(row.id, place.scope);
    setStarring(row.id);
    setError(null);
    setStarNote(null);
    try {
      if (plan.via === "override") {
        qc.setQueryData(["overrides", pid], await overridesApi.set(pid, plan.key, plan.value));
      } else {
        const r = await settingsApi.set(pid, plan.key, plan.value);
        if (!r.ok) {
          setError(r.error ?? "Not changed.");
          return;
        }
      }
      setStarNote(`${scopeLabel(place.scope)}: ${row.name}.`);
      void qc.invalidateQueries({ queryKey: ["project-models", pid] });
      void qc.invalidateQueries({ queryKey: ["router-models"] });
      void qc.invalidateQueries({ queryKey: ["settings"] });
      void qc.invalidateQueries({ queryKey: ["overrides", pid] });
    } catch (e) {
      setError((e as { data?: { error?: string } }).data?.error ?? (e instanceof Error ? e.message : String(e)));
    } finally {
      setStarring(null);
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
    <span ref={ref} className="relative flex min-w-[5.5rem] flex-1">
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
          setStarNote(null);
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
          className="fixed inset-x-2 bottom-32 z-50 flex max-h-[70vh] flex-col sm:absolute sm:inset-x-auto sm:bottom-full sm:left-0 sm:mb-1 sm:max-h-[min(70vh,30rem)] sm:w-[26rem] sm:max-w-[calc(100vw-2rem)] rounded-md border bg-panel text-xs text-foreground shadow-lg"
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
                  <div key={r.id} className="flex items-stretch gap-0.5 rounded hover:bg-accent/40" data-testid={`status-model-item-${r.id}`}>
                  <button
                    type="button"
                    role="option"
                    aria-selected={r.current}
                    aria-disabled={r.disabled || undefined}
                    disabled={r.disabled || saving !== null}
                    data-model-row
                    data-state={r.state}
                    className="flex min-w-0 flex-1 items-start gap-2 rounded px-2 py-1.5 text-left hover:bg-accent focus-visible:bg-accent focus-visible:outline-none disabled:cursor-not-allowed disabled:opacity-50"
                    onClick={() => (r.current ? close() : void pick(r))}
                    onFocus={() => previewable(r) && setPeek(r.id)}
                    onMouseEnter={() => previewable(r) && setPeek(r.id)}
                    aria-describedby={peek === r.id ? `model-preview-${r.id}` : undefined}
                    data-testid={`status-model-row-${r.id}`}
                  >
                    <Check className={cn("mt-0.5 size-3.5 shrink-0 text-primary", !r.current && "invisible")} aria-hidden />
                    <span className="min-w-0 flex-1">
                      <span className="flex items-center gap-1.5">
                        <span className={cn("size-1.5 shrink-0 rounded-full", dot[r.state])} aria-hidden />
                        <span className="max-w-[65%] shrink-0 truncate">{r.name}</span>
                        {r.name !== r.id && (
                          <span className="shrink truncate font-mono text-[10px] text-muted-foreground" title={[r.id, ...r.aliases].join(" = ")} data-testid="status-model-row-id">
                            {[r.id, ...r.aliases].join(" = ")}
                          </span>
                        )}
                        {r.name === r.id && r.aliases.length > 0 && (
                          <span className="shrink truncate font-mono text-[10px] text-muted-foreground" data-testid="status-model-row-id">
                            = {r.aliases.join(" = ")}
                          </span>
                        )}
                        {r.isDefault && (
                          <span className="shrink-0 rounded bg-primary/15 px-1 text-[10px] font-medium text-primary" title={scopeLabel(place.scope)} data-testid="status-model-row-default">
                            default
                          </span>
                        )}
                        {r.window && (
                          <span className="ml-auto shrink-0 font-mono text-[10px] text-muted-foreground" title={`Context window ${r.window} tokens (prompt and reply), as the router serves it`}>
                            {r.window}
                          </span>
                        )}
                        {saving === r.id && <Loader2 className="size-3 animate-spin" />}
                      </span>
                      <span className="block text-[11px] leading-snug text-muted-foreground">{r.detail}</span>
                      {peek === r.id && previewable(r) && (
                        <span
                          id={`model-preview-${r.id}`}
                          className="mt-1 block rounded border border-border/60 bg-background/60 px-1.5 py-1 text-[11px] leading-snug text-foreground/80"
                          title={plan.data ? previewText(plan.data) : undefined}
                          data-testid="status-model-preview"
                        >
                          {plan.isLoading && (
                            <span className="flex items-center gap-1 text-muted-foreground">
                              <Loader2 className="size-3 animate-spin" /> Asking the router what this switch does…
                            </span>
                          )}
                          {plan.isError && (
                            <span className="text-muted-foreground">
                              The router can't preview this switch: {planError(plan.error)}
                            </span>
                          )}
                          {plan.data &&
                            previewLines(plan.data).map((l, i) => (
                              <span key={i} className={cn("block", i === 0 && "font-medium text-foreground")}>
                                {i === 0 ? l : `· ${l}`}
                              </span>
                            ))}
                        </span>
                      )}
                    </span>
                  </button>
                  {previewable(r) && (
                    <button
                      type="button"
                      className={cn(
                        "flex w-8 shrink-0 items-center justify-center rounded text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-primary",
                        peek === r.id && "text-primary",
                      )}
                      title={`What switching to ${r.name} does`}
                      aria-label={`What switching to ${r.name} does`}
                      aria-expanded={peek === r.id}
                      onClick={() => setPeek((p) => (p === r.id ? null : r.id))}
                      data-testid={`status-model-preview-${r.id}`}
                    >
                      <Info className="size-3.5" aria-hidden />
                    </button>
                  )}
                  {r.id !== "auto" && g.key !== "other" && (place.canSet || r.isDefault) && (
                    <button
                      type="button"
                      className={cn(
                        "flex w-8 shrink-0 items-center justify-center rounded text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-primary disabled:cursor-default",
                        r.isDefault && "text-primary hover:text-primary",
                      )}
                      title={r.isDefault ? scopeLabel(place.scope) : `Make ${r.name} the ${scopeLabel(place.scope).toLowerCase()}`}
                      aria-label={r.isDefault ? `${r.name} is the default for new chats` : `Set ${r.name} as the default for new chats`}
                      aria-pressed={r.isDefault}
                      disabled={r.isDefault || !place.canSet || starring !== null || saving !== null}
                      onClick={() => void makeDefault(r)}
                      data-testid={`status-model-default-${r.id}`}
                    >
                      {starring === r.id ? <Loader2 className="size-3.5 animate-spin" /> : <Star className={cn("size-3.5", r.isDefault && "fill-current")} aria-hidden />}
                    </button>
                  )}
                  </div>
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
                Back to the default ({defaultName(models.data!, defaultModel)})
              </button>
            )}
            {starNote && (
              <div className="text-success" role="status" data-testid="status-model-default-note">
                {starNote}
              </div>
            )}
            <div data-testid="status-model-scope">{scopeNote(models.data ? defaultName(models.data, defaultModel) : defaultModel, place)}</div>
            {switchAll && (
              <button
                type="button"
                data-model-row
                className="rounded px-1 text-primary hover:underline focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-primary"
                onClick={() => {
                  close(false);
                  setAllCards(true);
                }}
                data-testid="status-model-switch-all"
              >
                Admins: Switch all cards…
              </button>
            )}
            {error && <div className="text-destructive">{error}</div>}
          </div>
        </div>
      )}
      {switchAll && <SwitchAllCardsDialog pid={pid} busy={busy} open={allCards} onClose={() => setAllCards(false)} />}
    </span>
  );
}

/** The router's or this server's words for a failed preview. */
function planError(e: unknown): string {
  const d = (e as { data?: { error?: string | { message?: string } } }).data?.error;
  if (typeof d === "string") return d;
  if (d?.message) return d.message;
  return e instanceof Error ? e.message : String(e);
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
