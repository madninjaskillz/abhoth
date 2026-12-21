import { useEffect, useRef, useState } from "react";
import { Check, Clock, Cpu, History, Loader2, Rows3, Server, PanelsTopLeft, X } from "lucide-react";
import { useQuery } from "@tanstack/react-query";
import { useProject, useSession, type LiveAgent } from "@/store/session";
import { api, type LiveLayout } from "@/lib/api";
import { useProfiles } from "@/features/profiles/Profiles";
import { modelLabel, placeText } from "@/features/agents/modelLabel";
import { agentColor, cn } from "@/lib/utils";
import { Tip, menuRow } from "@/components/ui/misc";
import { ConfirmDialog } from "@/components/ui/dialog";
import { cancelAgent } from "@/lib/hub";
import { MascotThinking } from "@/components/Mascot";
import { buildTabs, canStop, isBusy, openTabs, selectedTab, statusLabel, tabFill, waitingLabel, watchTabs, type AgentTab } from "./agentTabs";
import { useAgentUi } from "./agentStore";
import { sessionModel, tabModel, type TabModel } from "@/lib/modelNames";
import { useModelTitles } from "@/features/chat/useRouterModels";

/**
 * The footer bars of the TUI, as a strip above the chat: the Lead and each helper with slot and
 * model. Or, in the tabs view, one tab per agent: a helper's tab shows its own conversation.
 */
export function AgentBars() {
  const agents = useSession((s) => s.agents);
  const slots = useSession((s) => s.slots);
  const busy = useSession((s) => s.busy);
  const view = useAgentUi((s) => s.view);
  const helpers = agents.filter((a) => !a.isLead);
  const lead = agents.find((a) => a.isLead);
  // The live server layout names the model behind the config's alias until a reply says.
  const info = useQuery({ queryKey: ["info"], queryFn: api.info, staleTime: 60000 });
  const live = useProfiles(!!info.data?.profiles).data?.live ?? null;
  const localModel = lead?.requestedModel ?? null;

  if (view === "tabs") return <AgentTabs agents={agents} busy={busy} />;

  return (
    <div className="border-b bg-panel/60 px-3 py-2 space-y-1.5">
      {lead && (
        <div className="flex items-center gap-2">
          <div className="min-w-0 flex-1">
            <Bar agent={{ ...lead, status: busy ? "running" : lead.status }} live={live} localModel={localModel} />
          </div>
          <ViewToggle />
        </div>
      )}
      {helpers.map((a) => (
        <Bar key={a.id} agent={a} live={live} localModel={localModel} />
      ))}
      {slots && (
        <div className="flex items-center gap-1.5 text-[11px] text-muted-foreground">
          <Server className="size-3" />
          <span>
            slots {slots.leases.length}/{slots.total}
          </span>
          <span className="truncate">
            {slots.leases.map((l) => `${l.slot ?? "?"}·${l.label || l.owner}`).join("  ")}
          </span>
        </div>
      )}
    </div>
  );
}

/** Bars | Tabs, remembered in this browser. */
function ViewToggle() {
  const view = useAgentUi((s) => s.view);
  const setView = useAgentUi((s) => s.setView);
  const opt = (v: "bars" | "tabs", Icon: typeof Rows3, label: string) => (
    <button
      type="button"
      role="radio"
      aria-checked={view === v}
      title={v === "bars" ? "Progress bars" : "One tab per agent: open one to see its conversation"}
      onClick={() => setView(v)}
      className={cn(
        "inline-flex items-center gap-1 px-1.5 py-0.5 text-[11px]",
        view === v ? "bg-primary/15 text-foreground" : "text-muted-foreground hover:text-foreground",
      )}
      data-testid={`agent-view-${v}`}
    >
      <Icon className="size-3" />
      <span className="hidden sm:inline">{label}</span>
    </button>
  );
  return (
    <div role="radiogroup" aria-label="Agent view" className="inline-flex shrink-0 overflow-hidden rounded border">
      {opt("bars", Rows3, "Bars")}
      {opt("tabs", PanelsTopLeft, "Tabs")}
    </div>
  );
}

/** The helper whose tab is open in the tabs view (null: the main chat). */
export function useViewedAgent(): LiveAgent | null {
  const { id: pid } = useProject();
  const view = useAgentUi((s) => s.view);
  const chosen = useAgentUi((s) => s.selected[pid]);
  const agents = useSession((s) => s.agents);
  if (view !== "tabs" || !chosen) return null;
  const id = selectedTab(buildTabs(agents, false), chosen);
  return id ? agents.find((a) => a.id === id) ?? null : null;
}

