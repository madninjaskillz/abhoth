// The image viewer's zoom and pan (ZoomImage.tsx). `scale` 1 is the image fitted to the box;
// x and y move its centre from the box's centre, in screen pixels.

export interface View { scale: number; x: number; y: number }
export interface Size { w: number; h: number }

export const FITTED: View = { scale: 1, x: 0, y: 0 };

/** The scale that shows one image pixel per screen pixel. */
export function actualScale(fitted: Size, natural: Size): number {
  return fitted.w > 0 && natural.w > 0 ? natural.w / fitted.w : 1;
}

/** At least 8x the fitted size, and always up to 8x the image's real size. */
export function maxScale(fitted: Size, natural: Size): number {
  return Math.max(8, 8 * actualScale(fitted, natural));
}

/** Keeps the image over the box: centred on a side it doesn't fill, no gap on one it does. */
export function clampView(v: View, fitted: Size, box: Size): View {
  const lim = (img: number, b: number) => Math.max(0, (img * v.scale - b) / 2);
  const mx = lim(fitted.w, box.w);
  const my = lim(fitted.h, box.h);
  const clamp = (n: number, m: number) => (m === 0 ? 0 : Math.min(m, Math.max(-m, n)));
  return { scale: v.scale, x: clamp(v.x, mx), y: clamp(v.y, my) };
}

/** Zooms to `scale`, keeping the point (px, py) of the box (from its centre) where it is. */
export function zoomTo(v: View, scale: number, px: number, py: number, fitted: Size, natural: Size, box: Size): View {
  const s = Math.min(maxScale(fitted, natural), Math.max(1, scale));
  const k = s / v.scale;
  return clampView({ scale: s, x: px - (px - v.x) * k, y: py - (py - v.y) * k }, fitted, box);
}

/** What a double click does: back to fitted when zoomed, else the real size (or 2x if that is no bigger). */
export function toggledScale(v: View, fitted: Size, natural: Size): number {
  if (v.scale > 1.01) return 1;
  const a = actualScale(fitted, natural);
  return a > 1.1 ? a : 2;
}
