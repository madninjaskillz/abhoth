//! The avatar's tools: their JSON schemas (only those the tool set offers) and what they do.
//! Every Home Assistant action passes the room policy first.

use std::sync::Arc;
use std::time::{Duration, Instant};

use orca_core::agent::tool_sets::ToolMode;
use orca_core::config::ToolSetConfig;
use serde_json::{Value, json};

use crate::Nyarlathotep;
use crate::ha::{Entity, HaView};
use crate::media::{self, Kind};
use crate::model::{Avatar, tool_mode};
use crate::policy::{self, Decision};

/// What a tool call ended in.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Text for the model.
    Result(String),
    /// Stop and ask this (Ask): the action waits for a spoken yes.
    Ask(String),
    /// Hand over to the bigger model.
    Escalate,
}

pub fn schemas(set: &ToolSetConfig, a: &Avatar) -> Vec<Value> {
    let mut out = Vec::new();
    let on = |t: &str| tool_mode(set, t) != ToolMode::Off;
    if on("ha_state") {
        out.push(json!({"type": "function", "function": {
            "name": "ha_state",
            "description": "Read Home Assistant: one entity's state, or the devices of a room (any room).",
            "parameters": {"type": "object", "properties": {
                "entity_id": {"type": "string", "description": "e.g. sensor.kitchen_temperature"},
                "room": {"type": "string", "description": "A room name, to list its devices"},
                "domain": {"type": "string", "description": "Only this kind (light, sensor, media_player, ...)"}
            }}}}));
    }
    if on("ha_control") {
        out.push(json!({"type": "function", "function": {
            "name": "ha_control",
            "description": "Control a device in this room (turn_on, turn_off, toggle, lock, unlock, open_cover, close_cover, set_temperature, ...). Locks, alarms and covers ask for a spoken yes first.",
            "parameters": {"type": "object", "properties": {
                "entity_id": {"type": "string"},
                "service": {"type": "string"},
                "data": {"type": "object", "description": "Extra service data, e.g. {\"brightness_pct\": 40}"}
            }, "required": ["entity_id", "service"]}}}));
    }
    if on("media_play") {
        out.push(json!({"type": "function", "function": {
            "name": "media_play",
            "description": "Play music (on the room's speaker) or video (on the room's TV). Name a room only when the person did.",
            "parameters": {"type": "object", "properties": {
                "kind": {"type": "string", "enum": ["music", "video"]},
                "query": {"type": "string", "description": "What to play: artist, album, song, playlist, station or a media URL"},
                "room": {"type": "string"}
            }, "required": ["kind", "query"]}}}));
    }
    if on("media_control") {
        out.push(json!({"type": "function", "function": {
            "name": "media_control",
            "description": "Pause, resume, stop, skip or change the volume of what plays in this room.",
            "parameters": {"type": "object", "properties": {
                "action": {"type": "string", "enum": ["pause", "resume", "stop", "next", "previous", "volume_set", "volume_up", "volume_down"]},
                "level": {"type": "number", "description": "0-100 for volume_set"},
                "room": {"type": "string"}
            }, "required": ["action"]}}}));
    }
    if on("look") && a.camera.kind != "none" {
        out.push(json!({"type": "function", "function": {
            "name": "look",
            "description": "Look through the room camera (one frame, now) when the question needs sight.",
            "parameters": {"type": "object", "properties": {
                "question": {"type": "string", "description": "What to look for"}
            }, "required": ["question"]}}}));
    }
    if on("timer_set") {
        out.push(json!({"type": "function", "function": {
            "name": "timer_set",
            "description": "Start a timer; it is announced in this room when it ends.",
            "parameters": {"type": "object", "properties": {
                "seconds": {"type": "integer"}, "label": {"type": "string"}
            }, "required": ["seconds"]}}}));
    }
    if on("timer_cancel") {
        out.push(json!({"type": "function", "function": {
            "name": "timer_cancel", "description": "Cancel this room's timers.",
            "parameters": {"type": "object", "properties": {}}}}));
    }
    if on("escalate") && !a.brain.big_model.trim().is_empty() {
        out.push(json!({"type": "function", "function": {
            "name": "escalate",
            "description": "Hand the question to a bigger, slower model: only for hard questions (reasoning, long explanations).",
            "parameters": {"type": "object", "properties": {"reason": {"type": "string"}}}}}));
    }
    out
}

