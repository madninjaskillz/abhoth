import { useEffect, useRef, useState } from "react";
import { Film, ImageIcon, Loader2, Music, Sparkles, Trash2 } from "lucide-react";
import { extOf, forget, keep, kindOfMime, listSaved, makeMedia, RouterError, savedUrl, type MediaKind, type SavedMedia } from "@/lib/app";
import { MediaFullscreen, type Viewed } from "./MediaFullscreen";
import { cn } from "@/lib/utils";

const KINDS: { id: MediaKind; label: string; icon: typeof ImageIcon; hint: string }[] = [
  { id: "image", label: "Image", icon: ImageIcon, hint: "A lighthouse on a cliff at dusk, oil painting" },
  { id: "music", label: "Music", icon: Music, hint: "Warm lo-fi beat with soft piano, 80 bpm" },
  { id: "video", label: "Video", icon: Film, hint: "Waves rolling onto a beach at sunset, slow pan" },
];

const SIZES: Record<MediaKind, { id: string; label: string }[]> = {
  image: [
    { id: "1024x1024", label: "Square" },
    { id: "768x1344", label: "Portrait" },
    { id: "1344x768", label: "Landscape" },
  ],
  video: [
    { id: "480x832", label: "Portrait" },
    { id: "832x480", label: "Landscape" },
    { id: "640x640", label: "Square" },
  ],
  music: [],
};

const MAKE: Record<MediaKind, string> = { image: "Make an image", music: "Make music", video: "Make a video" };

const LENGTHS: Record<MediaKind, number[]> = { image: [], music: [15, 30, 60], video: [3, 5, 8] };

interface Shown {
  key: string;
  url: string;
  mime: string;
  prompt: string;
  saved: string | null;
  at: number;
}

const fromSaved = (s: SavedMedia): Shown => ({ key: s.name, url: savedUrl(s.name), mime: s.mime, prompt: s.prompt ?? "", saved: s.name, at: s.at });

/**
 * Media (D160): an image, a piece of music or a video from the router (its image, Stable Audio
 * and ComfyUI video routes), kept in the app's files; tap one for fullscreen, share and save.
 */
