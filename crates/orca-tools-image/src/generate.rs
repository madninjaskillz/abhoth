//! `generate_image` and `edit_image`: the OpenAI-compatible images API
//! (`/images/generations`, `/images/edits`), saving the returned `b64_json` image.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use orca_abstractions::{Tool, ToolContext, ToolRenderHints, ToolResult, ToolRiskLevel};
use orca_core::config::{AgentUncensoredConfig, ImageGenerationConfig, LmStudioConfig};
use orca_core::media_route;
use orca_tools_common::required_str;
use serde_json::{Value, json};

const DISABLED: &str = "Image generation is disabled. Expose an image engine as a tool in Settings \u{2192} Local Engines (or turn on imageGen.enabled in /config).";

/// The `/uncensored` switch, shared with the host so a flip applies to the next call.
pub type SharedUncensored = Arc<Mutex<AgentUncensoredConfig>>;

/// `AgentUncensoredConfig.ActiveImageModel`: the image model while the switch is on.
pub fn active_image_model(u: &AgentUncensoredConfig) -> Option<String> {
    if !u.is_on() {
        return None;
    }
    u.image_model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
}

/// `AgentUncensoredConfig.ResolveImageModel`: the model an image request is sent with.
/// Without an uncensored model: the argument, else the configured one. With one: it replaces
/// the default, and an argument that only names the configured default; any other model
/// asked for is kept.
pub fn resolve_image_model(
    requested: Option<&str>,
    configured: Option<&str>,
    uncensored_model: Option<&str>,
) -> Option<String> {
    let Some(unc) = uncensored_model else {
        return requested.or(configured).map(str::to_string);
    };
    let Some(req) = requested.filter(|r| !r.trim().is_empty()) else {
        return Some(unc.to_string());
    };
    match configured {
        Some(c) if req.trim().eq_ignore_ascii_case(c.trim()) => Some(unc.to_string()),
        _ => Some(req.to_string()),
    }
}

/// The router's answer when no engine for the requested image model is up.
fn no_backend(err: &str) -> bool {
    err.starts_with("Server returned 503") && err.contains("no image backend available")
}

/// Whether the call itself named a model other than the configured default.
fn names_own_model(requested: Option<&str>, configured: Option<&str>) -> bool {
    match requested.map(str::trim).filter(|r| !r.is_empty()) {
        None => false,
        Some(r) => !configured.is_some_and(|c| r.eq_ignore_ascii_case(c.trim())),
    }
}

/// `ImageGenerationConfig.ResolveOutputDirectory`.
pub fn resolve_output_directory(config: &ImageGenerationConfig) -> PathBuf {
    if config.output_directory.trim().is_empty() {
        orca_core::config::manager::user_profile()
            .join(".openorca")
            .join("images")
    } else {
        PathBuf::from(&config.output_directory)
    }
}

/// A string as `Utf8JsonWriter` writes it with the default `JavaScriptEncoder`: printable
/// ASCII except the HTML-sensitive characters as is, everything else `\uXXXX` (UTF-16 units).
fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\u0022"),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' if !matches!(c, '<' | '>' | '&' | '\'' | '+' | '`') => out.push(c),
            _ => {
                let mut units = [0u16; 2];
                for u in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{u:04X}"));
                }
            }
        }
    }
    out.push('"');
    out
}

/// `BuildRequestBody`: `{"prompt", "size"?, "model"?, "n": 1, "response_format": "b64_json"}`.
fn generation_body(prompt: &str, size: Option<&str>, model: Option<&str>) -> String {
    let mut body = format!("{{\"prompt\":{}", json_string(prompt));
    if let Some(size) = size {
        body.push_str(&format!(",\"size\":{}", json_string(size)));
    }
    if let Some(model) = model {
        body.push_str(&format!(",\"model\":{}", json_string(model)));
    }
    body.push_str(",\"n\":1,\"response_format\":\"b64_json\"}");
    body
}