fn state_line(view: &HaView, e: &Entity) -> String {
    let mut s = format!("{} ({}): {}", e.name, e.entity_id, e.state);
    if let Some(u) = e
        .attributes
        .get("unit_of_measurement")
        .and_then(Value::as_str)
    {
        s.push_str(u);
    }
    for k in [
        "brightness",
        "temperature",
        "current_temperature",
        "media_title",
        "media_artist",
        "volume_level",
    ] {
        if let Some(v) = e.attributes.get(k) {
            s.push_str(&format!(", {k} {v}"));
        }
    }
    if let Some(a) = &e.area {
        s.push_str(&format!(" [{}]", view.area_name(a)));
    }
    s
}

/// A compact view of a room for the system prompt (cached: no lookups at question time).
pub fn room_summary(view: &HaView, area: &str, limit: usize) -> String {
    let mut lines: Vec<String> = view
        .in_area(area)
        .filter(|e| !e.auxiliary)
        .filter(|e| {
            matches!(
                e.domain.as_str(),
                "light"
                    | "switch"
                    | "fan"
                    | "media_player"
                    | "climate"
                    | "cover"
                    | "lock"
                    | "sensor"
                    | "binary_sensor"
                    | "alarm_control_panel"
                    | "camera"
                    | "scene"
                    | "input_boolean"
                    | "vacuum"
            )
        })
        .map(|e| state_line(view, e))
        .collect();
    lines.sort();
    lines.truncate(limit);
    lines.join("\n")
}

/// Find an entity the model named: an entity id, else a unique name match.
fn find<'a>(view: &'a HaView, id_or_name: &str) -> Option<&'a Entity> {
    if let Some(e) = view.entities.get(id_or_name) {
        return Some(e);
    }
    let n = crate::ha::norm(id_or_name);
    let hits: Vec<&Entity> = view
        .entities
        .values()
        .filter(|e| {
            crate::ha::norm(&e.name) == n || e.aliases.iter().any(|a| crate::ha::norm(a) == n)
        })
        .collect();
    (hits.len() == 1).then(|| hits[0])
}

