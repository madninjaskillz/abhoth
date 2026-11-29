// Local Engines' model (LOCAL-ENGINES.md, D156): ids, models, local URLs and tool choices.
import { test } from "node:test";
import assert from "node:assert/strict";
import { CLOUD_PRESETS, KIND_LABELS, addEngineTitle, foundOfKind, movingPortNote, idFrom, isLocalUrl, parseModels, sothothLine, toolChoices, type Found, type LocalEngines } from "../src/features/machine/localEnginesModel.ts";

test("ids are made from names as the server makes them", () => {
  assert.equal(idFrom("LM Studio", new Set()), "lm-studio");
  assert.equal(idFrom("LM Studio", new Set(["lm-studio"])), "lm-studio-2");
  assert.equal(idFrom("  ComfyUI (NAS)! ", new Set()), "comfyui-nas");
  assert.equal(idFrom("!!!", new Set()), "engine");
});

test("models are one per line or comma-separated; none is Engine default", () => {
  assert.deepEqual(parseModels("a\n b ,c\n\na"), ["a", "b", "c"]);
  assert.deepEqual(parseModels("  "), []);
});

test("only this PC's own addresses are local; anything else is relayed through this PC", () => {
  for (const u of ["http://127.0.0.1:1234/v1", "http://localhost:11434", "tcp://127.0.0.1:10300"]) assert.ok(isLocalUrl(u), u);
  for (const u of ["http://nas:8188", "https://api.anthropic.com/v1", "http://10.0.0.5:8000", "nonsense"]) assert.ok(!isLocalUrl(u), u);
});

test("a tool's choices are the exposed engines of its kind, managed first", () => {
  const le = {
    managed: [
      { id: "comfyui", title: "ComfyUI", kinds: ["image"], tool: true },
      { id: "ninfer", title: "ninfer", kinds: ["llm"], tool: true },
      { id: "off", title: "Off", kinds: ["image"], tool: false },
    ],
    endpoints: [
      { id: "dalle", title: "DALL-E", kind: "image", tool: true },
      { id: "kokoro", title: "Kokoro", kind: "tts", tool: true },
    ],
  } as unknown as LocalEngines;
  assert.deepEqual(toolChoices(le, "image").map((c) => c.id), ["comfyui", "dalle"]);
  assert.deepEqual(toolChoices(le, "tts").map((c) => c.id), ["kokoro"]);
  assert.deepEqual(toolChoices(le, "music"), []);
});

test("every kind has a label and the Cloud presets are https", () => {
  for (const k of ["llm", "tts", "stt", "image", "music", "embedding", "video"]) assert.ok(KIND_LABELS[k as keyof typeof KIND_LABELS], k);
  for (const p of CLOUD_PRESETS) assert.match(p.url, /^https:\/\//);
});

test("the local Sothoth's line says what it routes, and that it is off in router mode", () => {
  assert.equal(sothothLine(undefined).text, "");
  assert.match(sothothLine({ running: false }).text, /off/);
  const on = sothothLine({ running: true, models: ["a", "b"], bridge: { connected: true } });
  assert.equal(on.tone, "ok");
  assert.match(on.text, /2 models.*connected/);
  assert.equal(sothothLine({ running: true, models: ["a"], bridge: { connected: false } }).tone, "warn");
  assert.match(sothothLine({ running: true, models: [], bridge: null }).text, /no LLM models yet.*no managed engines/);
});

test("Add engine for a kind: its title, and Detect shows that kind's finds", () => {
  assert.equal(addEngineTitle("tts"), "Add a speech engine");
  assert.equal(addEngineTitle("image"), "Add an image engine");
  assert.equal(addEngineTitle("video"), "Add a video engine");
  assert.equal(addEngineTitle(null), "Add an engine");
  assert.equal(addEngineTitle("nonsense"), "Add an engine");
  const f = (id: string, kind: Found["endpoint"]["kind"]): Found => ({
    id,
    endpoint: { title: id, group: "unmanaged", kind, url: "http://127.0.0.1:1", api: "openai", models: [] } as unknown as Found["endpoint"],
    seenModels: [],
    source: "probe",
  });
  const found = [f("lmstudio", "llm"), f("kokoro", "tts"), f("comfyui", "image")];
  assert.deepEqual(foundOfKind(found, "tts"), { shown: [found[1]], hidden: 2 });
  assert.deepEqual(foundOfKind(found, "video"), { shown: [], hidden: 3 });
  assert.deepEqual(foundOfKind(found, null), { shown: found, hidden: 0 });
});

test("a find on a port its app picked says it may move, and how to follow it", () => {
  const f = { id: "comfyui", endpoint: {} as Found["endpoint"], seenModels: [], source: "probe" as const, label: "ComfyUI (Comfy Desktop) on port 7791", process: "python.exe", portMayMove: true };
  const note = movingPortNote(f) ?? "";
  assert.match(note, /may change when the app restarts/);
  assert.match(note, /\(python\.exe\)/);
  assert.match(note, /Find again/);
  assert.equal(movingPortNote({ ...f, portMayMove: false }), null);
});
