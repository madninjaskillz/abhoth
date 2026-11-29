//! Home Assistant: one WebSocket per process keeps the whole house's state cached (areas,
//! devices, entities, states; `state_changed` and the registry events keep it fresh), so
//! nothing is looked up at question time. Service calls and camera frames go over the same
//! connection and HA's REST camera proxy.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

#[derive(Debug, Clone, PartialEq)]
pub struct Entity {
    pub entity_id: String,
    pub domain: String,
    /// The name people use: the registry name, else the friendly name, else the object id.
    pub name: String,
    pub aliases: Vec<String>,
    pub area: Option<String>,
    pub state: String,
    pub attributes: Map<String, Value>,
    /// Config/diagnostic entities and hidden ones: readable, never resolved from a name.
    pub auxiliary: bool,
    pub device_model: String,
    pub device_id: String,
    /// When the state last changed (HA's ISO time).
    pub last_changed: String,
}

impl Entity {
    pub fn device_class(&self) -> Option<&str> {
        self.attributes.get("device_class").and_then(Value::as_str)
    }
    pub fn features(&self) -> u64 {
        self.attributes
            .get("supported_features")
            .and_then(Value::as_u64)
            .unwrap_or(0)
    }
    pub fn available(&self) -> bool {
        self.state != "unavailable" && self.state != "unknown"
    }
}

/// What HA looks like now.
#[derive(Debug, Clone, Default)]
pub struct HaView {
    /// area_id -> name
    pub areas: BTreeMap<String, String>,
    pub entities: BTreeMap<String, Entity>,
    pub connected: bool,
    pub error: Option<String>,
    pub loaded_at: Option<Instant>,
    pub events: u64,
}

