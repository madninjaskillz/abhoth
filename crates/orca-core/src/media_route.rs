//! Where the media tools (`speak`, `transcribe`, `make_music`, D156 section 3.4) send their
//! work, and whether they are offered.
//!
//! * **Router mode** (`lmStudio.connection = "router"`): the Sothoth Router's media routes under
//!   its OpenAI base URL (`/audio/speech`, `/audio/transcriptions`, `/audio/music`), with the
//!   connection's key and the user's engine preference as `x-abhoth-prefer`
//!   ([`crate::engine_prefs`]): the router places, fails over and says who served it.
//! * **Local Engines**: the kind's engine on this PC, from the host's [`LocalMedia`] (the
//!   machine folder's endpoints and managed engines, `tools.json`'s Expose as tool and default
//!   per kind, or the user's `local:<id>` preference). The tool calls the engine directly.
//!
//! The host registers its [`LocalMedia`] once at start ([`set_local`]); without one (a test, a
//! host without a machine folder) Local Engines mode offers no media tools.
//!
//! When the host runs the **local Sothoth** ([`crate::local_sothoth`], D156 phase 6), Local
//! Engines mode goes through it like router mode does: its media routes speak every API the
//! engines do (ComfyUI workflows, Wyoming, synth, Stable Audio, OpenAI's), fail over and say who
//! served. The user's `local:<id>` choice, or else the kind's default engine, is sent as its
//! `x-abhoth-prefer` ([`LocalMedia::hint`]).

use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use crate::config::LmStudioConfig;

/// The media tools, by kind (the kinds are [`crate::engine_prefs::kinds`]).
pub const TOOLS: [(&str, &str); 4] = [
    ("speak", crate::engine_prefs::kinds::TTS),
    ("transcribe", crate::engine_prefs::kinds::STT),
    ("make_music", crate::engine_prefs::kinds::MUSIC),
    ("make_video", crate::engine_prefs::kinds::VIDEO),
];

/// The kind a media tool works with.
pub fn kind_of_tool(name: &str) -> Option<&'static str> {
    TOOLS.iter().find(|(n, _)| *n == name).map(|(_, k)| *k)
}

/// A Local Engine that does a kind of work, as the host resolved it.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalEngine {
    /// The engine or endpoint id (said in the tool's answer).
    pub id: String,
    /// Its base URL: an OpenAI-style one (`…/v1`) for `openai-*` APIs, the root for `sa3`.
    pub url: String,
    /// The API style (`openai-speech`, `openai-stt`, `sa3`, `wyoming`, `synth`…).
    pub api: String,
    pub key: Option<String>,
    /// The model to ask for (`None`: the engine's default).
    pub model: Option<String>,
    pub timeout_seconds: Option<u64>,
    /// Image engines: the model used while /uncensored is on.
    pub uncensored_model: Option<String>,
}

/// The host's Local Engines, for the media tools.
pub trait LocalMedia: Send + Sync {
    /// Whether an engine of `kind` is exposed as a tool (so the tool is offered).
    fn available(&self, kind: &str) -> bool;
    /// The engine for `kind` (the one serving `model` when named, else the user's choice,
    /// else the kind's default); `Err` says why there is none.
    fn resolve(&self, kind: &str, model: Option<&str>) -> Result<LocalEngine, String>;
    /// The local Sothoth's `x-abhoth-prefer` for a Local Engine: `id` (a `local:<id>` choice),
    /// or with `None` the kind's default engine. `None` when there is nothing to prefer.
    fn hint(&self, _kind: &str, _id: Option<&str>) -> Option<String> {
        None
    }
}

fn slot() -> &'static RwLock<Option<Arc<dyn LocalMedia>>> {
    static S: OnceLock<RwLock<Option<Arc<dyn LocalMedia>>>> = OnceLock::new();
    S.get_or_init(|| RwLock::new(None))
}

/// Register the host's Local Engines (replaces an earlier one).
pub fn set_local(l: Arc<dyn LocalMedia>) {
    *slot().write().unwrap() = Some(l);
}

pub fn local() -> Option<Arc<dyn LocalMedia>> {
    slot().read().unwrap().clone()
}

/// The kinds a router listed engines for (`GET /v1/abhoth/engines`), by its base URL, and when.
type RouterKinds = RwLock<std::collections::HashMap<String, (Vec<String>, Instant)>>;

fn router_kinds() -> &'static RouterKinds {
    static S: OnceLock<RouterKinds> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// How long a router's kinds are trusted before [`refresh_router_kinds`] asks again.
const ROUTER_KINDS_TTL: Duration = Duration::from_secs(300);

fn base_key(base: &str) -> String {
    crate::router_mode::root_of(base)
}

