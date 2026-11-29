//! The user's preferred media engine per kind (the composer's "Engines" menu).
//!
//! A preference is a soft hint, never a pin: media tools send it to the Sothoth Router as
//! `x-abhoth-prefer: <server>[/<card>][/<engine>]` (the ids from the router's
//! `GET /v1/abhoth/engines`, see [`crate::router_mode::fetch_engines`]). The router tries the
//! preferred engine first and fails over as usual when it is down; the answer's
//! `x-abhoth-preferred` says `hit` or `miss(<reason>)`. No preference = "Router chosen".
//!
//! # For media tools
//!
//! Every tool that calls a router media route does two things, and needs no tool parameter:
//!
//! ```ignore
//! use orca_core::engine_prefs;
//! // 1. ask for the user's engine (no-op when they left it on "Router chosen")
//! let req = engine_prefs::prefer(http.post(url).json(&body), engine_prefs::kinds::TTS);
//! let resp = req.send().await?;
//! // 2. say which engine served it, as a line of the tool result (the web UI shows it)
//! if let Some(line) = engine_prefs::served_line(resp.headers()) { text.push_str(&format!("\n{line}")); }
//! ```
//!
//! [`engine_preference`] returns the raw hint when a tool builds its own request.
//!
//! # The one setting (shared with the Tools settings tab)
//!
//! This is THE per-kind "where to send it" setting: the composer's Engines menu and the Tools
//! settings tab both read and write it (never a second copy). Key: the kind ([`kinds`]: `image`,
//! `video`, `tts`, `stt`, `music`). Value:
//!
//! - absent: "Router chosen" (or, without a router, the tool's configured engine);
//! - `<server>[/<card>][/<engine>]`: a Sothoth Router target (an `id` from `/v1/abhoth/engines`),
//!   sent as `x-abhoth-prefer`;
//! - `local:<engine id>`: a specific Local Engine ([`LOCAL_PREFIX`]); never sent to a router,
//!   [`local_engine`] returns the id for the tool to resolve.
//!
//! Read with [`engine_preference`] / [`local_engine`]; write with [`update`] (HTTP:
//! `PUT /api/engine-preferences`, read with `GET /api/engine-choices`).
//!
//! # Scope and storage
//!
//! One set per user, shared by every project of this app (it is the user's default, like the
//! rest of config.json): `<config dir>/engine-preferences.json`, `{"image": "deepthought/C/comfyui"}`.
//! The host calls [`init`] with its config dir at start; until then nothing is preferred, so
//! tests and tools built without a host never read a real home.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

/// The request header the router reads.
pub const PREFER_HEADER: &str = "x-abhoth-prefer";
/// The answer's header: `hit` or `miss(<reason>)`.
pub const PREFERRED_HEADER: &str = "x-abhoth-preferred";
/// The file in the config dir.
pub const FILE_NAME: &str = "engine-preferences.json";
/// What a tool result's served-by line starts with (the web UI looks for it).
pub const SERVED_PREFIX: &str = "Served by: ";

/// The kinds, as the router names them (`/v1/models?kind=`, `/v1/abhoth/engines`).
pub mod kinds {
    pub const IMAGE: &str = "image";
    pub const VIDEO: &str = "video";
    /// Text to speech (`speak`).
    pub const TTS: &str = "tts";
    /// Speech to text (`transcribe`).
    pub const STT: &str = "stt";
    pub const MUSIC: &str = "music";
    pub const ALL: [&str; 5] = [IMAGE, VIDEO, TTS, STT, MUSIC];
}

/// A kind by its router name or a friendly alias (`speech`, `transcription`, `audio`…).
pub fn normalize_kind(kind: &str) -> Option<&'static str> {
    let k = kind.trim().to_ascii_lowercase();
    Some(match k.as_str() {
        "image" | "images" => kinds::IMAGE,
        "video" => kinds::VIDEO,
        "tts" | "speech" | "speak" => kinds::TTS,
        "stt" | "transcription" | "transcribe" | "transcriptions" => kinds::STT,
        "music" | "make_music" => kinds::MUSIC,
        _ => return None,
    })
}

