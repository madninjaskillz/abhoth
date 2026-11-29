// The Tools tab's calls to /api/admin/tools (admins; docs/design/TOOLS.md).
import { csrfHeaders } from "@/lib/auth";
import type { CatalogTool, CustomTool, Mode, ToolsDoc, Unlisted } from "./toolsModel";

export * from "./toolsModel";

export const TOOLS_KEY = ["admin-tools"];

async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  const res = await fetch(`/api/admin/tools${path}`, {
    method,
    credentials: "same-origin",
    headers: { ...(body === undefined ? {} : { "Content-Type": "application/json" }), ...(method === "GET" ? {} : csrfHeaders()) },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await res.text();
  let data: unknown;
  try {
    data = text ? JSON.parse(text) : undefined;
  } catch {
    data = text;
  }
  if (!res.ok) {
    const d = (data ?? {}) as { error?: string };
    throw new Error(typeof d.error === "string" ? d.error : res.statusText);
  }
  return data as T;
}

const enc = encodeURIComponent;

export interface Described {
  ok: boolean;
  error?: string;
  described?: {
    description?: string;
    functions: CustomTool["functions"];
    settings?: Record<string, { type?: string; description?: string; default?: unknown }>;
    operations?: { id: string; name: string; description: string; http?: { method?: string; path?: string } }[];
    baseUrl?: string;
    sandboxed?: boolean;
  };
}

export const toolsApi = {
  get: () => call<ToolsDoc>("GET", ""),
  createSet: (name: string, copyFrom?: string) => call<unknown>("POST", "/sets", { name, copyFrom }),
  updateSet: (name: string, b: { modes?: Record<string, Mode | null>; unlisted?: Unlisted; rename?: string }) => call<unknown>("PUT", `/sets/${enc(name)}`, b),
  deleteSet: (name: string) => call<unknown>("DELETE", `/sets/${enc(name)}`),
  projectSet: (pid: string, set: string | null) => call<unknown>("PUT", `/projects/${enc(pid)}`, { set }),
  assign: (b: { defaultSet?: string | null; modelSets?: Record<string, string | null> }) => call<unknown>("PUT", "/assign", b),
  describe: (t: CustomTool) => call<Described>("POST", "/custom/describe", t),
  test: (tool: CustomTool, fn: string, args: unknown) => call<{ ok: boolean; result?: string; error?: string; ms?: number }>("POST", "/custom/test", { tool, function: fn, args }),
  saveCustom: (t: CustomTool) => call<unknown>("PUT", `/custom/${enc(t.id)}`, t),
  deleteCustom: (id: string) => call<unknown>("DELETE", `/custom/${enc(id)}`),
  saveMcp: (name: string, b: { command: string; args: string[]; env: Record<string, unknown>; enabled: boolean }) => call<unknown>("PUT", `/mcp/${enc(name)}`, b),
  deleteMcp: (name: string) => call<unknown>("DELETE", `/mcp/${enc(name)}`),
  testMcp: (name: string, b?: { command: string; args: string[]; env: Record<string, unknown>; enabled: boolean }) =>
    call<{ ok: boolean; tools?: CatalogTool[]; error?: string }>("POST", `/mcp/${enc(name)}/test`, b),
};

/** Model names known elsewhere: the Sothoth Router's (when connected) and Local Engines' LLM models. */
export async function otherModels(): Promise<string[]> {
  const out: string[] = [];
  const add = (m: unknown) => {
    if (typeof m === "string" && m && !out.includes(m)) out.push(m);
  };
  try {
    const r = await fetch("/api/settings/connection/models", { credentials: "same-origin" });
    if (r.ok) {
      const d = (await r.json()) as { models?: { id?: string; name?: string }[] };
      for (const m of d.models ?? []) add(m.id ?? m.name);
    }
  } catch {
    /* not connected to a router */
  }
  try {
    const r = await fetch("/api/machine/local-engines", { credentials: "same-origin" });
    if (r.ok) {
      const d = (await r.json()) as { endpoints?: { kind?: string; models?: string[] }[] };
      for (const e of d.endpoints ?? []) if (e.kind === "llm") for (const m of e.models ?? []) add(m);
    }
  } catch {
    /* no machine here */
  }
  return out;
}