impl HaView {
    pub fn area_name(&self, id: &str) -> String {
        self.areas
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.to_string())
    }

    pub fn in_area<'a>(&'a self, area: &'a str) -> impl Iterator<Item = &'a Entity> + 'a {
        self.entities
            .values()
            .filter(move |e| e.area.as_deref() == Some(area))
    }

    /// The area a spoken room name means ("the kitchen", "living room").
    pub fn find_area(&self, spoken: &str) -> Option<String> {
        let s = norm(spoken);
        let s = s.strip_prefix("the ").unwrap_or(&s).to_string();
        if s.is_empty() {
            return None;
        }
        self.areas
            .iter()
            .find(|(id, name)| norm(name) == s || id.replace('_', " ") == s)
            .map(|(id, _)| id.clone())
    }

    /// Build from the four registry/state lists HA answers.
    pub fn build(areas: &Value, devices: &Value, entities: &Value, states: &Value) -> Self {
        let mut v = HaView::default();
        for a in areas.as_array().into_iter().flatten() {
            if let (Some(id), Some(n)) = (a["area_id"].as_str(), a["name"].as_str()) {
                v.areas.insert(id.into(), n.into());
            }
        }
        let mut dev: HashMap<&str, (Option<&str>, &str)> = HashMap::new();
        for d in devices.as_array().into_iter().flatten() {
            if let Some(id) = d["id"].as_str() {
                dev.insert(
                    id,
                    (d["area_id"].as_str(), d["model"].as_str().unwrap_or("")),
                );
            }
        }
        let mut reg: HashMap<&str, &Value> = HashMap::new();
        for e in entities.as_array().into_iter().flatten() {
            if let Some(id) = e["entity_id"].as_str() {
                reg.insert(id, e);
            }
        }
        for s in states.as_array().into_iter().flatten() {
            let Some(id) = s["entity_id"].as_str() else {
                continue;
            };
            let r = reg.get(id).copied().unwrap_or(&Value::Null);
            let d = r["device_id"].as_str().and_then(|d| dev.get(d));
            let area = r["area_id"]
                .as_str()
                .or_else(|| d.and_then(|d| d.0))
                .map(str::to_string);
            let attrs = s["attributes"].as_object().cloned().unwrap_or_default();
            let name = r["name"]
                .as_str()
                .or_else(|| attrs.get("friendly_name").and_then(Value::as_str))
                .map(str::to_string)
                .unwrap_or_else(|| id.split('.').nth(1).unwrap_or(id).replace('_', " "));
            let aliases = r["aliases"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let auxiliary = r["entity_category"].is_string()
                || r["hidden_by"].is_string()
                || r["disabled_by"].is_string();
            v.entities.insert(
                id.into(),
                Entity {
                    entity_id: id.into(),
                    domain: id.split('.').next().unwrap_or("").into(),
                    name,
                    aliases,
                    area,
                    state: s["state"].as_str().unwrap_or("").into(),
                    attributes: attrs,
                    auxiliary,
                    device_model: d.map(|d| d.1.to_string()).unwrap_or_default(),
                    device_id: r["device_id"].as_str().unwrap_or("").to_string(),
                    last_changed: s["last_changed"].as_str().unwrap_or("").to_string(),
                },
            );
        }
        v.loaded_at = Some(Instant::now());
        v
    }

    /// A `state_changed` event's `new_state` (null = removed).
    pub fn apply(&mut self, entity_id: &str, new_state: &Value) {
        self.events += 1;
        if new_state.is_null() {
            self.entities.remove(entity_id);
            return;
        }
        let attrs = new_state["attributes"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        match self.entities.get_mut(entity_id) {
            Some(e) => {
                e.state = new_state["state"].as_str().unwrap_or("").into();
                if let Some(t) = new_state["last_changed"].as_str() {
                    e.last_changed = t.to_string();
                }
                e.attributes = attrs;
            }
            None => {
                let name = attrs
                    .get("friendly_name")
                    .and_then(Value::as_str)
                    .unwrap_or(entity_id)
                    .to_string();
                self.entities.insert(
                    entity_id.into(),
                    Entity {
                        entity_id: entity_id.into(),
                        domain: entity_id.split('.').next().unwrap_or("").into(),
                        name,
                        aliases: vec![],
                        area: None,
                        state: new_state["state"].as_str().unwrap_or("").into(),
                        attributes: attrs,
                        auxiliary: false,
                        device_model: String::new(),
                        device_id: String::new(),
                        last_changed: new_state["last_changed"].as_str().unwrap_or("").to_string(),
                    },
                );
            }
        }
    }
}

/// Lower case, apostrophes dropped, other punctuation as spaces, single spaces.
pub fn norm(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c == '\'' || c == '\u{2019}' {
            continue;
        }
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out.trim().to_string()
}

/// What the avatars need from Home Assistant.
#[async_trait::async_trait]
pub trait HaPort: Send + Sync {
    fn view(&self) -> Arc<HaView>;
    async fn call_service(&self, domain: &str, service: &str, data: Value)
    -> Result<Value, String>;
    /// One JPEG from a `camera.*` entity (HA's camera proxy).
    async fn camera_image(&self, entity: &str) -> Result<Vec<u8>, String>;
}

/// No Home Assistant configured (or not reachable yet): an empty house.
pub struct NoHa(pub String);

#[async_trait::async_trait]
impl HaPort for NoHa {
    fn view(&self) -> Arc<HaView> {
        Arc::new(HaView {
            error: Some(self.0.clone()),
            ..Default::default()
        })
    }
    async fn call_service(&self, _d: &str, _s: &str, _v: Value) -> Result<Value, String> {
        Err(self.0.clone())
    }
    async fn camera_image(&self, _e: &str) -> Result<Vec<u8>, String> {
        Err(self.0.clone())
    }
}

/// Where HA is, from the settings: the URL and the token (never printed).
pub fn resolve(s: &crate::model::Settings) -> Result<(String, String), String> {
    let mut url = s.ha_url.trim().to_string();
    let mut token = String::new();
    if !s.ha_token_file.trim().is_empty() {
        token = std::fs::read_to_string(s.ha_token_file.trim())
            .map_err(|e| format!("haTokenFile: {e}"))?
            .trim()
            .to_string();
    }
    if (url.is_empty() || token.is_empty())
        && !s.ha_env_file.trim().is_empty()
        && let Ok(text) = std::fs::read_to_string(s.ha_env_file.trim())
    {
        for l in text.lines() {
            let Some((k, v)) = l.split_once('=') else {
                continue;
            };
            let v = v.trim().trim_matches('"').trim_matches('\'').to_string();
            match k.trim().trim_start_matches("export ").trim() {
                "HA_URL" if url.is_empty() => url = v,
                "HA_TOKEN" if token.is_empty() => token = v,
                _ => {}
            }
        }
    }
    if url.is_empty() {
        return Err("Home Assistant is not set up: give haUrl, or haEnvFile with HA_URL".into());
    }
    if token.is_empty() {
        return Err("no Home Assistant token: haTokenFile, or HA_TOKEN in haEnvFile".into());
    }
    Ok((url.trim_end_matches('/').to_string(), token))
}

enum Pending {
    Areas,
    Devices,
    Entities,
    States,
    Ignore,
    Reply(oneshot::Sender<Result<Value, String>>),
}

struct Cmd {
    msg: Value,
    reply: oneshot::Sender<Result<Value, String>>,
}

/// The live connection.
pub struct HaClient {
    base: String,
    token: String,
    view: RwLock<Arc<HaView>>,
    tx: mpsc::Sender<Cmd>,
    rx: Mutex<Option<mpsc::Receiver<Cmd>>>,
    http: reqwest::Client,
}

impl HaClient {
    /// Connect in the background (reconnecting with backoff); the view fills when HA answers.
    pub fn start(base: &str, token: &str) -> Arc<Self> {
        let (tx, rx) = mpsc::channel(64);
        let c = Arc::new(Self {
            base: base.trim_end_matches('/').to_string(),
            token: token.to_string(),
            view: RwLock::new(Arc::new(HaView {
                error: Some("connecting to Home Assistant".into()),
                ..Default::default()
            })),
            tx,
            rx: Mutex::new(Some(rx)),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(10))
                .build()
                .expect("http client"),
        });
        let me = c.clone();
        tokio::spawn(async move { me.run().await });
        c
    }

    fn set_error(&self, e: String) {
        let mut g = self.view.write().unwrap();
        let mut v = (**g).clone();
        v.connected = false;
        v.error = Some(e);
        *g = Arc::new(v);
    }

    async fn run(self: Arc<Self>) {
        let mut rx = self.rx.lock().unwrap().take().expect("run once");
        let mut backoff = 1u64;
        loop {
            match self.session(&mut rx).await {
                Ok(()) => backoff = 1,
                Err(e) => {
                    tracing::info!("avatars: Home Assistant: {e}");
                    self.set_error(e);
                }
            }
            // answer queued commands while away, so no caller waits for a reconnect
            while let Ok(c) = rx.try_recv() {
                let _ = c.reply.send(Err("Home Assistant is not connected".into()));
            }
            tokio::time::sleep(Duration::from_secs(backoff)).await;
            backoff = (backoff * 2).min(30);
        }
    }

    async fn session(&self, rx: &mut mpsc::Receiver<Cmd>) -> Result<(), String> {
        let ws_url = format!(
            "{}/api/websocket",
            self.base
                .replacen("https://", "wss://", 1)
                .replacen("http://", "ws://", 1)
        );
        let (mut ws, _) = tokio::time::timeout(
            Duration::from_secs(10),
            tokio_tungstenite::connect_async(ws_url.as_str()),
        )
        .await
        .map_err(|_| "timed out connecting".to_string())?
        .map_err(|e| format!("connecting: {e}"))?;
        // auth_required -> auth -> auth_ok
        let _ = ws.next().await;
        ws.send(Message::text(
            json!({"type": "auth", "access_token": self.token}).to_string(),
        ))
        .await
        .map_err(|e| e.to_string())?;
        match ws.next().await {
            Some(Ok(Message::Text(t))) => {
                let v: Value = serde_json::from_str(&t).unwrap_or_default();
                if v["type"] != "auth_ok" {
                    return Err("Home Assistant refused the token".into());
                }
            }
            _ => return Err("no answer to auth".into()),
        }
        let mut next_id = 1u64;
        let mut pending: HashMap<u64, Pending> = HashMap::new();
        let mut send = |pending: &mut HashMap<u64, Pending>, mut msg: Value, p: Pending| {
            let id = next_id;
            next_id += 1;
            msg["id"] = json!(id);
            pending.insert(id, p);
            Message::text(msg.to_string())
        };
        let mut parts: [Option<Value>; 4] = [None, None, None, None];
        let mut out: Vec<Message> = vec![
            send(
                &mut pending,
                json!({"type": "config/area_registry/list"}),
                Pending::Areas,
            ),
            send(
                &mut pending,
                json!({"type": "config/device_registry/list"}),
                Pending::Devices,
            ),
            send(
                &mut pending,
                json!({"type": "config/entity_registry/list"}),
                Pending::Entities,
            ),
            send(&mut pending, json!({"type": "get_states"}), Pending::States),
        ];
        for ev in [
            "state_changed",
            "area_registry_updated",
            "device_registry_updated",
            "entity_registry_updated",
        ] {
            out.push(send(
                &mut pending,
                json!({"type": "subscribe_events", "event_type": ev}),
                Pending::Ignore,
            ));
        }
        for m in out {
            ws.send(m).await.map_err(|e| e.to_string())?;
        }
        let mut ping = tokio::time::interval(Duration::from_secs(30));
        ping.tick().await;
        loop {
            tokio::select! {
                m = ws.next() => {
                    let t = match m {
                        Some(Ok(Message::Text(t))) => t,
                        Some(Ok(Message::Close(_))) | None => return Err("Home Assistant closed the connection".into()),
                        Some(Ok(_)) => continue,
                        Some(Err(e)) => return Err(e.to_string()),
                    };
                    let v: Value = serde_json::from_str(&t).unwrap_or_default();
                    match v["type"].as_str() {
                        Some("result") => {
                            let id = v["id"].as_u64().unwrap_or(0);
                            let res = if v["success"] == true { Ok(v["result"].clone()) } else {
                                Err(v["error"]["message"].as_str().unwrap_or("Home Assistant refused it").to_string())
                            };
                            match pending.remove(&id) {
                                Some(Pending::Reply(tx)) => { let _ = tx.send(res); }
                                Some(Pending::Areas) => parts[0] = res.ok(),
                                Some(Pending::Devices) => parts[1] = res.ok(),
                                Some(Pending::Entities) => parts[2] = res.ok(),
                                Some(Pending::States) => parts[3] = res.ok(),
                                _ => {}
                            }
                            if parts.iter().all(Option::is_some) {
                                let [a, d, e, s] = std::mem::take(&mut parts);
                                let mut view = HaView::build(&a.unwrap_or_default(), &d.unwrap_or_default(), &e.unwrap_or_default(), &s.unwrap_or_default());
                                view.connected = true;
                                *self.view.write().unwrap() = Arc::new(view);
                            }
                        }
                        Some("event") => {
                            let ev = &v["event"];
                            match ev["event_type"].as_str() {
                                Some("state_changed") => {
                                    let id = ev["data"]["entity_id"].as_str().unwrap_or("");
                                    let mut g = self.view.write().unwrap();
                                    let mut view = (**g).clone();
                                    view.apply(id, &ev["data"]["new_state"]);
                                    *g = Arc::new(view);
                                }
                                Some(_) => {
                                    // a registry changed: load everything again (rare)
                                    for (msg, p) in [
                                        (json!({"type": "config/area_registry/list"}), Pending::Areas),
                                        (json!({"type": "config/device_registry/list"}), Pending::Devices),
                                        (json!({"type": "config/entity_registry/list"}), Pending::Entities),
                                        (json!({"type": "get_states"}), Pending::States),
                                    ] {
                                        let m = send(&mut pending, msg, p);
                                        ws.send(m).await.map_err(|e| e.to_string())?;
                                    }
                                }
                                None => {}
                            }
                        }
                        _ => {}
                    }
                }
                c = rx.recv() => {
                    let Some(c) = c else { return Ok(()) };
                    let m = send(&mut pending, c.msg, Pending::Reply(c.reply));
                    ws.send(m).await.map_err(|e| e.to_string())?;
                }
                _ = ping.tick() => {
                    let m = send(&mut pending, json!({"type": "ping"}), Pending::Ignore);
                    ws.send(m).await.map_err(|e| e.to_string())?;
                }
            }
        }
    }
}

