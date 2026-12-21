// The chat's card strip and card panel (cardStrip.ts has no imports).
import { test } from "node:test";
import assert from "node:assert/strict";
import { cardChips, cardLabel, spanLabel, cardState, cloudLine, ctxLabel, dotOf, kindsText, panelRows, panelTitle, phoneSummary, type StripDoc } from "../src/features/chat/cardStrip.ts";

// DeepThought as the proposal's picture has it (section 2.1), as a router from 0.16.89 lists it.
const doc: StripDoc = {
  models: [
    { id: "qwen4-35b-a3b", title: "Qwen4 35B-A3B", kind: "local" },
    { id: "claude-opus", kind: "cloud", engine: "claude-cli" },
    { id: "claude-sonnet", kind: "cloud", engine: "claude-cli" },
    { id: "claude-haiku", kind: "cloud", engine: "claude-cli" },
  ],
  cards: [
    { id: "A", server: "DeepThought", label: "V100-SXM3", memoryGib: 32, device: "gpu", engine: "ninfer-merged", engineTitle: "ninfer", model: "qwen4-35b-a3b", modelTitle: "Qwen4 35B-A3B", online: true, state: "busy", busy: 2, lanes: 1, context: 262144 },
    { id: "B", server: "DeepThought", label: "V100-PCIe 32GB", memoryGib: 32, device: "gpu", engine: "ninfer-merged", model: "qwen4-35b-a3b", modelTitle: "Qwen4 35B-A3B", online: true, state: "serving", lanes: 4, context: 262144 },
    { id: "C", server: "DeepThought", label: "V100-SXM2", memoryGib: 16, device: "gpu", online: false, state: "service", services: ["ComfyUI"], serviceKinds: ["image", "video"] },
    { id: "D", server: "DeepThought", label: "Quadro M4000", memoryGib: 8, device: "gpu", online: false, state: "service", services: ["Kokoro", "Chatterbox"], serviceKinds: ["tts"] },
    { id: "CPU", server: "DeepThought", label: "EPYC 96 cores", memoryGib: 256, device: "cpu", online: false, state: "service", services: ["Whisper", "Stable Audio 3"], serviceKinds: ["stt", "music"] },
  ],
};

test("a chip per card: letter, what runs and the engine, a state dot", () => {
  const chips = cardChips(doc);
  assert.deepEqual(
    chips.map((c) => [c.id, c.dot, c.text]),
    [
      ["A", "busy", "Qwen4 35B-A3B · ninfer-merged"],
      ["B", "serving", "Qwen4 35B-A3B · ninfer-merged"],
      ["C", "service", "images, video"],
      ["D", "service", "speech"],
      ["CPU", "service", "transcription, music"],
    ],
  );
  assert.equal(chips[0].title, "Card A: busy: 2 replies · Qwen4 35B-A3B · ninfer-merged");
});

test("the card panel: what each card is, runs, its lanes, context and state", () => {
  const rows = panelRows(doc);
  assert.deepEqual(rows[0], {
    id: "A",
    dot: "busy",
    label: "V100-SXM3 32 GB",
    runs: "Qwen4 35B-A3B",
    engine: "ninfer-merged",
    lanes: "1 lane",
    context: "256K",
    state: "busy: 2 replies",
    note: null,
  });
  // a label that already says its memory isn't told it twice
  assert.equal(rows[1].label, "V100-PCIe 32GB");
  assert.equal(rows[1].lanes, "4 lanes");
  assert.equal(rows[1].state, "idle");
  assert.equal(rows[2].runs, "ComfyUI: images, video");
  assert.equal(rows[2].state, "always on");
  assert.equal(rows[2].engine, "");
  assert.equal(rows[2].lanes, null);
  assert.equal(rows[4].label, "EPYC 96 cores · 256 GB RAM");
  assert.equal(panelTitle(doc), "Cards on DeepThought");
  assert.equal(panelTitle({ models: [], cards: [{ id: "A", online: true, server: "x" }, { id: "B", online: true, server: "y" }] }), "Cards");
  assert.equal(cloudLine(doc), "Claude Opus / Sonnet / Haiku: cloud, no card");
  assert.equal(cloudLine({ models: [{ id: "q", kind: "local" }] }), null);
});

test("states: switching, offline, held, nothing loaded; older routers say only online", () => {
  assert.equal(cardState({ id: "A", online: false, state: "switching" }), "switching models");
  assert.equal(cardState({ id: "A", online: false, state: "offline" }), "offline");
  assert.equal(cardState({ id: "B", online: true, state: "serving", heldBy: "A" }), "serving with card A");
  assert.equal(cardState({ id: "B", online: true, state: "off" }), "nothing loaded");
  assert.equal(dotOf({ id: "A", online: true }), "serving");
  assert.equal(dotOf({ id: "A", online: true, busy: 1 }), "busy");
  assert.equal(dotOf({ id: "A", online: false, model: "x" }), "offline");
  assert.equal(dotOf({ id: "A", online: false }), "off");
  assert.equal(cardChips({ models: [], cards: [{ id: "B", online: false, state: "off" }] })[0].text, "nothing loaded");
  // the admin's note shows in the panel (only admin keys get it)
  assert.equal(panelRows({ models: [], cards: [{ id: "A", online: false, state: "offline", note: "new fans (admin)" }] })[0].note, "new fans (admin)");
});

test("on a phone the strip folds to the language cards and their model", () => {
  assert.equal(phoneSummary(doc), "A·B Qwen4");
  const mixed: StripDoc = { models: [], cards: [{ ...doc.cards![0] }, { ...doc.cards![1], modelTitle: "Inkling 2 Mini" }, doc.cards![2]] };
  assert.equal(phoneSummary(mixed), "A Qwen4 · B Inkling");
  assert.equal(phoneSummary({ models: [], cards: [doc.cards![2]] }), null);
});

test("helpers", () => {
  assert.equal(kindsText(["tts", "stt", "tts", "weird"]), "speech, transcription, weird");
  assert.equal(ctxLabel(131072), "128K");
  assert.equal(ctxLabel(0), null);
  assert.equal(cardLabel({ id: "A", online: true }), "GPU");
  assert.equal(cardLabel({ id: "A", online: true, memoryGib: 16 }), "GPU 16 GB");
  assert.equal(cardLabel({ id: "CPU", online: true, device: "cpu" }), "CPU");
});

test("one server over A+B: the card that spans says A+B and their memory together", () => {
  const ab: StripDoc = {
    models: [{ id: "swift", title: "Swift", kind: "local" }],
    cards: [
      { id: "A", label: "V100-SXM3", memoryGib: 32, device: "gpu", engine: "sfnx", model: "swift", modelTitle: "Swift", online: true, state: "serving", lanes: 8 },
      { id: "B", label: "V100-PCIe 32GB", memoryGib: 32, device: "gpu", engine: "sfnx", model: "swift", modelTitle: "Swift", online: true, state: "serving", heldBy: "A" },
      { id: "C", label: "V100-SXM2", memoryGib: 16, device: "gpu", online: false, state: "service", services: ["ComfyUI"] },
    ],
  };
  assert.equal(spanLabel(ab, ab.cards![0]), "A+B · 64 GB");
  assert.equal(spanLabel(ab, ab.cards![1]), null, "the held card is not the span's owner");
  assert.equal(spanLabel(ab, ab.cards![2]), null);
  const rows = panelRows(ab);
  assert.equal(rows[0].label, "V100-SXM3 32 GB · A+B · 64 GB");
  assert.equal(rows[1].label, "V100-PCIe 32GB");
  assert.equal(rows[1].state, "serving with card A");
});
