// The file viewer's choices: which viewer a file gets, preview size limits, sizes as text.
import { test } from "node:test";
import assert from "node:assert/strict";
import { fallbackKind, formatBytes, isArchivePath, previewable, sameDownload, viewerKind } from "../src/features/editor/fileView.ts";

test("media, svg and zip files get a viewer; text files the editor", () => {
  assert.equal(viewerKind("img/logo.PNG"), "image");
  assert.equal(viewerKind("a.jpeg"), "image");
  assert.equal(viewerKind("icon.svg"), "svg");
  assert.equal(viewerKind("doc.pdf"), "pdf");
  assert.equal(viewerKind("clip.mp4"), "video");
  assert.equal(viewerKind("sound.wav"), "audio");
  assert.equal(viewerKind("dist/app.zip"), "archive");
  assert.equal(viewerKind("lib.jar"), "archive");
  assert.equal(viewerKind("src/main.rs"), null);
  assert.equal(viewerKind("Makefile"), null);
  assert.equal(viewerKind(".zip"), null);
  assert.equal(isArchivePath("x.tar.gz"), false);
});

test("a binary or oversized file without a viewer is shown as a card to download", () => {
  assert.equal(fallbackKind("app.exe"), "binary");
  assert.equal(fallbackKind("huge.log"), "binary");
  assert.equal(fallbackKind("a.zip"), "archive");
});

test("previews stop at a size, except streamed audio and video", () => {
  assert.equal(previewable("image", 10 * 1024 * 1024), true);
  assert.equal(previewable("image", 60 * 1024 * 1024), false);
  assert.equal(previewable("video", 4 * 1024 ** 3), true);
  assert.equal(previewable("archive", 4 * 1024 ** 3), true);
  assert.equal(previewable("pdf", undefined), true);
});

test("sizes read as text", () => {
  assert.equal(formatBytes(0), "0 B");
  assert.equal(formatBytes(1536), "1.5 KB");
  assert.equal(formatBytes(5 * 1024 * 1024), "5.0 MB");
  assert.equal(formatBytes(300 * 1024 * 1024), "300 MB");
  assert.equal(formatBytes(undefined), "");
});

test("a desktop download is matched to its file's link", () => {
  const href = "/api/projects/abc/raw?path=out%2Fa.zip&wt=C%3A%2Fp&download=1";
  assert.equal(sameDownload("http://127.0.0.1:5000/api/projects/abc/raw?path=out%2Fa.zip&wt=C%3A%2Fp&download=1", href), true);
  assert.equal(sameDownload("http://127.0.0.1:5000/api/projects/abc/raw?path=out%2Fb.zip&wt=C%3A%2Fp&download=1", href), false);
});
