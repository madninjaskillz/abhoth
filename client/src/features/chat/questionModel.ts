import type { LiveQuestion } from "@/store/session";

/** One option of an ask_user question as the picker shows it. */
export interface QuestionChoice {
  /** The label without a trailing "(Recommended)". */
  label: string;
  /** What picking it means ("" when none). */
  description: string;
  /** Its label ended in "(Recommended)": shown as a badge instead. */
  recommended: boolean;
  /** What is sent back when it is picked. */
  value: string;
}

const RECOMMENDED = /\s*[([]\s*recommended\s*[)\]]\s*$/i;

/** Splits a trailing "(Recommended)" off a label. */
export function recommendedLabel(label: string): { label: string; recommended: boolean } {
  const trimmed = label.trim();
  const bare = trimmed.replace(RECOMMENDED, "");
  return bare !== trimmed && bare ? { label: bare, recommended: true } : { label: trimmed, recommended: false };
}

/**
 * A question's options. A newer server sends `choices` (label and description apart), and the
 * label is the answer; an older one only `options` lines ("label — description"), which are
 * split for showing and sent back whole (that server turns the line back into its label).
 */
export function questionChoices(q: Pick<LiveQuestion, "options" | "choices">): QuestionChoice[] {
  if (q.choices && q.choices.length > 0) {
    return q.choices.map((c) => ({
      ...recommendedLabel(c.label),
      description: (c.description ?? "").trim(),
      value: c.label,
    }));
  }
  return (q.options ?? []).map((line) => {
    const at = line.indexOf(" — ");
    const label = at > 0 ? line.slice(0, at) : line;
    const description = at > 0 ? line.slice(at + 3).trim() : "";
    return { ...recommendedLabel(label), description, value: line };
  });
}

/** The answer to a multi-select question: the picked options (in their order) and any typed text, joined with ", ". */
export function multiAnswer(choices: QuestionChoice[], picked: ReadonlySet<number>, own = ""): string {
  const parts = choices.filter((_, i) => picked.has(i)).map((c) => c.value);
  if (own.trim()) parts.push(own.trim());
  return parts.join(", ");
}

/** The option a number key (1-9) stands for, or null. */
export function choiceForKey(key: string, count: number): number | null {
  if (!/^[1-9]$/.test(key)) return null;
  const i = Number(key) - 1;
  return i < count ? i : null;
}
