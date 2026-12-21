// The router admin forms (D151): router.toml sections <-> form fields and edits, router.json's
// model list, and the page's relative URLs (plain node, no DOM).
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  cardForm, cardRuns, cardSummary, cardValue, claudeForm, claudeValue, codexForm, codexValue, engineForm, engineValue, layoutForm, layoutValue, linesToMap, modelBadges, modelForm, modelValue,
  sectionEdits, serverForm, spanText, serverValue, upstreamForm, upstreamValue, usedBy, validateCard, validateClaude, validateEngine, validateLayout, validateModel,
  validateServer, validateUpstream, withDeployment, type Obj,
} from "../src/features/router/forms/formModel.ts";
import { pageUrl } from "../src/features/router/admin/session.ts";

const data: Obj = {
  version: 1,
  servers: { gpu: { title: "GPU host", host: "gpu-host", exec: "ssh", ssh: { user: "abhoth-exec", key: "secret:ssh_gpu", host_key: "SHA256:x" }, ready: [{ builtin: "docker-up" }] } },
  cards: {
    A: { server: "gpu", gpu_uuid: "GPU-aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", vram_gib: 32.0, cpus: "0-23" },
    B: { server: "gpu", gpu_uuid: "GPU-bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", vram_gib: 32.0 },
  },
  engines: { ninfer: { driver: "docker", port: { A: 8094, B: 8096 }, run: { docker: ["x"] }, profiles: { "4lane": { lanes: 4, vram_gib: 7.5 }, "2lane": { lanes: 2 } } } },
  models: { dense: { title: "Dense" } },
  layouts: { x2: { title: "Both", cards: { A: { engine: "ninfer", profile: "4lane", model: "dense" }, B: "same" } } },
};

test("a server form keeps what it does not show and refuses a literal key", () => {
  const f = serverForm("gpu", data.servers && (data.servers as Obj).gpu);
  assert.equal(f.sshUser, "abhoth-exec");
  const v = serverValue({ ...f, host: "gpu-2", sshPort: "2222" }, (data.servers as Obj).gpu);
  assert.equal(v.host, "gpu-2");
  assert.deepEqual(v.ssh, { user: "abhoth-exec", key: "secret:ssh_gpu", host_key: "SHA256:x", port: 2222 });
  assert.deepEqual(v.ready, [{ builtin: "docker-up" }], "hooks the form doesn't show are kept");
  assert.ok(validateServer({ ...f, sshKey: "-----BEGIN OPENSSH" }, ["gpu"], "gpu").sshKey);
  assert.ok(validateServer({ ...f, id: "gpu" }, ["gpu"], null).id, "duplicate id");
  assert.deepEqual(validateServer(f, ["gpu"], "gpu"), {});
  assert.equal(serverValue({ ...f, exec: "local" }, undefined).ssh, undefined);
});

test("cards: uuid, server, numbers; what each layout runs on them with lanes", () => {
  const f = cardForm("A", (data.cards as Obj).A);
  assert.equal(f.vramGib, "32");
  assert.deepEqual(validateCard(f, ["A", "B"], "A", ["gpu"]), {});
  assert.ok(validateCard({ ...f, gpuUuid: "nope" }, [], null, ["gpu"]).gpuUuid);
  assert.ok(validateCard({ ...f, server: "other" }, [], null, ["gpu"]).server);
  assert.ok(validateCard({ ...f, cpus: "a-b" }, [], null, ["gpu"]).cpus);
  assert.equal(validateCard({ ...f, managed: false, gpuUuid: "" }, [], null, ["gpu"]).gpuUuid, undefined, "unmanaged cards need no uuid");
  const v = cardValue({ ...f, vramGib: "24", onDemand: true, managed: false }, (data.cards as Obj).A);
  assert.equal(v.vram_gib, 24);
  assert.equal(v.on_demand, true);
  assert.equal(v.managed, false);
  const runs = cardRuns(data, "B");
  assert.deepEqual(runs, [{ layout: "x2", title: "Both", engine: "ninfer", engineTitle: "ninfer", profile: "4lane", model: "dense", lanes: 4 }], "same resolves to the card before");
  const titled = { ...data, engines: { ninfer: { ...((data.engines as Obj).ninfer as Obj), title: "NInfer-V100 (fork)" } } };
  assert.equal(cardRuns(titled, "B")[0].engineTitle, "NInfer-V100 (fork)", "runs show the engine's title, keep its id");
  assert.equal(cardRuns(titled, "B")[0].engine, "ninfer");
  assert.deepEqual(usedBy(data, "servers", "gpu"), ["card A", "card B"]);
  assert.deepEqual(usedBy(data, "engines", "ninfer"), ["layout x2"]);
});

