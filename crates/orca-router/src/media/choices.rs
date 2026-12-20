//! `GET /v1/abhoth/engines[?kind=image|tts|stt|music|video]`: the media engines a client may
//! prefer (prefer.rs), per kind, with a friendly label and a live status, for a client's
//! "which engine" dropdowns:
//!
//! ```json
//! { "object": "engine_choices", "header": "x-abhoth-prefer",
//!   "kinds": [ { "kind": "image", "label": "Image", "choices": [
//!     { "id": "deepthought/C/comfyui", "label": "ComfyUI on DeepThought (card C)",
//!       "server": "deepthought", "card": "C", "engine": "comfyui", "bridge": false,
//!       "status": "up" } ] } ] }
//! ```
//!
//! `id` is the value to send in `x-abhoth-prefer`. `status`: `up` (it takes connections, or its
//! bridge is connected), `down` (refused, or its bridge is offline or disabled), `cooling` (it
//! failed a request in the last 30 s). The order is the router's own (DeepThought first, then
//! the bridges by priority). LLMs and embeddings are not listed: the model picker places those.

use std::time::Duration;

use serde_json::{Value, json};

use super::place::{self, Target, api_of};
use crate::bridges::{self, Upstream};
use crate::control::schema::{ControlConfig, DeviceKind, ExecKind, ModelKind};

/// The kinds a preference applies to (the media routes').
pub const KINDS: [ModelKind; 5] = [
    ModelKind::Image,
    ModelKind::Video,
    ModelKind::Tts,
    ModelKind::Stt,
    ModelKind::Music,
];

pub fn kind_label(k: ModelKind) -> &'static str {
    match k {
        ModelKind::Image => "Image",
        ModelKind::Video => "Video",
        ModelKind::Tts => "Speech",
        ModelKind::Stt => "Transcription",
        ModelKind::Music => "Music",
        ModelKind::Embedding => "Embedding",
        ModelKind::Llm => "Chat",
    }
}

/// An engine's display name: its `title`, else its catalog kind's usual name.
pub fn engine_label(c: &ControlConfig, engine: &str) -> String {
    if let Some(e) = c.engines.get(engine)
        && !e.title.trim().is_empty()
    {
        return e.title.trim().to_string();
    }
    let base = crate::control::caps::caps(c, engine)
        .base
        .unwrap_or_else(|| engine.to_string());
    match base.as_str() {
        "comfyui" => "ComfyUI".into(),
        "sa3" => "Stable Audio 3".into(),
        "whisper" => "Whisper".into(),
        "kokoro" => "Kokoro".into(),
        "chatterbox" => "Chatterbox".into(),
        "image-api" => "Image API".into(),
        _ => engine.to_string(),
    }
}

fn server_label(c: &ControlConfig, server: &str) -> String {
    c.servers
        .get(server)
        .map(|s| s.title.trim())
        .filter(|t| !t.is_empty())
        .unwrap_or(server)
        .to_string()
}

/// One choosable target, before its status is known.
#[derive(Debug, Clone)]
pub struct Choice {
    pub kind: ModelKind,
    pub target: Target,
    pub label: String,
    /// Its bridge is connected and enabled (always true for servers the router reaches).
    pub reachable: bool,
}

