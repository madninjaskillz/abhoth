// Keep-in-RAM staging (0.16.81): the admin view of a server's RAM stage area (`GET
// /admin/api/stage`) and the model page's line about a file kept in RAM. Plain functions, so
// node tests cover them.

/** `[servers.X.ram_stage]`. */
export interface StageArea {
  path: string;
  size_gib: number;
  min_free_gib: number;
  copy_streams: number;
}

export type StageFileState = "in-ram" | "copying" | "on-disk" | "unchecked" | "missing";

export interface StagedFile {
  path: string;
  dir: string;
  name: string;
  model: string;
  engine: string;
  source: string;
  sourceBytes?: number | null;
  state: StageFileState;
  bytes?: number | null;
  copiedBytes?: number | null;
  sha256?: string | null;
  verified?: boolean | null;
  lastUsed?: number | null;
  stagedAt?: number | null;
  copySeconds?: number | null;
  verifySeconds?: number | null;
  inUse: boolean;
}

export interface StageServerView {
  server: string;
  configured: boolean;
  area?: StageArea;
  error?: string;
  mounted?: string | null;
  sizeBytes?: number;
  usedBytes?: number;
  memAvailable?: number;
  memTotal?: number;
  files?: StagedFile[];
  other?: { path: string; kind: string; bytes: number; target?: string | null }[];
}

/** An artifact's `stage` setting, as the inventory lists it. */
export interface StageSetting {
  from: string;
  ram: string[];
  link?: string[];
}

const GIB = 1024 ** 3;

/** Bytes as GB (decimal, one place), the unit the job's progress lines use. */
export function fmtGB(b?: number | null): string {
  if (b == null) return "–";
  return `${(b / 1e9).toFixed(1)} GB`;
}

/** The area's use: what the tmpfs holds against its cap, and the RAM left over the floor. */
export function stageUsage(v: StageServerView): { used: number; cap: number; pct: number; ramOver: number | null; underFloor: boolean } {
  const cap = (v.area?.size_gib ?? 0) * GIB;
  const used = v.usedBytes ?? 0;
  const floor = (v.area?.min_free_gib ?? 0) * GIB;
  const ramOver = v.memAvailable == null ? null : v.memAvailable - floor;
  return { used, cap, pct: cap > 0 ? Math.min(100, Math.round((used / cap) * 100)) : 0, ramOver, underFloor: ramOver != null && ramOver < 0 };
}

/** What a staged file's state means, in words. */
export function stateLabel(f: StagedFile): string {
  switch (f.state) {
    case "in-ram":
      return f.verified ? "in RAM, SHA-256 checked" : "in RAM (no SHA256SUMS to check)";
    case "copying": {
      const of = f.sourceBytes ? ` of ${fmtGB(f.sourceBytes)}` : "";
      return `copying ${fmtGB(f.copiedBytes)}${of}`;
    }
    case "on-disk":
      return "read from disk (staging failed)";
    case "unchecked":
      return "in RAM, not checked yet";
    default:
      return "not staged (the next start copies it)";
  }
}

/** Only a copy no running engine needs, and that is there, can be evicted. */
export function canEvict(f: StagedFile): boolean {
  return !f.inUse && (f.state === "in-ram" || f.state === "unchecked" || f.state === "copying");
}

/** "3 min ago", "2 h ago", "4 d ago" (ms epoch; `now` for tests). */
export function agoMs(t?: number | null, now = Date.now()): string {
  if (!t) return "never";
  const s = Math.max(0, Math.round((now - t) / 1000));
  if (s < 90) return "just now";
  if (s < 90 * 60) return `${Math.round(s / 60)} min ago`;
  if (s < 36 * 3600) return `${Math.round(s / 3600)} h ago`;
  return `${Math.round(s / 86400)} d ago`;
}

/** The model page's line for a file kept in RAM. */
export function stageSummary(s: StageSetting): string {
  const what = s.ram.includes("*") ? "every file of the set" : s.ram.join(", ");
  return `kept in RAM: ${what} (copied from ${s.from} before the engine starts)`;
}

/** Copy speed of the last copy, when known. */
export function copyRate(f: StagedFile): string | null {
  if (!f.copySeconds || !f.bytes) return null;
  return `${Math.round(f.bytes / 1e6 / Math.max(1, f.copySeconds))} MB/s`;
}
