// The Tools tab's model (docs/design/TOOLS.md): modes in a set, models per set, helpers.
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  byApprovals,
  effectiveMode,
  freshSetName,
  groupTools,
  idFromTitle,
  listedMode,
  mcpNamePart,
  modelsUsing,
  parseEnv,
  sampleArgs,
  setForModel,
  splitCommand,
  toolMatches,
  validSetName,
  type CatalogTool,
  type ToolSet,
} from "../src/features/tools/toolsModel.ts";

const tool = (name: string, over: Partial<CatalogTool> = {}): CatalogTool => ({
  name,
  description: `${name} does things`,
  risk: "Moderate",
  source: "built-in",
  group: "Files",
  settingsKeys: [],
  mediaKind: null,
  advertisedByDefault: true,
  legacy: null,
  ...over,
});
const set = (name: string, modes: Record<string, string> = {}, unlisted: ToolSet["unlisted"] = "default"): ToolSet => ({ name, modes, unlisted, builtIn: false });
const approvals = { readOnly: true, moderate: false, all: false };

test("a set's own mode wins; MCP servers cover their tools", () => {
  const s = set("Coding", { bash: "allow", "mcp:my-files": "off", mcp_my_files_read: "ask" });
  assert.equal(listedMode(s, "BASH"), "allow");
  assert.equal(listedMode(s, "mcp_my_files_write"), "off");
  assert.equal(listedMode(s, "mcp_my_files_read"), "ask");
  assert.equal(listedMode(s, "glob"), null);
  assert.equal(mcpNamePart("My Files"), "my_files");
});

test("effective modes follow the set, the old lists (Default only), then the unlisted rule", () => {
  const legacyOff = tool("glob", { legacy: "off", risk: "ReadOnly" });
  assert.deepEqual(effectiveMode(legacyOff, set("Default"), approvals), { mode: "off", from: "legacy" });
  assert.deepEqual(effectiveMode(legacyOff, set("Other"), approvals), { mode: "allow", from: "unlisted" });
  assert.equal(effectiveMode(tool("write_file"), set("Default"), approvals).mode, "ask");
  assert.equal(effectiveMode(tool("archive", { advertisedByDefault: false }), set("Default"), approvals).mode, "off");
  assert.equal(effectiveMode(tool("archive", { advertisedByDefault: false }), set("Full", {}, "on"), approvals).mode, "ask");
  assert.equal(effectiveMode(tool("bash"), set("Chat only", {}, "off"), approvals).mode, "off");
  assert.deepEqual(effectiveMode(tool("bash"), set("X", { bash: "allow" }, "off"), approvals), { mode: "allow", from: "set" });
});

test("approvals decide Ask or Always allow by risk", () => {
  assert.equal(byApprovals("ReadOnly", approvals), "allow");
  assert.equal(byApprovals("Moderate", approvals), "ask");
  assert.equal(byApprovals("Dangerous", { readOnly: false, moderate: true, all: true }), "allow");
});

test("models per set, and the set a model gets", () => {
  const doc = { modelSets: { "qwen3-coder": "Coding", "Claude-Sonnet": "Full", z: "Coding" }, defaultSet: "Default", sets: [set("Default"), set("Coding"), set("Full")] };
  assert.deepEqual(modelsUsing(doc, "coding"), ["qwen3-coder", "z"]);
  assert.equal(setForModel(doc, "claude-sonnet"), "Full");
  assert.equal(setForModel(doc, "router/qwen3-coder"), "Coding");
  assert.equal(setForModel(doc, "other"), "Default");
  assert.equal(setForModel({ ...doc, defaultSet: "Gone" }, "other"), "Default");
});

test("grouping, filtering and names", () => {
  const g = groupTools([tool("b"), tool("a"), tool("git_log", { group: "Git" })]);
  assert.deepEqual(
    g.map((x) => [x.group, x.tools.map((t) => t.name)]),
    [
      ["Files", ["a", "b"]],
      ["Git", ["git_log"]],
    ],
  );
  assert.ok(toolMatches(tool("read_file"), "READ"));
  assert.ok(toolMatches(tool("x", { source: "mcp" }), "mcp"));
  assert.ok(!toolMatches(tool("x"), "nothing"));
  const sets = [set("New set"), set("New set 2")];
  assert.equal(freshSetName("New set", sets), "New set 3");
  assert.equal(freshSetName("Pi", sets), "Pi");
  assert.ok(validSetName("Chat only"));
  assert.ok(!validSetName(" x"));
  assert.ok(!validSetName("a/b"));
  assert.ok(!validSetName(""));
  assert.equal(idFromTitle("My Weather!"), "my_weather");
  assert.equal(idFromTitle("123 go"), "t_123_go");
  assert.equal(idFromTitle("!!!"), "tool");
});

test("MCP command lines and environments", () => {
  assert.deepEqual(splitCommand('npx -y @scope/server "/my data" \'\''), { command: "npx", args: ["-y", "@scope/server", "/my data", ""] });
  assert.deepEqual(splitCommand("  "), { command: "", args: [] });
  assert.deepEqual(parseEnv("A=1\n# c\n\nB = two=2\nbad"), { A: "1", B: "two=2" });
});

test("test arguments start from the schema", () => {
  const f = {
    name: "f",
    parameters: { type: "object", properties: { a: { type: "string" }, n: { type: "integer", default: 3 }, u: { enum: ["x", "y"] }, b: { type: "boolean" }, l: { type: "array" } } },
  };
  assert.deepEqual(sampleArgs(f), { a: "", n: 3, u: "x", b: false, l: [] });
});
