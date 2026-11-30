//! What an avatar is (AVATARS.md 3): one per room, each with its room, audio source, STT, answer
//! modes, brain (a Sothoth model plus a tool set), optional camera, TTS and reply target.

use std::collections::BTreeMap;

use orca_core::config::ToolSetConfig;
use serde::{Deserialize, Serialize};

/// The tools an avatar's brain can be given. A tool set gives each a mode (Off, Ask, Always
/// allow); the room policy (policy.rs) applies on top and can only make a call stricter.
pub const TOOLS: [(&str, &str); 8] = [
    ("ha_state", "Read Home Assistant states (any room)"),
    ("ha_control", "Control devices in the avatar's own room"),
    (
        "media_play",
        "Play music or video on the room's speaker or TV",
    ),
    (
        "media_control",
        "Pause, resume, stop or set the volume of the room's media",
    ),
    (
        "look",
        "Grab one frame from the room camera and describe it",
    ),
    ("timer_set", "Start a timer that the avatar announces"),
    ("timer_cancel", "Cancel the avatar's timers"),
    ("escalate", "Hand the question to the bigger model"),
];

/// The tool sets offered before any are made (shown, written only when edited).
pub const BUILT_IN_SETS: [&str; 3] = ["Avatar", "Avatar read-only", "Chat only"];

pub fn built_in_set(name: &str) -> Option<ToolSetConfig> {
    let mut modes = indexmap_map();
    let unlisted = match name {
        "Avatar" => "allow",
        "Avatar read-only" => {
            for t in [
                "ha_control",
                "media_play",
                "media_control",
                "timer_set",
                "timer_cancel",
            ] {
                modes.insert(t.to_string(), "off".to_string());
            }
            "allow"
        }
        "Chat only" => {
            modes.insert("escalate".to_string(), "allow".to_string());
            "off"
        }
        _ => return None,
    };
    Some(ToolSetConfig {
        modes,
        unlisted: unlisted.into(),
    })
}

fn indexmap_map() -> orca_core::config::Map<String> {
    Default::default()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Avatar {
    /// Lower-case slug, used in URLs (`/avatars/<id>/...`).
    pub id: String,
    pub name: String,
    pub enabled: bool,
    /// The Home Assistant area it lives in (area_id): it acts here, and only reads elsewhere.
    pub area: String,
    /// Names it answers to (phase 2 listening: "the name anywhere in a sentence").
    pub aliases: Vec<String>,
    pub audio: AudioSource,
    pub stt: SttEngine,
    pub answer: AnswerMode,
    pub brain: Brain,
    pub camera: Camera,
    pub tts: TtsEngine,
    pub reply: ReplyTarget,
    pub media: MediaOverrides,
    /// Phase 2 (custom firmware): how it listens. Stored now so the page can show it.
    pub listening: Listening,
    /// sha256 of the avatar's key (`nya_...`); the key itself is shown once.
    pub key_hash: String,
    /// The key's last four characters, to tell keys apart.
    pub key_hint: String,
    pub created: String,
    pub updated: String,
    /// Runtime only (the test box's "dry run"): Home Assistant calls are described, not made,
    /// and timers are not started.
    #[serde(skip)]
    pub dry_run: bool,
}

impl Default for Avatar {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            enabled: true,
            area: String::new(),
            aliases: Vec::new(),
            audio: AudioSource::default(),
            stt: SttEngine::default(),
            answer: AnswerMode::default(),
            brain: Brain::default(),
            camera: Camera::default(),
            tts: TtsEngine::default(),
            reply: ReplyTarget::default(),
            media: MediaOverrides::default(),
            listening: Listening::default(),
            key_hash: String::new(),
            key_hint: String::new(),
            created: String::new(),
            updated: String::new(),
            dry_run: false,
        }
    }
}

/// Where the avatar hears from. Phase 1: Home Assistant Assist (the stock Voice PE firmware
/// sends audio to HA; HA's pipeline does STT and hands the text to the avatar).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioSource {
    /// "ha_assist" (phase 1) or "stream" (phase 2, the thin-client firmware).
    pub kind: String,
    /// The room's `assist_satellite.*` entity (the Voice PE), when it has one.
    pub satellite: String,
    /// Silence (ms) before each reply and announcement, for a speaker that wakes up late and
    /// would cut off the first word. 0: none (no added latency).
    pub lead_in_ms: u32,
}

