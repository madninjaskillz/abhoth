//! Nyarlathotep, "the messenger of a thousand forms"; its forms are **avatars**: per-room smart
//! assistants run by Sothoth (docs/design/AVATARS.md).
//!
//! - [`model`]: what an avatar is; [`store`]: avatars, settings, keys, audit;
//! - [`ha`]: Home Assistant, the whole house cached over one WebSocket;
//! - [`policy`]: acts in its own room, reads the rest, Ask for locks, alarms and covers;
//! - [`media`]: music to the speaker, video to the TV, else the Voice PE;
//! - [`fastpath`]: simple commands with no model; [`chunk`]: sentences for streamed TTS;
//! - [`sothoth`]: every model call (chat, STT, TTS, vision) through the router;
//! - [`brain`] and [`tools`]: one turn, start to first audio, with timings;
//! - [`http`]: `/avatars/<id>/...` (HA's conversation agent, the trigger webhook, converse) and
//!   `/admin/api/avatars/...` (the Avatars tab);
//! - [`fake`]: a fake Home Assistant and a fake Sothoth, for the tests and the demo.

pub mod brain;
pub mod chunk;
pub mod echo;
pub mod fake;
pub mod fastpath;
pub mod ha;
pub mod http;
pub mod listen;
pub mod media;
pub mod model;
pub mod policy;
pub mod presence;
pub mod sothoth;
pub mod store;
pub mod tools;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::ha::HaPort;
use crate::model::Settings;
use crate::sothoth::Sothoth;
use crate::store::Store;

/// An action waiting for a spoken yes (Ask).
#[derive(Debug, Clone)]
pub struct PendingAction {
    pub domain: String,
    pub service: String,
    pub data: Value,
    pub question: String,
    pub until: Instant,
}

#[derive(Debug)]
pub struct Timer {
    pub id: u64,
    pub avatar: String,
    pub label: String,
    pub ends: chrono::DateTime<chrono::Utc>,
    pub task: tokio::task::JoinHandle<()>,
}

/// A spoken reply waiting for HA to fetch it.
struct Clip {
    wav: Vec<u8>,
    until: Instant,
}

/// The part itself: one per router process.
pub struct Nyarlathotep {
    pub store: Store,
    ha: RwLock<Arc<dyn HaPort>>,
    sothoth: RwLock<Sothoth>,
    /// The router's own address, the default Sothoth (loopback is let in without a key).
    own_url: String,
    pending: Mutex<HashMap<String, PendingAction>>,
    timers: Mutex<Vec<Timer>>,
    next_timer: Mutex<u64>,
    clips: Mutex<HashMap<String, Clip>>,
    conversations: Mutex<HashMap<String, (Vec<Value>, Instant)>>,
    pub http: reqwest::Client,
    /// Recent turns' timings per avatar (newest last), for the page.
    pub recent: Mutex<HashMap<String, Vec<Value>>>,
    /// What each avatar said and when its device plays it: it must not hear itself (echo.rs).
    pub echo: echo::EchoGuard,
    /// The app's tool sets, read again when config.json changes: (path, modified, sets).
    app_sets: Mutex<Option<AppSets>>,
}

type AppSets = (
    PathBuf,
    Option<std::time::SystemTime>,
    BTreeMap<String, orca_core::config::ToolSetConfig>,
);

