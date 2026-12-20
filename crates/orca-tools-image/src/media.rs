//! `speak`, `transcribe`, `make_music` and `make_video` (D156 section 3.4): one tool per kind, sent through
//! the Sothoth Router's media routes (with the user's engine preference, `engine_prefs`) or to
//! the kind's Local Engine (`orca_core::media_route`). No tool parameter picks the engine: the
//! user's preference does, and `model` picks the engine serving that model.

use std::path::{Path, PathBuf};
use std::time::Duration;

use orca_abstractions::{Tool, ToolContext, ToolRenderHints, ToolResult, ToolRiskLevel};
use orca_core::config::LmStudioConfig;
use orca_core::engine_prefs;
use orca_core::media_route::{self, LocalEngine, Target};
use orca_tools_common::required_str;
use serde_json::{Value, json};

/// How long a call may take when the engine does not say (music runs for minutes).
const SPEECH_TIMEOUT: u64 = 300;
const MUSIC_TIMEOUT: u64 = 3600;
/// A video waits for a free ComfyUI and renders for minutes.
const VIDEO_TIMEOUT: u64 = 5400;

fn opt_str<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    args.get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// `args` with a layout alias in `model` (`image`, `music`) resolved to the model the active
/// layout maps it to (LAYOUTS-V2.md 4.1); unchanged when it names no alias. An alias that names
/// nothing now (`auto` or set nowhere, with no model of its kind known to be loaded) or `auto`
/// itself: no model, so the router places the request on whatever is loaded (LAYOUTS-V2.md 9.1).
pub fn with_model_alias(lm: Option<&LmStudioConfig>, args: &Value) -> Value {
    let mut out = args.clone();
    if let (Some(lm), Some(m)) = (lm, opt_str(args, "model")) {
        if m.eq_ignore_ascii_case(orca_core::router_mode::AUTO) && lm.is_router() {
            if let Some(o) = out.as_object_mut() {
                o.remove("model");
            }
            return out;
        }
        match orca_core::router_mode::alias_now_cached(lm, m) {
            orca_core::router_mode::AliasNow::Model(t) if t != m => {
                out["model"] = Value::String(t);
            }
            orca_core::router_mode::AliasNow::Unresolved => {
                if let Some(o) = out.as_object_mut() {
                    o.remove("model");
                }
            }
            _ => {}
        }
    }
    out
}

fn slug(text: &str) -> String {
    let mut s = String::new();
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            s.push(c);
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
        if s.len() >= 30 {
            break;
        }
    }
    let s = s.trim_end_matches('-').to_string();
    if s.is_empty() { "audio".into() } else { s }
}

fn stamp() -> String {
    orca_core::session::DotNetDateTime::now().compact_stamp()
}

/// Where audio goes when the call names no path: `<home>/.openorca/audio`.
pub fn default_audio_dir() -> PathBuf {
    orca_core::config::manager::user_profile()
        .join(".openorca")
        .join("audio")
}

/// Where videos go when the call names no path: `<home>/.openorca/video`.
pub fn default_video_dir() -> PathBuf {
    orca_core::config::manager::user_profile()
        .join(".openorca")
        .join("video")
}

fn save(shown: &str, full: &Path, bytes: &[u8]) -> Result<(), String> {
    (|| {
        if let Some(d) = full.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(full, bytes)
    })()
    .map_err(|e| format!("Failed to save audio to '{shown}': {e}"))
}

/// A request prepared for the target: the URL, its auth and the preference header.
struct Call {
    rb: reqwest::RequestBuilder,
    /// Said in the answer: `Served by: …` from a router, else the Local Engine's id.
    local: Option<String>,
}

