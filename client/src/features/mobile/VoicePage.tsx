import { useEffect, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { Headphones, Loader2, Mic, Square, Volume2, VolumeX } from "lucide-react";
import { chat, chatModels, routerModels, speak, transcribe, type ChatMessage } from "@/lib/app";
import { listen, micAvailable, micError, play, type Recording } from "./recorder";
import { cn } from "@/lib/utils";

type Phase = "idle" | "listening" | "transcribing" | "thinking" | "speaking";

const SYSTEM: ChatMessage = {
  role: "system",
  content: "You are Abhoth, a voice assistant. Answer briefly and conversationally, in plain sentences without markdown, lists or code, as your answer is read aloud.",
};

const LABEL: Record<Phase, string> = {
  idle: "Hold to talk",
  listening: "Listening…",
  transcribing: "Hearing you…",
  thinking: "Thinking…",
  speaking: "Speaking…",
};

function stored(key: string, fallback: string): string {
  try {
    return localStorage.getItem(key) ?? fallback;
  } catch {
    return fallback;
  }
}
function store(key: string, v: string) {
  try {
    localStorage.setItem(key, v);
  } catch {
    /* private */
  }
}

/**
 * Voice (D160): talk to a router model. Hold the button and speak (push to talk), or turn on
 * talk mode: it listens, answers aloud, and listens again, a pause ending each of your turns.
 * Speech to text and text to speech are the router's (whisper; Kokoro or Chatterbox); replies
 * play through the phone's media output, a Bluetooth headset included.
 */
export function VoicePage() {
  const models = useQuery({ queryKey: ["router-models"], queryFn: routerModels, staleTime: 60000, retry: 1 });
  const names = chatModels(models.data ?? []);
  const [picked, setModel] = useState(() => stored("abhoth.voice.model", ""));
  // The router has no "auto" for chat: the remembered model while it is listed, else the first.
  const model = names.includes(picked) ? picked : (names[0] ?? picked);
  const [aloud, setAloud] = useState(() => stored("abhoth.voice.aloud", "1") === "1");
  const [talk, setTalk] = useState(false);
  const [phase, setPhase] = useState<Phase>("idle");
  const [turns, setTurns] = useState<ChatMessage[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [level, setLevel] = useState(0);
  const rec = useRef<Recording | null>(null);
  const abort = useRef<AbortController | null>(null);
  const talkRef = useRef(talk);
  talkRef.current = talk;
  const turnsRef = useRef(turns);
  turnsRef.current = turns;
  const end = useRef<HTMLDivElement>(null);
  /** Push to talk let go before the microphone had started. */
  const letGo = useRef(false);

  useEffect(() => {
    // Not returned: scrollIntoView gives a Promise in newer webviews.
    end.current?.scrollIntoView({ block: "end" });
  }, [turns, phase]);
  useEffect(() => {
    if (phase !== "listening") return;
    const t = setInterval(() => setLevel(rec.current?.level() ?? 0), 80);
    return () => clearInterval(t);
  }, [phase]);
  useEffect(
    () => () => {
      rec.current?.cancel();
      abort.current?.abort();
    },
    [],
  );

  const stopAll = () => {
    rec.current?.cancel();
    rec.current = null;
    abort.current?.abort();
    setPhase("idle");
  };

  /** One turn: what was said, the model's answer, spoken. Then, in talk mode, the next. */
  const turn = async (wav: Blob | null) => {
    if (!wav) {
      if (talkRef.current) void startListening(true);
      else setPhase("idle");
      return;
    }
    const ac = new AbortController();
    abort.current = ac;
    try {
      setPhase("transcribing");
      const said = await transcribe(wav, ac.signal);
      if (!said) {
        if (talkRef.current) void startListening(true);
        else setPhase("idle");
        return;
      }
      const history: ChatMessage[] = [...turnsRef.current, { role: "user", content: said }];
      setTurns(history);
      setPhase("thinking");
      if (!model) throw new Error("The router lists no chat model.");
      const a = await chat(model, [SYSTEM, ...history.slice(-12)], ac.signal);
      setTurns([...history, { role: "assistant", content: a.text || "(no answer)" }]);
      if (aloud && a.text) {
        setPhase("speaking");
        const audio = await speak(a.text.slice(0, 2000), ac.signal);
        await play(audio, ac.signal);
      }
      if (ac.signal.aborted) return;
      if (talkRef.current) void startListening(true);
      else setPhase("idle");
    } catch (e) {
      if ((e as Error)?.name !== "AbortError") setError(String((e as Error)?.message ?? e));
      setTalk(false);
      setPhase("idle");
    }
  };

  const startListening = async (vad: boolean) => {
    setError(null);
    try {
      const r = await listen({ vad, silenceMs: 1100, maxMs: 45000 });
      rec.current = r;
      setPhase("listening");
      if (!vad && letGo.current) {
        rec.current = null;
        void turn(await r.stop());
        return;
      }
      if (vad) void r.done.then((wav) => rec.current === r && ((rec.current = null), void turn(wav)));
    } catch (e) {
      setError(micError(e));
      setTalk(false);
      setPhase("idle");
    }
  };

  const release = async () => {
    const r = rec.current;
    letGo.current = true;
    if (!r || talkRef.current) return;
    rec.current = null;
    void turn(await r.stop());
  };

  const toggleTalk = () => {
    if (talk) {
      setTalk(false);
      stopAll();
    } else {
      setTalk(true);
      talkRef.current = true;
      stopAll();
      void startListening(true);
    }
  };

  if (!micAvailable()) {
    return <div className="p-6 text-sm text-muted-foreground">This webview has no microphone access.</div>;
  }

  const busy = phase !== "idle" && phase !== "listening";
  return (
    <div className="flex h-full min-h-0 flex-col" data-testid="voice-page">
      <div className="flex shrink-0 flex-wrap items-center gap-2 border-b px-3 py-2 text-sm">
        <select
          className="min-h-10 min-w-0 flex-1 rounded-md border bg-background px-2"
          value={model}
          onChange={(e) => {
            setModel(e.target.value);
            store("abhoth.voice.model", e.target.value);
          }}
          aria-label="Model"
          data-testid="voice-model"
        >
          {!names.length && <option value={model}>{models.isLoading ? "Loading models…" : model || "No chat models"}</option>}
          {names.map((n) => (
            <option key={n} value={n}>{n}</option>
          ))}
        </select>
        <button
          className={cn("inline-flex min-h-10 items-center gap-1.5 rounded-md border px-3", aloud ? "text-foreground" : "text-muted-foreground")}
          onClick={() => {
            setAloud(!aloud);
            store("abhoth.voice.aloud", aloud ? "0" : "1");
          }}
          aria-pressed={aloud}
        >
          {aloud ? <Volume2 className="size-4" /> : <VolumeX className="size-4" />} {aloud ? "Aloud" : "Muted"}
        </button>
      </div>
      <div className="min-h-0 flex-1 space-y-3 overflow-y-auto p-3" data-testid="voice-turns">
        {turns.length === 0 && (
          <div className="mx-auto max-w-xs py-8 text-center text-sm text-muted-foreground">
            <Headphones className="mx-auto mb-3 size-10 opacity-60" />
            Hold the button and speak, or turn on talk mode for a hands-free conversation. Replies play on your headset when one is connected.
          </div>
        )}
        {turns.map((t, i) => (
          <div key={i} className={cn("max-w-[85%] rounded-2xl px-3.5 py-2 text-[15px] leading-snug", t.role === "user" ? "ml-auto bg-primary text-primary-foreground" : "bg-muted")}>
            {t.content}
          </div>
        ))}
        <div ref={end} />
      </div>
      {error && <div className="mx-3 mb-2 rounded-md bg-destructive/15 px-3 py-2 text-sm text-destructive" data-testid="voice-error">{error}</div>}
      <div className="flex shrink-0 flex-col items-center gap-3 border-t px-3 pb-4 pt-3">
        <div className="text-sm text-muted-foreground" data-testid="voice-phase">{talk && phase === "listening" ? "Listening (pause to finish)…" : LABEL[phase]}</div>
        <div className="flex items-center gap-6">
          <button
            className={cn(
              "inline-flex min-h-11 items-center rounded-full border px-4 text-sm",
              talk ? "border-primary bg-primary/15 text-foreground" : "text-muted-foreground",
            )}
            onClick={toggleTalk}
            aria-pressed={talk}
            data-testid="talk-mode"
          >
            Talk mode {talk ? "on" : "off"}
          </button>
          <button
            className={cn(
              "inline-flex size-20 touch-none select-none items-center justify-center rounded-full text-white shadow-lg transition-transform",
              phase === "listening" ? "scale-110 bg-destructive" : "bg-primary text-primary-foreground",
            )}
            style={phase === "listening" ? { boxShadow: `0 0 0 ${6 + level * 18}px hsl(var(--destructive) / 0.25)` } : undefined}
            aria-label={talk || busy ? "Stop" : "Hold to talk"}
            data-testid="ptt"
            onContextMenu={(e) => e.preventDefault()}
            onPointerDown={(e) => {
              e.preventDefault();
              if (talk || busy) {
                setTalk(false);
                stopAll();
                return;
              }
              letGo.current = false;
              if (phase === "idle") void startListening(false);
            }}
            onPointerUp={() => void release()}
            onPointerCancel={() => void release()}
          >
            {busy ? <Loader2 className="size-8 animate-spin" /> : talk || phase === "listening" ? <Square className="size-7" /> : <Mic className="size-9" />}
          </button>
          <button
            className="inline-flex min-h-11 items-center rounded-full border px-4 text-sm text-muted-foreground disabled:opacity-40"
            onClick={() => {
              stopAll();
              setTurns([]);
            }}
            disabled={!turns.length}
          >
            New chat
          </button>
        </div>
      </div>
    </div>
  );
}