function AgentTabs({ agents, busy }: { agents: LiveAgent[]; busy: boolean }) {
  const { id: pid } = useProject();
  const chosen = useAgentUi((s) => s.selected[pid]);
  const select = useAgentUi((s) => s.select);
  const closed = useAgentUi((s) => s.closed[pid]);
  const close = useAgentUi((s) => s.close);
  const autoClose = useAgentUi((s) => s.autoClose);
  const engine = useSession((s) => s.engine);
  const status = useSession((s) => s.status);
  const sessionModelId = useSession((s) => s.model);
  const titles = useModelTitles(pid);
  const [confirm, setConfirm] = useState<LiveAgent | null>(null);
  const all = buildTabs(agents, busy, sessionModel(status, sessionModelId));
  const tabs = openTabs(all, closed);
  const current = selectedTab(tabs, chosen);

  // Auto-close: a tab closes when its agent finishes (completed or cancelled; failed ones stay).
  // The one being read stays until the user moves to another tab.
  useEffect(() => {
    const ui = useAgentUi.getState();
    const w = watchTabs(ui.seen[pid] ?? {}, agents, ui.closed[pid] ?? [], ui.autoClose);
    ui.setSeen(pid, w.seen);
    if (w.reopen.length) ui.reopen(pid, w.reopen);
    const open = ui.selected[pid];
    const now = w.close.filter((id) => id !== open);
    if (now.length) ui.close(pid, now);
    if (open && w.close.includes(open)) ui.markCloseOnLeave(pid, open);
  }, [pid, agents, autoClose]);

  const ask = (t: AgentTab) => {
    const a = agents.find((x) => x.id === t.id);
    if (!a) return;
    // Busy and stoppable here: ask first. An external engine's bar (Claude Code, Codex) only closes.
    if (canStop(a) && isBusy(a.status)) setConfirm(a);
    else close(pid, [t.id]);
  };
  const stopAndClose = () => {
    const a = confirm;
    setConfirm(null);
    if (!a) return;
    void cancelAgent(pid, a.id);
    close(pid, [a.id]);
  };

  const closedAgents = (closed ?? []).map((id) => agents.find((a) => a.id === id)).filter((a): a is LiveAgent => !!a && !a.isLead);
  return (
    <div className="flex items-end gap-2 border-b bg-panel/60 pl-2 pr-3 pt-1.5">
      <div role="tablist" aria-label="Agents" className="flex min-w-0 flex-1 gap-0.5 overflow-x-auto [scrollbar-width:thin]" data-testid="agent-tabs">
        {tabs.map((t) => (
          <TabButton
            key={t.id}
            tab={t}
            active={t.isLead ? current === null : current === t.id}
            onClick={() => select(pid, t.isLead ? null : t.id)}
            onClose={t.isLead ? undefined : () => ask(t)}
            external={!t.isLead && agents.find((a) => a.id === t.id)?.type === "progress"}
            engine={engine}
            model={tabModel(t.model, titles)}
          />
        ))}
      </div>
      <div className="flex shrink-0 items-center gap-1.5 pb-1.5">
        <ClosedTabsMenu agents={closedAgents} />
        <ViewToggle />
      </div>
      <ConfirmDialog
        open={!!confirm}
        title={confirm ? `Stop Agent ${confirm.letter}?` : ""}
        body={confirm ? `${agentName(confirm)} is still working. Stop it and close the tab?` : ""}
        confirm="Stop & close"
        destructive
        onConfirm={stopAndClose}
        onCancel={() => setConfirm(null)}
      />
    </div>
  );
}

const agentName = (a: LiveAgent) => (a.label ? `Agent ${a.letter} (${a.label})` : `Agent ${a.letter}`);

function engineName(engine: string) {
  return engine === "codex" ? "Codex" : engine === "claude" ? "Claude Code" : "its engine";
}

