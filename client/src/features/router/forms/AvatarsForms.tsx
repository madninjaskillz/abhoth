// The Avatars tab (docs/design/AVATARS.md): Nyarlathotep's avatars, one per room. Create and
// edit them with pickers for the room (an HA area), engines, camera, tool set and reply
// target; a live test box ("say something to this avatar") shows the transcript, tool calls,
// spoken sentences, audio and timings; the audit is below.
import { useEffect, useMemo, useRef, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Bot, Copy, KeyRound, Loader2, Play, Plus, Save, Send, Settings2, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ConfirmDialog } from "@/components/ui/dialog";
import { Badge } from "@/components/ui/misc";
import { cn } from "@/lib/utils";
import { routerCall, routerTransport } from "../routerApi";
import { Check2, Field, Grid, Select, Text, area, errText, input } from "./formKit";
import { auditLine, dirty as isDirty, mergeSettings, same, savedEdit, streamSecretLine, syncEdit, type Edit } from "./avatarsModel";

export interface Avatar {
  id: string; name: string; enabled: boolean; area: string; aliases: string[];
  audio: { kind: string; satellite: string; leadInMs?: number };
  stt: { model: string; language: string };
  answer: { wakeWord: boolean; trigger: boolean };
  brain: { model: string; bigModel: string; toolSet: string; filler: string; instructions: string; fastPath: boolean };
  camera: { kind: string; entity: string; url: string };
  tts: { model: string; voice: string };
  reply: { kind: string; entity: string };
  media: { speaker: string; tv: string; ignore: string[] };
  listening: { followUpSeconds: number; always: boolean };
  keyHint?: string; created?: string; updated?: string;
  urls?: Record<string, string>;
}
interface Settings {
  haUrl: string; haTokenFile: string; haEnvFile: string; frigateUrl: string; sothothUrl: string;
  sothothKeyFile: string; publicUrl: string; visionModel: string; logTranscripts: boolean; transcriptKeep?: string;
  appConfigFile?: string; keepWarmMinutes?: number;
  presence?: { area: string; sensors: string[]; speaker: string }[]; presenceMultiple?: string;
  proactive?: Record<string, unknown>[]; briefing?: Record<string, unknown>; timeZone?: string;
  toolSets: Record<string, { modes: Record<string, string>; unlisted?: string }>;
}
interface Summary {
  avatars: Avatar[]; settings: Settings;
  sets: { name: string; builtIn: boolean; set: { modes: Record<string, string>; unlisted?: string } }[];
  tools: { name: string; description: string }[];
  ha: { connected: boolean; error?: string | null; areas: number; entities: number; events: number };
}
interface Pick { id: string; name: string; area?: string | null; state: string; deviceClass?: string | null; model?: string; playMedia?: boolean }
interface Pickers {
  connected: boolean; error?: string | null; areas: { id: string; name: string }[];
  mediaPlayers: Pick[]; cameras: Pick[]; satellites: Pick[];
  detected: { area: string; music?: { id: string; why: string } | null; video?: { id: string; why: string } | null }[];
}
interface Engines { llm: string[]; stt: string[]; tts: string[]; vision: string[] }

const api = {
  summary: () => routerCall<Summary>("GET", "/avatars"),
  pickers: () => routerCall<Pickers>("GET", "/avatars/ha"),
  engines: () => routerCall<Engines>("GET", "/avatars/engines"),
  one: (id: string) => routerCall<{ avatar: Avatar; timers: { id: number; label: string; ends: string }[]; recent: Timings[] }>("GET", `/avatars/${encodeURIComponent(id)}`),
  create: (a: Avatar) => routerCall<{ avatar: Avatar; key: string }>("POST", "/avatars", a),
  update: (a: Avatar) => routerCall<{ avatar: Avatar }>("PUT", `/avatars/${encodeURIComponent(a.id)}`, a),
  remove: (id: string) => routerCall<{ ok: boolean }>("DELETE", `/avatars/${encodeURIComponent(id)}`),
  rotate: (id: string) => routerCall<{ key: string }>("POST", `/avatars/${encodeURIComponent(id)}/key`),
  audit: (id: string) => routerCall<{ rows: AuditRow[] }>("GET", `/avatars/${encodeURIComponent(id)}/audit?limit=100`),
  saveSettings: (s: Settings) => routerCall<Settings>("PUT", "/avatars/settings", s),
  presence: () => routerCall<{ rooms: PresenceRoom[]; speakNow: string[]; multiple: string }>("GET", "/avatars/presence"),
};

interface PresenceRoom { area: string; name: string; sensors: string[]; on: string[]; since: string; speaker: string; source: string }

interface AuditRow { at: string; who: string; avatar: string; action: string; detail: unknown }
interface Timings {
  at?: string; source?: string; path?: string; models?: string[]; tools?: string[];
  sttMs?: number | null; firstTextMs?: number | null; firstSentenceMs?: number | null; firstAudioMs?: number | null; totalMs?: number;
  who?: string; heard?: string; said?: string; error?: string; textExpired?: boolean;
}

export function blankAvatar(): Avatar {
  return {
    id: "", name: "", enabled: true, area: "", aliases: [],
    audio: { kind: "ha_assist", satellite: "" }, stt: { model: "auto", language: "en" },
    answer: { wakeWord: true, trigger: true },
    brain: { model: "auto", bigModel: "", toolSet: "Avatar", filler: "One moment.", instructions: "", fastPath: true },
    camera: { kind: "none", entity: "", url: "" }, tts: { model: "auto", voice: "" },
    reply: { kind: "source", entity: "" }, media: { speaker: "", tv: "", ignore: [] },
    listening: { followUpSeconds: 10, always: false },
  };
}

function slug(s: string) {
  return s.trim().toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 40);
}