test("engines: per-card ports, profiles (lanes) checked and kept", () => {
  const f = engineForm("ninfer", (data.engines as Obj).ninfer);
  assert.equal(f.port, "A = 8094\nB = 8096");
  assert.equal(f.profiles.length, 2);
  assert.deepEqual(validateEngine(f, ["ninfer"], "ninfer"), {});
  const bad = { ...f, port: "A = x", profiles: [...f.profiles, { id: "4lane", title: "", lanes: "0", ctx: "", vramGib: "", build: "" }] };
  const e = validateEngine(bad, [], null);
  assert.ok(e.port && e["profiles.2.id"] && e["profiles.2.lanes"]);
  const v = engineValue({ ...f, profiles: [{ ...f.profiles[0], lanes: "8" }] }, (data.engines as Obj).ninfer);
  assert.deepEqual(v.profiles, { "4lane": { lanes: 8, vram_gib: 7.5 } });
  assert.deepEqual(v.run, { docker: ["x"] }, "the start command is kept");
  assert.deepEqual(engineValue({ ...f, port: "8080" }, undefined).port, 8080);
});

test("engines: title, description and source are edited; empty ones are left out", () => {
  const f = engineForm("ninfer", (data.engines as Obj).ninfer);
  assert.deepEqual([f.title, f.description, f.source], ["", "", ""]);
  const v = engineValue({ ...f, title: " NInfer-V100 ", description: "Our V100 fork.\nTwo lines.", source: "https://github.com/x/ninfer @ abc123" }, (data.engines as Obj).ninfer);
  assert.equal(v.title, "NInfer-V100");
  assert.equal(v.description, "Our V100 fork.\nTwo lines.");
  assert.equal(v.source, "https://github.com/x/ninfer @ abc123");
  const back = engineForm("ninfer", v);
  assert.equal(back.source, "https://github.com/x/ninfer @ abc123");
  const cleared = engineValue({ ...back, description: "  ", source: "" }, v);
  assert.ok(!("description" in cleared) && !("source" in cleared), "cleared fields are removed, not saved empty");
  assert.equal(cleared.title, "NInfer-V100");
});

test("layouts: off / same / runs, checked against engines, profiles and models", () => {
  const f = layoutForm("x2", (data.layouts as Obj).x2, ["A", "B", "C"]);
  assert.equal(f.cards.B.kind, "same");
  assert.equal(f.cards.C.kind, "unset");
  assert.deepEqual(validateLayout(f, ["x2"], "x2", data), {});
  const bad = { ...f, cards: { ...f.cards, A: { kind: "spec" as const, engine: "ninfer", profile: "9lane", model: "dense" } } };
  assert.match(validateLayout(bad, [], null, data)["cards.A"], /profiles/);
  const sameFirst = { ...f, cards: { A: { kind: "same" as const, engine: "", profile: "", model: "" } } };
  assert.ok(validateLayout(sameFirst, [], null, data)["cards.A"]);
  assert.deepEqual(layoutValue({ ...f, cards: { ...f.cards, C: { kind: "off", engine: "", profile: "", model: "" } } }, undefined).cards, {
    A: { engine: "ninfer", profile: "4lane", model: "dense" },
    B: "same",
    C: "off",
  });
});

