import { Component, useEffect, useMemo, useState, type ErrorInfo, type ReactNode } from "react";
import { useQuery } from "@tanstack/react-query";
import { AudioLines, ChevronDown, Download, ImageIcon, LogOut, MessagesSquare, MonitorSmartphone, RefreshCw, ShieldCheck, UserRound, WifiOff, X } from "lucide-react";
import { api } from "@/lib/api";
import { isAdmin } from "@/lib/auth";
import { inAndroidApp } from "@/lib/app";
import { unwatchProject, watchProject } from "@/lib/hub";
import { ProjectContext, useConnection, type ProjectContextValue } from "@/store/session";
import { useWorkspace } from "@/store/workspace";
import { ChatPanel } from "@/features/chat/ChatPanel";
import { SyncedPage, useSyncedWaiting } from "@/features/synced/SyncedPage";
import { Mascot } from "@/components/Mascot";
import { VoicePage } from "./VoicePage";
import { MediaPage } from "./MediaPage";
import { AdminPage } from "./AdminPage";
import { useBackClose, useTab, type Tab } from "./nav";
import { cn } from "@/lib/utils";

const TITLES: Record<Tab, string> = { chat: "Chat", shared: "Shared", voice: "Voice", media: "Media", admin: "Sothoth" };

/**
 * The phone layout (D160): one screen at a time with a bottom bar (Chat, Shared, Voice, Media and,
 * for admins, Sothoth), touch-sized controls, the system bars' safe areas, and Android's back
 * button through the history (nav.ts). Screens stay mounted once shown, so a chat or a recording
 * survives a look at another tab.
 */
export function MobileApp() {
  const [tab, go] = useTab();
  const [seen, setSeen] = useState<Tab[]>([tab]);
  useEffect(() => setSeen((s) => (s.includes(tab) ? s : [...s, tab])), [tab]);
  const info = useQuery({ queryKey: ["info"], queryFn: api.info, staleTime: 60000 });
  const synced = useSyncedWaiting();
  const admin = isAdmin() || !!info.data?.admin;
  const connection = useConnection((s) => s.connection);
  const routerApi = !!info.data?.routerApi;
  const [menu, setMenu] = useState(false);
  const sharedKey = location.hash.startsWith("#shared/") ? decodeURIComponent(location.hash.slice(8)) : null;

  if (connection === "unauthorized") {
    // The key was refused (revoked): the app's proxy has signed out, and "/" is its connect page.
    location.replace("/");
    return null;
  }

  const nav: { id: Tab; label: string; icon: typeof MessagesSquare; badge?: number; on: boolean }[] = [
    { id: "chat", label: "Chat", icon: MessagesSquare, on: true },
    { id: "shared", label: "Shared", icon: MonitorSmartphone, badge: synced.waiting, on: true },
    { id: "voice", label: "Voice", icon: AudioLines, on: routerApi },
    { id: "media", label: "Media", icon: ImageIcon, on: routerApi },
    { id: "admin", label: "Sothoth", icon: ShieldCheck, on: admin },
  ];
  const shown = nav.filter((n) => n.on);

  return (
    <div className="mobile flex h-full flex-col bg-background" data-testid="mobile-app" data-tab={tab}>
      <header className="flex h-14 shrink-0 items-center gap-2 border-b bg-panel px-2" style={{ paddingTop: "var(--sat)", boxSizing: "content-box" }}>
        {tab === "chat" ? <ProjectPicker /> : <h1 className="flex-1 px-2 text-lg font-semibold">{TITLES[tab]}</h1>}
        <button className="inline-flex size-11 items-center justify-center rounded-full active:bg-accent" onClick={() => setMenu(true)} aria-label="Account and app" data-testid="mobile-menu">
          <UserRound className="size-5" />
        </button>
      </header>
      {connection !== "connected" && connection !== "connecting" && <OfflineBanner />}
      <main className="relative min-h-0 flex-1">
        {seen.includes("chat") && (
          <Screen on={tab === "chat"}>
            <ChatScreen />
          </Screen>
        )}
        {seen.includes("shared") && (
          <Screen on={tab === "shared"}>
            <SyncedPage initial={sharedKey} />
          </Screen>
        )}
        {seen.includes("voice") && routerApi && (
          <Screen on={tab === "voice"}>
            <VoicePage />
          </Screen>
        )}
        {seen.includes("media") && routerApi && (
          <Screen on={tab === "media"}>
            <MediaPage />
          </Screen>
        )}
        {seen.includes("admin") && admin && (
          <Screen on={tab === "admin"}>
            <AdminPage />
          </Screen>
        )}
      </main>
      <UpdatePrompt />
      <nav className="flex shrink-0 border-t bg-panel" style={{ paddingBottom: "var(--sab)" }} data-testid="bottom-nav">
        {shown.map((n) => (
          <button
            key={n.id}
            className={cn("relative flex min-h-14 flex-1 flex-col items-center justify-center gap-0.5 text-[11px]", tab === n.id ? "text-primary" : "text-muted-foreground")}
            onClick={() => go(n.id)}
            aria-current={tab === n.id ? "page" : undefined}
            data-testid={`nav-${n.id}`}
          >
            <span className={cn("flex h-7 w-14 items-center justify-center rounded-full", tab === n.id && "bg-primary/15")}>
              <n.icon className="size-5" />
            </span>
            {n.label}
            {!!n.badge && (
              <span className="absolute right-[calc(50%-22px)] top-1.5 min-w-4 rounded-full bg-destructive px-1 text-center text-[10px] font-semibold leading-4 text-white">{n.badge}</span>
            )}
          </button>
        ))}
      </nav>
      {menu && <AppMenu onClose={() => setMenu(false)} />}
    </div>
  );
}

