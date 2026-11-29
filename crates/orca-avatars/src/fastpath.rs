//! The fast path (AVATARS.md 6.2): simple commands (lights, volume, media keys, timers) are
//! matched and resolved against the cached room state with no model at all. Anything it is not
//! sure of goes to the model.

use std::sync::OnceLock;

use regex::Regex;

use crate::ha::{HaView, norm};

#[derive(Debug, Clone, PartialEq)]
pub enum Intent {
    Power {
        entities: Vec<String>,
        on: bool,
        label: String,
    },
    Brightness {
        entities: Vec<String>,
        pct: u8,
        label: String,
    },
    /// `set`: an absolute level (0-100); `step`: up (+) or down (-).
    Volume {
        set: Option<u8>,
        step: i8,
    },
    Media {
        /// media_pause | media_play | media_stop | media_next_track | media_previous_track
        service: &'static str,
    },
    Timer {
        seconds: u64,
        label: String,
    },
    CancelTimers,
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("fast path pattern"))
}

const SMALL: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];
const TENS: [&str; 10] = [
    "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
];

/// "5", "five", "twenty five", "a", "an", "a hundred" -> a number.
pub fn number(s: &str) -> Option<u64> {
    let s = s.trim().replace('-', " ");
    if let Ok(n) = s.parse::<u64>() {
        return Some(n);
    }
    let words: Vec<&str> = s.split_whitespace().collect();
    match words.as_slice() {
        ["a" | "an" | "one"] => Some(1),
        ["a" | "one", "hundred"] | ["hundred"] => Some(100),
        [w] => SMALL
            .iter()
            .position(|x| x == w)
            .or_else(|| {
                TENS.iter()
                    .position(|x| !x.is_empty() && x == w)
                    .map(|t| t * 10)
            })
            .map(|n| n as u64),
        [t, u] => {
            let t = TENS.iter().position(|x| !x.is_empty() && x == t)? * 10;
            let u = SMALL[..10].iter().position(|x| x == u)?;
            Some((t + u) as u64)
        }
        _ => None,
    }
}

fn unit_seconds(u: &str) -> Option<u64> {
    match u.trim_end_matches('s') {
        "second" | "sec" => Some(1),
        "minute" | "min" => Some(60),
        "hour" | "hr" => Some(3600),
        _ => None,
    }
}

/// "five minutes", "an hour and a half", "half an hour", "90 seconds".
pub fn duration(s: &str) -> Option<u64> {
    let s = s.trim();
    if s == "half an hour" || s == "half hour" {
        return Some(1800);
    }
    static D: OnceLock<Regex> = OnceLock::new();
    let r = re(
        &D,
        r"^(?P<n>[a-z0-9 ]+?) (?P<u>seconds?|secs?|minutes?|mins?|hours?|hrs?)(?: and (?:a )?half)?$",
    );
    let c = r.captures(s)?;
    let n = number(&c["n"])?;
    let u = unit_seconds(&c["u"])?;
    let half = if s.ends_with("and a half") || s.ends_with("and half") {
        u / 2
    } else {
        0
    };
    let total = n * u + half;
    (total > 0 && total <= 24 * 3600).then_some(total)
}

