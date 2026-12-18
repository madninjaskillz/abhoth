import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { brandName } from "@/lib/brand";
import { MoodBadge, WorkingMascot, useMoods } from "@/components/Mascot";
import { chatMascotMood, lastMood, liveMood, moodLabel, moodReason, turnMoods, workingRow, LONG_TURN_MS, type Mood } from "@/lib/moods";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import {
  AlertTriangle, Brain, Check, ChevronRight, CircleStop, Cloud, Info, Loader2, SendHorizontal, ShieldQuestion, TerminalSquare, Wrench, X,
} from "lucide-react";
import { addLocalNotice, useConnection, useProject, useRemoteLinks, useSession, type ChatItem } from "@/store/session";
import { cancelTurn, resolvePermission, runCommand, sendPrompt, sendPromptWithAttachments } from "@/lib/hub";
import { api } from "@/lib/api";
import { helpText, modelArg, parseInput, type ParsedInput } from "./slashCommands";
import { SlashMenu, useSlashMenu } from "./SlashMenu";
import { useModelPickerRequest } from "./pickerRequest";
import { modelLock } from "./statusModel";
import { AttachmentChips, useAttachments } from "./Attachments";
import { EngineBanner, EnginePicker, useEngineFlow } from "./EnginePicker";
import { MediaEngines, ServedByBadge } from "./MediaEngines";
import { QuestionPrompts } from "./QuestionPrompts";
import { MediaPreviews, useInlineMedia } from "./InlineMedia";
import { FileLink, MediaViewer } from "./FileLink";
import { argPath, asPath, itemMedia, mediaKind, planMedia } from "./media";
import { isShellTool, toolArgsView } from "./toolArgs";
import { rawUrl } from "@/lib/api";
import type { Components } from "react-markdown";
import { Button } from "@/components/ui/button";
import { Badge, Textarea } from "@/components/ui/misc";
import { cn, formatMs } from "@/lib/utils";
import { AgentBars, useViewedAgent } from "@/features/agents/AgentBars";
import { AgentChat } from "@/features/agents/AgentChat";
import { WorkingStatus } from "./WorkingStatus";
import { MicButton } from "@/features/mobile/MicButton";
import { isApp } from "@/lib/app";
import { promptSourceLabel } from "./promptSource";
import { StatusStrip } from "./StatusStrip";
import { ChatMascot } from "./ChatMascot";
import { composerPlaceholder } from "@/lib/chatMascot";

export function ChatPanel() {
  // In the tabs view, a sub-agent's tab shows its own conversation in place of the main chat.
  const viewed = useViewedAgent();
  return (
    <div className="flex h-full min-h-0 flex-col">
      <AgentBars />
      {viewed ? (
        <AgentChat agent={viewed} />
      ) : (
        <>
          <RemoteBanner />
          <Transcript />
          <QuestionPrompts />
          <PermissionPrompts />
          <ComposerOrWatching />
        </>
      )}
      <MediaViewer />
    </div>
  );
}

/** Markdown with file paths (inline code, relative links) as file links. */
const mdComponents: Components = {
  code({ className, children, ...props }) {
    const text = typeof children === "string" ? children : Array.isArray(children) && children.every((c) => typeof c === "string") ? children.join("") : null;
    const path = !className && text && !text.includes("\n") ? asPath(text) : null;
    return (
      <code className={className} {...props}>
        {path ? <FileLink path={path}>{text}</FileLink> : children}
      </code>
    );
  },
  // ![alt](path): a link to the file; the inline preview under the message shows the picture
  // (through the authenticated raw endpoint; a bare relative src would miss it).
  img({ src, alt }) {
    const raw = typeof src === "string" ? src : "";
    const path = raw && !/^[a-z][a-z0-9+.-]*:/i.test(raw) ? asPath(decodeURIComponent(raw)) : null;
    if (path) return <FileLink path={path}>{alt || path}</FileLink>;
    return <a href={raw} target="_blank" rel="noopener noreferrer">{alt || raw}</a>;
  },
  a({ href, children, ...props }) {
    const path = href && !/^[a-z][a-z0-9+.-]*:/i.test(href) && !href.startsWith("#") ? asPath(decodeURIComponent(href)) : null;
    if (path) return <FileLink path={path}>{children}</FileLink>;
    return <a href={href} target="_blank" rel="noopener noreferrer" {...props}>{children}</a>;
  },
};