#[async_trait::async_trait]
impl HaPort for HaClient {
    fn view(&self) -> Arc<HaView> {
        self.view.read().unwrap().clone()
    }

    async fn call_service(
        &self,
        domain: &str,
        service: &str,
        data: Value,
    ) -> Result<Value, String> {
        let (tx, rx) = oneshot::channel();
        let mut msg = json!({"type": "call_service", "domain": domain, "service": service});
        // a read that answers (weather.get_forecasts): `return_response` goes on the message
        let mut data = data;
        if let Some(o) = data.as_object_mut()
            && o.remove("return_response") == Some(Value::Bool(true))
        {
            msg["return_response"] = json!(true);
        }
        if let Some(target) = data.get("entity_id") {
            msg["target"] = json!({"entity_id": target});
            let mut d = data.clone();
            if let Some(o) = d.as_object_mut() {
                o.remove("entity_id");
            }
            msg["service_data"] = d;
        } else {
            msg["service_data"] = data;
        }
        self.tx
            .send(Cmd { msg, reply: tx })
            .await
            .map_err(|_| "Home Assistant is not connected".to_string())?;
        tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .map_err(|_| "Home Assistant did not answer in 10 s".to_string())?
            .map_err(|_| "Home Assistant is not connected".to_string())?
    }