export function AvatarsForms() {
  const qc = useQueryClient();
  const sum = useQuery({ queryKey: ["avatars"], queryFn: api.summary, refetchInterval: 10000 });
  const pickers = useQuery({ queryKey: ["avatars-ha"], queryFn: api.pickers, refetchInterval: 30000 });
  const engines = useQuery({ queryKey: ["avatars-engines"], queryFn: api.engines, staleTime: 60000 });
  const [sel, setSel] = useState<string | null>(null);
  // The editor: the server copy it started from and the user's draft. Polls only replace a draft
  // with no unsaved change (avatarsModel.syncEdit), so an edit is never put back under the user.
  const [ed, setEd] = useState<Edit<Avatar>>({ sel: null, base: null, draft: null });
  const draft = ed.draft;
  const setDraft = (d: Avatar | null) => setEd((e) => ({ ...e, draft: d }));
  const dirty = isDirty(ed);
  const [savedAt, setSavedAt] = useState<number | null>(null);
  const [isNew, setIsNew] = useState(false);
  const [key, setKey] = useState<{ id: string; key: string } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [showSettings, setShowSettings] = useState(false);
  const [removing, setRemoving] = useState(false);
  const avatars = sum.data?.avatars ?? [];
  useEffect(() => {
    if (!sel && !isNew && avatars.length) setSel(avatars[0].id);
  }, [avatars, sel, isNew]);
  useEffect(() => {
    if (isNew) return;
    const a = avatars.find((x) => x.id === sel) ?? null;
    setEd((e) => syncEdit(e, sel, a));
  }, [sel, sum.data, isNew]); // eslint-disable-line react-hooks/exhaustive-deps
  // Leaving the page with unsaved changes asks first.
  useEffect(() => {
    if (!dirty) return;
    const warn = (e: BeforeUnloadEvent) => { e.preventDefault(); };
    window.addEventListener("beforeunload", warn);
    return () => window.removeEventListener("beforeunload", warn);
  }, [dirty]);
  const leaveOk = () => !dirty || window.confirm("Discard the unsaved changes to this avatar?");
  const refresh = () => void qc.invalidateQueries({ queryKey: ["avatars"] });
  const save = useMutation({
    mutationFn: async (a: Avatar): Promise<{ avatar: Avatar; key?: string }> => (isNew ? api.create(a) : api.update(a)),
    onSuccess: (r) => {
      setError(null);
      if (r.key) setKey({ id: r.avatar.id, key: r.key });
      setIsNew(false);
      setSel(r.avatar.id);
      setEd(savedEdit(r.avatar.id, r.avatar));
      setSavedAt(Date.now());
      refresh();
    },
    onError: (e) => setError(errText(e)),
  });
  const rotate = useMutation({ mutationFn: api.rotate, onSuccess: (r, id) => { setKey({ id, key: r.key }); refresh(); }, onError: (e) => setError(errText(e)) });
  const remove = useMutation({ mutationFn: api.remove, onSuccess: () => { setSel(null); setDraft(null); setRemoving(false); refresh(); }, onError: (e) => setError(errText(e)) });

  if (sum.isLoading) return <Loader2 className="m-4 size-4 animate-spin text-muted-foreground" />;
  if (sum.isError) return <div className="p-4 text-xs text-destructive">{errText(sum.error)}</div>;
  const s = sum.data!;
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto p-4 lg:flex-row lg:overflow-hidden" data-testid="avatars">
      <aside className="w-full shrink-0 space-y-3 lg:w-64 lg:overflow-y-auto">
        <div>
          <h3 className="flex items-center gap-1.5 text-sm font-semibold"><Bot className="size-4" /> Avatars</h3>
          <p className="text-xs text-muted-foreground">Nyarlathotep's forms: one smart assistant per room. Each acts in its own room, reads the rest, and makes every model call through Sothoth.</p>
        </div>
        <HaStatus s={s} />
        <div className="space-y-1">
          {avatars.map((a) => (
            <button
              key={a.id}
              onClick={() => { if (a.id === sel && !isNew) return; if (!leaveOk()) return; setIsNew(false); setSel(a.id); setKey(null); setSavedAt(null); }}
              className={cn("w-full rounded-md border px-3 py-2 text-left text-xs", sel === a.id && !isNew ? "border-primary bg-accent" : "hover:bg-accent/50")}
              data-testid={`avatar-${a.id}`}
            >
              <div className="flex items-center gap-2">
                <span className="font-medium">{a.name}</span>
                {!a.enabled && <Badge variant="outline">off</Badge>}
              </div>
              <div className="text-muted-foreground">{pickers.data?.areas.find((x) => x.id === a.area)?.name ?? a.area} · {a.brain.model}{a.brain.bigModel ? ` → ${a.brain.bigModel}` : ""}</div>
            </button>
          ))}
          {avatars.length === 0 && <div className="rounded-md border px-3 py-2 text-xs text-muted-foreground">No avatars yet.</div>}
        </div>
        <div className="flex gap-2">
          <Button size="sm" variant="outline" onClick={() => { if (!leaveOk()) return; const b = blankAvatar(); setIsNew(true); setSel(null); setEd({ sel: null, base: structuredClone(b), draft: b }); setKey(null); setSavedAt(null); }} data-testid="avatar-new"><Plus /> New avatar</Button>
          <Button size="sm" variant="ghost" onClick={() => setShowSettings((v) => !v)} data-testid="avatar-settings-toggle"><Settings2 /> Settings</Button>
        </div>
      </aside>
      <section className="min-w-0 flex-1 space-y-4 lg:overflow-y-auto lg:pr-1">
        {showSettings && <SettingsBox s={s.settings} engines={engines.data} onSaved={refresh} />}
        {showSettings && <ProactiveBox s={s.settings} onSaved={refresh} />}
        {key && (
          <div className="space-y-1 rounded-md border border-warning/50 p-2 text-xs" data-testid="avatar-key">
            <div className="font-medium">The key for avatar {key.id}: copy it now, it is not shown again. Home Assistant uses it in the conversation agent's URL and the trigger's Authorization header.</div>
            <div className="flex items-center gap-2">
              <code className="min-w-0 flex-1 break-all rounded bg-muted px-2 py-1">{key.key}</code>
              <Button size="sm" variant="ghost" onClick={() => void navigator.clipboard?.writeText(key.key)} aria-label="Copy"><Copy /></Button>
              {avatars.find((x) => x.id === key.id)?.urls?.stream && (
                <Button size="sm" variant="ghost" onClick={() => void navigator.clipboard?.writeText(streamSecretLine(avatars.find((x) => x.id === key.id)!.urls!.stream!, key.key))} data-testid="avatar-key-secret">Copy as ESPHome secret</Button>
              )}
              <Button size="sm" variant="ghost" onClick={() => setKey(null)}>Done</Button>
            </div>
          </div>
        )}
        {error && <div className="text-xs text-destructive" data-testid="avatar-error">{error}</div>}
        {draft ? (
          <>
            <Editor
              a={draft}
              isNew={isNew}
              onChange={setDraft}
              pickers={pickers.data}
              engines={engines.data}
              sets={s.sets.map((x) => x.name)}
            />
            <div className="flex flex-wrap gap-2">
              <Button size="sm" onClick={() => save.mutate(isNew && !draft.id ? { ...draft, id: slug(draft.name) } : draft)} disabled={save.isPending} data-testid="avatar-save">
                {save.isPending ? <Loader2 className="animate-spin" /> : <Save />} {isNew ? "Create avatar" : "Save"}
              </Button>
              {!isNew && dirty && (
                <Button size="sm" variant="ghost" onClick={() => setEd((e) => ({ ...e, draft: e.base ? structuredClone(e.base) : null }))} data-testid="avatar-revert">Undo changes</Button>
              )}
              <span className="self-center text-xs" data-testid="avatar-dirty">
                {dirty ? <Badge variant="warning">Unsaved changes</Badge> : savedAt ? <Badge variant="success">Saved</Badge> : <span className="text-muted-foreground">No changes</span>}
              </span>
              {!isNew && (
                <>
                  <Button size="sm" variant="outline" onClick={() => rotate.mutate(draft.id)} data-testid="avatar-rotate"><KeyRound /> New key</Button>
                  <Button size="sm" variant="ghost" onClick={() => setRemoving(true)} data-testid="avatar-remove"><Trash2 /> Delete</Button>
                </>
              )}
            </div>
            {!isNew && <Hookup a={draft} />}
            {!isNew && <TestBox id={draft.id} />}
            {!isNew && <Recent id={draft.id} keepText={keepLabel(s.settings)} />}
          </>
        ) : (
          <div className="text-xs text-muted-foreground">Choose an avatar, or make one.</div>
        )}
      </section>
      {removing && draft && (
        <ConfirmDialog
          open
          title={`Delete avatar ${draft.name}?`}
          body="Its key stops working and its timers are cancelled. Home Assistant's agent pointed at it stops answering."
          confirm="Delete"
          destructive
          onConfirm={() => remove.mutate(draft.id)}
          onCancel={() => setRemoving(false)}
        />
      )}
    </div>
  );
}