/// The room's controllable entities a spoken name means (lights, switches, fans, booleans).
pub fn resolve(view: &HaView, area: &str, phrase: &str) -> Option<(Vec<String>, String)> {
    let p = norm(phrase);
    let p = p
        .trim_start_matches("the ")
        .trim_start_matches("all the ")
        .trim_start_matches("all ")
        .trim_start_matches("my ")
        .trim()
        .to_string();
    let area_name = norm(&view.area_name(area));
    let p = p
        .strip_prefix(&format!("{area_name} "))
        .map(str::to_string)
        .unwrap_or(p);
    let room: Vec<_> = view
        .in_area(area)
        .filter(|e| !e.auxiliary && e.available())
        .filter(|e| {
            matches!(
                e.domain.as_str(),
                "light" | "switch" | "fan" | "input_boolean"
            )
        })
        .collect();
    if matches!(p.as_str(), "light" | "lights" | "lamp" | "lamps") || p.is_empty() {
        let ids: Vec<String> = room
            .iter()
            .filter(|e| e.domain == "light")
            .map(|e| e.entity_id.clone())
            .collect();
        return (!ids.is_empty()).then(|| (ids, format!("{} lights", view.area_name(area))));
    }
    let strip = |s: &str| -> String {
        let s = norm(s);
        s.strip_prefix(&format!("{area_name} "))
            .map(str::to_string)
            .unwrap_or(s)
    };
    let names_of = |e: &crate::ha::Entity| -> Vec<String> {
        let mut n = vec![strip(&e.name), norm(&e.name)];
        n.extend(e.aliases.iter().map(|a| norm(a)));
        n
    };
    let bare = p
        .trim_end_matches(" lights")
        .trim_end_matches(" light")
        .to_string();
    let hits: Vec<&&crate::ha::Entity> = room
        .iter()
        .filter(|e| {
            let n = names_of(e);
            n.contains(&p)
                || n.contains(&bare)
                || n.iter().any(|x| {
                    x.trim_end_matches(" lights").trim_end_matches(" light") == bare
                        && !bare.is_empty()
                })
        })
        .collect();
    if hits.is_empty() {
        return None;
    }
    let label = hits[0].name.clone();
    Some((hits.iter().map(|e| e.entity_id.clone()).collect(), label))
}