/// `MakeSlug`: letters and digits lowercased, spaces as single underscores, at most
/// `max_len` characters, no trailing underscore.
fn make_slug(text: &str, max_len: usize) -> String {
    let mut sb = String::new();
    let mut len = 0;
    for c in text.chars() {
        if c.is_alphanumeric() {
            for l in c.to_lowercase() {
                sb.push(l);
            }
            len += 1;
        } else if c == ' ' && len > 0 && !sb.ends_with('_') {
            sb.push('_');
            len += 1;
        }
        if len >= max_len {
            break;
        }
    }
    sb.trim_end_matches('_').to_string()
}

fn timestamp() -> String {
    orca_core::session::DotNetDateTime::now().compact_stamp()
}

/// A string argument that may be absent or null.
fn opt_str<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    args.get(name).and_then(Value::as_str)
}

fn client(config: &ImageGenerationConfig) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(config.timeout_seconds.max(1) as u64))
        .build()
        .map_err(|e| e.to_string())
}

/// The image and, through a Sothoth Router, which engine served it (`Served by: …`).
struct Decoded {
    bytes: Vec<u8>,
    served: Option<String>,
}

/// Send the request (with the user's image engine preference, `engine_prefs`) and read the
/// image out of `data[0].b64_json`; `Err` is the tool's error.
async fn send_and_decode(
    config: &ImageGenerationConfig,
    request: reqwest::RequestBuilder,
    what: &str,
    prefer: Option<&str>,
) -> Result<Decoded, String> {
    let request = match prefer {
        Some(h) => request.header(orca_core::engine_prefs::PREFER_HEADER, h),
        None => orca_core::engine_prefs::prefer(request, orca_core::engine_prefs::kinds::IMAGE),
    };
    let request = request.header("Authorization", format!("Bearer {}", config.api_key));
    let window = orca_core::client::reconnect::DEFAULT_WINDOW;
    let response = match orca_core::client::reconnect::send_media(request, window).await {
        Ok(r) => r,
        Err(e) if e.is_timeout() => {
            return Err(format!(
                "Request timed out after {}s. Check that the image generation server is running at {}.",
                config.timeout_seconds, config.base_url
            ));
        }
        Err(e) => return Err(format!("HTTP request failed: {}", error_chain(&e))),
    };
    let status = response.status();
    let served = orca_core::engine_prefs::served_line(response.headers());
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!(
            "Server returned {} {}: {body}",
            status.as_u16(),
            status.canonical_reason().unwrap_or_default()
        ));
    }
    let text = match response.text().await {
        Ok(t) => t,
        Err(e) if e.is_timeout() => {
            return Err(format!(
                "Request timed out after {}s. Check that the image generation server is running at {}.",
                config.timeout_seconds, config.base_url
            ));
        }
        Err(e) => return Err(format!("Failed to read response: {e}")),
    };
    let b64 = match serde_json::from_str::<Value>(&text) {
        Ok(doc) => match doc
            .get("data")
            .and_then(|d| d.get(0))
            .map(|d| d.get("b64_json"))
        {
            Some(Some(Value::String(s))) => Some(s.clone()),
            Some(Some(Value::Null)) => None,
            _ => {
                return Err(parse_failure(
                    "The given key was not present in the dictionary.",
                    &text,
                ));
            }
        },
        Err(e) => return Err(parse_failure(&e.to_string(), &text)),
    };
    let Some(b64) = b64.filter(|b| !b.trim().is_empty()) else {
        return Err(format!(
            "Server returned an empty b64_json field. The image {what} may have failed."
        ));
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| format!("Failed to decode base64 image data: {e}"))?;
    Ok(Decoded { bytes, served })
}

fn parse_failure(message: &str, response: &str) -> String {
    let units: Vec<u16> = response.encode_utf16().take(500).collect();
    let head = String::from_utf16_lossy(&units);
    format!("Failed to parse image response: {message}. Response: {head}")
}

