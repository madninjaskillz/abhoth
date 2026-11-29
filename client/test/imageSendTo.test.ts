// "Send images to" (Settings → Tools → generate_image; Agent & tools → Image tool).
import { test } from "node:test";
import assert from "node:assert/strict";
import { changesFor, currentValue, problemText, sendToOptions, type ImageTarget } from "../src/features/tools/imageSendTo.ts";

const leftover: ImageTarget = {
  mode: "router",
  sendTo: "custom",
  custom: { url: "http://image-host.example:8189/v1", enabled: true },
  problem: { kind: "retired", message: "This is the old image shim (port 8189), which is retired." },
};

test("router mode offers the router, its engines, Local Engines and a custom URL", () => {
  const o = sendToOptions(leftover, [{ id: "dt/C/comfyui", label: "ComfyUI on dt" }], [{ id: "pc-images", title: "PC images" }]);
  assert.deepEqual(
    o.map((x) => x.value),
    ["router", "dt/C/comfyui", "local:pc-images", "custom"],
  );
  assert.equal(o[0].label, "Sothoth Router (it picks the engine)");
  assert.equal(o.at(-1)!.label, "Custom server (URL)");
});

test("Local Engines mode has no custom URL (custom servers are added as engines)", () => {
  const t: ImageTarget = { mode: "local", sendTo: "default", custom: { url: "", enabled: false } };
  assert.deepEqual(
    sendToOptions(t, [], [{ id: "a", title: "A" }]).map((x) => x.value),
    ["default", "local:a"],
  );
  assert.deepEqual(changesFor(t, "local:a"), { imageGenEnabled: null, preference: "local:a" });
  assert.deepEqual(changesFor(t, "default"), { imageGenEnabled: null, preference: "" });
});

test("the leftover :8189 shim is flagged, and Use Sothoth Router turns imageGen off", () => {
  assert.match(problemText(leftover), /^Images go to http:\/\/image-host\.example:8189\/v1\. This is the old image shim/);
  assert.deepEqual(changesFor(leftover, "router"), { imageGenEnabled: false, preference: "" });
  assert.deepEqual(changesFor(leftover, "custom"), { imageGenEnabled: true, preference: "" });
  assert.deepEqual(changesFor(leftover, "dt/C/comfyui"), { imageGenEnabled: false, preference: "dt/C/comfyui" });
  assert.equal(problemText({ ...leftover, sendTo: "router" }), "", "not flagged once it isn't used");
});

test("the select shows a preferred router engine, else what is in effect", () => {
  const r: ImageTarget = { ...leftover, sendTo: "router", problem: null };
  assert.equal(currentValue(r, "dt/C/comfyui"), "dt/C/comfyui");
  assert.equal(currentValue(r, undefined), "router");
  assert.equal(currentValue(leftover, undefined), "custom");
  assert.equal(currentValue({ ...r, sendTo: "local:x" }, "local:x"), "local:x");
});