fn segment_ok(s: &str, wildcard: bool) -> bool {
    if wildcard && (s.is_empty() || s == "*") {
        return true;
    }
    s.len() <= 64
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// A value that names a Local Engine instead of a router target: `local:<engine id>`.
pub const LOCAL_PREFIX: &str = "local:";

/// A value the setting takes: a router hint `server[/card][/engine]` (the router's own rules)
/// or `local:<engine id>`.
pub fn valid_hint(h: &str) -> bool {
    let h = h.trim();
    if h.is_empty() || h.len() > 200 {
        return false;
    }
    if let Some(id) = h.strip_prefix(LOCAL_PREFIX) {
        return segment_ok(id, false);
    }
    let parts: Vec<&str> = h.split('/').collect();
    parts.len() <= 3
        && segment_ok(parts[0], false)
        && parts[1..].iter().all(|p| segment_ok(p, true))
}

#[derive(Default)]
struct Store {
    path: Option<PathBuf>,
    prefs: BTreeMap<String, String>,
}

fn store() -> &'static RwLock<Store> {
    static S: OnceLock<RwLock<Store>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// Read only what is valid (an edited file never sends a malformed hint).
fn clean(map: BTreeMap<String, String>) -> BTreeMap<String, String> {
    map.into_iter()
        .filter_map(|(k, v)| {
            let k = normalize_kind(&k)?;
            let v = v.trim().to_string();
            valid_hint(&v).then(|| (k.to_string(), v))
        })
        .collect()
}

/// Load the preferences from `<dir>/engine-preferences.json` and save changes there.
pub fn init(dir: &Path) {
    let path = dir.join(FILE_NAME);
    let prefs = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<BTreeMap<String, String>>(&t).ok())
        .map(clean)
        .unwrap_or_default();
    let mut g = store().write().unwrap();
    g.path = Some(path);
    g.prefs = prefs;
}

/// The router hint to send for `kind` (`image`, `tts`, `stt`, `music`, `video`, or an alias
/// such as `speech`), or `None` for "Router chosen" (and for a `local:` choice).
pub fn engine_preference(kind: &str) -> Option<String> {
    raw(kind).filter(|v| !v.starts_with(LOCAL_PREFIX))
}

/// The Local Engine id chosen for `kind` (a `local:<id>` value), if any.
pub fn local_engine(kind: &str) -> Option<String> {
    raw(kind).and_then(|v| v.strip_prefix(LOCAL_PREFIX).map(str::to_string))
}

/// The stored value for `kind`, as is.
pub fn raw(kind: &str) -> Option<String> {
    let k = normalize_kind(kind)?;
    store().read().unwrap().prefs.get(k).cloned()
}

/// Every preference set, by kind.
pub fn all() -> BTreeMap<String, String> {
    store().read().unwrap().prefs.clone()
}

/// Set (`Some`) or clear (`None` = "Router chosen") the kinds in `changes`, then save. `Err` for
/// an unknown kind or a malformed hint (nothing is changed then).
pub fn update(
    changes: &BTreeMap<String, Option<String>>,
) -> Result<BTreeMap<String, String>, String> {
    let mut next = all();
    for (k, v) in changes {
        let kind = normalize_kind(k).ok_or_else(|| format!("unknown engine kind '{k}'"))?;
        match v.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            None => {
                next.remove(kind);
            }
            Some(h) if valid_hint(h) => {
                next.insert(kind.to_string(), h.to_string());
            }
            Some(h) => return Err(format!("'{h}' is not an engine id (server/card/engine)")),
        }
    }
    let mut g = store().write().unwrap();
    if let Some(path) = &g.path {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(&next).map_err(|e| e.to_string())?;
        std::fs::write(path, text)
            .map_err(|e| format!("could not save {}: {e}", path.display()))?;
    }
    g.prefs = next.clone();
    Ok(next)
}

/// `rb` with the user's preference for `kind` as `x-abhoth-prefer` (unchanged without one).
pub fn prefer(rb: reqwest::RequestBuilder, kind: &str) -> reqwest::RequestBuilder {
    match engine_preference(kind) {
        Some(h) => rb.header(PREFER_HEADER, h),
        None => rb,
    }
}