fn error_chain(e: &dyn std::error::Error) -> String {
    let mut msg = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        source = s.source();
    }
    msg
}

/// Write the image, creating its folder; `Err` is the tool's error.
fn save(output: &str, full: &Path, bytes: &[u8]) -> Result<(), String> {
    let result = (|| {
        if let Some(dir) = full.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(full, bytes)
    })();
    result.map_err(|e| format!("Failed to save image to '{output}': {e}"))
}

// ── Where the image tools send their work (D156 section 3.5) ──

/// The image API to call: `imageGen.*` with the base URL, key, model and timeout of the
/// engine the call goes to.
pub struct Resolved {
    pub config: ImageGenerationConfig,
    /// A Local Engine's id (said in the answer when no router names who served it).
    pub local: Option<String>,
    /// The engine's model while /uncensored is on (Local Engines), replacing
    /// `agent.uncensored.imageModel`.
    pub uncensored_model: Option<String>,
    /// The local Sothoth's `x-abhoth-prefer` (else the user's own router hint is sent).
    pub prefer: Option<String>,
}

/// Whether `imageGen` names a server of its own (on, and not the router's address): kept in
/// router mode, so a separate image server set up before Local Engines still works.
fn own_server(config: &ImageGenerationConfig, lm: &LmStudioConfig) -> bool {
    config.enabled
        && orca_core::router_mode::root_of(&config.base_url)
            != orca_core::router_mode::root_of(&lm.base_url)
}

/// The image tools' target: through a Sothoth Router (router mode) or the local Sothoth (Local
/// Engines while the host runs one: every image API, ComfyUI workflows included, with the
/// user's choice or the default image engine preferred), else the image engine exposed in Local
/// Engines when it speaks OpenAI's images API, else the older `imageGen` setting as it is.
pub fn resolve(
    config: &ImageGenerationConfig,
    lm: Option<&LmStudioConfig>,
) -> Result<Resolved, String> {
    let legacy = || Resolved {
        config: config.clone(),
        local: None,
        uncensored_model: None,
        prefer: None,
    };
    let Some(lm) = lm else {
        return Ok(legacy());
    };
    let kind = orca_core::engine_prefs::kinds::IMAGE;
    // Router mode: "Send images to" (Settings, Tools → generate_image): a custom server
    // (`imageGen` on, at an address of its own), a Local Engine (`local:<id>`), or the router.
    let local_pick = |lm: &LmStudioConfig| {
        lm.is_router() && orca_core::engine_prefs::local_engine(kind).is_some()
    };
    // the local Sothoth: router mode on its URL (a session's overlay), or Local Engines mode
    let embedded = orca_core::local_sothoth::get()
        .filter(|_| !lm.is_router() || orca_core::local_sothoth::is_local_base(&lm.base_url));
    if let Some(e) = embedded {
        let Some(l) = media_route::local().filter(|l| l.available(kind)) else {
            return Ok(legacy());
        };
        // the default engine's model and /uncensored model, as calling it directly would
        let (model, uncensored_model) = match l.resolve(kind, None) {
            Ok(x) => (x.model, x.uncensored_model),
            Err(_) => (config.model.clone(), None),
        };
        return Ok(Resolved {
            config: ImageGenerationConfig {
                enabled: true,
                base_url: e.base.trim_end_matches('/').to_string(),
                api_key: e.key.clone(),
                model,
                ..config.clone()
            },
            local: None,
            uncensored_model,
            prefer: media_route::prefer_for(kind),
        });
    }
    if lm.is_router() && !local_pick(lm) {
        if own_server(config, lm) {
            return Ok(legacy());
        }
        return Ok(Resolved {
            config: ImageGenerationConfig {
                enabled: true,
                base_url: lm.base_url.trim().trim_end_matches('/').to_string(),
                api_key: lm.resolve_api_key(),
                ..config.clone()
            },
            local: None,
            uncensored_model: None,
            prefer: None,
        });
    }
    match media_route::local() {
        Some(l) if l.available(kind) || local_pick(lm) => {
            let e = l.resolve(kind, None)?;
            if e.api != "openai-images" {
                return Err(format!(
                    "The image engine `{}` speaks {}, which goes through the local Sothoth (the image tools call only openai-images directly), and the local Sothoth is not running here. It runs with the app and the web UI in Local Engines mode; or use a Sothoth Router.",
                    e.id, e.api
                ));
            }
            Ok(Resolved {
                config: ImageGenerationConfig {
                    enabled: true,
                    base_url: e.url.trim_end_matches('/').to_string(),
                    api_key: e.key.clone().unwrap_or_else(|| "none".into()),
                    model: e.model.clone(),
                    timeout_seconds: e
                        .timeout_seconds
                        .map(|t| t.min(i32::MAX as u64) as i32)
                        .unwrap_or(config.timeout_seconds),
                    output_directory: config.output_directory.clone(),
                },
                local: Some(e.id),
                uncensored_model: e.uncensored_model,
                prefer: None,
            })
        }
        _ if local_pick(lm) => Err(
            "The image tool is set to send to a Local Engine, but Local Engines don't run here. Pick Sothoth Router in Settings, Tools, generate_image (Send images to).".into(),
        ),
        _ => Ok(legacy()),
    }
}

