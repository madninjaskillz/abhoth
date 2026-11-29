//! What an avatar may do in Home Assistant (AVATARS.md 7): it acts in its own area, asks first
//! (a spoken yes) in other rooms, and only reads entities in no room; locks, alarms and covers
//! always ask, except blinds and curtains in its own room. Playing media in a named room acts
//! straight away (tools.rs). The tool set's mode applies too, and the stricter of the two wins.

use orca_core::agent::tool_sets::ToolMode;

use crate::ha::{Entity, HaView};

/// Domains whose actions need a spoken confirmation (covers: see [`FREE_COVER_CLASSES`]).
pub const ASK_DOMAINS: [&str; 3] = ["lock", "alarm_control_panel", "cover"];

/// Domains an avatar can act on at all (in its own room).
pub const CONTROL_DOMAINS: [&str; 18] = [
    "light",
    "switch",
    "fan",
    "media_player",
    "climate",
    "cover",
    "lock",
    "alarm_control_panel",
    "scene",
    "script",
    "input_boolean",
    "humidifier",
    "vacuum",
    "water_heater",
    "button",
    "input_button",
    "siren",
    "valve",
];

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Allow,
    /// Ask first; the text is the question to speak.
    Ask(String),
    /// Refused; the text says why (spoken to the person).
    Deny(String),
}

/// Cover device classes that move freely in the avatar's own room (blinds, curtains and the like);
/// garage doors, gates, doors and other covers still Ask.
pub const FREE_COVER_CLASSES: [&str; 5] = ["blind", "curtain", "shade", "shutter", "awning"];

/// Does this entity always need a spoken yes, wherever it is?
fn always_ask(e: &Entity, own_room: bool) -> bool {
    match e.domain.as_str() {
        "lock" | "alarm_control_panel" => true,
        "cover" => {
            let class = e
                .attributes
                .get("device_class")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            !(own_room && FREE_COVER_CLASSES.contains(&class))
        }
        _ => false,
    }
}

/// May the avatar in `area` call `service` on `e`, with the tool in mode `mode`? (AVATARS.md 7:
/// its own room acts; another room asks first; no room is read only; locks, alarms and covers
/// other than its own blinds and curtains always ask.)
pub fn control(view: &HaView, area: &str, e: &Entity, service: &str, mode: ToolMode) -> Decision {
    if mode == ToolMode::Off {
        return Decision::Deny("I'm not allowed to control devices.".into());
    }
    if !CONTROL_DOMAINS.contains(&e.domain.as_str()) {
        return Decision::Deny(format!("I can't control {}.", e.name));
    }
    let verb = service.replace('_', " ");
    let own = match e.area.as_deref() {
        Some(a) if a == area => true,
        Some(a) => {
            return Decision::Ask(format!(
                "{name} is in the {room}. Do you want me to {verb} {name}?",
                name = e.name,
                room = view.area_name(a)
            ));
        }
        None => {
            return Decision::Deny(format!(
                "{} isn't in any room, so I can only read it.",
                e.name
            ));
        }
    };
    if always_ask(e, own) {
        return Decision::Ask(format!("Do you want me to {verb} {}?", e.name));
    }
    if mode == ToolMode::Ask {
        return Decision::Ask(format!("Shall I {verb} {}?", e.name));
    }
    Decision::Allow
}

/// Reading is allowed anywhere (the tool set can still switch reading off).
pub fn read(mode: ToolMode) -> bool {
    mode != ToolMode::Off
}

/// Is this a yes to a pending question?
pub fn is_yes(text: &str) -> bool {
    let t = crate::ha::norm(text);
    let t = t.trim_start_matches("uh ").trim_start_matches("um ");
    [
        "yes",
        "yeah",
        "yep",
        "yup",
        "sure",
        "ok",
        "okay",
        "do it",
        "go ahead",
        "please",
        "confirm",
        "affirmative",
        "correct",
    ]
    .iter()
    .any(|y| t == *y || t.starts_with(&format!("{y} ")))
}

