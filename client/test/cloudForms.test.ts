// The router inventory's Cloud group (D156): the form's checks and the router.toml edits it sends.
import { test } from "node:test";
import assert from "node:assert/strict";
import { cloudEdits, cloudFormError, cloudFormOf, parseModelList, removeCloudEdits, validateCloudId, type CloudProvider } from "../src/features/router/forms/inventoryModel.ts";

const p: CloudProvider = {
  id: "openai", kind: "openai", baseUrl: "https://api.openai.com/v1", keyRef: "secret:openai-key", keySet: true,
  models: ["gpt-example", "gpt-mini"], enabled: true, concurrency: 4, card: "cloud-openai", routed: true,
};

test("ids name a card and a key file", () => {
  assert.equal(validateCloudId("openai", []), null);
  assert.match(validateCloudId("OpenAI", []) ?? "", /lower-case/);
  assert.match(validateCloudId("../x", []) ?? "", /lower-case/);
  assert.match(validateCloudId("openai", ["openai"]) ?? "", /already|with that name/);
});

test("the form says what is missing", () => {
  const f = { ...cloudFormOf(), id: "openrouter", baseUrl: "https://openrouter.ai/api/v1", models: "a/model" };
  assert.equal(cloudFormError(f, [], true, true, false), null);
  assert.match(cloudFormError({ ...f, baseUrl: "openrouter.ai" }, [], true, true, false) ?? "", /Base URL/);
  assert.match(cloudFormError({ ...f, models: " \n," }, [], true, true, false) ?? "", /model/);
  assert.match(cloudFormError(f, [], true, false, false) ?? "", /key/);
  assert.equal(cloudFormError(cloudFormOf(p), ["openai"], false, false, true), null, "editing keeps the stored key and the name");
  assert.match(cloudFormError({ ...f, concurrency: "0" }, [], true, true, false) ?? "", /Concurrent/);
  assert.deepEqual(parseModelList("a\nb, a\n\n c "), ["a", "b", "c"]);
});

test("a new key adds its secret; the key itself is never in the edits", () => {
  const f = { ...cloudFormOf(), id: "anthropic", kind: "anthropic" as const, baseUrl: "https://api.anthropic.com", models: "claude-example", concurrency: "3" };
  const edits = cloudEdits(f, "/var/lib/abhoth/secrets/cloud-anthropic", null);
  assert.deepEqual(edits, [
    { path: ["secrets", "anthropic-key"], value: { file: "/var/lib/abhoth/secrets/cloud-anthropic" } },
    { path: ["upstreams", "anthropic"], value: { kind: "anthropic", base_url: "https://api.anthropic.com", models: ["claude-example"], enabled: true, key: "secret:anthropic-key", limits: { concurrency: 3 } } },
  ]);
  // editing without a new key keeps the reference
  const again = cloudEdits(cloudFormOf(p), null, p.keyRef);
  assert.equal(again.length, 1);
  assert.equal((again[0].value as Record<string, unknown>).key, "secret:openai-key");
  assert.deepEqual(removeCloudEdits(p), [
    { path: ["upstreams", "openai"], value: null },
    { path: ["secrets", "openai-key"], value: null },
  ]);
  assert.deepEqual(removeCloudEdits({ ...p, keyRef: "secret:shared" }), [{ path: ["upstreams", "openai"], value: null }], "a hand-made secret stays");
});
