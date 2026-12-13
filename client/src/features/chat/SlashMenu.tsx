// The slash-command menu over the prompt box (slashCommands.ts): shown while the box holds `/`
// and a partial command name. The prompt box keeps the focus; its keys drive the menu
// (useSlashMenu.onKey): arrows move, Tab or Enter picks, Escape closes.
import { useEffect, useState, type KeyboardEvent } from "react";
import { SquareSlash } from "lucide-react";
import { cn } from "@/lib/utils";
import { completion, isExact, matchCommands, menuQuery, type SlashCommand } from "./slashCommands";

export interface SlashMenuState {
  open: boolean;
  items: SlashCommand[];
  active: number;
  /** Put `c` in the prompt box (a click on its row). */
  pick: (c: SlashCommand) => void;
  /**
   * The prompt box's keydown while the menu is open: true when the menu took the key (the box
   * must not act on it). Enter on a command typed out in full is left to the box (it runs).
   */
  onKey: (e: KeyboardEvent) => boolean;
}

export function useSlashMenu(text: string, setText: (t: string) => void): SlashMenuState {
  const query = menuQuery(text);
  const items = query === null ? [] : matchCommands(query);
  const [active, setActive] = useState(0);
  // Escape closes it until the box no longer starts a command.
  const [dismissed, setDismissed] = useState(false);
  useEffect(() => {
    if (query === null) setDismissed(false);
    setActive(0);
  }, [query]);
  const open = !dismissed && items.length > 0;
  const at = Math.min(active, Math.max(0, items.length - 1));
  const pick = (c: SlashCommand) => setText(completion(c));
  const onKey = (e: KeyboardEvent): boolean => {
    if (!open) return false;
    const go = (n: number) => {
      e.preventDefault();
      setActive((n + items.length) % items.length);
      return true;
    };
    switch (e.key) {
      case "ArrowDown":
        return go(at + 1);
      case "ArrowUp":
        return go(at - 1);
      case "Escape":
        e.preventDefault();
        setDismissed(true);
        return true;
      case "Tab":
        if (e.shiftKey) return false;
        e.preventDefault();
        pick(items[at]);
        return true;
      case "Enter":
        if (e.shiftKey || e.nativeEvent.isComposing) return false;
        if (query !== null && isExact(items[at], query)) return false;
        e.preventDefault();
        pick(items[at]);
        return true;
      default:
        return false;
    }
  };
  return { open, items, active: at, pick, onKey };
}

export function SlashMenu({ menu, id }: { menu: SlashMenuState; id: string }) {
  if (!menu.open) return null;
  return (
    <div
      id={id}
      className="absolute bottom-full left-0 z-50 mb-2 w-[24rem] max-w-[calc(100vw-2rem)] rounded-md border bg-panel p-1 text-xs text-foreground shadow-lg"
      role="listbox"
      aria-label="Commands"
      data-testid="slash-menu"
    >
      <div className="flex items-center gap-1.5 px-2 pb-1 pt-0.5 text-[10px] font-medium uppercase tracking-wide text-muted-foreground">
        <SquareSlash className="size-3 text-primary" aria-hidden />
        Commands
        <span className="ml-auto normal-case tracking-normal">↑↓ choose · Tab or Enter pick · Esc close</span>
      </div>
      {menu.items.map((c, i) => (
        <button
          key={c.name}
          id={`${id}-${c.name}`}
          type="button"
          role="option"
          aria-selected={i === menu.active}
          tabIndex={-1}
          // Keep the focus in the prompt box.
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => menu.pick(c)}
          className={cn("flex w-full items-start gap-2 rounded px-2 py-1.5 text-left hover:bg-accent", i === menu.active && "bg-accent")}
          data-testid={`slash-item-${c.name}`}
        >
          <span className="shrink-0 font-mono font-semibold text-primary">/{c.name}</span>
          <span className="min-w-0 flex-1">
            {c.args && <span className="mr-1.5 font-mono text-muted-foreground">{c.args}</span>}
            <span className="text-muted-foreground">{c.description}</span>
          </span>
        </button>
      ))}
    </div>
  );
}