/** The transcript retention as the select shows it (avatarsModel's names). */
function keepValue(st: Settings): string {
  if (!st.logTranscripts) return "off";
  const k = (st.transcriptKeep ?? "").trim();
  return k === "1h" || k === "24h" ? k : k === "" || k === "always" ? "always" : "1h";
}

function keepLabel(st: Settings): string {
  const v = keepValue(st);
  return v === "1h" ? "1 hour" : v === "24h" ? "24 hours" : v;
}

function SaveState({ changed, saved, testid }: { changed: boolean; saved: boolean; testid: string }) {
  return (
    <span className="text-xs" data-testid={testid}>
      {changed ? <Badge variant="warning">Unsaved changes</Badge> : saved ? <Badge variant="success">Saved</Badge> : <span className="text-muted-foreground">No changes</span>}
    </span>
  );
}

function HaStatus({ s }: { s: Summary }) {
  return (
    <div className="rounded-md border px-3 py-2 text-xs" data-testid="avatar-ha-status">
      <div className="flex items-center gap-2">
        <span className="font-medium">Home Assistant</span>
        {s.ha.connected ? <Badge variant="success">live</Badge> : <Badge variant="warning">not connected</Badge>}
      </div>
      <div className="text-muted-foreground">
        {s.ha.connected ? `${s.ha.areas} rooms, ${s.ha.entities} entities cached; ${s.ha.events} updates since connecting` : s.ha.error}
      </div>
    </div>
  );
}

function Section({ title, blurb, children }: { title: string; blurb?: string; children: React.ReactNode }) {
  return (
    <div className="space-y-2 rounded-lg border p-3">
      <div>
        <h4 className="text-xs font-semibold">{title}</h4>
        {blurb && <p className="text-[11px] text-muted-foreground">{blurb}</p>}
      </div>
      {children}
    </div>
  );
}

function opts(list: string[] | undefined, current: string, extra: [string, string][] = []): [string, string][] {
  const out: [string, string][] = [...extra];
  for (const m of list ?? []) out.push([m, m]);
  if (current && !out.some(([v]) => v === current)) out.push([current, `${current} (not listed)`]);
  return out;
}

