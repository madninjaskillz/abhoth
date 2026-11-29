// Opening This Machine (the framed /machine.html in the settings) at one of its tabs.
import { openSettings } from "@/features/settings/settingsNav";

export const MACHINE_TABS = ["inventory", "running", "manual", "store", "sharing"] as const;
export type MachineTab = (typeof MACHINE_TABS)[number];

let next: string | null = null;
const listeners = new Set<(t: string) => void>();

/** Settings → This Machine, at `tab` (the store filtered to `kind`: `#store/tts`). */
export function openMachine(tab: MachineTab = "inventory", kind?: string) {
  next = kind ? `${tab}/${kind}` : tab;
  for (const l of listeners) l(next);
  openSettings("machine");
}

/** The address asked for (once), for the frame's first address: `store` or `store/tts`. */
export function takeMachineTab(): string | null {
  const t = next;
  next = null;
  return t;
}

export function onMachineTab(l: (t: string) => void): () => void {
  listeners.add(l);
  return () => listeners.delete(l);
}

/** The tab a /machine.html#<tab> address names (none: the first). */
export function machineTabOf(hash: string): MachineTab | null {
  const t = hash.replace(/^#/, "").split("/")[0];
  return (MACHINE_TABS as readonly string[]).includes(t) ? (t as MachineTab) : null;
}

/** The kind a `#store/<kind>` address filters the store to. */
export function machineKindOf(hash: string): string | null {
  const m = /^#?[a-z]+\/([a-z]+)$/.exec(hash);
  return m ? m[1] : null;
}
