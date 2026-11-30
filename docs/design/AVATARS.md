# Avatars (Nyarlathotep)

**Names ([NAMES.md](../NAMES.md)):** Sothoth Router (router), Nodens Supervisor (supervisor),
Migo Bridge (bridge), **Nyarlathotep** (the avatars). Nyarlathotep is "the messenger of a
thousand forms"; its forms are **avatars**.

An **avatar** is a smart assistant for one room, run on the server. Normally each room has one.
Avatars aim for three things: they know their room, they can see on demand, and they answer
very fast.

Code: `crates/orca-avatars` (the part), `crates/orca-router/src/avatars.rs` (the glue in
Sothoth's process), `client/src/features/router/forms/AvatarsForms.tsx` (the Avatars tab).

## 1. Decisions (user, 2026-11-29)

| Topic | Decision |
|---|---|
| Voice PE | Phase 1 uses the **stock firmware**, with the avatar as Home Assistant's conversation agent. Phase 2 is custom thin-client firmware; this document designs it, and nothing for it is built yet. |
| Listening (phase 2) | The server detects the avatar's name anywhere in a sentence, then keeps a follow-up window of about 10 s. Full always-listening can be switched on per avatar. Unaddressed speech is discarded and never logged. The hardware mute is respected. |
| Vision | **Only on demand.** A `look` tool grabs one frame from the room camera when a question needs it and sends it to a vision model through Sothoth. There are **no warm captions**. |
| Home Assistant | An avatar **acts in its own area**; in **other rooms it asks for a spoken yes first**; entities in no room are read only. Locks, alarms and covers are always **Ask**, except the room's own blinds and curtains, which just move (user, 2026-11-29). |
| Media | Music goes to the room's smart speaker and video to the room's TV. With neither, it plays on the Voice PE. Naming a room ("in the kitchen") overrides this and plays there straight away. Devices are detected from HA's device class and supported features, with per-room overrides. |
| Speed | Speed is the priority. Everything streams. A fast path handles simple commands. A fast model can escalate to a bigger one after a short filler line. Engines are standing engines. HA state is cached from its event feed. Latency is measured from the end of speech to the first audio. |
| Routing | **Everything goes through Sothoth.** STT, TTS, LLM and vision calls all use router routes, with a key when one is set. |

## 2. Where it runs

Nyarlathotep runs **inside Sothoth's process**, as a sibling crate (`orca-avatars`) that the
router mounts on its gateway port. It starts whenever the router has `--control`, and it keeps
its files in `<state_dir>/avatars/`:

- `avatars.json`: the avatars and Nyarlathotep's settings, written whole through a temp file and
  a rename. It holds only the **hashes** of the avatars' keys.
- `audit.jsonl`: one row per action. Each row also goes to the router's own audit as
  `avatar.<action>`, so it appears under Jobs & audit.

Model calls go to the router's own port on loopback, which `require_keys` lets in without a key.
If `sothothKeyFile` is set, they carry that service key. Every call therefore passes Sothoth's
placement, failover, engine preference and request log. Nothing calls an engine port directly.

Older images ignore the `avatars/` folder, so a rollback leaves it in place, unused.

## 3. Data model

```jsonc
{
  "id": "den",                      // slug, in URLs
  "name": "Den",
  "enabled": true,
  "area": "den",                    // HA area_id: it acts here, reads elsewhere
  "aliases": ["Jarvis"],            // names it answers to (phase 2)
  "audio":  {"kind": "ha_assist", "satellite": "assist_satellite.home_assistant_voice_…"},
  "stt":    {"model": "auto", "language": "en"},        // a Sothoth STT model or auto
  "answer": {"wakeWord": true, "trigger": true},
  "brain":  {"model": "qwen3.8-flash-next", "bigModel": "qwen3.8-27b",
             "toolSet": "Avatar", "filler": "One moment.", "instructions": "", "fastPath": true},
  "camera": {"kind": "ha" | "frigate" | "rtsp" | "none", "entity": "camera.den_camera", "url": ""},
  "tts":    {"model": "kokoro", "voice": "bm_fable"},
  "reply":  {"kind": "source" | "media_player", "entity": ""},
  "media":  {"speaker": "", "tv": "", "ignore": []},    // overrides of the detection
  "listening": {"followUpSeconds": 10, "always": false}, // phase 2
  // audio.leadInMs: silence before replies and announcements (0: none)
  "keyHint": "e55a"                                     // the key's last 4; the hash is never sent out
}
```

**Settings** (one set for all avatars): `haUrl` or `haEnvFile` (the scripts' `ha.env`, which
holds HA_URL and HA_TOKEN), `haTokenFile`, `frigateUrl`, `sothothUrl` (empty means this router),
`sothothKeyFile`, `publicUrl` (how HA reaches this router for spoken clips), `visionModel` (empty
means the first vision model) and `logTranscripts` (default off). Tokens stay in their files;
the settings hold only the paths.

**Tool sets** have the same shape as the app's tool sets (TOOLS.md 3.1): a mode per tool (Off,
Ask or Always allow) and an `unlisted` mode. The built-in sets are **Avatar** (everything),
**Avatar read-only** (no control) and **Chat only**. The avatar tools are `ha_state`,
`ha_control`, `media_play`, `media_control`, `look`, `timer_set`, `timer_cancel` and `escalate`.
The room policy (section 7) applies on top of the set and can only make a call stricter.