/** An uploaded attachment's file name without the upload prefix (web-<date>-<time>-<id>-). */
const attachmentName = (p: string) => (p.split("/").pop() ?? p).replace(/^web-\d{8}-\d{6}-[0-9a-f]{6}-/, "");

/** A user message: the attached-files list (as sent from the web UI) becomes links and thumbnails. */
function UserText({ text }: { text: string }) {
  const { id: pid } = useProject();
  const at = text.search(/(^|\n)Attached files[^\n]*:\n/);
  if (at < 0) return <>{text}</>;
  const head = text.slice(0, at).trimEnd();
  const lines = text.slice(at).trim().split("\n").slice(1).map((l) => l.replace(/^- /, ""));
  return (
    <>
      {head}
      <div className={cn("flex flex-wrap gap-1.5", head && "mt-2")}>
        {lines.map((p) => (
          <FileLink key={p} path={p}>
            {mediaKind(p) === "image" ? (
              <img src={rawUrl(pid, p)} alt={attachmentName(p)} className="h-16 max-w-32 rounded border object-cover" />
            ) : (
              <span className="font-mono text-xs">{attachmentName(p)}</span>
            )}
          </FileLink>
        ))}
      </div>
    </>
  );
}

function Transcript() {
  const items = useSession((s) => s.items);
  const busy = useSession((s) => s.busy);
  const working = useLiveMood();
  return (
    <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
      <TranscriptList items={items} busy={busy} empty={<EmptyState />} workingMood={working} />
    </div>
  );
}

/** The working mascot's face (lib/moods.ts liveMood): surprised while you are asked, sleepy on a long turn. */
function useLiveMood(): Mood | null {
  const on = useMoods((s) => s.on);
  const busy = useSession((s) => s.busy);
  const pending = useSession((s) => s.permissions.length + s.questions.length);
  const startedAt = useSession((s) => s.turnStartedAt);
  const [now, setNow] = useState(() => Date.now());
  // One re-render when the turn becomes long; none while it is short or idle.
  useEffect(() => {
    if (!on || !busy || !startedAt) return;
    const left = startedAt + LONG_TURN_MS - Date.now();
    if (left <= 0) return;
    const t = setTimeout(() => setNow(Date.now()), left + 50);
    return () => clearTimeout(t);
  }, [on, busy, startedAt]);
  if (!on) return null;
  return liveMood({ busy, pending, elapsedMs: startedAt ? Math.max(now, Date.now()) - startedAt : 0 });
}

/**
 * Where a prompt came from, when not from here: a session on another server is shared, and a
 * prompt typed in the web UI shows "from the web" in the desktop's tab, and the other way round.
 */
function SourceLabel({ source }: { source: string }) {
  const { remote } = useProject();
  const label = promptSourceLabel(source, !!remote);
  if (!label) return null;
  return <div className="mt-1 text-[10px] uppercase tracking-wide text-muted-foreground" data-testid="prompt-source">{label}</div>;
}

/** A tab connected to a session on another server: say so, and say when its link is down. */
function RemoteBanner() {
  const { id: pid, remote } = useProject();
  const link = useRemoteLinks((s) => s.links[pid]);
  if (!remote) return null;
  const down = link && link.state !== "connected";
  return (
    <div
      className={cn(
        "flex shrink-0 items-center gap-1.5 border-b px-4 py-1 text-[11px]",
        down ? (link.state === "error" ? "bg-destructive/10 text-destructive" : "bg-warning/10 text-warning") : "text-muted-foreground",
      )}
      data-testid="remote-banner"
      data-state={link?.state ?? "connecting"}
    >
      {down && link.state === "connecting" ? <Loader2 className="size-3 animate-spin" /> : <Cloud className="size-3" />}
      <span className="min-w-0 truncate">
        {down
          ? link.text || `Reconnecting to ${remote}…`
          : `A session on ${remote}: everyone connected to it sees this conversation, and prompts from anyone queue in turn.`}
      </span>
    </div>
  );
}

