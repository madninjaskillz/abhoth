//! A fake Home Assistant (WebSocket API, the camera proxy) and a fake Sothoth (streamed chat
//! with scripted tool calls, speech, transcription, model lists) on loopback ports, for the
//! tests and the admin demo. Nothing here talks to a real house or model.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use serde_json::{Value, json};
use tokio::sync::broadcast;

pub const HA_TOKEN: &str = "fake-ha-token";

/// The fake house: a den (Voice PE, TV, lamp, ceiling light, door lock, blind, camera), a
/// kitchen (speaker, light) and an office (another Voice PE).
pub struct FakeHa {
    pub areas: Value,
    pub devices: Value,
    pub entities: Value,
    pub states: Mutex<Vec<Value>>,
    /// Every call_service received: {domain, service, target, service_data}.
    pub calls: Mutex<Vec<Value>>,
    /// Every camera frame fetched through the camera proxy (the entity ids).
    pub frames: Mutex<Vec<String>>,
    events: broadcast::Sender<Value>,
}

impl FakeHa {
    pub fn house() -> Arc<Self> {
        let (events, _) = broadcast::channel(64);
        Arc::new(Self {
            areas: json!([
                {"area_id": "den", "name": "Den"},
                {"area_id": "kitchen", "name": "Kitchen"},
                {"area_id": "office", "name": "Office"},
            ]),
            devices: json!([
                {"id": "pe", "area_id": "den", "model": "Home Assistant Voice PE"},
                {"id": "tv", "area_id": "den", "model": "Renderer"},
                {"id": "sonos", "area_id": "kitchen", "model": "One SL"},
                {"id": "pe2", "area_id": "office", "model": "Home Assistant Voice PE"},
                {"id": "frigate", "area_id": "den", "model": "Frigate"},
            ]),
            entities: json!([
                {"entity_id": "assist_satellite.den_voice", "device_id": "pe"},
                {"entity_id": "media_player.den_voice", "device_id": "pe"},
                {"entity_id": "media_player.den_tv", "device_id": "tv"},
                {"entity_id": "light.den_lamp", "area_id": "den", "aliases": ["reading light"]},
                {"entity_id": "light.den_ceiling", "area_id": "den"},
                {"entity_id": "lock.den_door", "area_id": "den"},
                {"entity_id": "cover.den_blind", "area_id": "den"},
                {"entity_id": "sensor.den_temperature", "area_id": "den"},
                {"entity_id": "camera.den_camera", "device_id": "frigate"},
                {"entity_id": "media_player.kitchen", "device_id": "sonos"},
                {"entity_id": "light.kitchen", "area_id": "kitchen"},
                {"entity_id": "assist_satellite.office_voice", "device_id": "pe2"},
                {"entity_id": "media_player.office_voice", "device_id": "pe2"},
                {"entity_id": "binary_sensor.kitchen_person_occupancy", "area_id": "kitchen"},
                {"entity_id": "binary_sensor.kitchen_dog_occupancy", "area_id": "kitchen"},
            ]),
            states: Mutex::new(vec![
                json!({"entity_id": "assist_satellite.den_voice", "state": "idle", "attributes": {"friendly_name": "Den Voice", "supported_features": 3}}),
                json!({"entity_id": "media_player.den_voice", "state": "idle", "attributes": {"friendly_name": "Den Voice speaker", "device_class": "speaker", "supported_features": 1200653}}),
                json!({"entity_id": "media_player.den_tv", "state": "idle", "attributes": {"friendly_name": "Den TV", "device_class": "tv", "supported_features": 152461, "volume_level": 0.3}}),
                json!({"entity_id": "light.den_lamp", "state": "off", "attributes": {"friendly_name": "Den lamp"}}),
                json!({"entity_id": "light.den_ceiling", "state": "off", "attributes": {"friendly_name": "Den ceiling light"}}),
                json!({"entity_id": "lock.den_door", "state": "locked", "attributes": {"friendly_name": "Den door"}}),
                json!({"entity_id": "cover.den_blind", "state": "open", "attributes": {"friendly_name": "Den blind"}}),
                json!({"entity_id": "sensor.den_temperature", "state": "20.5", "attributes": {"friendly_name": "Den temperature", "unit_of_measurement": "°C"}}),
                json!({"entity_id": "camera.den_camera", "state": "recording", "attributes": {"friendly_name": "Den camera"}}),
                json!({"entity_id": "camera.drive_camera", "state": "recording", "attributes": {"friendly_name": "Drive camera"}}),
                json!({"entity_id": "media_player.kitchen", "state": "playing", "attributes": {"friendly_name": "Kitchen", "device_class": "speaker", "supported_features": 8322623}}),
                json!({"entity_id": "light.kitchen", "state": "on", "attributes": {"friendly_name": "Kitchen light"}}),
                json!({"entity_id": "assist_satellite.office_voice", "state": "idle", "attributes": {"friendly_name": "Office Voice"}}),
                json!({"entity_id": "media_player.office_voice", "state": "idle", "attributes": {"friendly_name": "Office Voice speaker", "device_class": "speaker", "supported_features": 1200653}}),
                json!({"entity_id": "binary_sensor.kitchen_person_occupancy", "state": "off", "last_changed": "2026-11-29T08:00:00Z", "attributes": {"friendly_name": "Kitchen person", "device_class": "occupancy"}}),
                json!({"entity_id": "binary_sensor.kitchen_dog_occupancy", "state": "on", "attributes": {"friendly_name": "Kitchen dog", "device_class": "occupancy"}}),
            ]),
            calls: Mutex::new(Vec::new()),
            frames: Mutex::new(Vec::new()),
            events,
        })
    }

