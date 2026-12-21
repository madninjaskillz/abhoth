// Teams (docs/design/TEAMS.md): the editor's state changes, validation and the mode picker's Team
// section (src/features/teams/teamsModel.ts).
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  STARTER_ID, bodyOf, currentTeamId, editorReducer, freeName, hasErrors, knownModel, leadMember, leadModel, modelOptions, newTeamName,
  newTeamSources, problems, startEditing, teamChoices, toggle, type EditorState, type Team, type TeamsDoc,
} from "../src/features/teams/teamsModel.ts";

const member = (name: string, extra: Partial<Team["members"][number]> = {}): Team["members"][number] => ({
  name,
  description: `${name} does things`,
  prompt: `You are ${name}. {{TASK}}`,
  model: "",
  effort: "",
  watches: ["llm"],
  tools: null,
  ...extra,
});

const team = (): Team => ({
  id: "game-dev-1a2b3c",
  name: "Game dev",
  owner: "ann",
  lead: "lead",
  members: [member("lead", { model: "lead", description: "", prompt: "Lead. {{TEAM}}" }), member("engineer", { model: "big" }), member("writer")],
  builtin: false,
  from: STARTER_ID,
  created: 1,
  updated: 2,
});

const starter: Team = { ...team(), id: STARTER_ID, name: "Starter team", owner: null, builtin: true, from: null };
const doc: TeamsDoc = { teams: [team()], templates: [starter], selected: null, kinds: ["llm", "image"], tools: [] };

const run = (s: EditorState, ...actions: Parameters<typeof editorReducer>[1][]) => actions.reduce(editorReducer, s);

test("editing starts on the lead, clean", () => {
  const s = startEditing(team());
  assert.equal(s.open, 0);
  assert.equal(s.dirty, false);
  // a copy: editing never changes the loaded team
  const t = team();
  const e = run(startEditing(t), { type: "set", index: 1, patch: { model: "fast" } });
  assert.equal(t.members[1].model, "big");
  assert.equal(e.team.members[1].model, "fast");
});

test("add a member: a free name, opened, and the team needs saving", () => {
  let s = run(startEditing(team()), { type: "add" });
  assert.equal(s.team.members.length, 4);
  assert.equal(s.team.members[3].name, "member");
  assert.equal(s.open, 3);
  assert.equal(s.dirty, true);
  s = run(s, { type: "add" });
  assert.equal(s.team.members[4].name, "member-2");
  // a new member has no description yet: the editor says so before saving
  assert.ok(problems(s.team, null).some((p) => p.level === "error" && p.text.includes("description")));
  s = run(s, { type: "set", index: 3, patch: { description: "Builds levels" } }, { type: "set", index: 4, patch: { description: "Tests" } });
  assert.equal(hasErrors(problems(s.team, null)), false);
});

test("change a member's model and edit its prompt", () => {
  const s = run(startEditing(team()), { type: "set", index: 1, patch: { model: "claude-haiku" } }, { type: "set", index: 1, patch: { prompt: "Build it well. {{TASK}}" } });
  assert.equal(s.team.members[1].model, "claude-haiku");
  assert.equal(s.team.members[1].prompt, "Build it well. {{TASK}}");
  // the save body carries both
  const body = bodyOf(s.team);
  assert.equal(body.members[1].model, "claude-haiku");
  assert.equal(body.members[1].prompt, "Build it well. {{TASK}}");
});

test("remove, duplicate and reorder members", () => {
  let s = run(startEditing(team()), { type: "duplicate", index: 1 });
  assert.deepEqual(s.team.members.map((m) => m.name), ["lead", "engineer", "engineer-2", "writer"]);
  assert.equal(s.open, 2);
  s = run(s, { type: "move", index: 2, by: 1 });
  assert.deepEqual(s.team.members.map((m) => m.name), ["lead", "engineer", "writer", "engineer-2"]);
  assert.equal(s.open, 3, "the open member moves with itself");
  assert.equal(run(s, { type: "move", index: 3, by: 1 }), run(s, { type: "move", index: 3, by: 1 }));
  assert.deepEqual(run(s, { type: "move", index: 0, by: -1 }).team.members.map((m) => m.name), ["lead", "engineer", "writer", "engineer-2"]);
  s = run(s, { type: "remove", index: 1 });
  assert.deepEqual(s.team.members.map((m) => m.name), ["lead", "writer", "engineer-2"]);
  // duplicating the lead doesn't make a second `lead`
  assert.equal(run(s, { type: "duplicate", index: 0 }).team.members[1].name, "lead-copy");
});