fn call(
    target: &Target,
    kind: &str,
    router_path: &str,
    local_path: &str,
    timeout: u64,
) -> Result<Call, String> {
    let http = reqwest::Client::builder()
        .build()
        .map_err(|e| e.to_string())?;
    Ok(match target {
        Target::Router { base, key, prefer } => {
            let rb = http
                .post(format!("{base}{router_path}"))
                .timeout(Duration::from_secs(timeout))
                .bearer_auth(key);
            let rb = match prefer {
                Some(h) => rb.header(engine_prefs::PREFER_HEADER, h.as_str()),
                None => engine_prefs::prefer(rb, kind),
            };
            Call { rb, local: None }
        }
        Target::Local(e) => {
            let mut rb = http
                .post(format!("{}{local_path}", e.url.trim_end_matches('/')))
                .timeout(Duration::from_secs(e.timeout_seconds.unwrap_or(timeout)));
            if let Some(k) = &e.key {
                rb = rb.bearer_auth(k);
            }
            Call {
                rb,
                local: Some(e.id.clone()),
            }
        }
    })
}

/// Send; the answer's bytes, its content type and the "served by" line, or the tool's error.
async fn send(c: Call, what: &str) -> Result<(Vec<u8>, String, Option<String>), String> {
    let window = orca_core::client::reconnect::DEFAULT_WINDOW;
    let r = orca_core::client::reconnect::send_media(c.rb, window)
        .await
        .map_err(|e| {
            if e.is_timeout() {
                format!("The {what} engine did not answer in time.")
            } else {
                format!("Could not reach the {what} engine: {}", e.without_url())
            }
        })?;
    let status = r.status();
    let served = engine_prefs::served_line(r.headers()).or_else(|| {
        c.local
            .map(|id| format!("{}{id} (Local Engines)", engine_prefs::SERVED_PREFIX))
    });
    let ct = r
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let body = r
        .bytes()
        .await
        .map_err(|e| format!("Failed to read the answer: {e}"))?;
    if !status.is_success() {
        let text = String::from_utf8_lossy(&body);
        let msg = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .and_then(Value::as_str)
                    .map(String::from)
            })
            .unwrap_or_else(|| text.chars().take(500).collect());
        return Err(format!(
            "The {what} engine answered {}: {msg}",
            status.as_u16()
        ));
    }
    Ok((body.to_vec(), ct, served))
}

fn local_api_error(e: &LocalEngine, kind: &str, wants: &[&str]) -> Option<String> {
    (!wants.contains(&e.api.as_str())).then(|| {
        format!(
            "The {kind} engine `{}` speaks {}, which goes through the local Sothoth (this tool calls only {} directly), and the local Sothoth is not running here. It runs with the app and the web UI in Local Engines mode; or use a Sothoth Router.",
            e.id,
            e.api,
            wants.join(" or ")
        )
    })
}

fn ext_for(ct: &str, asked: Option<&str>) -> &'static str {
    match (ct, asked) {
        (c, _) if c.contains("mpeg") || c.contains("mp3") => "mp3",
        (c, _) if c.contains("wav") => "wav",
        (c, _) if c.contains("ogg") || c.contains("opus") => "ogg",
        (c, _) if c.contains("flac") => "flac",
        (_, Some("mp3")) => "mp3",
        (_, Some("opus")) => "ogg",
        (_, Some("flac")) => "flac",
        _ => "wav",
    }
}

fn output_path(args: &Value, stem: &str, ext: &str) -> String {
    match opt_str(args, "save_path") {
        Some(p) => p.to_string(),
        None => default_audio_dir()
            .join(format!("{}_{}.{ext}", stamp(), slug(stem)))
            .display()
            .to_string(),
    }
}

fn finish(mut text: String, served: Option<String>) -> ToolResult {
    if let Some(s) = served {
        text.push('\n');
        text.push_str(&s);
    }
    ToolResult::success(text)
}

const SAVE_PATH: &str = "Full absolute file path to save to (e.g. C:/projects/game/assets/intro.mp3). Omit to save in a default folder unrelated to your project.";
const MODEL: &str =
    "A model name to use (picks the engine serving it). Omit for the user's chosen engine.";

// ── speak ──

pub struct SpeakTool {
    pub lm: LmStudioConfig,
}