// ── generate_image ──

pub struct GenerateImageTool {
    pub config: ImageGenerationConfig,
    /// The `/uncensored` switch (`None`: a tool built without the app's config).
    pub uncensored: Option<SharedUncensored>,
    /// The connection: router mode sends to the router, else the Local Engines image engine
    /// (`None`: `imageGen` as it is).
    pub lm: Option<LmStudioConfig>,
}

impl GenerateImageTool {
    pub fn new(config: ImageGenerationConfig, uncensored: Option<SharedUncensored>) -> Self {
        Self {
            config,
            uncensored,
            lm: None,
        }
    }

    pub fn with_connection(mut self, lm: &LmStudioConfig) -> Self {
        self.lm = Some(lm.clone());
        self
    }

    fn uncensored_on(&self) -> bool {
        self.uncensored
            .as_ref()
            .is_some_and(|u| u.lock().unwrap().is_on())
    }

    fn uncensored_model(&self) -> Option<String> {
        self.uncensored
            .as_ref()
            .and_then(|u| active_image_model(&u.lock().unwrap()))
    }

    /// The model a call without a `model` argument uses right now.
    pub fn effective_default_model(&self) -> Option<String> {
        self.uncensored_model()
            .or_else(|| self.config.model.clone())
    }
}

#[async_trait::async_trait]
impl Tool for GenerateImageTool {
    fn name(&self) -> &str {
        "generate_image"
    }
    fn description(&self) -> &str {
        "Generate an image from a text prompt using the configured image generation server (OpenAI-compatible /v1/images/generations API). Saves the result as a PNG file and returns its path. Always provide a full absolute save_path so the image is saved in the correct project location \u{2014} omitting it will save to a default folder unrelated to your current project."
    }
    fn risk_level(&self) -> ToolRiskLevel {
        ToolRiskLevel::Moderate
    }
    fn parameter_schema(&self) -> Value {
        // Read per request, so the schema names the model in use after a /uncensored flip.
        let model_desc = match self.effective_default_model() {
            Some(m) => format!(
                "Model to use for generation. Configured default: {m}. Omit to use this default."
            ),
            None => "Model name to use for generation. Omit to use the server default.".into(),
        };
        json!({
            "type": "object",
            "properties": {
                "prompt": {"type": "string", "description": "Text description of the image to generate"},
                "size": {"type": "string", "description": "Image dimensions supported by your server (e.g. 1024x1024). Omit to let the server use its default."},
                "model": {"type": "string", "description": model_desc},
                "save_path": {"type": "string", "description": "Full absolute file path where the image should be saved (e.g. C:/projects/mygame/assets/hero.png). Always provide this so the image ends up in your project \u{2014} omitting it saves to an unrelated default folder."}
            },
            "required": ["prompt"]
        })
    }
    fn render_hints(&self) -> Option<ToolRenderHints> {
        Some(ToolRenderHints {
            emoji: "\u{1f3a8}",
            short_description: "Generate image",
            summary_arg_keys: &["prompt"],
            aliases: &[],
        })
    }