/** A list of chat items as the main chat draws them (also a sub-agent's tab). */
export function TranscriptList({
  items, busy, empty, testId = "transcript", workingMood,
}: {
  items: ChatItem[];
  busy: boolean;
  empty?: ReactNode;
  testId?: string;
  workingMood?: Mood | null;
}) {
  const scroller = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  // Each media file once per turn, outside the collapsible blocks (see planMedia).
  const media = useMemo(() => planMedia(items), [items]);
  // The face at the end of each response (lib/moods.ts), unless moods are off.
  const moodsOn = useMoods((s) => s.on);
  const moods = useMemo(() => (moodsOn ? turnMoods(items) : null), [items, moodsOn]);
  const working = workingRow(busy, items);

  // Follow the stream unless the user scrolled up.
  const onScroll = () => {
    const el = scroller.current;
    if (el) stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
  };
  useLayoutEffect(() => {
    const el = scroller.current;
    if (el && stick.current) el.scrollTop = el.scrollHeight;
  }, [items]);

  return (
    <div ref={scroller} onScroll={onScroll} className="relative z-[1] flex-1 min-h-0 overflow-y-auto px-4 py-4 sm:px-6" data-testid={testId}>
      {items.length === 0 && empty}
      <div className="w-full space-y-3" data-transcript-items>
        {items.map((item) => (
          <Item key={item.key} item={item} media={media.get(item.key)?.join("\n")} mood={moods?.get(item.key)} />
        ))}
        {working.show && (
          <div className="flex items-center gap-3 pt-1 text-xs text-muted-foreground" data-testid="working">
            <span className="relative inline-flex shrink-0 items-center justify-center" style={{ width: working.size, height: working.size }}>
              <WorkingMascot mood={workingMood} size={working.size} />
            </span>{" "}
            {testId === "transcript" ? <WorkingStatus fallback={working.label} /> : working.label}
          </div>
        )}
      </div>
    </div>
  );
}

/** The empty chat's words; the mascot is the one in the input box (ChatMascot). */
function EmptyState() {
  const mode = useSession((s) => s.mode);
  return (
    <div className="mx-auto mt-12 max-w-md text-center text-muted-foreground" data-testid="chat-empty">
      <div className="mb-2 text-lg font-semibold text-foreground">{brandName()}</div>
      <p className="text-sm">
        {mode === "tui"
          ? "This is the same session as the terminal. Prompts typed here or there run in order."
          : mode === "worker"
            ? `This project has its own session (its own ${brandName()} process). Type a prompt below to start.`
            : "Type a prompt below to start."}
      </p>
    </div>
  );
}

/** One transcript item. `media`: the files previewed under it by default (newline separated, so the memo holds). */
const Item = memo(function Item({ item, media, mood }: { item: ChatItem; media?: string; mood?: Mood }) {
  const shown = media ? media.split("\n") : [];
  switch (item.kind) {
    case "user":
      return (
        <div className="flex justify-end">
          <div className="max-w-[85%] rounded-lg rounded-br-sm bg-primary/12 border border-primary/25 px-3 py-2 whitespace-pre-wrap break-words">
            <UserText text={item.text} />
            <SourceLabel source={item.source} />
          </div>
        </div>
      );
    case "assistant":
      return (
        <div className="space-y-2">
          <div className={cn("md", item.streaming && "streaming-caret")} data-testid="assistant-message">
            <ReactMarkdown remarkPlugins={[remarkGfm]} components={mdComponents}>{item.text}</ReactMarkdown>
          </div>
          <MediaPreviews paths={shown} />
        </div>
      );
    case "thinking":
      return <Thinking item={item} />;
    case "tool":
      return <ToolCard item={item} media={shown} />;
    case "system":
      return (
        <ToolResults item={item} />
      );
    case "notice": {
      const Icon = item.level === "error" ? AlertTriangle : item.level === "warning" ? AlertTriangle : Info;
      return (
        <div
          className={cn(
            "flex items-start gap-2 rounded-md border px-3 py-2 text-xs",
            item.level === "error" && "border-destructive/40 bg-destructive/10 text-destructive",
            item.level === "warning" && "border-warning/40 bg-warning/10 text-warning",
            item.level === "info" && "text-muted-foreground",
          )}
        >
          <Icon className="mt-0.5 size-3.5 shrink-0" />
          <span className="whitespace-pre-line">{item.text}</span>
        </div>
      );
    }
    case "turnEnd":
      return (
        <div className="flex items-center gap-2 pt-1 text-[11px] text-muted-foreground" data-testid="turn-end">
          <span className="h-px flex-1 bg-border" />
          {mood && <MoodBadge mood={mood} size={28} title={`Abhoth is ${moodLabel(mood)}: ${moodReason(mood)}`} />}
          <span>
            ✻ {formatMs(item.elapsedMs)}
            {item.tokens > 0 ? ` · ${item.tokens.toLocaleString()} tokens` : ""}
            {item.outcome !== "done" ? ` · ${item.outcome}` : ""}
          </span>
          <span className="h-px flex-1 bg-border" />
        </div>
      );
  }
});

