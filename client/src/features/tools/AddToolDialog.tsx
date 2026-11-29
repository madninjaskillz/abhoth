// Add tool (docs/design/TOOLS.md 3.4): an MCP server, a Python script, or HTTP operations from an
// OpenAPI document. Scripts and HTTP tools show the tools they make as you edit, and Test runs one.
import { Suspense, lazy, useEffect, useMemo, useState } from "react";
import { AlertTriangle, Code2, FlaskConical, Globe, Loader2, Plug, Save, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ConfirmDialog, Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { cn } from "@/lib/utils";
import {
  SCRIPT_TEMPLATE,
  idFromTitle,
  parseEnv,
  sampleArgs,
  splitCommand,
  toolsApi,
  type CatalogTool,
  type CustomFunction,
  type CustomSetting,
  type CustomTool,
  type Described,
  type ToolsDoc,
} from "./toolsApi";

const ScriptEditor = lazy(() => import("./ScriptEditor"));

export type AddKind = "choose" | "mcp" | "script" | "http";

const field = "h-8 w-full rounded-md border bg-background px-2 text-sm outline-none focus:border-primary disabled:opacity-60";
const area = "w-full rounded-md border bg-background p-2 font-mono text-xs outline-none focus:border-primary";

export function AddToolDialog({ doc, start, onClose, onSaved }: { doc: ToolsDoc; start: { kind: AddKind; edit?: CustomTool; mcp?: string }; onClose: () => void; onSaved: () => void }) {
  const [kind, setKind] = useState<AddKind>(start.kind);
  const title = kind === "choose" ? "Add tool" : kind === "mcp" ? (start.mcp ? `MCP server ${start.mcp}` : "Add an MCP server") : kind === "script" ? (start.edit ? `Script tool ${start.edit.title || start.edit.id}` : "Add a Python script tool") : start.edit ? `HTTP tool ${start.edit.title || start.edit.id}` : "Add tools from an OpenAPI document";
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="max-h-[90vh] max-w-4xl overflow-y-auto" data-testid="add-tool">
        <DialogTitle>{title}</DialogTitle>
        <DialogDescription>New tools start as Ask in the default set; turn them on or off per set on the Tools tab.</DialogDescription>
        {kind === "choose" && <Choose onPick={setKind} />}
        {kind === "mcp" && <McpForm doc={doc} name={start.mcp} onSaved={onSaved} />}
        {(kind === "script" || kind === "http") && <CustomForm doc={doc} kind={kind} edit={start.edit} onSaved={onSaved} />}
      </DialogContent>
    </Dialog>
  );
}

function Choose({ onPick }: { onPick: (k: AddKind) => void }) {
  const opt = (k: AddKind, icon: React.ReactNode, name: string, text: string) => (
    <button className="flex w-full items-start gap-3 rounded-md border p-3 text-left hover:bg-accent" onClick={() => onPick(k)} data-testid={`add-tool-${k}`}>
      <span className="mt-0.5 text-muted-foreground">{icon}</span>
      <span>
        <span className="block font-medium">{name}</span>
        <span className="block text-xs text-muted-foreground">{text}</span>
      </span>
    </button>
  );
  return (
    <div className="space-y-2">
      {opt("mcp", <Plug className="size-5" />, "MCP server", "A Model Context Protocol server started by a command (npx, uvx, a program). The way most harnesses add tools; thousands exist.")}
      {opt("script", <Code2 className="size-5" />, "Python script", "One file: every public function is a tool, its type hints the arguments and its docstring the description. Runs in a separate process with a timeout.")}
      {opt("http", <Globe className="size-5" />, "HTTP / OpenAPI", "Paste an OpenAPI 3 document (JSON) and pick operations: each becomes a tool. No code.")}
    </div>
  );
}