    async fn camera_image(&self, entity: &str) -> Result<Vec<u8>, String> {
        if !entity.starts_with("camera.") || entity.contains('/') {
            return Err(format!("{entity} is not a camera"));
        }
        let r = self
            .http
            .get(format!("{}/api/camera_proxy/{entity}", self.base))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| format!("Home Assistant camera: {}", e.without_url()))?;
        if !r.status().is_success() {
            return Err(format!("Home Assistant camera: {}", r.status()));
        }
        r.bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|e| e.without_url().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_areas_from_devices_and_entities() {
        let v = HaView::build(
            &json!([{"area_id": "den", "name": "Den"}, {"area_id": "kitchen", "name": "Kitchen"}]),
            &json!([{"id": "d1", "area_id": "den", "model": "Voice PE"}]),
            &json!([
                {"entity_id": "light.den_lamp", "device_id": "d1", "name": "Lamp", "aliases": ["reading light"]},
                {"entity_id": "light.kitchen", "area_id": "kitchen"},
                {"entity_id": "sensor.cfg", "device_id": "d1", "entity_category": "diagnostic"}
            ]),
            &json!([
                {"entity_id": "light.den_lamp", "state": "off", "attributes": {"friendly_name": "Den Lamp"}},
                {"entity_id": "light.kitchen", "state": "on", "attributes": {"friendly_name": "Kitchen Lights"}},
                {"entity_id": "sensor.cfg", "state": "1", "attributes": {}},
                {"entity_id": "sun.sun", "state": "above_horizon", "attributes": {}}
            ]),
        );
        let lamp = &v.entities["light.den_lamp"];
        assert_eq!(lamp.area.as_deref(), Some("den"));
        assert_eq!(lamp.name, "Lamp");
        assert_eq!(lamp.aliases, vec!["reading light"]);
        assert_eq!(lamp.device_model, "Voice PE");
        assert!(v.entities["sensor.cfg"].auxiliary);
        assert_eq!(v.entities["light.kitchen"].name, "Kitchen Lights");
        assert_eq!(v.entities["sun.sun"].area, None);
        assert_eq!(v.in_area("den").count(), 2);
        assert_eq!(v.find_area("the kitchen").as_deref(), Some("kitchen"));
        let mut v = v;
        v.apply(
            "light.den_lamp",
            &json!({"state": "on", "attributes": {"brightness": 255}}),
        );
        assert_eq!(v.entities["light.den_lamp"].state, "on");
        assert_eq!(v.entities["light.den_lamp"].area.as_deref(), Some("den"));
        v.apply("light.den_lamp", &Value::Null);
        assert!(!v.entities.contains_key("light.den_lamp"));
    }

    #[test]
    fn resolve_reads_the_env_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("ha.env");
        std::fs::write(&p, "HA_URL=\"http://ha.lan:8123/\"\nHA_TOKEN=tok123\n").unwrap();
        let s = crate::model::Settings {
            ha_env_file: p.display().to_string(),
            ..Default::default()
        };
        assert_eq!(
            resolve(&s).unwrap(),
            ("http://ha.lan:8123".to_string(), "tok123".to_string())
        );
        let none = crate::model::Settings {
            ha_env_file: String::new(),
            ..Default::default()
        };
        assert!(resolve(&none).is_err());
    }

    #[test]
    fn norm_drops_apostrophes() {
        assert_eq!(norm("Sam's  Bedroom!"), "sams bedroom");
    }
}
