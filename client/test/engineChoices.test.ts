// The composer's "Engines" menu model (src/lib/engineChoices.ts). Plain node.
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  chipText, choosableKinds, preferenceChange, selectedChoice, servedBy, servedTitle, statusText,
  type EngineChoicesDoc, type EngineKind,
} from "../src/lib/engineChoices.ts";

const comfy = (id: string, label: string, status: "up" | "down" | "cooling" = "up") => {
  const [server, card, engine] = id.split("/");
  return { id, label, server, card, engine, bridge: server !== "deepthought", status };
};
const image: EngineKind = {
  kind: "image",
  label: "Image",
  choices: [comfy("deepthought/C/comfyui", "ComfyUI on DeepThought (card C)"), comfy("studio/STUDIO-GPU0/comfyui", "ComfyUI on studio (Migo Bridge)", "down")],
};
const speech: EngineKind = { kind: "tts", label: "Speech", choices: [comfy("deepthought/D/kokoro", "Kokoro on DeepThought (card D)")] };
const doc = (prefs: Record<string, string> = {}, mode: "router" | "local" = "router"): EngineChoicesDoc => ({ mode, kinds: [image, speech], preferences: prefs });

test("only kinds with two or more engines get a dropdown; none in local mode", () => {
  assert.deepEqual(choosableKinds(doc()).map((k) => k.kind), ["image"]);
  assert.deepEqual(choosableKinds(doc({}, "local")), []);
  assert.deepEqual(choosableKinds(null), []);
});

test("the chip counts the kinds with a choice; selects show router chosen or the pick", () => {
  assert.equal(chipText(doc()), "Engines");
  assert.equal(chipText(doc({ image: "deepthought/C/comfyui", tts: "deepthought/D/kokoro" })), "Engines · 1 set");
  assert.deepEqual(selectedChoice(image, {}), { id: null, listed: true });
  assert.deepEqual(selectedChoice(image, { image: "deepthought/C/comfyui" }), { id: "deepthought/C/comfyui", listed: true });
  assert.deepEqual(selectedChoice(image, { image: "gone/X/comfyui" }), { id: "gone/X/comfyui", listed: false });
  assert.deepEqual(preferenceChange("image", ""), { image: null });
  assert.deepEqual(preferenceChange("image", "deepthought/C/comfyui"), { image: "deepthought/C/comfyui" });
  assert.equal(statusText("up"), "");
  assert.equal(statusText("down"), " (down)");
});

test("a tool result's served-by line is read back", () => {
  const r = "Image saved: /p/a.png\nPrompt: cube\nServed by: comfyui on spare, card S1 (preferred: hit)";
  assert.deepEqual(servedBy(r), { engine: "comfyui", server: "spare", card: "S1", preferred: "hit", failovers: 0 });
  assert.match(servedTitle(servedBy(r)!), /your chosen engine/);
  const miss = servedBy("Served by: comfyui on deepthought, card C (preferred: miss(down), failovers: 1)")!;
  assert.equal(miss.preferred, "miss(down)");
  assert.equal(miss.failovers, 1);
  assert.match(servedTitle(miss), /fell back\); 1 failover$/);
  assert.deepEqual(servedBy("Served by: kokoro on nas"), { engine: "kokoro", server: "nas", card: null, preferred: null, failovers: 0 });
  assert.equal(servedBy("Image saved: x"), null);
  assert.equal(servedBy(undefined), null);
});