function McpForm({ doc, name, onSaved }: { doc: ToolsDoc; name?: string; onSaved: () => void }) {
  const existing = name ? doc.mcpServers[name] : undefined;
  const [serverName, setServerName] = useState(name ?? "");
  const [line, setLine] = useState(existing ? [existing.command, ...existing.args.map((a) => (/\s/.test(a) ? `"${a}"` : a))].join(" ") : "");
  const [env, setEnv] = useState(existing ? existing.envKeys.map((k) => `${k}=`).join("\n") : "");
  const [enabled, setEnabled] = useState(existing?.enabled ?? true);
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<{ ok: boolean; text: string; tools?: CatalogTool[] } | null>(null);
  const body = () => {
    const { command, args } = splitCommand(line);
    const parsed = parseEnv(env);
    // An existing key left empty keeps its stored value.
    const envOut: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(parsed)) envOut[k] = v === "" && existing?.envKeys.includes(k) ? { secret: true } : v;
    for (const raw of env.split(/\r?\n/)) {
      const k = raw.trim().replace(/=$/, "");
      if (existing?.envKeys.includes(k) && !(k in envOut)) envOut[k] = { secret: true };
    }
    return { command, args, env: envOut, enabled };
  };
  const valid = /^[A-Za-z0-9_-]{1,40}$/.test(serverName) && splitCommand(line).command !== "";
  const test = () => {
    setBusy(true);
    toolsApi
      .testMcp(serverName, body())
      .then((r) => setResult(r.ok ? { ok: true, text: `Connected: ${r.tools?.length ?? 0} tools.`, tools: r.tools } : { ok: false, text: r.error ?? "Failed." }))
      .catch((e: Error) => setResult({ ok: false, text: e.message }))
      .finally(() => setBusy(false));
  };
  const save = () => {
    setBusy(true);
    toolsApi
      .saveMcp(serverName, body())
      .then(onSaved)
      .catch((e: Error) => setResult({ ok: false, text: e.message }))
      .finally(() => setBusy(false));
  };
  return (
    <div className="space-y-3 text-sm" data-testid="mcp-form">
      <label className="block space-y-1">
        <span className="text-xs text-muted-foreground">Name (its tools are called mcp_&lt;name&gt;_&lt;tool&gt;)</span>
        <input className={field} value={serverName} disabled={!!name} onChange={(e) => setServerName(e.target.value)} placeholder="filesystem" data-testid="mcp-name" />
      </label>
      <label className="block space-y-1">
        <span className="text-xs text-muted-foreground">Command and arguments</span>
        <input className={cn(field, "font-mono")} value={line} onChange={(e) => setLine(e.target.value)} placeholder="npx -y @modelcontextprotocol/server-filesystem /data" data-testid="mcp-command" />
        <span className="block text-[11px] text-muted-foreground">
          Started on this server, in the project's folder. A remote (URL) server: use a bridge such as <code>npx -y mcp-remote https://…</code>. Only add servers you trust: they run with this app's rights.
        </span>
      </label>
      <label className="block space-y-1">
        <span className="text-xs text-muted-foreground">Environment (KEY=value per line; a saved key left empty keeps its value)</span>
        <textarea className={cn(area, "h-20")} value={env} onChange={(e) => setEnv(e.target.value)} placeholder="API_KEY=..." data-testid="mcp-env" />
      </label>
      <label className="flex items-center gap-2 text-xs">
        <input type="checkbox" checked={enabled} onChange={(e) => setEnabled(e.target.checked)} /> Enabled (started with each session)
      </label>
      <div className="flex gap-2">
        <Button size="sm" variant="outline" disabled={!valid || busy} onClick={test} data-testid="mcp-test-form">
          {busy ? <Loader2 className="animate-spin" /> : <FlaskConical />} Test
        </Button>
        <Button size="sm" disabled={!valid || busy} onClick={save} data-testid="mcp-save">
          <Save /> Save
        </Button>
      </div>
      {result && <Outcome ok={result.ok} text={result.text} />}
      {result?.tools && result.tools.length > 0 && (
        <ul className="space-y-0.5 text-xs">
          {result.tools.map((t) => (
            <li key={t.name}>
              <code>{t.name}</code> <span className="text-muted-foreground">{t.description}</span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function Outcome({ ok, text }: { ok: boolean; text: string }) {
  return (
    <pre className={cn("max-h-60 overflow-auto whitespace-pre-wrap rounded-md border p-2 text-xs", ok ? "border-success/40 bg-success/10" : "border-destructive/40 bg-destructive/10 text-destructive")} data-testid="tool-outcome">
      {text}
    </pre>
  );
}

function blank(kind: "script" | "http"): CustomTool {
  return { id: "", kind, title: "", description: "", code: kind === "script" ? SCRIPT_TEMPLATE : "", spec: "", baseUrl: "", operations: [], timeoutSeconds: 30, network: false, values: {} };
}

function CustomForm({ doc, kind, edit, onSaved }: { doc: ToolsDoc; kind: "script" | "http"; edit?: CustomTool; onSaved: () => void }) {
  const [t, setT] = useState<CustomTool>(() => (edit ? { ...edit, values: { ...(edit.values ?? {}) } } : blank(kind)));
  const [idTouched, setIdTouched] = useState(!!edit);
  const [described, setDescribed] = useState<Described | null>(null);
  const [busy, setBusy] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [confirm, setConfirm] = useState(false);
  const id = idTouched ? t.id : idFromTitle(t.title || (kind === "script" ? "script" : "api"));
  const tool: CustomTool = { ...t, id };
  const source = kind === "script" ? t.code : t.spec;

  // The tools it makes, 600 ms after the last change.
  useEffect(() => {
    let live = true;
    const h = setTimeout(() => {
      toolsApi
        .describe({ ...tool, operations: kind === "http" ? t.operations : undefined })
        .then((d) => live && setDescribed(d))
        .catch((e: Error) => live && setDescribed({ ok: false, error: e.message }));
    }, 600);
    return () => {
      live = false;
      clearTimeout(h);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [source, t.operations?.join(","), kind]);

  const functions: CustomFunction[] = described?.described?.functions ?? [];
  const settings: CustomSetting[] = useMemo(
    () =>
      Object.entries(described?.described?.settings ?? {}).map(([name, s]) => ({
        name,
        type: (["secret", "int", "bool"].includes(s.type ?? "") ? s.type : "text") as CustomSetting["type"],
        description: s.description,
        default: s.default,
      })),
    [described],
  );
  const save = () => {
    setBusy(true);
    setSaveError(null);
    toolsApi
      .saveCustom({ ...tool, settings })
      .then(onSaved)
      .catch((e: Error) => setSaveError(e.message))
      .finally(() => setBusy(false));
  };
  const clash = functions.filter((f) => doc.tools.some((x) => x.name === f.name && !(edit?.functions ?? []).some((o) => o.name === f.name)));
  return (
    <div className="space-y-3 text-sm" data-testid={`${kind}-form`}>
      <div className="grid gap-2 sm:grid-cols-[2fr_1fr]">
        <label className="space-y-1">
          <span className="text-xs text-muted-foreground">Title</span>
          <input className={field} value={t.title} onChange={(e) => setT({ ...t, title: e.target.value })} placeholder={kind === "script" ? "Text helpers" : "Pet store"} data-testid="custom-title" />
        </label>
        <label className="space-y-1">
          <span className="text-xs text-muted-foreground">Id</span>
          <input
            className={cn(field, "font-mono")}
            value={id}
            disabled={!!edit}
            onChange={(e) => {
              setIdTouched(true);
              setT({ ...t, id: e.target.value });
            }}
            data-testid="custom-id"
          />
        </label>
      </div>
      {kind === "script" ? (
        <Suspense fallback={<div className="h-80 rounded-md border p-2 text-xs text-muted-foreground">Loading the editor…</div>}>
          <ScriptEditor value={t.code ?? ""} onChange={(code) => setT({ ...t, code })} />
        </Suspense>
      ) : (
        <HttpSource t={t} setT={setT} described={described} />
      )}
      <div className="flex flex-wrap items-center gap-4 text-xs">
        <label className="flex items-center gap-2">
          Timeout
          <input type="number" min={1} max={300} className={cn(field, "w-20")} value={t.timeoutSeconds} onChange={(e) => setT({ ...t, timeoutSeconds: Number(e.target.value) || 30 })} /> s
        </label>
        {kind === "script" && (
          <label className="flex items-center gap-2">
            <input type="checkbox" checked={t.network} onChange={(e) => setT({ ...t, network: e.target.checked })} data-testid="custom-network" /> Needs the network
          </label>
        )}
        {kind === "script" && described?.described && !described.described.sandboxed && (
          <span className="flex items-center gap-1 text-warning" data-testid="custom-unsandboxed">
            <AlertTriangle className="size-3.5" /> No sandbox on this server (bubblewrap isn't installed): the script can reach the network and this user's files. It runs in its own process with a clean environment and a timeout.
          </span>
        )}
      </div>
      <Preview described={described} functions={functions} clash={clash} />
      {settings.length > 0 && <Values settings={settings} values={t.values ?? {}} onChange={(values) => setT({ ...t, values })} />}
      {functions.length > 0 && <Tester tool={{ ...tool, settings }} functions={functions} />}
      {saveError && <Outcome ok={false} text={saveError} />}
      <div className="flex gap-2">
        <Button size="sm" disabled={busy || functions.length === 0 || clash.length > 0 || !/^[a-z][a-z0-9_]{0,63}$/.test(id)} onClick={save} data-testid="custom-save">
          {busy ? <Loader2 className="animate-spin" /> : <Save />} Save
        </Button>
        {edit && (
          <Button size="sm" variant="outline" onClick={() => setConfirm(true)} data-testid="custom-delete">
            <Trash2 /> Delete
          </Button>
        )}
      </div>
      <ConfirmDialog
        open={confirm}
        title={`Delete ${t.title || t.id}?`}
        body="Its tools leave every set."
        confirm="Delete"
        destructive
        onConfirm={() => {
          setConfirm(false);
          toolsApi.deleteCustom(t.id).then(onSaved, (e: Error) => setSaveError(e.message));
        }}
        onCancel={() => setConfirm(false)}
      />
    </div>
  );
}

function HttpSource({ t, setT, described }: { t: CustomTool; setT: (t: CustomTool) => void; described: Described | null }) {
  const ops = described?.described?.operations ?? [];
  const chosen = new Set(t.operations ?? []);
  const toggle = (opId: string, on: boolean) => {
    const all = ops.map((o) => o.id);
    const cur = chosen.size === 0 ? new Set(all) : new Set(chosen);
    if (on) cur.add(opId);
    else cur.delete(opId);
    setT({ ...t, operations: cur.size === all.length ? [] : all.filter((x) => cur.has(x)) });
  };
  return (
    <div className="space-y-2">
      <label className="block space-y-1">
        <span className="text-xs text-muted-foreground">OpenAPI 3 document (JSON)</span>
        <textarea className={cn(area, "h-48")} value={t.spec} onChange={(e) => setT({ ...t, spec: e.target.value })} placeholder='{"openapi": "3.0.0", "paths": { ... }}' data-testid="http-spec" />
      </label>
      <label className="block space-y-1">
        <span className="text-xs text-muted-foreground">Base URL {described?.described?.baseUrl ? `(the document says ${described.described.baseUrl})` : ""}</span>
        <input className={cn(field, "font-mono")} value={t.baseUrl} onChange={(e) => setT({ ...t, baseUrl: e.target.value })} placeholder={described?.described?.baseUrl || "https://api.example.com/v1"} data-testid="http-base" />
      </label>
      {ops.length > 0 && (
        <div className="space-y-1" data-testid="http-operations">
          <div className="text-xs text-muted-foreground">Operations ({chosen.size === 0 ? "all" : chosen.size} chosen)</div>
          <div className="max-h-48 space-y-0.5 overflow-y-auto rounded-md border p-2">
            {ops.map((o) => (
              <label key={o.id} className="flex items-center gap-2 text-xs">
                <input type="checkbox" checked={chosen.size === 0 || chosen.has(o.id)} onChange={(e) => toggle(o.id, e.target.checked)} />
                <code className="w-14 shrink-0">{o.http?.method}</code>
                <code className="shrink-0">{o.http?.path}</code>
                <span className="truncate text-muted-foreground">{o.description}</span>
              </label>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}

function Preview({ described, functions, clash }: { described: Described | null; functions: CustomFunction[]; clash: CustomFunction[] }) {
  if (!described) return <div className="text-xs text-muted-foreground">Reading…</div>;
  if (!described.ok) return <Outcome ok={false} text={described.error ?? "It can't be read."} />;
  return (
    <div className="space-y-1" data-testid="custom-preview">
      <div className="text-xs font-medium">Tools it makes ({functions.length})</div>
      {functions.length === 0 && <div className="text-xs text-muted-foreground">None yet: a tool is a top-level function whose name doesn't start with “_”.</div>}
      {functions.map((f) => (
        <details key={f.name} className="rounded-md border px-2 py-1 text-xs">
          <summary className="cursor-pointer">
            <code>{f.name}</code> <span className="text-muted-foreground">{f.description}</span>
            {clash.includes(f) && <span className="ml-2 text-destructive">a tool with this name exists</span>}
          </summary>
          <pre className="mt-1 overflow-x-auto text-[11px]">{JSON.stringify(f.parameters, null, 2)}</pre>
        </details>
      ))}
    </div>
  );
}

function Values({ settings, values, onChange }: { settings: CustomSetting[]; values: Record<string, unknown>; onChange: (v: Record<string, unknown>) => void }) {
  return (
    <div className="space-y-1.5 rounded-md border p-2" data-testid="custom-values">
      <div className="text-xs font-medium">Settings</div>
      {settings.map((s) => {
        const v = values[s.name];
        const isSecretSet = typeof v === "object" && v !== null && "secret" in v;
        return (
          <label key={s.name} className="flex flex-wrap items-center gap-2 text-xs">
            <code className="w-32">{s.name}</code>
            {s.type === "bool" ? (
              <input type="checkbox" checked={Boolean(v ?? s.default)} onChange={(e) => onChange({ ...values, [s.name]: e.target.checked })} />
            ) : (
              <input
                className={cn(field, "w-64")}
                type={s.type === "secret" ? "password" : s.type === "int" ? "number" : "text"}
                value={isSecretSet ? "" : v === undefined ? "" : String(v)}
                placeholder={isSecretSet ? "(set: type to replace)" : s.default !== undefined ? String(s.default) : ""}
                onChange={(e) => onChange({ ...values, [s.name]: s.type === "int" && e.target.value !== "" ? Number(e.target.value) : e.target.value })}
              />
            )}
            <span className="text-muted-foreground">{s.description}</span>
          </label>
        );
      })}
    </div>
  );
}

function Tester({ tool, functions }: { tool: CustomTool; functions: CustomFunction[] }) {
  const [fn, setFn] = useState(functions[0]?.name ?? "");
  const f = functions.find((x) => x.name === fn) ?? functions[0];
  const [args, setArgs] = useState(() => JSON.stringify(sampleArgs(f), null, 2));
  const [out, setOut] = useState<{ ok: boolean; text: string } | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    if (f) setArgs(JSON.stringify(sampleArgs(f), null, 2));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [fn]);
  const run = () => {
    let parsed: unknown;
    try {
      parsed = JSON.parse(args || "{}");
    } catch (e) {
      setOut({ ok: false, text: `The arguments aren't JSON: ${(e as Error).message}` });
      return;
    }
    setBusy(true);
    toolsApi
      .test(tool, f.name, parsed)
      .then((r) => setOut(r.ok ? { ok: true, text: `${r.result ?? ""}\n\n(${r.ms} ms)` } : { ok: false, text: r.error ?? "Failed." }))
      .catch((e: Error) => setOut({ ok: false, text: e.message }))
      .finally(() => setBusy(false));
  };
  return (
    <div className="space-y-2 rounded-md border p-2" data-testid="custom-tester">
      <div className="flex items-center gap-2 text-xs">
        <span className="font-medium">Test</span>
        <select className={cn(field, "w-56")} value={f?.name} onChange={(e) => setFn(e.target.value)} data-testid="custom-test-fn">
          {functions.map((x) => (
            <option key={x.name}>{x.name}</option>
          ))}
        </select>
        <Button size="sm" variant="outline" disabled={busy} onClick={run} data-testid="custom-test">
          {busy ? <Loader2 className="animate-spin" /> : <FlaskConical />} Run
        </Button>
      </div>
      <textarea className={cn(area, "h-24")} value={args} onChange={(e) => setArgs(e.target.value)} data-testid="custom-test-args" />
      {out && <Outcome ok={out.ok} text={out.text} />}
    </div>
  );
}
