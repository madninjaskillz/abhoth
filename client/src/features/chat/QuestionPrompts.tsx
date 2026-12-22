import { useMemo, useState, type KeyboardEvent } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { Check, ChevronRight, MessageCircleQuestion, SendHorizontal } from "lucide-react";
import { Button } from "@/components/ui/button";
import { answerQuestion } from "@/lib/hub";
import { cn } from "@/lib/utils";
import { useProject, useSession, type LiveQuestion } from "@/store/session";
import { choiceForKey, multiAnswer, questionChoices, type QuestionChoice } from "./questionModel";

/**
 * The agent's ask_user questions (native turns, and Claude Code / Codex turns through the
 * bridge): pick an option (one per row; number keys too), tick several and submit, or type an
 * answer of your own.
 */
export function QuestionPrompts() {
  const questions = useSession((s) => s.questions);
  const { readOnly } = useProject();
  if (questions.length === 0) return null;
  return (
    <div className="max-h-[60vh] space-y-3 overflow-y-auto border-t bg-primary/5 px-3 py-3 sm:px-6" data-testid="questions">
      {questions.map((q, i) => (
        <Question key={q.id} q={q} readOnly={!!readOnly} index={i} count={questions.length} />
      ))}
    </div>
  );
}

function Question({ q, readOnly, index, count }: { q: LiveQuestion; readOnly: boolean; index: number; count: number }) {
  const { id: pid } = useProject();
  const choices = useMemo(() => questionChoices(q), [q]);
  const multi = !!q.multiSelect;
  const [own, setOwn] = useState("");
  const [picked, setPicked] = useState<ReadonlySet<number>>(new Set());
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const send = async (answer: string) => {
    if (!answer.trim() || sending) return;
    setSending(true);
    setError(null);
    try {
      if (!(await answerQuestion(pid, q.id, answer))) setError("That question is no longer waiting.");
    } catch (e) {
      setError(String(e));
    } finally {
      setSending(false);
    }
  };
  const toggle = (i: number) =>
    setPicked((p) => {
      const next = new Set(p);
      if (next.has(i)) next.delete(i);
      else next.add(i);
      return next;
    });
  const choose = (i: number) => (multi ? toggle(i) : void send(choices[i].value));
  const multiText = multi ? multiAnswer(choices, picked, own) : "";
  // 1-9 pick (or tick) an option while focus is on the question but not in the text box.
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (readOnly || sending || e.altKey || e.ctrlKey || e.metaKey) return;
    if (e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement) return;
    const i = choiceForKey(e.key, choices.length);
    if (i === null) return;
    e.preventDefault();
    choose(i);
  };
  const header = q.header?.trim();
  return (
    <section
      className="rounded-lg border bg-background p-3 text-sm shadow-sm sm:p-4"
      data-testid="question"
      aria-label={header || q.question}
      onKeyDown={onKeyDown}
    >
      <div className="flex items-start gap-2.5">
        <MessageCircleQuestion className="mt-0.5 size-4 shrink-0 text-primary" />
        <div className="min-w-0 flex-1 space-y-1">
          {(header || count > 1) && (
            <div className="flex flex-wrap items-center gap-2">
              {header && (
                <span className="rounded-full bg-primary/15 px-2 py-0.5 text-[11px] font-semibold uppercase tracking-wide text-primary" data-testid="question-header">
                  {header}
                </span>
              )}
              {count > 1 && (
                <span className="text-[11px] text-muted-foreground">
                  Question {index + 1} of {count}
                </span>
              )}
            </div>
          )}
          <div className="md font-medium" data-testid="question-text">
            <ReactMarkdown remarkPlugins={[remarkGfm]}>{q.question}</ReactMarkdown>
          </div>
          {multi && !readOnly && <p className="text-xs text-muted-foreground">Choose any that apply, then submit.</p>}
        </div>
      </div>
      {readOnly ? (
        <>
          <ChoiceList choices={choices} multi={multi} picked={picked} disabled onChoose={() => {}} />
          <p className="mt-2 text-xs text-muted-foreground">Waiting for an answer (this tab is read-only).</p>
        </>
      ) : (
        <>
          <ChoiceList choices={choices} multi={multi} picked={picked} disabled={sending} onChoose={choose} />
          <form
            className="mt-3 flex items-center gap-2"
            onSubmit={(e) => {
              e.preventDefault();
              void send(multi ? multiText : own);
            }}
          >
            <input
              value={own}
              onChange={(e) => setOwn(e.target.value)}
              placeholder={multi ? "Add your own answer (optional)…" : "Or type your own answer…"}
              aria-label="Your own answer"
              className="h-8 min-w-0 flex-1 rounded-md border bg-background px-2 text-sm outline-none focus:ring-1 focus:ring-ring"
              data-testid="question-own"
            />
            {multi ? (
              <Button size="sm" type="submit" disabled={!multiText || sending} data-testid="question-submit">
                Submit{picked.size > 0 && ` (${picked.size})`}
              </Button>
            ) : (
              <Button size="sm" type="submit" disabled={!own.trim() || sending} title="Send this answer" aria-label="Send this answer">
                <SendHorizontal />
              </Button>
            )}
          </form>
          {error && <p className="mt-2 text-xs text-destructive">{error}</p>}
        </>
      )}
    </section>
  );
}