function Editor({ a, isNew, onChange, pickers, engines, sets }: {
  a: Avatar; isNew: boolean; onChange: (a: Avatar) => void; pickers?: Pickers; engines?: Engines; sets: string[];
}) {
  const set = <K extends keyof Avatar>(k: K, v: Avatar[K]) => onChange({ ...a, [k]: v });
  const inRoom = (list: Pick[] | undefined) => (list ?? []).filter((p) => p.area === a.area);
  const players = pickers?.mediaPlayers ?? [];
  const roomPlayers = inRoom(players).filter((p) => p.playMedia);
  const detected = pickers?.detected.find((d) => d.area === a.area);
  const name = (id?: string) => players.find((p) => p.id === id)?.name ?? id ?? "";
  const areaOpts: [string, string][] = [["", "Choose a room…"], ...(pickers?.areas ?? []).map((x) => [x.id, x.name] as [string, string])];
  if (a.area && !areaOpts.some(([v]) => v === a.area)) areaOpts.push([a.area, a.area]);
  const pickOpts = (list: Pick[], none: string): [string, string][] => [["", none], ...list.map((p) => [p.id, `${p.name} (${p.id})`] as [string, string])];
  return (
    <div className="space-y-3" data-testid="avatar-editor">
      <Section title="Room and source">
        <Grid>
          <Field label="Name" hint="What people call it; it answers to this name">
            <Text value={a.name} onChange={(v) => onChange({ ...a, name: v, id: isNew ? slug(v) : a.id })} testid="avatar-name" />
          </Field>
          <Field label="Id" hint={isNew ? "In its URLs: /avatars/<id>/…" : "Fixed once made"}>
            <Text value={a.id} onChange={(v) => set("id", slug(v))} disabled={!isNew} mono testid="avatar-id" />
          </Field>
          <Field label="Room" hint="The Home Assistant area: it acts here and only reads the other rooms">
            <Select value={a.area} onChange={(v) => set("area", v)} options={areaOpts} testid="avatar-area" />
          </Field>
          <Field label="Audio source" hint="A label: stock Voice PE firmware goes through HA Assist; the avatar firmware streams to Sothoth (that works whichever is picked)">
            <Select value={a.audio.kind} onChange={(v) => set("audio", { ...a.audio, kind: v })} options={[["ha_assist", "Home Assistant Assist"], ["stream", "Audio stream (avatar firmware)"]]} />
          </Field>
          <Field label="Voice satellite" hint="The room's Voice PE (assist_satellite): triggers and timers speak here">
            <Select value={a.audio.satellite} onChange={(v) => set("audio", { ...a.audio, satellite: v })} options={pickOpts(pickers?.satellites.filter((p) => !a.area || p.area === a.area) ?? [], "None")} testid="avatar-satellite" />
          </Field>
          <Field label="Answers">
            <div className="flex flex-wrap gap-3 pt-1">
              <Check2 checked={a.answer.wakeWord} onChange={(v) => set("answer", { ...a.answer, wakeWord: v })} label="Wake word on the device" />
              <Check2 checked={a.answer.trigger} onChange={(v) => set("answer", { ...a.answer, trigger: v })} label="On trigger (webhook)" />
              <Check2 checked={a.enabled} onChange={(v) => set("enabled", v)} label="Enabled" />
            </div>
          </Field>
        </Grid>
      </Section>
      <Section title="Brain" blurb="A fast Sothoth model answers first; it can hand a hard question to the bigger one after a short filler line. Simple commands (lights, volume, timers) skip the model.">
        <Grid>
          <Field label="Fast model">
            <Select value={a.brain.model} onChange={(v) => set("brain", { ...a.brain, model: v })} options={opts(engines?.llm, a.brain.model, [["auto", "auto (Sothoth chooses)"]])} testid="avatar-model" />
          </Field>
          <Field label="Bigger model" hint="Empty: no escalation">
            <Select value={a.brain.bigModel} onChange={(v) => set("brain", { ...a.brain, bigModel: v })} options={opts(engines?.llm, a.brain.bigModel, [["", "None"]])} testid="avatar-big-model" />
          </Field>
          <Field label="Tool set" hint="The Tools tab's sets first (a set called Avatar there replaces the built-in one), then the built-in ones; the room rules apply on top">
            <Select value={a.brain.toolSet} onChange={(v) => set("brain", { ...a.brain, toolSet: v })} options={opts(sets, a.brain.toolSet)} testid="avatar-toolset" />
          </Field>
          <Field label="Filler line" hint="Said while the bigger model starts">
            <Text value={a.brain.filler} onChange={(v) => set("brain", { ...a.brain, filler: v })} />
          </Field>
          <Field label="Instructions" hint="Persona and house rules, added to the prompt" wide>
            <textarea className={area} value={a.brain.instructions} onChange={(e) => set("brain", { ...a.brain, instructions: e.target.value })} />
          </Field>
          <Check2 checked={a.brain.fastPath} onChange={(v) => set("brain", { ...a.brain, fastPath: v })} label="Fast path for simple commands (no model)" />
        </Grid>
      </Section>
      <Section title="Speech" blurb="Through Sothoth's STT and TTS routes. With stock firmware HA's pipeline does the speech; these voice triggers, timers and the test box.">
        <Grid>
          <Field label="STT engine">
            <Select value={a.stt.model} onChange={(v) => set("stt", { ...a.stt, model: v })} options={opts(engines?.stt, a.stt.model, [["auto", "auto (Sothoth chooses)"]])} testid="avatar-stt" />
          </Field>
          <Field label="Language"><Text value={a.stt.language} onChange={(v) => set("stt", { ...a.stt, language: v })} /></Field>
          <Field label="TTS engine">
            <Select value={a.tts.model} onChange={(v) => set("tts", { ...a.tts, model: v })} options={opts(engines?.tts, a.tts.model, [["auto", "auto (Sothoth chooses)"]])} testid="avatar-tts" />
          </Field>
          <Field label="Voice" hint="Empty: the engine's default"><Text value={a.tts.voice} onChange={(v) => set("tts", { ...a.tts, voice: v })} /></Field>
        </Grid>
      </Section>
      <Section title="Camera" blurb="Only on demand: one frame when a question needs sight (the look tool), sent to a vision model through Sothoth. Nothing is captioned in the background.">
        <Grid>
          <Field label="Camera">
            <Select value={a.camera.kind} onChange={(v) => set("camera", { ...a.camera, kind: v })} options={[["none", "None"], ["ha", "Home Assistant camera"], ["frigate", "Frigate camera"], ["rtsp", "RTSP URL"]]} testid="avatar-camera-kind" />
          </Field>
          {a.camera.kind === "ha" && (
            <Field label="HA camera">
              <Select value={a.camera.entity} onChange={(v) => set("camera", { ...a.camera, entity: v })} options={pickOpts([...inRoom(pickers?.cameras), ...(pickers?.cameras ?? []).filter((c) => c.area !== a.area)], "Choose…")} testid="avatar-camera" />
            </Field>
          )}
          {a.camera.kind === "frigate" && <Field label="Frigate camera name"><Text value={a.camera.entity} onChange={(v) => set("camera", { ...a.camera, entity: v })} mono /></Field>}
          {a.camera.kind === "rtsp" && <Field label="RTSP URL" hint="Needs ffmpeg in the image"><Text value={a.camera.url} onChange={(v) => set("camera", { ...a.camera, url: v })} mono /></Field>}
        </Grid>
      </Section>
      <Section title="Reply and media" blurb={`Replies to a question go back to the device that asked. Music goes to the room's speaker, video to its TV, otherwise the Voice PE; naming a room overrides. Detected here: music → ${name(detected?.music?.id) || "nothing"}, video → ${name(detected?.video?.id) || "nothing"}.`}>
        <Grid>
          <Field label="Reply target" hint="For triggers and timers">
            <Select value={a.reply.kind} onChange={(v) => set("reply", { ...a.reply, kind: v })} options={[["source", "The source device (the satellite)"], ["media_player", "A media player"]]} testid="avatar-reply" />
          </Field>
          {a.reply.kind === "media_player" && (
            <Field label="Media player">
              <Select value={a.reply.entity} onChange={(v) => set("reply", { ...a.reply, entity: v })} options={pickOpts(roomPlayers.length ? roomPlayers : players, "Choose…")} />
            </Field>
          )}
          <Field label="Speaker (override)" hint={`Detected: ${name(detected?.music?.id) || "none"}`}>
            <Select value={a.media.speaker} onChange={(v) => set("media", { ...a.media, speaker: v })} options={pickOpts(roomPlayers, "As detected")} testid="avatar-speaker" />
          </Field>
          <Field label="TV (override)" hint={`Detected: ${name(detected?.video?.id) || "none"}`}>
            <Select value={a.media.tv} onChange={(v) => set("media", { ...a.media, tv: v })} options={pickOpts(roomPlayers, "As detected")} testid="avatar-tv" />
          </Field>
          <Field label="Never use" hint="Players to leave out, comma separated (a group, a TV HA calls a speaker)" wide>
            <Text value={a.media.ignore.join(", ")} onChange={(v) => set("media", { ...a.media, ignore: v.split(",").map((x) => x.trim()).filter(Boolean) })} mono />
          </Field>
        </Grid>
      </Section>
      <Section title="Listening (avatar firmware)" blurb="Used by a Voice PE running the avatar firmware with Avatar mode on: its name anywhere in a sentence, then the follow-up window. Unaddressed speech is dropped and never logged; the hardware mute always wins.">
        <Grid>
          <Field label="Names it answers to" hint="Comma separated">
            <Text value={a.aliases.join(", ")} onChange={(v) => set("aliases", v.split(",").map((x) => x.trim()).filter(Boolean))} />
          </Field>
          <Field label="Lead-in silence (ms)" hint="Silence before each reply and announcement, for a speaker that cuts off the first word. 0: none">
            <input type="number" min={0} max={2000} step={50} className={input} value={a.audio.leadInMs ?? 0} onChange={(e) => set("audio", { ...a.audio, leadInMs: Number(e.target.value) || 0 })} data-testid="avatar-lead-in" />
          </Field>
          <Field label="Follow-up window (s)">
            <input type="number" min={0} max={120} className={input} value={a.listening.followUpSeconds} onChange={(e) => set("listening", { ...a.listening, followUpSeconds: Number(e.target.value) || 0 })} />
          </Field>
          <Check2 checked={a.listening.always} onChange={(v) => set("listening", { ...a.listening, always: v })} label="Always listening (every utterance in the room)" />
        </Grid>
      </Section>
    </div>
  );
}

