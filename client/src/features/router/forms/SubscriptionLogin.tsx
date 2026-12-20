// Signing the subscription engines in and out from the page (src/sublogin.rs), so nobody needs a
// shell in the container: Codex by its device code (open the link, enter the code, the router
// waits for the approval), Claude by a pasted `claude setup-token` token. Admins only; the router
// audits each step and never sends a token back.
import { useEffect, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Copy, ExternalLink, Loader2, LogIn, LogOut, RefreshCw, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ConfirmDialog } from "@/components/ui/dialog";
import { Badge } from "@/components/ui/misc";
import { routerApi } from "../routerApi";
import { errText, input } from "./formKit";
import {
  checkedAgo, loginActive, phaseText, statusText, timeLeft, tokenProblem, type EngineLogin, type LoginRun, type SubEngine,
} from "./subscriptionModel";

const KEY = ["router-subscriptions"];

function useNow(on: boolean) {
  const [now, setNow] = useState(() => Date.now() / 1000);
  useEffect(() => {
    if (!on) return;
    const t = setInterval(() => setNow(Date.now() / 1000), 1000);
    return () => clearInterval(t);
  }, [on]);
  return now;
}

/** The login line of one engine: status, when it was checked, re-check and sign out. */
function StatusRow({ engine, e, onSignOut, busy }: { engine: SubEngine; e: EngineLogin; onSignOut?: () => void; busy: boolean }) {
  const qc = useQueryClient();
  const check = useMutation({
    mutationFn: () => routerApi.subscriptionCheck(engine),
    onSuccess: () => void qc.invalidateQueries({ queryKey: KEY }),
  });
  const now = useNow(true);
  return (
    <div className="flex flex-wrap items-center gap-2 text-xs" data-testid={`${engine}-login-status`}>
      <Badge variant={e.signedIn ? "success" : e.signedIn === null ? "warning" : "outline"}>{e.signedIn ? "Signed in" : e.signedIn === null ? "Unknown" : "Signed out"}</Badge>
      <span className={e.signedIn === null ? "text-destructive" : ""}>{statusText(e)}</span>
      <span className="text-muted-foreground">· {checkedAgo(e.checkedAt, now)}</span>
      <Button size="sm" variant="ghost" disabled={check.isPending} onClick={() => check.mutate()} aria-label="Check again" data-testid={`${engine}-login-check`}>
        {check.isPending ? <Loader2 className="animate-spin" /> : <RefreshCw />}
      </Button>
      {onSignOut && e.signedIn && (
        <Button size="sm" variant="ghost" disabled={busy} onClick={onSignOut} data-testid={`${engine}-signout`}><LogOut /> Sign out</Button>
      )}
      {check.isError && <span className="text-destructive">{errText(check.error)}</span>}
    </div>
  );
}

/** A running (or just finished) Codex sign-in: the link, the code, the state. */
function DeviceCode({ run, onCancel, cancelling }: { run: LoginRun; onCancel: () => void; cancelling: boolean }) {
  const now = useNow(loginActive(run));
  const left = timeLeft(run, now);
  const [copied, setCopied] = useState(false);
  return (
    <div className="space-y-2 rounded-md border bg-muted/30 p-3 text-xs" data-testid="codex-device">
      {run.state === "waiting" && run.url && run.code ? (
        <>
          <div>
            Open{" "}
            <a href={run.url} target="_blank" rel="noopener noreferrer" className="inline-flex items-center gap-1 font-mono text-primary underline" data-testid="codex-device-url">
              {run.url} <ExternalLink className="size-3" />
            </a>{" "}
            and enter this code:
          </div>
          <div className="flex items-center gap-2">
            <span className="rounded border bg-background px-3 py-1 font-mono text-lg tracking-widest" data-testid="codex-device-code">{run.code}</span>
            <Button
              size="sm"
              variant="ghost"
              aria-label="Copy the code"
              onClick={() => {
                void navigator.clipboard?.writeText(run.code!);
                setCopied(true);
              }}
            >
              <Copy /> {copied ? "Copied" : "Copy"}
            </Button>
          </div>
          <div className="text-muted-foreground">Sign in with the ChatGPT account whose subscription the engine should use. Never enter a code someone else gave you.</div>
        </>
      ) : null}
      <div className="flex items-center gap-2" data-testid="codex-device-state" data-state={run.state}>
        {loginActive(run) && <Loader2 className="size-3.5 animate-spin" />}
        <span className={run.state === "failed" || run.state === "expired" ? "text-destructive" : ""}>{phaseText(run)}</span>
        {loginActive(run) && left && <span className="text-muted-foreground">({left} left)</span>}
        {loginActive(run) && (
          <Button size="sm" variant="ghost" className="ml-auto" disabled={cancelling} onClick={onCancel} data-testid="codex-signin-cancel"><X /> Cancel</Button>
        )}
      </div>
    </div>
  );
}

