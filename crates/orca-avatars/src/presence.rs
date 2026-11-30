//! Where people are, and speaking to them there (AVATARS.md 13): each HA area's presence
//! sensors (occupancy/presence binary sensors; motion only where a room has nothing better;
//! never the pet/car ones Frigate makes) and its speaker (the area's avatar, else a speaker
//! in the area), with per-room overrides in the settings. "The room the user is in" is every
//! occupied room with a speaker ("all"), or the one most recently occupied ("latest").
//!
//! Proactive speech: rules watch HA entities ("doorbell pressed", "washing finished", "the
//! back door open for 10 minutes") and the morning briefing watches rooms; both run the
//! avatar's brain and say the answer where people are. A rule in dry run (the default)
//! audits what it would say, and where, and says nothing.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::Nyarlathotep;
use crate::brain::{self, Source, Turn};
use crate::ha::{Entity, HaView};
use crate::model::{Avatar, Settings};

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Room {
    pub area: String,
    pub name: String,
    pub sensors: Vec<String>,
    /// The sensors on now.
    pub on: Vec<String>,
    /// When the latest of them came on (HA's ISO time).
    pub since: String,
    /// What to speak on: `avatar:<id>`, a `media_player.*`, or empty (nowhere).
    pub speaker: String,
    /// Whether this was found from HA ("auto") or set ("settings").
    pub source: &'static str,
}

impl Room {
    pub fn occupied(&self) -> bool {
        !self.on.is_empty()
    }
}

const NOT_PEOPLE: &[&str] = &[
    "cat", "dog", "car", "vehicle", "animal", "pet", "bird", "all",
];

fn is_people_sensor(e: &Entity) -> Option<u8> {
    if e.domain != "binary_sensor" || e.auxiliary {
        return None;
    }
    let id = e.entity_id.to_ascii_lowercase();
    if id
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| NOT_PEOPLE.contains(&w))
    {
        return None;
    }
    match e.device_class() {
        Some("occupancy" | "presence") => Some(0),
        Some("motion") => Some(1),
        _ => None,
    }
}

fn auto_speaker(view: &HaView, area: &str) -> String {
    let mut players: Vec<&Entity> = view
        .in_area(area)
        .filter(|e| {
            e.domain == "media_player"
                && !e.auxiliary
                && e.device_class() != Some("tv")
                && !e.entity_id.contains("_tv")
                && !e.entity_id.contains("xbox")
        })
        .collect();
    // a Sonos (or another real speaker) before a music-assistant mirror of it
    players.sort_by_key(|e| {
        (
            !e.entity_id.contains("sonos"),
            e.device_class() != Some("speaker"),
            e.entity_id.clone(),
        )
    });
    players
        .first()
        .map(|e| e.entity_id.clone())
        .unwrap_or_default()
}

/// Every area with presence sensors or a speaker.
pub fn rooms(view: &HaView, s: &Settings, avatars: &[Avatar]) -> Vec<Room> {
    let mut out = Vec::new();
    for (area, name) in &view.areas {
        let over = s.presence.iter().find(|p| &p.area == area);
        let mut sensors: Vec<String> = over.map(|o| o.sensors.clone()).unwrap_or_default();
        let source = if over.is_some() { "settings" } else { "auto" };
        if sensors.is_empty() {
            let mut found: Vec<(u8, String)> = view
                .in_area(area)
                .filter_map(|e| is_people_sensor(e).map(|k| (k, e.entity_id.clone())))
                .collect();
            let best = found.iter().map(|f| f.0).min();
            found.retain(|f| Some(f.0) == best);
            sensors = found.into_iter().map(|f| f.1).collect();
        }
        let speaker = match over.map(|o| o.speaker.trim()).unwrap_or("") {
            "none" => String::new(),
            "" => avatars
                .iter()
                .find(|a| a.enabled && &a.area == area)
                .map(|a| format!("avatar:{}", a.id))
                .unwrap_or_else(|| auto_speaker(view, area)),
            sp => sp.to_string(),
        };
        if sensors.is_empty() && speaker.is_empty() {
            continue;
        }
        let on: Vec<&Entity> = sensors
            .iter()
            .filter_map(|id| view.entities.get(id))
            .filter(|e| e.state == "on")
            .collect();
        let since = on
            .iter()
            .map(|e| e.last_changed.clone())
            .max()
            .unwrap_or_default();
        out.push(Room {
            area: area.clone(),
            name: name.clone(),
            on: on.iter().map(|e| e.entity_id.clone()).collect(),
            sensors,
            since,
            speaker,
            source,
        });
    }
    out
}

