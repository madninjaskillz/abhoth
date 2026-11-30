//! Phase 2 listening (AVATARS.md 10): a thin client (the custom Voice PE firmware, or anything
//! else that streams) holds a WebSocket at `GET /avatars/<id>/stream` and sends its microphone
//! as 16 kHz mono s16le binary frames. Here the stream is cut into utterances (an energy VAD),
//! each one is transcribed through Sothoth, and only an **addressed** one becomes a turn: the
//! avatar's name or an alias anywhere in the sentence, or the follow-up window after it last
//! spoke, or `listening.always`. Anything else is dropped in memory: not logged, not audited,
//! not kept. The reply goes back on the same socket, sentence by sentence as Sothoth's TTS makes
//! it, so the first sentence plays while the rest is still being written.
//!
//! Device → server: binary PCM; text `{"type":"hello","rate":16000,"muted":false}`,
//! `{"type":"mute","muted":true}` (the hardware switch: nothing is processed while muted),
//! `{"type":"stop"}` (the button, or barge-in: the reply stops).
//! Server → device: `{"type":"state","state":"idle|listening|thinking|speaking|followup|muted"}`
//! (the LED ring), `{"type":"audio-start","rate":24000,"width":2,"channels":1}`, binary PCM,
//! `{"type":"audio-end"}`, and `{"type":"turn","timings":{…}}` after each answered turn.
//! Auth: `Authorization: Bearer nya_…` (the avatar's key), or `?key=nya_…` for clients that
//! cannot set headers.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::FromRequestParts;
use axum::extract::Request;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, Method};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::Nyarlathotep;
use crate::brain::{self, Event, Source, Turn};
use crate::model::Avatar;

/// Samples per VAD frame (20 ms at 16 kHz).
const FRAME: usize = 320;
const RATE: u32 = 16000;

/// The avatar id when this is a stream path (`GET /avatars/<id>/stream`).
pub fn stream_id<'a>(method: &Method, path: &'a str) -> Option<&'a str> {
    if method != Method::GET {
        return None;
    }
    let rest = path.strip_prefix("/avatars/")?;
    let (id, tail) = rest.split_once('/')?;
    (tail == "stream" && crate::model::valid_id(id)).then_some(id)
}

fn key_of(headers: &HeaderMap, query: Option<&str>) -> Option<String> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .map(|s| s.trim().to_string())
        .or_else(|| {
            query?
                .split('&')
                .find_map(|kv| kv.strip_prefix("key="))
                .map(|k| k.to_string())
        })
}

/// Upgrade to the stream (before any body is read). 401 without the avatar's key.
pub async fn upgrade(n: Arc<Nyarlathotep>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    let Some(id) = stream_id(req.method(), &path).map(str::to_string) else {
        return (axum::http::StatusCode::NOT_FOUND, "no such path").into_response();
    };
    let key = key_of(req.headers(), req.uri().query());
    let Some(a) = n.store.get(&id) else {
        return (axum::http::StatusCode::NOT_FOUND, "no such avatar").into_response();
    };
    if !key.is_some_and(|k| n.store.check_key(&id, &k)) {
        return (
            axum::http::StatusCode::UNAUTHORIZED,
            "this avatar's key is needed",
        )
            .into_response();
    }
    if !a.enabled {
        return (
            axum::http::StatusCode::CONFLICT,
            "this avatar is switched off",
        )
            .into_response();
    }
    let (mut parts, _) = req.into_parts();
    let up = match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        Ok(u) => u,
        Err(e) => return e.into_response(),
    };
    up.max_message_size(1 << 20)
        .on_upgrade(move |socket| session(n, id, socket))
}

/// An energy VAD: an adaptive noise floor, speech after 60 ms above it, an utterance ends after
/// `end_ms` below it (or at `max_ms`). Keeps 300 ms before the start so the first word is whole.
pub struct Vad {
    noise: f32,
    above: u32,
    in_speech: bool,
    silence_ms: u32,
    speech_ms: u32,
    pre: std::collections::VecDeque<i16>,
    buf: Vec<i16>,
    pending: Vec<i16>,
    pub end_ms: u32,
    pub max_ms: u32,
    pub min_ms: u32,
}

