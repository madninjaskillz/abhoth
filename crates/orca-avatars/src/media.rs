//! Media routing (AVATARS.md 8): music goes to the room's smart speaker, video to the room's
//! TV, and with neither, to the Voice PE. Naming a room ("in the kitchen") overrides the
//! avatar's own. Detection uses HA's device class and supported features; the avatar's
//! overrides (speaker, TV, ignore) win in its own room.

use crate::ha::{Entity, HaView};
use crate::model::Avatar;

/// `MediaPlayerEntityFeature.PLAY_MEDIA`.
pub const PLAY_MEDIA: u64 = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Music,
    Video,
}

impl Kind {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "video" | "tv" | "film" | "movie" | "show" => Self::Video,
            _ => Self::Music,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub entity_id: String,
    pub name: String,
    pub area: String,
    /// Why this one: "speaker", "tv", "voice", "override".
    pub why: &'static str,
}

/// The Voice PE's (any assist satellite's) own media players: those on a satellite's device.
fn satellite_players<'a>(view: &'a HaView, area: &'a str) -> Vec<&'a Entity> {
    let devices: Vec<&str> = view
        .in_area(area)
        .filter(|e| e.domain == "assist_satellite" && !e.device_id.is_empty())
        .map(|e| e.device_id.as_str())
        .collect();
    view.in_area(area)
        .filter(|e| e.domain == "media_player" && devices.contains(&e.device_id.as_str()))
        .collect()
}

fn playable(e: &Entity, ignore: &[String]) -> bool {
    e.domain == "media_player"
        && e.available()
        && e.features() & PLAY_MEDIA != 0
        && !ignore.contains(&e.entity_id)
}

/// Where `kind` plays for `avatar`, in `room` if one was named.
pub fn route(
    view: &HaView,
    avatar: &Avatar,
    kind: Kind,
    room: Option<&str>,
) -> Result<Target, String> {
    let area = match room.filter(|r| !r.trim().is_empty()) {
        Some(r) => view
            .find_area(r)
            .ok_or_else(|| format!("I don't know a room called {r}."))?,
        None => avatar.area.clone(),
    };
    let own = area == avatar.area;
    let ignore = &avatar.media.ignore;
    let mk = |e: &Entity, why| Target {
        entity_id: e.entity_id.clone(),
        name: e.name.clone(),
        area: area.clone(),
        why,
    };
    if own {
        let o = match kind {
            Kind::Music => &avatar.media.speaker,
            Kind::Video => &avatar.media.tv,
        };
        if !o.is_empty()
            && let Some(e) = view.entities.get(o)
        {
            return Ok(mk(e, "override"));
        }
    }
    let sats: Vec<String> = satellite_players(view, &area)
        .iter()
        .map(|e| e.entity_id.clone())
        .collect();
    let players: Vec<&Entity> = view
        .in_area(&area)
        .filter(|e| playable(e, ignore) && !sats.contains(&e.entity_id))
        .collect();
    let want = match kind {
        Kind::Music => "speaker",
        Kind::Video => "tv",
    };
    // the right class first; among those, the one doing something (on, idle, playing) first
    let mut best: Vec<&&Entity> = players
        .iter()
        .filter(|e| e.device_class() == Some(want))
        .collect();
    best.sort_by_key(|e| (e.state == "off", e.entity_id.clone()));
    if let Some(e) = best.first() {
        return Ok(mk(e, if kind == Kind::Music { "speaker" } else { "tv" }));
    }
    // music on a TV is fine when the room has no speaker (not video on a speaker)
    if kind == Kind::Music
        && let Some(e) = players.iter().find(|e| e.device_class() == Some("tv"))
    {
        return Ok(mk(e, "tv"));
    }
    if let Some(e) = satellite_players(view, &area)
        .into_iter()
        .find(|e| e.available() && !ignore.contains(&e.entity_id))
    {
        return Ok(mk(e, "voice"));
    }
    Err(format!(
        "There's nothing in the {} that can play {}.",
        view.area_name(&area),
        if kind == Kind::Music {
            "music"
        } else {
            "video"
        }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn house() -> HaView {
        HaView::build(
            &json!([{"area_id": "den", "name": "Den"}, {"area_id": "kitchen", "name": "Kitchen"}, {"area_id": "office", "name": "Office"}]),
            &json!([{"id": "pe", "area_id": "den"}, {"id": "tv", "area_id": "den"}, {"id": "sonos", "area_id": "kitchen"}, {"id": "pe2", "area_id": "office"}]),
            &json!([
                {"entity_id": "assist_satellite.pe", "device_id": "pe"},
                {"entity_id": "media_player.pe", "device_id": "pe"},
                {"entity_id": "media_player.den_tv", "device_id": "tv"},
                {"entity_id": "media_player.kitchen", "device_id": "sonos"},
                {"entity_id": "assist_satellite.pe2", "device_id": "pe2"},
                {"entity_id": "media_player.pe2", "device_id": "pe2"},
            ]),
            &json!([
                {"entity_id": "assist_satellite.pe", "state": "idle", "attributes": {}},
                {"entity_id": "media_player.pe", "state": "idle", "attributes": {"device_class": "speaker", "supported_features": 1200653, "friendly_name": "Den Voice"}},
                {"entity_id": "media_player.den_tv", "state": "idle", "attributes": {"device_class": "tv", "supported_features": 131840 | 512, "friendly_name": "Den TV"}},
                {"entity_id": "media_player.kitchen", "state": "playing", "attributes": {"device_class": "speaker", "supported_features": 8322623, "friendly_name": "Kitchen"}},
                {"entity_id": "assist_satellite.pe2", "state": "idle", "attributes": {}},
                {"entity_id": "media_player.pe2", "state": "idle", "attributes": {"device_class": "speaker", "supported_features": 1200653}},
            ]),
        )
    }

    fn den() -> Avatar {
        Avatar {
            id: "den".into(),
            area: "den".into(),
            ..Default::default()
        }
    }

    #[test]
    fn music_speaker_video_tv_else_voice() {
        let v = house();
        let a = den();
        // the den has a TV and the Voice PE but no speaker: music goes to the TV
        assert_eq!(
            route(&v, &a, Kind::Video, None).unwrap().entity_id,
            "media_player.den_tv"
        );
        assert_eq!(route(&v, &a, Kind::Music, None).unwrap().why, "tv");
        // naming a room overrides
        let k = route(&v, &a, Kind::Music, Some("the kitchen")).unwrap();
        assert_eq!(
            (k.entity_id.as_str(), k.why),
            ("media_player.kitchen", "speaker")
        );
        assert!(
            route(&v, &a, Kind::Video, Some("kitchen"))
                .unwrap_err()
                .contains("video")
        );
        // a room with only a Voice PE plays there
        let o = route(&v, &a, Kind::Music, Some("office")).unwrap();
        assert_eq!((o.entity_id.as_str(), o.why), ("media_player.pe2", "voice"));
        assert!(route(&v, &a, Kind::Music, Some("attic")).is_err());
    }

    #[test]
    fn overrides_and_ignore() {
        let v = house();
        let mut a = den();
        a.media.speaker = "media_player.pe".into();
        assert_eq!(route(&v, &a, Kind::Music, None).unwrap().why, "override");
        a.media.speaker.clear();
        a.media.ignore = vec!["media_player.den_tv".into()];
        assert_eq!(route(&v, &a, Kind::Music, None).unwrap().why, "voice");
        assert_eq!(route(&v, &a, Kind::Video, None).unwrap().why, "voice");
    }
}