/**
 * Media a collapsible block mentions, drawn inside the block. Callers render this only while the
 * block is expanded, so a collapsed block neither shows nor fetches anything.
 */
function BlockMedia({ item }: { item: ChatItem }) {
  return <MediaPreviews paths={itemMedia(item)} className="px-3 pb-2" />;
}

function Thinking({ item }: { item: Extract<ChatItem, { kind: "thinking" }> }) {
  const [open, setOpen] = useState(false);
  const { text, streaming } = item;
  return (
    <div className="rounded-md border border-dashed text-xs text-muted-foreground" data-testid="thinking">
      <button className="flex w-full items-center gap-1.5 px-3 py-1.5" onClick={() => setOpen(!open)} aria-expanded={open}>
        <ChevronRight className={cn("size-3.5 transition-transform", open && "rotate-90")} />
        <Brain className="size-3.5" />
        <span>{streaming ? "thinking…" : "thought"}</span>
        <span className="ml-auto tabular-nums">{text.length.toLocaleString()} chars</span>
      </button>
      {open && <pre className="max-h-72 overflow-auto whitespace-pre-wrap px-3 pb-2 font-mono">{text}</pre>}
      {open && <BlockMedia item={item} />}
    </div>
  );
}

/** A "tool results" block from the saved history: closed by default, its media only while open. */
function ToolResults({ item }: { item: Extract<ChatItem, { kind: "system" }> }) {
  const [open, setOpen] = useState(false);
  return (
    <details className="rounded-md border bg-panel text-xs" open={open} onToggle={(e) => setOpen(e.currentTarget.open)} data-testid="tool-results">
      <summary className="cursor-pointer px-3 py-1.5 text-muted-foreground">tool results</summary>
      <pre className="max-h-64 overflow-auto whitespace-pre-wrap px-3 pb-2 font-mono">{item.text}</pre>
      {open && <BlockMedia item={item} />}
    </details>
  );
}

function summarizeArgs(name: string, args: string): string {
  try {
    const o = JSON.parse(args);
    const v = o.command ?? o.path ?? o.file_path ?? o.pattern ?? o.query ?? o.url ?? o.task ?? Object.values(o)[0];
    if (typeof v === "string") return v.length > 120 ? v.slice(0, 120) + "…" : v;
  } catch {
    /* not JSON */
  }
  const s = args.replace(/\s+/g, " ").trim();
  return s.length > 120 ? s.slice(0, 120) + "…" : s || name;
}

/**
 * A tool call: closed by default. Open, it shows its arguments, result and the media they mention.
 * Closed, the card shows no media; `media` (the files no answer in the turn shows, see planMedia)
 * is previewed below it instead, outside the card.
 */
function ToolCard({ item, media }: { item: Extract<ChatItem, { kind: "tool" }>; media: string[] }) {
  const [open, setOpen] = useState(false);
  const Icon = isShellTool(item.name) ? TerminalSquare : Wrench;
  const path = argPath(item.args);
  return (
    <div className="space-y-2">
    <div className={cn("rounded-md border bg-panel text-xs", item.isError && "border-destructive/40")} data-testid="tool-card">
      <div className="flex w-full cursor-pointer items-center gap-2 px-3 py-1.5 text-left" onClick={() => setOpen(!open)}>
        <ChevronRight className={cn("size-3.5 shrink-0 text-muted-foreground transition-transform", open && "rotate-90")} />
        <Icon className="size-3.5 shrink-0 text-primary" />
        <button className="font-mono font-semibold" aria-expanded={open}>{item.name}</button>
        <span className="truncate font-mono text-muted-foreground" onClick={(e) => path && e.stopPropagation()}>
          {path ? <FileLink path={path} /> : summarizeArgs(item.name, item.args)}
        </span>
        <span className="ml-auto flex shrink-0 items-center gap-1.5">
          {item.done && <ServedByBadge result={item.result} />}
          {item.elapsedMs != null && <span className="text-muted-foreground tabular-nums">{formatMs(item.elapsedMs)}</span>}
          {!item.done ? (
            <Loader2 className="size-3.5 animate-spin text-muted-foreground" />
          ) : item.isError ? (
            <X className="size-3.5 text-destructive" />
          ) : (
            <Check className="size-3.5 text-success" />
          )}
        </span>
      </div>
      {open && (
        <div className="space-y-2 border-t px-3 py-2">
          {item.args && <ToolArgs name={item.name} args={item.args} />}
          {item.result != null && (
            <pre className={cn("max-h-80 overflow-auto whitespace-pre-wrap break-words font-mono", item.isError && "text-destructive")}>
              {item.result || "(no output)"}
            </pre>
          )}
          <MediaPreviews paths={itemMedia(item)} />
        </div>
      )}
    </div>
    {!open && <MediaPreviews paths={media} />}
    </div>
  );
}

