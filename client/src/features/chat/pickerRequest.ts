// `/model` with no name opens the model picker (StatusStrip.tsx ModelChip) of the tab it was
// typed in: a counter per project the chip watches.
import { create } from "zustand";

export const useModelPickerRequest = create<{ asked: Record<string, number>; open: (pid: string) => void }>((set) => ({
  asked: {},
  open: (pid) => set((s) => ({ asked: { ...s.asked, [pid]: (s.asked[pid] ?? 0) + 1 } })),
}));