/// Where to speak: "occupied" (by `presenceMultiple`; none occupied: the avatar's own room),
/// "own", or an area id.
pub fn targets(
    view: &HaView,
    s: &Settings,
    avatars: &[Avatar],
    a: &Avatar,
    room: &str,
) -> Vec<Room> {
    let all = rooms(view, s, avatars);
    let own = || {
        all.iter()
            .find(|r| r.area == a.area)
            .cloned()
            .unwrap_or_else(|| Room {
                area: a.area.clone(),
                name: view.area_name(&a.area),
                sensors: vec![],
                on: vec![],
                since: String::new(),
                speaker: format!("avatar:{}", a.id),
                source: "auto",
            })
    };
    match room.trim() {
        "" | "own" => vec![own()],
        "occupied" => {
            let mut occ: Vec<Room> = all
                .iter()
                .filter(|r| r.occupied() && !r.speaker.is_empty())
                .cloned()
                .collect();
            occ.sort_by(|x, y| y.since.cmp(&x.since));
            if s.presence_multiple == "latest" {
                occ.truncate(1);
            }
            if occ.is_empty() { vec![own()] } else { occ }
        }
        area => all
            .iter()
            .find(|r| r.area == area || r.name.eq_ignore_ascii_case(area))
            .cloned()
            .into_iter()
            .collect(),
    }
}

/// Say `text` in each room (its avatar's own speaker, or the room's player). Returns what was
/// done per room; `dry` says nothing.
pub async fn say_in(
    n: &Arc<Nyarlathotep>,
    a: &Avatar,
    rooms: &[Room],
    text: &str,
    dry: bool,
) -> Vec<Value> {
    let mut out = Vec::new();
    for r in rooms {
        let mut row = json!({"area": r.area, "speaker": r.speaker});
        if r.speaker.is_empty() {
            row["ok"] = json!(false);
            row["error"] = json!("no speaker in this room");
        } else if dry {
            row["ok"] = json!(true);
            row["dryRun"] = json!(true);
        } else {
            let res = match r.speaker.strip_prefix("avatar:") {
                Some(id) => match n.store.get(id) {
                    Some(other) => {
                        // the room's own avatar, in the speaking avatar's voice
                        let mut v = other.clone();
                        v.tts = a.tts.clone();
                        n.announce(&v, text).await
                    }
                    None => Err(format!("no avatar {id}")),
                },
                None => {
                    let mut v = a.clone();
                    v.reply.kind = "media_player".into();
                    v.reply.entity = r.speaker.clone();
                    n.announce(&v, text).await
                }
            };
            row["ok"] = json!(res.is_ok());
            if let Err(e) = res {
                row["error"] = json!(e);
            }
        }
        out.push(row);
    }
    out
}

/// Run a proactive prompt and say it where people are.
pub async fn speak_proactively(
    n: &Arc<Nyarlathotep>,
    avatar: &str,
    prompt: &str,
    context: Value,
    room: &str,
    dry: bool,
    what: &str,
) -> Result<Value, String> {
    let mut a = n
        .store
        .get(avatar)
        .ok_or_else(|| format!("no avatar {avatar}"))?;
    if !a.enabled {
        return Err("the avatar is switched off".into());
    }
    a.dry_run = dry;
    // A rule's (or trigger's) `look`: this turn's look tool uses that camera, not the room's.
    if let Some(cam) = context
        .get("look")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        a.camera = look_camera(cam);
    }
    let view = n.ha().view();
    let all = n.store.list();
    let where_ = targets(&view, &n.store.settings(), &all, &a, room);
    let turn = Turn {
        text: prompt.to_string(),
        history: Vec::new(),
        source: Source::Trigger { context },
        speak: false,
        audio: None,
        who: what.to_string(),
    };
    let (text, timings, _) = brain::run_to_end(n.clone(), a.clone(), turn).await;
    let said = if text.trim().is_empty() {
        Vec::new()
    } else {
        say_in(n, &a, &where_, &text, dry).await
    };
    let s = n.store.settings();
    let mut detail = json!({"what": what, "rooms": said, "dryRun": dry, "timings": timings});
    if s.log_transcripts || dry {
        detail["text"] = json!(text.chars().take(400).collect::<String>());
    }
    n.store.audit(
        "avatar",
        &a.id,
        if dry { "proactive.dry" } else { "proactive" },
        detail.clone(),
    );
    detail["text"] = json!(text);
    Ok(detail)
}

