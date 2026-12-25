import { useCallback, useEffect, useRef, useState } from "react";
import { Maximize, ZoomIn, ZoomOut } from "lucide-react";
import { Button } from "@/components/ui/button";
import { FITTED, actualScale, clampView, maxScale, toggledScale, zoomTo, type Size, type View } from "./zoomModel";

const STEP = 1.4;

/** An image that zooms (wheel, pinch, double click, the buttons, + - 0) and drags when zoomed. */
export function ZoomImage({ url, name }: { url: string; name?: string }) {
  const box = useRef<HTMLDivElement>(null);
  const img = useRef<HTMLImageElement>(null);
  const pointers = useRef(new Map<number, { x: number; y: number }>());
  const [view, setView] = useState<View>(FITTED);
  const [loaded, setLoaded] = useState(false);
  const [failed, setFailed] = useState(false);
  const [dragging, setDragging] = useState(false);

  /** The fitted image, the image itself and the box, in pixels (null until it has loaded). */
  const sizes = useCallback((): { fitted: Size; natural: Size; box: Size } | null => {
    const b = box.current;
    const i = img.current;
    if (!b || !i || !i.naturalWidth || !i.offsetWidth) return null;
    return {
      fitted: { w: i.offsetWidth, h: i.offsetHeight },
      natural: { w: i.naturalWidth, h: i.naturalHeight },
      box: { w: b.clientWidth, h: b.clientHeight },
    };
  }, []);

  /** Zoom to next(view), around a point of the screen (default: the middle). */
  const zoom = useCallback((next: (v: View) => number, at?: { x: number; y: number }) => {
    const s = sizes();
    const r = box.current?.getBoundingClientRect();
    if (!s || !r) return;
    const px = at ? at.x - r.left - r.width / 2 : 0;
    const py = at ? at.y - r.top - r.height / 2 : 0;
    setView((v) => zoomTo(v, next(v), px, py, s.fitted, s.natural, s.box));
  }, [sizes]);

  // React's own wheel listener is passive, so it couldn't stop the page from scrolling or zooming.
  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const dy = e.deltaMode === 1 ? e.deltaY * 33 : e.deltaY;
      // A trackpad pinch arrives as ctrl+wheel with small steps.
      const speed = e.ctrlKey ? 0.01 : 0.002;
      zoom((v) => v.scale * Math.exp(-dy * speed), { x: e.clientX, y: e.clientY });
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, [zoom, failed]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.ctrlKey || e.metaKey || e.altKey) return;
      if (e.key === "+" || e.key === "=") zoom((v) => v.scale * STEP);
      else if (e.key === "-") zoom((v) => v.scale / STEP);
      else if (e.key === "0") setView(FITTED);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [zoom]);

  // A resized window changes the fitted size: keep the image over the box.
  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const ro = new ResizeObserver(() => {
      const s = sizes();
      if (s) setView((v) => clampView(v, s.fitted, s.box));
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, [sizes, failed]);

  const onPointerMove = (e: React.PointerEvent) => {
    const all = pointers.current;
    const was = all.get(e.pointerId);
    if (!was) return;
    const now = { x: e.clientX, y: e.clientY };
    const other = [...all.entries()].find(([id]) => id !== e.pointerId)?.[1];
    all.set(e.pointerId, now);
    if (other) {
      const before = Math.hypot(was.x - other.x, was.y - other.y);
      const after = Math.hypot(now.x - other.x, now.y - other.y);
      if (before > 0) zoom((v) => v.scale * (after / before), { x: (now.x + other.x) / 2, y: (now.y + other.y) / 2 });
      return;
    }
    const s = sizes();
    if (s) setView((v) => clampView({ ...v, x: v.x + now.x - was.x, y: v.y + now.y - was.y }, s.fitted, s.box));
  };
  const onPointerEnd = (e: React.PointerEvent) => {
    pointers.current.delete(e.pointerId);
    setDragging(pointers.current.size > 0);
  };

  if (failed) {
    return <div className="p-6 text-center text-sm text-muted-foreground" data-testid="image-failed">This image couldn't be loaded. It may have been moved or deleted, or be somewhere this page can't read.</div>;
  }
  const s = loaded ? sizes() : null;
  const zoomed = view.scale > 1.01;
  return (
    <div className="flex h-full w-full flex-col">
      <div
        ref={box}
        className="flex min-h-0 flex-1 touch-none select-none items-center justify-center overflow-hidden"
        style={{ cursor: zoomed ? (dragging ? "grabbing" : "grab") : "zoom-in" }}
        onPointerDown={(e) => {
          if (e.button !== 0) return;
          e.currentTarget.setPointerCapture(e.pointerId);
          pointers.current.set(e.pointerId, { x: e.clientX, y: e.clientY });
          setDragging(true);
        }}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerEnd}
        onPointerCancel={onPointerEnd}
        onDoubleClick={(e) => {
          const z = sizes();
          if (z) zoom((v) => toggledScale(v, z.fitted, z.natural), { x: e.clientX, y: e.clientY });
        }}
        data-testid="zoom-box"
      >
        <img
          ref={img}
          src={url}
          alt={name}
          draggable={false}
          onLoad={() => setLoaded(true)}
          onError={() => setFailed(true)}
          className="max-h-full max-w-full object-contain"
          style={{ transform: `translate(${view.x}px, ${view.y}px) scale(${view.scale})` }}
          data-testid="zoom-image"
        />
      </div>
      <div className="flex h-8 shrink-0 items-center gap-1 border-t px-2 text-xs text-muted-foreground">
        {s && <span>{s.natural.w} × {s.natural.h}</span>}
        <span className="ml-auto" />
        <Button size="icon-sm" variant="ghost" disabled={!zoomed} onClick={() => zoom((v) => v.scale / STEP)} aria-label="Zoom out" title="Zoom out (-)" data-testid="zoom-out"><ZoomOut /></Button>
        <span className="w-12 text-center tabular-nums" title="Of the image's real size" data-testid="zoom-level">
          {s ? `${Math.round((view.scale / actualScale(s.fitted, s.natural)) * 100)}%` : ""}
        </span>
        <Button size="icon-sm" variant="ghost" disabled={!s || view.scale >= maxScale(s.fitted, s.natural)} onClick={() => zoom((v) => v.scale * STEP)} aria-label="Zoom in" title="Zoom in (+)" data-testid="zoom-in"><ZoomIn /></Button>
        <Button size="icon-sm" variant="ghost" disabled={!zoomed} onClick={() => setView(FITTED)} aria-label="Fit" title="Fit (0)" data-testid="zoom-fit"><Maximize /></Button>
      </div>
    </div>
  );
}