function CodexLogin({ e }: { e: EngineLogin }) {
  const qc = useQueryClient();
  const [run, setRun] = useState<LoginRun | null>(e.login ?? null);
  const [confirming, setConfirming] = useState(false);
  useEffect(() => {
    if (e.login && (!run || e.login.id >= run.id)) setRun(e.login);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [e.login]);
  const active = loginActive(run);
  // follow a running sign-in until the CLI ends, then re-read the status
  useQuery({
    queryKey: ["router-codex-login", run?.id],
    queryFn: async () => {
      const r = await routerApi.codexLogin();
      setRun(r);
      if (!loginActive(r)) void qc.invalidateQueries({ queryKey: KEY });
      return r;
    },
    enabled: active,
    refetchInterval: active ? 2000 : false,
  });
  const start = useMutation({
    mutationFn: routerApi.codexLoginStart,
    onSuccess: (r) => {
      setRun(r);
      if (!loginActive(r)) void qc.invalidateQueries({ queryKey: KEY });
    },
  });
  const cancel = useMutation({ mutationFn: routerApi.codexLoginCancel, onSuccess: (r) => setRun(r) });
  const signOut = useMutation({ mutationFn: () => routerApi.subscriptionLogout("codex"), onSuccess: () => void qc.invalidateQueries({ queryKey: KEY }) });
  const err = start.error ?? cancel.error ?? signOut.error;
  return (
    <div className="space-y-2 rounded-md border p-3" data-testid="codex-login">
      <div className="text-sm font-medium">Codex sign-in</div>
      <StatusRow engine="codex" e={e} busy={signOut.isPending || active} onSignOut={e.canSignIn ? () => setConfirming(true) : undefined} />
      {!e.canSignIn ? (
        <div className="text-xs text-muted-foreground">Set a login folder (CODEX_HOME) below and save it first: a sign-in from this page only ever writes the engine's own folder, never the router's ~/.codex.</div>
      ) : (
        <>
          {!active && (
            <Button size="sm" variant={e.signedIn ? "outline" : "default"} disabled={start.isPending} onClick={() => start.mutate()} data-testid="codex-signin">
              {start.isPending ? <Loader2 className="animate-spin" /> : <LogIn />} {e.signedIn ? "Sign in again" : "Sign in with ChatGPT"}
            </Button>
          )}
          {run && (active || run.finishedAt) && <DeviceCode run={run} onCancel={() => cancel.mutate()} cancelling={cancel.isPending} />}
          <div className="text-[11px] text-muted-foreground">
            Runs <span className="font-mono">codex login --device-auth</span> in <span className="font-mono">{e.home}</span>. The folder must stay writable by the router: Codex refreshes the login there.
          </div>
        </>
      )}
      {err && <div className="text-xs text-destructive">{errText(err)}</div>}
      {confirming && (
        <ConfirmDialog
          open
          title="Sign Codex out?"
          body={`Runs codex logout in ${e.home}. The Codex routes answer 503 until someone signs in again.`}
          confirm="Sign out"
          destructive
          onConfirm={() => {
            setConfirming(false);
            signOut.mutate();
          }}
          onCancel={() => setConfirming(false)}
        />
      )}
    </div>
  );
}

function ClaudeLogin({ e }: { e: EngineLogin }) {
  const qc = useQueryClient();
  const [token, setToken] = useState("");
  const [shown, setShown] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const save = useMutation({
    mutationFn: (t: string) => routerApi.claudeToken(t),
    onSuccess: () => {
      setToken("");
      setShown(false);
      void qc.invalidateQueries({ queryKey: KEY });
    },
  });
  const signOut = useMutation({ mutationFn: () => routerApi.subscriptionLogout("claude"), onSuccess: () => void qc.invalidateQueries({ queryKey: KEY }) });
  const problem = token ? tokenProblem(token) : null;
  const tf = e.tokenFile;
  const err = save.error ?? signOut.error;
  return (
    <div className="space-y-2 rounded-md border p-3" data-testid="claude-login">
      <div className="text-sm font-medium">Claude sign-in</div>
      <StatusRow engine="claude" e={e} busy={signOut.isPending} onSignOut={() => setConfirming(true)} />
      {!shown ? (
        <Button size="sm" variant={e.signedIn ? "outline" : "default"} onClick={() => setShown(true)} data-testid="claude-signin">
          <LogIn /> {e.signedIn ? "Replace the token" : "Sign in with a Claude subscription token"}
        </Button>
      ) : (
        <div className="space-y-2 text-xs">
          <ol className="list-decimal space-y-1 pl-5">
            <li>On any computer with a browser and Claude Code, run <span className="font-mono">claude setup-token</span>.</li>
            <li>It opens claude.ai: sign in with the subscription the engine should use and approve.</li>
            <li>Paste the long-lived token it prints (<span className="font-mono">sk-ant-oat…</span>) here.</li>
          </ol>
          <div className="flex gap-2">
            <input
              type="password"
              autoComplete="off"
              spellCheck={false}
              className={`${input} font-mono`}
              placeholder="sk-ant-oat01-…"
              value={token}
              onChange={(ev) => setToken(ev.target.value)}
              data-testid="claude-token"
            />
            <Button size="sm" disabled={!token || !!problem || save.isPending} onClick={() => save.mutate(token.trim())} data-testid="claude-token-save">
              {save.isPending && <Loader2 className="animate-spin" />} Save
            </Button>
            <Button size="sm" variant="ghost" onClick={() => { setShown(false); setToken(""); }}>Cancel</Button>
          </div>
          {problem && <div className="text-destructive">{problem}</div>}
          {tf && (
            <div className="text-muted-foreground">
              Saved to <span className="font-mono">{tf.path}</span> (only the router can read it; it is never shown again).
            </div>
          )}
        </div>
      )}
      <div className="text-[11px] text-muted-foreground">
        Claude Code's own sign-in needs a terminal, so this page takes the token instead. Without a token the engine uses the CLI's own login
        {e.home ? <> in <span className="font-mono">{e.home}</span></> : " in the router's HOME"}.
      </div>
      {err && <div className="text-xs text-destructive">{errText(err)}</div>}
      {confirming && (
        <ConfirmDialog
          open
          title="Sign Claude out?"
          body={
            tf?.present
              ? `Removes the token file ${tf.path}${e.home ? ` and signs the CLI's own login in ${e.home} out` : ""}. The Claude routes answer 503 until someone signs in again.`
              : `Signs the CLI's own login${e.home ? ` in ${e.home}` : ""} out. The Claude routes answer 503 until someone signs in again.`
          }
          confirm="Sign out"
          destructive
          onConfirm={() => {
            setConfirming(false);
            signOut.mutate();
          }}
          onCancel={() => setConfirming(false)}
        />
      )}
    </div>
  );
}

/** Both engines' sign-in panels (the Subscriptions & slots tab). */
export function useSubscriptions() {
  return useQuery({ queryKey: KEY, queryFn: routerApi.subscriptions, refetchOnWindowFocus: false, staleTime: 30_000 });
}

export function EngineLoginPanel({ engine }: { engine: SubEngine }) {
  const q = useSubscriptions();
  if (q.isLoading) return <div className="flex items-center gap-2 text-xs text-muted-foreground"><Loader2 className="size-3.5 animate-spin" /> Checking the {engine === "codex" ? "Codex" : "Claude"} login…</div>;
  if (q.isError) return <div className="text-xs text-destructive">Could not check the login: {errText(q.error)}</div>;
  const e = q.data![engine];
  return engine === "codex" ? <CodexLogin e={e} /> : <ClaudeLogin e={e} />;
}