#[async_trait::async_trait]
impl Tool for SpeakTool {
    fn name(&self) -> &str {
        "speak"
    }
    fn description(&self) -> &str {
        "Turn text into speech with the user's text-to-speech engine. Saves an audio file and returns its path."
    }
    fn risk_level(&self) -> ToolRiskLevel {
        ToolRiskLevel::Moderate
    }
    fn parameter_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "The text to speak"},
                "voice": {"type": "string", "description": "A voice the engine knows. Omit for its default."},
                "format": {"type": "string", "enum": ["mp3", "wav", "opus", "flac"], "description": "Audio format. Omit for mp3."},
                "model": {"type": "string", "description": MODEL},
                "save_path": {"type": "string", "description": SAVE_PATH}
            },
            "required": ["text"]
        })
    }
    fn render_hints(&self) -> Option<ToolRenderHints> {
        Some(ToolRenderHints {
            emoji: "\u{1f5e3}",
            short_description: "Speak",
            summary_arg_keys: &["text"],
            aliases: &[],
        })
    }
    async fn execute(&self, args: &Value, ctx: &ToolContext) -> ToolResult {
        let args = &with_model_alias(Some(&self.lm), args);
        let text = match required_str(args, "text") {
            Ok(t) => t,
            Err(e) => return ToolResult::error(e),
        };
        let kind = engine_prefs::kinds::TTS;
        let target = match media_route::target(&self.lm, kind, opt_str(args, "model")) {
            Ok(t) => t,
            Err(e) => return ToolResult::error(e),
        };
        let model = match &target {
            Target::Local(e) => {
                if let Some(err) = local_api_error(e, "speech", &["openai-speech"]) {
                    return ToolResult::error(err);
                }
                e.model.clone()
            }
            Target::Router { .. } => opt_str(args, "model").map(String::from),
        };
        let format = opt_str(args, "format").unwrap_or("mp3");
        let mut body = json!({"input": text, "response_format": format});
        if let Some(m) = model {
            body["model"] = json!(m);
        }
        if let Some(v) = opt_str(args, "voice") {
            body["voice"] = json!(v);
        }
        let c = match call(
            &target,
            kind,
            "/audio/speech",
            "/audio/speech",
            SPEECH_TIMEOUT,
        ) {
            Ok(c) => c,
            Err(e) => return ToolResult::error(e),
        };
        let (bytes, ct, served) = match send(
            Call {
                rb: c.rb.json(&body),
                local: c.local,
            },
            "speech",
        )
        .await
        {
            Ok(x) => x,
            Err(e) => return ToolResult::error(e),
        };
        let out = output_path(args, text, ext_for(&ct, Some(format)));
        if let Err(e) = save(&out, &ctx.full_path(&out), &bytes) {
            return ToolResult::error(e);
        }
        finish(format!("Audio saved: {out}"), served)
    }
}

// ── transcribe ──

pub struct TranscribeTool {
    pub lm: LmStudioConfig,
}

#[async_trait::async_trait]
impl Tool for TranscribeTool {
    fn name(&self) -> &str {
        "transcribe"
    }
    fn description(&self) -> &str {
        "Transcribe an audio file (speech to text) with the user's transcription engine. Returns the text."
    }
    fn risk_level(&self) -> ToolRiskLevel {
        ToolRiskLevel::Moderate
    }
    fn parameter_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "The audio file to transcribe (wav, mp3, ogg, flac, m4a, webm)"},
                "language": {"type": "string", "description": "The spoken language as an ISO code (e.g. en). Omit to detect it."},
                "model": {"type": "string", "description": MODEL}
            },
            "required": ["path"]
        })
    }
    fn render_hints(&self) -> Option<ToolRenderHints> {
        Some(ToolRenderHints {
            emoji: "\u{1f3a7}",
            short_description: "Transcribe",
            summary_arg_keys: &["path"],
            aliases: &[],
        })
    }
    async fn execute(&self, args: &Value, ctx: &ToolContext) -> ToolResult {
        let args = &with_model_alias(Some(&self.lm), args);
        let path = match required_str(args, "path") {
            Ok(p) => p,
            Err(e) => return ToolResult::error(e),
        };
        let full = ctx.full_path(path);
        let bytes = match std::fs::read(&full) {
            Ok(b) => b,
            Err(e) => return ToolResult::error(format!("Could not read '{path}': {e}")),
        };
        let kind = engine_prefs::kinds::STT;
        let target = match media_route::target(&self.lm, kind, opt_str(args, "model")) {
            Ok(t) => t,
            Err(e) => return ToolResult::error(e),
        };
        let model = match &target {
            Target::Local(e) => {
                if let Some(err) = local_api_error(e, "transcription", &["openai-stt"]) {
                    return ToolResult::error(err);
                }
                e.model.clone()
            }
            Target::Router { .. } => opt_str(args, "model").map(String::from),
        };
        let name = full
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "audio.wav".into());
        let mut form = reqwest::multipart::Form::new()
            .part(
                "file",
                reqwest::multipart::Part::bytes(bytes).file_name(name),
            )
            .text("model", model.unwrap_or_else(|| "whisper-1".into()))
            .text("response_format", "json");
        if let Some(l) = opt_str(args, "language") {
            form = form.text("language", l.to_string());
        }
        let c = match call(
            &target,
            kind,
            "/audio/transcriptions",
            "/audio/transcriptions",
            SPEECH_TIMEOUT,
        ) {
            Ok(c) => c,
            Err(e) => return ToolResult::error(e),
        };
        let (body, _, served) = match send(
            Call {
                rb: c.rb.multipart(form),
                local: c.local,
            },
            "transcription",
        )
        .await
        {
            Ok(x) => x,
            Err(e) => return ToolResult::error(e),
        };
        let raw = String::from_utf8_lossy(&body);
        let text = serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| v["text"].as_str().map(String::from))
            .unwrap_or_else(|| raw.trim().to_string());
        finish(text, served)
    }
}