/** A tool call's arguments: a shell command as a script with its other arguments as chips, else indented JSON (toolArgs.ts). */
function ToolArgs({ name, args }: { name: string; args: string }) {
  const v = useMemo(() => toolArgsView(name, args), [name, args]);
  if (v.kind !== "command") {
    return <pre className="max-h-48 overflow-auto whitespace-pre-wrap break-words font-mono text-muted-foreground">{v.text}</pre>;
  }
  return (
    <div className="space-y-1.5">
      <pre className="max-h-48 overflow-auto whitespace-pre-wrap break-words rounded border bg-muted/40 px-2 py-1.5 font-mono" data-testid="tool-command">
        {v.command}
      </pre>
      {v.rest.length > 0 && (
        <div className="flex flex-wrap gap-1.5 text-muted-foreground">
          {v.rest.map(([k, val]) => (
            <span key={k} className="max-w-full truncate rounded border px-1.5 py-0.5 font-mono" title={val}>
              {k}: <span className="text-foreground">{val}</span>
            </span>
          ))}
        </div>
      )}
    </div>
  );
}

export function PermissionPrompts() {
  const { id: pid } = useProject();
  const permissions = useSession((s) => s.permissions);
  if (permissions.length === 0) return null;
  return (
    <div className="border-t bg-warning/5 px-4 py-2 space-y-2 sm:px-6">
      {permissions.map((p) => (
        <div key={p.id} className="flex flex-wrap items-center gap-2 text-sm">
          <ShieldQuestion className="size-4 text-warning" />
          <span>
            Allow <span className="font-mono font-semibold">{p.tool}</span>?
          </span>
          <Badge variant="warning">{p.risk}</Badge>
          <span className="ml-auto flex gap-1.5">
            <Button size="sm" onClick={() => resolvePermission(pid, p.id, "yes")}>Yes</Button>
            <Button size="sm" variant="secondary" onClick={() => resolvePermission(pid, p.id, "all")}>Yes to all</Button>
            <Button size="sm" variant="outline" onClick={() => resolvePermission(pid, p.id, "no")}>No</Button>
          </span>
        </div>
      ))}
    </div>
  );
}

function ComposerOrWatching() {
  const { readOnly } = useProject();
  if (!readOnly) return <Composer />;
  return (
    <div className="border-t px-3 py-2 text-xs text-muted-foreground" data-testid="bench-watching">
      <StatusStrip />
      A bench run: you are watching it. Stop it from the Benchmarks page.
    </div>
  );
}

/** Below this width (px) the input box shows its short placeholder. */
const NARROW_FIELD = 480;

