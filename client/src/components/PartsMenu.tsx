// The header's Parts menu (admins): the other parts of this Abhoth, on this server's own origin
// (crates/orca-webui/src/webparts.rs), so a Docker setup needs only the web port published.
import { useEffect, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { ExternalLink, LayoutGrid } from "lucide-react";
import { api } from "@/lib/api";
import { isAdmin } from "@/lib/auth";
import { opensInApp, overall, statusDot, statusText, type LauncherPart } from "@/lib/parts";
import { Tip, menuRow } from "@/components/ui/misc";
import { cn } from "@/lib/utils";

export function PartsMenu({ narrow, menu, onGlance }: { narrow: boolean; menu?: boolean; onGlance?: () => void }) {
  const admin = isAdmin();
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLSpanElement>(null);
  const q = useQuery({ queryKey: ["parts-launcher"], queryFn: api.partsLauncher, enabled: admin, staleTime: 15000, refetchInterval: open ? 10000 : 60000, retry: false });
  useEffect(() => {
    if (!open) return;
    void q.refetch();
    const onPress = (e: PointerEvent) => {
      if (!ref.current?.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && setOpen(false);
    document.addEventListener("pointerdown", onPress, true);
    document.addEventListener("keydown", onKey, true);
    return () => {
      document.removeEventListener("pointerdown", onPress, true);
      document.removeEventListener("keydown", onKey, true);
    };
  }, [open]);
  const parts = q.data?.parts ?? [];
  if (!admin || parts.length === 0) return null;
  const worst = overall(parts);
  const rows = parts.map((p) => <PartRow key={p.id} part={p} onGlance={onGlance} onChosen={() => setOpen(false)} />);
  if (menu) {
    return (
      <div className="mt-0.5 flex flex-col gap-0.5 border-t pt-1" data-testid="parts-menu">
        <div className="px-3 pt-1 text-[11px] uppercase tracking-wide text-muted-foreground">Parts</div>
        {rows}
      </div>
    );
  }
  return (
    <span ref={ref} className="relative flex shrink-0 items-center text-xs" data-testid="parts-menu">
      <Tip label="Parts: Sothoth Router, ComfyUI, Nodens and more, on this address">
        <button
          className={cn("relative flex items-center gap-1 self-center rounded-md px-2 py-1 text-muted-foreground hover:bg-accent hover:text-foreground", open && "bg-accent text-foreground")}
          onClick={() => setOpen((o) => !o)}
          aria-haspopup="menu"
          aria-expanded={open}
          data-testid="parts-menu-button"
        >
          <LayoutGrid className="size-4" />
          {!narrow && <span>Parts</span>}
          {worst && worst !== "up" && <span className={cn("absolute right-0.5 top-0.5 size-1.5 rounded-full", statusDot(worst))} aria-hidden />}
        </button>
      </Tip>
      {open && (
        <div className="absolute right-0 top-full z-50 mt-1 flex w-80 max-w-[calc(100vw-1rem)] flex-col gap-0.5 rounded-md border bg-panel p-1 shadow-lg" role="menu" data-testid="parts-menu-list">
          <div className="px-3 pb-1 pt-1.5 text-[11px] text-muted-foreground">Open on this address; no other port needed.</div>
          {rows}
        </div>
      )}
    </span>
  );
}

function PartRow({ part, onGlance, onChosen }: { part: LauncherPart; onGlance?: () => void; onChosen: () => void }) {
  const inApp = opensInApp(part) && !!onGlance;
  const body = (
    <>
      <span className="flex size-4 shrink-0 items-center justify-center" title={statusText(part.status)}>
        <span className={cn("size-2 rounded-full", statusDot(part.status))} />
        <span className="sr-only">{statusText(part.status)}</span>
      </span>
      <span className="flex min-w-0 flex-1 flex-col items-start text-left">
        <span className="text-sm text-foreground">{part.name}</span>
        <span className="w-full truncate text-[11px] text-muted-foreground">{part.detail || part.description}</span>
      </span>
      {!inApp && <ExternalLink className="size-3.5 shrink-0 text-muted-foreground" aria-hidden />}
    </>
  );
  const choose = () => {
    onChosen();
    if (inApp) onGlance?.();
    else window.open(part.url, "_blank", "noopener");
  };
  return (
    <button role="menuitem" className={cn(menuRow, "py-1.5")} onClick={choose} data-testid={`part-${part.id}`} data-status={part.status} data-url={part.url}>
      {body}
    </button>
  );
}
