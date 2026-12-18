// How an open tool card shows a call's arguments: a shell command as a script, other tools as
// indented JSON with multi-line strings as blocks, and unparsed (streaming) arguments as they came.
import { test } from "node:test";
import assert from "node:assert/strict";
import { isShellTool, prettyArgs, toolArgsView } from "../src/features/chat/toolArgs.ts";

test("a Bash heredoc reads as a script, its other arguments as chips", () => {
  const command = "cd S:/pinstantSP && python - <<'EOF'\nimport sys\nprint(1)\nEOF";
  const v = toolArgsView("Bash", JSON.stringify({ command, timeout: 500, description: "Run it" }));
  assert.deepEqual(v, { kind: "command", command, rest: [["timeout", "500"], ["description", "Run it"]] });
});

test("shell tools from every engine are recognised", () => {
  for (const n of ["bash", "Bash", "shell", "PowerShell", "exec_command", "run_command", "execute_command", "local_shell"]) {
    assert.ok(isShellTool(n), n);
  }
  for (const n of ["read", "Write", "grep", "generate_image", "web_fetch"]) assert.ok(!isShellTool(n), n);
});

test("an argv command shows its script, or joins", () => {
  const a = toolArgsView("shell", JSON.stringify({ command: ["bash", "-lc", "ls\npwd"], workdir: "/x" }));
  assert.deepEqual(a, { kind: "command", command: "ls\npwd", rest: [["workdir", "/x"]] });
  const b = toolArgsView("shell", JSON.stringify({ command: ["git", "commit", "-m", "a b"] }));
  assert.equal(b.kind === "command" && b.command, 'git commit -m "a b"');
});

test("a shell tool without a command falls back to JSON", () => {
  assert.deepEqual(toolArgsView("bash", '{"id":3}'), { kind: "json", text: '{"id":3}' });
});

test("other tools: short args stay inline, multi-line strings become blocks", () => {
  assert.equal(prettyArgs({ path: "a.txt", limit: 5 }), '{"path":"a.txt","limit":5}');
  const v = toolArgsView("write", JSON.stringify({ path: "a.py", content: "import os\nprint(os.getcwd())\n" }));
  assert.deepEqual(v, {
    kind: "json",
    text: '{\n  "path": "a.py",\n  "content": |\n    import os\n    print(os.getcwd())\n}',
  });
});

test("partial or non-JSON arguments are shown as they came", () => {
  assert.deepEqual(toolArgsView("Bash", '{"command": "ls -l'), { kind: "raw", text: '{"command": "ls -l' });
  assert.deepEqual(toolArgsView("read", ""), { kind: "raw", text: "" });
});