pub fn is_no(text: &str) -> bool {
    let t = crate::ha::norm(text);
    [
        "no",
        "nope",
        "don t",
        "dont",
        "cancel",
        "stop",
        "never mind",
        "nevermind",
        "no thanks",
    ]
    .iter()
    .any(|y| t == *y || t.starts_with(&format!("{y} ")))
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
                {"entity_id": "light.den", "area_id": "den"},
                {"entity_id": "light.kitchen", "area_id": "kitchen"},
                {"entity_id": "lock.front", "area_id": "den"},
                {"entity_id": "cover.blind", "area_id": "den"},
                {"entity_id": "cover.curtain", "area_id": "den"},
                {"entity_id": "cover.garage", "area_id": "den"},
                {"entity_id": "cover.plain", "area_id": "den"},
                {"entity_id": "cover.blind_kitchen", "area_id": "kitchen"},
                {"entity_id": "sensor.t", "area_id": "den"},
            ]),
            &json!([
                {"entity_id": "light.den", "state": "off", "attributes": {"friendly_name": "Den light"}},
                {"entity_id": "light.kitchen", "state": "off", "attributes": {"friendly_name": "Kitchen light"}},
                {"entity_id": "lock.front", "state": "locked", "attributes": {"friendly_name": "Front door"}},
                {"entity_id": "cover.blind", "state": "open", "attributes": {"friendly_name": "Blind", "device_class": "blind"}},
                {"entity_id": "cover.curtain", "state": "open", "attributes": {"friendly_name": "Curtain", "device_class": "curtain"}},
                {"entity_id": "cover.garage", "state": "closed", "attributes": {"friendly_name": "Garage door", "device_class": "garage"}},
                {"entity_id": "cover.plain", "state": "closed", "attributes": {"friendly_name": "Hatch"}},
                {"entity_id": "cover.blind_kitchen", "state": "open", "attributes": {"friendly_name": "Kitchen blind", "device_class": "blind"}},
                {"entity_id": "sensor.t", "state": "20", "attributes": {}},
                {"entity_id": "light.nowhere", "state": "off", "attributes": {}},
            ]),
        )
    }

    #[test]
    fn own_room_acts_other_rooms_ask() {
        let v = view();
        let e = |id: &str| v.entities[id].clone();
        assert_eq!(
            control(&v, "den", &e("light.den"), "turn_on", ToolMode::Allow),
            Decision::Allow
        );
        let d = control(&v, "den", &e("light.kitchen"), "turn_on", ToolMode::Allow);
        assert!(matches!(d, Decision::Ask(m) if m.contains("in the Kitchen")));
        assert!(matches!(
            control(&v, "den", &e("light.nowhere"), "turn_on", ToolMode::Allow),
            Decision::Deny(_)
        ));
        assert!(matches!(
            control(&v, "den", &e("sensor.t"), "turn_on", ToolMode::Allow),
            Decision::Deny(_)
        ));
    }

    #[test]
    fn locks_alarms_and_other_covers_ask_own_blinds_move() {
        let v = view();
        for id in [
            "lock.front",
            "cover.garage",
            "cover.blind_kitchen",
            "cover.plain",
        ] {
            let d = control(&v, "den", &v.entities[id], "open_cover", ToolMode::Allow);
            assert!(matches!(d, Decision::Ask(_)), "{id}");
        }
        for id in ["cover.blind", "cover.curtain"] {
            let d = control(&v, "den", &v.entities[id], "close_cover", ToolMode::Allow);
            assert_eq!(d, Decision::Allow, "{id}");
        }
        // a tool set that asks makes everything ask; off refuses
        assert!(matches!(
            control(
                &v,
                "den",
                &v.entities["light.den"],
                "turn_on",
                ToolMode::Ask
            ),
            Decision::Ask(_)
        ));
        assert!(matches!(
            control(
                &v,
                "den",
                &v.entities["light.den"],
                "turn_on",
                ToolMode::Off
            ),
            Decision::Deny(_)
        ));
    }

    #[test]
    fn yes_and_no() {
        assert!(is_yes("Yes please"));
        assert!(is_yes("ok"));
        assert!(!is_yes("yesterday"));
        assert!(is_no("No."));
        assert!(is_no("don't"));
        assert!(!is_no("now"));
    }
}