function Hookup({ a }: { a: Avatar }) {
  const u = a.urls ?? {};
  return (
    <Section title="Home Assistant hookup" blurb="Stock Voice PE firmware: add HA's Ollama integration with this URL (the key in place of <key>), pick the model named after the avatar, and choose that agent in the room's Assist pipeline. Automations call the trigger.">
      <div className="space-y-1 font-mono text-[11px]" data-testid="avatar-urls">
        <div><span className="text-muted-foreground">Conversation agent (Ollama URL; the avatar key as its API key): </span>{u.ollama}</div>
        <div><span className="text-muted-foreground">Trigger: </span>POST {u.trigger} · Authorization: Bearer nya_…{a.keyHint} · {"{\"prompt\": \"…\", \"context\": {…}}"}</div>
        <div><span className="text-muted-foreground">OpenAI-shaped: </span>{u.openai}</div>
        {u.stream && (
          <div className="flex flex-wrap items-center gap-1" data-testid="avatar-stream-url">
            <span className="text-muted-foreground">Voice PE avatar firmware (the ESPHome secret avatar_stream_url; the avatar key in place of &lt;key&gt;): </span>{u.stream}
            <Button size="sm" variant="ghost" onClick={() => void navigator.clipboard?.writeText(streamSecretLine(u.stream))} aria-label="Copy the ESPHome secret line" data-testid="avatar-stream-copy"><Copy /></Button>
          </div>
        )}
      </div>
    </Section>
  );
}

type Line = { type: string; [k: string]: unknown };

