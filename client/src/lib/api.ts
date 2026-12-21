// REST calls to the server. Auth is the session's HttpOnly cookie, plus its CSRF header on
// state-changing requests.
import type { LoadEstimate, ModelPlan } from "@/features/chat/modelPicker";
import { csrfHeaders, sessionEnded } from "@/lib/auth";
import { connectionPath, type RouterAdminDoc } from "@/features/settings/connection";
import type { OverridesDoc } from "@/features/settings/overridesModel";
import type { ProjectTeamDoc, Team, TeamsDoc } from "@/features/teams/teamsModel";
import type { LauncherDoc } from "./parts";

export class ApiError extends Error {
  constructor(message: string, public status: number) {
    super(message);
  }
}

/** Uploads prompt attachments (multipart) into the project's .orca/attachments folder. */
export async function uploadAttachments(pid: string, files: File[]): Promise<{ name: string; path: string; kind: "image" | "file"; size: number }[]> {
  const form = new FormData();
  files.forEach((f) => form.append("files", f, f.name));
  const res = await fetch(`/api/projects/${encodeURIComponent(pid)}/attachments`, {
    method: "POST",
    credentials: "same-origin",
    headers: csrfHeaders(),
    body: form,
  });
  const text = await res.text();
  let data: unknown;
  try { data = text ? JSON.parse(text) : undefined; } catch { data = undefined; }
  if (!res.ok) {
    if (res.status === 401) sessionEnded();
    throw new ApiError((data as { error?: string } | undefined)?.error || res.statusText, res.status);
  }
  return data as { name: string; path: string; kind: "image" | "file"; size: number }[];
}

/** The URL that serves a project file (images, PDFs, media inline; anything else downloads). */
export function rawUrl(pid: string, path: string, wt?: string | null, download = false): string {
  const qs = new URLSearchParams({ path });
  if (wt) qs.set("wt", wt);
  if (download) qs.set("download", "1");
  return `/api/projects/${encodeURIComponent(pid)}/raw?${qs}`;
}