// ── make_music ──

pub struct MakeMusicTool {
    pub lm: LmStudioConfig,
}

#[async_trait::async_trait]
impl Tool for MakeMusicTool {
    fn name(&self) -> &str {
        "make_music"
    }
    fn description(&self) -> &str {
        "Generate instrumental music (no vocals) from a text description with the user's music engine. Saves an MP3 and returns its path. It can take several minutes."
    }
    fn risk_level(&self) -> ToolRiskLevel {
        ToolRiskLevel::Moderate
    }
    fn parameter_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "prompt": {"type": "string", "description": "Genre, mood, instruments and tempo, e.g. 'calm lo-fi piano, 80 bpm'"},
                "seconds": {"type": "integer", "description": "Length in seconds (e.g. 30). Omit for the engine's default."},
                "bpm": {"type": "integer", "description": "Tempo. Omit to leave it to the prompt."},
                "negative": {"type": "string", "description": "What to avoid (e.g. 'vocals, drums')."},
                "model": {"type": "string", "description": MODEL},
                "save_path": {"type": "string", "description": SAVE_PATH}
            },
            "required": ["prompt"]
        })
    }
    fn render_hints(&self) -> Option<ToolRenderHints> {
        Some(ToolRenderHints {
            emoji: "\u{1f3b5}",
            short_description: "Make music",
            summary_arg_keys: &["prompt"],
            aliases: &[],
        })
    }
    async fn execute(&self, args: &Value, ctx: &ToolContext) -> ToolResult {
        let args = &with_model_alias(Some(&self.lm), args);
        let prompt = match required_str(args, "prompt") {
            Ok(p) => p,
            Err(e) => return ToolResult::error(e),
        };
        let kind = engine_prefs::kinds::MUSIC;
        let target = match media_route::target(&self.lm, kind, opt_str(args, "model")) {
            Ok(t) => t,
            Err(e) => return ToolResult::error(e),
        };
        let mut body = json!({"prompt": prompt});
        for k in ["seconds", "bpm"] {
            if let Some(n) = args.get(k).and_then(Value::as_u64) {
                body[k] = json!(n);
            }
        }
        if let Some(n) = opt_str(args, "negative") {
            body["negative"] = json!(n);
        }
        match &target {
            Target::Local(e) => {
                if let Some(err) = local_api_error(e, "music", &["sa3"]) {
                    return ToolResult::error(err);
                }
                body["wait"] = json!(true);
            }
            Target::Router { .. } => {
                if let Some(m) = opt_str(args, "model") {
                    body["model"] = json!(m);
                }
            }
        }
        let c = match call(&target, kind, "/audio/music", "/generate", MUSIC_TIMEOUT) {
            Ok(c) => c,
            Err(e) => return ToolResult::error(e),
        };
        let (bytes, ct, served) = match send(
            Call {
                rb: c.rb.json(&body),
                local: c.local,
            },
            "music",
        )
        .await
        {
            Ok(x) => x,
            Err(e) => return ToolResult::error(e),
        };
        if ct.contains("json") {
            let text = String::from_utf8_lossy(&bytes);
            return ToolResult::error(format!(
                "The music engine answered with JSON instead of audio: {}",
                text.chars().take(300).collect::<String>()
            ));
        }
        let out = output_path(args, prompt, ext_for(&ct, Some("mp3")));
        if let Err(e) = save(&out, &ctx.full_path(&out), &bytes) {
            return ToolResult::error(e);
        }
        finish(format!("Music saved: {out}\nPrompt: {prompt}"), served)
    }
}