**The app's tool sets apply too** (user, 2026-11-29): Nyarlathotep reads `tools.sets` from the
app's `config.json` (`appConfigFile`; empty means `$ABHOTH_HOME/config.json`, `off` means not
at all), the sets the Tools tab edits. They come first in the picker, so a set called **Avatar**
there replaces the built-in one. The shape is the same (`modes` per tool, `unlisted`); an
`unlisted` of `default` or `on` counts as Allow for the avatar tools. The file is read again
whenever it changes.

## 4. Flows

### 4.1 Stock Voice PE (phase 1)

```
Voice PE ──wake word on device──► HA Assist pipeline
   HA: STT (stt.* entity → Sothoth's Wyoming STT port) → conversation agent
   conversation agent = HA's Ollama integration → POST /avatars/<id>/ollama/api/chat (stream; the avatar key as its API key)
   Nyarlathotep: pending Ask? → fast path? → fast model (streamed tokens) → tools → [escalate]
   HA: streams the tokens into TTS (tts.* entity → Sothoth's Wyoming TTS port) → Voice PE
```

HA streams an agent's tokens into TTS sentence by sentence, provided both the agent and the TTS
support streaming. The Ollama integration and Wyoming TTS both do. The pipeline's STT and TTS
are already Sothoth's Wyoming ports (`--wyoming stt=…:10300`, `tts=…:10203`), so the whole turn
goes through Sothoth.

### 4.2 Trigger (HA automations)

`POST /avatars/<id>/trigger` with `Authorization: Bearer nya_…` and
`{"prompt": "The doorbell was pressed. Tell them who is there.", "context": {…}, "speak": true, "wait": true}`.

The turn runs with the prompt marked as an event, not speech. The avatar may call `look`. The
answer is spoken on the reply target:

- `source`: the room's satellite, through `assist_satellite.announce`;
- `media_player`: the chosen player, through `media_player.play_media` with announce.

When `publicUrl` is set, Sothoth's TTS makes the audio. HA fetches it once from
`/avatars/<id>/clips/<token>.wav`; the token is random, single-purpose and lasts two minutes.
Without a `publicUrl`, HA's own TTS speaks the text. The HTTP answer carries the text and the
timings (`response_variable` in a `rest_command`). With `"wait": false` the call answers 202 at
once.

Example HA `rest_command`, with the key in `secrets.yaml`:

```yaml
rest_command:
  den_avatar:
    url: http://<router>:8010/avatars/den/trigger
    method: POST
    headers: {Authorization: !secret den_avatar_key}
    content_type: application/json
    payload: '{"prompt": "{{ prompt }}", "context": {{ context | tojson }}}'
```

### 4.3 Converse, OpenAI and the test box

- `POST /avatars/<id>/converse {text, conversationId?, stream?, speak?}` returns JSON, or SSE
  events when `stream` is set. It keeps 12 messages of history per conversation, for 5 minutes.
- `POST /avatars/<id>/v1/chat/completions` is OpenAI-shaped and works with Extended OpenAI
  Conversation or any client.
- The **Avatars tab's test box** (`POST /admin/api/avatars/<id>/test`) runs a real turn and
  streams these events: `transcript`, `path`, `text`, `sentence`, `tool`, `escalate`, `audio`
  (a clip that plays in the page) and `done` (the timings). With "as speech" checked, Sothoth's
  TTS first says the text and the turn starts from that audio through Sothoth's STT. This
  simulates the end of speech, so "STT → first audio" is measured end to end.

### 4.4 One turn

1. **Pending Ask.** A "yes" runs the waiting action and a "no" drops it. Anything else drops it
   and is answered as a new question. A pending action lasts 30 s.
2. **Fast path** (not for triggers). Simple commands are matched with no model and resolved
   against the cached room: lights on, off and dim; switches and fans; volume; pause, resume,
   stop and skip; timers. The fast path is used only when the tool set allows the tool and the
   room policy says Allow; otherwise the turn goes to the model. Locks and covers never take the
   fast path.
3. **Fast model.** The system prompt holds the room's cached state (40 lines at most), the list
   of rooms and the time, so most questions need no tool call. Tokens stream as they arrive.
   Sentences are cut (chunk.rs) and sent to TTS while the model keeps writing. The first chunk
   may end at a comma once it is 30 characters long. Thinking is switched off.
4. **Tools.** At most four rounds. `escalate` speaks the filler at once and restarts the turn on
   the bigger model without the `escalate` tool. An `Ask` ends the turn with the question.
5. **Done.** The timings go to the page, the audit (with the text only when `logTranscripts` is
   on) and the avatar's recent turns.

## 5. Endpoints