async function request<T>(method: string, url: string, body?: unknown): Promise<T> {
  const res = await fetch(url, {
    method,
    credentials: "same-origin",
    headers: {
      ...(body === undefined ? {} : { "Content-Type": "application/json" }),
      ...(method === "GET" ? {} : csrfHeaders()),
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await res.text();
  let data: unknown = undefined;
  try {
    data = text ? JSON.parse(text) : undefined;
  } catch {
    data = undefined;
  }
  if (!res.ok) {
    const err = (data as { error?: string } | undefined)?.error || text || res.statusText;
    if (res.status === 401) sessionEnded();
    const e = new ApiError(
      res.status === 401 ? "Signed out." : err,
      res.status,
    );
    (e as ApiError & { data?: unknown }).data = data;
    throw e;
  }
  return data as T;
}

const q = (params: Record<string, string | boolean | null | undefined>) => {
  const parts = Object.entries(params)
    .filter(([, v]) => v !== undefined && v !== null && v !== "")
    .map(([k, v]) => `${k}=${encodeURIComponent(String(v))}`);
  return parts.length ? `?${parts.join("&")}` : "";
};

export interface GitFile {
  path: string;
  origPath?: string | null;
  index: string;
  workTree: string;
  staged: boolean;
  unstaged: boolean;
  untracked: boolean;
  conflicted: boolean;
}

export interface GitStatus {
  isRepo: boolean;
  root?: string | null;
  branch?: string | null;
  upstream?: string | null;
  ahead: number;
  behind: number;
  error?: string | null;
  files: GitFile[];
  /** A merge is in progress (conflicted files are in files, conflicted: true). */
  merging?: boolean;
  mergeBranch?: string | null;
}

export interface GitBranch {
  name: string;
  remote: boolean;
  current: boolean;
  upstream?: string | null;
  head: string;
  subject: string;
  when: string;
  /** Checked out in this worktree folder (local branches). */
  worktree?: string | null;
}

export interface GitBranches {
  current?: string | null;
  detached: boolean;
  local: GitBranch[];
  remote: GitBranch[];
}

export interface GitStash {
  index: number;
  message: string;
  when: string;
}

export interface GitDiff {
  path: string;
  original: string;
  modified: string;
  binary: boolean;
  tooLarge: boolean;
}

/** One /config setting, as the server describes it (a secret's value never comes). */
export interface Setting {
  key: string;
  label: string;
  type: "bool" | "int" | "float" | "text" | "url" | "secret" | "list";
  description: string;
  value: boolean | number | string | string[] | null;
  display: string;
  default: boolean | number | string | string[] | null;
  defaultDisplay: string;
  /** Secrets: whether one is set. */
  set?: boolean | null;
  modified: boolean;
  /** Applies to the running session at once; otherwise to sessions started afterwards. */
  live: boolean;
  dangerous: boolean;
  min?: number | null;
  max?: number | null;
  minExclusive?: boolean;
  blankMeans?: string | null;
  /** The profile that sets this key (project scope: the running session's; server scope: the default profile). */
  profile?: string | null;
  /** Text settings: the only values allowed. */
  choices?: string[] | null;
  /** What it does when the connection is an Abhoth router (D149): shown, hidden, or taken from the router's model metadata. */
  routerMode?: "shown" | "hidden" | "router";
}

export interface SettingsDoc {
  sections: { name: string; settings: Setting[] }[];
  configFile?: string;
  /** Project scope: the profile the running session has; server scope: the default profile, when its keys are known. */
  profile?: string | null;
  /** What lmStudio.baseUrl is (D149). */
  connection?: "server" | "router";
}

/** `GET /.well-known/abhoth-router` (D149): what a router says about itself. */
export interface RouterInfo {
  service: string;
  api: number;
  name: string;
  version: string;
  capabilities: string[];
  auth: { required: boolean; keys: boolean; keyPrefix?: string; keyUrl?: string; keyRequests?: boolean };
  paths: { openai: string; models: string; view?: string; keyRequests?: string };
}

export interface RouterModel {
  id: string;
  contextWindow?: number;
  maxOutputTokens?: number;
  vision?: boolean;
  tools?: boolean;
  reasoning?: boolean;
  effortLevels?: string[];
  engine?: string;
  kind: string;
  status?: string;
  cold?: string;
  /** The cards serving it now (live local models; routers from 0.16.86). */
  serving?: string[];
  sampling?: Record<string, number>;
  /** Other names requests may use for it (an engine's served id), not listed on their own. */
  aliases?: string[];
  /** The catalog's display name (routers from 0.16.89). */
  title?: string;
  /** Would a request from this key be served now (live, cloud, or loaded on request)? */
  canLoad?: boolean;
  /** Why not, in plain words. */
  whyNot?: string;
  /** The card a load would take now (the router picks it when the message comes). */
  loadsOn?: string;
  /** The catalog model on that card that would unload. */
  replaces?: string;
  /** How long loading it should take, learned from past loads (routers from 0.16.93). */
  loadEstimate?: LoadEstimate;
}

/** A card and what runs on it (`GET /v1/abhoth/models` `cards`; for every key from 0.16.89). */
export interface RouterCard {
  id: string;
  /** The engine id (`ninfer-merged`). */
  engine?: string;
  /** The catalog model it runs. */
  model?: string;
  online: boolean;
  server?: string;
  label?: string;
  device?: string;
  memoryGib?: number;
  engineTitle?: string;
  modelTitle?: string;
  /** serving, busy, switching, offline, service (always-on services only), off. */
  state?: string;
  /** Replies running now. */
  busy?: number;
  lanes?: number;
  context?: number;
  heldBy?: string;
  services?: string[];
  serviceKinds?: string[];
  /** The admin's note (admin keys only). */
  note?: string;
}

export interface RouterModelsDoc {
  principal: string;
  models: RouterModel[];
  claude: boolean;
  cards?: RouterCard[];
  rev?: string;
  /** The model this config uses. */
  chosen?: string | null;
}

export interface ConnectionStatus {
  connection: "server" | "router";
  baseUrl: string;
  router: RouterInfo | null;
  error: string | null;
  suggestRouter: boolean;
  /** The configured key's kind (never the key): none, placeholder (lm-studio), abhoth, other. */
  apiKey?: "none" | "placeholder" | "abhoth" | "other";
  /** A key request of this scope waiting for an admin. */
  keyRequest?: KeyRequestView | null;
}

export interface KeyRequestView {
  /** "ABCD-2345": what the admin sees beside the request. */
  code: string;
  expiresIn: number;
  /** Where admins approve it (the router's web UI). */
  keyUrl?: string;
}

/** A key request's state as the panel polls it (the key itself never comes to the page). */
export interface KeyRequestPollResult {
  status: "none" | "pending" | "approved" | "denied" | "expired";
  request?: KeyRequestView | null;
  name?: string;
  claude?: boolean;
  warning?: string;
  interval?: number;
}

export interface DiscoveredRouter {
  name: string;
  url: string;
  baseUrl: string;
  version?: string | null;
  verified: boolean;
  info?: RouterInfo | null;
}

/**
 * The settings' connection panel (admins; D149). Every probe the server makes is a read-only GET with x-abhoth-no-switch.
 * `pid`: a project's running session (the Project scope: changed as /config in its terminal would); null: the server's config.json.
 */
export const connectionApi = {
  status: (pid: string | null) => request<ConnectionStatus>("GET", connectionPath(pid)),
  identify: (url: string) => request<{ url: string; baseUrl: string; router: RouterInfo | null; error: string | null }>("POST", "/api/settings/connection/identify", { url }),
  discover: () => request<{ routers: DiscoveredRouter[]; error?: string }>("GET", "/api/settings/connection/discover"),
  models: (pid: string | null) => request<RouterModelsDoc>("GET", `${connectionPath(pid)}/models`),
  use: (pid: string | null, url: string, model?: string) => request<{ ok: boolean; baseUrl: string; router: RouterInfo }>("POST", `${connectionPath(pid)}/use`, { url, model }),
  /** Save an Abhoth key (abk_…) for the router; never shown back. */
  saveKey: (pid: string | null, key: string) => request<{ ok: boolean }>("POST", `${connectionPath(pid)}/key`, { key }),
  removeKey: (pid: string | null) => request<{ ok: boolean }>("DELETE", `${connectionPath(pid)}/key`),
  /** Ask the router for a key: an admin approves it; the server polls and saves it. */
  requestKey: (pid: string | null) => request<KeyRequestPollResult>("POST", `${connectionPath(pid)}/key-request`),
  pollKey: (pid: string | null) => request<KeyRequestPollResult>("GET", `${connectionPath(pid)}/key-request`),
  forgetKeyRequest: (pid: string | null) => request<{ ok: boolean }>("DELETE", `${connectionPath(pid)}/key-request`),
  /** Is the app's router key an admin's? Then the router's admin pages open here (D151). */
  routerAdmin: () => request<RouterAdminDoc>("GET", "/api/settings/connection/router-admin"),
};

export interface SettingResult {
  ok: boolean;
  key: string;
  old?: string;
  new?: string;
  live?: boolean;
  error?: string;
}

/** A settings change: its result whether it worked or not. */
async function settingOp(url: string, body: unknown): Promise<SettingResult> {
  try {
    return await request<SettingResult>("PUT", url, body);
  } catch (err) {
    const data = (err as { data?: unknown }).data as Partial<SettingResult> | undefined;
    if (data && typeof data.ok === "boolean") return { ok: false, key: data.key ?? "", error: data.error ?? "Refused." };
    throw err;
  }
}

/** The settings page's two scopes: the server's config.json, or one project's running session. */
export const settingsApi = {
  get: (pid: string | null) => request<SettingsDoc>("GET", pid ? `/api/projects/${pid}/settings` : "/api/settings"),
  set: (pid: string | null, key: string, value: unknown, reset = false) =>
    settingOp(pid ? `/api/projects/${pid}/settings` : "/api/settings", { key, value, reset }),
};

/** A project's overrides of the global settings (D157): the "This project" list. */
export const overridesApi = {
  get: (pid: string) => request<OverridesDoc>("GET", `/api/projects/${encodeURIComponent(pid)}/overrides`),
  set: (pid: string, key: string, value: unknown) =>
    request<OverridesDoc>("PUT", `/api/projects/${encodeURIComponent(pid)}/overrides/${encodeURIComponent(key)}`, { value }),
  reset: (pid: string, key: string) => request<OverridesDoc>("DELETE", `/api/projects/${encodeURIComponent(pid)}/overrides/${encodeURIComponent(key)}`),
};

/** Teams (docs/design/TEAMS.md): the signed-in user's own teams, and each project's chosen team. */
export const teamsApi = {
  list: () => request<TeamsDoc>("GET", "/api/teams"),
  get: (id: string) => request<Team>("GET", `/api/teams/${encodeURIComponent(id)}`),
  /** A new team: a copy of a template (the starter by default) or of one of the user's teams. */
  create: (name: string, from: string) => request<{ ok: boolean; team: Team }>("POST", "/api/teams", { name, from }),
  save: (team: Team) => request<{ ok: boolean; team: Team; sessions: number }>("PUT", `/api/teams/${encodeURIComponent(team.id)}`, team),
  remove: (id: string) => request<{ ok: boolean; removed: boolean }>("DELETE", `/api/teams/${encodeURIComponent(id)}`),
  project: (pid: string) => request<ProjectTeamDoc>("GET", `/api/projects/${encodeURIComponent(pid)}/team`),
  choose: (pid: string, team: string | null) =>
    request<{ ok: boolean; team: string | null; message?: string | null }>("POST", `/api/projects/${encodeURIComponent(pid)}/team`, { team }),
};

export interface GitOpResult {
  ok: boolean;
  output: string;
  error: string;
  /** Why it failed, when there's a next step to offer: "dirty", "unmerged", "conflicts". */
  code?: string | null;
}

/** A git change: its result whether it worked or not (git's refusals are results, not exceptions). */
async function gitOp(method: string, url: string, body?: unknown): Promise<GitOpResult> {
  try {
    return await request<GitOpResult>(method, url, body);
  } catch (e) {
    const data = (e as { data?: unknown }).data as Partial<GitOpResult> | undefined;
    if (data && typeof data.ok === "boolean") return { ok: data.ok, output: data.output ?? "", error: data.error ?? "", code: data.code };
    throw e;
  }
}

export interface ServerInfo {
  workingDirectory: string;
  mode: "tui" | "headless";
  version?: string;
  terminal: boolean;
  primary: string;
  canAddProjects: boolean;
  caseInsensitivePaths: boolean;
  bench?: boolean;
  /** The inference server's profiles API is configured (profile pickers, server layout). */
  profiles?: boolean;
  /** Admins: an `abhoth router` control plane is linked (the router tabs in the settings). */
  router?: boolean;
  /** The supervisor's live feed is configured: the Glance page (SUPERVISOR.md 12). */
  glance?: boolean;
  /** Served to the desktop window (`abhoth --desktop`): native folder dialog available. */
  desktop?: boolean;
  /** Admins: this host runs This Machine and Local Engines (/api/machine, D156). */
  machine?: boolean;
  /** A router is linked: apps with a key reach its model and media API at /api/router/v1 (D160). */
  routerApi?: boolean;
  admin?: boolean;
  user?: string | null;
}

/** One card of a server layout: which engine, how many slots, which model file. */
export interface LayoutCard {
  engine: string;
  slots: number;
  model?: string | null;
}

export interface LayoutDefinition {
  title?: string | null;
  description?: string | null;
  /** Generated by the profiles API from the cards (engine, model, slots, images, context). */
  summary?: string | null;
  cards: Record<string, LayoutCard>;
}

/** Per card: an engine, one of its engine profiles, and a model with an artifact for that engine; or off / same as A. */
export type CardPick = { engine: string; engineProfile: string; model: string; devices?: string[] } | "off" | "same" | "held";

export interface EngineInfo {
  title?: string | null;
  description?: string | null;
}

/** An engine's settings bundle: slots/lanes, build, cache, images; a rough VRAM budget. */
export interface EngineProfileInfo {
  engine: string;
  title?: string | null;
  description?: string | null;
  slots: number;
  ctx?: number | null;
  vramGiB?: number | null;
  options?: Record<string, unknown> | null;
}

/** A model's build for one engine. engineProfiles (non-empty) = the only engine profiles it may use there. */
export type ModelArtifact = { file?: string | null; id?: string | null; vramGiB?: number | null; engineProfiles?: string[] | null };

/** A model and its artifact per engine it runs on ({file, id, vramGiB?, engineProfiles?}). */
export interface ModelInfo {
  title?: string | null;
  description?: string | null;
  vision: boolean;
  vramGiB?: number | null;
  artifacts: Record<string, ModelArtifact | string | null>;
}

export interface ProfileInfo {
  title?: string | null;
  description?: string | null;
  /** The server layout it needs; null = none (a bridge engine). */
  layout?: string | null;
  /** Dotted config overrides ("agent.peerMode": true, ...). */
  client: Record<string, unknown>;
  /** Its layout is live (or it needs none). */
  fits: boolean;
  /** "needs restore (≈24 GB, ~6 min)" when its model files are offline. */
  restore?: string | null;
  /** Generated: Lead, helpers, default mode (and the layout's cards). */
  summary?: string | null;
  hidden?: boolean;
  /** Its own agent mode (auto, hands-on, orchestrator, peer); null for a bridge. */
  defaultMode?: string | null;
  bridge?: boolean;
  /** Per-card picks (null for a bridge); layout = the profile's own name. */
  cards?: Record<string, CardPick | null> | null;
  /** The setup's default mode. */
  mode?: string | null;
  /** builtin (profiles.json), user (saved here), composed (built, not saved; hidden). */
  source?: string | null;
}

export interface LiveLayout {
  layout?: string | null;
  title?: string | null;
  description?: string | null;
  summary?: string | null;
  healthy?: boolean;
  cards?: Record<
    string,
    { engine?: string | null; slots?: number | null; model?: string | null; healthy?: boolean | null; detail?: string | null; options?: { alias?: string | null } | null }
  >;
  leases?: { slot: string; who?: string | null }[];
  quietWindow?: boolean;
  job?: { id?: string | null; state?: string | null; layout?: string | null } | null;
}

export interface ProfileList {
  available: boolean;
  error?: string | null;
  offline: boolean;
  fetchedAt?: string | null;
  layouts?: Record<string, LayoutDefinition> | null;
  profiles?: Record<string, ProfileInfo> | null;
  live?: LiveLayout | null;
  /** Each project's chosen profile (null = the config's own settings). */
  projects: Record<string, string | null>;
  /** Each project's agent mode (null = its profile's own). */
  projectModes?: Record<string, string | null>;
  allModes?: string[];
  aliases?: Record<string, string> | null;
  engines?: Record<string, EngineInfo> | null;
  engineProfiles?: Record<string, EngineProfileInfo> | null;
  models?: Record<string, ModelInfo> | null;
}

/** A setup waiting in the bench queue (or run from it). */
export interface BenchQueueItem {
  id: string;
  suite: string;
  profile?: string | null;
  mode?: string | null;
  reps: number;
  status: "queued" | "started" | "done" | "failed" | "cancelled";
  /** For the item in progress: running, switching: …, waiting: … */
  detail?: string | null;
  batch?: string | null;
  note?: string | null;
  runs: string[];
  added: string;
  started?: string | null;
  ended?: string | null;
}

export interface BenchQueueState {
  running: boolean;
  current?: string | null;
  restoreLayout?: string | null;
  restoreScheduled?: boolean;
  gate?: string | null;
  items: BenchQueueItem[];
}

export interface BenchQueuePlan {
  live?: string | null;
  error?: string | null;
  leases?: { slot: string; who?: string | null }[] | null;
  quietWindow: boolean;
  items: string[];
  groups: { layout?: string | null; switchFrom?: string | null; switchSeconds?: number | null; items: string[]; runSeconds: number }[];
  switches: number;
  switchSeconds: number;
  runSeconds: number;
  backTo?: string | null;
  backSeconds?: number | null;
  unknownTasks: number;
  totalSeconds: number;
}

export interface SwitchPlan {
  profile?: string | null;
  layout?: string | null;
  live?: string | null;
  fits: boolean;
  estimateSeconds: number;
  effect?: string | null;
  refusals: string[];
  restore?: { text?: string | null } | null;
}

export interface SwitchJob {
  id?: string | null;
  state?: string | null;
  layout?: string | null;
  error?: string | null;
  seconds?: number | null;
  already?: boolean;
  live?: string | null;
  steps?: { t: number; msg: string }[];
}

export interface GitHubCheck {
  ok: boolean;
  login?: string | null;
  repo?: string | null;
  canPush?: boolean | null;
  error?: string | null;
}

export interface BenchArm {
  name: string;
  leadMode: string;
  set?: string[] | null;
  /** An inference profile: its settings under the arm's, its server layout switched to first. */
  profile?: string | null;
}

/** One model endpoint a targeted suite's runs go to (one run at a time each). The key is named by env var, never given. */
export interface BenchTarget {
  name: string;
  endpoint: string;
  model?: string | null;
  apiKeyEnv?: string | null;
}

export interface BenchSuite {
  name: string;
  arms: BenchArm[];
  tasks: string[];
  reps: number;
  timeoutSeconds?: number | null;
  description?: string | null;
  /** The arms' profile when they name none. */
  profile?: string | null;
  /** Targeted suite: runs go straight to these endpoints, one per target, targets in parallel. */
  targets?: BenchTarget[] | null;
  /** "pool" (default: whichever target is free) or "each" (every run on every target). */
  targetMode?: string | null;
}

/** Requests and tokens a run has used so far (or in all, once it ended). */
export interface BenchLive {
  requests: number;
  promptTokens: number;
  cachedTokens: number;
  outputTokens: number;
  reasoningTokens: number;
  contentTokens: number;
  toolTokens: number;
}

/** A line of the summary table: every run of a task on an arm (and a target, when asked by target). */
export interface BenchSummaryRow {
  task: string;
  arm: string;
  target?: string | null;
  runs: number;
  scored: number;
  passes: number;
  medianWallSeconds?: number | null;
  medianSteps?: number | null;
  medianPromptTokens?: number | null;
  medianOutputTokens?: number | null;
  medianReasoningTokens?: number | null;
  medianToolTokens?: number | null;
  medianContentTokens?: number | null;
}

/** The live stream's status line. */
export interface BenchStatus {
  paused: boolean;
  gate?: string | null;
  running: number;
  queued: number;
}

export interface BenchRunInfo {
  id: string;
  suite: string;
  arm: string;
  task: string;
  rep: number;
  status: string;
  note?: string | null;
  projectId?: string | null;
  startedAt?: string | null;
  endedAt?: string | null;
  profile?: string | null;
  /** The "Queue suite" click the run came from: one grid. */
  batch?: string | null;
  target?: string | null;
  /** Seconds since it started (to its end, once ended). */
  elapsed?: number | null;
  wallSeconds?: number | null;
  pass?: boolean | null;
  testsPassed?: number | null;
  testsTotal?: number | null;
  model?: string | null;
  live?: BenchLive | null;
}

export interface BenchState {
  paused: boolean;
  gate?: string | null;
  /** The first running run (kept for the status pill); running = all of them. */
  current?: BenchRunInfo | null;
  running?: BenchRunInfo[];
  queue: BenchRunInfo[];
  recent: BenchRunInfo[];
  suites: BenchSuite[];
}

/** A results.jsonl row. The schema, with what each field means, is BenchResultRow.cs (server). */
export interface BenchResult {
  id: string;
  suite: string;
  arm: string;
  lead_mode: string;
  sets?: string[];
  task: string;
  rep: number;
  /** The inference profile the arm ran; layout = the server layout live at the start. */
  profile?: string | null;
  layout?: string | null;
  /** Resolved inference settings (agent, slots, thinking, models; no keys). */
  settings?: Record<string, unknown> | null;
  batch?: string | null;
  target?: string | null;
  target_endpoint?: string | null;
  model?: string | null;
  status: string;
  pass?: boolean;
  reason?: string;
  tests_passed?: number;
  tests_total?: number;
  timeout?: boolean;
  quiet_window_stop?: boolean;
  note?: string | null;
  started?: string;
  ended?: string | null;
  wall_s?: number;
  requests?: number;
  prompt_tokens?: number;
  cached_tokens?: number;
  output_tokens?: number;
  reasoning_tokens?: number;
  /** The rest of the output: visible text, and tool calls with their arguments. */
  content_tokens?: number;
  tool_tokens?: number;
  decode_tps?: number | null;
  lead_tps?: number | null;
  helpers?: number;
  helper_routes?: string[] | null;
  slots?: string[] | null;
  /** Decode tok/s per model copy ("A", "B"). */
  copy_tps?: Record<string, number> | null;
  bridge_turns?: number | null;
  cost_usd?: number | null;
  mean_w?: number | null;
  /** Set by the server on rows read from an archive-* folder (older results moved aside); absent = results.jsonl. */
  archive?: string | null;
  orca_version?: string | null;
}

export interface Project {
  id: string;
  name: string;
  path: string;
  primary: boolean;
  mode: "tui" | "headless" | "worker";
  exists: boolean;
  /** A bench run's tab: watched, not driven. */
  readOnly?: boolean;
  /** Who owns it (username; an admin's `?all=1` list). */
  owner?: string;
  /** A tab connected to a project session on another server (the desktop app, remote.rs). */
  remote?: { hub: string; host: string };
}

/** `GET /api/remote`: the server this app can connect tabs to (its Shared sessions sign-in). */
export interface RemoteStatus {
  hub: string | null;
  host: string | null;
  /** Signed in there: its projects can be listed. */
  ready: boolean;
  problem: string | null;
  tabs: number;
}

/** One of that server's projects; `attached`: the tab it is already open in here. */
export interface RemoteProject extends Project {
  attached: string | null;
}

export interface ProjectList {
  primary: string;
  canAdd: boolean;
  projects: Project[];
  /** Restore tabs on launch (desktop.restoreTabs): reopen each project's editor tabs too. */
  restoreTabs?: boolean;
  /** The tab to show first (the session `--resume <id>` opened). */
  focus?: string | null;
}

export interface Worktree {
  path: string;
  worktreePath: string;
  branch?: string | null;
  head?: string | null;
  main: boolean;
  detached: boolean;
  locked: boolean;
  prunable: boolean;
}

export interface FileEntry {
  name: string;
  path: string;
  dir: boolean;
  ignored: boolean;
  size?: number | null;
}

export interface FileListing {
  path: string;
  entries: FileEntry[];
  truncated: boolean;
}

export type ChangeKind = "modified" | "added" | "deleted" | "renamed" | "untracked" | "conflict";

export interface ChangeEntry {
  path: string;
  kind: ChangeKind;
  index: string;
  workTree: string;
}

export interface Changes {
  isRepo: boolean;
  branch?: string | null;
  folder: string;
  files: ChangeEntry[];
}

export interface EditMarkers {
  editing: string[];
  edited: string[];
}

export interface ArchiveListing {
  entries: { name: string; dir: boolean; size: number; compressedSize: number }[];
  total: number;
  truncated: boolean;
}

export interface FileContent {
  path: string;
  content: string;
  etag: string;
  binary: boolean;
  tooLarge: boolean;
  bom: boolean;
  size: number;
}

export interface FileWriteResult {
  ok: boolean;
  etag?: string | null;
  conflict: boolean;
  error?: string | null;
}

export interface FolderListing {
  path: string;
  parent?: string | null;
  folders: { name: string; path: string; isRepo: boolean; repoError?: string | null }[];
  places: { label: string; path: string }[];
  truncated: boolean;
}

export interface CloneStatus {
  id: string;
  url: string;
  destination: string;
  state: "running" | "done" | "failed";
  progress?: string | null;
  log: string[];
  error?: string | null;
  projectId?: string | null;
}

export interface GitHubAppStatus {
  configured: boolean;
  slug?: string | null;
  installUrl?: string | null;
  signedIn: boolean;
  login?: string | null;
  avatarUrl?: string | null;
  setup?: string | null;
}

/** Where the caller's own GitHub credentials come from (D147). */
export type GitHubUserSource = "session" | "saved" | "oauth" | "gh-cli" | "git-credential" | "anonymous";

export interface GitHubUserStatus {
  source: GitHubUserSource;
  sourceText: string;
  signedIn: boolean;
  login?: string | null;
  avatarUrl?: string | null;
  notes: string[];
  saved: boolean;
  /** This machine's gh / Git Credential Manager sign-ins may be used (for this caller). */
  machineAllowed: boolean;
  /** The server is local (desktop app or a non-exposed --hostui). */
  machineServer: boolean;
  oauthConfigured: boolean;
  protection: string;
  /** The shared GitHub App sign-in is set up and the caller is an admin. */
  appAvailable: boolean;
}

export interface GitHubDeviceStart {
  flowId: string;
  userCode: string;
  verificationUri: string;
  expiresIn: number;
  interval: number;
}

export interface GitHubDevicePoll {
  state: "pending" | "done" | "expired" | "denied" | "error";
  interval: number;
  login?: string | null;
  error?: string | null;
}

export interface GitHubRepo {
  fullName: string;
  owner: string;
  name: string;
  private: boolean;
  description?: string | null;
  updatedAt?: string | null;
  defaultBranch?: string | null;
  htmlUrl?: string | null;
}

export interface GitHubRepoPage {
  total: number;
  page: number;
  perPage: number;
  items: GitHubRepo[];
  installations: { id: number; account: string; type?: string | null }[];
  installUrl?: string | null;
}

export const api = {
  info: () => request<ServerInfo>("GET", "/api/info"),
  /** The Parts menu (admins): the other parts on this origin (webparts.rs). */
  partsLauncher: () => request<LauncherDoc>("GET", "/api/parts/launcher"),
  projects: () => request<ProjectList>("GET", "/api/projects"),
  addFolder: (path: string, name?: string) => request<Project>("POST", "/api/projects", { path, name }),
  removeProject: (id: string) => request<{ ok: boolean }>("DELETE", `/api/projects/${id}`),
  /** Tabs connected to a session on another server (desktop app). 404: not available here. */
  remoteStatus: () => request<RemoteStatus>("GET", "/api/remote"),
  remoteProjects: () => request<{ hub: string; host: string; projects: RemoteProject[] }>("GET", "/api/remote/projects"),
  remoteAttach: (id: string) => request<{ id: string }>("POST", "/api/remote/attach", { id }),
  /** The tab now shown: the desktop app reopens it when started from its install folder. */
  projectOpened: (id: string) => request<{ ok: boolean }>("POST", `/api/projects/${encodeURIComponent(id)}/opened`),
  bench: () => request<BenchState>("GET", "/api/bench"),
  benchResults: () => request<BenchResult[]>("GET", "/api/bench/results"),
  benchStart: (suite: string, confirmSwitch = false) => request<{ queued: number; batch: string }>("POST", "/api/bench/start", { suite, confirmSwitch }),
  benchTasks: () => request<{ name: string; timeout?: number }[]>("GET", "/api/bench/tasks"),
  benchSaveSuite: (suite: BenchSuite, opts: { overwrite?: boolean; start?: boolean; confirmSwitch?: boolean } = {}) =>
    request<{ suite: BenchSuite; queued?: number; batch?: string }>("POST", "/api/bench/suites", { suite, ...opts }),
  benchCancelRun: (id: string) => request<{ ok: boolean }>("POST", `/api/bench/runs/${encodeURIComponent(id)}/cancel`),
  benchCancelBatch: (id: string) => request<{ ok: boolean; cancelled: number }>("POST", `/api/bench/batches/${encodeURIComponent(id)}/cancel`),
  benchSummary: (batch: string, byTarget: boolean) =>
    request<BenchSummaryRow[]>("GET", `/api/bench/summary?batch=${encodeURIComponent(batch)}${byTarget ? "&byTarget=true" : ""}`),
  benchLogTail: async (id: string, chars: number) => {
    const res = await fetch(`/api/bench/runs/${encodeURIComponent(id)}/logs?tail=${chars}`, { credentials: "same-origin" });
    if (res.status === 404) return "";
    if (!res.ok) throw new ApiError(res.statusText, res.status);
    return res.text();
  },
  benchControl: (what: "pause" | "resume" | "stop") => request<{ ok: boolean }>("POST", `/api/bench/${what}`),
  benchOutput: async (id: string) => {
    const res = await fetch(`/api/bench/runs/${encodeURIComponent(id)}/output`, { credentials: "same-origin" });
    return res.ok ? res.text() : "(no checker output for this run)";
  },
  browse: (path?: string) => request<FolderListing>("GET", `/api/fs/browse${q({ path })}`),
  makeFolder: (parent: string, name: string) => request<{ path: string }>("POST", "/api/fs/mkdir", { parent, name }),
  /** The desktop app's native folder dialog; `path` is null when it was cancelled. */
  pickFolder: (start?: string) => request<{ path: string | null }>("POST", "/api/desktop/pick-folder", { start: start ?? null }),
  clone: (url: string, parent: string, name?: string, token?: string) =>
    request<CloneStatus>("POST", "/api/projects/clone", { url, parent, name, token: token || undefined }),
  githubApp: () => request<GitHubAppStatus>("GET", "/api/github/app"),
  githubDeviceStart: () => request<GitHubDeviceStart>("POST", "/api/github/app/device"),
  githubDevicePoll: (flowId: string) => request<GitHubDevicePoll>("POST", `/api/github/app/device/${encodeURIComponent(flowId)}`),
  githubSignOut: () => request<{ ok: boolean; removed: boolean; revokeUrl: string }>("POST", "/api/github/app/signout"),
  githubRepos: (query: string, page: number, reload = false) =>
    request<GitHubRepoPage>("GET", `/api/github/app/repos${q({ q: query, page: String(page), perPage: "30", reload: reload || undefined })}`),
  githubBranches: (repo: string) =>
    request<{ defaultBranch?: string | null; branches: string[]; truncated: boolean }>("GET", `/api/github/app/branches${q({ repo })}`),
  githubClone: (body: { repo: string; branch?: string; parent: string; name?: string }) =>
    request<CloneStatus>("POST", "/api/github/app/clone", body),
  githubUser: () => request<GitHubUserStatus>("GET", "/api/github/user"),
  githubUserToken: (token: string, save: boolean) =>
    request<{ ok: boolean; source: GitHubUserSource; login?: string | null }>("POST", "/api/github/user/token", { token, save }),
  githubUserForget: () => request<{ ok: boolean; removed: boolean }>("DELETE", "/api/github/user/token"),
  githubUserRecheck: () => request<{ ok: boolean }>("POST", "/api/github/user/recheck"),
  githubUserDeviceStart: () => request<GitHubDeviceStart>("POST", "/api/github/user/device"),
  githubUserDevicePoll: (flowId: string) => request<GitHubDevicePoll>("POST", `/api/github/user/device/${encodeURIComponent(flowId)}`),
  githubUserRepos: (query: string, page: number, reload = false) =>
    request<GitHubRepoPage>("GET", `/api/github/user/repos${q({ q: query, page: String(page), perPage: "30", reload: reload || undefined })}`),
  githubUserBranches: (repo: string) =>
    request<{ defaultBranch?: string | null; branches: string[]; truncated: boolean }>("GET", `/api/github/user/branches${q({ repo })}`),
  githubUserClone: (body: { repo: string; branch?: string; parent: string; name?: string }) =>
    request<CloneStatus>("POST", "/api/github/user/clone", body),
  validateGithub: (body: { token?: string; pid?: string; url?: string }) => request<GitHubCheck>("POST", "/api/github/validate", body),
  benchLogs: async (id: string) => {
    const res = await fetch(`/api/bench/runs/${encodeURIComponent(id)}/logs`, { credentials: "same-origin" });
    return res.ok ? res.text() : "(no logs for this run)";
  },
  profiles: () => request<ProfileList>("GET", "/api/profiles"),
  profilePlan: (profile: string) => request<SwitchPlan>("GET", `/api/profiles/plan${q({ profile })}`),
  profileSwitch: (profile: string) => request<SwitchJob>("POST", "/api/profiles/switch", { profile }),
  profileJob: (id: string) => request<SwitchJob>("GET", `/api/profiles/jobs/${encodeURIComponent(id)}`),
  profileCompose: (cards: Record<string, CardPick>) => request<{ profile: string }>("POST", "/api/profiles/compose", { cards }),
  profileSave: (p: { name: string; cards: Record<string, CardPick>; mode?: string | null; title?: string | null; description?: string | null; overwrite?: boolean }) =>
    request<{ profile: string }>("POST", "/api/profiles/save", p),
  profileDelete: (profile: string) => request<{ deleted: string }>("POST", "/api/profiles/delete", { profile }),
  /** The project's chosen mode (null: the profile's or config's own); mapped with or without profiles. */
  projectMode: (pid: string) =>
    request<{ mode: string | null; allModes: string[]; primary: boolean; readOnly: boolean }>("GET", `/api/projects/${encodeURIComponent(pid)}/mode`),
  setProjectMode: (pid: string, mode: string | null) =>
    request<{ ok: boolean; mode: string | null; message?: string | null }>("POST", `/api/projects/${encodeURIComponent(pid)}/mode`, { mode }),
  /** What asking for `model` would do now: the card, what unloads, replies there, the estimate (read-only). */
  projectPlan: (pid: string, model: string) =>
    request<ModelPlan>("GET", `/api/projects/${encodeURIComponent(pid)}/plan?model=${encodeURIComponent(model)}`),
  /** The router's models as this project's session sees them (read-only: loads nothing). */
  projectModels: (pid: string) => request<RouterModelsDoc>("GET", `/api/projects/${encodeURIComponent(pid)}/models`),
  /** The model this project's session asks for from its next message (null: its default); not saved. */
  setProjectModel: (pid: string, model: string | null) =>
    request<{ ok: boolean; model: string | null; message?: string | null }>("POST", `/api/projects/${encodeURIComponent(pid)}/model`, { model }),
  benchQueue: () => request<BenchQueueState>("GET", "/api/bench/queue"),
  benchQueuePlan: () => request<BenchQueuePlan>("GET", "/api/bench/queue/plan"),
  benchQueueAdd: (items: { suite: string; profile?: string | null; cards?: Record<string, CardPick> | null; mode?: string | null; reps?: number }[]) =>
    request<{ added: number; skipped: string[] }>("POST", "/api/bench/queue/items", { items }),
  benchQueueRemove: (id: string) => request<{ ok: boolean }>("DELETE", `/api/bench/queue/items/${encodeURIComponent(id)}`),
  benchQueueMove: (id: string, to: number) => request<{ ok: boolean }>("POST", `/api/bench/queue/items/${encodeURIComponent(id)}/move`, { to }),
  benchQueueRequeue: (id?: string) =>
    request<{ requeued: number }>("POST", id ? `/api/bench/queue/items/${encodeURIComponent(id)}/requeue` : "/api/bench/queue/requeue"),
  benchQueueClear: (finishedOnly: boolean) => request<{ removed: number }>("POST", "/api/bench/queue/clear", { finishedOnly }),
  benchQueueStart: () => request<{ ok: boolean }>("POST", "/api/bench/queue/start", { confirm: true }),
  benchQueuePause: (stopCurrent: boolean) => request<{ ok: boolean }>("POST", "/api/bench/queue/pause", { stopCurrent }),
  setProjectProfile: (pid: string, profile: string | null) =>
    request<{ ok: boolean; profile: string | null; message?: string | null }>("POST", `/api/projects/${encodeURIComponent(pid)}/profile`, { profile }),
  benchMirrorState: () =>
    request<{ exists: boolean; path: string; head?: string; origin?: string | null; updated?: string }>("GET", "/api/bench/mirror"),
  benchMirror: () => request<{ ok: boolean; output: string; error: string }>("POST", "/api/bench/mirror"),
  cloneStatus: (id: string) => request<CloneStatus>("GET", `/api/clone/${id}`),
  cancelClone: (id: string) => request<{ ok: boolean }>("DELETE", `/api/clone/${id}`),
};

/** Calls scoped to one project and (optionally) one of its worktrees. */
export function projectApi(pid: string, wt?: string | null) {
  const base = `/api/projects/${pid}`;
  return {
    worktrees: () => request<Worktree[]>("GET", `${base}/worktrees`),
    tree: (dir: string, ignored: boolean) => request<FileListing>("GET", `${base}/tree${q({ wt, dir, ignored: ignored || undefined })}`),
    changes: () => request<Changes>("GET", `${base}/changes${q({ wt })}`),
    markers: () => request<EditMarkers>("GET", `${base}/markers`),
    /** A signed, expiring URL that serves an HTML file's folder to the sandboxed preview frame. */
    preview: (path: string) =>
      request<{ url: string; base: string; dir: string; expires: string }>("POST", `${base}/preview${q({ wt })}`, { path }),
    readFile: (path: string) => request<FileContent>("GET", `${base}/file${q({ wt, path })}`),
    /** A zip file's entries (read-only; 422 when it isn't one). */
    archive: (path: string) => request<ArchiveListing>("GET", `${base}/archive${q({ wt, path })}`),
    writeFile: (path: string, content: string, etag: string | null, bom: boolean) =>
      request<FileWriteResult>("PUT", `${base}/file${q({ wt })}`, { path, content, etag, bom }),
    head: (path: string) =>
      request<{ path: string; exists: boolean; content: string; binary: boolean }>("GET", `${base}/git/head${q({ wt, path })}`),
    gitStatus: () => request<GitStatus>("GET", `${base}/git/status${q({ wt })}`),
    gitDiff: (path: string, staged: boolean, origPath?: string | null) =>
      request<GitDiff>("GET", `${base}/git/diff${q({ wt, path, staged, origPath })}`),
    stage: (paths: string[]) => request<GitOpResult>("POST", `${base}/git/stage${q({ wt })}`, { paths }),
    unstage: (paths: string[]) => request<GitOpResult>("POST", `${base}/git/unstage${q({ wt })}`, { paths }),
    commit: (message: string) => request<GitOpResult>("POST", `${base}/git/commit${q({ wt })}`, { message }),
    remote: (op: "fetch" | "pull" | "push") => request<GitOpResult>("POST", `${base}/git/${op}${q({ wt })}`),
    branches: () => request<GitBranches>("GET", `${base}/git/branches${q({ wt })}`),
    checkout: (branch: string, stash = false) => gitOp("POST", `${base}/git/checkout${q({ wt })}`, { branch, stash }),
    createBranch: (name: string, from: string | null, checkout: boolean) =>
      gitOp("POST", `${base}/git/branch${q({ wt })}`, { name, from: from || null, checkout }),
    renameBranch: (name: string, newName: string) => gitOp("POST", `${base}/git/branch/rename${q({ wt })}`, { name, newName }),
    deleteBranch: (name: string, force = false) => gitOp("POST", `${base}/git/branch/delete${q({ wt })}`, { name, force }),
    publish: () => gitOp("POST", `${base}/git/publish${q({ wt })}`),
    merge: (branch: string) => gitOp("POST", `${base}/git/merge${q({ wt })}`, { branch }),
    mergeAbort: () => gitOp("POST", `${base}/git/merge/abort${q({ wt })}`),
    mergeContinue: () => gitOp("POST", `${base}/git/merge/continue${q({ wt })}`),
    resolve: (paths: string[]) => gitOp("POST", `${base}/git/merge/resolve${q({ wt })}`, { paths }),
    stashes: () => request<GitStash[]>("GET", `${base}/git/stashes${q({ wt })}`),
    stash: (message?: string) => gitOp("POST", `${base}/git/stash${q({ wt })}`, { message: message || null }),
    stashOp: (op: "apply" | "pop" | "drop", index: number) => gitOp("POST", `${base}/git/stash/${op}${q({ wt })}`, { index }),
    addWorktree: (branch: string, newBranch: boolean, from?: string | null) =>
      gitOp("POST", `${base}/worktrees`, { branch, newBranch, from: from || null }),
    removeWorktree: (path: string, force = false) => gitOp("DELETE", `${base}/worktrees${q({ path, force: force || undefined })}`),
    githubToken: () => request<{ token: string | null }>("GET", `${base}/github`),
    setGithubToken: (token: string) => request<{ token: string }>("PUT", `${base}/github`, { token }),
    removeGithubToken: () => request<{ ok: boolean }>("DELETE", `${base}/github`),
    ptyUrl: (cols: number, rows: number) => {
      const proto = location.protocol === "https:" ? "wss" : "ws";
      return `${proto}://${location.host}${base}/pty${q({ cols: String(cols), rows: String(rows), wt })}`;
    },
  };
}
