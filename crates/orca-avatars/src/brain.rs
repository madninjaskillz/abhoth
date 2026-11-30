//! One turn, from the end of speech to the first audio (AVATARS.md 6): a pending Ask is
//! answered first, then the fast path, then the fast model (streamed, sentence by sentence to
//! TTS), which may call tools or escalate to the bigger model after a short filler line.
//! Every step is timed.

use std::sync::Arc;
use std::time::Instant;

use orca_core::agent::tool_sets::ToolMode;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::Nyarlathotep;
use crate::chunk::Chunker;
use crate::fastpath::{self, Intent};
use crate::media::{self, Kind};
use crate::model::{Avatar, tool_mode};
use crate::policy::{self, Decision};
use crate::sothoth::Delta;
use crate::tools::{self, Outcome};

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// Home Assistant's Assist pipeline (the conversation agent).
    Assist,
    /// `POST /avatars/<id>/trigger`: an event, not a person speaking.
    Trigger { context: Value },
    /// `POST /avatars/<id>/converse`.
    Converse,
    /// The Avatars tab's test box.
    Test,
}

impl Source {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Assist => "assist",
            Self::Trigger { .. } => "trigger",
            Self::Converse => "converse",
            Self::Test => "test",
        }
    }
}

pub struct Turn {
    pub text: String,
    /// Earlier user/assistant messages of this conversation.
    pub history: Vec<Value>,
    pub source: Source,
    /// Make the audio here (sentence by sentence through Sothoth's TTS).
    pub speak: bool,
    /// Speech to transcribe first (WAV).
    pub audio: Option<Vec<u8>>,
    pub who: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Event {
    Transcript {
        text: String,
        ms: u64,
    },
    Path {
        path: String,
    },
    /// Spoken text as it comes: model tokens, fast-path replies, filler, questions.
    Text {
        text: String,
        kind: String,
    },
    Sentence {
        index: usize,
        text: String,
        ms: u64,
    },
    Tool {
        name: String,
        args: Value,
        result: String,
        ms: u64,
    },
    Escalate {
        model: String,
    },
    Audio {
        index: usize,
        ms: u64,
        bytes: usize,
        clip: String,
    },
    Done {
        text: String,
        timings: Value,
    },
    Error {
        message: String,
    },
}

const MAX_ROUNDS: usize = 4;

pub fn system_prompt(n: &Nyarlathotep, a: &Avatar, source: &Source) -> String {
    let view = n.ha().view();
    let room = view.area_name(&a.area);
    let rooms: Vec<String> = view.areas.values().cloned().collect();
    let now = chrono::Local::now().format("%A %-d %B %Y, %H:%M");
    let mut p = format!(
        "You are {name}, the voice assistant in the {room}. Your replies are spoken aloud: answer in one to three short sentences, plain words, no markdown, no lists, no emoji.\n\
         You control devices in the {room} directly; in other rooms the tool asks for a spoken yes first, and media can play in any room that is named. Locks, alarms and covers (except the {room}'s blinds and curtains) need a spoken yes, which the tool asks for.\n\
         Use the tools for anything about the home; do not guess states. When a question needs sight, use look.\n\
         It is {now}.\n\
         Rooms in the house: {rooms}.\n\
         The {room} now:\n{state}",
        name = a.name,
        room = room,
        now = now,
        rooms = rooms.join(", "),
        state = tools::room_summary(&view, &a.area, 40),
    );
    if !a.brain.instructions.trim().is_empty() {
        p.push_str("\n\n");
        p.push_str(a.brain.instructions.trim());
    }
    if let Source::Trigger { .. } = source {
        p.push_str("\n\nThe next message is an event from Home Assistant, not a person speaking. Say, briefly, what the people in the room should hear about it.");
    }
    p
}

/// What the fast path did, or `None` to let the model answer.
async fn fast(
    n: &Arc<Nyarlathotep>,
    a: &Avatar,
    set: &orca_core::config::ToolSetConfig,
    text: &str,
) -> Option<String> {
    let view = n.ha().view();
    let intent = fastpath::parse(text, &view, &a.area)?;
    let allowed = |t: &str| tool_mode(set, t) == ToolMode::Allow;
    match intent {
        Intent::Power {
            entities,
            on,
            label,
        } => {
            if !allowed("ha_control") {
                return None;
            }
            let svc = if on { "turn_on" } else { "turn_off" };
            for id in &entities {
                let e = view.entities.get(id)?;
                if policy::control(&view, &a.area, e, svc, ToolMode::Allow) != Decision::Allow {
                    return None;
                }
            }
            let mut by_domain: Vec<(String, Vec<String>)> = Vec::new();
            for id in entities {
                let d = id.split('.').next().unwrap_or("").to_string();
                match by_domain.iter_mut().find(|(x, _)| *x == d) {
                    Some((_, v)) => v.push(id),
                    None => by_domain.push((d, vec![id])),
                }
            }
            let mut said = String::new();
            for (d, ids) in by_domain {
                let r = tools::call(n, a, &d, svc, json!({"entity_id": ids})).await;
                if r != "Done." {
                    said = r;
                }
            }
            Some(if said.is_empty() {
                format!("{label} {}.", if on { "on" } else { "off" })
            } else {
                said
            })
        }
        Intent::Brightness {
            entities,
            pct,
            label,
        } => {
            if !allowed("ha_control") {
                return None;
            }
            for id in &entities {
                let e = view.entities.get(id)?;
                if policy::control(&view, &a.area, e, "turn_on", ToolMode::Allow) != Decision::Allow
                {
                    return None;
                }
            }
            let r = tools::call(
                n,
                a,
                "light",
                "turn_on",
                json!({"entity_id": entities, "brightness_pct": pct}),
            )
            .await;
            Some(if r == "Done." {
                format!("{label} at {pct} percent.")
            } else {
                r
            })
        }
        Intent::Volume { set: level, step } => {
            if !allowed("media_control") {
                return None;
            }
            let target = playing_or_routed(n, a)?;
            let (svc, data, say) = match level {
                Some(l) => (
                    "volume_set",
                    json!({"entity_id": target, "volume_level": f64::from(l) / 100.0}),
                    format!("Volume {l}."),
                ),
                None if step > 0 => (
                    "volume_up",
                    json!({"entity_id": target}),
                    "Turning it up.".into(),
                ),
                None => (
                    "volume_down",
                    json!({"entity_id": target}),
                    "Turning it down.".into(),
                ),
            };
            let r = tools::call(n, a, "media_player", svc, data).await;
            Some(if r == "Done." { say } else { r })
        }
        Intent::Media { service } => {
            if !allowed("media_control") {
                return None;
            }
            let target = playing_or_routed(n, a)?;
            let r = tools::call(n, a, "media_player", service, json!({"entity_id": target})).await;
            let say = match service {
                "media_pause" => "Paused.",
                "media_play" => "Resuming.",
                "media_stop" => "Stopped.",
                "media_next_track" => "Skipping.",
                _ => "Going back.",
            };
            Some(if r == "Done." { say.into() } else { r })
        }
        Intent::Timer { seconds, label } => {
            if !allowed("timer_set") {
                return None;
            }
            if !a.dry_run {
                n.start_timer(&a.id, seconds, &label);
            }
            n.store.audit(
                "avatar",
                &a.id,
                "timer.set",
                json!({"seconds": seconds, "label": label, "path": "fast"}),
            );
            Some(format!("Timer set for {}.", tools::say_duration(seconds)))
        }
        Intent::CancelTimers => {
            if !allowed("timer_cancel") {
                return None;
            }
            let c = n.cancel_timers(&a.id);
            Some(match c {
                0 => "There are no timers.".into(),
                1 => "Timer cancelled.".into(),
                c => format!("{c} timers cancelled."),
            })
        }
    }
}

fn playing_or_routed(n: &Arc<Nyarlathotep>, a: &Avatar) -> Option<String> {
    let view = n.ha().view();
    view.in_area(&a.area)
        .find(|e| {
            e.domain == "media_player"
                && e.state == "playing"
                && !a.media.ignore.contains(&e.entity_id)
        })
        .map(|e| e.entity_id.clone())
        .or_else(|| {
            media::route(&view, a, Kind::Music, None)
                .ok()
                .map(|t| t.entity_id)
        })
}

/// Speaks sentences in order through Sothoth's TTS while the model keeps writing.
struct Speaker {
    tx: Option<mpsc::Sender<(usize, String)>>,
    task: Option<tokio::task::JoinHandle<Option<u64>>>,
    next: usize,
}

impl Speaker {
    fn new(
        n: &Arc<Nyarlathotep>,
        a: &Avatar,
        t0: Instant,
        events: mpsc::Sender<Event>,
        on: bool,
    ) -> Self {
        if !on {
            return Self {
                tx: None,
                task: None,
                next: 0,
            };
        }
        let (tx, mut rx) = mpsc::channel::<(usize, String)>(32);
        let n = n.clone();
        let (model, voice) = (a.tts.model.clone(), a.tts.voice.clone());
        let task = tokio::spawn(async move {
            let mut first = None;
            while let Some((i, s)) = rx.recv().await {
                match n.sothoth().speech(&model, &voice, &s).await {
                    Ok(wav) => {
                        let ms = t0.elapsed().as_millis() as u64;
                        first.get_or_insert(ms);
                        let bytes = wav.len();
                        let clip = n.put_clip(wav);
                        let _ = events
                            .send(Event::Audio {
                                index: i,
                                ms,
                                bytes,
                                clip,
                            })
                            .await;
                    }
                    Err(e) => {
                        let _ = events
                            .send(Event::Error {
                                message: format!("TTS: {e}"),
                            })
                            .await;
                    }
                }
            }
            first
        });
        Self {
            tx: Some(tx),
            task: Some(task),
            next: 0,
        }
    }

