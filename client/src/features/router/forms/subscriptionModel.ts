// The subscription engines' sign-in (the router's /admin/api/subscriptions, src/sublogin.rs):
// what the page shows for each engine's login and for a running Codex device-code sign-in.

export type SubEngine = "codex" | "claude";

/** Where a Codex sign-in is. */
export type LoginPhase = "starting" | "waiting" | "signedIn" | "failed" | "expired" | "cancelled";

/** A `codex login --device-auth` run: only the link and the one-time code, never a token. */
export interface LoginRun {
  id: number;
  state: LoginPhase;
  url?: string;
  code?: string;
  message?: string;
  startedAt: number;
  expiresAt: number;
  finishedAt?: number;
  by: string;
}

/** One engine's login as the router last checked it. */
export interface EngineLogin {
  /** null: the check could not tell (see error). */
  signedIn: boolean | null;
  account: { kind?: string; method?: string; email?: string; org?: string; plan?: string; provider?: string } | null;
  checkedAt: number;
  error?: string;
  enabled: boolean;
  command: string;
  home: string | null;
  /** Codex: the sign-in running or last run. */
  login?: LoginRun | null;
  /** Codex: has a login folder of its own, so the page may sign it in and out. */
  canSignIn?: boolean;
  /** Claude: where a pasted token goes. */
  tokenFile?: { path: string; present: boolean; source: "oauthTokenFile" | "saved" };
}

export interface SubscriptionsView { codex: EngineLogin; claude: EngineLogin }

export function loginActive(r: LoginRun | null | undefined): boolean {
  return !!r && (r.state === "starting" || r.state === "waiting");
}

/** One line for a sign-in's state. */
export function phaseText(r: LoginRun): string {
  switch (r.state) {
    case "starting": return "Starting the Codex sign-in…";
    case "waiting": return "Waiting for you to approve the code in the browser…";
    case "signedIn": return "Signed in.";
    case "expired": return `The code expired${r.message ? `: ${r.message}` : "."}`;
    case "cancelled": return "Cancelled.";
    case "failed": return `The sign-in failed${r.message ? `: ${r.message}` : "."}`;
  }
}

/** How long until a waiting code runs out ("14:05"), or null once it has. */
export function timeLeft(r: LoginRun, nowSecs: number): string | null {
  const left = r.expiresAt - nowSecs;
  if (left <= 0) return null;
  const m = Math.floor(left / 60);
  const s = Math.floor(left % 60);
  return `${m}:${String(s).padStart(2, "0")}`;
}

/** "Signed in as op@example.com (pro)", "Signed out", or why the router could not tell. */
export function statusText(e: EngineLogin): string {
  if (e.signedIn === null) return `Unknown${e.error ? `: ${e.error}` : ""}`;
  if (!e.signedIn) return "Signed out";
  const a = e.account ?? {};
  const who = a.email ? ` as ${a.email}` : a.method === "oauth_token" ? " with a saved token" : "";
  const extra = [a.plan, a.org].filter(Boolean).join(", ");
  return `Signed in${who}${extra ? ` (${extra})` : ""}`;
}

/** "checked just now", "checked 3 min ago", "checked 2 h ago". */
export function checkedAgo(checkedAt: number, nowSecs: number): string {
  const d = Math.max(0, nowSecs - checkedAt);
  if (d < 45) return "checked just now";
  if (d < 3600) return `checked ${Math.round(d / 60)} min ago`;
  return `checked ${Math.round(d / 3600)} h ago`;
}

/** The router's check of a pasted `claude setup-token` token, for instant feedback (null = fine). */
export function tokenProblem(t: string): string | null {
  const s = t.trim();
  if (!s) return "Paste the token `claude setup-token` printed.";
  if (s.startsWith("sk-ant-api")) return "That is an API key; the engine uses the subscription only (sk-ant-oat…).";
  if (!s.startsWith("sk-ant-") || s.length < 20 || s.length > 4096) return "That does not look like a `claude setup-token` token (sk-ant-oat…).";
  if (/\s/.test(s)) return "The token is one line without spaces.";
  return null;
}