function Screen({ on, children }: { on: boolean; children: ReactNode }) {
  return (
    <div className={cn("absolute inset-0", !on && "hidden")}>
      <ScreenBoundary>{children}</ScreenBoundary>
    </div>
  );
}

/** One screen failing shows its error there; the bar and the other screens go on. */
class ScreenBoundary extends Component<{ children: ReactNode }, { error: Error | null }> {
  state: { error: Error | null } = { error: null };
  static getDerivedStateFromError(error: Error) {
    return { error };
  }
  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error("screen failed", error, info.componentStack);
  }
  render() {
    if (!this.state.error) return this.props.children;
    return (
      <div className="p-6 text-sm" role="alert">
        <div className="mb-2 font-semibold">This screen hit a problem.</div>
        <div className="mb-4 break-words text-muted-foreground">{String(this.state.error.message)}</div>
        <button className="min-h-11 rounded-lg border px-4" onClick={() => this.setState({ error: null })}>Try again</button>
      </div>
    );
  }
}

/** The chat of the project picked at the top (the web UI host's projects). */
function ChatScreen() {
  const projects = useQuery({ queryKey: ["projects"], queryFn: api.projects, refetchInterval: 30000 });
  const list = useMemo(() => projects.data?.projects ?? [], [projects.data]);
  const active = useWorkspace((s) => s.active);
  const setActive = useWorkspace((s) => s.setActive);
  const ensure = useWorkspace((s) => s.ensure);
  useEffect(() => {
    if (!list.length) return;
    for (const p of list) ensure(p.id, p.path);
    if (!active || !list.some((p) => p.id === active)) {
      let remembered: string | null = null;
      try {
        remembered = localStorage.getItem("openorca.activeProject");
      } catch {
        /* private */
      }
      setActive((list.find((p) => p.id === remembered) ?? list.find((p) => p.primary) ?? list[0]).id);
    }
  }, [list, active, ensure, setActive]);
  useEffect(() => {
    if (!active) return;
    watchProject(active);
    try {
      localStorage.setItem("openorca.activeProject", active);
    } catch {
      /* private */
    }
    return () => unwatchProject(active);
  }, [active]);
  const p = list.find((x) => x.id === active);
  if (projects.isLoading) return <div className="p-6 text-sm text-muted-foreground">Loading…</div>;
  if (!p) return <div className="p-6 text-sm text-muted-foreground">No projects on this web UI yet. Add one from a computer.</div>;
  return (
    <ProjectContext.Provider key={p.id} value={{ id: p.id, root: p.path, readOnly: p.readOnly } satisfies ProjectContextValue}>
      <ChatPanel />
    </ProjectContext.Provider>
  );
}

function ProjectPicker() {
  const projects = useQuery({ queryKey: ["projects"], queryFn: api.projects, refetchInterval: 30000 });
  const list = projects.data?.projects ?? [];
  const active = useWorkspace((s) => s.active);
  const setActive = useWorkspace((s) => s.setActive);
  const name = list.find((p) => p.id === active)?.name ?? "Chat";
  return (
    <label className="relative flex min-h-11 min-w-0 flex-1 items-center gap-1 rounded-md px-2 active:bg-accent">
      <span className="truncate text-lg font-semibold">{name}</span>
      {list.length > 1 && <ChevronDown className="size-4 shrink-0 text-muted-foreground" />}
      {list.length > 1 && (
        <select className="absolute inset-0 opacity-0" value={active ?? ""} onChange={(e) => setActive(e.target.value)} aria-label="Project" data-testid="project-picker">
          {list.map((p) => (
            <option key={p.id} value={p.id}>{p.name}</option>
          ))}
        </select>
      )}
    </label>
  );
}