function TestBox({ id }: { id: string }) {
  const [text, setText] = useState("Turn on the lights");
  const [speak, setSpeak] = useState(true);
  const [asSpeech, setAsSpeech] = useState(false);
  const [dryRun, setDryRun] = useState(false);
  const [lines, setLines] = useState<Line[]>([]);
  const [busy, setBusy] = useState(false);
  const qc = useQueryClient();
  const abort = useRef<AbortController | null>(null);
  const send = async () => {
    abort.current?.abort();
    const ac = new AbortController();
    abort.current = ac;
    setLines([]);
    setBusy(true);
    try {
      const t = routerTransport();
      const r = await fetch(`${t.base}/avatars/${encodeURIComponent(id)}/test`, {
        method: "POST", credentials: "same-origin", signal: ac.signal,
        headers: { "Content-Type": "application/json", ...t.headers() },
        body: JSON.stringify({ text, speak, asSpeech, dryRun }),
      });
      if (!r.ok || !r.body) {
        const d = await r.json().catch(() => ({}));
        setLines([{ type: "error", message: (d as { error?: string }).error ?? `answered ${r.status}` }]);
        return;
      }
      const reader = r.body.getReader();
      const dec = new TextDecoder();
      let buf = "";
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        buf += dec.decode(value, { stream: true });
        let i: number;
        while ((i = buf.indexOf("\n\n")) >= 0) {
          const block = buf.slice(0, i);
          buf = buf.slice(i + 2);
          const data = block.split("\n").find((l) => l.startsWith("data: "));
          if (data) setLines((ls) => [...ls, JSON.parse(data.slice(6)) as Line]);
        }
      }
    } catch (e) {
      if (!ac.signal.aborted) setLines((ls) => [...ls, { type: "error", message: errText(e) }]);
    } finally {
      setBusy(false);
      void qc.invalidateQueries({ queryKey: ["avatar-recent", id] });
    }
  };
  const done = lines.find((l) => l.type === "done") as (Line & { timings: Timings; text: string }) | undefined;
  const spoken = lines.filter((l) => l.type === "text").map((l) => l.text as string).join("");
  return (
    <Section title="Test: say something to this avatar" blurb="Runs a real turn (HA calls included, unless it is a dry run) with the transcript, tool calls, spoken sentences, audio and timings. As speech: Sothoth's TTS says it first and the turn starts from that audio, like the end of speech.">
      <div className="flex flex-col gap-2 sm:flex-row">
        <input className={input} value={text} onChange={(e) => setText(e.target.value)} onKeyDown={(e) => e.key === "Enter" && !busy && void send()} data-testid="avatar-test-text" />
        <Button size="sm" onClick={() => void send()} disabled={busy || !text.trim()} data-testid="avatar-test-send">
          {busy ? <Loader2 className="animate-spin" /> : <Send />} Send
        </Button>
      </div>
      <div className="flex flex-wrap gap-3">
        <Check2 checked={speak} onChange={setSpeak} label="Speak the reply (TTS, sentence by sentence)" />
        <Check2 checked={asSpeech} onChange={setAsSpeech} label="As speech (TTS → STT first)" />
        <Check2 checked={dryRun} onChange={setDryRun} label="Dry run (describe HA calls, make none)" testid="avatar-test-dry" />
      </div>
      {(lines.length > 0 || busy) && (
        <div className="space-y-2" data-testid="avatar-test-out">
          {spoken && <div className="rounded-md bg-muted px-3 py-2 text-sm" data-testid="avatar-test-reply">{spoken}</div>}
          {done && <TimingChips t={done.timings} />}
          <ol className="space-y-0.5 font-mono text-[11px]">
            {lines.filter((l) => l.type !== "text").map((l, i) => <EventLine key={i} l={l} id={id} />)}
          </ol>
        </div>
      )}
    </Section>
  );
}

function ms(v?: number | null) {
  return v === null || v === undefined ? "–" : `${v} ms`;
}

function TimingChips({ t }: { t: Timings }) {
  const chips: [string, string][] = [
    ["path", t.path ?? "–"],
    ["STT", ms(t.sttMs)],
    ["first text", ms(t.firstTextMs)],
    ["first sentence", ms(t.firstSentenceMs)],
    ["first audio", ms(t.firstAudioMs)],
    ["total", ms(t.totalMs)],
  ];
  return (
    <div className="flex flex-wrap gap-1.5" data-testid="avatar-timings">
      {chips.map(([k, v]) => (
        <span key={k} className={cn("rounded-md border px-2 py-0.5 text-[11px]", k === "first audio" && "border-primary text-primary")}>
          <span className="text-muted-foreground">{k} </span>{v}
        </span>
      ))}
      {(t.models ?? []).length > 0 && <span className="rounded-md border px-2 py-0.5 text-[11px]"><span className="text-muted-foreground">models </span>{t.models!.join(" → ")}</span>}
    </div>
  );
}

function EventLine({ l, id }: { l: Line; id: string }) {
  const clip = l.clip as string | undefined;
  const play = () => clip && void new Audio(`/avatars/${encodeURIComponent(id)}/clips/${clip}.wav`).play();
  switch (l.type) {
    case "transcript": return <li><span className="text-muted-foreground">{ms(l.ms as number)} heard </span>“{l.text as string}”</li>;
    case "path": return <li><span className="text-muted-foreground">path </span>{l.path as string}</li>;
    case "tool": return <li className="text-primary"><span className="text-muted-foreground">tool </span>{l.name as string}({JSON.stringify(l.args)}) → {String(l.result).slice(0, 160)} <span className="text-muted-foreground">{ms(l.ms as number)}</span></li>;
    case "escalate": return <li><span className="text-muted-foreground">escalated to </span>{l.model as string}</li>;
    case "sentence": return <li><span className="text-muted-foreground">{ms(l.ms as number)} sentence {l.index as number} </span>{l.text as string}</li>;
    case "audio": return <li><span className="text-muted-foreground">{ms(l.ms as number)} audio {l.index as number} </span>{Math.round((l.bytes as number) / 1024)} KiB <button className="inline-flex items-center gap-0.5 text-primary underline" onClick={play}><Play className="size-3" />play</button></li>;
    case "error": return <li className="text-destructive">{l.message as string}</li>;
    case "done": return <li><span className="text-muted-foreground">done</span></li>;
    default: return null;
  }
}

/** The avatar's log: its last turns (from the audit, so they survive a restart) and the audit
 *  rows. Both poll on their own and never touch the editor above. */