    async fn say(&mut self, s: String) {
        if let Some(tx) = &self.tx {
            let _ = tx.send((self.next, s)).await;
        }
        self.next += 1;
    }

    async fn finish(mut self) -> Option<u64> {
        self.tx.take();
        match self.task.take() {
            Some(t) => t.await.ok().flatten(),
            None => None,
        }
    }
}

struct Out {
    events: mpsc::Sender<Event>,
    t0: Instant,
    chunker: Chunker,
    speaker: Speaker,
    sentences: usize,
    first_text: Option<u64>,
    first_sentence: Option<u64>,
    text: String,
}

impl Out {
    fn ms(&self) -> u64 {
        self.t0.elapsed().as_millis() as u64
    }

    async fn text(&mut self, t: &str, kind: &str) {
        if t.is_empty() {
            return;
        }
        if self.first_text.is_none() {
            self.first_text = Some(self.ms());
        }
        // a new round of the model starts a sentence straight after the last one ("…for you."
        // then "Only…"): keep them apart
        let t = &spaced(&self.text, t);
        self.text.push_str(t);
        let _ = self
            .events
            .send(Event::Text {
                text: t.to_string(),
                kind: kind.into(),
            })
            .await;
        for s in self.chunker.push(t) {
            self.sentence(s).await;
        }
    }

