// Files the editor can't edit as text, shown in their tab: images, SVGs (as an <img>, so their
// scripts never run), PDFs, audio and video in the browser's own viewers and players (streamed
// from the raw endpoint, which seeks); a zip file's listing; anything else as a card. Every file
// has a Download button. On the desktop a download goes to the Downloads folder and the button
// says where it was saved.
import { useEffect, useMemo, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { Check, Download, FileArchive, FileQuestion, Folder, Loader2, Minus, Plus } from "lucide-react";
import { ApiError, projectApi, rawUrl } from "@/lib/api";
import { Button } from "@/components/ui/button";
import { Tip } from "@/components/ui/misc";
import { cn } from "@/lib/utils";
import { fileName, formatBytes, previewable, sameDownload, type ViewerKind } from "./fileView";

/** The desktop app tells the page about each finished download (desktop.rs). */
const DOWNLOAD_EVENT = "abhoth-download";

/** A download link for a project file; on the desktop, where the file was saved. */
export function DownloadButton({ pid, wt, path, label = true }: { pid: string; wt: string | null; path: string; label?: boolean }) {
  const href = rawUrl(pid, path, wt, true);
  const [saved, setSaved] = useState<{ ok: boolean; path: string | null } | null>(null);
  useEffect(() => {
    const on = (e: Event) => {
      const d = (e as CustomEvent<{ url: string; path: string | null; ok: boolean }>).detail;
      if (d && sameDownload(d.url, href)) setSaved({ ok: d.ok, path: d.path });
    };
    window.addEventListener(DOWNLOAD_EVENT, on);
    return () => window.removeEventListener(DOWNLOAD_EVENT, on);
  }, [href]);
  useEffect(() => {
    if (!saved) return;
    const t = setTimeout(() => setSaved(null), 15000);
    return () => clearTimeout(t);
  }, [saved]);
  return (
    <span className="flex min-w-0 items-center gap-1.5">
      {saved && (
        <span className={cn("truncate", saved.ok ? "text-muted-foreground" : "text-destructive")} title={saved.path ?? undefined} data-testid="download-saved">
          {saved.ok ? <><Check className="inline size-3.5" /> Saved{saved.path ? ` to ${saved.path}` : ""}</> : "Download failed."}
        </span>
      )}
      <Tip label={`Download ${fileName(path)}`}>
        <Button size="sm" variant="ghost" asChild>
          <a href={href} download={fileName(path)} data-testid="download-file">
            <Download /> {label && <span className="max-sm:hidden">Download</span>}
          </a>
        </Button>
      </Tip>
    </span>
  );
}

/** The viewer that fills a file's tab. */
export function FileViewer({ pid, wt, path, kind, size }: { pid: string; wt: string | null; path: string; kind: ViewerKind; size: number | null }) {
  const [anyway, setAnyway] = useState(false);
  const [failed, setFailed] = useState(false);
  const url = rawUrl(pid, path, wt);
  const name = fileName(path);
  useEffect(() => {
    setFailed(false);
    setAnyway(false);
  }, [url]);

  if (kind === "archive") return <ArchiveView pid={pid} wt={wt} path={path} size={size} />;
  if (kind === "binary") return <Card pid={pid} wt={wt} path={path} size={size} text="This file can't be shown here." />;
  if (!previewable(kind, size) && !anyway) {
    return (
      <Card pid={pid} wt={wt} path={path} size={size} text={`Too large to preview here (${formatBytes(size)}).`}>
        <Button size="sm" variant="outline" onClick={() => setAnyway(true)} data-testid="preview-anyway">Show anyway</Button>
      </Card>
    );
  }
  if (failed) return <Card pid={pid} wt={wt} path={path} size={size} text="This browser can't show this file." />;
  const onError = () => setFailed(true);
  return (
    <div className="absolute inset-0 flex flex-col bg-background" data-testid="file-viewer" data-kind={kind}>
      {kind === "image" || kind === "svg" ? (
        <ImageView url={url} name={name} onError={onError} />
      ) : kind === "pdf" ? (
        <iframe src={url} title={name} className="min-h-0 w-full flex-1 border-0 bg-white" data-testid="viewer-pdf" />
      ) : kind === "audio" ? (
        <div className="flex flex-1 flex-col items-center justify-center gap-3 p-6">
          <div className="font-mono text-sm text-muted-foreground">{name}</div>
          <audio src={url} controls preload="metadata" className="w-full max-w-xl" onError={onError} data-testid="viewer-audio" />
        </div>
      ) : (
        <div className="flex min-h-0 flex-1 items-center justify-center bg-black p-2">
          <video src={url} controls preload="metadata" className="max-h-full max-w-full" onError={onError} data-testid="viewer-video" />
        </div>
      )}
    </div>
  );
}

/** An image on a checkerboard (transparency shows), fitted to the tab or at its real size. */
function ImageView({ url, name, onError }: { url: string; name: string; onError: () => void }) {
  const [fit, setFit] = useState(true);
  const [dims, setDims] = useState<{ w: number; h: number } | null>(null);
  return (
    <>
      <div
        className={cn("relative min-h-0 flex-1 overflow-auto", fit && "flex items-center justify-center")}
        style={{ backgroundColor: "#ffffff", backgroundImage: "linear-gradient(45deg,#e5e5e5 25%,transparent 25%),linear-gradient(-45deg,#e5e5e5 25%,transparent 25%),linear-gradient(45deg,transparent 75%,#e5e5e5 75%),linear-gradient(-45deg,transparent 75%,#e5e5e5 75%)", backgroundSize: "16px 16px", backgroundPosition: "0 0,0 8px,8px -8px,-8px 0" }}
      >
        <img
          src={url}
          alt={name}
          onLoad={(e) => setDims({ w: e.currentTarget.naturalWidth, h: e.currentTarget.naturalHeight })}
          onError={onError}
          onClick={() => setFit((f) => !f)}
          className={cn(fit ? "max-h-full max-w-full cursor-zoom-in object-contain" : "max-w-none cursor-zoom-out")}
          data-testid="viewer-image"
        />
      </div>
      <div className="flex h-7 shrink-0 items-center gap-2 border-t px-3 text-xs text-muted-foreground">
        {dims && <span data-testid="image-dims">{dims.w} × {dims.h}</span>}
        <span className="ml-auto" />
        <Button size="sm" variant="ghost" className="h-6 px-2" onClick={() => setFit((f) => !f)} data-testid="image-fit">
          {fit ? <><Plus /> Actual size</> : <><Minus /> Fit</>}
        </Button>
      </div>
    </>
  );
}

/** A zip file: its entries (from the central directory; nothing is extracted). */
function ArchiveView({ pid, wt, path, size }: { pid: string; wt: string | null; path: string; size: number | null }) {
  const [filter, setFilter] = useState("");
  const listing = useQuery({
    queryKey: ["archive", pid, wt, path],
    queryFn: () => projectApi(pid, wt).archive(path),
    retry: false,
    staleTime: 10_000,
  });
  const shown = useMemo(() => {
    const f = filter.trim().toLowerCase();
    const all = listing.data?.entries ?? [];
    return f ? all.filter((e) => e.name.toLowerCase().includes(f)) : all;
  }, [listing.data, filter]);
  if (listing.isLoading) return <div className="absolute inset-0 flex items-center justify-center"><Loader2 className="size-4 animate-spin" /></div>;
  if (listing.error) {
    const text = listing.error instanceof ApiError && listing.error.status === 422 ? "Not a zip file this viewer can read." : String(listing.error);
    return <Card pid={pid} wt={wt} path={path} size={size} text={text} icon={<FileArchive className="size-10 opacity-60" />} />;
  }
  const d = listing.data!;
  const files = d.entries.filter((e) => !e.dir);
  const unpacked = files.reduce((n, e) => n + e.size, 0);
  return (
    <div className="absolute inset-0 flex flex-col bg-background" data-testid="file-viewer" data-kind="archive">
      <div className="flex shrink-0 flex-wrap items-center gap-3 border-b px-3 py-1.5 text-xs text-muted-foreground">
        <FileArchive className="size-4" />
        <span data-testid="archive-summary">
          {d.total} {d.total === 1 ? "entry" : "entries"} · {formatBytes(unpacked)} unpacked{size != null ? ` · ${formatBytes(size)} on disk` : ""}
          {d.truncated ? ` · first ${d.entries.length} listed` : ""}
        </span>
        <input
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
          placeholder="Filter"
          className="ml-auto h-6 w-48 rounded border bg-transparent px-2 text-xs text-foreground outline-none focus:border-primary"
          data-testid="archive-filter"
        />
      </div>
      <div className="min-h-0 flex-1 overflow-auto">
        <table className="w-full text-xs" data-testid="archive-listing">
          <thead className="sticky top-0 bg-background text-muted-foreground">
            <tr className="border-b text-left">
              <th className="px-3 py-1 font-normal">Name</th>
              <th className="px-3 py-1 text-right font-normal">Size</th>
              <th className="px-3 py-1 text-right font-normal max-sm:hidden">Packed</th>
            </tr>
          </thead>
          <tbody>
            {shown.map((e) => (
              <tr key={e.name} className="border-b border-border/40 hover:bg-accent/30">
                <td className="max-w-0 truncate px-3 py-0.5 font-mono" title={e.name}>
                  {e.dir ? <Folder className="mr-1 inline size-3.5 text-muted-foreground" /> : null}
                  {e.name}
                </td>
                <td className="whitespace-nowrap px-3 py-0.5 text-right tabular-nums">{e.dir ? "" : formatBytes(e.size)}</td>
                <td className="whitespace-nowrap px-3 py-0.5 text-right tabular-nums text-muted-foreground max-sm:hidden">{e.dir ? "" : formatBytes(e.compressedSize)}</td>
              </tr>
            ))}
          </tbody>
        </table>
        {shown.length === 0 && <div className="p-4 text-center text-xs text-muted-foreground">{d.total ? "No entries match." : "The archive is empty."}</div>}
      </div>
    </div>
  );
}

/** A file shown as its name, size and a Download button. */
function Card({ pid, wt, path, size, text, icon, children }: { pid: string; wt: string | null; path: string; size: number | null; text: string; icon?: React.ReactNode; children?: React.ReactNode }) {
  return (
    <div className="absolute inset-0 flex flex-col items-center justify-center gap-3 p-6 text-center text-xs text-muted-foreground" data-testid="file-card">
      {icon ?? <FileQuestion className="size-10 opacity-60" />}
      <div className="font-mono text-sm text-foreground">{fileName(path)}</div>
      {size != null && <div>{formatBytes(size)}</div>}
      <div>{text}</div>
      <div className="flex items-center gap-2">
        {children}
        <Button size="sm" variant="outline" asChild>
          <a href={rawUrl(pid, path, wt, true)} download={fileName(path)} data-testid="card-download"><Download /> Download</a>
        </Button>
      </div>
    </div>
  );
}
