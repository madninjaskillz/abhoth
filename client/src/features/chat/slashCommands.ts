// The chat's slash commands (ChatPanel.tsx Composer): `/` at the start of the prompt box opens a
// menu of them. /clear and /compact run on the server (hub `RunCommand`), /model and /help here;
// none is sent to the model. A line that starts with `/` but names no command goes to the model
// as typed, and `//` sends a literal `/` (`//etc/hosts is odd` sends `/etc/hosts is odd`).
// No imports, so node --test can load it.

export interface SlashCommand {
  name: string;
  /** Other names it answers to (as the CLI's: /c, /m). */
  aliases: string[];
  /** What may follow the name, shown in the menu ("[instructions]"). */
  args?: string;
  description: string;
}

export const SLASH_COMMANDS: SlashCommand[] = [
  { name: "clear", aliases: ["c"], description: "Start a new conversation in this tab. The current one stays saved." },
  { name: "compact", aliases: [], args: "[instructions]", description: "Summarise the conversation now to free context (optionally: what to keep)." },
  { name: "model", aliases: ["m"], args: "[name]", description: "Open the model picker, or switch this conversation to a model by name." },
  { name: "help", aliases: ["?"], description: "List the chat commands." },
];

export type ParsedInput = { kind: "command"; command: SlashCommand; args: string } | { kind: "prompt"; text: string };

const byName = (name: string): SlashCommand | undefined => {
  const n = name.toLowerCase();
  return SLASH_COMMANDS.find((c) => c.name === n || c.aliases.includes(n));
};

/**
 * What sending `text` does: a known command (its arguments are the rest of the line), or a
 * prompt for the model (`//` at the start stands for one `/`; an unknown `/word` is sent as is).
 */
export function parseInput(text: string): ParsedInput {
  const t = text.trim();
  if (t.startsWith("//")) return { kind: "prompt", text: t.slice(1) };
  const m = /^\/(\S+)(?:\s+([\s\S]*))?$/.exec(t);
  const command = m ? byName(m[1]) : undefined;
  if (!m || !command) return { kind: "prompt", text: t };
  return { kind: "command", command, args: (m[2] ?? "").trim() };
}

/** The command name being typed (`/comp` -> "comp"), while the menu should offer completions; else null. */
export function menuQuery(text: string): string | null {
  const m = /^\/([^\s/]*)$/.exec(text);
  return m ? m[1] : null;
}

/** The commands that match `query`: names starting with it first, then aliases, then names containing it. */
export function matchCommands(query: string): SlashCommand[] {
  const q = query.toLowerCase();
  if (!q) return SLASH_COMMANDS.slice();
  const out: SlashCommand[] = [];
  const add = (c: SlashCommand) => !out.includes(c) && out.push(c);
  SLASH_COMMANDS.filter((c) => c.name.startsWith(q)).forEach(add);
  SLASH_COMMANDS.filter((c) => c.aliases.some((a) => a.startsWith(q))).forEach(add);
  SLASH_COMMANDS.filter((c) => c.name.includes(q)).forEach(add);
  return out;
}

/** `query` names `c` exactly (Enter on it runs it rather than completing it). */
export function isExact(c: SlashCommand, query: string): boolean {
  const q = query.toLowerCase();
  return c.name === q || c.aliases.includes(q);
}

/** The prompt box after picking `c` from the menu: its name and, when it takes arguments, a space. */
export function completion(c: SlashCommand): string {
  return `/${c.name}${c.args ? " " : ""}`;
}

/** The /help notice. */
export function helpText(): string {
  const rows = SLASH_COMMANDS.map((c) => {
    const alias = c.aliases.length ? ` (${c.aliases.map((a) => "/" + a).join(", ")})` : "";
    return `/${c.name}${c.args ? " " + c.args : ""}${alias}: ${c.description}`;
  });
  return [
    "Chat commands (they run here and are not sent to the model):",
    ...rows,
    "Start a message with // to send a literal / (anything else starting with / that isn't a command goes to the model as typed).",
  ].join("\n");
}

/** `/model <name>`: the model to ask for, or null for "default" (back to the session's default). */
export function modelArg(args: string): string | null {
  const a = args.trim();
  return a.toLowerCase() === "default" ? null : a;
}