// ── make_video ──

pub struct MakeVideoTool {
    pub lm: LmStudioConfig,
}

/// The MP4 out of a `/video/generations` answer (`data[0].b64_json`).
pub fn video_bytes(body: &[u8]) -> Result<Vec<u8>, String> {
    use base64::Engine as _;
    let v: Value = serde_json::from_slice(body)
        .map_err(|e| format!("The video engine did not answer with JSON: {e}"))?;
    let b64 = v
        .pointer("/data/0/b64_json")
        .and_then(Value::as_str)
        .ok_or("The video engine's answer has no video in it.")?;
    base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| format!("The video engine's answer is not valid base64: {e}"))
}

#[async_trait::async_trait]
impl Tool for MakeVideoTool {
    fn name(&self) -> &str {
        "make_video"
    }
    fn description(&self) -> &str {
        "Generate a short video clip (no sound) from a text description with the user's video engine. Saves an MP4 and returns its path. It can take several minutes."
    }
    fn risk_level(&self) -> ToolRiskLevel {
        ToolRiskLevel::Moderate
    }
    fn parameter_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "prompt": {"type": "string", "description": "What happens in the clip: subject, action, camera and style, e.g. 'a red fox running through snow, slow motion, cinematic'"},
                "seconds": {"type": "integer", "description": "Length in seconds (1 to 10). Omit for 5."},
                "size": {"type": "string", "description": "Shape as WIDTHxHEIGHT (e.g. 1280x720 for landscape, 720x1280 for portrait). The engine picks its nearest size. Omit for landscape."},
                "negative": {"type": "string", "description": "What to avoid (e.g. 'text, watermark')."},
                "model": {"type": "string", "description": MODEL},
                "save_path": {"type": "string", "description": "Full absolute file path to save to (e.g. C:/projects/site/assets/intro.mp4). Omit to save in a default folder unrelated to your project."}
            },
            "required": ["prompt"]
        })
    }
    fn render_hints(&self) -> Option<ToolRenderHints> {
        Some(ToolRenderHints {
            emoji: "\u{1f3ac}",
            short_description: "Make video",
            summary_arg_keys: &["prompt"],
            aliases: &[],
        })
    }
    async fn execute(&self, args: &Value, ctx: &ToolContext) -> ToolResult {
        let args = &with_model_alias(Some(&self.lm), args);
        let prompt = match required_str(args, "prompt") {
            Ok(p) => p,
            Err(e) => return ToolResult::error(e),
        };
        let kind = engine_prefs::kinds::VIDEO;
        let target = match media_route::target(&self.lm, kind, opt_str(args, "model")) {
            Ok(t) => t,
            Err(e) => return ToolResult::error(e),
        };
        if let Target::Local(e) = &target {
            return ToolResult::error(format!(
                "The video engine `{}` speaks {}, which goes through the local Sothoth (it builds the video workflow), and the local Sothoth is not running here. It runs with the app and the web UI in Local Engines mode; or use a Sothoth Router.",
                e.id, e.api
            ));
        }
        let mut body = json!({"prompt": prompt});
        if let Some(n) = args.get("seconds").and_then(Value::as_u64) {
            body["seconds"] = json!(n.clamp(1, 10));
        }
        for k in ["size", "negative", "model"] {
            if let Some(v) = opt_str(args, k) {
                body[k] = json!(v);
            }
        }
        let c = match call(
            &target,
            kind,
            "/video/generations",
            "/video/generations",
            VIDEO_TIMEOUT,
        ) {
            Ok(c) => c,
            Err(e) => return ToolResult::error(e),
        };
        let (bytes, _, served) = match send(
            Call {
                rb: c.rb.json(&body),
                local: c.local,
            },
            "video",
        )
        .await
        {
            Ok(x) => x,
            Err(e) => return ToolResult::error(e),
        };
        let mp4 = match video_bytes(&bytes) {
            Ok(b) => b,
            Err(e) => return ToolResult::error(e),
        };
        let out = match opt_str(args, "save_path") {
            Some(p) => p.to_string(),
            None => default_video_dir()
                .join(format!("{}_{}.mp4", stamp(), slug(prompt)))
                .display()
                .to_string(),
        };
        if let Err(e) = save(&out, &ctx.full_path(&out), &mp4) {
            return ToolResult::error(e.replace("save audio", "save the video"));
        }
        finish(format!("Video saved: {out}\nPrompt: {prompt}"), served)
    }
}