/// The camera a rule names: `camera.*` through HA, `rtsp://…` with ffmpeg, else a Frigate name.
pub fn look_camera(cam: &str) -> crate::model::Camera {
    let mut c = crate::model::Camera::default();
    if cam.starts_with("rtsp://") || cam.starts_with("rtsps://") {
        c.kind = "rtsp".into();
        c.url = cam.into();
    } else {
        c.kind = if cam.starts_with("camera.") {
            "ha"
        } else {
            "frigate"
        }
        .into();
        c.entity = cam.into();
    }
    c
}

/// Today's first three stories from the news pipeline's script (`<dir>/<date>/script.json`):
/// each headline with the first sentence of its narration.
pub fn headlines(dir: &str, date: &str) -> Vec<String> {
    let p = std::path::Path::new(dir).join(date).join("script.json");
    let Ok(text) = std::fs::read_to_string(&p) else {
        return Vec::new();
    };
    let v: Value = serde_json::from_str(&text).unwrap_or_default();
    v["segments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["kind"] == "story")
        .take(3)
        .map(|s| {
            let head = s["headline"].as_str().unwrap_or("").trim();
            let first = s["narration"]
                .as_str()
                .unwrap_or("")
                .split_inclusive(['.', '!', '?'])
                .next()
                .unwrap_or("")
                .trim();
            format!("{head}: {first}")
        })
        .collect()
}

/// What the briefing is told: the weather now and today's forecast, and the headlines.
pub async fn briefing_context(n: &Nyarlathotep, s: &Settings) -> Value {
    let b = &s.briefing;
    let mut ctx = json!({"briefing": true});
    if !b.weather.is_empty() {
        if let Some(e) = n.ha().view().entities.get(&b.weather) {
            ctx["weatherNow"] = json!({"condition": e.state, "temperature": e.attributes.get("temperature"),
                "unit": e.attributes.get("temperature_unit"), "wind": e.attributes.get("wind_speed"), "humidity": e.attributes.get("humidity")});
        }
        let r = n
            .ha()
            .call_service(
                "weather",
                "get_forecasts",
                json!({"entity_id": b.weather, "type": "daily", "return_response": true}),
            )
            .await;
        if let Ok(v) = r {
            let today = v["response"][&b.weather]["forecast"][0].clone();
            if !today.is_null() {
                ctx["forecastToday"] = today;
            }
        }
    }
    if !b.news_dir.is_empty() {
        let (date, _) = local_now(&s.time_zone);
        let h = headlines(&b.news_dir, &date);
        ctx["headlines"] = if h.is_empty() {
            json!("no AI news run today yet")
        } else {
            json!(h)
        };
    }
    ctx
}

/// The proactive watcher's memory between passes.
#[derive(Default)]
pub struct Watch {
    last: HashMap<String, String>,
    pending: HashMap<String, Instant>,
    fired: HashMap<String, Instant>,
    occupied: HashMap<String, bool>,
    briefed_on: HashMap<String, String>,
    primed: bool,
}

fn hhmm(s: &str) -> Option<(u32, u32)> {
    let (h, m) = s.trim().split_once(':')?;
    Some((h.parse().ok()?, m.parse().ok()?))
}

/// Local (date, minutes since midnight) in `tz`.
pub fn local_now(tz: &str) -> (String, u32) {
    use chrono::Timelike;
    let tz: chrono_tz::Tz = tz.parse().unwrap_or(chrono_tz::Europe::London);
    let now = chrono::Utc::now().with_timezone(&tz);
    (
        now.format("%Y-%m-%d").to_string(),
        now.hour() * 60 + now.minute(),
    )
}

impl Watch {
    /// One pass: returns (rule or "briefing", avatar, prompt, room, dry, context) to run.
    pub fn pass(
        &mut self,
        view: &HaView,
        s: &Settings,
        avatars: &[Avatar],
        now: (String, u32),
    ) -> Vec<(String, String, String, String, bool, Value, String)> {
        let mut out = Vec::new();
        let first = !self.primed;
        self.primed = true;
        for r in &s.proactive {
            if !r.enabled || r.entity.is_empty() || r.avatar.is_empty() {
                continue;
            }
            let Some(e) = view.entities.get(&r.entity) else {
                continue;
            };
            let key = format!("{}|{}", r.name, r.entity);
            let prev = self.last.insert(key.clone(), e.state.clone());
            if first {
                continue; // no firing on what was already true at start
            }
            let changed = prev.as_deref() != Some(e.state.as_str());
            // `to` "*" = any change (event entities: their state is the time of the press)
            let matches = if r.to == "*" {
                changed
            } else {
                e.state == r.to
            };
            // `from` may list alternatives: "running|ending"
            let from_ok = r.from.is_empty()
                || prev
                    .as_deref()
                    .is_some_and(|p| r.from.split('|').any(|f| f.trim() == p));
            if changed && matches && from_ok {
                self.pending.insert(key.clone(), Instant::now());
            }
            if !matches && r.to != "*" {
                self.pending.remove(&key);
            }
            let Some(t) = self.pending.get(&key) else {
                continue;
            };
            if t.elapsed() < Duration::from_secs(u64::from(r.for_seconds)) {
                continue;
            }
            self.pending.remove(&key);
            if self
                .fired
                .get(&key)
                .is_some_and(|f| f.elapsed() < Duration::from_secs(u64::from(r.cooldown_seconds)))
            {
                continue;
            }
            self.fired.insert(key, Instant::now());
            let ctx = json!({"entity": e.entity_id, "name": e.name, "state": e.state, "area": e.area.as_ref().map(|a| view.area_name(a)), "look": r.look});
            let mut prompt = r.prompt.clone();
            if !r.look.is_empty() {
                prompt.push_str(&format!(
                    " Use the look tool on {} first and say briefly what you see.",
                    r.look
                ));
            }
            out.push((
                r.name.clone(),
                r.avatar.clone(),
                prompt,
                r.room.clone(),
                r.dry_run,
                ctx,
                "rule".into(),
            ));
        }
        let b = &s.briefing;
        let (start, end) = (hhmm(&b.start), hhmm(&b.end));
        let now_occ: Vec<Room> = rooms(view, s, avatars)
            .into_iter()
            .filter(|r| !r.speaker.is_empty() && (b.areas.is_empty() || b.areas.contains(&r.area)))
            .collect();
        for r in &now_occ {
            let was = self
                .occupied
                .insert(r.area.clone(), r.occupied())
                .unwrap_or(true);
            let in_window = match (start, end) {
                (Some((h1, m1)), Some((h2, m2))) => (h1 * 60 + m1..h2 * 60 + m2).contains(&now.1),
                _ => false,
            };
            let done_today = self.briefed_on.values().any(|d| d == &now.0);
            if b.enabled
                && !b.avatar.is_empty()
                && in_window
                && !done_today
                && !was
                && r.occupied()
                && !first
            {
                self.briefed_on.insert(r.area.clone(), now.0.clone());
                out.push((
                    "briefing".into(),
                    b.avatar.clone(),
                    b.prompt.clone(),
                    r.area.clone(),
                    b.dry_run,
                    json!({"briefing": true, "room": r.name}),
                    "briefing".into(),
                ));
            }
        }
        out
    }
}

/// The watcher: every 2 s, rules and the briefing.
pub fn start(n: &Arc<Nyarlathotep>) {
    let weak = Arc::downgrade(n);
    tokio::spawn(async move {
        let mut w = Watch::default();
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(n) = weak.upgrade() else { return };
            let s = n.store.settings();
            if s.proactive.iter().all(|r| !r.enabled) && !s.briefing.enabled {
                continue;
            }
            let view = n.ha().view();
            if !view.connected {
                continue;
            }
            let jobs = w.pass(&view, &s, &n.store.list(), local_now(&s.time_zone));
            for (name, avatar, prompt, room, dry, ctx, kind) in jobs {
                let n = n.clone();
                tokio::spawn(async move {
                    let what = format!("{kind}: {name}");
                    let ctx = if kind == "briefing" {
                        briefing_context(&n, &n.store.settings()).await
                    } else {
                        ctx
                    };
                    if let Err(e) =
                        speak_proactively(&n, &avatar, &prompt, ctx, &room, dry, &what).await
                    {
                        tracing::warn!("avatars {what}: {e}");
                    }
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{PresenceRoom, ProactiveRule};

    fn view() -> HaView {
        let areas = json!([{"area_id": "den", "name": "Den"}, {"area_id": "kitchen", "name": "Kitchen"}, {"area_id": "drive", "name": "Drive"}]);
        let ents = json!([
            {"entity_id": "binary_sensor.den_person_occupancy", "area_id": "den"},
            {"entity_id": "binary_sensor.den_cat_occupancy", "area_id": "den"},
            {"entity_id": "binary_sensor.den_motion", "area_id": "den"},
            {"entity_id": "binary_sensor.kitchen_motion", "area_id": "kitchen"},
            {"entity_id": "media_player.kitchen", "area_id": "kitchen"},
            {"entity_id": "media_player.kitchen_sonos", "area_id": "kitchen"},
            {"entity_id": "binary_sensor.drive_person_occupancy", "area_id": "drive"},
            {"entity_id": "event.doorbell"},
        ]);
        let st = json!([
            {"entity_id": "binary_sensor.den_person_occupancy", "state": "on", "last_changed": "2026-11-29T08:00:00Z", "attributes": {"device_class": "occupancy"}},
            {"entity_id": "binary_sensor.den_cat_occupancy", "state": "on", "attributes": {"device_class": "occupancy"}},
            {"entity_id": "binary_sensor.den_motion", "state": "on", "attributes": {"device_class": "motion"}},
            {"entity_id": "binary_sensor.kitchen_motion", "state": "on", "last_changed": "2026-11-29T09:00:00Z", "attributes": {"device_class": "motion"}},
            {"entity_id": "media_player.kitchen", "state": "idle", "attributes": {"device_class": "speaker"}},
            {"entity_id": "media_player.kitchen_sonos", "state": "idle", "attributes": {"device_class": "speaker"}},
            {"entity_id": "binary_sensor.drive_person_occupancy", "state": "on", "attributes": {"device_class": "occupancy"}},
            {"entity_id": "event.doorbell", "state": "2026-11-29T08:00:00Z", "attributes": {}},
        ]);
        let mut v = HaView::build(&areas, &json!([]), &ents, &st);
        v.connected = true;
        v
    }

    fn den() -> Avatar {
        Avatar {
            id: "den".into(),
            name: "Den".into(),
            area: "den".into(),
            enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn rooms_find_people_sensors_and_speakers() {
        let v = view();
        let r = rooms(&v, &Settings::default(), &[den()]);
        let d = r.iter().find(|r| r.area == "den").unwrap();
        assert_eq!(
            d.sensors,
            vec!["binary_sensor.den_person_occupancy"],
            "occupancy beats motion; no cats"
        );
        assert_eq!(d.speaker, "avatar:den");
        let k = r.iter().find(|r| r.area == "kitchen").unwrap();
        assert_eq!(
            k.sensors,
            vec!["binary_sensor.kitchen_motion"],
            "motion where nothing better"
        );
        assert_eq!(k.speaker, "media_player.kitchen_sonos");
        let dr = r.iter().find(|r| r.area == "drive").unwrap();
        assert!(dr.speaker.is_empty());
    }

    #[test]
    fn occupied_targets_all_or_latest_and_never_without_a_speaker() {
        let v = view();
        let mut s = Settings::default();
        let t = targets(&v, &s, &[den()], &den(), "occupied");
        assert_eq!(
            t.iter().map(|r| r.area.as_str()).collect::<Vec<_>>(),
            vec!["kitchen", "den"]
        );
        s.presence_multiple = "latest".into();
        let t = targets(&v, &s, &[den()], &den(), "occupied");
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].area, "kitchen");
        s.presence = vec![PresenceRoom {
            area: "kitchen".into(),
            sensors: vec![],
            speaker: "none".into(),
        }];
        let t = targets(&v, &s, &[den()], &den(), "occupied");
        assert_eq!(t[0].area, "den", "a room set to no speaker is skipped");
    }

    #[test]
    fn rules_fire_on_change_after_for_and_respect_cooldown() {
        let mut v = view();
        let s = Settings {
            proactive: vec![ProactiveRule {
                name: "doorbell".into(),
                enabled: true,
                avatar: "den".into(),
                entity: "event.doorbell".into(),
                to: "*".into(),
                prompt: "Someone rang the doorbell.".into(),
                look: "camera.drive".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut w = Watch::default();
        let now = ("2026-11-29".to_string(), 20 * 60);
        assert!(
            w.pass(&v, &s, &[den()], now.clone()).is_empty(),
            "primed, not fired at start"
        );
        assert!(w.pass(&v, &s, &[den()], now.clone()).is_empty());
        v.apply(
            "event.doorbell",
            &json!({"state": "2026-11-29T20:00:00Z", "attributes": {}}),
        );
        let j = w.pass(&v, &s, &[den()], now.clone());
        assert_eq!(j.len(), 1);
        assert!(j[0].2.contains("look tool on camera.drive"));
        assert!(j[0].4, "rules are dry runs by default");
        v.apply(
            "event.doorbell",
            &json!({"state": "2026-11-29T20:00:30Z", "attributes": {}}),
        );
        assert!(w.pass(&v, &s, &[den()], now).is_empty(), "cooldown");
    }

    #[test]
    fn headlines_are_todays_first_three_stories() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("2026-11-30")).unwrap();
        let script = json!({"segments": [
            {"kind": "intro", "headline": "The Big Five", "narration": "Hello."},
            {"kind": "story", "headline": "One", "narration": "First thing. More."},
            {"kind": "story", "headline": "Two", "narration": "Second thing! More."},
            {"kind": "story", "headline": "Three", "narration": "Third thing? More."},
            {"kind": "story", "headline": "Four", "narration": "Not this."}]});
        std::fs::write(d.path().join("2026-11-30/script.json"), script.to_string()).unwrap();
        let h = headlines(&d.path().display().to_string(), "2026-11-30");
        assert_eq!(
            h,
            vec![
                "One: First thing.",
                "Two: Second thing!",
                "Three: Third thing?"
            ]
        );
        assert!(headlines(&d.path().display().to_string(), "2026-12-01").is_empty());
    }

    #[test]
    fn briefing_once_a_morning_on_walking_in() {
        let mut v = view();
        let mut s = Settings::default();
        s.briefing.enabled = true;
        s.briefing.avatar = "den".into();
        let mut w = Watch::default();
        let morning = ("2026-11-30".to_string(), 7 * 60);
        v.apply(
            "binary_sensor.den_person_occupancy",
            &json!({"state": "off", "attributes": {"device_class": "occupancy"}}),
        );
        assert!(w.pass(&v, &s, &[den()], morning.clone()).is_empty());
        v.apply(
            "binary_sensor.den_person_occupancy",
            &json!({"state": "on", "attributes": {"device_class": "occupancy"}}),
        );
        let j = w.pass(&v, &s, &[den()], morning.clone());
        assert_eq!(j.len(), 1);
        assert_eq!(j[0].3, "den");
        v.apply(
            "binary_sensor.den_person_occupancy",
            &json!({"state": "off", "attributes": {"device_class": "occupancy"}}),
        );
        w.pass(&v, &s, &[den()], morning.clone());
        v.apply(
            "binary_sensor.den_person_occupancy",
            &json!({"state": "on", "attributes": {"device_class": "occupancy"}}),
        );
        assert!(w.pass(&v, &s, &[den()], morning).is_empty(), "once a day");
        let evening = ("2026-11-30".to_string(), 19 * 60);
        assert!(w.pass(&v, &s, &[den()], evening).is_empty());
    }
}