function Recent({ id, keepText }: { id: string; keepText: string }) {
  const one = useQuery({ queryKey: ["avatar-recent", id], queryFn: () => api.one(id), refetchInterval: 15000 });
  const audit = useQuery({ queryKey: ["avatar-audit", id], queryFn: () => api.audit(id), refetchInterval: 15000 });
  const recent = useMemo(() => [...(one.data?.recent ?? [])].reverse().slice(0, 20), [one.data]);
  const textNote = keepText === "off" ? "What was heard and said is not kept: Settings, \"Keep the text of answered turns\". " : keepText === "always" ? "What was heard and said is kept. " : `What was heard and said is kept for ${keepText}, then removed. `;
  return (
    <div className="grid gap-3 xl:grid-cols-2">
      <Section title="Recent turns" blurb={`What it was asked and what it did, newest first. ${textNote}Speech not addressed to it is never logged.`}>
        <div className="max-h-80 overflow-y-auto">
          <table className="w-full text-[11px]" data-testid="avatar-recent">
            <thead className="text-muted-foreground"><tr className="text-left"><th className="pr-1">when</th><th className="pr-1">from</th><th className="pr-1">heard → said</th><th className="pr-1">model, tools</th><th className="pr-1">first audio</th><th>total</th></tr></thead>
            <tbody>
              {recent.map((t, i) => (
                <tr key={`${t.at}-${i}`} className="align-top">
                  <td className="pr-1">{t.at?.slice(5, 10)} {t.at?.slice(11, 19)}</td>
                  <td className="pr-1">{t.source}{t.who ? <div className="text-muted-foreground">{t.who}</div> : null}</td>
                  <td className="pr-1">
                    {t.heard || t.said ? <><div>{t.heard}</div><div className="text-muted-foreground">→ {t.said}</div></> : <span className="text-muted-foreground">{t.textExpired ? "(text expired)" : "(text not kept)"}</span>}
                    {t.error ? <div className="text-destructive">{t.error}</div> : null}
                  </td>
                  <td className="pr-1">{t.path === "fast" ? "fast path" : (t.models ?? []).join(" → ")}{(t.tools ?? []).length ? <div className="text-muted-foreground">{(t.tools ?? []).join(", ")}</div> : null}</td>
                  <td className="pr-1">{ms(t.firstAudioMs)}</td>
                  <td>{ms(t.totalMs)}</td>
                </tr>
              ))}
              {recent.length === 0 && <tr><td colSpan={6} className="text-muted-foreground">No turns yet.</td></tr>}
            </tbody>
          </table>
        </div>
        {(one.data?.timers ?? []).length > 0 && <div className="text-[11px]">Timers: {one.data!.timers.map((t) => `${t.label || "timer"} until ${t.ends.slice(11, 19)}`).join(", ")}</div>}
      </Section>
      <Section title="Audit" blurb="Everything it did, newest first: turns, Home Assistant calls (media too), camera looks, triggers, rules and the briefing (dry runs marked), timers and admin changes. Click a row for its full detail.">
        <ol className="max-h-80 space-y-0.5 overflow-y-auto font-mono text-[11px]" data-testid="avatar-audit">
          {(audit.data?.rows ?? []).map((r, i) => (
            <li key={`${r.at}-${i}`}>
              <details>
                <summary className="cursor-pointer"><span className="text-muted-foreground">{r.at.slice(5, 10)} {r.at.slice(11, 19)} {r.who} </span><span className="font-semibold">{r.action}</span> {auditLine(r.action, r.detail)}</summary>
                <pre className="whitespace-pre-wrap break-all rounded bg-muted p-1">{JSON.stringify(r.detail, null, 1)}</pre>
              </details>
            </li>
          ))}
          {(audit.data?.rows ?? []).length === 0 && <li className="text-muted-foreground">Nothing yet.</li>}
        </ol>
      </Section>
    </div>
  );
}

function SettingsBox({ s, engines, onSaved }: { s: Settings; engines?: Engines; onSaved: () => void }) {
  // What this form started from: a save sends only its own changes over the latest settings, so it
  // never puts back older rules or briefing from the box below (avatarsModel.mergeSettings).
  const [init, setInit] = useState<Settings>(s);
  const [d, setD] = useState<Settings>(s);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);
  const save = useMutation({ mutationFn: api.saveSettings, onSuccess: () => { setError(null); setInit(d); setSaved(true); onSaved(); }, onError: (e) => setError(errText(e)) });
  const changed = !same(d, init);
  const set = <K extends keyof Settings>(k: K, v: Settings[K]) => setD({ ...d, [k]: v });
  return (
    <Section title="Nyarlathotep settings" blurb="Where Home Assistant, Frigate and Sothoth are. Tokens and keys stay in their files; only the paths are kept here.">
      <Grid>
        <Field label="Home Assistant URL" hint="Empty: HA_URL from the env file"><Text value={d.haUrl} onChange={(v) => set("haUrl", v)} mono /></Field>
        <Field label="HA env file" hint="HA_URL and HA_TOKEN (the scripts' ha.env)"><Text value={d.haEnvFile} onChange={(v) => set("haEnvFile", v)} mono /></Field>
        <Field label="HA token file" hint="Or a file holding only the token"><Text value={d.haTokenFile} onChange={(v) => set("haTokenFile", v)} mono /></Field>
        <Field label="Frigate URL"><Text value={d.frigateUrl} onChange={(v) => set("frigateUrl", v)} mono /></Field>
        <Field label="This router as HA reaches it" hint="Spoken replies are served from here"><Text value={d.publicUrl} onChange={(v) => set("publicUrl", v)} mono /></Field>
        <Field label="Sothoth URL" hint="Empty: this router's own port"><Text value={d.sothothUrl} onChange={(v) => set("sothothUrl", v)} mono /></Field>
        <Field label="Sothoth service key file" hint="Empty: none (loopback is let in)"><Text value={d.sothothKeyFile} onChange={(v) => set("sothothKeyFile", v)} mono /></Field>
        <Field label="Vision model" hint="For the look tool; empty: the first vision model">
          <Select value={d.visionModel} onChange={(v) => set("visionModel", v)} options={opts(engines?.vision, d.visionModel, [["", "First vision model"]])} />
        </Field>
        <Field label="App config (tool sets)" hint="Its tools.sets apply to avatars; empty: $ABHOTH_HOME/config.json, off: none"><Text value={d.appConfigFile ?? ""} onChange={(v) => set("appConfigFile", v)} mono /></Field>
        <Field label="Keep STT warm (minutes)" hint="A silent clip to each avatar's named STT model this often; 0: off">
          <Text value={String(d.keepWarmMinutes ?? 0)} onChange={(v) => set("keepWarmMinutes", Math.max(0, parseInt(v, 10) || 0))} mono />
        </Field>
        <Field label="Keep the text of answered turns" hint="What was heard and said, in the audit and Recent turns; older text is removed (timings and actions stay). Speech not addressed to an avatar is never kept.">
          <Select value={keepValue(d)} onChange={(v) => setD({ ...d, logTranscripts: v !== "off", transcriptKeep: v === "off" ? d.transcriptKeep ?? "" : v })} options={[["off", "Off"], ["1h", "1 hour"], ["24h", "24 hours"], ["always", "Always"]]} testid="avatar-transcript-keep" />
        </Field>
      </Grid>
      {error && <div className="text-xs text-destructive">{error}</div>}
      <div className="flex items-center gap-2">
        <Button size="sm" onClick={() => save.mutate(mergeSettings(s, init, d))} disabled={save.isPending} data-testid="avatar-settings-save">{save.isPending ? <Loader2 className="animate-spin" /> : <Save />} Save settings</Button>
        <SaveState changed={changed} saved={saved} testid="avatar-settings-dirty" />
      </div>
    </Section>
  );
}