impl Default for AudioSource {
    fn default() -> Self {
        Self {
            kind: "ha_assist".into(),
            satellite: String::new(),
            lead_in_ms: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SttEngine {
    /// A Sothoth STT model, or "auto" (Sothoth chooses).
    pub model: String,
    pub language: String,
}

impl Default for SttEngine {
    fn default() -> Self {
        Self {
            model: "auto".into(),
            language: "en".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TtsEngine {
    /// A Sothoth TTS model, or "auto".
    pub model: String,
    /// The engine's voice; empty = its default.
    pub voice: String,
}

impl Default for TtsEngine {
    fn default() -> Self {
        Self {
            model: "auto".into(),
            voice: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AnswerMode {
    /// Answer when the device's wake word starts a turn (HA Assist, or phase 2 name detection).
    pub wake_word: bool,
    /// Answer `POST /avatars/<id>/trigger` (HA automations: "doorbell pressed, who's there").
    pub trigger: bool,
}

impl Default for AnswerMode {
    fn default() -> Self {
        Self {
            wake_word: true,
            trigger: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Brain {
    /// The fast model every turn starts on (a Sothoth model name).
    pub model: String,
    /// The bigger model the fast one can escalate to; empty = no escalation.
    pub big_model: String,
    /// The tool set (one of the avatar tool sets) that gives each tool its mode.
    pub tool_set: String,
    /// Said while the bigger model starts.
    pub filler: String,
    /// Extra instructions (persona, house rules).
    pub instructions: String,
    /// Match simple commands (lights, volume, timers) without a model.
    pub fast_path: bool,
}

impl Default for Brain {
    fn default() -> Self {
        Self {
            model: "auto".into(),
            big_model: String::new(),
            tool_set: "Avatar".into(),
            filler: "One moment.".into(),
            instructions: String::new(),
            fast_path: true,
        }
    }
}

/// The room camera, only ever read on demand (the `look` tool).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Camera {
    /// "none", "ha" (a `camera.*` entity through HA's camera proxy), "frigate" (a Frigate
    /// camera's latest.jpg) or "rtsp" (one frame with ffmpeg).
    pub kind: String,
    /// `camera.*` (kind ha) or the Frigate camera name (kind frigate).
    pub entity: String,
    /// rtsp://... (kind rtsp).
    pub url: String,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            kind: "none".into(),
            entity: String::new(),
            url: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReplyTarget {
    /// "source" (answer on the device that asked: HA's pipeline speaks it; triggers go to the
    /// room's satellite) or "media_player" (a chosen player).
    pub kind: String,
    pub entity: String,
}

impl Default for ReplyTarget {
    fn default() -> Self {
        Self {
            kind: "source".into(),
            entity: String::new(),
        }
    }
}

/// Per-room overrides of what the media routing detects from HA (device class, features).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MediaOverrides {
    /// The room's speaker for music (`media_player.*`).
    pub speaker: String,
    /// The room's TV for video.
    pub tv: String,
    /// Players never to use (a TV that HA calls a speaker, a group).
    pub ignore: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Listening {
    /// Seconds after an answer during which a follow-up needs no name.
    pub follow_up_seconds: u32,
    /// Every utterance in the room goes to the avatar (off: only those that name it).
    pub always: bool,
}

impl Default for Listening {
    fn default() -> Self {
        Self {
            follow_up_seconds: 10,
            always: false,
        }
    }
}

/// Nyarlathotep's own settings (the Avatars tab's Settings box).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Home Assistant's base URL; empty = from `haEnvFile` (HA_URL).
    pub ha_url: String,
    /// A file holding only the long-lived token.
    pub ha_token_file: String,
    /// An env file with HA_URL and HA_TOKEN (the scripts' `ha.env`).
    pub ha_env_file: String,
    /// Frigate's base URL, for Frigate cameras.
    pub frigate_url: String,
    /// Where avatars call Sothoth (the router's own port on loopback by default).
    pub sothoth_url: String,
    /// A Sothoth service key for those calls; empty = none (loopback is let in).
    pub sothoth_key_file: String,
    /// How Home Assistant reaches this router (spoken replies are served from here).
    pub public_url: String,
    /// The vision model the `look` tool sends frames to; empty = the first vision model.
    pub vision_model: String,
    /// Keep the text of answered turns in the audit (off: actions and timings only).
    pub log_transcripts: bool,
    /// With log_transcripts: how long that text is kept, "1h", "24h" or "always" (empty, as
    /// before this setting: always). Older text is removed from the audit by a sweep.
    pub transcript_keep: String,
    /// Tool sets by name (empty = only the built-in ones).
    pub tool_sets: BTreeMap<String, ToolSetConfig>,
    /// The app's config.json, whose `tools.sets` (the Tools tab's sets, TOOLS.md 3.1) avatars
    /// use too; empty = `$ABHOTH_HOME/config.json`, "off" = not at all.
    pub app_config_file: String,
    /// Keep each avatar's named STT model loaded: a 0.1 s silent clip through Sothoth this
    /// often (minutes; 0 = off), so the first turn after a quiet spell is not a cold start.
    pub keep_warm_minutes: u32,
    /// Where people are, for proactive speech (presence.rs): per-room overrides of the
    /// sensors and speaker found from HA.
    pub presence: Vec<PresenceRoom>,
    /// When there are people in more than one room: "all" of them, or the "latest" one.
    pub presence_multiple: String,
    /// Speak when HA entities change (doorbell, washing done, a door left open).
    pub proactive: Vec<ProactiveRule>,
    /// The morning briefing, the first time someone walks into a room in the morning.
    pub briefing: Briefing,
    /// The house's time zone (the briefing window, "this morning").
    pub time_zone: String,
}

/// One room's presence sensors and speaker; empty fields are found from HA.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PresenceRoom {
    pub area: String,
    /// `binary_sensor.*` that are on when someone is there.
    pub sensors: Vec<String>,
    /// `media_player.*` to speak on; "none" = never speak here.
    pub speaker: String,
}

/// When `entity` changes to `to` (from `from`, when given; `a|b` for either), and stays `to`
/// for `forSeconds`, the avatar answers `prompt` and says it where `room` says ("occupied", or
/// an area id).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProactiveRule {
    pub name: String,
    pub enabled: bool,
    /// Work it all out and audit what would be said, where; say nothing.
    pub dry_run: bool,
    pub avatar: String,
    pub entity: String,
    pub to: String,
    pub from: String,
    pub for_seconds: u32,
    pub prompt: String,
    pub room: String,
    /// Look at this camera first (the doorbell: "who's at the door").
    pub look: String,
    pub cooldown_seconds: u32,
}

impl Default for ProactiveRule {
    fn default() -> Self {
        Self {
            name: String::new(),
            enabled: false,
            dry_run: true,
            avatar: String::new(),
            entity: String::new(),
            to: "on".into(),
            from: String::new(),
            for_seconds: 0,
            prompt: String::new(),
            room: "occupied".into(),
            look: String::new(),
            cooldown_seconds: 300,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Briefing {
    pub enabled: bool,
    pub dry_run: bool,
    pub avatar: String,
    /// Local "HH:MM".
    pub start: String,
    pub end: String,
    pub prompt: String,
    /// Areas it may happen in (empty: any with a speaker).
    pub areas: Vec<String>,
    /// The weather entity for the briefing (its daily forecast).
    pub weather: String,
    /// A folder of the news pipeline's episodes (`<dir>/<YYYY-MM-DD>/script.json`): today's
    /// first three stories are the headlines. Empty: no news.
    pub news_dir: String,
}

impl Default for Briefing {
    fn default() -> Self {
        Self {
            enabled: false,
            dry_run: true,
            avatar: String::new(),
            start: "06:00".into(),
            end: "11:00".into(),
            prompt: "Good morning. Give a short spoken morning briefing from the context: today's weather, then the three AI news headlines. Say only what the context gives: no calendar, reminders or anything else. Under 40 seconds, no lists read out as lists.".into(),
            areas: Vec::new(),
            weather: "weather.forecast_home".into(),
            news_dir: String::new(),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            ha_url: String::new(),
            ha_token_file: String::new(),
            ha_env_file: "/run/secrets/ha.env".into(),
            frigate_url: String::new(),
            sothoth_url: String::new(),
            sothoth_key_file: String::new(),
            public_url: String::new(),
            vision_model: String::new(),
            log_transcripts: false,
            transcript_keep: String::new(),
            tool_sets: BTreeMap::new(),
            app_config_file: String::new(),
            keep_warm_minutes: 0,
            presence: Vec::new(),
            presence_multiple: "all".into(),
            proactive: Vec::new(),
            briefing: Briefing::default(),
            time_zone: "Europe/London".into(),
        }
    }
}

impl Settings {
    /// Every tool set: the configured ones, then the built-in ones not configured.
    pub fn all_sets(&self) -> Vec<(String, ToolSetConfig, &'static str)> {
        self.all_sets_with(&BTreeMap::new())
    }

    /// Every tool set, by source: the app's (`tools.sets`, "app") first, then the avatars' own
    /// ("avatars"), then the built-in ones ("built-in") no other set has the name of.
    pub fn all_sets_with(
        &self,
        app: &BTreeMap<String, ToolSetConfig>,
    ) -> Vec<(String, ToolSetConfig, &'static str)> {
        let mut out: Vec<(String, ToolSetConfig, &'static str)> = app
            .iter()
            .map(|(k, v)| (k.clone(), v.clone(), "app"))
            .collect();
        for (k, v) in &self.tool_sets {
            if !out.iter().any(|(n, _, _)| n.eq_ignore_ascii_case(k)) {
                out.push((k.clone(), v.clone(), "avatars"));
            }
        }
        for b in BUILT_IN_SETS {
            if !out.iter().any(|(k, _, _)| k.eq_ignore_ascii_case(b)) {
                out.push((
                    b.to_string(),
                    built_in_set(b).unwrap_or_default(),
                    "built-in",
                ));
            }
        }
        out
    }

    pub fn find_set(&self, name: &str) -> ToolSetConfig {
        self.find_set_with(&BTreeMap::new(), name)
    }

    pub fn find_set_with(
        &self,
        app: &BTreeMap<String, ToolSetConfig>,
        name: &str,
    ) -> ToolSetConfig {
        self.all_sets_with(app)
            .into_iter()
            .find(|(k, _, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, s, _)| s)
            .or_else(|| built_in_set("Avatar"))
            .unwrap_or_default()
    }
}

/// A tool's mode in a set: listed, else the set's `unlisted` (default/on count as allow).
pub fn tool_mode(set: &ToolSetConfig, tool: &str) -> orca_core::agent::tool_sets::ToolMode {
    use orca_core::agent::tool_sets::{ToolMode, Unlisted};
    if let Some(m) = set.modes.get(tool).and_then(|m| ToolMode::parse(m)) {
        return m;
    }
    match Unlisted::parse(&set.unlisted) {
        Unlisted::Mode(m) => m,
        Unlisted::Default | Unlisted::On => ToolMode::Allow,
    }
}

/// A valid avatar id: 1-40 of a-z, 0-9, '-' and '_', starting with a letter or digit.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && !id.starts_with(['-', '_'])
}

/// A slug from a name ("Den Avatar" -> "den-avatar").
pub fn slug(name: &str) -> String {
    let mut s = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c.to_ascii_lowercase());
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
    }
    let s = s.trim_end_matches('-').to_string();
    s.chars().take(40).collect()
}

impl Avatar {
    /// Check what a person typed; `Err` names the first problem.
    pub fn validate(&self) -> Result<(), String> {
        if !valid_id(&self.id) {
            return Err("the id must be 1-40 of a-z, 0-9, - and _".into());
        }
        if self.name.trim().is_empty() {
            return Err("give the avatar a name".into());
        }
        if self.area.trim().is_empty() {
            return Err("choose the avatar's room (a Home Assistant area)".into());
        }
        if !matches!(self.audio.kind.as_str(), "ha_assist" | "stream") {
            return Err("audio source: ha_assist or stream".into());
        }
        if !matches!(
            self.camera.kind.as_str(),
            "none" | "ha" | "frigate" | "rtsp"
        ) {
            return Err("camera: none, ha, frigate or rtsp".into());
        }
        if self.camera.kind == "ha" && !self.camera.entity.starts_with("camera.") {
            return Err("an HA camera is a camera.* entity".into());
        }
        if self.camera.kind == "frigate" && self.camera.entity.trim().is_empty() {
            return Err("name the Frigate camera".into());
        }
        if self.camera.kind == "rtsp"
            && !(self.camera.url.starts_with("rtsp://") || self.camera.url.starts_with("rtsps://"))
        {
            return Err("an RTSP camera needs an rtsp:// URL".into());
        }
        if !matches!(self.reply.kind.as_str(), "source" | "media_player") {
            return Err("reply target: source or media_player".into());
        }
        if self.reply.kind == "media_player" && !self.reply.entity.starts_with("media_player.") {
            return Err("choose the media player replies go to".into());
        }
        if self.brain.model.trim().is_empty() {
            return Err("choose the brain's model".into());
        }
        if self.listening.follow_up_seconds > 120 {
            return Err("the follow-up window is at most 120 s".into());
        }
        Ok(())
    }

    /// The avatar as the page sees it (never the key hash).
    pub fn public(&self) -> serde_json::Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        if let Some(o) = v.as_object_mut() {
            o.remove("keyHash");
        }
        v
    }
}

/// How long the text of answered turns (heard, said) stays in the audit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKeep {
    /// Not written; a sweep removes any that is there.
    Off,
    /// Written, and removed once older than this.
    For(std::time::Duration),
    Always,
}

impl Settings {
    pub fn text_keep(&self) -> TextKeep {
        if !self.log_transcripts {
            return TextKeep::Off;
        }
        match self.transcript_keep.trim() {
            "" | "always" => TextKeep::Always,
            "24h" => TextKeep::For(std::time::Duration::from_secs(24 * 3600)),
            // "1h", and anything unknown: the shorter keep
            _ => TextKeep::For(std::time::Duration::from_secs(3600)),
        }
    }

    /// Answered turns' text goes into the audit (for now; the sweep expires it).
    pub fn keeps_text(&self) -> bool {
        self.text_keep() != TextKeep::Off
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orca_core::agent::tool_sets::ToolMode;

    #[test]
    fn slugs_and_ids() {
        assert_eq!(slug("Den Avatar"), "den-avatar");
        assert_eq!(slug("  Sam's Room!! "), "sam-s-room");
        assert!(valid_id("den"));
        assert!(!valid_id("-den"));
        assert!(!valid_id("Den"));
        assert!(!valid_id(""));
    }

    #[test]
    fn built_in_sets_give_modes() {
        let s = Settings::default();
        let ro = s.find_set("Avatar read-only");
        assert_eq!(tool_mode(&ro, "ha_control"), ToolMode::Off);
        assert_eq!(tool_mode(&ro, "ha_state"), ToolMode::Allow);
        let chat = s.find_set("chat only");
        assert_eq!(tool_mode(&chat, "look"), ToolMode::Off);
        assert_eq!(tool_mode(&chat, "escalate"), ToolMode::Allow);
        // an unknown set falls back to Avatar
        assert_eq!(tool_mode(&s.find_set("nope"), "look"), ToolMode::Allow);
        assert_eq!(s.all_sets().len(), 3);
    }

    #[test]
    fn validate_names_the_problem() {
        let mut a = Avatar {
            id: "den".into(),
            name: "Den".into(),
            area: "den".into(),
            ..Default::default()
        };
        assert!(a.validate().is_ok());
        a.camera.kind = "rtsp".into();
        assert!(a.validate().unwrap_err().contains("rtsp"));
        a.camera = Camera::default();
        a.reply.kind = "media_player".into();
        assert!(a.validate().unwrap_err().contains("media player"));
    }

    #[test]
    fn public_view_hides_the_hash() {
        let a = Avatar {
            key_hash: "abc".into(),
            ..Default::default()
        };
        assert!(a.public().get("keyHash").is_none());
    }
}
