// The header's Parts menu (crates/orca-webui/src/webparts.rs): the other parts of this Abhoth
// (Sothoth Router admin, the engine store, ComfyUI, Nodens Supervisor, Glance), each on this
// server's own origin. Plain TypeScript for node --test.

export type PartStatus = "up" | "down" | "restarting" | "unknown";

/** One row of GET /api/parts/launcher. */
export interface LauncherPart {
  id: string;
  name: string;
  description: string;
  /** Same-origin URL ("/sothoth/admin/", "/comfyui/", "/nodens/", "/?glance=1#glance"). */
  url: string;
  status: PartStatus;
  detail: string;
}

export interface LauncherDoc {
  parts: LauncherPart[];
}

/** The status dot's colour class. */
export function statusDot(s: PartStatus): string {
  switch (s) {
    case "up":
      return "bg-success";
    case "restarting":
      return "bg-warning animate-pulse";
    case "down":
      return "bg-destructive";
    default:
      return "bg-muted-foreground/50";
  }
}

/** Words for the status (screen readers, the tooltip). */
export function statusText(s: PartStatus): string {
  return s === "up" ? "running" : s === "restarting" ? "restarting" : s === "down" ? "not reachable" : "unknown";
}

/** The button's own dot: the worst status of all the parts (none: no dot). */
export function overall(parts: LauncherPart[]): PartStatus | null {
  if (parts.length === 0) return null;
  const rank: Record<PartStatus, number> = { up: 0, unknown: 1, restarting: 2, down: 3 };
  return parts.reduce<PartStatus>((w, p) => (rank[p.status] > rank[w] ? p.status : w), "up");
}

/** Parts opened inside the app rather than in a new tab (Glance is a page of the app). */
export function opensInApp(p: LauncherPart): boolean {
  return p.id === "glance";
}