/** Where people are (presence.rs) and the proactive rules and briefing (all dry runs until changed). */
function ProactiveBox({ s, onSaved }: { s: Settings; onSaved: () => void }) {
  const pres = useQuery({ queryKey: ["avatars-presence"], queryFn: api.presence, refetchInterval: 10000 });
  const [rules, setRules] = useState(JSON.stringify(s.proactive ?? [], null, 2));
  const [brief, setBrief] = useState(JSON.stringify(s.briefing ?? {}, null, 2));
  const [rooms, setRooms] = useState(JSON.stringify(s.presence ?? [], null, 2));
  const [multiple, setMultiple] = useState(s.presenceMultiple ?? "all");
  const [tz, setTz] = useState(s.timeZone ?? "Europe/London");
  const [error, setError] = useState<string | null>(null);
  const now = JSON.stringify([rules, brief, rooms, multiple, tz]);
  const [init, setInit] = useState(now);
  const [saved, setSaved] = useState(false);
  const save = useMutation({ mutationFn: api.saveSettings, onSuccess: () => { setError(null); setInit(now); setSaved(true); onSaved(); pres.refetch(); }, onError: (e) => setError(errText(e)) });
  const submit = () => {
    try {
      save.mutate({ ...s, proactive: JSON.parse(rules), briefing: JSON.parse(brief), presence: JSON.parse(rooms), presenceMultiple: multiple, timeZone: tz });
    } catch (e) { setError(`Not valid JSON: ${String(e)}`); }
  };
  return (
    <Section title="Where people are, and proactive speech" blurb="Rooms with presence sensors or a speaker. Rules and the morning briefing speak in the occupied rooms; each is a dry run (audited, nothing said) until its dryRun is false.">
      <div className="overflow-x-auto" data-testid="avatar-presence">
        <table className="w-full text-xs">
          <thead><tr className="text-left text-muted-foreground"><th className="pr-2">Room</th><th className="pr-2">Sensors (on)</th><th className="pr-2">Speaker</th><th>From</th></tr></thead>
          <tbody>
            {(pres.data?.rooms ?? []).map((r) => (
              <tr key={r.area} className={pres.data?.speakNow.includes(r.area) ? "font-medium" : ""}>
                <td className="pr-2 align-top">{r.name}{pres.data?.speakNow.includes(r.area) ? " (speaks now)" : ""}</td>
                <td className="pr-2 align-top font-mono">{r.sensors.map((x) => (r.on.includes(x) ? `${x} (on)` : x)).join(", ") || "-"}</td>
                <td className="pr-2 align-top font-mono">{r.speaker || "-"}</td>
                <td className="align-top">{r.source}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <Grid>
        <Field label="More than one room occupied" hint="Speak in all of them, or only the latest">
          <Select value={multiple} onChange={setMultiple} options={[["all", "All occupied rooms"], ["latest", "The latest one"]]} />
        </Field>
        <Field label="Time zone"><Text value={tz} onChange={setTz} mono /></Field>
      </Grid>
      <Field label="Room overrides (JSON)" hint='[{"area": "kitchen", "sensors": [], "speaker": "media_player.kitchen_sonos"}]; speaker "none" never speaks there'>
        <textarea className="h-24 w-full rounded border bg-background p-2 font-mono text-xs" value={rooms} onChange={(e) => setRooms(e.target.value)} data-testid="avatar-presence-json" />
      </Field>
      <Field label="Rules (JSON)" hint='[{"name", "enabled", "dryRun", "avatar", "entity", "to" ("*" any change), "from", "forSeconds", "prompt", "room" ("occupied"), "look" (camera), "cooldownSeconds"}]'>
        <textarea className="h-40 w-full rounded border bg-background p-2 font-mono text-xs" value={rules} onChange={(e) => setRules(e.target.value)} data-testid="avatar-rules-json" />
      </Field>
      <Field label="Morning briefing (JSON)" hint='{"enabled", "dryRun", "avatar", "start": "06:00", "end": "11:00", "prompt", "areas": []}'>
        <textarea className="h-28 w-full rounded border bg-background p-2 font-mono text-xs" value={brief} onChange={(e) => setBrief(e.target.value)} data-testid="avatar-briefing-json" />
      </Field>
      {error && <div className="text-xs text-destructive">{error}</div>}
      <div className="flex items-center gap-2">
        <Button size="sm" onClick={submit} disabled={save.isPending} data-testid="avatar-proactive-save">{save.isPending ? <Loader2 className="animate-spin" /> : <Save />} Save</Button>
        <SaveState changed={now !== init} saved={saved} testid="avatar-proactive-dirty" />
      </div>
    </Section>
  );
}
