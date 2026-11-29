// "Send images to" (plain TS, tested in node): where generate_image sends its work. In router
// mode: the Sothoth Router (it picks the engine, or one of its engines preferred), a Local Engine
// exposed as a tool, or a custom server URL (`imageGen`, on). In Local Engines mode: the kind's
// default engine or one picked. The server says what is in effect now (GET /api/image-target)
// and flags a custom server that is the retired :8189 image shim or doesn't answer; nothing is
// changed until the user picks.

export interface ImageTarget {
  mode: "router" | "local";
  /** "router" | "custom" | "local:<id>" | "default" (Local Engines mode, no pick). */
  sendTo: string;
  custom: { url: string; enabled: boolean };
  problem?: { kind: "retired" | "unreachable"; message: string } | null;
}

export interface SendToOption {
  value: string;
  label: string;
  group?: "Sothoth Router engines" | "Local Engines";
}

export const ROUTER = "router";
export const CUSTOM = "custom";
export const DEFAULT = "default";

/** The options, in order. Router targets are `server/card/engine` hints; locals are Local Engine ids. */
export function sendToOptions(t: ImageTarget, routerTargets: { id: string; label: string }[], locals: { id: string; title: string }[]): SendToOption[] {
  const out: SendToOption[] = [];
  if (t.mode === "router") {
    out.push({ value: ROUTER, label: "Sothoth Router (it picks the engine)" });
    for (const c of routerTargets) out.push({ value: c.id, label: c.label, group: "Sothoth Router engines" });
  } else {
    out.push({ value: DEFAULT, label: "Local Engines' default image engine" });
  }
  for (const l of locals) out.push({ value: `local:${l.id}`, label: l.title, group: "Local Engines" });
  if (t.mode === "router") out.push({ value: CUSTOM, label: "Custom server (URL)" });
  return out;
}

/** What the select shows: the router with one of its engines preferred shows that engine. */
export function currentValue(t: ImageTarget, preference: string | undefined): string {
  if (t.sendTo === ROUTER && preference && !preference.startsWith("local:")) return preference;
  return t.sendTo;
}

/**
 * The change a pick makes: `imageGen.enabled` (null: left alone) and the image preference (""
 * clears it). Only router mode touches `imageGen`: off for anything but Custom server.
 */
export function changesFor(t: ImageTarget, value: string): { imageGenEnabled: boolean | null; preference: string } {
  if (t.mode !== "router") return { imageGenEnabled: null, preference: value === DEFAULT ? "" : value };
  if (value === CUSTOM) return { imageGenEnabled: true, preference: "" };
  return { imageGenEnabled: false, preference: value === ROUTER ? "" : value };
}

/** The warning over a custom server that won't work, or "" when there is none. */
export function problemText(t: ImageTarget | undefined): string {
  if (!t?.problem || t.sendTo !== CUSTOM) return "";
  return `Images go to ${t.custom.url}. ${t.problem.message}`;
}