/// Remember the kinds a router has engines for (from its `/v1/abhoth/engines` document).
pub fn note_router_kinds(base: &str, engines: &serde_json::Value) {
    let kinds = engines["kinds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|k| k["choices"].as_array().is_some_and(|c| !c.is_empty()))
        .filter_map(|k| k["kind"].as_str().map(String::from))
        .collect();
    router_kinds()
        .write()
        .unwrap()
        .insert(base_key(base), (kinds, Instant::now()));
}

/// Ask the router which media kinds it serves, unless asked in the last five minutes. A router
/// that does not answer offers none (the media tools are then not offered).
pub async fn refresh_router_kinds(base: &str, key: &str, http: &reqwest::Client) {
    let fresh = router_kinds()
        .read()
        .unwrap()
        .get(&base_key(base))
        .is_some_and(|(_, at)| at.elapsed() < ROUTER_KINDS_TTL);
    if fresh {
        return;
    }
    let doc = crate::router_mode::fetch_engines(base, key, http)
        .await
        .unwrap_or_default();
    note_router_kinds(base, &doc);
}

/// Whether the media tool for `kind` is offered: through a router when it listed an engine of
/// that kind, else when a Local Engine of that kind is exposed as a tool.
pub fn available(lm: &LmStudioConfig, kind: &str) -> bool {
    let exposed = || local().is_some_and(|l| l.available(kind));
    if lm.is_router() {
        let listed = router_kinds()
            .read()
            .unwrap()
            .get(&base_key(&lm.base_url))
            .is_some_and(|(k, _)| k.iter().any(|x| x == kind));
        // the local Sothoth routes what Local Engines expose (its list may not be asked yet)
        return listed || (crate::local_sothoth::is_local_base(&lm.base_url) && exposed());
    }
    exposed()
}

/// The local Sothoth's preference for `kind`: the user's router-style hint as it is, a
/// `local:<id>` choice as the local Sothoth names that engine, else the kind's default engine.
pub fn prefer_for(kind: &str) -> Option<String> {
    match crate::engine_prefs::raw(kind) {
        Some(v) => match v.strip_prefix(crate::engine_prefs::LOCAL_PREFIX) {
            Some(id) => local()?.hint(kind, Some(id)),
            None => Some(v),
        },
        None => local()?.hint(kind, None),
    }
}

/// Where a call goes.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// The Sothoth Router: its OpenAI base URL (`…/v1`) and key; send the preference
    /// (`prefer`, worked out for the local Sothoth; else the user's own, as it is stored).
    Router {
        base: String,
        key: String,
        prefer: Option<String>,
    },
    Local(LocalEngine),
}

/// The target for `kind` under this connection.
pub fn target(lm: &LmStudioConfig, kind: &str, model: Option<&str>) -> Result<Target, String> {
    if lm.is_router() {
        let base = lm.base_url.trim().trim_end_matches('/').to_string();
        let prefer = if crate::local_sothoth::is_local_base(&base) {
            prefer_for(kind)
        } else {
            None
        };
        return Ok(Target::Router {
            base,
            key: lm.resolve_api_key(),
            prefer,
        });
    }
    // Local Engines through the local Sothoth, when the host runs one
    if let Some(e) = crate::local_sothoth::get() {
        return Ok(Target::Router {
            base: e.base.trim_end_matches('/').to_string(),
            key: e.key,
            prefer: prefer_for(kind),
        });
    }
    match local() {
        Some(l) => l.resolve(kind, model).map(Target::Local),
        None => Err(format!(
            "No {kind} engine: add one in Settings, Local Engines, and turn on Expose as tool."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake;
    impl LocalMedia for Fake {
        fn available(&self, kind: &str) -> bool {
            kind == "tts"
        }
        fn resolve(&self, kind: &str, model: Option<&str>) -> Result<LocalEngine, String> {
            if kind != "tts" {
                return Err("none".into());
            }
            Ok(LocalEngine {
                id: "kokoro".into(),
                url: "http://127.0.0.1:8880/v1".into(),
                api: "openai-speech".into(),
                key: None,
                model: model.map(String::from),
                timeout_seconds: None,
                uncensored_model: None,
            })
        }
    }

    #[test]
    fn router_mode_goes_to_the_router_and_local_mode_to_the_hosts_engine() {
        let router = LmStudioConfig {
            base_url: "http://router.example:8080/v1/".into(),
            api_key: "placeholder".into(),
            connection: Some("router".into()),
            ..Default::default()
        };
        assert!(
            !available(&router, "music"),
            "not before the router listed it"
        );
        note_router_kinds(
            "http://router.example:8080",
            &serde_json::json!({"kinds": [
                {"kind": "music", "choices": [{"id": "s/c/sa3"}]},
                {"kind": "tts", "choices": []}
            ]}),
        );
        assert!(available(&router, "music"));
        assert!(!available(&router, "tts"), "a kind with no engines");
        assert_eq!(
            target(&router, "tts", None).unwrap(),
            Target::Router {
                base: "http://router.example:8080/v1".into(),
                key: "placeholder".into(),
                prefer: None,
            }
        );
        let local_cfg = LmStudioConfig::default();
        set_local(Arc::new(Fake));
        assert!(available(&local_cfg, "tts"));
        assert!(!available(&local_cfg, "music"));
        match target(&local_cfg, "tts", Some("voice-model")).unwrap() {
            Target::Local(e) => {
                assert_eq!(e.id, "kokoro");
                assert_eq!(e.model.as_deref(), Some("voice-model"));
            }
            t => panic!("{t:?}"),
        }
        assert!(target(&local_cfg, "music", None).is_err());
        assert_eq!(kind_of_tool("transcribe"), Some("stt"));
        assert_eq!(kind_of_tool("generate_image"), None);
    }
}