/// `Served by: comfyui on deepthought, card C (preferred: hit)` from a router answer's
/// `x-abhoth-server` / `-card` / `-engine` / `-preferred` / `-failovers`; `None` when the answer
/// did not come through a router.
pub fn served_line(h: &reqwest::header::HeaderMap) -> Option<String> {
    let get = |k: &str| {
        h.get(k)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    let server = get("x-abhoth-server")?;
    let mut line = format!(
        "{SERVED_PREFIX}{}",
        get("x-abhoth-engine").unwrap_or("an engine")
    );
    line.push_str(&format!(" on {server}"));
    if let Some(card) = get("x-abhoth-card") {
        line.push_str(&format!(", card {card}"));
    }
    let mut notes = Vec::new();
    if let Some(p) = get(PREFERRED_HEADER) {
        notes.push(format!("preferred: {p}"));
    }
    if let Some(n) = get("x-abhoth-failovers") {
        notes.push(format!("failovers: {n}"));
    }
    if !notes.is_empty() {
        line.push_str(&format!(" ({})", notes.join(", ")));
    }
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_kinds_and_the_served_line() {
        assert!(valid_hint("deepthought"));
        assert!(valid_hint("deepthought/C/comfyui"));
        assert!(valid_hint("nas//kokoro"));
        assert!(valid_hint("nas/*/kokoro"));
        for bad in ["", "/C", "a/b/c/d", "a/../b", "a b", "a@b", "*"] {
            assert!(!valid_hint(bad), "{bad}");
        }
        assert!(valid_hint("local:comfyui-1"));
        assert!(!valid_hint("local:"));
        assert!(!valid_hint("local:a/b"));
        assert_eq!(normalize_kind("Speech"), Some("tts"));
        assert_eq!(normalize_kind("transcribe"), Some("stt"));
        assert_eq!(normalize_kind("llm"), None);

        let mut h = reqwest::header::HeaderMap::new();
        assert_eq!(served_line(&h), None);
        h.insert("x-abhoth-server", "deepthought".parse().unwrap());
        h.insert("x-abhoth-card", "C".parse().unwrap());
        h.insert("x-abhoth-engine", "comfyui".parse().unwrap());
        h.insert("x-abhoth-preferred", "hit".parse().unwrap());
        assert_eq!(
            served_line(&h).unwrap(),
            "Served by: comfyui on deepthought, card C (preferred: hit)"
        );
    }

    #[test]
    fn preferences_save_load_and_reach_requests() {
        let d = tempfile::tempdir().unwrap();
        init(d.path());
        assert_eq!(engine_preference("image"), None);
        let mut ch = BTreeMap::new();
        ch.insert("image".to_string(), Some("spare/S1/comfyui".to_string()));
        ch.insert("speech".to_string(), Some("nas".to_string()));
        update(&ch).unwrap();
        assert_eq!(
            engine_preference("images").as_deref(),
            Some("spare/S1/comfyui")
        );
        assert_eq!(engine_preference("tts").as_deref(), Some("nas"));
        // a bad change changes nothing
        let mut bad = BTreeMap::new();
        bad.insert("image".to_string(), None);
        bad.insert("music".to_string(), Some("no good".to_string()));
        assert!(update(&bad).is_err());
        assert_eq!(
            engine_preference("image").as_deref(),
            Some("spare/S1/comfyui")
        );
        // saved, and read back (an invalid entry in the file is dropped)
        let file = d.path().join(FILE_NAME);
        let mut v: BTreeMap<String, String> =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        v.insert("video".into(), "bad hint!".into());
        std::fs::write(&file, serde_json::to_string(&v).unwrap()).unwrap();
        init(d.path());
        assert_eq!(engine_preference("video"), None);
        assert_eq!(engine_preference("stt"), None);
        assert_eq!(engine_preference("tts").as_deref(), Some("nas"));
        let rb = prefer(reqwest::Client::new().get("http://127.0.0.1:9/"), "image")
            .build()
            .unwrap();
        assert_eq!(rb.headers()[PREFER_HEADER], "spare/S1/comfyui");
        // a Local Engine choice is never sent to a router
        let mut loc = BTreeMap::new();
        loc.insert("music".to_string(), Some("local:sa3".to_string()));
        update(&loc).unwrap();
        assert_eq!(local_engine("music").as_deref(), Some("sa3"));
        assert_eq!(engine_preference("music"), None);
        assert_eq!(local_engine("image"), None);
        // back to "Router chosen"
        let mut clear = BTreeMap::new();
        clear.insert("image".to_string(), None);
        clear.insert("tts".to_string(), None);
        clear.insert("music".to_string(), None);
        update(&clear).unwrap();
        assert!(all().is_empty());
        let rb = prefer(reqwest::Client::new().get("http://127.0.0.1:9/"), "image")
            .build()
            .unwrap();
        assert!(rb.headers().get(PREFER_HEADER).is_none());
    }
}
