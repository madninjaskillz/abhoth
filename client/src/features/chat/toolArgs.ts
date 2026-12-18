// How an open tool card shows a call's arguments. A shell tool's command reads as a script (real
// line breaks, the other arguments as key: value chips); any other tool's arguments are indented
// JSON, with a string that holds line breaks drawn as a block under its key instead of "\n"
// escapes. Arguments that don't parse (still streaming, or not JSON) are shown as they came.
// No React or runtime imports, so plain node can test it (test/toolArgs.test.ts).

export type ToolArgsView =
  | { kind: "command"; command: string; rest: [string, string][] }
  | { kind: "json"; text: string }
  | { kind: "raw"; text: string };

/** Engines name their shell tools differently: bash, Bash, shell, PowerShell, exec_command, run_command... */
export function isShellTool(name: string): boolean {
  return /bash|shell|pwsh|^(sh|zsh|cmd|exec|terminal)$|exec_command|run_command|execute_command|run_terminal/i.test(name);
}

const COMMAND_KEYS = ["command", "cmd", "script"];
const INLINE_MAX = 80;

export function toolArgsView(name: string, args: string): ToolArgsView {
  let o: unknown;
  try {
    o = JSON.parse(args);
  } catch {
    return { kind: "raw", text: args };
  }
  if (o && typeof o === "object" && !Array.isArray(o)) {
    const rec = o as Record<string, unknown>;
    const key = isShellTool(name) ? COMMAND_KEYS.find((k) => commandText(rec[k]) != null) : undefined;
    if (key) {
      const rest = Object.entries(rec)
        .filter(([k, v]) => k !== key && v != null && v !== "")
        .map(([k, v]): [string, string] => [k, typeof v === "string" ? v : JSON.stringify(v)]);
      return { kind: "command", command: commandText(rec[key])!, rest };
    }
  }
  return { kind: "json", text: prettyArgs(o) };
}

/** A command string, or an argv like ["bash", "-lc", "script"] (the script) / ["git", "status"] (joined). */
function commandText(v: unknown): string | null {
  if (typeof v === "string") return v.trim() ? v : null;
  if (Array.isArray(v) && v.length > 0 && v.every((s) => typeof s === "string")) {
    const a = v as string[];
    if (a.length === 3 && /^-(l?c|Command)$/i.test(a[1])) return a[2];
    return a.map((s) => (/[\s"']/.test(s) ? JSON.stringify(s) : s)).join(" ");
  }
  return null;
}

/**
 * Indented JSON. A value whose one-line JSON is short and has no line breaks stays on one line;
 * a string with line breaks becomes a `|` block, its lines indented under the key.
 */
export function prettyArgs(v: unknown, indent = ""): string {
  const flat = JSON.stringify(v) ?? "null";
  if (!hasMultiline(v) && indent.length + flat.length <= INLINE_MAX) return flat;
  const inner = indent + "  ";
  if (typeof v === "string") {
    return "|\n" + v.replace(/\n$/, "").split("\n").map((l) => inner + l).join("\n");
  }
  if (Array.isArray(v)) {
    return "[\n" + v.map((x) => inner + prettyArgs(x, inner)).join(",\n") + "\n" + indent + "]";
  }
  if (v && typeof v === "object") {
    const entries = Object.entries(v as Record<string, unknown>);
    return "{\n" + entries.map(([k, x]) => `${inner}${JSON.stringify(k)}: ${prettyArgs(x, inner)}`).join(",\n") + "\n" + indent + "}";
  }
  return flat;
}

function hasMultiline(v: unknown): boolean {
  if (typeof v === "string") return v.includes("\n");
  if (Array.isArray(v)) return v.some(hasMultiline);
  if (v && typeof v === "object") return Object.values(v).some(hasMultiline);
  return false;
}