function TabButton({
  tab,
  active,
  onClick,
  onClose,
  external,
  engine,
  model,
}: {
  tab: AgentTab;
  active: boolean;
  onClick: () => void;
  onClose?: () => void;
  external?: boolean;
  engine: string;
  /** Its model, shown in brackets after the label (the full name in the tooltip). */
  model?: TabModel | null;
}) {
  const color = agentColor(tab.letter);
  const fill = tabFill(tab, color);
  const ref = useRef<HTMLDivElement>(null);
  // On a phone the strip scrolls: keep the open tab in sight.
  useEffect(() => {
    if (active) ref.current?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  }, [active]);
  const name = tab.isLead ? "Lead" : `Agent ${tab.letter}`;
  const closeTip = external
    ? `Close this tab (it keeps running in ${engineName(engine)}; Abhoth can't stop it)`
    : tab.state === "running" || tab.state === "waiting"
      ? `Close this tab (asks to stop ${name} first)`
      : "Close this tab (the agent stays in Bars and under Closed)";
  return (
    <div
      ref={ref}
      className={cn(
        "group relative flex shrink-0 items-center overflow-hidden rounded-t-md border border-b-0 text-xs",
        active ? "bg-background text-foreground" : "border-transparent text-muted-foreground hover:bg-muted/60 hover:text-foreground",
      )}
      data-testid="agent-tab-wrap"
    >
      {/* Its progress: a faint tint of its colour filling the tab left to right, behind the text. */}
      <span
        aria-hidden
        className="pointer-events-none absolute inset-y-0 left-0 transition-[width,background-color] duration-500 ease-out motion-reduce:transition-none"
        style={{ width: `${fill?.pct ?? 0}%`, background: fill?.background ?? "transparent" }}
        data-testid="agent-tab-fill"
        data-pct={fill?.pct ?? 0}
      />
      <button
        type="button"
        role="tab"
        aria-selected={active}
        onClick={onClick}
        title={`${tab.isLead ? "Lead (main chat)" : tab.label}${model ? ` · ${model.full}` : ""} · ${tab.waiting ?? tab.state}`}
        className={cn("relative flex items-center gap-1.5 py-1 pl-2", onClose ? "pr-1" : "pr-2")}
        data-testid="agent-tab"
        data-agent={tab.id}
        data-state={tab.state}
      >
        <span
          className="inline-flex h-4 min-w-4 items-center justify-center rounded px-0.5 font-mono text-[10px] font-bold text-black"
          style={{ background: color }}
        >
          {tab.letter}
        </span>
        <span className="max-w-[6.5rem] truncate sm:max-w-[9rem]" data-testid="agent-tab-label">
          {tab.label}
        </span>
        {model && (
          <span className="max-w-[5.5rem] shrink-0 truncate text-muted-foreground sm:max-w-[8rem]" data-testid="agent-tab-model">
            ({model.short})
          </span>
        )}
        <TabStatus tab={tab} />
      </button>
      {onClose && (
        // Always drawn (no hover-only reveal), with a finger-sized hit area on touch screens.
        <button
          type="button"
          onClick={onClose}
          title={closeTip}
          aria-label={`Close ${name}'s tab`}
          className="relative mr-0.5 inline-flex size-6 items-center justify-center rounded text-muted-foreground hover:bg-muted hover:text-foreground sm:size-5"
          data-testid="agent-tab-close"
          data-agent={tab.id}
        >
          <X className="size-3" />
        </button>
      )}
      {active && <span className="pointer-events-none absolute inset-x-1 bottom-0 h-0.5 rounded-full" style={{ background: color }} />}
    </div>
  );
}

/** Closed tabs, to open again, and "Close finished agent tabs automatically" (remembered in this browser). */
function ClosedTabsMenu({ agents }: { agents: LiveAgent[] }) {
  const { id: pid } = useProject();
  const reopen = useAgentUi((s) => s.reopen);
  const select = useAgentUi((s) => s.select);
  const autoClose = useAgentUi((s) => s.autoClose);
  const setAutoClose = useAgentUi((s) => s.setAutoClose);
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    if (!open) return;
    const onPress = (e: PointerEvent) => {
      if (!ref.current?.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && setOpen(false);
    document.addEventListener("pointerdown", onPress, true);
    document.addEventListener("keydown", onKey, true);
    return () => {
      document.removeEventListener("pointerdown", onPress, true);
      document.removeEventListener("keydown", onKey, true);
    };
  }, [open]);
  return (
    <span ref={ref} className="relative flex items-center" data-testid="agent-closed-menu">
      <button
        type="button"
        onClick={() => setOpen((o) => !o)}
        aria-haspopup="menu"
        aria-expanded={open}
        title="Closed agent tabs, and closing finished ones automatically"
        className={cn(
          "inline-flex items-center gap-1 rounded border px-1.5 py-0.5 text-[11px] text-muted-foreground hover:text-foreground",
          open && "bg-accent text-foreground",
        )}
        data-testid="agent-closed-button"
      >
        <History className="size-3" />
        <span className="hidden sm:inline">Closed</span>
        {agents.length > 0 && <span className="tabular-nums">{agents.length}</span>}
      </button>
      {open && (
        <div
          className="absolute right-0 top-full z-50 mt-1 flex w-72 max-w-[calc(100vw-1rem)] flex-col gap-0.5 rounded-md border bg-panel p-1 shadow-lg"
          role="menu"
          data-testid="agent-closed-list"
        >
          <div className="px-3 pb-1 pt-1.5 text-[11px] text-muted-foreground">
            {agents.length ? "Closed tabs: open one again." : "No closed tabs."}
          </div>
          {agents.map((a) => (
            <button
              key={a.id}
              type="button"
              role="menuitem"
              className={menuRow}
              onClick={() => {
                reopen(pid, [a.id]);
                select(pid, a.id);
                setOpen(false);
              }}
              data-testid="agent-reopen"
              data-agent={a.id}
            >
              <span
                className="inline-flex h-4 min-w-4 items-center justify-center rounded px-0.5 font-mono text-[10px] font-bold text-black"
                style={{ background: agentColor(a.letter) }}
              >
                {a.letter || "·"}
              </span>
              <span className="min-w-0 flex-1 truncate">{a.label || `Agent ${a.letter}`}</span>
              <span className="text-[11px] text-muted-foreground">{statusLabel(a.status)}</span>
            </button>
          ))}
          <label className="mt-0.5 flex min-h-10 cursor-pointer items-center gap-2 border-t px-3 py-2 text-xs text-foreground">
            <input
              type="checkbox"
              checked={autoClose}
              onChange={(e) => setAutoClose(e.target.checked)}
              className="size-3.5 accent-primary"
              data-testid="agent-auto-close"
            />
            <span>
              Close finished agent tabs automatically
              <span className="block text-[11px] text-muted-foreground">Completed and cancelled ones; failed ones stay open so the error stays visible.</span>
            </span>
          </label>
        </div>
      )}
    </span>
  );
}

