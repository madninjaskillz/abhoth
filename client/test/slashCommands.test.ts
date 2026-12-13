// The chat's slash commands (slashCommands.ts has no imports): what a line does when sent, and
// what the menu offers while a command name is typed.
import { test } from "node:test";
import assert from "node:assert/strict";
import { SLASH_COMMANDS, completion, helpText, isExact, matchCommands, menuQuery, modelArg, parseInput } from "../src/features/chat/slashCommands.ts";

const cmd = (text: string) => {
  const p = parseInput(text);
  return p.kind === "command" ? [p.command.name, p.args] : ["prompt", p.text];
};

test("known commands run here, with the rest of the line as arguments", () => {
  assert.deepEqual(cmd("/clear"), ["clear", ""]);
  assert.deepEqual(cmd("  /CLEAR  "), ["clear", ""]);
  assert.deepEqual(cmd("/compact keep the API notes\nand the plan"), ["compact", "keep the API notes\nand the plan"]);
  assert.deepEqual(cmd("/model inkling2-mini"), ["model", "inkling2-mini"]);
  assert.deepEqual(cmd("/help"), ["help", ""]);
  // The CLI's aliases.
  assert.deepEqual(cmd("/c"), ["clear", ""]);
  assert.deepEqual(cmd("/m auto"), ["model", "auto"]);
  assert.deepEqual(cmd("/?"), ["help", ""]);
});

test("anything else starting with / goes to the model as typed; // sends a literal /", () => {
  assert.deepEqual(cmd("/foo bar"), ["prompt", "/foo bar"]);
  assert.deepEqual(cmd("/src/app.py is broken"), ["prompt", "/src/app.py is broken"]);
  assert.deepEqual(cmd("/uncensored on"), ["prompt", "/uncensored on"]);
  assert.deepEqual(cmd("//clear"), ["prompt", "/clear"]);
  assert.deepEqual(cmd("//etc/hosts is odd"), ["prompt", "/etc/hosts is odd"]);
  assert.deepEqual(cmd("clear the cache"), ["prompt", "clear the cache"]);
  assert.deepEqual(cmd("/clearly not"), ["prompt", "/clearly not"]);
});

test("the menu shows while a command name is typed at the start", () => {
  assert.equal(menuQuery("/"), "");
  assert.equal(menuQuery("/comp"), "comp");
  assert.equal(menuQuery("/compact "), null, "arguments started: closed");
  assert.equal(menuQuery("//"), null, "the escape closes it");
  assert.equal(menuQuery("/src/app.py"), null);
  assert.equal(menuQuery(" /clear"), null, "only at the very start");
  assert.equal(menuQuery("hello /clear"), null);
});

test("matching: names first, then aliases, then names containing the text", () => {
  assert.deepEqual(matchCommands("").map((c) => c.name), SLASH_COMMANDS.map((c) => c.name));
  assert.deepEqual(matchCommands("c").map((c) => c.name), ["clear", "compact"]);
  assert.deepEqual(matchCommands("CO").map((c) => c.name), ["compact"]);
  assert.deepEqual(matchCommands("m").map((c) => c.name), ["model", "compact"]);
  assert.deepEqual(matchCommands("?").map((c) => c.name), ["help"]);
  assert.deepEqual(matchCommands("zzz"), []);
});

test("picking completes the name; Enter on a full name runs it", () => {
  const by = (n: string) => SLASH_COMMANDS.find((c) => c.name === n)!;
  assert.equal(completion(by("clear")), "/clear");
  assert.equal(completion(by("compact")), "/compact ");
  assert.equal(completion(by("model")), "/model ");
  assert.ok(isExact(by("clear"), "clear"));
  assert.ok(isExact(by("clear"), "C"));
  assert.ok(!isExact(by("clear"), "cl"));
});

test("help lists every command and the escape", () => {
  const h = helpText();
  for (const c of SLASH_COMMANDS) assert.ok(h.includes(`/${c.name}`), c.name);
  assert.ok(h.includes("/compact [instructions]"));
  assert.ok(h.includes("//"));
});

test("/model default goes back to the session's default", () => {
  assert.equal(modelArg("default"), null);
  assert.equal(modelArg(" Default "), null);
  assert.equal(modelArg("qwen4-35b-a3b"), "qwen4-35b-a3b");
});
