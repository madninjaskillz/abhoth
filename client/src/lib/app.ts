// The phone app (D160): the Android app shows this client through its local proxy
// (mobile/src-tauri/src/proxy.rs), which adds the device key, and sets `window.abhothApp`.
// `?mobile=1` (remembered) shows the phone layout in a browser too, for development.

declare global {
  interface Window {
    abhothApp?: { platform: string; version: string };
    /** The Android side's bridge (mobile/android/kotlin/AbhothBridge.kt). */
    AbhothNative?: {
      saveMedia(path: string, mime: string, name: string): string;
      shareMedia(path: string, mime: string): string;
    };
  }
}

export function isApp(): boolean {
  if (window.abhothApp) return true;
  try {
    const q = new URLSearchParams(location.search).get("mobile");
    if (q === "1") localStorage.setItem("abhoth.mobile", "1");
    if (q === "0") localStorage.removeItem("abhoth.mobile");
    return localStorage.getItem("abhoth.mobile") === "1";
  } catch {
    return false;
  }
}

/** In the app (its local proxy and /local/* calls exist). */
export const inAndroidApp = () => !!window.abhothApp;

// ---- the router's API through the web UI (/api/router/v1, router_user.rs) ----

export class RouterError extends Error {
  status: number;
  type?: string;
  constructor(message: string, status: number, type?: string) {
    super(message);
    this.status = status;
    this.type = type;
  }
}

async function fail(r: Response): Promise<never> {
  let msg = `HTTP ${r.status}`;
  let type: string | undefined;
  try {
    const j = await r.json();
    const e = j?.error;
    msg = (typeof e === "string" ? e : e?.message) || msg;
    type = typeof e === "object" ? e?.type : undefined;
  } catch {
    /* not JSON */
  }
  throw new RouterError(msg, r.status, type);
}

export async function routerFetch(path: string, init?: RequestInit): Promise<Response> {
  const r = await fetch(`/api/router/v1/${path}`, { credentials: "same-origin", ...init });
  if (!r.ok) await fail(r);
  return r;
}

export interface RouterModel {
  id: string;
  kind?: string;
}

export async function routerModels(): Promise<RouterModel[]> {
  const j = await (await routerFetch("models")).json();
  return (j?.data ?? []) as RouterModel[];
}

/** Chat models only (the list mixes in media models, marked by kind). */
export function chatModels(list: RouterModel[]): string[] {
  return list.filter((m) => !m.kind || m.kind === "chat" || m.kind === "llm").map((m) => m.id);
}

export async function transcribe(wav: Blob, signal?: AbortSignal): Promise<string> {
  const f = new FormData();
  f.append("file", wav, "speech.wav");
  f.append("model", "auto");
  const j = await (await routerFetch("audio/transcriptions", { method: "POST", body: f, signal })).json();
  return String(j?.text ?? "").trim();
}

export async function speak(text: string, signal?: AbortSignal): Promise<Blob> {
  const r = await routerFetch("audio/speech", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ model: "auto", input: text, response_format: "mp3" }),
    signal,
  });
  return r.blob();
}

export interface ChatMessage {
  role: "system" | "user" | "assistant";
  content: string;
}

export async function chat(model: string, messages: ChatMessage[], signal?: AbortSignal): Promise<{ text: string; model: string }> {
  const r = await routerFetch("chat/completions", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ model, messages, stream: false }),
    signal,
  });
  const j = await r.json();
  return { text: String(j?.choices?.[0]?.message?.content ?? "").trim(), model: r.headers.get("x-abhoth-model") || j?.model || model };
}

function b64ToBlob(b64: string, mime: string): Blob {
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return new Blob([bytes], { type: mime });
}

export type MediaKind = "image" | "music" | "video";

export interface MediaAsk {
  kind: MediaKind;
  prompt: string;
  /** Music and video: seconds. */
  seconds?: number;
  /** Image and video: "WxH". */
  size?: string;
}

export interface MediaResult {
  blob: Blob;
  mime: string;
  model: string;
}