    /// A whole line (fast path, filler, question): ends its own sentence.
    async fn line(&mut self, t: &str, kind: &str) {
        let t = if self.text.is_empty() || self.text.ends_with(' ') {
            t.to_string()
        } else {
            format!(" {t}")
        };
        self.text(&t, kind).await;
        if let Some(s) = self.chunker.finish() {
            self.sentence(s).await;
        }
    }

    async fn sentence(&mut self, s: String) {
        let ms = self.ms();
        if self.first_sentence.is_none() {
            self.first_sentence = Some(ms);
        }
        let _ = self
            .events
            .send(Event::Sentence {
                index: self.sentences,
                text: s.clone(),
                ms,
            })
            .await;
        self.sentences += 1;
        self.speaker.say(s).await;
    }
}

/// Run one turn; events go to `events` as they happen; the last is `Done`.
pub async fn run(n: Arc<Nyarlathotep>, a: Avatar, mut turn: Turn, events: mpsc::Sender<Event>) {
    let t0 = Instant::now();
    let settings = n.store.settings();
    let set = n.find_set(&a.brain.tool_set);
    let mut stt_ms = None;
    if let Some(wav) = turn.audio.take() {
        match n
            .sothoth()
            .transcribe(&a.stt.model, &a.stt.language, &wav)
            .await
        {
            Ok(t) => {
                let ms = t0.elapsed().as_millis() as u64;
                stt_ms = Some(ms);
                let _ = events
                    .send(Event::Transcript {
                        text: t.clone(),
                        ms,
                    })
                    .await;
                turn.text = t;
            }
            Err(e) => {
                let _ = events.send(Event::Error { message: e }).await;
            }
        }
    }
    let mut out = Out {
        events: events.clone(),
        t0,
        chunker: Chunker::default(),
        speaker: Speaker::new(&n, &a, t0, events.clone(), turn.speak),
        sentences: 0,
        first_text: None,
        first_sentence: None,
        text: String::new(),
    };
    let text = turn.text.trim().to_string();
    let mut path = "model";
    let mut models: Vec<String> = Vec::new();
    let mut tool_names: Vec<String> = Vec::new();
    let mut error: Option<String> = None;

    if text.is_empty() {
        path = "empty";
        out.line("Sorry, I didn't catch that.", "fast").await;
    } else if n.has_pending(&a.id) && policy::is_yes(&text) {
        path = "confirm";
        let p = n.take_pending(&a.id).expect("checked");
        let r = tools::call(&n, &a, &p.domain, &p.service, p.data).await;
        out.line(if r == "Done." { "Done." } else { &r }, "fast")
            .await;
    } else if n.has_pending(&a.id) && policy::is_no(&text) {
        path = "confirm";
        n.take_pending(&a.id);
        out.line("Okay, I won't.", "fast").await;
    } else {
        // a new question drops a pending one
        n.take_pending(&a.id);
        let fast_reply = if a.brain.fast_path && !matches!(turn.source, Source::Trigger { .. }) {
            fast(&n, &a, &set, &text).await
        } else {
            None
        };
        if let Some(r) = fast_reply {
            path = "fast";
            let _ = events
                .send(Event::Path {
                    path: "fast".into(),
                })
                .await;
            out.line(&r, "fast").await;
        } else {
            let _ = events
                .send(Event::Path {
                    path: "model".into(),
                })
                .await;
            let mut base =
                vec![json!({"role": "system", "content": system_prompt(&n, &a, &turn.source)})];
            base.extend(turn.history.iter().cloned());
            let user = match &turn.source {
                Source::Trigger { context } if !context.is_null() => {
                    format!("Event: {text}\nDetails: {context}")
                }
                Source::Trigger { .. } => format!("Event: {text}"),
                _ => text.clone(),
            };
            base.push(json!({"role": "user", "content": user}));
            let mut msgs = base.clone();
            let mut model = a.brain.model.clone();
            let mut schemas = tools::schemas(&set, &a);
            models.push(model.clone());
            let mut rounds = 0;
            'turn: loop {
                rounds += 1;
                let mut rx = n.sothoth().chat(&model, &msgs, &schemas, 400).await;
                let mut said = String::new();
                let mut calls = Vec::new();
                while let Some(d) = rx.recv().await {
                    match d {
                        Delta::Text(t) => {
                            said.push_str(&t);
                            out.text(&t, "model").await;
                        }
                        Delta::Tools(c) => calls = c,
                        Delta::Error(e) => {
                            error = Some(e.clone());
                            let _ = events.send(Event::Error { message: e }).await;
                            out.line("Sorry, I can't think right now.", "error").await;
                            break 'turn;
                        }
                    }
                }
                if calls.is_empty() || rounds > MAX_ROUNDS {
                    break;
                }
                msgs.push(json!({"role": "assistant", "content": said,
                    "tool_calls": calls.iter().map(|c| json!({"id": c.id, "type": "function",
                        "function": {"name": c.name, "arguments": c.arguments}})).collect::<Vec<_>>()}));
                for c in calls {
                    let args: Value = serde_json::from_str(&c.arguments).unwrap_or(json!({}));
                    let t = Instant::now();
                    tool_names.push(c.name.clone());
                    let o = tools::run(&n, &a, &set, &c.name, &args).await;
                    let result = match &o {
                        Outcome::Result(r) => r.clone(),
                        Outcome::Ask(q) => format!("asked: {q}"),
                        Outcome::Escalate => format!("escalated to {}", a.brain.big_model),
                    };
                    let _ = events
                        .send(Event::Tool {
                            name: c.name.clone(),
                            args: args.clone(),
                            result: result.clone(),
                            ms: t.elapsed().as_millis() as u64,
                        })
                        .await;
                    match o {
                        Outcome::Result(r) => {
                            msgs.push(json!({"role": "tool", "tool_call_id": c.id, "content": r}))
                        }
                        Outcome::Ask(q) => {
                            path = "ask";
                            out.line(&q, "ask").await;
                            break 'turn;
                        }
                        Outcome::Escalate => {
                            let filler = if a.brain.filler.trim().is_empty() {
                                "One moment."
                            } else {
                                a.brain.filler.trim()
                            };
                            out.line(filler, "filler").await;
                            model = a.brain.big_model.clone();
                            models.push(model.clone());
                            schemas.retain(|s| s["function"]["name"] != "escalate");
                            let _ = events
                                .send(Event::Escalate {
                                    model: model.clone(),
                                })
                                .await;
                            msgs = base.clone();
                            continue 'turn;
                        }
                    }
                }
            }
            if let Some(s) = out.chunker.finish() {
                out.sentence(s).await;
            }
        }
    }
    let first_text = out.first_text;
    let first_sentence = out.first_sentence;
    let spoken = out.text.trim().to_string();
    let first_audio = out.speaker.finish().await;
    let timings = json!({
        "at": crate::store::now(),
        "source": turn.source.as_str(),
        "path": path,
        "models": models,
        "tools": tool_names,
        "sttMs": stt_ms,
        "firstTextMs": first_text,
        "firstSentenceMs": first_sentence,
        "firstAudioMs": first_audio,
        "totalMs": t0.elapsed().as_millis() as u64,
    });
    let mut detail = timings.clone();
    if settings.keeps_text() {
        detail["heard"] = json!(text);
        detail["said"] = json!(spoken);
    }
    if let Some(e) = &error {
        detail["error"] = json!(e);
    }
    n.store.audit(&turn.who, &a.id, "turn", detail);
    n.note_turn(&a.id, timings.clone());
    let _ = events
        .send(Event::Done {
            text: spoken,
            timings,
        })
        .await;
}

