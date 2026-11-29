import { useState } from "react";
import { Download, Share2, X } from "lucide-react";
import { saveToGallery, share } from "@/lib/app";
import { useBackClose } from "./nav";

export interface Viewed {
  url: string;
  mime: string;
  /** The kept file's name in the app's media folder (share and save need it). */
  saved?: string | null;
  title?: string;
}

/** A result fullscreen (D160): the picture, the music or the video, with share and save. Back closes it. */
export function MediaFullscreen({ item, onClose }: { item: Viewed; onClose: () => void }) {
  useBackClose(true, onClose);
  const [note, setNote] = useState<string | null>(null);
  const act = async (f: () => Promise<string | null>, ok: string) => {
    setNote(null);
    const err = await f();
    setNote(err ?? ok);
  };
  const kind = item.mime.startsWith("image/") ? "image" : item.mime.startsWith("video/") ? "video" : "audio";
  return (
    <div className="fixed inset-0 z-50 flex flex-col bg-black text-white" data-testid="media-fullscreen" style={{ paddingTop: "var(--sat)", paddingBottom: "var(--sab)" }}>
      <div className="flex items-center gap-1 px-2 py-1">
        <button className="inline-flex size-11 items-center justify-center rounded-full active:bg-white/15" onClick={onClose} aria-label="Close">
          <X className="size-6" />
        </button>
        <div className="min-w-0 flex-1 truncate text-sm text-white/80">{item.title}</div>
        {item.saved && (
          <>
            <button className="inline-flex size-11 items-center justify-center rounded-full active:bg-white/15" aria-label="Share" data-testid="media-share" onClick={() => void act(() => share(item.saved!, item.mime), "")}>
              <Share2 className="size-5" />
            </button>
            <button className="inline-flex size-11 items-center justify-center rounded-full active:bg-white/15" aria-label="Save to the gallery" data-testid="media-save" onClick={() => void act(() => saveToGallery(item.saved!, item.mime), "Saved to the gallery.")}>
              <Download className="size-5" />
            </button>
          </>
        )}
      </div>
      <div className="flex min-h-0 flex-1 items-center justify-center">
        {kind === "image" && <img src={item.url} alt={item.title ?? ""} className="max-h-full max-w-full object-contain" style={{ touchAction: "pinch-zoom" }} />}
        {kind === "video" && <video src={item.url} controls autoPlay playsInline loop className="max-h-full max-w-full" />}
        {kind === "audio" && (
          <div className="w-full px-6">
            <div className="mb-6 text-center text-lg">{item.title}</div>
            <audio src={item.url} controls autoPlay className="w-full" />
          </div>
        )}
      </div>
      {note && <div className="px-4 py-2 text-center text-sm text-white/80">{note}</div>}
    </div>
  );
}