test("layouts with roles (0.17.0): a one-role list edits like a spec, several roles and held are kept as written", () => {
  const roles = [
    { role: "llm", engine: "ninfer", profile: "2lane", model: "small", vram_gib: 12 },
    { role: "image", engine: "comfyui", model: "qimg", vram_gib: 14, start_last: true },
  ];
  const l = { cards: { A: [{ role: "llm", engine: "ninfer", profile: "4lane", model: "dense", vram_gib: 20 }], B: roles, C: "held" } };
  const f = layoutForm("v2", l, ["A", "B", "C"]);
  assert.equal(f.cards.A.kind, "spec");
  assert.equal(f.cards.A.profile, "4lane");
  assert.equal(f.cards.B.kind, "kept");
  assert.equal(f.cards.C.kind, "kept");
  assert.deepEqual(validateLayout(f, [], null, data), {});
  const v = layoutValue({ ...f, cards: { ...f.cards, A: { ...f.cards.A, profile: "2lane" } } }, l).cards as Obj;
  assert.deepEqual(v.A, [{ role: "llm", engine: "ninfer", profile: "2lane", model: "dense", vram_gib: 20 }], "the role's other keys are kept");
  assert.deepEqual(v.B, roles);
  assert.equal(v.C, "held");
  const withRoles = { ...data, layouts: { v2: l } };
  assert.deepEqual(cardRuns(withRoles, "B").map((r) => r.model), ["small"], "the role a switch runs");
  assert.deepEqual(usedBy(withRoles, "engines", "comfyui"), ["layout v2"]);
  assert.equal(cardSummary(roles), "llm: ninfer/2lane small (12 GiB) + image: comfyui qimg (14 GiB)");
  assert.equal(cardSummary({ engine: "ninfer", profile: "4lane", model: "dense" }), "ninfer/4lane dense");
});

test("a rename is a removal and a set", () => {
  assert.deepEqual(sectionEdits("cards", "C", "B", { server: "gpu" }), [
    { path: ["cards", "B"], value: null },
    { path: ["cards", "C"], value: { server: "gpu" } },
  ]);
  assert.deepEqual(sectionEdits("cards", "B", "B", {}), [{ path: ["cards", "B"], value: {} }]);
});

const gw: Obj = {
  upstreams: { A: { url: "http://gpu-host:8094", engine: "ninfer", lanes: 4, keyFile: "/run/secrets/k" }, B: { url: "http://gpu-host:8096", lanes: 4 } },
  deployments: [
    { name: "dense", cards: ["A", "B"], servedId: "dense-27b", modelInfo: { max_input_tokens: 131072, supports_vision: true, engine: "ninfer" } },
    { name: "flash", cards: ["B"], servedId: "moe", params: { reasoning_effort: "low" }, modelInfo: { effort_levels: ["low", "high"] } },
  ],
  claude: { enabled: false, access: "admins", routes: { "claude-opus": "opus" }, accessNote: "kept" },
};

test("the model list: capabilities into model_info, other keys kept, checked", () => {
  const f = modelForm((gw.deployments as Obj[])[0]);
  assert.equal(f.contextTokens, "131072");
  assert.ok(f.vision && !f.tools);
  assert.deepEqual(validateModel(f, ["A", "B"], false), {});
  assert.ok(validateModel({ ...f, cards: ["Z"] }, ["A", "B"], false).cards);
  assert.ok(validateModel({ ...f, cards: [] }, ["A", "B"], false).cards);
  assert.ok(validateModel({ ...f, params: "{nope" }, ["A"], false).params);
  assert.ok(validateModel({ ...f, thinkingOffEffort: "max" }, ["A"], false).thinkingOffEffort);
  const v = modelValue({ ...f, tools: true, effortLevels: "low, medium", thinkingOffEffort: "low" }, (gw.deployments as Obj[])[0]);
  assert.deepEqual(v.modelInfo, { max_input_tokens: 131072, supports_vision: true, engine: "ninfer", supports_function_calling: true, effort_levels: ["low", "medium"], thinking_off_effort: "low" });
  assert.deepEqual(modelBadges(v), ["128k ctx", "vision", "tools", "reasoning"]);
  const f2 = modelForm((gw.deployments as Obj[])[1]);
  assert.equal(JSON.parse(f2.params).reasoning_effort, "low");
  const text = withDeployment(gw, -1, modelValue({ ...modelForm(undefined), name: "new", servedId: "n", cards: ["A"] }, undefined));
  const parsed = JSON.parse(text);
  assert.equal(parsed.deployments.length, 3);
  assert.ok(text.endsWith("\n"));
  assert.equal(JSON.parse(withDeployment(gw, 0, null)).deployments[0].name, "flash");
  assert.equal((gw.deployments as Obj[]).length, 2, "the loaded document is not changed");
});