    pub fn calls(&self) -> Vec<Value> {
        self.calls.lock().unwrap().clone()
    }

    pub fn state(&self, id: &str) -> Option<String> {
        self.states
            .lock()
            .unwrap()
            .iter()
            .find(|s| s["entity_id"] == id)
            .and_then(|s| s["state"].as_str().map(str::to_string))
    }

    /// Change a state and tell subscribers (as HA's state_changed).
    pub fn set_state(&self, id: &str, state: &str) {
        let mut g = self.states.lock().unwrap();
        if let Some(s) = g.iter_mut().find(|s| s["entity_id"] == id) {
            s["state"] = json!(state);
            s["last_changed"] = json!(chrono::Utc::now().to_rfc3339());
            let ev = json!({"event_type": "state_changed", "data": {"entity_id": id, "new_state": s.clone()}});
            let _ = self.events.send(ev);
        }
    }

    fn apply(&self, domain: &str, service: &str, target: &Value) {
        let ids: Vec<String> = match target {
            Value::String(s) => vec![s.clone()],
            Value::Array(a) => a
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
            _ => vec![],
        };
        let new = match (domain, service) {
            (_, "turn_on") => "on",
            (_, "turn_off") => "off",
            ("lock", "unlock") => "unlocked",
            ("lock", "lock") => "locked",
            ("media_player", "media_pause") => "paused",
            ("media_player", "media_play" | "play_media") => "playing",
            ("media_player", "media_stop") => "idle",
            _ => return,
        };
        for id in ids {
            self.set_state(&id, new);
        }
    }

    /// Serve on 127.0.0.1 (a free port); returns the base URL.
    pub async fn serve(self: &Arc<Self>) -> String {
        let app = Router::new()
            .route("/api/websocket", any(ha_ws))
            .route("/api/camera_proxy/{entity}", get(ha_camera))
            .with_state(self.clone());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = l.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(l, app).await;
        });
        format!("http://{addr}")
    }
}

/// A 1x1 JPEG.
pub const JPEG: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10, b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0, 0xFF,
    0xD9,
];

async fn ha_camera(State(ha): State<Arc<FakeHa>>, headers: HeaderMap, uri: Uri) -> Response {
    let ok = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == format!("Bearer {HA_TOKEN}"));
    if !ok {
        return (axum::http::StatusCode::UNAUTHORIZED, "no").into_response();
    }
    let entity = uri.path().rsplit('/').next().unwrap_or("").to_string();
    if entity != "camera.den_camera" && entity != "camera.drive_camera" {
        return (axum::http::StatusCode::NOT_FOUND, "no camera").into_response();
    }
    ha.frames.lock().unwrap().push(entity);
    ([("content-type", "image/jpeg")], JPEG.to_vec()).into_response()
}

async fn ha_ws(State(ha): State<Arc<FakeHa>>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |s| ha_session(ha, s))
}