// ── models_available ──

/// `models_available(kind)` (LAYOUTS-V2.md 4.4): the router's models of a kind with their
/// state (loaded, on demand, down), card, speed and load cost, so an agent can pick one and
/// pass it as `model`. Read-only: it never loads anything.
pub struct ModelsAvailableTool {
    pub lm: LmStudioConfig,
}

pub const MODELS_AVAILABLE: &str = "models_available";

#[async_trait::async_trait]
impl Tool for ModelsAvailableTool {
    fn name(&self) -> &str {
        MODELS_AVAILABLE
    }
    fn description(&self) -> &str {
        "List the models of a kind (llm, image, video, music, tts, stt, embedding) the router can run: which are loaded now, which it loads on demand (load time, and what loading would stop) and which are down, with each model's card (strengths, weaknesses, prompt tips, sizes, edit support, licence) and its measured speed. Use it to choose the `model` for generate_image, edit_image, make_music, speak or make_video. It never loads anything."
    }
    fn risk_level(&self) -> ToolRiskLevel {
        ToolRiskLevel::ReadOnly
    }
    fn parameter_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "kind": {"type": "string", "enum": ["llm", "image", "video", "music", "tts", "stt", "embedding", "all"],
                         "description": "The kind of model; 'all' lists every kind."}
            },
            "required": ["kind"]
        })
    }
    fn render_hints(&self) -> Option<ToolRenderHints> {
        Some(ToolRenderHints {
            emoji: "\u{1f9e9}",
            short_description: "Models available",
            summary_arg_keys: &["kind"],
            aliases: &[],
        })
    }
    async fn execute(&self, args: &Value, _ctx: &ToolContext) -> ToolResult {
        let kind = opt_str(args, "kind").unwrap_or("all").to_ascii_lowercase();
        let kinds: Vec<String> = if kind == "all" {
            Vec::new()
        } else {
            let k = orca_core::orchestration::custom_agents::normalize_watches([kind.as_str()]);
            if k.is_empty() {
                return ToolResult::error(format!(
                    "Unknown kind '{kind}': one of llm, image, video, music, tts, stt, embedding, all."
                ));
            }
            k
        };
        let config = orca_core::config::OrcaConfig {
            lm_studio: self.lm.clone(),
            ..Default::default()
        };
        match orca_core::router_available::for_config(&config).await {
            Ok(doc) => ToolResult::success(orca_core::router_available::detail(&doc, &kinds)),
            Err(e) => ToolResult::error(format!("Could not list the models: {e}")),
        }
    }
}

/// The media tools for a connection.
pub fn tools(lm: &LmStudioConfig) -> Vec<std::sync::Arc<dyn Tool>> {
    vec![
        std::sync::Arc::new(SpeakTool { lm: lm.clone() }),
        std::sync::Arc::new(TranscribeTool { lm: lm.clone() }),
        std::sync::Arc::new(MakeMusicTool { lm: lm.clone() }),
        std::sync::Arc::new(MakeVideoTool { lm: lm.clone() }),
        std::sync::Arc::new(ModelsAvailableTool { lm: lm.clone() }),
    ]
}
