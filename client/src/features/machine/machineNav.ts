// Opening This Machine (the framed /machine.html in the settings) at one of its tabs.
import { openSettings } from "@/features/settings/settingsNav";

export const MACHINE_TABS = ["inventory", "running", "manual", "store", "sharing"] as const;
export type MachineTab = (typeof MACHINE_TABS)[number];

let next: MachineTab | null = null;
const listeners = new Set<(t: MachineTab) => void>();

/** Settings → This Machine, at `tab`. */
export function openMachine(tab: MachineTab = "inventory") {
  next = tab;
  for (const l of listeners) l(tab);
  openSettings("machine");
}

/** The tab asked for (once), for the frame's first address. */
export function takeMachineTab(): MachineTab | null {
  const t = next;
  next = null;
  return t;
}

export function onMachineTab(l: (t: MachineTab) => void): () => void {
  listeners.add(l);
  return () => listeners.delete(l);
}

/** The tab a /machine.html#<tab> address names (none: the first). */
export function machineTabOf(hash: string): MachineTab | null {
  const t = hash.replace(/^#/, "");
  return (MACHINE_TABS as readonly string[]).includes(t) ? (t as MachineTab) : null;
}