export function MediaPage() {
  const [kind, setKind] = useState<MediaKind>("image");
  const [prompt, setPrompt] = useState("");
  const [size, setSize] = useState<Record<MediaKind, string>>({ image: "1024x1024", video: "480x832", music: "" });
  const [seconds, setSeconds] = useState<Record<MediaKind, number>>({ image: 0, music: 30, video: 5 });
  const [busy, setBusy] = useState<{ kind: MediaKind; since: number } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [items, setItems] = useState<Shown[]>([]);
  const [viewed, setViewed] = useState<Viewed | null>(null);
  const abort = useRef<AbortController | null>(null);
  const [, tick] = useState(0);

  useEffect(() => {
    void listSaved().then((l) => setItems(l.sort((a, b) => b.at - a.at).map(fromSaved)));
    return () => abort.current?.abort();
  }, []);
  useEffect(() => {
    if (!busy) return;
    const t = setInterval(() => tick((n) => n + 1), 1000);
    return () => clearInterval(t);
  }, [busy]);

  const make = async () => {
    const p = prompt.trim();
    if (!p || busy) return;
    setError(null);
    setBusy({ kind, since: Date.now() });
    abort.current = new AbortController();
    try {
      const r = await makeMedia({ kind, prompt: p, size: size[kind] || undefined, seconds: seconds[kind] || undefined }, abort.current.signal);
      const saved = await keep(r.blob, extOf(r.mime), { prompt: p, kind });
      const shown: Shown = { key: saved ?? `${Date.now()}`, url: saved ? savedUrl(saved) : URL.createObjectURL(r.blob), mime: r.mime, prompt: p, saved, at: Date.now() / 1000 };
      setItems((l) => [shown, ...l]);
      setViewed({ url: shown.url, mime: shown.mime, saved, title: p });
    } catch (e) {
      if ((e as Error)?.name === "AbortError") return;
      const re = e as RouterError;
      setError(
        re?.type === "no_video_engine" || (kind === "video" && re?.status === 503)
          ? "The router has no video engine yet (an admin adds one under Sothoth)."
          : String(re?.message ?? e),
      );
    } finally {
      setBusy(null);
    }
  };

  const k = KINDS.find((x) => x.id === kind)!;
  return (
    <div className="flex h-full min-h-0 flex-col" data-testid="media-page">
      <div className="shrink-0 space-y-3 border-b p-3">
        <div className="grid grid-cols-3 gap-1 rounded-lg bg-muted p-1" role="tablist">
          {KINDS.map((x) => (
            <button
              key={x.id}
              role="tab"
              aria-selected={kind === x.id}
              className={cn("flex min-h-10 items-center justify-center gap-1.5 rounded-md text-sm", kind === x.id ? "bg-background font-medium shadow" : "text-muted-foreground")}
              onClick={() => setKind(x.id)}
              data-testid={`media-kind-${x.id}`}
            >
              <x.icon className="size-4" /> {x.label}
            </button>
          ))}
        </div>
        <textarea
          value={prompt}
          onChange={(e) => setPrompt(e.target.value)}
          rows={3}
          placeholder={k.hint}
          className="w-full resize-none rounded-lg border bg-background px-3 py-2 text-base outline-none focus:ring-1 focus:ring-ring"
          data-testid="media-prompt"
        />
        <div className="flex flex-wrap items-center gap-2">
          {SIZES[kind].map((s) => (
            <Chip key={s.id} on={size[kind] === s.id} onClick={() => setSize((o) => ({ ...o, [kind]: s.id }))}>{s.label}</Chip>
          ))}
          {LENGTHS[kind].map((n) => (
            <Chip key={n} on={seconds[kind] === n} onClick={() => setSeconds((o) => ({ ...o, [kind]: n }))}>{n} s</Chip>
          ))}
        </div>
        <button
          className="flex min-h-12 w-full items-center justify-center gap-2 rounded-lg bg-primary text-base font-medium text-primary-foreground disabled:opacity-50"
          disabled={!prompt.trim() || !!busy}
          onClick={() => void make()}
          data-testid="media-make"
        >
          {busy ? (
            <>
              <Loader2 className="size-5 animate-spin" /> Making the {busy.kind}… {Math.round((Date.now() - busy.since) / 1000)} s
            </>
          ) : (
            <>
              <Sparkles className="size-5" /> {MAKE[kind]}
            </>
          )}
        </button>
        {busy && <button className="w-full text-sm text-muted-foreground underline" onClick={() => abort.current?.abort()}>Cancel</button>}
        {error && <div className="rounded-md bg-destructive/15 px-3 py-2 text-sm text-destructive" data-testid="media-error">{error}</div>}
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto p-3">
        {items.length === 0 ? (
          <div className="py-10 text-center text-sm text-muted-foreground">What you make shows here, kept on this phone.</div>
        ) : (
          <div className="grid grid-cols-2 gap-2" data-testid="media-grid">
            {items.map((it) => (
              <div key={it.key} className="relative overflow-hidden rounded-lg border bg-muted">
                <button className="block aspect-square w-full" onClick={() => setViewed({ url: it.url, mime: it.mime, saved: it.saved, title: it.prompt })} aria-label={`Open ${it.prompt}`}>
                  <Thumb item={it} />
                </button>
                <div className="flex items-center gap-1 px-2 py-1">
                  <div className="min-w-0 flex-1 truncate text-xs text-muted-foreground">{it.prompt || it.saved}</div>
                  {it.saved && (
                    <button
                      className="inline-flex size-8 items-center justify-center rounded text-muted-foreground active:bg-accent"
                      aria-label="Delete"
                      onClick={() => {
                        void forget(it.saved!);
                        setItems((l) => l.filter((x) => x.key !== it.key));
                      }}
                    >
                      <Trash2 className="size-4" />
                    </button>
                  )}
                </div>
              </div>
            ))}
          </div>
        )}
      </div>
      {viewed && <MediaFullscreen item={viewed} onClose={() => setViewed(null)} />}
    </div>
  );
}

function Chip({ on, onClick, children }: { on: boolean; onClick: () => void; children: React.ReactNode }) {
  return (
    <button className={cn("min-h-9 rounded-full border px-3 text-sm", on ? "border-primary bg-primary/15 text-foreground" : "text-muted-foreground")} onClick={onClick}>
      {children}
    </button>
  );
}

function Thumb({ item }: { item: Shown }) {
  const k = kindOfMime(item.mime);
  if (k === "image") return <img src={item.url} alt="" className="size-full object-cover" loading="lazy" />;
  if (k === "video") return <video src={item.url} muted playsInline preload="metadata" className="size-full object-cover" />;
  return (
    <div className="flex size-full flex-col items-center justify-center gap-2 text-muted-foreground">
      <Music className="size-10" />
      <span className="text-xs">Music</span>
    </div>
  );
}
