//! What an avatar may do in Home Assistant (AVATARS.md 7): it acts in its own area and only
//! reads other rooms; locks, alarms and covers always Ask (a spoken yes first). The tool set's
//! mode applies too, and the stricter of the two wins.

use orca_core::agent::tool_sets::ToolMode;

use crate::ha::{Entity, HaView};

/// Domains whose actions always need a spoken confirmation.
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

/// May the avatar in `area` call `service` on `e`, with the tool in mode `mode`?
pub fn control(view: &HaView, area: &str, e: &Entity, service: &str, mode: ToolMode) -> Decision {
    if mode == ToolMode::Off {
        return Decision::Deny("I'm not allowed to control devices.".into());
    }
    if !CONTROL_DOMAINS.contains(&e.domain.as_str()) {
        return Decision::Deny(format!("I can't control {}.", e.name));
    }
    match e.area.as_deref() {
        Some(a) if a == area => {}
        Some(a) => {
            return Decision::Deny(format!(
                "{} is in the {}. I can only control things in the {}; I can tell you how it is.",
                e.name,
                view.area_name(a),
                view.area_name(area)
            ));
        }
        None => {
            return Decision::Deny(format!(
                "{} isn't in any room, so I can only read it.",
                e.name
            ));
        }
    }
    let verb = service.replace('_', " ");
    if ASK_DOMAINS.contains(&e.domain.as_str()) {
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
                {"entity_id": "sensor.t", "area_id": "den"},
            ]),
            &json!([
                {"entity_id": "light.den", "state": "off", "attributes": {"friendly_name": "Den light"}},
                {"entity_id": "light.kitchen", "state": "off", "attributes": {"friendly_name": "Kitchen light"}},
                {"entity_id": "lock.front", "state": "locked", "attributes": {"friendly_name": "Front door"}},
                {"entity_id": "cover.blind", "state": "open", "attributes": {"friendly_name": "Blind"}},
                {"entity_id": "sensor.t", "state": "20", "attributes": {}},
                {"entity_id": "light.nowhere", "state": "off", "attributes": {}},
            ]),
        )
    }

    #[test]
    fn own_room_acts_other_rooms_read() {
        let v = view();
        let e = |id: &str| v.entities[id].clone();
        assert_eq!(
            control(&v, "den", &e("light.den"), "turn_on", ToolMode::Allow),
            Decision::Allow
        );
        let d = control(&v, "den", &e("light.kitchen"), "turn_on", ToolMode::Allow);
        assert!(matches!(d, Decision::Deny(m) if m.contains("in the Kitchen")));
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
    fn locks_alarms_covers_always_ask() {
        let v = view();
        for id in ["lock.front", "cover.blind"] {
            let d = control(&v, "den", &v.entities[id], "unlock", ToolMode::Allow);
            assert!(matches!(d, Decision::Ask(_)), "{id}");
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