/// Match `text` for the avatar in `area`; `None` = let the model answer.
pub fn parse(text: &str, view: &HaView, area: &str) -> Option<Intent> {
    let t = norm(text);
    let t = t
        .trim_start_matches("please ")
        .trim_start_matches("can you ")
        .trim_start_matches("could you ")
        .trim_end_matches(" please")
        .trim()
        .to_string();
    if t.is_empty() || t.len() > 80 {
        return None;
    }
    static TIMER: OnceLock<Regex> = OnceLock::new();
    static TIMER2: OnceLock<Regex> = OnceLock::new();
    static CANCEL: OnceLock<Regex> = OnceLock::new();
    static ON1: OnceLock<Regex> = OnceLock::new();
    static ON2: OnceLock<Regex> = OnceLock::new();
    static ON3: OnceLock<Regex> = OnceLock::new();
    static DIM: OnceLock<Regex> = OnceLock::new();
    static VOLSET: OnceLock<Regex> = OnceLock::new();
    static VOLSTEP: OnceLock<Regex> = OnceLock::new();
    static MEDIA: OnceLock<Regex> = OnceLock::new();

    if let Some(c) = re(
        &TIMER,
        r"^(?:set|start) (?:a |an |the )?timer (?:for |of )?(?P<d>.+?)(?: timer)?$",
    )
    .captures(&t)
    {
        let d = duration(&c["d"])?;
        return Some(Intent::Timer {
            seconds: d,
            label: c["d"].to_string(),
        });
    }
    if let Some(c) = re(
        &TIMER2,
        r"^(?:set |start )?(?:a |an )?(?P<n>[a-z0-9 ]+?) (?P<u>second|minute|hour) timer$",
    )
    .captures(&t)
    {
        let n = number(&c["n"])?;
        let d = n * unit_seconds(&c["u"])?;
        return Some(Intent::Timer {
            seconds: d,
            label: format!("{} {}{}", &c["n"], &c["u"], if n == 1 { "" } else { "s" }),
        });
    }
    if re(
        &CANCEL,
        r"^(?:cancel|stop|clear|delete) (?:the |my |all )?(?:the )?timers?$",
    )
    .is_match(&t)
    {
        return Some(Intent::CancelTimers);
    }
    let power = |name: &str, on: bool| -> Option<Intent> {
        let (entities, label) = resolve(view, area, name)?;
        Some(Intent::Power {
            entities,
            on,
            label,
        })
    };
    if let Some(c) = re(&ON1, r"^(?:turn|switch|put) (?P<o>on|off) (?P<n>.+)$").captures(&t) {
        return power(&c["n"], &c["o"] == "on");
    }
    if let Some(c) = re(&ON2, r"^(?:turn|switch|put) (?P<n>.+) (?P<o>on|off)$").captures(&t) {
        return power(&c["n"], &c["o"] == "on");
    }
    if let Some(c) = re(
        &ON3,
        r"^(?P<n>(?:the )?(?:[a-z0-9]+ )?lights?) (?P<o>on|off)$",
    )
    .captures(&t)
    {
        return power(&c["n"], &c["o"] == "on");
    }
    if let Some(c) = re(
        &DIM,
        r"^(?:set|dim|turn|put|change) (?P<n>.+?) (?:to|at) (?P<p>[a-z0-9 ]+?)(?: percent| %|%)?$",
    )
    .captures(&t)
        && let Some(pct) = number(&c["p"])
        && let Some((entities, label)) = resolve(view, area, &c["n"])
    {
        if entities.iter().any(|e| !e.starts_with("light.")) {
            return None;
        }
        let pct = pct.min(100) as u8;
        return Some(Intent::Brightness {
            entities,
            pct,
            label,
        });
    }
    if let Some(c) = re(
        &VOLSET,
        r"^(?:set )?(?:the )?volume (?:to |at )?(?P<p>[a-z0-9 ]+?)(?: percent| %|%)?$",
    )
    .captures(&t)
        && let Some(p) = number(&c["p"])
    {
        return Some(Intent::Volume {
            set: Some(p.min(100) as u8),
            step: 0,
        });
    }
    if let Some(c) = re(
        &VOLSTEP,
        r"^(?:turn (?:it |the volume |the music )?(?P<a>up|down)|(?:volume|louder|quieter|softer) ?(?P<b>up|down)?|(?:turn )?(?:it |the volume )?(?P<c>up|down))$",
    )
    .captures(&t)
    {
        let dir = c
            .name("a")
            .or(c.name("b"))
            .or(c.name("c"))
            .map(|m| m.as_str())
            .unwrap_or(if t.starts_with("louder") { "up" } else { "down" });
        if t == "volume" {
            return None;
        }
        return Some(Intent::Volume {
            set: None,
            step: if dir == "up" { 1 } else { -1 },
        });
    }
    if let Some(c) = re(
        &MEDIA,
        r"^(?P<v>pause|resume|stop|next|skip|previous)(?: (?:the )?(?:music|song|track|tv|video|it|this))?(?: track| song)?$",
    )
    .captures(&t)
    {
        let service = match &c["v"] {
            "pause" => "media_pause",
            "resume" => "media_play",
            "stop" => "media_stop",
            "next" | "skip" => "media_next_track",
            _ => "media_previous_track",
        };
        return Some(Intent::Media { service });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn view() -> HaView {
        HaView::build(
            &json!([{"area_id": "den", "name": "Den"}, {"area_id": "kitchen", "name": "Kitchen"}]),
            &json!([]),
            &json!([
                {"entity_id": "light.den_ceiling", "area_id": "den", "name": "Den ceiling"},
                {"entity_id": "light.den_lamp", "area_id": "den", "aliases": ["reading light"]},
                {"entity_id": "switch.den_fan", "area_id": "den"},
                {"entity_id": "light.kitchen", "area_id": "kitchen"},
                {"entity_id": "lock.den_door", "area_id": "den"},
            ]),
            &json!([
                {"entity_id": "light.den_ceiling", "state": "off", "attributes": {}},
                {"entity_id": "light.den_lamp", "state": "off", "attributes": {"friendly_name": "Den lamp"}},
                {"entity_id": "switch.den_fan", "state": "off", "attributes": {"friendly_name": "Fan"}},
                {"entity_id": "light.kitchen", "state": "off", "attributes": {"friendly_name": "Kitchen light"}},
                {"entity_id": "lock.den_door", "state": "locked", "attributes": {"friendly_name": "Den door"}},
            ]),
        )
    }

    #[test]
    fn lights_on_off() {
        let v = view();
        let p = |t: &str| parse(t, &v, "den");
        match p("Turn on the lights.").unwrap() {
            Intent::Power { entities, on, .. } => {
                assert!(on);
                assert_eq!(entities, vec!["light.den_ceiling", "light.den_lamp"]);
            }
            x => panic!("{x:?}"),
        }
        assert!(matches!(
            p("lights off"),
            Some(Intent::Power { on: false, .. })
        ));
        assert!(
            matches!(p("switch the ceiling light off"), Some(Intent::Power { entities, .. }) if entities == vec!["light.den_ceiling"])
        );
        assert!(
            matches!(p("turn off the reading light"), Some(Intent::Power { entities, .. }) if entities == vec!["light.den_lamp"])
        );
        assert!(
            matches!(p("turn on the fan"), Some(Intent::Power { entities, .. }) if entities == vec!["switch.den_fan"])
        );
        // another room's light, a lock, or an unknown name: not the fast path
        assert_eq!(p("turn on the kitchen light"), None);
        assert_eq!(p("turn off the den door"), None);
        assert_eq!(p("turn on the disco ball"), None);
        assert_eq!(p("what's the weather"), None);
    }

    #[test]
    fn dim_volume_media() {
        let v = view();
        let p = |t: &str| parse(t, &v, "den");
        assert!(matches!(
            p("dim the lamp to 30 percent"),
            Some(Intent::Brightness { pct: 30, .. })
        ));
        assert!(matches!(
            p("set the lights to fifty"),
            Some(Intent::Brightness { pct: 50, .. })
        ));
        assert_eq!(
            p("set the volume to 40"),
            Some(Intent::Volume {
                set: Some(40),
                step: 0
            })
        );
        assert_eq!(p("volume up"), Some(Intent::Volume { set: None, step: 1 }));
        assert_eq!(
            p("turn it down"),
            Some(Intent::Volume {
                set: None,
                step: -1
            })
        );
        assert_eq!(p("louder"), Some(Intent::Volume { set: None, step: 1 }));
        assert_eq!(
            p("pause the music"),
            Some(Intent::Media {
                service: "media_pause"
            })
        );
        assert_eq!(
            p("skip"),
            Some(Intent::Media {
                service: "media_next_track"
            })
        );
    }

    #[test]
    fn timers() {
        let v = view();
        let p = |t: &str| parse(t, &v, "den");
        assert!(matches!(
            p("set a timer for 5 minutes"),
            Some(Intent::Timer { seconds: 300, .. })
        ));
        assert!(matches!(
            p("Set a timer for twenty five minutes please"),
            Some(Intent::Timer { seconds: 1500, .. })
        ));
        assert!(matches!(
            p("start a timer for half an hour"),
            Some(Intent::Timer { seconds: 1800, .. })
        ));
        assert!(matches!(
            p("ten minute timer"),
            Some(Intent::Timer { seconds: 600, .. })
        ));
        assert!(matches!(
            p("set a timer for an hour and a half"),
            Some(Intent::Timer { seconds: 5400, .. })
        ));
        assert_eq!(p("cancel the timer"), Some(Intent::CancelTimers));
        assert_eq!(p("set a timer for lunch"), None);
    }

    #[test]
    fn numbers() {
        assert_eq!(number("forty two"), Some(42));
        assert_eq!(number("an"), Some(1));
        assert_eq!(number("12"), Some(12));
        assert_eq!(number("lots"), None);
    }
}