    async fn execute(&self, args: &Value, ctx: &ToolContext) -> ToolResult {
        let r = match resolve(&self.config, self.lm.as_ref()) {
            Ok(r) => r,
            Err(e) => return ToolResult::error(e),
        };
        let config = &r.config;
        if !config.enabled {
            return ToolResult::error(DISABLED);
        }
        let prompt = match required_str(args, "prompt") {
            Ok(p) => p,
            Err(e) => return ToolResult::error(e),
        };
        let size = opt_str(args, "size");
        let save_path = opt_str(args, "save_path");
        // /uncensored on: its image model is the default, and replaces an argument that only
        // names imageGen.model.
        // the engine's own /uncensored model (Local Engines) beats agent.uncensored.imageModel
        let uncensored_model = match &r.uncensored_model {
            Some(m) if self.uncensored_on() => Some(m.clone()),
            _ => self.uncensored_model(),
        };
        let model = resolve_image_model(
            opt_str(args, "model"),
            config.model.as_deref(),
            uncensored_model.as_deref(),
        );

        let url = format!(
            "{}/images/generations",
            config.base_url.trim_end_matches('/')
        );
        let http = match client(config) {
            Ok(c) => c,
            Err(e) => return ToolResult::error(format!("HTTP request failed: {e}")),
        };
        let send = |model: Option<&str>| {
            let request = http
                .post(&url)
                .header("Content-Type", "application/json; charset=utf-8")
                .body(generation_body(prompt, size, model));
            send_and_decode(config, request, "generation", r.prefer.as_deref())
        };
        let mut model = model;
        let decoded = match send(model.as_deref()).await {
            // A default model (not one the call asked for) whose engine is down: let the
            // router pick any image engine that is up.
            Err(e)
                if model.is_some()
                    && no_backend(&e)
                    && !names_own_model(opt_str(args, "model"), config.model.as_deref()) =>
            {
                model = None;
                send(None).await
            }
            other => other,
        };
        let Decoded { bytes, served } = match decoded {
            Ok(b) => b,
            Err(e) => return ToolResult::error(e),
        };

        let output = match save_path.filter(|p| !p.trim().is_empty()) {
            Some(p) => p.to_string(),
            None => resolve_output_directory(config)
                .join(format!("{}_{}.png", timestamp(), make_slug(prompt, 30)))
                .display()
                .to_string(),
        };
        if let Err(e) = save(&output, &ctx.full_path(&output), &bytes) {
            return ToolResult::error(e);
        }
        let mut text = format!("Image saved: {output}\nPrompt: {prompt}");
        if let Some(size) = size {
            text.push_str(&format!("\nSize: {size}"));
        }
        if uncensored_model.is_some()
            && let Some(m) = &model
        {
            text.push_str(&format!("\nModel: {m}"));
        }
        if let Some(line) = served_or_local(served, &r) {
            text.push_str(&format!("\n{line}"));
        }
        ToolResult::success(text)
    }
}

/// The router's "Served by" line, else the Local Engine's.
fn served_or_local(served: Option<String>, r: &Resolved) -> Option<String> {
    served.or_else(|| {
        r.local.as_ref().map(|id| {
            format!(
                "{}{id} (Local Engines)",
                orca_core::engine_prefs::SERVED_PREFIX
            )
        })
    })
}

// ── edit_image ──

pub struct EditImageTool {
    pub config: ImageGenerationConfig,
    /// As [`GenerateImageTool::lm`].
    pub lm: Option<LmStudioConfig>,
}