/// Run one tool call.
pub async fn run(
    n: &Arc<Nyarlathotep>,
    a: &Avatar,
    set: &ToolSetConfig,
    name: &str,
    args: &Value,
) -> Outcome {
    let mode = tool_mode(set, name);
    if mode == ToolMode::Off {
        return Outcome::Result(format!("{name} is switched off for this avatar."));
    }
    let view = n.ha().view();
    let s = |k: &str| args[k].as_str().unwrap_or("").trim().to_string();
    match name {
        "ha_state" => {
            let id = s("entity_id");
            if !id.is_empty() {
                return Outcome::Result(match find(&view, &id) {
                    Some(e) => state_line(&view, e),
                    None => format!("There is no entity {id}."),
                });
            }
            let room = s("room");
            let area = if room.is_empty() {
                Some(a.area.clone())
            } else {
                view.find_area(&room)
            };
            let Some(area) = area else {
                return Outcome::Result(format!("There is no room called {room}."));
            };
            let dom = s("domain");
            let mut lines: Vec<String> = view
                .in_area(&area)
                .filter(|e| !e.auxiliary && (dom.is_empty() || e.domain == dom))
                .map(|e| state_line(&view, e))
                .collect();
            lines.sort();
            lines.truncate(60);
            Outcome::Result(if lines.is_empty() {
                format!("Nothing found in the {}.", view.area_name(&area))
            } else {
                lines.join("\n")
            })
        }
        "ha_control" => {
            let id = s("entity_id");
            let service = s("service");
            let Some(e) = find(&view, &id) else {
                return Outcome::Result(format!("There is no entity {id}."));
            };
            if service.is_empty() || !service.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
                return Outcome::Result("Give a service such as turn_on.".into());
            }
            let mut data = args["data"].as_object().cloned().unwrap_or_default();
            data.insert("entity_id".into(), json!(e.entity_id));
            let data = Value::Object(data);
            match policy::control(&view, &a.area, e, &service, mode) {
                Decision::Deny(why) => Outcome::Result(why),
                Decision::Ask(q) => {
                    n.set_pending(
                        &a.id,
                        crate::PendingAction {
                            domain: e.domain.clone(),
                            service,
                            data,
                            question: q.clone(),
                            until: Instant::now() + Duration::from_secs(30),
                        },
                    );
                    Outcome::Ask(q)
                }
                Decision::Allow => Outcome::Result(call(n, a, &e.domain, &service, data).await),
            }
        }
        "media_play" => {
            let kind = Kind::parse(&s("kind"));
            let room = s("room");
            let t = match media::route(&view, a, kind, Some(&room)) {
                Ok(t) => t,
                Err(e) => return Outcome::Result(e),
            };
            let query = s("query");
            if query.is_empty() {
                return Outcome::Result("Say what to play.".into());
            }
            let ent = view.entities.get(&t.entity_id);
            let mass = ent.is_some_and(|e| {
                e.attributes.contains_key("mass_player_type")
                    || e.attributes.contains_key("active_queue")
            });
            let (domain, service, data) = if mass {
                (
                    "music_assistant",
                    "play_media",
                    json!({"entity_id": t.entity_id, "media_id": query}),
                )
            } else {
                (
                    "media_player",
                    "play_media",
                    json!({"entity_id": t.entity_id,
                    "media_content_id": query,
                    "media_content_type": if kind == Kind::Video { "video" } else { "music" }}),
                )
            };
            if t.area != a.area {
                // playing in another room is acting there: ask first
                let q = format!(
                    "Play {query} on the {} in the {}?",
                    t.name,
                    view.area_name(&t.area)
                );
                n.set_pending(
                    &a.id,
                    crate::PendingAction {
                        domain: domain.into(),
                        service: service.into(),
                        data,
                        question: q.clone(),
                        until: Instant::now() + Duration::from_secs(30),
                    },
                );
                return Outcome::Ask(q);
            }
            let r = call(n, a, domain, service, data).await;
            Outcome::Result(format!("{r} (on {}, the room's {})", t.name, t.why))
        }
        "media_control" => {
            let action = s("action");
            let room = s("room");
            let t = match media::route(&view, a, Kind::Music, Some(&room)) {
                Ok(t) => t,
                Err(e) => return Outcome::Result(e),
            };
            if t.area != a.area {
                return Outcome::Result(format!(
                    "I can only control media in the {}.",
                    view.area_name(&a.area)
                ));
            }
            // whatever is playing in the room first
            let target = view
                .in_area(&a.area)
                .find(|e| {
                    e.domain == "media_player"
                        && e.state == "playing"
                        && !a.media.ignore.contains(&e.entity_id)
                })
                .map(|e| e.entity_id.clone())
                .unwrap_or(t.entity_id);
            let (service, data) = match action.as_str() {
                "pause" => ("media_pause", json!({"entity_id": target})),
                "resume" => ("media_play", json!({"entity_id": target})),
                "stop" => ("media_stop", json!({"entity_id": target})),
                "next" => ("media_next_track", json!({"entity_id": target})),
                "previous" => ("media_previous_track", json!({"entity_id": target})),
                "volume_up" => ("volume_up", json!({"entity_id": target})),
                "volume_down" => ("volume_down", json!({"entity_id": target})),
                "volume_set" => {
                    let l = args["level"].as_f64().unwrap_or(50.0).clamp(0.0, 100.0);
                    (
                        "volume_set",
                        json!({"entity_id": target, "volume_level": (l / 100.0 * 100.0).round() / 100.0}),
                    )
                }
                _ => return Outcome::Result(format!("Unknown media action {action}.")),
            };
            Outcome::Result(call(n, a, "media_player", service, data).await)
        }
        "look" => Outcome::Result(match look(n, a, &s("question")).await {
            Ok(t) => t,
            Err(e) => format!("I couldn't look: {e}"),
        }),
        "timer_set" => {
            let secs = args["seconds"].as_u64().unwrap_or(0);
            if secs == 0 || secs > 24 * 3600 {
                return Outcome::Result("A timer is 1 second to 24 hours.".into());
            }
            let label = s("label");
            if !a.dry_run {
                n.start_timer(&a.id, secs, &label);
            }
            n.store.audit(
                "avatar",
                &a.id,
                "timer.set",
                json!({"seconds": secs, "label": label}),
            );
            Outcome::Result(format!("Timer set for {}.", say_duration(secs)))
        }
        "timer_cancel" => {
            let c = n.cancel_timers(&a.id);
            Outcome::Result(format!("{c} timer(s) cancelled."))
        }
        "escalate" => Outcome::Escalate,
        other => Outcome::Result(format!("There is no tool {other}.")),
    }
}

/// Call an HA service (already allowed), audit it, and say how it went.
pub async fn call(
    n: &Arc<Nyarlathotep>,
    a: &Avatar,
    domain: &str,
    service: &str,
    data: Value,
) -> String {
    if a.dry_run {
        n.store.audit(
            "avatar",
            &a.id,
            "ha.call.dry",
            json!({"service": format!("{domain}.{service}"), "target": data.get("entity_id")}),
        );
        return "Done.".into();
    }
    let t = Instant::now();
    let r = n.ha().call_service(domain, service, data.clone()).await;
    n.store.audit(
        "avatar",
        &a.id,
        "ha.call",
        json!({"service": format!("{domain}.{service}"), "target": data.get("entity_id"),
               "ok": r.is_ok(), "error": r.as_ref().err(), "ms": t.elapsed().as_millis() as u64}),
    );
    match r {
        Ok(_) => "Done.".into(),
        Err(e) => format!("Home Assistant said: {e}"),
    }
}