export async function makeMedia(a: MediaAsk, signal?: AbortSignal): Promise<MediaResult> {
  const json = (body: unknown): RequestInit => ({
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
    signal,
  });
  if (a.kind === "music") {
    const r = await routerFetch("audio/music", json({ prompt: a.prompt, seconds: a.seconds ?? 30 }));
    const blob = await r.blob();
    return { blob, mime: blob.type || "audio/mpeg", model: r.headers.get("x-abhoth-model") || "music" };
  }
  const path = a.kind === "image" ? "images/generations" : "video/generations";
  const body = a.kind === "image"
    ? { prompt: a.prompt, model: "auto", size: a.size, response_format: "b64_json", n: 1 }
    : { prompt: a.prompt, model: "auto", size: a.size, seconds: a.seconds ?? 5 };
  const r = await routerFetch(path, json(body));
  const j = await r.json();
  const d = j?.data?.[0];
  if (!d?.b64_json) throw new RouterError("The router answered without a file.", 502);
  const mime = d.mime_type || (a.kind === "image" ? "image/png" : "video/mp4");
  return { blob: b64ToBlob(d.b64_json, mime), mime, model: r.headers.get("x-abhoth-model") || j?.model || a.kind };
}

// ---- the app's own media folder (the local proxy's /local/media) ----

export interface SavedMedia {
  name: string;
  mime: string;
  size: number;
  /** Seconds since 1970. */
  at: number;
  prompt?: string;
  kind?: MediaKind;
}

export async function listSaved(): Promise<SavedMedia[]> {
  if (!inAndroidApp()) return [];
  const r = await fetch("/local/media", { cache: "no-store" });
  if (!r.ok) return [];
  return ((await r.json())?.files ?? []) as SavedMedia[];
}

/** Keeps a result in the app's files (it outlives the screen); the name the proxy chose. */
export async function keep(blob: Blob, ext: string, meta: { prompt: string; kind: MediaKind }): Promise<string | null> {
  if (!inAndroidApp()) return null;
  const q = new URLSearchParams({ ext, prompt: meta.prompt.slice(0, 300), kind: meta.kind });
  const r = await fetch(`/local/media?${q}`, { method: "POST", body: blob, headers: { "content-type": blob.type || "application/octet-stream" } });
  if (!r.ok) return null;
  return String((await r.json())?.name ?? "") || null;
}

export const savedUrl = (name: string) => `/local/media/${encodeURIComponent(name)}`;

export async function forget(name: string): Promise<void> {
  if (inAndroidApp()) await fetch(savedUrl(name), { method: "DELETE" });
}

/** Where the Android side finds a kept file (its files folder). */
async function nativePath(name: string): Promise<string | null> {
  const r = await fetch(`${savedUrl(name)}?where=1`, { cache: "no-store" });
  if (!r.ok) return null;
  return String((await r.json())?.path ?? "") || null;
}

/** Save to the phone's gallery (Pictures, Music or Movies / Abhoth). null: done. */
export async function saveToGallery(name: string, mime: string): Promise<string | null> {
  const n = window.AbhothNative;
  if (!n) return "Saving needs the Android app.";
  const p = await nativePath(name);
  if (!p) return "The file is gone.";
  const r = n.saveMedia(p, mime, name);
  return r === "ok" ? null : r;
}

export async function share(name: string, mime: string): Promise<string | null> {
  const n = window.AbhothNative;
  if (!n) return "Sharing needs the Android app.";
  const p = await nativePath(name);
  if (!p) return "The file is gone.";
  const r = n.shareMedia(p, mime);
  return r === "ok" ? null : r;
}

export const extOf = (mime: string) =>
  mime.includes("png") ? "png" : mime.includes("jpeg") ? "jpg" : mime.includes("webp") ? "webp" : mime.includes("mp4") ? "mp4" : mime.includes("mpeg") ? "mp3" : mime.includes("wav") ? "wav" : "bin";

export const kindOfMime = (mime: string): MediaKind => (mime.startsWith("image/") ? "image" : mime.startsWith("video/") ? "video" : "music");
