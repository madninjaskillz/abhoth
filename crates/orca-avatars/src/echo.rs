//! Keeping an avatar from hearing itself (AVATARS.md 10). Its own voice comes back through the
//! room into the device's mic: a streamed reply's tail after the device stops sending, and HA
//! announcements (rules, the briefing, timers) that play outside the stream. Three guards:
//!
//! - **the playback gate**: while the avatar's device is playing something the avatar said, and
//!   a short tail after, the stream's mic audio is dropped (`playing_until`);
//! - **the echo guard**: a transcript that closely matches what the avatar said in the last
//!   15 s is its own voice, dropped before the name check (so its name inside its own reply
//!   never counts as being addressed);
//! - **one word**: when not called by name, a lone word is only taken when it is a real answer
//!   (yes, no, stop, okay...); "you", "this", "i" are what speech recognition makes of noise.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long what the avatar said counts as a possible echo.
pub const ECHO_WINDOW: Duration = Duration::from_secs(15);
/// After the device should have finished playing: room echo and speaker buffers.
pub const PLAYBACK_TAIL: Duration = Duration::from_millis(500);
/// An HA announcement starts later than we send it (HA fetches the clip, the device buffers).
pub const ANNOUNCE_LEAD: Duration = Duration::from_millis(2500);

/// The one-word answers that are real when the avatar was not called by name (to its question, in
/// the follow-up window). Any other lone word ("you", "this", "and": what STT makes of noise and
/// echo tails) is not a question.
const ONE_WORD_ANSWERS: &[&str] = &[
    "yes", "no", "yeah", "yep", "nope", "sure", "stop", "cancel", "okay", "ok", "please",
];

#[derive(Default)]
pub struct EchoGuard {
    said: Mutex<HashMap<String, Vec<(Instant, String)>>>,
    playing: Mutex<HashMap<String, Instant>>,
}

impl EchoGuard {
    /// The avatar said `text` (a streamed reply or an announcement): an echo for 15 s.
    pub fn said(&self, avatar: &str, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        let now = Instant::now();
        let mut m = self.said.lock().unwrap();
        let v = m.entry(avatar.to_string()).or_default();
        v.retain(|(t, _)| now.duration_since(*t) < ECHO_WINDOW + Duration::from_secs(60));
        v.push((now, text.to_string()));
    }

    /// The avatar's device plays until `until` (the tail is added here).
    pub fn playing_until(&self, avatar: &str, until: Instant) {
        let until = until + PLAYBACK_TAIL;
        let mut m = self.playing.lock().unwrap();
        let e = m.entry(avatar.to_string()).or_insert(until);
        if *e < until {
            *e = until;
        }
    }

    /// Is the avatar's device playing its own voice now (tail included)?
    pub fn is_playing(&self, avatar: &str) -> bool {
        self.playing
            .lock()
            .unwrap()
            .get(avatar)
            .is_some_and(|t| Instant::now() < *t)
    }

    /// Is `transcript` the avatar's own voice (what it said in the last 15 s; the window counts
    /// from when the saying ends, so a long reply's echo is still caught)?
    pub fn is_echo(&self, avatar: &str, transcript: &str) -> bool {
        let now = Instant::now();
        let played = self.playing.lock().unwrap().get(avatar).copied();
        let m = self.said.lock().unwrap();
        m.get(avatar).is_some_and(|v| {
            v.iter().any(|(t, s)| {
                let end = played.filter(|p| p > t).unwrap_or(*t);
                now.saturating_duration_since(end) < ECHO_WINDOW && echoes(transcript, s)
            })
        })
    }
}

fn words(s: &str) -> Vec<String> {
    crate::ha::norm(s)
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

/// Does `heard` come from `said`? Most of its words are in what was said (in order or not),
/// and it is not much longer: what a mic makes of a speaker saying `said`, or a piece of it.
pub fn echoes(heard: &str, said: &str) -> bool {
    let h = words(heard);
    let s = words(said);
    if h.is_empty() || s.is_empty() {
        return false;
    }
    if h.len() > s.len() + 2 {
        return false;
    }
    let hits = h.iter().filter(|w| s.contains(w)).count();
    // short pieces must match fully; longer ones mostly (recognition drops or bends a word)
    let need = if h.len() <= 3 {
        h.len()
    } else {
        (h.len() * 4).div_ceil(5)
    };
    hits >= need
}

/// A lone word that is not a real answer: not a question when the avatar was not called by name.
pub fn is_filler(text: &str) -> bool {
    let w = words(text);
    w.is_empty() || (w.len() == 1 && !ONE_WORD_ANSWERS.contains(&w[0].as_str()))
}

/// How long `text` takes to say when no audio length is known (about 14 characters a second).
pub fn speech_estimate(text: &str) -> Duration {
    Duration::from_millis((text.chars().count() as u64 * 1000 / 14).max(800))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_own_words_are_an_echo() {
        assert!(echoes("okay", "Okay"));
        assert!(echoes("i", "I"));
        assert!(echoes(
            "the den lights are on",
            "Okay, the den lights are on."
        ));
        assert!(echoes(
            "den lights are on now jarvis",
            "Jarvis here: the den lights are on now."
        ));
        assert!(echoes(
            "the washing machine has finished",
            "The washing machine has just finished."
        ));
        assert!(!echoes(
            "turn on the kitchen light",
            "The den lights are on."
        ));
        assert!(!echoes("what time is it", "Okay"));
        assert!(!echoes("yes please", "Shall I turn the lights on?"));
    }

    #[test]
    fn fillers() {
        for f in ["you", "I.", "and", "this", "so", "  ", "hmm"] {
            assert!(is_filler(f), "{f}");
        }
        for q in ["yes", "No.", "okay", "lights on", "stop", "what's the time"] {
            assert!(!is_filler(q), "{q}");
        }
    }

    #[test]
    fn the_guard_remembers_then_forgets() {
        let g = EchoGuard::default();
        g.said("den", "No worries");
        assert!(g.is_echo("den", "no worries"));
        assert!(!g.is_echo("kitchen", "no worries"), "per avatar");
        assert!(!g.is_echo("den", "turn on the lights"));
        assert!(!g.is_playing("den"));
        g.playing_until("den", Instant::now() + Duration::from_millis(200));
        assert!(g.is_playing("den"));
        std::thread::sleep(PLAYBACK_TAIL + Duration::from_millis(250));
        assert!(!g.is_playing("den"), "the tail ends");
    }
}