/// Run a turn and wait for its spoken text and timings.
pub async fn run_to_end(
    n: Arc<Nyarlathotep>,
    a: Avatar,
    turn: Turn,
) -> (String, Value, Vec<Event>) {
    let (tx, mut rx) = mpsc::channel(512);
    tokio::spawn(run(n, a, turn, tx));
    let mut all = Vec::new();
    let (mut text, mut timings) = (String::new(), Value::Null);
    while let Some(e) = rx.recv().await {
        if let Event::Done {
            text: t,
            timings: tm,
        } = &e
        {
            text = t.clone();
            timings = tm.clone();
        }
        all.push(e);
    }
    (text, timings, all)
}

/// `next` as it joins `so_far`: a new sentence straight after a finished one gets its space.
fn spaced(so_far: &str, next: &str) -> String {
    if so_far.ends_with(['.', '!', '?']) && next.starts_with(char::is_uppercase) {
        format!(" {next}")
    } else {
        next.to_string()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sentences_from_two_rounds_are_spaced() {
        let mut s = String::new();
        for t in [
            "Done",
            ", the lights",
            " are on.",
            "Anything",
            " else?",
            "No",
            ".",
        ] {
            s.push_str(&super::spaced(&s, t));
        }
        assert_eq!(s, "Done, the lights are on. Anything else? No.");
        assert_eq!(super::spaced("It is 3.", "5 degrees"), "5 degrees");
    }
}
