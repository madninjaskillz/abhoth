//! A soft engine preference on a media request (`x-abhoth-prefer`).
//!
//! ```text
//! x-abhoth-prefer: <server>[/<card>][/<engine>]
//! ```
//!
//! `deepthought`, `deepthought/C`, `deepthought/C/comfyui`, `nas//chatterbox` (`*` or an empty
//! segment matches any card or engine). The router tries the targets that match first and then
//! fails over as usual; it never adds a target. A hint can only reorder the candidates the
//! request already had, so it cannot reach an engine the key, the kind, the model, an `@server`
//! pin or an offline bridge rules out. `name@server` stays the hard pin.
//!
//! The answer says how it went in `x-abhoth-preferred`:
//!
//! - `hit`: a preferred target served it;
//! - `miss(down)`: a preferred target was tried and failed, another one served it (or none did);
//! - `miss(cooling)`: the preferred targets failed in the last 30 s, so they were not tried first;
//! - `miss(pinned)`: an `@server` pin rules the preferred targets out;
//! - `miss(unavailable)`: no target for the request matches (unknown, offline, wrong kind);
//! - `miss(invalid)`: the header is malformed; the request is placed as if it had none.
//!
//! A malformed hint never fails the request.

use std::sync::Mutex;

use super::place::{self, Target};

pub const HEADER: &str = "x-abhoth-prefer";
pub const RESULT_HEADER: &str = "x-abhoth-preferred";

/// The longest hint taken.
const MAX_LEN: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prefer {
    pub server: String,
    pub card: Option<String>,
    pub engine: Option<String>,
}

fn segment_ok(s: &str) -> bool {
    s.len() <= 64
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

impl Prefer {
    /// Parse a hint; `None` when it is malformed.
    pub fn parse(raw: &str) -> Option<Prefer> {
        let raw = raw.trim();
        if raw.is_empty() || raw.len() > MAX_LEN {
            return None;
        }
        let parts: Vec<&str> = raw.split('/').map(str::trim).collect();
        if parts.len() > 3 || !segment_ok(parts[0]) {
            return None;
        }
        let opt = |i: usize| -> Result<Option<String>, ()> {
            match parts.get(i).copied() {
                None | Some("") | Some("*") => Ok(None),
                Some(s) if segment_ok(s) => Ok(Some(s.to_string())),
                Some(_) => Err(()),
            }
        };
        Some(Prefer {
            server: parts[0].to_string(),
            card: opt(1).ok()?,
            engine: opt(2).ok()?,
        })
    }

    pub fn matches(&self, t: &Target) -> bool {
        self.matches_parts(&t.server, &t.card, &t.engine)
    }

    pub fn matches_parts(&self, server: &str, card: &str, engine: &str) -> bool {
        self.server == server
            && self.card.as_deref().is_none_or(|c| c == card)
            && self.engine.as_deref().is_none_or(|e| e == engine)
    }
}

/// What placing the request saw of the preferred targets (the best seen wins).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Seen {
    Unavailable,
    Pinned,
    Cooling,
    Available,
}

/// One request's hint, as placing it goes.
#[derive(Debug)]
pub struct Hint {
    pub prefer: Option<Prefer>,
    /// The header was there but malformed.
    pub invalid: bool,
    seen: Mutex<Option<Seen>>,
}

impl Hint {
    pub fn new(raw: Option<&str>) -> Hint {
        let prefer = raw.and_then(Prefer::parse);
        Hint {
            invalid: raw.is_some() && prefer.is_none(),
            prefer,
            seen: Mutex::new(None),
        }
    }

    fn saw(&self, s: Seen) {
        let mut g = self.seen.lock().unwrap();
        if g.is_none_or(|old| s > old) {
            *g = Some(s);
        }
    }

    /// `x-abhoth-preferred` for an answer served by `served` (server, card, engine; `None`: no
    /// hint, or nothing was placed, e.g. a job's status poll).
    pub fn outcome(&self, served: Option<(&str, &str, &str)>) -> Option<String> {
        if self.invalid {
            return Some("miss(invalid)".into());
        }
        let p = self.prefer.as_ref()?;
        let seen = (*self.seen.lock().unwrap())?;
        if served.is_some_and(|(s, c, e)| p.matches_parts(s, c, e)) {
            return Some("hit".into());
        }
        Some(
            match seen {
                Seen::Available => "miss(down)",
                Seen::Cooling => "miss(cooling)",
                Seen::Pinned => "miss(pinned)",
                Seen::Unavailable => "miss(unavailable)",
            }
            .into(),
        )
    }
}

tokio::task_local! {
    /// The hint of the media request being handled (set by `media::handle`).
    pub static HINT: std::sync::Arc<Hint>;
}

/// Put the targets the current request prefers (and that are not cooling) first, keeping the
/// router's order otherwise. `pinned_elsewhere`: an `@server` pin names another server.
pub fn apply(v: &mut Vec<Target>, pinned_elsewhere: bool) {
    let _ = HINT.try_with(|h| {
        let Some(p) = &h.prefer else { return };
        if pinned_elsewhere {
            h.saw(Seen::Pinned);
            return;
        }
        let (mut first, rest): (Vec<Target>, Vec<Target>) = std::mem::take(v)
            .into_iter()
            .partition(|t| p.matches(t) && !place::is_cooled(t));
        if first.is_empty() {
            let cooling = rest.iter().any(|t| p.matches(t));
            h.saw(if cooling {
                Seen::Cooling
            } else {
                Seen::Unavailable
            });
        } else {
            h.saw(Seen::Available);
        }
        first.extend(rest);
        *v = first;
    });
}

/// The current request prefers `t` (and it is not cooling).
pub fn is_preferred(t: &Target) -> bool {
    HINT.try_with(|h| {
        h.prefer
            .as_ref()
            .is_some_and(|p| p.matches(t) && !place::is_cooled(t))
    })
    .unwrap_or(false)
}

/// The hint's server when it names one that is not `pin` (for [`apply`]).
pub fn pinned_elsewhere(pin: Option<&str>) -> bool {
    let Some(pin) = pin else { return false };
    HINT.try_with(|h| h.prefer.as_ref().is_some_and(|p| p.server != pin))
        .unwrap_or(false)
}