async fn ha_session(ha: Arc<FakeHa>, mut s: WebSocket) {
    let send = |v: Value| Message::Text(v.to_string().into());
    if s.send(send(
        json!({"type": "auth_required", "ha_version": "2026.11.0"}),
    ))
    .await
    .is_err()
    {
        return;
    }
    let Some(Ok(Message::Text(t))) = s.recv().await else {
        return;
    };
    let v: Value = serde_json::from_str(&t).unwrap_or_default();
    if v["access_token"] != HA_TOKEN {
        let _ = s
            .send(send(
                json!({"type": "auth_invalid", "message": "bad token"}),
            ))
            .await;
        return;
    }
    let _ = s
        .send(send(json!({"type": "auth_ok", "ha_version": "2026.11.0"})))
        .await;
    let mut events = ha.events.subscribe();
    let mut sub: Option<u64> = None;
    loop {
        tokio::select! {
            m = s.recv() => {
                let Some(Ok(Message::Text(t))) = m else { return };
                let v: Value = serde_json::from_str(&t).unwrap_or_default();
                let id = v["id"].as_u64().unwrap_or(0);
                let ok = |r: Value| send(json!({"id": id, "type": "result", "success": true, "result": r}));
                let reply = match v["type"].as_str().unwrap_or("") {
                    "config/area_registry/list" => ok(ha.areas.clone()),
                    "config/device_registry/list" => ok(ha.devices.clone()),
                    "config/entity_registry/list" => ok(ha.entities.clone()),
                    "get_states" => ok(json!(ha.states.lock().unwrap().clone())),
                    "subscribe_events" => {
                        if v["event_type"] == "state_changed" { sub = Some(id); }
                        ok(Value::Null)
                    }
                    "ping" => send(json!({"id": id, "type": "pong"})),
                    "call_service" => {
                        let domain = v["domain"].as_str().unwrap_or("");
                        let service = v["service"].as_str().unwrap_or("");
                        ha.calls.lock().unwrap().push(json!({"domain": domain, "service": service,
                            "target": v["target"], "service_data": v["service_data"]}));
                        if domain == "light" && v["target"]["entity_id"] == "light.broken" {
                            send(json!({"id": id, "type": "result", "success": false, "error": {"code": "x", "message": "the light is broken"}}))
                        } else {
                            ha.apply(domain, service, &v["target"]["entity_id"]);
                            ok(json!({"context": {"id": "ctx"}}))
                        }
                    }
                    _ => send(json!({"id": id, "type": "result", "success": false, "error": {"code": "unknown_command", "message": "unknown"}})),
                };
                if s.send(reply).await.is_err() { return; }
            }
            e = events.recv() => {
                if let (Ok(e), Some(sid)) = (e, sub)
                    && s.send(send(json!({"id": sid, "type": "event", "event": e}))).await.is_err() {
                    return;
                }
            }
        }
    }
}

/// The fake Sothoth: what it was asked (model names, keys seen).
#[derive(Default)]
pub struct FakeSothoth {
    pub chats: Mutex<Vec<Value>>,
    pub keys: Mutex<Vec<Option<String>>>,
    /// Delay before each streamed piece (a slow model).
    pub token_delay_ms: u64,
    /// What the fake STT hears next (a queue; empty: "turn on the lights"). Each call is counted.
    pub stt_said: Mutex<std::collections::VecDeque<String>>,
    pub stt_calls: std::sync::atomic::AtomicUsize,
}

/// A tiny WAV (16 kHz mono, 0.1 s of silence).
pub fn wav() -> Vec<u8> {
    let data = vec![0u8; 3200];
    let mut w = Vec::with_capacity(44 + data.len());
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&16000u32.to_le_bytes());
    w.extend_from_slice(&32000u32.to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(data.len() as u32).to_le_bytes());
    w.extend_from_slice(&data);
    w
}

impl FakeSothoth {
    pub async fn serve(self: &Arc<Self>) -> String {
        let app = Router::new()
            .route("/v1/chat/completions", post(fake_chat))
            .route("/v1/audio/speech", post(fake_speech))
            .route("/v1/audio/transcriptions", post(fake_stt))
            .route("/v1/models", get(fake_models))
            .route("/v1/abhoth/models", get(fake_abhoth_models))
            .with_state(self.clone());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = l.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(l, app).await;
        });
        format!("http://{addr}")
    }
}

async fn fake_models(uri: Uri) -> Response {
    let q = uri.query().unwrap_or("");
    let ids: Vec<&str> = if q.contains("kind=stt") {
        vec!["whisper-small"]
    } else if q.contains("kind=tts") {
        vec!["kokoro"]
    } else {
        vec!["fast", "big", "vision-model"]
    };
    axum::Json(json!({"data": ids.iter().map(|i| json!({"id": i, "object": "model"})).collect::<Vec<_>>()})).into_response()
}

async fn fake_abhoth_models() -> Response {
    axum::Json(json!({"models": [{"id": "fast", "vision": false}, {"id": "big", "vision": false}, {"id": "vision-model", "vision": true}]})).into_response()
}