function Composer() {
  const engineFlow = useEngineFlow();
  const busy = useSession((s) => s.busy);
  const queued = useSession((s) => s.queued);
  const connection = useConnection((s) => s.connection);
  const { id: pid, readOnly } = useProject();
  const [text, setText] = useState("");
  const [error, setError] = useState<string | null>(null);
  // A slash command running on the server (/compact takes a model call): what it is doing.
  const [running, setRunning] = useState<string | null>(null);
  const menu = useSlashMenu(text, setText);
  const status = useSession((s) => s.status);
  const openModelPicker = useModelPickerRequest((s) => s.open);
  const [dragging, setDragging] = useState(false);
  const ref = useRef<HTMLTextAreaElement>(null);
  const attachments = useAttachments(pid);
  // A narrow field (a phone) gets the short placeholder: one line, clear of the mascot.
  const [narrow, setNarrow] = useState(false);
  // The mascot in the input box (ChatMascot): the live face while a turn runs, else the last turn's.
  const live = useLiveMood();
  const moodsOn = useMoods((s) => s.on);
  const last = useSession((s) => lastMood(s.items));
  const placeholder = composerPlaceholder(busy, narrow, brandName());

  // The field is as tall as its text (up to a limit): fitted when the text or the
  // placeholder changes, and when the field's width does (its lines break elsewhere; at first the panel has no width at all).
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const fit = () => {
      el.style.height = "auto";
      el.style.height = Math.min(240, el.scrollHeight) + "px";
    };
    fit();
    let width = el.clientWidth;
    setNarrow(width > 0 && width < NARROW_FIELD);
    const ro = new ResizeObserver(() => {
      if (el.clientWidth === width) return;
      width = el.clientWidth;
      setNarrow(width > 0 && width < NARROW_FIELD);
      fit();
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, [text, narrow, busy]);

  /** A slash command: run here or on the server, never sent to the model. */
  const command = async (c: Extract<ParsedInput, { kind: "command" }>) => {
    const done = () => setText("");
    switch (c.command.name) {
      case "help":
        addLocalNotice(pid, "info", helpText());
        return done();
      case "model": {
        // As the chip (StatusStrip): local and remote tabs alike (a remote tab's goes to its server).
        const lock = modelLock({ readOnly, engine: status?.engine, started: !!status });
        if (lock) {
          setError(lock);
          return;
        }
        if (!c.args) {
          openModelPicker(pid);
          return done();
        }
        const model = modelArg(c.args);
        const r = await api.setProjectModel(pid, model);
        if (!r.ok) return setError(r.message ?? "The model was not changed.");
        addLocalNotice(pid, "info", model ? `Model for this conversation: ${model}, from your next message.` : "Back to the default model, from your next message.");
        return done();
      }
      default: {
        setRunning(c.command.name === "compact" ? "Compacting the conversation…" : "Starting a new conversation…");
        try {
          const r = await runCommand(pid, c.command.name, c.args);
          if (!r.ok) return setError(r.message ?? `/${c.command.name} failed.`);
          done();
        } finally {
          setRunning(null);
        }
      }
    }
  };

  const submit = async () => {
    const raw = text.trim();
    if ((!raw && !attachments.ready.length) || connection !== "connected" || attachments.pending || running) return;
    setError(null);
    const parsed = parseInput(raw);
    if (parsed.kind === "command") {
      try {
        await command(parsed);
      } catch (e) {
        const data = (e as { data?: { error?: string; message?: string } }).data;
        setError(data?.error ?? data?.message ?? (e instanceof Error ? e.message : String(e)));
      }
      return;
    }
    const t = parsed.text;
    try {
      const err = attachments.ready.length ? await sendPromptWithAttachments(pid, t, attachments.ready) : await sendPrompt(pid, t);
      if (err) setError(err);
      else {
        setText("");
        attachments.clear();
      }
    } catch (e) {
      setError(String(e));
    }
  };

  return (
    <>
    <EngineBanner flow={engineFlow} />
    <div className="border-t bg-panel/60 px-4 py-3 sm:px-6">
      <div className="w-full">
        <StatusStrip />
        <div
          className={cn(
            "rounded-lg border bg-background px-2 py-1.5 focus-within:ring-1 focus-within:ring-ring",
            dragging && "border-primary ring-1 ring-primary",
          )}
          onDragOver={(e) => {
            if (!e.dataTransfer.types.includes("Files")) return;
            e.preventDefault();
            e.dataTransfer.dropEffect = "copy";
            setDragging(true);
          }}
          onDragLeave={(e) => {
            if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setDragging(false);
          }}
          onDrop={(e) => {
            if (!e.dataTransfer.files.length) return;
            e.preventDefault();
            setDragging(false);
            attachments.add(Array.from(e.dataTransfer.files));
          }}
          data-testid="composer-box"
        >
        <AttachmentChips items={attachments.items} onRemove={attachments.remove} />
        <div className="flex items-end gap-2">
          {/* The field and, behind its text, the mascot at its right end. */}
          <div className="relative min-w-0 flex-1">
          <SlashMenu menu={menu} id={`slash-menu-${pid}`} />
          <ChatMascot field={ref} text={text || placeholder} mood={chatMascotMood({ on: moodsOn, busy, live, last })} />
          <Textarea
            ref={ref}
            rows={1}
            value={text}
            data-testid="composer"
            placeholder={placeholder}
            aria-expanded={menu.open}
            aria-controls={menu.open ? `slash-menu-${pid}` : undefined}
            aria-activedescendant={menu.open ? `slash-menu-${pid}-${menu.items[menu.active]?.name}` : undefined}
            className="relative z-[1] min-h-[36px] resize-none border-0 bg-transparent px-1 py-1.5 shadow-none focus-visible:ring-0"
            onChange={(e) => setText(e.target.value)}
            onPaste={(e) => {
              const files = Array.from(e.clipboardData.files);
              if (!files.length) return; // plain text pastes as usual
              e.preventDefault();
              attachments.add(files);
            }}
            onKeyDown={(e) => {
              if (menu.onKey(e)) return;
              if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
                e.preventDefault();
                void submit();
              }
            }}
          />
          </div>
          {isApp() && (
            <MicButton onText={(t) => setText((old) => (old.trim() ? `${old.trimEnd()} ${t}` : t))} onError={setError} />
          )}
          {busy && (
            <Button size="icon" variant="ghost" title="Stop the current turn" onClick={() => void cancelTurn(pid)}>
              <CircleStop className="text-destructive" />
            </Button>
          )}
          <Button
            size="icon"
            disabled={(!text.trim() && !attachments.ready.length) || attachments.pending || !!running || connection !== "connected"}
            onClick={() => void submit()}
            title={attachments.pending ? "Waiting for uploads…" : "Send"}
            data-testid="send"
          >
            <SendHorizontal />
          </Button>
        </div>
        </div>
        <div className="mt-1.5 flex min-h-4 flex-wrap items-center gap-2 text-[11px] text-muted-foreground">
          <EnginePicker flow={engineFlow} />
          <MediaEngines />
          <InlineMediaToggle />
          <MoodsToggle />
          <UncensoredToggle />
          {running && (
            <span className="inline-flex items-center gap-1 text-primary" data-testid="command-running">
              <Loader2 className="size-3 animate-spin" />
              {running}
            </span>
          )}
          {error && <span className="text-destructive" data-testid="composer-error">{error}</span>}
          {queued > 0 && <span>{queued} queued</span>}
        </div>
      </div>
    </div>
    </>
  );
}