impl Nyarlathotep {
    /// Open the store in `dir` (None: in memory) and connect to HA from the settings.
    pub fn open(dir: Option<&Path>, own_url: &str) -> Result<Arc<Self>, String> {
        let store = Store::open(dir)?;
        let n = Arc::new(Self {
            store,
            ha: RwLock::new(Arc::new(ha::NoHa("Home Assistant is not set up".into()))),
            sothoth: RwLock::new(Sothoth::new(own_url, None)),
            own_url: own_url.trim_end_matches('/').to_string(),
            pending: Mutex::new(HashMap::new()),
            timers: Mutex::new(Vec::new()),
            next_timer: Mutex::new(1),
            clips: Mutex::new(HashMap::new()),
            conversations: Mutex::new(HashMap::new()),
            app_sets: Mutex::new(None),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(4))
                .timeout(Duration::from_secs(15))
                .build()
                .expect("http client"),
            recent: Mutex::new(HashMap::new()),
            echo: echo::EchoGuard::default(),
        });
        Ok(n)
    }

    /// The app's tool sets (`tools.sets` in config.json, the Tools tab's), empty when there is
    /// no such file or it is switched off. Re-read when the file changes.
    pub fn app_sets(&self) -> BTreeMap<String, orca_core::config::ToolSetConfig> {
        let s = self.store.settings();
        let f = s.app_config_file.trim();
        if f.eq_ignore_ascii_case("off") {
            return BTreeMap::new();
        }
        let path = if f.is_empty() {
            orca_core::config::manager::default_config_dir().join("config.json")
        } else {
            PathBuf::from(f)
        };
        let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        let mut g = self.app_sets.lock().unwrap();
        if let Some((p, m, sets)) = g.as_ref()
            && *p == path
            && *m == modified
        {
            return sets.clone();
        }
        let sets: BTreeMap<String, orca_core::config::ToolSetConfig> = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| serde_json::from_value(v["tools"]["sets"].clone()).ok())
            .unwrap_or_default();
        *g = Some((path, modified, sets.clone()));
        sets
    }

    /// An avatar's tool set by name: the app's sets, then the avatars' own, then built-in.
    pub fn find_set(&self, name: &str) -> orca_core::config::ToolSetConfig {
        self.store.settings().find_set_with(&self.app_sets(), name)
    }

    /// Start the background work (keep-warm). Call once, inside a Tokio runtime.
    pub fn start_background(self: &Arc<Self>) {
        presence::start(self);
        // The transcript retention: expired text leaves the audit at start and every minute.
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(n) = weak.upgrade() else { return };
                let keep = n.store.settings().text_keep();
                let n2 = n.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    n2.store.expire_text(keep, chrono::Utc::now())
                })
                .await;
                drop(n);
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut last: HashMap<String, Instant> = HashMap::new();
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                let Some(n) = weak.upgrade() else { return };
                n.keep_warm_once(&mut last).await;
            }
        });
    }

    /// One keep-warm pass: each enabled avatar's named STT model (not "auto") that has not been
    /// warmed for `keepWarmMinutes` gets a silent clip. Returns the models warmed.
    pub async fn keep_warm_once(&self, last: &mut HashMap<String, Instant>) -> Vec<String> {
        let minutes = self.store.settings().keep_warm_minutes;
        if minutes == 0 {
            return Vec::new();
        }
        let every = Duration::from_secs(u64::from(minutes) * 60);
        let mut models: Vec<(String, String)> = self
            .store
            .list()
            .into_iter()
            .filter(|a| a.enabled)
            .map(|a| (a.stt.model.trim().to_string(), a.stt.language.clone()))
            .filter(|(m, _)| !m.is_empty() && !m.eq_ignore_ascii_case("auto"))
            .collect();
        models.sort();
        models.dedup_by(|a, b| a.0 == b.0);
        let mut warmed = Vec::new();
        for (m, lang) in models {
            if last.get(&m).is_some_and(|t| t.elapsed() < every) {
                continue;
            }
            last.insert(m.clone(), Instant::now());
            let t = Instant::now();
            match self.sothoth().transcribe(&m, &lang, &fake::wav()).await {
                Ok(_) => tracing::debug!("keep-warm {m}: {} ms", t.elapsed().as_millis()),
                Err(e) => tracing::warn!("keep-warm {m}: {e}"),
            }
            warmed.push(m);
        }
        warmed
    }

    /// (Re)connect HA and Sothoth from the current settings. Call after open and after a
    /// settings change. Needs a Tokio runtime.
    pub fn apply_settings(&self) {
        let s = self.store.settings();
        *self.sothoth.write().unwrap() = self.sothoth_for(&s);
        let ha: Arc<dyn HaPort> = match ha::resolve(&s) {
            Ok((url, token)) => ha::HaClient::start(&url, &token),
            Err(e) => Arc::new(ha::NoHa(e)),
        };
        *self.ha.write().unwrap() = ha;
    }

    fn sothoth_for(&self, s: &Settings) -> Sothoth {
        let base = if s.sothoth_url.trim().is_empty() {
            self.own_url.clone()
        } else {
            s.sothoth_url.trim().to_string()
        };
        let key = (!s.sothoth_key_file.trim().is_empty())
            .then(|| std::fs::read_to_string(s.sothoth_key_file.trim()).ok())
            .flatten()
            .map(|k| k.trim().to_string());
        Sothoth::new(&base, key)
    }

    /// Use this HA (tests, the demo).
    pub fn set_ha(&self, ha: Arc<dyn HaPort>) {
        *self.ha.write().unwrap() = ha;
    }

    pub fn ha(&self) -> Arc<dyn HaPort> {
        self.ha.read().unwrap().clone()
    }

    pub fn sothoth(&self) -> Sothoth {
        self.sothoth.read().unwrap().clone()
    }

    pub fn set_pending(&self, avatar: &str, p: PendingAction) {
        self.pending.lock().unwrap().insert(avatar.to_string(), p);
    }

    /// The avatar's pending action, if still fresh (taken: answered either way).
    pub fn take_pending(&self, avatar: &str) -> Option<PendingAction> {
        let p = self.pending.lock().unwrap().remove(avatar)?;
        (p.until > Instant::now()).then_some(p)
    }

    pub fn has_pending(&self, avatar: &str) -> bool {
        self.pending
            .lock()
            .unwrap()
            .get(avatar)
            .is_some_and(|p| p.until > Instant::now())
    }

    /// History of a converse conversation (5 minutes idle = forgotten).
    pub fn history(&self, conv: &str) -> Vec<Value> {
        let mut m = self.conversations.lock().unwrap();
        let now = Instant::now();
        m.retain(|_, (_, t)| now.duration_since(*t) < Duration::from_secs(300));
        m.get(conv).map(|(h, _)| h.clone()).unwrap_or_default()
    }

    pub fn remember(&self, conv: &str, user: &str, assistant: &str) {
        let mut m = self.conversations.lock().unwrap();
        let e = m
            .entry(conv.to_string())
            .or_insert_with(|| (Vec::new(), Instant::now()));
        e.0.push(serde_json::json!({"role": "user", "content": user}));
        e.0.push(serde_json::json!({"role": "assistant", "content": assistant}));
        let n = e.0.len();
        if n > 12 {
            e.0.drain(..n - 12);
        }
        e.1 = Instant::now();
        if m.len() > 500 {
            let oldest = m
                .iter()
                .min_by_key(|(_, (_, t))| *t)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                m.remove(&k);
            }
        }
    }

    /// Keep a clip for HA to fetch (2 minutes); returns its token.
    pub fn put_clip(&self, wav: Vec<u8>) -> String {
        let token = store::new_key().replacen("nya_", "", 1);
        let mut m = self.clips.lock().unwrap();
        let now = Instant::now();
        m.retain(|_, c| c.until > now);
        m.insert(
            token.clone(),
            Clip {
                wav,
                until: now + Duration::from_secs(120),
            },
        );
        token
    }

    pub fn clip(&self, token: &str) -> Option<Vec<u8>> {
        let m = self.clips.lock().unwrap();
        m.get(token)
            .filter(|c| c.until > Instant::now())
            .map(|c| c.wav.clone())
    }

    pub fn timers_of(&self, avatar: &str) -> Vec<Value> {
        self.timers
            .lock()
            .unwrap()
            .iter()
            .filter(|t| t.avatar == avatar && !t.task.is_finished())
            .map(|t| serde_json::json!({"id": t.id, "label": t.label, "ends": t.ends.to_rfc3339()}))
            .collect()
    }

    /// Start a timer that the avatar announces when it ends.
    pub fn start_timer(self: &Arc<Self>, avatar: &str, seconds: u64, label: &str) -> u64 {
        let id = {
            let mut n = self.next_timer.lock().unwrap();
            *n += 1;
            *n
        };
        let me = self.clone();
        let av = avatar.to_string();
        let lb = label.to_string();
        let task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(seconds)).await;
            let text = if lb.is_empty() {
                "Your timer is done.".to_string()
            } else {
                format!("Your {lb} timer is done.")
            };
            if let Some(a) = me.store.get(&av) {
                let r = me.announce(&a, &text).await;
                me.store.audit(
                    "timer",
                    &av,
                    "timer.done",
                    serde_json::json!({"label": lb, "spoken": r.is_ok(), "error": r.err()}),
                );
            }
        });
        let mut t = self.timers.lock().unwrap();
        t.retain(|x| !x.task.is_finished());
        t.push(Timer {
            id,
            avatar: avatar.to_string(),
            label: label.to_string(),
            ends: chrono::Utc::now() + chrono::Duration::seconds(seconds as i64),
            task,
        });
        id
    }

    pub fn cancel_timers(&self, avatar: &str) -> usize {
        let mut t = self.timers.lock().unwrap();
        let mut n = 0;
        t.retain(|x| {
            if x.avatar == avatar && !x.task.is_finished() {
                x.task.abort();
                n += 1;
                false
            } else {
                true
            }
        });
        n
    }

    /// Say `text` on the avatar's reply target (a trigger's answer, a timer). With a public
    /// URL, Sothoth's TTS makes the audio and HA plays it; without one, HA's own TTS says it
    /// on the satellite.
    pub async fn announce(&self, a: &model::Avatar, text: &str) -> Result<Value, String> {
        let s = self.store.settings();
        let ha = self.ha();
        // the avatar's own voice is coming out of its room: its stream must not take it as speech
        let mut length = echo::speech_estimate(text);
        let url = if s.public_url.trim().is_empty() {
            None
        } else {
            let wav = self
                .sothoth()
                .speech(&a.tts.model, &a.tts.voice, text)
                .await?;
            let wav = listen::with_lead_in(wav, a.audio.lead_in_ms.min(2000));
            if let Some((rate, ch, width, pcm)) = listen::parse_wav(&wav) {
                let per_sec = rate as usize * ch as usize * width as usize;
                if per_sec > 0 {
                    length = Duration::from_secs_f64(pcm.len() as f64 / per_sec as f64);
                }
            }
            let token = self.put_clip(wav);
            Some(format!(
                "{}/avatars/{}/clips/{token}.wav",
                s.public_url.trim_end_matches('/'),
                a.id
            ))
        };
        self.echo.said(&a.id, text);
        self.echo
            .playing_until(&a.id, Instant::now() + echo::ANNOUNCE_LEAD + length);
        match (a.reply.kind.as_str(), url) {
            ("media_player", Some(u)) => {
                ha.call_service(
                    "media_player",
                    "play_media",
                    serde_json::json!({"entity_id": a.reply.entity, "media_content_id": u,
                        "media_content_type": "music", "announce": true}),
                )
                .await
            }
            ("media_player", None) => {
                ha.call_service(
                    "tts",
                    "speak",
                    serde_json::json!({"media_player_entity_id": a.reply.entity, "message": text}),
                )
                .await
            }
            (_, url) => {
                if a.audio.satellite.is_empty() {
                    return Err("the avatar has no satellite or media player to speak on".into());
                }
                let mut d =
                    serde_json::json!({"entity_id": a.audio.satellite, "preannounce": false});
                match url {
                    Some(u) => d["media_id"] = Value::String(u),
                    None => d["message"] = Value::String(text.to_string()),
                }
                ha.call_service("assist_satellite", "announce", d).await
            }
        }
    }

    /// Keep a turn's timings for the page (last 50 per avatar).
    pub fn note_turn(&self, avatar: &str, t: Value) {
        let mut m = self.recent.lock().unwrap();
        let v = m.entry(avatar.to_string()).or_default();
        v.push(t);
        let n = v.len();
        if n > 50 {
            v.drain(..n - 50);
        }
    }
}