impl Default for Vad {
    fn default() -> Self {
        Self {
            noise: 200.0,
            above: 0,
            in_speech: false,
            silence_ms: 0,
            speech_ms: 0,
            pre: std::collections::VecDeque::new(),
            buf: Vec::new(),
            pending: Vec::new(),
            end_ms: 700,
            max_ms: 15_000,
            min_ms: 250,
        }
    }
}

impl Vad {
    /// Feed samples; returns finished utterances (PCM).
    pub fn push(&mut self, samples: &[i16]) -> Vec<Vec<i16>> {
        let mut out = Vec::new();
        self.pending.extend_from_slice(samples);
        while self.pending.len() >= FRAME {
            let f: Vec<i16> = self.pending.drain(..FRAME).collect();
            let rms =
                (f.iter().map(|&s| (s as f32) * (s as f32)).sum::<f32>() / FRAME as f32).sqrt();
            let thr = (self.noise * 3.0).max(300.0);
            let loud = rms > thr;
            if !self.in_speech {
                self.pre.extend(f.iter().copied());
                while self.pre.len() > FRAME * 15 {
                    self.pre.pop_front();
                }
                if loud {
                    self.above += 1;
                    if self.above >= 3 {
                        self.in_speech = true;
                        self.buf = self.pre.drain(..).collect();
                        self.speech_ms = 60;
                        self.silence_ms = 0;
                    }
                } else {
                    self.above = 0;
                    self.noise = self.noise * 0.95 + rms * 0.05;
                }
                continue;
            }
            self.buf.extend_from_slice(&f);
            self.speech_ms += 20;
            if loud {
                self.silence_ms = 0;
            } else {
                self.silence_ms += 20;
            }
            if self.silence_ms >= self.end_ms || self.speech_ms >= self.max_ms {
                let u = std::mem::take(&mut self.buf);
                if self.speech_ms.saturating_sub(self.silence_ms) >= self.min_ms {
                    out.push(u);
                }
                self.in_speech = false;
                self.above = 0;
                self.speech_ms = 0;
                self.silence_ms = 0;
            }
        }
        out
    }

    pub fn reset(&mut self) {
        *self = Self {
            noise: self.noise,
            end_ms: self.end_ms,
            max_ms: self.max_ms,
            min_ms: self.min_ms,
            ..Default::default()
        };
    }

    pub fn in_speech(&self) -> bool {
        self.in_speech
    }
}

/// A WAV of 16 kHz mono s16le samples.
pub fn wav16(samples: &[i16]) -> Vec<u8> {
    let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut w = Vec::with_capacity(44 + data.len());
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&RATE.to_le_bytes());
    w.extend_from_slice(&(RATE * 2).to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(data.len() as u32).to_le_bytes());
    w.extend_from_slice(&data);
    w
}

/// (rate, channels, width, PCM) of a WAV (its `fmt ` and `data` chunks).
/// `wav` with `ms` of silence in front (the same format); unchanged when it cannot be read.
pub fn with_lead_in(wav: Vec<u8>, ms: u32) -> Vec<u8> {
    if ms == 0 {
        return wav;
    }
    let Some((rate, ch, width, pcm)) = parse_wav(&wav) else {
        return wav;
    };
    let frame = ch as usize * width as usize;
    let pad = (rate as usize * ms as usize / 1000) * frame;
    let mut data = vec![0u8; pad];
    data.extend_from_slice(pcm);
    let mut w = Vec::with_capacity(44 + data.len());
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&ch.to_le_bytes());
    w.extend_from_slice(&rate.to_le_bytes());
    w.extend_from_slice(&(rate * frame as u32).to_le_bytes());
    w.extend_from_slice(&(frame as u16).to_le_bytes());
    w.extend_from_slice(&(width * 8).to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(data.len() as u32).to_le_bytes());
    w.extend_from_slice(&data);
    w
}