/**
 * The session's /uncensored switch (chat requests to the local server and the image model), as
 * the TUI's "· uncensored" status marker. Flipping it sends the command as a prompt, so it takes
 * its turn behind anything running; the box follows the session's own state.
 */
function UncensoredToggle() {
  const { id: pid } = useProject();
  const on = useSession((s) => s.uncensored);
  const busy = useSession((s) => s.busy);
  const connection = useConnection((s) => s.connection);
  return (
    <label
      className={cn("inline-flex cursor-pointer items-center gap-1", on && "font-medium text-destructive")}
      title={
        "Uncensored for this session: chat requests to the local server and the image model (/uncensored on | off | status)." +
        (busy ? " Changes after the current turn." : "")
      }
    >
      <input
        type="checkbox"
        checked={on}
        disabled={connection !== "connected"}
        onChange={(e) => void sendPrompt(pid, e.target.checked ? "/uncensored on" : "/uncensored off")}
        className="size-3 accent-destructive"
        data-testid="uncensored"
      />
      Uncensored
    </label>
  );
}

/** The mascot's moods at the end of responses (on by default; remembered in this browser). */
function MoodsToggle() {
  const on = useMoods((s) => s.on);
  const set = useMoods((s) => s.set);
  return (
    <label className="inline-flex cursor-pointer items-center gap-1" title="Show Abhoth's mood at the end of each response (happy, sad, cross, surprised…)">
      <input type="checkbox" checked={on} onChange={(e) => set(e.target.checked)} className="size-3 accent-primary" data-testid="moods-toggle" />
      Moods
    </label>
  );
}

/** Show images, audio, video and PDFs the chat mentions inline (on by default; remembered in this browser). */
function InlineMediaToggle() {
  const on = useInlineMedia((s) => s.on);
  const set = useInlineMedia((s) => s.set);
  return (
    <label className="inline-flex cursor-pointer items-center gap-1" title="Show images, audio, video and PDFs the chat mentions inline">
      <input type="checkbox" checked={on} onChange={(e) => set(e.target.checked)} className="size-3 accent-primary" data-testid="inline-media" />
      Inline media
    </label>
  );
}
