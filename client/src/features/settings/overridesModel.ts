// Project overrides (D157): every setting is global; a project overrides only a few (its model,
// agent mode, engine, approvals, and what features register, such as tool sets), listed in one
// short "This project" list. Pure (no imports), so plain node can test it
// (test/overridesModel.test.ts).

export type Backing = "engine" | "profile" | "mode" | "setting" | "value";

/** A key a project may override, and why. */
export interface Overridable {
  key: string;
  label: string;
  why: string;
  /** The settings tab it lives on. */
  tab: string;
  backing: Backing;
}

export interface Override {
  key: string;
  label: string;
  tab: string;
  backing: Backing;
  value: unknown;
  display: string;
  globalDisplay: string;
}

/** A value this project kept from before, for a key that is global now. */
export interface Dormant {
  key: string;
  label: string;
  /** A setting this build knows (it can be made global). */
  known: boolean;
  value: unknown;
  display: string;
  globalDisplay: string | null;
}

export interface OverridesDoc {
  overridable: Overridable[];
  overrides: Override[];
  dormant: Dormant[];
}

/** Picked in the chat footer, not on a settings row. */
export const FOOTER_CHOICES: Backing[] = ["engine", "profile", "mode"];

/** Whether a settings row gets an "Override for this project" button. */
export function rowOverridable(doc: OverridesDoc | undefined, key: string): boolean {
  return !!doc?.overridable.some((o) => o.key === key && o.backing === "setting");
}

export function overrideOf(doc: OverridesDoc | undefined, key: string): Override | undefined {
  return doc?.overrides.find((o) => o.key === key);
}

/** How a reset is worded for each kind. */
export function resetLabel(o: Pick<Override, "backing">): string {
  return FOOTER_CHOICES.includes(o.backing) ? "Use the global choice" : "Reset to global";
}

/** The line under the "This project" heading. */
export function summary(doc: OverridesDoc | undefined, project: string): string {
  const n = doc?.overrides.length ?? 0;
  if (!doc) return "";
  if (n === 0) return `${project} uses the global settings.`;
  return `${project} overrides ${n} setting${n === 1 ? "" : "s"}; everything else is global.`;
}

/** The overridable settings a project hasn't overridden yet, by tab, for the empty list's links. */
export function notYet(doc: OverridesDoc | undefined): { tab: string; labels: string[] }[] {
  if (!doc) return [];
  const out: { tab: string; labels: string[] }[] = [];
  for (const o of doc.overridable) {
    if (o.backing !== "setting" || doc.overrides.some((x) => x.key === o.key)) continue;
    const t = out.find((x) => x.tab === o.tab);
    if (t) t.labels.push(o.label);
    else out.push({ tab: o.tab, labels: [o.label] });
  }
  return out;
}