pub fn parse_wav(w: &[u8]) -> Option<(u32, u16, u16, &[u8])> {
    if w.len() < 12 || &w[0..4] != b"RIFF" || &w[8..12] != b"WAVE" {
        return None;
    }
    let mut i = 12;
    let mut fmt = None;
    while i + 8 <= w.len() {
        let id = &w[i..i + 4];
        let len = u32::from_le_bytes(w[i + 4..i + 8].try_into().ok()?) as usize;
        let body = i + 8;
        if id == b"fmt " && body + 16 <= w.len() {
            let ch = u16::from_le_bytes([w[body + 2], w[body + 3]]);
            let rate = u32::from_le_bytes(w[body + 4..body + 8].try_into().ok()?);
            let bits = u16::from_le_bytes([w[body + 14], w[body + 15]]);
            fmt = Some((rate, ch, bits / 8));
        } else if id == b"data" {
            let (rate, ch, width) = fmt?;
            // a streamed WAV may give 0 or 0xFFFFFFFF: take the rest
            let end = if len == 0 || body + len > w.len() {
                w.len()
            } else {
                body + len
            };
            return Some((rate, ch, width, &w[body..end]));
        }
        i = body + len + (len & 1);
    }
    None
}

/// The same word, or (for names of 5 letters or more) one letter dropped or added, as STT
/// does with names ("Javis" for "Jarvis"). Never a changed letter: "Travis" is someone else.
fn near(heard: &str, name: &str) -> bool {
    if heard == name {
        return true;
    }
    let (h, n): (Vec<char>, Vec<char>) = (heard.chars().collect(), name.chars().collect());
    if n.len() < 5 || h.len().abs_diff(n.len()) != 1 {
        return false;
    }
    let (long, short) = if h.len() > n.len() {
        (&h, &n)
    } else {
        (&n, &h)
    };
    (0..long.len()).any(|skip| {
        long.iter()
            .enumerate()
            .filter(|(i, _)| *i != skip)
            .map(|(_, c)| c)
            .eq(short.iter())
    })
}