test("upstreams and the Claude block", () => {
  const u = upstreamForm("A", (gw.upstreams as Obj).A);
  assert.deepEqual(validateUpstream(u, ["A", "B"], "A"), {});
  assert.ok(validateUpstream({ ...u, url: "gpu-host:8094" }, [], null).url);
  assert.ok(validateUpstream({ ...u, keyFile: "sk-live" }, [], null).keyFile);
  assert.ok(validateUpstream({ ...u, card: "B" }, ["A", "B"], "A").card);
  assert.deepEqual(upstreamValue({ ...u, url: "http://x:1/", online: false }, (gw.upstreams as Obj).A), { url: "http://x:1", engine: "ninfer", lanes: 4, keyFile: "/run/secrets/k", online: false });
  const c = claudeForm(gw.claude);
  assert.deepEqual(linesToMap(c.routes).map, { "claude-opus": "opus" });
  assert.deepEqual(validateClaude(c), {});
  assert.ok(validateClaude({ ...c, access: "everyone" }).access);
  const cv = claudeValue({ ...c, enabled: true, access: "keys:bench" }, gw.claude);
  assert.equal(cv.enabled, true);
  assert.equal(cv.access, "keys:bench");
  assert.equal(cv.accessNote, "kept");
});

test("the Codex block: the Claude block's keys plus its login folder", () => {
  const original = { enabled: false, routes: { "codex-gpt": "default" }, codexHome: "/data/router/codex/home", disableFeatures: ["shell_tool"] };
  const f = codexForm(original);
  assert.equal(f.access, "admins");
  assert.equal(f.codexHome, "/data/router/codex/home");
  assert.deepEqual(linesToMap(f.routes).map, { "codex-gpt": "default" });
  assert.deepEqual(validateClaude(f), {});
  const v = codexValue({ ...f, enabled: true, maxSessions: "8", routes: "codex-gpt = gpt-6.3-astra", codexHome: " " }, original);
  assert.equal(v.enabled, true);
  assert.equal(v.maxSessions, 8);
  assert.deepEqual(v.routes, { "codex-gpt": "gpt-6.3-astra" });
  assert.equal(v.codexHome, undefined, "an empty folder is left out");
  assert.deepEqual(v.disableFeatures, ["shell_tool"], "keys the form does not show are kept");
  assert.equal(codexForm(undefined).codexHome, "");
});

test("the page's URLs are relative to it (any proxy prefix)", () => {
  assert.equal(pageUrl("session", "https://h/admin/"), "/admin/session");
  assert.equal(pageUrl("api", "https://h/router/admin/#keys"), "/router/admin/api");
  assert.equal(pageUrl("login", "http://h/api/settings/connection/router-admin/ui/"), "/api/settings/connection/router-admin/ui/login");
  // D154: Sign in with Abhoth starts beside the sign-in, under any prefix
  assert.equal(pageUrl("sso", "https://h/router/admin/"), "/router/admin/sso");
});

test("D153: a CPU card round trip: load, edit, the edits, save: never a GPU field", () => {
  const original: Obj = {
    server: "gpu", device: "cpu", label: "EPYC (CPU)", cores: 96, ram_gib: 64.0,
    managed: false, on_demand: false, engines: { music: ["sa3"] },
  };
  const f = cardForm("DT-CPU", original);
  assert.equal(f.device, "cpu");
  assert.equal(f.gpuUuid, "");
  assert.equal(f.vramGib, "");
  assert.equal(f.ramGib, "64");
  assert.equal(f.cores, "96");
  assert.equal(f.managed, false);
  assert.equal(f.onDemand, false);
  assert.deepEqual(validateCard(f, ["DT-CPU"], "DT-CPU", ["gpu"]), {}, "no GPU UUID is asked for");
  // saving unchanged changes nothing
  assert.deepEqual(cardValue(f, original), original);
  // an edit: only the RAM budget changes, and no GPU field comes back
  const edits = sectionEdits("cards", "DT-CPU", "DT-CPU", cardValue({ ...f, ramGib: "96", reserveGib: "4" }, original));
  assert.equal(edits.length, 1);
  assert.deepEqual(edits[0].path, ["cards", "DT-CPU"]);
  const v = edits[0].value as Obj;
  assert.deepEqual(v, { ...original, ram_gib: 96, reserve_gib: 4 });
  for (const k of ["gpu_uuid", "vram_gib"]) assert.equal(k in v, false, k);
  // what the user saw live: a stray value in the UUID field is dropped, never validated
  const stray = cardForm("DT-CPU", { ...original, gpu_uuid: "CPU" });
  assert.equal(stray.gpuUuid, "");
  assert.deepEqual(validateCard(stray, [], "DT-CPU", ["gpu"]), {});
  assert.equal("gpu_uuid" in cardValue(stray, { ...original, gpu_uuid: "CPU" }), false);
  // a CPU card cannot be made managed or switchable from the form
  const forced = cardValue({ ...f, managed: true, onDemand: true }, original);
  assert.equal(forced.managed, false);
  assert.equal(forced.on_demand, false);
  // the RAM budget is required, cores must be whole
  assert.ok(validateCard({ ...f, ramGib: "" }, [], null, ["gpu"]).ramGib);
  assert.ok(validateCard({ ...f, cores: "1.5" }, [], null, ["gpu"]).cores);
});

