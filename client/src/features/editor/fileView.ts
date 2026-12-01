// How the editor area shows a file it can't edit as text: media in a player, a zip file as a
// listing, anything else as a card with its size and a Download button. Free of React and of
// path-alias runtime imports, so plain node can test it (test/fileView.test.ts).

export type ViewerKind = "image" | "svg" | "pdf" | "audio" | "video" | "archive" | "binary";

/** As the chat's media.ts (its MEDIA table), which node can't import from here. */
const MEDIA: Record<string, "image" | "pdf" | "audio" | "video"> = {
  png: "image", jpg: "image", jpeg: "image", gif: "image", webp: "image", bmp: "image", ico: "image", avif: "image",
  pdf: "pdf",
  mp3: "audio", wav: "audio", ogg: "audio", oga: "audio", flac: "audio", m4a: "audio", aac: "audio", opus: "audio",
  mp4: "video", m4v: "video", webm: "video", mov: "video", ogv: "video",
};

/** Archives whose listing the server can read (all zip files underneath). */
const ZIP_EXT = new Set(["zip", "jar", "war", "apk", "aab", "whl", "nupkg", "vsix", "xpi", "epub", "ipa"]);

/** The biggest file each kind is previewed at without asking (media streams; images load whole). */
export const PREVIEW_LIMIT: Record<"image" | "svg" | "pdf" | "audio" | "video", number> = {
  image: 50 * 1024 * 1024,
  svg: 20 * 1024 * 1024,
  pdf: 200 * 1024 * 1024,
  audio: Infinity,
  video: Infinity,
};

const ext = (path: string) => {
  const name = path.split(/[\\/]/).pop() ?? "";
  const dot = name.lastIndexOf(".");
  return dot > 0 ? name.slice(dot + 1).toLowerCase() : "";
};

export const isSvgPath = (path: string) => ext(path) === "svg";
export const isArchivePath = (path: string) => ZIP_EXT.has(ext(path));

/** The viewer for a file by its name: a media kind, a zip listing, or null (text: the editor). */
export function viewerKind(path: string): ViewerKind | null {
  if (isSvgPath(path)) return "svg";
  const m = MEDIA[ext(path)];
  if (m) return m;
  if (isArchivePath(path)) return "archive";
  return null;
}

/** The viewer for a file the editor can't show as text (binary, or over the edit limit). */
export function fallbackKind(path: string): ViewerKind {
  return viewerKind(path) ?? "binary";
}

/** Whether a file of this size is previewed without asking. */
export function previewable(kind: ViewerKind, size: number | null | undefined): boolean {
  if (kind === "archive" || kind === "binary") return true;
  return size == null || size <= PREVIEW_LIMIT[kind];
}

export function formatBytes(n: number | null | undefined): string {
  if (n == null || !Number.isFinite(n) || n < 0) return "";
  if (n < 1024) return `${n} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let v = n / 1024;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v >= 100 ? Math.round(v) : v.toFixed(1)} ${units[i]}`;
}

/** The file name a download is saved as. */
export const fileName = (path: string) => path.split(/[\\/]/).pop() || "download";

/** Whether a finished desktop download (its URL) was this file's (its download link). */
export function sameDownload(downloadUrl: string, href: string): boolean {
  try {
    const a = new URL(downloadUrl, "http://x/");
    const b = new URL(href, "http://x/");
    return a.pathname === b.pathname && a.searchParams.get("path") === b.searchParams.get("path") && (a.searchParams.get("wt") ?? "") === (b.searchParams.get("wt") ?? "");
  } catch {
    return false;
  }
}
