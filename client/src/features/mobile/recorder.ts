// Speech in (D160): the microphone as 16 kHz mono 16-bit WAV, what the router's speech to text
// takes (whisper over Wyoming). In the Android app the first use asks for the microphone
// (RECORD_AUDIO, through the webview's permission request).
//
// `listen({ vad: true })` stops by itself after a pause in speech (talk mode); without it the
// caller stops it (push to talk).

export const RATE = 16000;

export interface Recording {
  /** Stops and gives the WAV (null: nothing was said, or it was cancelled). */
  stop(): Promise<Blob | null>;
  cancel(): void;
  /** Resolves when it stopped (by itself in talk mode, or by stop/cancel). */
  done: Promise<Blob | null>;
  /** 0..1, for a level meter. */
  level(): number;
}

export interface ListenOptions {
  vad?: boolean;
  /** Silence after speech that ends a turn (talk mode). */
  silenceMs?: number;
  maxMs?: number;
}

export function micAvailable(): boolean {
  return !!navigator.mediaDevices?.getUserMedia && typeof AudioContext !== "undefined";
}

/** Why the microphone could not start, in words for the user. */
export function micError(e: unknown): string {
  const name = (e as { name?: string })?.name;
  if (name === "NotAllowedError" || name === "SecurityError") return "Abhoth may not use the microphone. Allow it in Android's settings (Apps > Abhoth > Permissions).";
  if (name === "NotFoundError") return "No microphone found.";
  return `The microphone did not start: ${String((e as Error)?.message ?? e)}`;
}

export function encodeWav(samples: Float32Array, rate = RATE): Blob {
  const buf = new ArrayBuffer(44 + samples.length * 2);
  const v = new DataView(buf);
  const str = (o: number, s: string) => [...s].forEach((c, i) => v.setUint8(o + i, c.charCodeAt(0)));
  str(0, "RIFF");
  v.setUint32(4, 36 + samples.length * 2, true);
  str(8, "WAVE");
  str(12, "fmt ");
  v.setUint32(16, 16, true);
  v.setUint16(20, 1, true);
  v.setUint16(22, 1, true);
  v.setUint32(24, rate, true);
  v.setUint32(28, rate * 2, true);
  v.setUint16(32, 2, true);
  v.setUint16(34, 16, true);
  str(36, "data");
  v.setUint32(40, samples.length * 2, true);
  for (let i = 0; i < samples.length; i++) {
    const s = Math.max(-1, Math.min(1, samples[i]));
    v.setInt16(44 + i * 2, s < 0 ? s * 0x8000 : s * 0x7fff, true);
  }
  return new Blob([buf], { type: "audio/wav" });
}

/** Linear resampling to 16 kHz (when the device would not open the context at 16 kHz). */
export function resample(input: Float32Array, from: number, to = RATE): Float32Array {
  if (from === to) return input;
  const n = Math.floor((input.length * to) / from);
  const out = new Float32Array(n);
  const step = from / to;
  for (let i = 0; i < n; i++) {
    const x = i * step;
    const a = Math.floor(x);
    const b = Math.min(a + 1, input.length - 1);
    out[i] = input[a] + (input[b] - input[a]) * (x - a);
  }
  return out;
}

const SPEECH_RMS = 0.02;

export async function listen(opts: ListenOptions = {}): Promise<Recording> {
  const stream = await navigator.mediaDevices.getUserMedia({
    audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true },
  });
  let ctx: AudioContext;
  try {
    ctx = new AudioContext({ sampleRate: RATE });
  } catch {
    ctx = new AudioContext();
  }
  const src = ctx.createMediaStreamSource(stream);
  const proc = ctx.createScriptProcessor(4096, 1, 1);
  const chunks: Float32Array[] = [];
  let rms = 0;
  let heard = false;
  let quietSince = 0;
  const started = performance.now();
  let finish: (b: Blob | null) => void = () => {};
  const done = new Promise<Blob | null>((r) => (finish = r));
  let over = false;

  const end = async (keepIt: boolean) => {
    if (over) return done;
    over = true;
    proc.disconnect();
    src.disconnect();
    stream.getTracks().forEach((t) => t.stop());
    const rate = ctx.sampleRate;
    void ctx.close();
    if (!keepIt || !heard) {
      finish(null);
      return done;
    }
    const total = chunks.reduce((n, c) => n + c.length, 0);
    const all = new Float32Array(total);
    let o = 0;
    for (const c of chunks) {
      all.set(c, o);
      o += c.length;
    }
    finish(encodeWav(resample(all, rate)));
    return done;
  };

  proc.onaudioprocess = (e) => {
    if (over) return;
    const d = e.inputBuffer.getChannelData(0);
    chunks.push(new Float32Array(d));
    let s = 0;
    for (let i = 0; i < d.length; i++) s += d[i] * d[i];
    rms = Math.sqrt(s / d.length);
    const now = performance.now();
    if (rms > SPEECH_RMS) {
      heard = true;
      quietSince = 0;
    } else if (heard && !quietSince) {
      quietSince = now;
    }
    // Push to talk: anything long enough counts as speech (the engine decides what was said).
    if (!opts.vad && now - started > 400) heard = true;
    if (opts.vad && heard && quietSince && now - quietSince > (opts.silenceMs ?? 1100)) void end(true);
    if (now - started > (opts.maxMs ?? 60000)) void end(true);
  };
  src.connect(proc);
  proc.connect(ctx.destination);
  return {
    stop: () => end(true),
    cancel: () => void end(false),
    done,
    level: () => Math.min(1, rms * 8),
  };
}

/**
 * Plays speech. An <audio> element plays through Android's media output, so a Bluetooth
 * headset or wired headphones get it like any other media.
 */
export function play(blob: Blob, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    const url = URL.createObjectURL(blob);
    const a = new Audio(url);
    const end = () => {
      URL.revokeObjectURL(url);
      resolve();
    };
    a.onended = end;
    a.onerror = end;
    signal?.addEventListener("abort", () => {
      a.pause();
      end();
    });
    a.play().catch(end);
  });
}