/** A newer signed APK on the latest release (the proxy's /local/update): offered once per start. */
function UpdatePrompt() {
  const [u, setU] = useState<Update | null>(null);
  useEffect(() => {
    if (!inAndroidApp()) return;
    try {
      if (sessionStorage.getItem("abhoth.updateChecked")) return;
      sessionStorage.setItem("abhoth.updateChecked", "1");
    } catch {
      /* private */
    }
    const t = setTimeout(() => {
      fetch("/local/update", { cache: "no-store" })
        .then((r) => (r.ok ? r.json() : null))
        .then((v: Update | null) => v?.newer && v.url && setU(v))
        .catch(() => {});
    }, 3000);
    return () => clearTimeout(t);
  }, []);
  if (!u?.url) return null;
  return (
    <div className="mx-2 mb-2 flex shrink-0 items-center gap-2 rounded-xl border border-primary/40 bg-primary/10 p-2 pl-3 text-sm" data-testid="app-update" role="status">
      <Download className="size-4 shrink-0 text-primary" />
      <span className="flex-1">Abhoth {u.latest} is out.</span>
      <a href={u.url} className="inline-flex min-h-10 items-center rounded-lg bg-primary px-3 font-medium text-primary-foreground">Update</a>
      <button className="inline-flex size-10 items-center justify-center rounded-full active:bg-accent" onClick={() => setU(null)} aria-label="Not now">
        <X className="size-4" />
      </button>
    </div>
  );
}

function OfflineBanner() {
  return (
    <div className="flex shrink-0 items-center gap-2 bg-warning/15 px-3 py-2 text-sm" data-testid="offline-banner" role="status">
      <WifiOff className="size-4 shrink-0" />
      <span className="flex-1">Can't reach the web UI host. Reconnecting…</span>
      <button className="inline-flex min-h-9 items-center gap-1 rounded-md border px-2" onClick={() => location.reload()}>
        <RefreshCw className="size-4" /> Retry
      </button>
    </div>
  );
}

interface LocalState {
  hub?: string;
  username?: string;
  deviceName?: string;
  version?: string;
}
interface Update {
  newer?: boolean;
  latest?: string;
  url?: string;
  error?: string;
}

/** Account and app: who, which host, this phone, the version and its update, sign out. */
function AppMenu({ onClose }: { onClose: () => void }) {
  useBackClose(true, onClose);
  const app = inAndroidApp();
  const local = useQuery({ queryKey: ["local-state"], queryFn: async () => (await (await fetch("/local/state")).json()) as LocalState, enabled: app });
  const info = useQuery({ queryKey: ["info"], queryFn: api.info, staleTime: 60000 });
  const [update, setUpdate] = useState<Update | null>(null);
  const [checking, setChecking] = useState(false);
  const check = async () => {
    setChecking(true);
    try {
      const r = await fetch("/local/update", { cache: "no-store" });
      setUpdate((await r.json()) as Update);
    } catch (e) {
      setUpdate({ error: String(e) });
    } finally {
      setChecking(false);
    }
  };
  const signOut = async () => {
    await fetch("/local/sign-out", { method: "POST" }).catch(() => {});
    location.replace("/");
  };
  const row = "flex min-h-12 w-full items-center gap-3 rounded-lg px-3 text-left text-[15px] active:bg-accent";
  return (
    <div className="fixed inset-0 z-40 flex flex-col justify-end bg-black/50" onClick={onClose} data-testid="app-menu">
      <div className="rounded-t-2xl border-t bg-panel p-3" style={{ paddingBottom: "calc(var(--sab) + 12px)" }} onClick={(e) => e.stopPropagation()}>
        <div className="mb-2 flex items-center gap-3 px-2 py-1">
          <Mascot size={64} glow={false} />
          <div className="min-w-0 flex-1">
            <div className="truncate font-semibold">{info.data?.user ?? local.data?.username ?? "Signed in"}</div>
            <div className="truncate text-xs text-muted-foreground">{local.data?.hub ?? location.host}</div>
            {local.data?.deviceName && <div className="truncate text-xs text-muted-foreground">{local.data.deviceName}</div>}
          </div>
          <button className="inline-flex size-11 items-center justify-center rounded-full active:bg-accent" onClick={onClose} aria-label="Close">
            <X className="size-5" />
          </button>
        </div>
        {app && (
          <>
            <button className={row} onClick={() => void check()} data-testid="check-update">
              <RefreshCw className={cn("size-5", checking && "animate-spin")} />
              <span className="flex-1">Check for updates</span>
              <span className="text-xs text-muted-foreground">v{local.data?.version ?? window.abhothApp?.version}</span>
            </button>
            {update && (
              <div className="px-3 pb-2 text-sm" data-testid="update-result">
                {update.error ? (
                  <span className="text-destructive">{update.error}</span>
                ) : update.newer && update.url ? (
                  <a href={update.url} className="inline-flex min-h-11 items-center gap-2 rounded-lg bg-primary px-4 font-medium text-primary-foreground">
                    <Download className="size-4" /> Download Abhoth {update.latest}
                  </a>
                ) : (
                  <span className="text-muted-foreground">This is the latest version{update.latest ? ` (${update.latest})` : ""}.</span>
                )}
              </div>
            )}
            <button className={cn(row, "text-destructive")} onClick={() => void signOut()} data-testid="sign-out">
              <LogOut className="size-5" /> Sign out of this phone
            </button>
          </>
        )}
        {!app && <div className="px-3 py-2 text-sm text-muted-foreground">The phone layout in a browser (?mobile=0 for the usual one).</div>}
      </div>
    </div>
  );
}