async fn fake_speech(body: Bytes) -> Response {
    let v: Value = serde_json::from_slice(&body).unwrap_or_default();
    if v["input"].as_str().unwrap_or("").is_empty() {
        return (axum::http::StatusCode::BAD_REQUEST, "no input").into_response();
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    ([("content-type", "audio/wav")], wav()).into_response()
}

async fn fake_stt(State(me): State<Arc<FakeSothoth>>, body: Bytes) -> Response {
    me.stt_calls
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let ok = body.windows(4).any(|w| w == b"RIFF");
    let next = me.stt_said.lock().unwrap().pop_front();
    let text = if ok {
        next.unwrap_or_else(|| "turn on the lights".into())
    } else {
        String::new()
    };
    axum::Json(json!({"text": text})).into_response()
}

fn piece(content: Option<&str>, tools: Option<Value>) -> String {
    let mut delta = json!({});
    if let Some(c) = content {
        delta["content"] = json!(c);
    }
    if let Some(t) = tools {
        delta["tool_calls"] = t;
    }
    format!(
        "data: {}\n\n",
        json!({"choices": [{"index": 0, "delta": delta}]})
    )
}

fn tool_call(name: &str, args: Value) -> Value {
    let a = args.to_string();
    let (x, y) = a.split_at(a.len() / 2);
    // split across two pieces, as engines do
    json!([[{"index": 0, "id": "call_1", "type": "function", "function": {"name": name, "arguments": x}}],
           [{"index": 0, "function": {"arguments": y}}]])
}

async fn fake_chat(State(s): State<Arc<FakeSothoth>>, headers: HeaderMap, body: Bytes) -> Response {
    let v: Value = serde_json::from_slice(&body).unwrap_or_default();
    s.keys.lock().unwrap().push(
        headers
            .get("authorization")
            .and_then(|h| h.to_str().ok())
            .map(str::to_string),
    );
    s.chats.lock().unwrap().push(v.clone());
    let model = v["model"].as_str().unwrap_or("").to_string();
    let msgs = v["messages"].as_array().cloned().unwrap_or_default();
    let last = msgs.last().cloned().unwrap_or_default();
    let has_tool = |n: &str| {
        v["tools"]
            .as_array()
            .is_some_and(|t| t.iter().any(|x| x["function"]["name"] == n))
    };
    let mut out: Vec<String> = Vec::new();
    let image = last["content"].is_array();
    let text = last["content"].as_str().unwrap_or("").to_lowercase();
    if image {
        out.push(piece(
            Some("I see a person at the door holding a parcel."),
            None,
        ));
    } else if last["role"] == "tool" {
        let c = last["content"].as_str().unwrap_or("");
        let first: String = c.lines().next().unwrap_or("").chars().take(80).collect();
        for w in format!("Here you go. {first}").split_inclusive(' ') {
            out.push(piece(Some(w), None));
        }
    } else {
        let call = if text.contains("unlock") && has_tool("ha_control") {
            Some(tool_call(
                "ha_control",
                json!({"entity_id": "lock.den_door", "service": "unlock"}),
            ))
        } else if (text.contains("who") || text.contains("see") || text.contains("look"))
            && has_tool("look")
        {
            Some(tool_call(
                "look",
                json!({"question": "Who is at the door?"}),
            ))
        } else if text.contains("hard") && has_tool("escalate") {
            Some(tool_call("escalate", json!({"reason": "hard"})))
        } else if text.contains("kitchen light") && has_tool("ha_control") {
            Some(tool_call(
                "ha_control",
                json!({"entity_id": "light.kitchen", "service": "turn_off"}),
            ))
        } else if text.contains("play") && has_tool("media_play") {
            Some(tool_call(
                "media_play",
                json!({"kind": "music", "query": "jazz"}),
            ))
        } else if text.contains("temperature") && has_tool("ha_state") {
            Some(tool_call(
                "ha_state",
                json!({"entity_id": "sensor.den_temperature"}),
            ))
        } else {
            None
        };
        match call {
            Some(c) => {
                for p in c.as_array().cloned().unwrap_or_default() {
                    out.push(piece(None, Some(p)));
                }
            }
            None => {
                let reply =
                    format!("Hello from {model}. It is a fine day in the den. Anything else?");
                for w in reply.split_inclusive(' ') {
                    out.push(piece(Some(w), None));
                }
            }
        }
    }
    out.push("data: [DONE]\n\n".into());
    let delay = s.token_delay_ms;
    let stream = futures_util::stream::unfold(out.into_iter(), move |mut it| async move {
        let next = it.next()?;
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        Some((Ok::<Bytes, std::convert::Infallible>(Bytes::from(next)), it))
    });
    let mut r = Response::new(Body::from_stream(stream));
    r.headers_mut().insert(
        "content-type",
        axum::http::HeaderValue::from_static("text/event-stream"),
    );
    r
}