/// Is the avatar addressed? `Some(text without its name)` when the name or an alias is in the
/// sentence (anywhere), or when `open` (the follow-up window, or always-listening).
pub fn addressed(text: &str, a: &Avatar, open: bool) -> Option<String> {
    let words: Vec<String> = crate::ha::norm(text)
        .split_whitespace()
        .map(str::to_string)
        .collect();
    if words.is_empty() {
        return None;
    }
    let mut names: Vec<Vec<String>> = std::iter::once(a.name.as_str())
        .chain(a.aliases.iter().map(String::as_str))
        .map(|n| {
            crate::ha::norm(n)
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .filter(|n: &Vec<String>| !n.is_empty())
        .collect();
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    for name in &names {
        if let Some(at) = words
            .windows(name.len())
            .position(|w| w.iter().zip(name).all(|(a, b)| near(a, b)))
        {
            let mut rest: Vec<String> = words[..at].to_vec();
            rest.extend_from_slice(&words[at + name.len()..]);
            // "hey jarvis, ..." / "ok jarvis ..."
            while rest
                .first()
                .is_some_and(|w| ["hey", "ok", "okay", "hi", "oi"].contains(&w.as_str()))
                && at == 1
            {
                rest.remove(0);
            }
            let s = rest.join(" ");
            return Some(if s.is_empty() { "yes?".into() } else { s });
        }
    }
    open.then(|| words.join(" "))
}

async fn send(tx: &mpsc::Sender<Message>, v: Value) {
    let _ = tx.send(Message::Text(v.to_string().into())).await;
}

async fn state(tx: &mpsc::Sender<Message>, s: &str) {
    send(tx, json!({"type": "state", "state": s})).await;
}

async fn session(n: Arc<Nyarlathotep>, id: String, socket: WebSocket) {
    use futures_util::{SinkExt, StreamExt};
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::channel::<Message>(256);
    let writer = tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            if sink.send(m).await.is_err() {
                break;
            }
        }
    });
    let mut vad = Vad::default();
    let mut muted = false;
    let mut follow_until: Option<Instant> = None;
    // the device is still playing the reply: its own voice must not be heard as a question
    let mut deaf_until: Option<Instant> = None;
    let mut busy: Option<tokio::task::JoinHandle<Option<Duration>>> = None;
    let mut history: Vec<Value> = Vec::new();
    let (done_tx, mut done_rx) = mpsc::channel::<(Option<Duration>, Vec<Value>)>(4);
    n.store.audit("device", &id, "stream.connect", json!({}));
    state(&tx, "idle").await;
    loop {
        tokio::select! {
            m = stream.next() => {
                let Some(Ok(m)) = m else { break };
                match m {
                    Message::Binary(b) => {
                        if muted || busy.is_some() || deaf_until.is_some_and(|t| Instant::now() < t) {
                            continue;
                        }
                        // its own voice is playing in the room (an announcement, a reply's tail)
                        if n.echo.is_playing(&id) {
                            if vad.in_speech() {
                                vad.reset();
                            }
                            continue;
                        }
                        let samples: Vec<i16> = b.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c)).collect();
                        let was = vad.in_speech();
                        let utts = vad.push(&samples);
                        if !was && vad.in_speech() {
                            state(&tx, "listening").await;
                        }
                        // one at a time: the mic is not heard while a turn runs (no echo of the reply)
                        if let Some(u) = utts.into_iter().next()
                            && let Some(a) = n.store.get(&id)
                        {
                            let open = a.listening.always || follow_until.is_some_and(|t| Instant::now() < t);
                            let end = Instant::now();
                            let txc = tx.clone();
                            let nc = n.clone();
                            let hist = history.clone();
                            let dtx = done_tx.clone();
                            busy = Some(tokio::spawn(async move {
                                let r = utterance(nc, a, u, open, end, hist, &txc).await;
                                let _ = dtx.send(r.clone()).await;
                                r.0
                            }));
                        }
                    }
                    Message::Text(t) => {
                        let v: Value = serde_json::from_str(&t).unwrap_or_default();
                        match v["type"].as_str().unwrap_or("") {
                            "hello" => {
                                muted = v["muted"].as_bool().unwrap_or(false);
                                state(&tx, if muted { "muted" } else { "idle" }).await;
                            }
                            "mute" => {
                                muted = v["muted"].as_bool().unwrap_or(true);
                                vad.reset();
                                if muted {
                                    if let Some(h) = busy.take() { h.abort(); }
                                    follow_until = None;
                                }
                                state(&tx, if muted { "muted" } else { "idle" }).await;
                            }
                            "stop" => {
                                if let Some(h) = busy.take() {
                                    h.abort();
                                    send(&tx, json!({"type": "audio-end"})).await;
                                }
                                deaf_until = None;
                                follow_until = None;
                                vad.reset();
                                state(&tx, if muted { "muted" } else { "idle" }).await;
                            }
                            _ => {}
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            d = done_rx.recv() => {
                let Some((spoke, new_hist)) = d else { continue };
                busy = None;
                vad.reset();
                if let Some(audio) = spoke {
                    let a = n.store.get(&id);
                    let secs = a.as_ref().map_or(10, |a| a.listening.follow_up_seconds);
                    let quiet = Instant::now() + audio + crate::echo::PLAYBACK_TAIL;
                    n.echo.playing_until(&id, Instant::now() + audio);
                    deaf_until = Some(quiet);
                    follow_until = Some(quiet + Duration::from_secs(u64::from(secs)));
                    if !new_hist.is_empty() {
                        history = new_hist;
                        if history.len() > 12 {
                            history.drain(..history.len() - 12);
                        }
                    }
                    // the ring shows "speaking" until the device has played it all
                    let txf = tx.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep_until(quiet.into()).await;
                        state(&txf, "followup").await;
                    });
                } else {
                    let open = follow_until.is_some_and(|t| Instant::now() < t);
                    state(&tx, if muted { "muted" } else if open { "followup" } else { "idle" }).await;
                }
            }
        }
    }
    if let Some(h) = busy.take() {
        h.abort();
    }
    drop(tx);
    let _ = writer.await;
    n.store.audit("device", &id, "stream.disconnect", json!({}));
}