impl EditImageTool {
    pub fn new(config: ImageGenerationConfig) -> Self {
        Self { config, lm: None }
    }

    pub fn with_connection(mut self, lm: &LmStudioConfig) -> Self {
        self.lm = Some(lm.clone());
        self
    }
}

#[async_trait::async_trait]
impl Tool for EditImageTool {
    fn name(&self) -> &str {
        "edit_image"
    }
    fn description(&self) -> &str {
        "Edit an existing image using an AI prompt via the configured image generation server (OpenAI-compatible /v1/images/edits API). Provide the full absolute path to the source image and a description of the desired changes. Always provide a full absolute save_path so the result is saved in the correct project location \u{2014} omitting it will save to a default folder unrelated to your current project."
    }
    fn risk_level(&self) -> ToolRiskLevel {
        ToolRiskLevel::Moderate
    }
    fn parameter_schema(&self) -> Value {
        let model_desc = match &self.config.model {
            Some(m) => format!(
                "Model to use for editing. Configured default: {m}. Omit to use this default."
            ),
            None => "Model name to use for editing. Omit to use the server default.".into(),
        };
        json!({
            "type": "object",
            "properties": {
                "image_path": {"type": "string", "description": "Full absolute path to the source image file (PNG)"},
                "prompt": {"type": "string", "description": "Text description of the desired changes to make to the image"},
                "mask_path": {"type": "string", "description": "Full absolute path to an optional mask PNG. Transparent areas indicate where edits should be applied."},
                "size": {"type": "string", "description": "Output image dimensions supported by your server (optional). Omit to let the server decide."},
                "model": {"type": "string", "description": model_desc},
                "save_path": {"type": "string", "description": "Full absolute file path where the edited image should be saved. Always provide this so the image ends up in your project \u{2014} omitting it saves to an unrelated default folder."}
            },
            "required": ["image_path", "prompt"]
        })
    }
    fn render_hints(&self) -> Option<ToolRenderHints> {
        Some(ToolRenderHints {
            emoji: "\u{1f3a8}",
            short_description: "Edit image",
            summary_arg_keys: &["path"],
            aliases: &[],
        })
    }