test("D153: a new CPU card from a blank form; GPU cards keep no CPU fields", () => {
  const blank = { ...cardForm("", {}), id: "GPU-CPU", server: "gpu", device: "cpu" as const, ramGib: "32", cores: "8" };
  assert.deepEqual(validateCard(blank, [], null, ["gpu"]), {});
  const v = cardValue(blank, undefined);
  assert.deepEqual(v, { server: "gpu", device: "cpu", ram_gib: 32, cores: 8, managed: false });
  const a = cardForm("A", (data.cards as Obj).A);
  assert.equal(a.device, "gpu");
  const g = cardValue(a, (data.cards as Obj).A);
  for (const k of ["device", "ram_gib", "cores"]) assert.equal(k in g, false, k);
});

test("a layout with one server over A+B (devices, B held): the span and its memory together, devices kept on save", () => {
  const l = { title: "Over both", cards: { A: { engine: "ninfer", profile: "4lane", model: "dense", devices: ["A", "B"] }, B: "held" } };
  const two = { ...data, layouts: { ab: l } };
  assert.equal(spanText(two, ["A", "B"]), "A+B · 64 GiB");
  assert.equal(spanText(two, ["A"]), "", "one card is no span");
  assert.equal(spanText({ cards: { A: { vram_gib: 32 } } }, ["A", "B"]), "A+B", "a card with no size leaves the total out");
  assert.equal(cardSummary(l.cards.A, two), "ninfer/4lane dense · over A+B · 64 GiB");
  assert.equal(cardSummary(l.cards.A), "ninfer/4lane dense · over A+B", "no card sizes: the span alone");
  // card A runs it over both; held card B shows the same server, held by A
  assert.deepEqual(cardRuns(two, "A"), [{ layout: "ab", title: "Over both", engine: "ninfer", engineTitle: "ninfer", profile: "4lane", model: "dense", lanes: 4, span: "A+B · 64 GiB" }]);
  assert.deepEqual(cardRuns(two, "B"), [{ layout: "ab", title: "Over both", engine: "ninfer", engineTitle: "ninfer", profile: "4lane", model: "dense", lanes: 4, span: "A+B · 64 GiB", heldBy: "A" }]);
  // the editor keeps devices (saving used to drop them, leaving B "held" by nobody)
  const f = layoutForm("ab", l, ["A", "B"]);
  assert.equal(f.cards.A.kind, "spec");
  assert.deepEqual(f.cards.A.devices, ["A", "B"]);
  assert.equal(f.cards.B.kind, "kept");
  const v = layoutValue({ ...f, cards: { ...f.cards, A: { ...f.cards.A, profile: "2lane" } } }, l).cards as Obj;
  assert.deepEqual(v.A, { engine: "ninfer", profile: "2lane", model: "dense", devices: ["A", "B"] });
  assert.equal(v.B, "held");
  // a one-card spec saves without devices
  const one = layoutValue(layoutForm("x2", (data.layouts as Obj).x2, ["A", "B"]), (data.layouts as Obj).x2).cards as Obj;
  assert.deepEqual(one.A, { engine: "ninfer", profile: "4lane", model: "dense" });
});