/// Every card's engine for each of `kinds`, in the router's order (offline bridges last).
pub fn list(
    c: &ControlConfig,
    kinds: &[ModelKind],
    bridge_priority: &dyn Fn(&str) -> Option<i32>,
) -> Vec<Choice> {
    let mut out: Vec<Choice> = Vec::new();
    for kind in kinds {
        // video only with a recipe the router builds: no listing, no `make_video`
        if *kind == ModelKind::Video && !super::video::handles(c) {
            continue;
        }
        let mut ts: Vec<(Target, bool)> = Vec::new();
        for (card_id, card) in &c.cards {
            let Some(map) = &card.engines else { continue };
            let Some(server) = c.servers.get(&card.server) else {
                continue;
            };
            let bridge = server.exec == ExecKind::Bridge;
            let (priority, reachable) = if bridge {
                match bridge_priority(&card.server) {
                    Some(p) => (p, true),
                    None => (i32::MAX, false),
                }
            } else {
                (0, true)
            };
            for engine in map.get(kind.as_str()).into_iter().flatten() {
                let Some(e) = c.engines.get(engine) else {
                    continue;
                };
                let Some(port) = e.port.get(card_id).copied() else {
                    continue;
                };
                let Some(api) = api_of(c, engine) else {
                    continue;
                };
                let t = Target {
                    server: card.server.clone(),
                    card: card_id.clone(),
                    engine: engine.clone(),
                    api,
                    bridge,
                    priority,
                    port,
                };
                if !ts.iter().any(|(x, _)| x.key() == t.key()) {
                    ts.push((t, reachable));
                }
            }
        }
        ts.sort_by_key(|(t, r)| (!*r, t.bridge, t.priority));
        for (t, reachable) in &ts {
            let twins = ts
                .iter()
                .filter(|(x, _)| x.server == t.server && x.engine == t.engine)
                .count();
            let local = bridges::local_card(&t.server, &t.card);
            let cpu = c
                .cards
                .get(&t.card)
                .is_some_and(|k| k.device == DeviceKind::Cpu);
            let where_ = if t.bridge {
                if twins > 1 {
                    format!("Migo Bridge, card {local}")
                } else {
                    "Migo Bridge".into()
                }
            } else if cpu {
                "CPU".into()
            } else {
                format!("card {local}")
            };
            out.push(Choice {
                kind: *kind,
                label: format!(
                    "{} on {} ({where_})",
                    engine_label(c, &t.engine),
                    server_label(c, &t.server)
                ),
                target: t.clone(),
                reachable: *reachable,
            });
        }
    }
    out
}

/// `up` / `down` / `cooling`: a TCP connect for engines the router reaches itself (1.5 s),
/// the bridge's connection for the others.
async fn status(c: &ControlConfig, ch: &Choice) -> &'static str {
    if !ch.reachable {
        return "down";
    }
    if place::is_cooled(&ch.target) {
        return "cooling";
    }
    let t = &ch.target;
    match bridges::upstream_for(c, &t.server, &t.engine, &t.card) {
        Some(Upstream::Bridge { .. }) => "up",
        Some(Upstream::Http(base)) => {
            let addr = base.trim_start_matches("http://").to_string();
            match tokio::time::timeout(
                Duration::from_millis(1500),
                tokio::net::TcpStream::connect(addr),
            )
            .await
            {
                Ok(Ok(_)) => "up",
                _ => "down",
            }
        }
        None => "down",
    }
}

/// The status of each of `all`, probed concurrently.
pub async fn statuses(c: &ControlConfig, all: &[Choice]) -> Vec<&'static str> {
    futures_util::future::join_all(all.iter().map(|ch| status(c, ch))).await
}

/// The kinds `?kind=` asks for (all of [`KINDS`] without one).
pub fn kinds(kind: Option<&str>) -> Vec<ModelKind> {
    KINDS
        .iter()
        .copied()
        .filter(|k| kind.is_none_or(|w| w == k.as_str()))
        .collect()
}

/// The document for `all` (from [`list`]); statuses are probed concurrently.
pub async fn view(c: &ControlConfig, kinds: &[ModelKind], all: Vec<Choice>) -> Value {
    let statuses = futures_util::future::join_all(all.iter().map(|ch| status(c, ch))).await;
    let mut groups = Vec::new();
    for k in kinds {
        let choices: Vec<Value> = all
            .iter()
            .zip(&statuses)
            .filter(|(ch, _)| ch.kind == *k)
            .map(|(ch, s)| {
                let t = &ch.target;
                json!({"id": format!("{}/{}/{}", t.server, t.card, t.engine),
                       "label": ch.label, "server": t.server, "card": t.card,
                       "engine": t.engine, "bridge": t.bridge, "status": s})
            })
            .collect();
        if choices.is_empty() {
            continue;
        }
        groups.push(json!({"kind": k.as_str(), "label": kind_label(*k), "choices": choices}));
    }
    json!({"object": "engine_choices", "header": super::prefer::HEADER, "kinds": groups})
}