| Path | Auth | What |
|---|---|---|
| `GET,POST /avatars/<id>/ollama[/<key>]/api/{version,tags,ps,show,pull,chat}` | `Bearer nya_…` (the Ollama integration's API key field), or the key in the path | HA's conversation agent |
| `POST /avatars/<id>/trigger` | `Bearer nya_…` | the trigger webhook |
| `POST /avatars/<id>/converse` | `Bearer nya_…` | text in, text and events out |
| `POST /avatars/<id>/v1/chat/completions`, `GET …/v1/models` | `Bearer nya_…` | OpenAI-shaped |
| `GET /avatars/<id>/clips/<token>.wav` | the token | spoken clips for HA's players |
| `/admin/api/avatars[/…]` | admin (session or admin key) | CRUD, `key` (rotate), `test`, `audit`, `ha` (pickers), `engines`, `settings` |

Avatar keys are `nya_` followed by 40 hex characters. Each key works for its own avatar only and
grants no Sothoth access. Only its sha256 is stored, and the key is shown once. `/avatars/` is
outside Sothoth's keyed paths: a Sothoth service key is neither needed there nor accepted.

## 6. Latency

### 6.1 Budget (end of speech → first audio, stock firmware)

| Step | Budget | How |
|---|---|---|
| VAD end of speech → HA STT done | 250–400 ms | Sothoth's standing faster-whisper small.en (Wyoming) |
| HA → avatar, fast path | < 10 ms | regex plus the cached room, then one WS service call |
| HA → avatar, first token (fast model) | 150–350 ms | a standing qwen3.8-flash-next, thinking off, the room state in the prompt |
| first sentence ready | +100–300 ms | the comma rule for the first chunk |
| TTS first audio | 150–300 ms | a standing Kokoro or Chatterbox nano (Wyoming streaming) |
| **Total, fast path** | **~0.5–0.8 s** | |
| **Total, model path** | **~0.8–1.4 s** | |
| Escalation | the filler plays at about the same time as the first audio; the big model then adds 1–3 s | |
| `look` | frame 50–300 ms + vision 0.5–1.5 s | the HA camera proxy or Frigate `latest.jpg` (no RTSP warm-up) |

### 6.2 What makes it fast

- **Standing engines:** the avatar's models are Sothoth routes on standing engines, so no turn
  waits for a cold start. Point an avatar at a model that stands. The page lists only Sothoth's
  models.
- **A standing GPU STT** (2026-11-29): FUTO's ACFT Whisper small.en runs as a standing Wyoming
  engine (`whisper-acft`, the whisper-torch package, fp16, about 0.9 GiB) on DeepThought's
  card C beside ComfyUI. Card C comes before the CPU card in the inventory, so Sothoth's Wyoming
  STT ports (the ones HA's pipelines use) try it first and fall back to whisper-fw on the CPU
  when it does not take the connection. Over Wyoming, end of audio to transcript: 95–205 ms for
  2–4 s commands, against 700–800 ms for whisper-fw (small.en, CPU, 16 threads). A large
  Qwen-Image job on the same card ran 14.2 s alone and 18.1 s with STT requests back to back
  (no OOM; peak 13.4 of 16 GiB).
- **Keep-warm** (`keepWarmMinutes`, default off): an STT engine that unloads when idle (the
  NAS's jarvis-stt takes about 12 s to load small.en again) gets a 0.1 s silent clip through
  Sothoth this often, for each avatar's named STT model, so the first turn is not cold.
- **No lookups at question time:** one WebSocket to HA keeps areas, devices, entities and states
  cached. It follows `state_changed` and reloads the registries when one changes. Service calls
  use the same socket.
- **Streaming end to end:** tokens are cut into sentences, each sentence goes to TTS, and the
  first chunk can end early.
- **Fast path:** commands with no model call.
- **Fast model first:** the bigger model only when the fast one escalates.

### 6.3 Measuring

Each turn records `sttMs`, `firstTextMs`, `firstSentenceMs`, `firstAudioMs` and `totalMs`, all
from the start of the turn. For HA's pipeline, the start is when HA's request arrives (HA's own
STT time comes before that, and HA's pipeline debug view shows it). For the test box with "as
speech", the start is the end of the audio, before STT. The numbers appear in the test box, under
recent turns and in the audit. Measured numbers are in section 12.

## 7. Home Assistant access

- **Its own area:** an avatar can act on the domains light, switch, fan, media_player, climate,
  scene, script, input_boolean, humidifier, vacuum, water_heater, button, siren and valve.
- **Other rooms:** the same domains, but **Ask**: "Kitchen light is in the Kitchen. Do you want me
  to turn off Kitchen light?", and only a spoken yes within 30 s runs it.
- **Entities in no room:** read only.
- **Always Ask:** `lock`, `alarm_control_panel` and `cover`, **except** covers in the avatar's
  own room whose `device_class` is blind, curtain, shade, shutter or awning: those just move.
  Garage doors, gates, doors and covers with no class still ask.
- **Media in a named room** ("play jazz in the kitchen") plays there straight away.
- A tool set can switch a tool off or make it Ask, but never loosens the policy.
- Every HA call is audited: the service, the target, the result and the time taken.
- The HA token is read from `haTokenFile` or `haEnvFile` (on DeepThought,
  `/run/secrets/ha.env`, the file the bench scripts already use). It is never logged, never
  returned by the API, and never shown on the page.

## 8. Media routing

1. If a room is named ("in the kitchen"), use that area; otherwise the avatar's own.
2. In the avatar's own room, the overrides win: `media.speaker` for music, `media.tv` for video.
3. Candidates are the area's `media_player` entities that are available, support `PLAY_MEDIA`
   (512), are not in `media.ignore`, and are not the satellite's own player.
4. Music goes to a `device_class: speaker` player, video to a `device_class: tv` one. A player
   that is on beats one that is off. Music may fall back to a TV, but video never goes to a
   speaker.
5. With neither, the media plays on the Voice PE's media player: the player on the satellite's
   device.
6. If the player is a Music Assistant player, `music_assistant.play_media` is used, so a search
   such as "jazz" works. Otherwise `media_player.play_media` is used.

Playing on the speaker or TV rather than the Voice PE also avoids its half duplex ("pipeline is
busy" while it plays). The Avatars tab shows what was detected for the room, next to the
overrides.

Some TVs report `device_class: speaker` (a DLNA renderer does). Overrides exist for cases like
this: set the room's TV override, or ignore the player.

## 9. Privacy

- **Phase 1:** the avatar only ever receives text that HA's pipeline sends after a wake word,
  plus triggers and test-box input. It never receives audio from HA.
- **The audit** holds actions, triggers, looks and turn timings. It holds no audio, and no text
  unless `logTranscripts` is on (default off).
- **Clips** live in memory for two minutes and are never written to disk.
- **Vision only on demand:** one frame per `look`, sent through Sothoth and not stored. The look
  is audited with the camera, the model, the frame size and the timings.
- **Phase 2 rules (design):** unaddressed speech is dropped in memory and never logged, stored or
  sent to a model other than the local STT. The Voice PE's hardware mute switch cuts the
  microphone stream at the device: the firmware sends nothing while it is muted, and the server
  treats a muted device as offline.

## 10. Phase 2: thin-client firmware and listening

**Firmware** (`firmware/voice-pe/`): the official Voice PE ESPHome config, pinned to one commit,
plus one custom component, `avatar_stream`.

- The **Avatar mode** switch is off by default, so a freshly flashed device behaves exactly like
  the stock one: wake word on the device and HA's Assist pipeline. With the switch on, the
  on-device wake word is stopped and the mic (the XMOS processed channel, 16 kHz mono s16le)
  streams to `ws://<router>/avatars/<id>/stream?key=nya_…`. Reply PCM plays on the
  announcement speaker.
- The hardware mute switch and the Mute switch stop sending, tell the server
  (`{"type":"mute"}`), and show on the stock "muted" ring. The server's `state` messages
  (listening, thinking, speaking, followup, idle, offline) drive the stock LED animations.
- A press of the button while the avatar speaks stops the reply (`{"type":"stop"}`).
- While a reply is coming in or playing, the device sends no mic audio. The server is also
  deaf until the reply has played (0.5 s after), so the avatar never hears itself.
- **Its own voice** (`echo.rs`; after a self-reply loop on 2026-11-30 with always-listening
  on). The mic is also dropped while an announcement plays on the avatar's device (rules,
  briefing, timers; from about 2.5 s after it is sent until 0.5 s after its length). A
  transcript that closely matches what the avatar said in the last 15 s is its own echo and
  is dropped before the name check, so its name inside its own reply never counts. When the
  name is not used, a lone word counts only when it is a real answer (yes, no, yeah, yep,
  nope, sure, stop, cancel, okay, ok, please); "you", "this", "i" are what STT makes of noise. There is no barge-in.
- **The start of a reply** (fixed 2026-11-30: the first half second was cut off). The speaker
  chain takes nothing while it starts up, so the firmware keeps the audio it could not hand
  over and plays it on the next loop instead of dropping it. It logs each reply as
  `Reply: N bytes in, N buffered, N played` (the three match when nothing is lost).
  `audio.leadInMs` (the form's "Lead-in silence", 0 by default) puts silence before every
  streamed reply and announcement for a speaker that still wakes late; the mic gate covers it.
- The URL holds the avatar's key and lives in `secrets.yaml`, which is git-ignored. The key is
  never logged.

**Server loop** (`crates/orca-avatars/src/listen.rs`, the `GET /avatars/<id>/stream`
WebSocket):

1. An energy VAD cuts the stream into utterances. It adapts to the noise floor, starts speech
   after 60 ms over it, ends speech after 700 ms of quiet or at 15 s, and keeps the 300 ms
   before the start.
2. Each utterance is transcribed through Sothoth (the avatar's STT model, on card C).
3. **Addressed?** The utterance is addressed when any of these holds:
   - the avatar's name or an alias appears anywhere in the sentence ("lights off, Jarvis"; a
     leading "hey" or "ok" is dropped);
   - the follow-up window is open (`followUpSeconds`, from when the reply has finished
     playing);
   - `listening.always` is on.
4. If it is not addressed, the PCM, WAV and text are dropped in memory. Nothing is logged,
   audited or kept.
5. If it is addressed, the turn runs as in 4.4 and the reply streams back sentence by sentence
   (`audio-start`, PCM, `audio-end`, then `turn` with its timings). `stream.turn` in the audit
   holds timings only.

**Installing from the HA ESPHome add-on** (how the Den device is managed):

1. Keep the device's own config as it is: its `api: encryption: key:`, its `wifi` `!secret`
   names and its name.
2. Paste `firmware/voice-pe/avatar-addon-snippet.yaml` at the end of the config. The snippet
   pulls `avatar_stream` from this repo, pinned to one commit.
3. Add `avatar_stream_url` (the avatar's stream URL with its key) to the add-on's Secrets.
4. Install it wirelessly.

The Avatar mode switch comes up off.

**Rollback:** turn the Avatar mode switch off; nothing is flashed, and the device is back to
stock behaviour. Otherwise delete the pasted block in the add-on and install again, which
rebuilds the previous config. The stock 26.9.0 OTA image is kept too.

## 11. Open questions

1. **HA hookup:** the change to HA config waits for the user's OK (see the report). The Ollama
   integration is the lowest-friction way in. The alternative is a small custom integration
   (`nyarlathotep`) that passes `device_id` and `satellite_id` to the avatar. That would allow
   one agent for several rooms and an avatar chosen by the device; with Ollama, each room's
   pipeline has its own agent.
2. **Media in another room:** settled: it plays at once; switching other devices there asks.
3. **Covers:** settled: the room's own blinds and curtains just move; other covers ask.
4. **Tool sets:** settled: the app's `tools.sets` apply (section 3).
5. **Timers** are in memory and do not survive a router restart. HA's own timers (through the
   satellite) are the alternative.
6. **RTSP** needs ffmpeg in the image, which is not there today. HA and Frigate cameras work
   without it.

## 12. Measured (0.16.46, 2026-11-29)

The deployed router, the den avatar (qwen3.8-flash-next, Kokoro), the test box with "as speech"
and dry run (Sothoth TTS says the text, the turn starts from that audio; no HA call is made).
Times are from the end of the audio.

| Turn | STT | first text | first audio | total |
|---|---|---|---|---|
| "turn on the lights" (fast path) | 120 ms | 122 ms | **326 ms** | 326 ms |
| "is anything playing in the den?" (model) | 162 ms | 278 ms | **868 ms** | 868 ms |
| "tell me a short fact about octopuses" (model) | 197 ms | 317 ms | **883 ms** | 883 ms |
| "what is on in here right now?" (model, a cold prompt) | 176 ms | 1326 ms | 1918 ms | 1918 ms |
| "what is the temperature in the kitchen?" (one `ha_state` call) | 801 ms | 1968 ms | 2486 ms | 3217 ms |
| "look at the camera…" (`look`, typed) | – | 2950 ms | 3397 ms | 4205 ms |

- **STT is the choice that matters most.** With `stt.model = auto`, Sothoth picked
  faster-whisper on the CPU: 0.8–1.1 s for each turn. `whisper-small-en-acft` on a GPU takes
  0.12–0.2 s once it is up, but its first request started it cold (14 s). An avatar should name a
  GPU STT model that stands.
- With the text typed, the model path's first audio was 484 ms (first text 111 ms).
- A first turn after a change to the room's state is slower (1.3 s to the first token) because the
  prompt cache misses on the changed state block.
- `look` costs about 2.5 s (the HA camera proxy and qwen3.8-flash-next's vision), which is why
  vision is only on demand.

HA's own pipeline (its STT and TTS entities) is not in these numbers. Its debug view shows them
once the hookup is made.

### 12.1 Streamed replies, measured (0.16.54, 2026-11-29 evening, no speaker involved)

- **HA's pipeline already streams.** On the "Den Avatar" pipeline (text in, the agent streamed
  into `tts.piper`, a Wyoming TTS that supports streaming synthesis):
  - `stream_response` is true, and TTS streaming starts 0.37–0.63 s after the text goes in;
  - first audio arrives 1.5–2.9 s after the text, median about 1.8 s;
  - the TTS voice's first chunk takes most of that time (about 1.1–1.3 s).
- **Device stream** (`listen.rs`, a simulated device streaming in real time):
  - STT takes 135–200 ms after the VAD cut;
  - first audio arrived 2.0–2.2 s after the cut, on the model path. The brain model was slow
    that evening (first text 1.5–3.8 s, against 0.6–0.9 s at 15:00).
  - The stream's own cost is the VAD's 700 ms end-of-speech hangover plus STT; the rest is the
    brain and Kokoro.

## 13. Presence and proactive speech

`crates/orca-avatars/src/presence.rs` works out where people are and speaks to them there.

- **Rooms:** each HA area has presence sensors and a speaker.
  - The sensors are its occupancy or presence binary sensors. Motion sensors count only where
    there is nothing better. Frigate's cat, dog, car and "all" sensors never count.
  - The speaker is the area's avatar, else a speaker in the area (Sonos first).
  - Each room can be overridden in the settings (`presence`). A speaker of `"none"` means
    never speak there.
  - `GET /admin/api/avatars/presence` lists the rooms and the Avatars tab shows them.
- **The room the user is in:** every occupied room that has a speaker
  (`presenceMultiple: "all"`), or only the most recently occupied one (`"latest"`). When no
  room is occupied, the avatar's own room is used.
- **Trigger webhook:** `room` is `"occupied"`, `"own"` or an area. With `dryRun` the trigger
  works everything out, audits it (`proactive.dry`, with the text and the rooms) and says
  nothing.
- **Rules** (`proactive`) are watched router-side, so they need no HA automation. A rule names
  an entity and its `to`, `from`, `forSeconds`, `cooldownSeconds`, prompt, room and `look`
  camera. A `to` of `"*"` matches any change, which suits event entities such as a doorbell
  press.
- **Morning briefing** (`briefing`): runs once a day, the first time someone walks into a room
  with a speaker between `start` and `end` (local `timeZone`).
- **Defaults:** every rule and the briefing are off and in dry run until changed.
- **The briefing's facts:** the briefing is given two things.
  - The weather now and today's forecast (`briefing.weather`; `weather.get_forecasts`, which
    reads only).
  - The first three stories of today's news pipeline script (`briefing.newsDir`,
    `<dir>/<YYYY-MM-DD>/script.json`).
  - `POST /admin/api/avatars/briefing` runs it once, as a dry run unless `dryRun` is false.

## 14. Kokoro for HA's pipeline (a Wyoming port made by Sothoth)

`--wyoming speech=ADDR@MODEL@VOICES` (`crates/orca-router/src/media/wyoming_speech.rs`) is a
Wyoming TTS service whose voices are made by the router's own `/v1/audio/speech` with MODEL
(Kokoro).

- It supports streaming synthesis: each sentence is spoken as soon as it is complete, so HA's
  streamed agent replies start playing on the first sentence.
- The Den Avatar pipeline uses it, through a Wyoming entry in HA for the router's port.