    async fn execute(&self, args: &Value, ctx: &ToolContext) -> ToolResult {
        let r = match resolve(&self.config, self.lm.as_ref()) {
            Ok(r) => r,
            Err(e) => return ToolResult::error(e),
        };
        let config = &r.config;
        if !config.enabled {
            return ToolResult::error(DISABLED);
        }
        let (image_path, prompt) = match (
            required_str(args, "image_path"),
            required_str(args, "prompt"),
        ) {
            (Ok(i), Ok(p)) => (i, p),
            (Err(e), _) | (_, Err(e)) => return ToolResult::error(e),
        };
        let mask_path = opt_str(args, "mask_path");
        let size = opt_str(args, "size");
        let model = opt_str(args, "model")
            .map(str::to_string)
            .or_else(|| config.model.clone());
        let save_path = opt_str(args, "save_path");

        let image_full = ctx.full_path(image_path);
        if !image_full.is_file() {
            return ToolResult::error(format!("Image file not found: {image_path}"));
        }
        let mask_full = mask_path.map(|m| ctx.full_path(m));
        if let (Some(m), Some(full)) = (mask_path, &mask_full)
            && !full.is_file()
        {
            return ToolResult::error(format!("Mask file not found: {m}"));
        }

        let file_part = |full: &Path| -> Result<reqwest::multipart::Part, String> {
            let bytes = std::fs::read(full).map_err(|e| format!("HTTP request failed: {e}"))?;
            let name = full
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            reqwest::multipart::Part::bytes(bytes)
                .file_name(name)
                .mime_str("image/png")
                .map_err(|e| format!("HTTP request failed: {e}"))
        };
        let mut form = match file_part(&image_full) {
            Ok(p) => reqwest::multipart::Form::new().part("image", p),
            Err(e) => return ToolResult::error(e),
        };
        form = form
            .text("prompt", prompt.to_string())
            .text("n", "1")
            .text("response_format", "b64_json");
        if let Some(size) = size {
            form = form.text("size", size.to_string());
        }
        if let Some(model) = &model {
            form = form.text("model", model.clone());
        }
        if let Some(full) = &mask_full {
            match file_part(full) {
                Ok(p) => form = form.part("mask", p),
                Err(e) => return ToolResult::error(e),
            }
        }

        let url = format!("{}/images/edits", config.base_url.trim_end_matches('/'));
        let http = match client(config) {
            Ok(c) => c,
            Err(e) => return ToolResult::error(format!("HTTP request failed: {e}")),
        };
        let Decoded { bytes, served } = match send_and_decode(
            config,
            http.post(url).multipart(form),
            "edit",
            r.prefer.as_deref(),
        )
        .await
        {
            Ok(b) => b,
            Err(e) => return ToolResult::error(e),
        };

        let output = match save_path.filter(|p| !p.trim().is_empty()) {
            Some(p) => p.to_string(),
            None => {
                let stem = Path::new(image_path)
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                resolve_output_directory(config)
                    .join(format!("{}_{stem}_edited.png", timestamp()))
                    .display()
                    .to_string()
            }
        };
        if let Err(e) = save(&output, &ctx.full_path(&output), &bytes) {
            return ToolResult::error(e);
        }
        let mut text =
            format!("Edited image saved: {output}\nSource: {image_path}\nPrompt: {prompt}");
        if let Some(line) = served_or_local(served, &r) {
            text.push_str(&format!("\n{line}"));
        }
        ToolResult::success(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_default_model_falls_back_only_when_no_backend_answers() {
        let down = "Server returned 503 Service Unavailable: {\"error\":{\"message\":\"no image backend available: no ComfyUI is answering\"}}";
        assert!(no_backend(down));
        assert!(!no_backend(
            "Server returned 500 Internal Server Error: boom"
        ));
        assert!(!names_own_model(None, Some("qwen-image")));
        assert!(!names_own_model(Some(" "), None));
        assert!(!names_own_model(Some("QWEN-image"), Some("qwen-image")));
        assert!(names_own_model(Some("chroma"), Some("qwen-image")));
        assert!(names_own_model(Some("chroma"), None));
    }

    #[test]
    fn json_string_escapes_like_utf8_json_writer() {
        assert_eq!(json_string("a b"), "\"a b\"");
        assert_eq!(
            json_string("<&>'+`\"\\"),
            "\"\\u003C\\u0026\\u003E\\u0027\\u002B\\u0060\\u0022\\\\\""
        );
        assert_eq!(json_string("caf\u{e9}\n"), "\"caf\\u00E9\\n\"");
        assert_eq!(json_string("\u{1f600}"), "\"\\uD83D\\uDE00\"");
    }

    #[test]
    fn generation_body_has_csharp_key_order() {
        assert_eq!(
            generation_body("a landscape", None, Some("qwen-image")),
            "{\"prompt\":\"a landscape\",\"model\":\"qwen-image\",\"n\":1,\"response_format\":\"b64_json\"}"
        );
        assert_eq!(
            generation_body("x", Some("512x512"), None),
            "{\"prompt\":\"x\",\"size\":\"512x512\",\"n\":1,\"response_format\":\"b64_json\"}"
        );
    }

    #[test]
    fn make_slug_matches_csharp() {
        assert_eq!(make_slug("A Red  Fox, jumping!", 30), "a_red_fox_jumping");
        assert_eq!(make_slug("  lead", 30), "lead");
        assert_eq!(
            make_slug("abcdefghij abcdefghij abcdefghij", 30),
            "abcdefghij_abcdefghij_abcdefgh"
        );
        assert_eq!(make_slug("word ", 5), "word");
    }
}