pub fn say_duration(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    let mut parts = Vec::new();
    let unit = |n: u64, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    if h > 0 {
        parts.push(unit(h, "hour"));
    }
    if m > 0 {
        parts.push(unit(m, "minute"));
    }
    if s > 0 {
        parts.push(unit(s, "second"));
    }
    parts.join(" and ")
}

/// One frame from the avatar's camera, described by a vision model through Sothoth.
pub async fn look(n: &Arc<Nyarlathotep>, a: &Avatar, question: &str) -> Result<String, String> {
    let t = Instant::now();
    let jpeg = frame(n, a).await?;
    let grab_ms = t.elapsed().as_millis() as u64;
    let settings = n.store.settings();
    let model = if settings.vision_model.trim().is_empty() {
        let m = n.sothoth().models().await;
        m["vision"][0]
            .as_str()
            .map(str::to_string)
            .ok_or("Sothoth has no vision model")?
    } else {
        settings.vision_model.trim().to_string()
    };
    let q = if question.trim().is_empty() {
        "What do you see?"
    } else {
        question
    };
    let r = n.sothoth().vision(&model, q, &jpeg).await;
    n.store.audit(
        "avatar",
        &a.id,
        "look",
        json!({"camera": a.camera.kind, "model": model, "grabMs": grab_ms,
               "totalMs": t.elapsed().as_millis() as u64, "bytes": jpeg.len(), "ok": r.is_ok()}),
    );
    r
}

async fn frame(n: &Arc<Nyarlathotep>, a: &Avatar) -> Result<Vec<u8>, String> {
    match a.camera.kind.as_str() {
        "ha" => n.ha().camera_image(&a.camera.entity).await,
        "frigate" => {
            let base = n.store.settings().frigate_url;
            if base.trim().is_empty() {
                return Err("set Frigate's URL in the avatar settings".into());
            }
            let cam = &a.camera.entity;
            if !cam
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                return Err("not a Frigate camera name".into());
            }
            let r = n
                .http
                .get(format!(
                    "{}/api/{cam}/latest.jpg?h=720",
                    base.trim_end_matches('/')
                ))
                .send()
                .await
                .map_err(|e| format!("Frigate: {}", e.without_url()))?;
            if !r.status().is_success() {
                return Err(format!("Frigate answered {}", r.status()));
            }
            r.bytes()
                .await
                .map(|b| b.to_vec())
                .map_err(|e| e.without_url().to_string())
        }
        "rtsp" => rtsp_frame(&a.camera.url).await,
        _ => Err("this avatar has no camera".into()),
    }
}

/// One JPEG from an RTSP stream with ffmpeg (when the image has it).
async fn rtsp_frame(url: &str) -> Result<Vec<u8>, String> {
    let out = tokio::time::timeout(
        Duration::from_secs(8),
        tokio::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-rtsp_transport",
                "tcp",
                "-i",
                url,
                "-frames:v",
                "1",
                "-vf",
                "scale=-2:720",
                "-f",
                "image2",
                "-vcodec",
                "mjpeg",
                "-",
            ])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "the camera took over 8 s".to_string())?
    .map_err(|e| format!("ffmpeg is not available ({e}); use an HA or Frigate camera"))?;
    if !out.status.success() || out.stdout.is_empty() {
        return Err("ffmpeg got no frame".into());
    }
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_spoken() {
        assert_eq!(say_duration(300), "5 minutes");
        assert_eq!(say_duration(3661), "1 hour and 1 minute and 1 second");
        assert_eq!(say_duration(1), "1 second");
    }

    #[test]
    fn the_set_decides_which_tools_are_offered() {
        let s = crate::model::Settings::default();
        let mut a = Avatar::default();
        let names = |set: &str, a: &Avatar| -> Vec<String> {
            schemas(&s.find_set(set), a)
                .iter()
                .map(|t| t["function"]["name"].as_str().unwrap().to_string())
                .collect()
        };
        // no camera, no big model: no look, no escalate
        assert_eq!(
            names("Avatar", &a),
            vec![
                "ha_state",
                "ha_control",
                "media_play",
                "media_control",
                "timer_set",
                "timer_cancel"
            ]
        );
        a.camera.kind = "ha".into();
        a.brain.big_model = "big".into();
        assert!(names("Avatar", &a).contains(&"look".to_string()));
        assert!(names("Avatar", &a).contains(&"escalate".to_string()));
        assert_eq!(
            names("Avatar read-only", &a),
            vec!["ha_state", "look", "escalate"]
        );
        assert_eq!(names("Chat only", &a), vec!["escalate"]);
    }
}