function TabStatus({ tab }: { tab: AgentTab }) {
  if (tab.waiting)
    return (
      <span className="font-bold text-[10px] text-warning" aria-label={tab.waiting} data-testid="agent-tab-question">
        ?
      </span>
    );
  switch (tab.state) {
    case "running":
      return tab.pct != null ? (
        <span className="tabular-nums text-[10px] text-foreground">{tab.pct}%</span>
      ) : (
        <Loader2 className="size-3 animate-spin" aria-label="running" />
      );
    case "waiting":
      return <Clock className="size-3" aria-label="waiting" />;
    case "done":
      return <Check className="size-3 text-success" aria-label="done" />;
    case "failed":
      return <X className="size-3 text-destructive" aria-label="failed" />;
    default:
      return null;
  }
}

function Bar({ agent, live, localModel }: { agent: LiveAgent; live: LiveLayout | null; localModel: string | null }) {
  const color = agentColor(agent.letter);
  const running = agent.status === "running" || agent.status === "pending";
  const pct = Math.max(0, Math.min(1, agent.progress ?? (running ? 0 : agent.status === "idle" ? 0 : 1)));
  const waiting = agent.isLead ? null : waitingLabel(agent);
  const detail = waiting ? `${waiting}: ${agent.question}` : agent.activity || agent.note;
  const model = modelLabel(agent, live, localModel);
  return (
    <div className="flex items-center gap-2 text-xs min-w-0" data-testid="agent-bar">
      <span
        className="inline-flex h-5 min-w-5 items-center justify-center rounded px-1 font-mono text-[11px] font-bold text-black"
        style={{ background: color }}
      >
        {agent.letter || "·"}
      </span>
      <span className="font-medium truncate max-w-[9rem]">{agent.label}</span>
      <div className="relative h-1.5 flex-1 min-w-[3rem] overflow-hidden rounded-full bg-muted">
        <div
          className={cn("absolute inset-y-0 left-0 rounded-full transition-[width] duration-500", running && pct === 0 && "animate-pulse w-1/4")}
          style={{ width: running && pct === 0 ? undefined : `${pct * 100}%`, background: color, opacity: running ? 1 : 0.5 }}
        />
      </div>
      {agent.isLead && running && <MascotThinking />}
      {waiting ? (
        <span className="shrink-0 text-right text-warning" data-testid="agent-bar-question" title={agent.question ?? undefined}>
          {waiting}
        </span>
      ) : (
        <span className={cn("w-14 text-right tabular-nums", running ? "text-foreground" : "text-muted-foreground")}>
          {running && agent.progress != null ? `${Math.round(pct * 100)}%` : statusLabel(agent.status)}
        </span>
      )}
      <Tip label={<span>slot {agent.slot ?? "—"} · {model.tip}{detail ? <><br />{detail}</> : null}</span>}>
        <span className="hidden sm:inline-flex items-center gap-1 text-muted-foreground max-w-[14rem] truncate">
          <Cpu className="size-3 shrink-0" />
          <span className="truncate">
            <span data-testid="agent-model" data-source={model.source}>{placeText(model)}</span>
            {model.why === "set for this agent" && <span className="text-[10px]"> · own</span>}
          </span>
        </span>
      </Tip>
    </div>
  );
}