/** The options, each a full-width row: number or tick box, the label, a Recommended badge, the description beneath. */
function ChoiceList({
  choices,
  multi,
  picked,
  disabled,
  onChoose,
}: {
  choices: QuestionChoice[];
  multi: boolean;
  picked: ReadonlySet<number>;
  disabled: boolean;
  onChoose: (i: number) => void;
}) {
  return (
    <div className="mt-3 flex flex-col gap-1.5" role="group">
      {choices.map((c, i) => {
        const on = picked.has(i);
        return (
          <button
            key={i}
            type="button"
            disabled={disabled}
            onClick={() => onChoose(i)}
            {...(multi ? { role: "checkbox", "aria-checked": on } : {})}
            aria-keyshortcuts={i < 9 ? String(i + 1) : undefined}
            className={cn(
              "group flex w-full items-start gap-3 rounded-md border bg-card px-3 py-2 text-left transition-colors",
              "hover:border-primary/50 hover:bg-primary/5 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
              "disabled:cursor-default disabled:opacity-60 disabled:hover:border-border disabled:hover:bg-card",
              on && "border-primary/60 bg-primary/10",
            )}
            data-testid="question-option"
          >
            {multi ? (
              <span
                className={cn(
                  "mt-0.5 flex size-4 shrink-0 items-center justify-center rounded border",
                  on ? "border-primary bg-primary text-primary-foreground" : "border-muted-foreground/50",
                )}
                aria-hidden
              >
                {on && <Check className="size-3" strokeWidth={3} />}
              </span>
            ) : (
              <span
                className="mt-px flex size-5 shrink-0 items-center justify-center rounded border text-[11px] font-medium tabular-nums text-muted-foreground group-hover:border-primary/50 group-hover:text-primary"
                aria-hidden
              >
                {i + 1}
              </span>
            )}
            <span className="min-w-0 flex-1">
              <span className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
                <span className="break-words font-medium leading-snug">{c.label}</span>
                {c.recommended && (
                  <span className="rounded-full border border-primary/30 bg-primary/10 px-1.5 py-px text-[10px] font-medium text-primary" data-testid="question-recommended">
                    Recommended
                  </span>
                )}
              </span>
              {c.description && <span className="mt-0.5 block break-words text-xs leading-snug text-muted-foreground">{c.description}</span>}
            </span>
            {!multi && !disabled && (
              <ChevronRight className="mt-0.5 size-4 shrink-0 text-muted-foreground opacity-0 transition-opacity group-hover:opacity-100 group-focus-visible:opacity-100" aria-hidden />
            )}
          </button>
        );
      })}
    </div>
  );
}