/// One utterance: STT, the address check, and (when addressed) the turn with its reply streamed
/// back. Returns how much of the reply the device has still to play (None: nothing was said) and the history.
async fn utterance(
    n: Arc<Nyarlathotep>,
    a: Avatar,
    pcm: Vec<i16>,
    open: bool,
    speech_end: Instant,
    mut history: Vec<Value>,
    tx: &mpsc::Sender<Message>,
) -> (Option<Duration>, Vec<Value>) {
    let wav = wav16(&pcm);
    drop(pcm);
    let model = if a.stt.model.trim().is_empty() {
        "auto"
    } else {
        a.stt.model.trim()
    };
    let text = match n.sothoth().transcribe(model, &a.stt.language, &wav).await {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!("avatar {}: stream STT: {e}", a.id);
            return (None, history);
        }
    };
    drop(wav);
    let stt_ms = speech_end.elapsed().as_millis() as u64;
    // its own voice (what it said in the last 15 s), even when that has its name in it: dropped,
    // unlogged, before the name check
    if n.echo.is_echo(&a.id, &text) {
        return (None, history);
    }
    // not addressed: dropped here, unlogged (the text goes out of scope with nothing kept)
    let Some(said) = addressed(&text, &a, open) else {
        return (None, history);
    };
    // not called by name: a lone filler word is noise or an echo tail, not a question
    if addressed(&text, &a, false).is_none() && crate::echo::is_filler(&text) {
        return (None, history);
    }
    state(tx, "thinking").await;
    let (etx, mut erx) = mpsc::channel::<Event>(256);
    let turn = Turn {
        text: said.clone(),
        history: history.clone(),
        source: Source::Assist,
        speak: true,
        audio: None,
        who: "device stream".into(),
    };
    tokio::spawn(brain::run(n.clone(), a.clone(), turn, etx));
    let mut started = false;
    let mut first_audio_ms = None;
    let mut first_at: Option<Instant> = None;
    let mut audio = Duration::ZERO;
    let mut reply = String::new();
    let mut timings = Value::Null;
    while let Some(ev) = erx.recv().await {
        match ev {
            Event::Audio { clip, .. } => {
                let Some(w) = n.clip(&clip) else { continue };
                let Some((rate, ch, width, pcm)) = parse_wav(&w) else {
                    continue;
                };
                let per_sec = (rate as usize) * (ch as usize) * (width as usize);
                if !started {
                    started = true;
                    state(tx, "speaking").await;
                    send(tx, json!({"type": "audio-start", "rate": rate, "width": width, "channels": ch})).await;
                    first_audio_ms = Some(speech_end.elapsed().as_millis() as u64);
                    first_at = Some(Instant::now());
                    // the lead-in: silence for a speaker that wakes late (the mic gate covers it,
                    // it counts in `audio`)
                    let lead = a.audio.lead_in_ms.min(2000) as usize;
                    let pad = (per_sec / ch.max(1) as usize / width.max(1) as usize) * lead / 1000
                        * ch as usize
                        * width as usize;
                    if pad > 0 {
                        audio += Duration::from_millis(lead as u64);
                        for c in vec![0u8; pad].chunks(2048) {
                            if tx.send(Message::Binary(c.to_vec().into())).await.is_err() {
                                return (None, history);
                            }
                        }
                    }
                }
                if per_sec > 0 {
                    audio += Duration::from_secs_f64(pcm.len() as f64 / per_sec as f64);
                }
                for c in pcm.chunks(2048) {
                    if tx.send(Message::Binary(c.to_vec().into())).await.is_err() {
                        return (None, history);
                    }
                }
            }
            Event::Done { text, timings: t } => {
                reply = text;
                timings = t;
            }
            _ => {}
        }
    }
    if started {
        send(tx, json!({"type": "audio-end"})).await;
    }
    let t = json!({"sttMs": stt_ms, "speechEndToFirstAudioMs": first_audio_ms, "turn": timings});
    send(tx, json!({"type": "turn", "timings": t})).await;
    n.store.audit("device", &a.id, "stream.turn", t);
    n.echo.said(&a.id, &reply);
    history.push(json!({"role": "user", "content": said}));
    if !reply.is_empty() {
        history.push(json!({"role": "assistant", "content": reply}));
    }
    // how much of the reply the device has still to play (it plays in real time from the first chunk)
    let left = first_at.map(|t| (t + audio).saturating_duration_since(Instant::now()));
    (left, history)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lead_in_puts_silence_in_front_and_keeps_the_format() {
        let pcm: Vec<i16> = (0..1600).map(|i| (i % 50) as i16 * 100 + 1).collect();
        let w = wav16(&pcm);
        assert_eq!(with_lead_in(w.clone(), 0), w, "0: unchanged");
        let l = with_lead_in(w, 250);
        let (rate, ch, width, data) = parse_wav(&l).unwrap();
        assert_eq!((rate, ch, width), (RATE, 1, 2));
        let pad = RATE as usize / 4 * 2;
        assert_eq!(data.len(), pad + 3200);
        assert!(data[..pad].iter().all(|b| *b == 0), "silence first");
        assert_eq!(
            &data[pad..pad + 2],
            &1i16.to_le_bytes(),
            "then the speech, whole"
        );
    }

    fn tone(ms: u32, amp: f32) -> Vec<i16> {
        (0..(RATE * ms / 1000))
            .map(|i| {
                (amp * (i as f32 * 2.0 * std::f32::consts::PI * 300.0 / RATE as f32).sin()) as i16
            })
            .collect()
    }

    #[test]
    fn vad_cuts_utterances_and_ignores_blips() {
        let mut v = Vad::default();
        assert!(v.push(&tone(500, 20.0)).is_empty(), "quiet room");
        assert!(
            v.push(&tone(40, 8000.0)).is_empty(),
            "a click is not speech"
        );
        assert!(v.push(&tone(800, 20.0)).is_empty());
        assert!(v.push(&tone(900, 8000.0)).is_empty(), "still speaking");
        let u = v.push(&tone(800, 20.0));
        assert_eq!(u.len(), 1);
        let secs = u[0].len() as f32 / RATE as f32;
        assert!((1.2..2.1).contains(&secs), "{secs}");
    }

    #[test]
    fn the_name_anywhere_addresses_it() {
        let a = Avatar {
            name: "Den".into(),
            aliases: vec!["Jarvis".into()],
            ..Default::default()
        };
        assert_eq!(
            addressed("Turn the lights off, Jarvis.", &a, false).as_deref(),
            Some("turn the lights off")
        );
        assert_eq!(
            addressed("Hey Jarvis what time is it", &a, false).as_deref(),
            Some("what time is it")
        );
        assert_eq!(
            addressed("I told him about the film", &a, false),
            None,
            "not addressed: dropped"
        );
        assert_eq!(
            addressed("and the kitchen too", &a, true).as_deref(),
            Some("and the kitchen too"),
            "the follow-up window"
        );
        assert_eq!(addressed("", &a, true), None);
    }

    #[test]
    fn wav_round_trip() {
        let w = wav16(&[1, -1, 2]);
        let (rate, ch, width, pcm) = parse_wav(&w).unwrap();
        assert_eq!((rate, ch, width, pcm.len()), (16000, 1, 2, 6));
        assert_eq!(stream_id(&Method::GET, "/avatars/den/stream"), Some("den"));
        assert_eq!(stream_id(&Method::POST, "/avatars/den/stream"), None);
    }
}