test("the lead: chosen, kept across a rename, and missing after removal", () => {
  let s = run(startEditing(team()), { type: "setLead", name: "engineer" });
  assert.equal(leadMember(s.team)?.name, "engineer");
  assert.equal(leadModel(s.team), "big");
  // the old `lead` member now must be renamed or removed
  assert.ok(problems(s.team, null).some((p) => p.text.includes("'lead'")));
  s = run(s, { type: "set", index: 1, patch: { name: "boss" } });
  assert.equal(s.team.lead, "boss");
  s = run(s, { type: "remove", index: 1 });
  assert.equal(s.team.lead, "");
  const found = problems(s.team, null);
  assert.ok(found.some((p) => p.level === "error" && p.text === "Choose the member that leads the team."));
  // a lead on `lead` (or none): the router's deprecated lead alias decides
  assert.equal(leadModel(team()), null);
});

test("validation: names, prompts, unknown models only warn", () => {
  const t = team();
  t.members[2].name = "Bad Name";
  t.members[1].prompt = " ";
  t.members[1].model = "not-loaded-yet";
  const found = problems(t, ["swift", "claude-opus"]);
  assert.ok(found.some((p) => p.level === "error" && p.text.includes("a-z")));
  assert.ok(found.some((p) => p.level === "error" && p.text.includes("prompt is empty")));
  const w = found.find((p) => p.level === "warning")!;
  assert.match(w.text, /doesn't list not-loaded-yet now \(it may load later\)/);
  // no model list: no warnings
  assert.equal(problems(t, null).some((p) => p.level === "warning"), false);
  assert.equal(knownModel("BIG", []), true);
  assert.equal(knownModel("", []), true);
  assert.equal(knownModel("Swift", ["swift"]), true);
  const dup = team();
  dup.members[2].name = "engineer";
  assert.ok(problems(dup, null).some((p) => p.text.includes("Two members")));
  const nameless = { ...team(), name: " " };
  assert.ok(problems(nameless, null).some((p) => p.text === "Give the team a name."));
});

test("saved: the editor takes the server's team and is clean again", () => {
  const s = run(startEditing(team()), { type: "set", index: 2, patch: { effort: "low" } });
  assert.equal(s.dirty, true);
  const saved = { ...bodyOf(s.team), updated: 3 };
  const after = run(s, { type: "saved", team: saved });
  assert.equal(after.dirty, false);
  assert.equal(after.team.updated, 3);
  assert.equal(after.team.members[2].effort, "low");
});

test("the model dropdown: the Lead's, aliases with what they name now, the router's models, and an unlisted current", () => {
  const aliases = { layout: "daily", aliases: { big: "swift", fast: "dense" }, autoChat: "swift" };
  const o = modelOptions("gone-model", ["claude-opus", "swift", "big"], aliases, false);
  assert.deepEqual(o[0], { value: "", label: "the Lead's model" });
  assert.deepEqual(o.slice(1, 7).map((x) => x.value), ["auto", "big", "fast", "lead", "image", "music"]);
  assert.match(o.find((x) => x.value === "big")!.label, /→ swift$/);
  assert.match(o.find((x) => x.value === "auto")!.label, /→ swift$/);
  assert.deepEqual(o.slice(7).map((x) => x.value), ["claude-opus", "swift", "gone-model"]);
  assert.equal(o.at(-1)!.label, "gone-model (not listed now)");
  // the lead: no `lead` option (it is the lead model), empty means the router's lead alias
  const l = modelOptions("", [], null, true);
  assert.equal(l.some((x) => x.value === "lead"), false);
  assert.match(l[0].label, /lead alias/);
});

test("watches keep the kinds' order", () => {
  assert.deepEqual(toggle(["image"], "llm", true, ["llm", "image"]), ["llm", "image"]);
  assert.deepEqual(toggle(["llm", "image"], "llm", false, ["llm", "image"]), ["image"]);
});

test("the mode picker's Team section: choices, the current team, and new team sources", () => {
  assert.deepEqual(teamChoices(doc).map((c) => [c.id, c.label]), [["game-dev-1a2b3c", "Game dev"], [STARTER_ID, "Starter team (built-in)"]]);
  assert.equal(currentTeamId(undefined, doc), STARTER_ID);
  assert.equal(currentTeamId(undefined, { ...doc, selected: "game-dev-1a2b3c" }), "game-dev-1a2b3c");
  assert.equal(currentTeamId({ team: "x", name: "X", mine: true, explicit: true }, { ...doc, selected: "y" }), "x");
  assert.deepEqual(newTeamSources(doc).map((c) => c.label), ["Starter team (template)", "Copy of Game dev"]);
  assert.equal(newTeamName(doc, STARTER_ID), "My team");
  assert.equal(newTeamName({ ...doc, teams: [{ ...team(), name: "My team" }] }, STARTER_ID), "My team 2");
  assert.equal(newTeamName(doc, "game-dev-1a2b3c"), "Game dev (copy)");
  assert.equal(freeName(["a", "a-2"], "a"), "a-3");
  assert.equal(freeName([], "Weird Name!"), "weird-name-");
  assert.equal(freeName([], "!!"), "member");
});
