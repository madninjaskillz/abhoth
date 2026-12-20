//! What models an agent can use now (LAYOUTS-V2.md 4.4): the router's
//! `GET /v1/abhoth/available[?kind=image]` (loaded, loadable on demand, or down; the card; the
//! learned speed and load time; the model card), the compact per-turn "Available to you"
//! block built from it, and the full text the `models_available` tool returns.
//!
//! Read-only, like every metadata request: it carries `x-abhoth-no-switch` and never loads
//! anything.

use std::collections::{BTreeMap, HashMap};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::config::OrcaConfig;
use crate::router_mode::{LoadEstimate, NO_SWITCH_HEADER, is_router_key, root_of};

/// The path (routers from 0.17.3).
pub const AVAILABLE_PATH: &str = "/v1/abhoth/available";
/// How long a fetched document is reused (a layout switch shows within this).
pub const AVAILABLE_TTL: Duration = Duration::from_secs(10);

/// A model's card (`[models.X.card]` in the router config): what it is good and bad at, how
/// to prompt it, the sizes it makes, whether it edits, its licence. Written by hand (drafted,
/// then edited by the user); all optional.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelCard {
    /// One line: what it is for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub strengths: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub weaknesses: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub prompt_tips: Vec<String>,
    /// Sizes or aspect ratios (`1328x1328`, `16:9`), lengths for audio and video.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sizes: Vec<String>,
    /// Edits or inpaints an image it is given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edits: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub licence: Option<String>,
}

/// Speed measured from real requests since the router started.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelSpeed {
    /// Mean time of a whole request (a reply, an image, a track), seconds.
    pub seconds: f64,
    /// Mean time to the first token (LLMs), seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttft_seconds: Option<f64>,
    pub samples: u64,
}

/// One model of the document.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AvailableModel {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `llm`, `image`, `video`, `music`, `tts`, `stt`, `embedding`.
    pub kind: String,
    /// `loaded` (it answers now), `on_demand` (the router loads it on request), `down`.
    pub state: String,
    /// The cards it runs on now (`["C"]`), or the card it would load on.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cards: Vec<String>,
    /// The engine(s) behind it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub engines: Vec<String>,
    /// Why it is down, in plain words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why_not: Option<String>,
    /// For an on-demand model: what loading it would stop.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_estimate: Option<LoadEstimate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<ModelSpeed>,
    /// For a model served by a subscription engine (Claude, Codex) or a Cloud provider: how
    /// many requests its engine runs at once ("sessions at once", shared by every model of that
    /// engine); the rest queue. None for models on cards (their lanes are the slot registry's)
    /// and from routers older than 0.17.11.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_sessions: Option<u32>,
    /// The layout aliases that name it now (`["big"]`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card: Option<ModelCard>,
}

/// An engine whose presence changes what agents can do (ComfyUI, Stable Audio 3, ...).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AvailableEngine {
    pub kind: String,
    pub engine: String,
    pub label: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub card: String,
    /// `up`, `down` or `cooling`.
    pub status: String,
}

/// `GET /v1/abhoth/available`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AvailableModels {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    /// Each model alias and the model it names now: the active layout's, else the router-wide
    /// default (LAYOUTS-V2.md 9.1).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub aliases: BTreeMap<String, String>,
    /// Where each alias comes from: `layout`, `default`, `fallback` or `auto` (set to `auto`
    /// or nowhere: what is loaded now; with nothing loaded the alias is only here). Routers
    /// from 0.17.5 (`auto` from 0.17.7).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub alias_sources: BTreeMap<String, String>,
    /// The chat model `auto` names now (routers from 0.17.7; None: none loaded).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_chat: Option<String>,
    pub models: Vec<AvailableModel>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub engines: Vec<AvailableEngine>,
}

/// `lead -> claude-opus (default)`, `big -> swift (layout daily)`: an alias with what it names
/// and where that comes from.
/// An `auto` one: `big -> swift (auto: loaded now)`, or with nothing loaded
/// `big -> nothing loaded now (auto)` (`image -> whatever is loaded (auto)` for media, which
/// the router places itself).
pub fn alias_text(alias: &str, target: &str, source: Option<&str>, layout: Option<&str>) -> String {
    if source == Some("auto") {
        return if !target.is_empty() {
            format!("{alias} -> {target} (auto: loaded now)")
        } else if matches!(alias, "image" | "music" | "video") {
            format!("{alias} -> whatever is loaded (auto)")
        } else {
            format!("{alias} -> nothing loaded now (auto)")
        };
    }
    match (source, layout) {
        (Some("default"), _) => format!("{alias} -> {target} (default)"),
        (Some("fallback"), _) => format!(
            "{alias} -> {target} (fallback: {})",
            crate::router_mode::LEAD_FALLBACK
        ),
        (Some("layout"), Some(l)) => format!("{alias} -> {target} (layout {l})"),
        (Some("layout"), None) => format!("{alias} -> {target} (layout)"),
        _ => format!("{alias} -> {target}"),
    }
}

impl AvailableModels {
    /// Every alias as [`alias_text`], in name order.
    pub fn alias_lines(&self) -> Vec<String> {
        let mut names: Vec<&String> = self
            .aliases
            .keys()
            .chain(self.alias_sources.keys())
            .collect();
        names.sort();
        names.dedup();
        names
            .into_iter()
            .map(|a| {
                alias_text(
                    a,
                    self.aliases.get(a).map(String::as_str).unwrap_or(""),
                    self.alias_sources.get(a).map(String::as_str),
                    self.layout.as_deref(),
                )
            })
            .collect()
    }

    /// The part for `kinds` (all when empty).
    pub fn of_kinds(&self, kinds: &[String]) -> AvailableModels {
        let want = |k: &str| kinds.is_empty() || kinds.iter().any(|w| w == k);
        AvailableModels {
            layout: self.layout.clone(),
            aliases: self.aliases.clone(),
            alias_sources: self.alias_sources.clone(),
            auto_chat: self.auto_chat.clone(),
            models: self
                .models
                .iter()
                .filter(|m| want(&m.kind))
                .cloned()
                .collect(),
            engines: self
                .engines
                .iter()
                .filter(|e| want(&e.kind))
                .cloned()
                .collect(),
        }
    }
}

/// `GET /v1/abhoth/available[?kind=]` of the router at `base_url`.
pub async fn fetch(
    base_url: &str,
    api_key: &str,
    kind: Option<&str>,
    http: &reqwest::Client,
) -> Result<AvailableModels, String> {
    let root = root_of(base_url);
    let url = match kind.filter(|k| !k.is_empty()) {
        Some(k) => format!(
            "{root}{AVAILABLE_PATH}?kind={}",
            crate::router_mode::query_escape(k)
        ),
        None => format!("{root}{AVAILABLE_PATH}"),
    };
    let mut req = http
        .get(url)
        .header(NO_SWITCH_HEADER, "1")
        .header("accept", "application/json");
    if is_router_key(api_key) {
        req = req.bearer_auth(api_key.trim());
    }
    let response = req.send().await.map_err(|e| {
        if e.is_timeout() {
            "timed out".to_string()
        } else if e.is_connect() {
            "could not connect".to_string()
        } else {
            e.to_string()
        }
    })?;
    let status = response.status().as_u16();
    if status == 404 {
        return Err("this router does not list available models (it is older than 0.17.3)".into());
    }
    if status == 401 || status == 403 {
        return Err(format!("the router refused the API key ({status})"));
    }
    if !(200..300).contains(&status) {
        return Err(format!("the router answered {status}"));
    }
    response
        .json()
        .await
        .map_err(|e| format!("unreadable model list: {e}"))
}

type CacheKey = (String, String);
static CACHE: LazyLock<Mutex<HashMap<CacheKey, (Instant, AvailableModels)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// [`fetch`] of every kind, reused for [`AVAILABLE_TTL`] per router and key, for the router
/// `config` talks to. Err outside router mode.
pub async fn for_config(config: &OrcaConfig) -> Result<AvailableModels, String> {
    let lm = &config.lm_studio;
    if config.demo_mode || !lm.is_router() {
        return Err("models_available needs a Sothoth Router connection".into());
    }
    let key_text = lm.resolve_api_key();
    let key = (
        root_of(&lm.base_url),
        crate::router_link::key_digest(key_text.trim()),
    );
    if let Some((at, doc)) = CACHE.lock().unwrap().get(&key)
        && at.elapsed() < AVAILABLE_TTL
    {
        return Ok(doc.clone());
    }
    let doc = fetch(
        &lm.base_url,
        &key_text,
        None,
        &crate::router_mode::probe_client(),
    )
    .await?;
    CACHE
        .lock()
        .unwrap()
        .insert(key, (Instant::now(), doc.clone()));
    Ok(doc)
}

/// The kind's heading word.
pub fn kind_label(kind: &str) -> &str {
    match kind {
        "llm" => "Chat",
        "image" => "Image",
        "video" => "Video",
        "music" => "Music",
        "tts" => "Speech",
        "stt" => "Transcription",
        "embedding" => "Embedding",
        other => other,
    }
}

/// "~0.7 s", "~40 s", "~2 min".
pub fn secs(s: f64) -> String {
    if s < 10.0 {
        format!("~{:.1} s", s.max(0.1))
    } else if s < 120.0 {
        format!("~{:.0} s", s)
    } else {
        format!("~{:.0} min", s / 60.0)
    }
}

fn name_with_aliases(m: &AvailableModel) -> String {
    if m.aliases.is_empty() {
        m.id.clone()
    } else {
        format!("{} = {}", m.aliases.join(", "), m.id)
    }
}

/// One compact entry: `jeveration (card C, ~0.7 s, edits, quick concepts)`.
fn compact(m: &AvailableModel) -> String {
    let mut bits: Vec<String> = Vec::new();
    match m.state.as_str() {
        "on_demand" => {
            if let Some(e) = &m.load_estimate {
                bits.push(format!("{} to load", secs(e.seconds as f64)));
            }
            if let Some(r) = &m.replaces {
                bits.push(format!("stops {r}"));
            }
        }
        "down" => {}
        _ => {
            if !m.cards.is_empty() {
                bits.push(format!("card {}", m.cards.join("+")));
            }
            if let Some(s) = &m.speed {
                bits.push(secs(s.seconds));
            }
        }
    }
    if let Some(c) = &m.card {
        if c.edits == Some(true) {
            bits.push("edits".into());
        }
        if let Some(first) = c.sizes.first() {
            bits.push(first.clone());
        }
        let strong = c
            .summary
            .clone()
            .or_else(|| c.strengths.first().cloned())
            .unwrap_or_default();
        if !strong.is_empty() {
            bits.push(clip(&strong, 70));
        }
    }
    if m.state == "down"
        && let Some(w) = &m.why_not
    {
        bits.push(clip(w, 60));
    }
    if bits.is_empty() {
        name_with_aliases(m)
    } else {
        format!("{} ({})", name_with_aliases(m), bits.join(", "))
    }
}

fn clip(s: &str, n: usize) -> String {
    let s = s.trim().trim_end_matches('.');
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n - 1).collect::<String>().trim_end())
    }
}

/// The per-turn "Available to you" block for `kinds` (LAYOUTS-V2.md 4.4): per kind one line
/// for each state, one short entry per model. None when there is nothing to say.
pub fn block(doc: &AvailableModels, kinds: &[String]) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    for kind in kinds {
        let ms: Vec<&AvailableModel> = doc.models.iter().filter(|m| &m.kind == kind).collect();
        let es: Vec<&AvailableEngine> = doc.engines.iter().filter(|e| &e.kind == kind).collect();
        if ms.is_empty() && es.is_empty() {
            continue;
        }
        let label = kind_label(kind);
        let pad = " ".repeat(label.chars().count() + 3);
        let mut first = true;
        let mut push = |what: &str, items: Vec<String>| {
            if items.is_empty() {
                return;
            }
            let head = if first {
                format!("{label} — ")
            } else {
                pad.clone()
            };
            first = false;
            lines.push(format!("{head}{what}: {}", items.join("; ")));
        };
        for (state, what) in [
            ("loaded", "loaded"),
            ("on_demand", "on demand"),
            ("down", "down"),
        ] {
            push(
                what,
                ms.iter()
                    .filter(|m| m.state == state)
                    .map(|m| compact(m))
                    .collect(),
            );
        }
        // engines that are down change what the tools can do
        push(
            "engines down",
            es.iter()
                .filter(|e| e.status != "up")
                .map(|e| format!("{} ({})", e.label, e.status))
                .collect(),
        );
    }
    if lines.is_empty() {
        return None;
    }
    if !doc.aliases.is_empty() || !doc.alias_sources.is_empty() {
        lines.push(format!("Aliases — {}", doc.alias_lines().join("; ")));
    }
    Some(format!(
        "## Available to you\n{}\nmodels_available(kind) has full cards. Pass the model you pick as `model`.",
        lines.join("\n")
    ))
}

/// The full text for `models_available(kind)`: every model of the kind(s) with its state,
/// card, speed and load cost, then the engines.
pub fn detail(doc: &AvailableModels, kinds: &[String]) -> String {
    let doc = doc.of_kinds(kinds);
    let mut out = String::new();
    if let Some(l) = &doc.layout {
        out.push_str(&format!("Active layout: {l}\n"));
    }
    if !doc.aliases.is_empty() || !doc.alias_sources.is_empty() {
        out.push_str(&format!("Aliases: {}\n", doc.alias_lines().join(", ")));
    }
    if doc.models.is_empty() {
        out.push_str("No models of this kind are known to the router.\n");
    }
    for m in &doc.models {
        out.push_str(&format!(
            "\n### {}{} [{}]\n",
            m.id,
            m.title
                .as_deref()
                .map(|t| format!(" ({t})"))
                .unwrap_or_default(),
            kind_label(&m.kind)
        ));
        let state = match m.state.as_str() {
            "loaded" => format!(
                "loaded{}",
                if m.cards.is_empty() {
                    String::new()
                } else {
                    format!(" on card {}", m.cards.join("+"))
                }
            ),
            "on_demand" => {
                let mut s = "not loaded; the router loads it when asked".to_string();
                if let Some(e) = &m.load_estimate {
                    s.push_str(&format!(
                        ", loading takes {} ({}-{} s, {})",
                        secs(e.seconds as f64),
                        e.low,
                        e.high,
                        if e.samples > 0 {
                            format!("from {} past loads", e.samples)
                        } else {
                            "a guess".to_string()
                        }
                    ));
                }
                if let Some(c) = m.cards.first() {
                    s.push_str(&format!(" on card {c}"));
                }
                if let Some(r) = &m.replaces {
                    s.push_str(&format!(" and stops {r}"));
                }
                s
            }
            _ => format!(
                "down{}",
                m.why_not
                    .as_deref()
                    .map(|w| format!(": {w}"))
                    .unwrap_or_default()
            ),
        };
        out.push_str(&format!("- State: {state}\n"));
        if !m.aliases.is_empty() {
            out.push_str(&format!("- Aliases now: {}\n", m.aliases.join(", ")));
        }
        if !m.engines.is_empty() {
            out.push_str(&format!("- Engine: {}\n", m.engines.join(", ")));
        }
        if let Some(s) = &m.speed {
            let ttft = s
                .ttft_seconds
                .map(|t| format!(", first token {}", secs(t)))
                .unwrap_or_default();
            out.push_str(&format!(
                "- Speed: {} per request{ttft} (from {} requests)\n",
                secs(s.seconds),
                s.samples
            ));
        }
        if let Some(c) = &m.card {
            if let Some(x) = &c.summary {
                out.push_str(&format!("- Summary: {x}\n"));
            }
            let list = |name: &str, v: &[String], out: &mut String| {
                if !v.is_empty() {
                    out.push_str(&format!("- {name}: {}\n", v.join("; ")));
                }
            };
            list("Strengths", &c.strengths, &mut out);
            list("Weaknesses", &c.weaknesses, &mut out);
            list("Prompt tips", &c.prompt_tips, &mut out);
            list("Sizes", &c.sizes, &mut out);
            if let Some(e) = c.edits {
                out.push_str(&format!(
                    "- Edits images: {}\n",
                    if e { "yes" } else { "no" }
                ));
            }
            if let Some(l) = &c.licence {
                out.push_str(&format!("- Licence: {l}\n"));
            }
        }
    }
    if !doc.engines.is_empty() {
        out.push_str("\n### Engines\n");
        for e in &doc.engines {
            out.push_str(&format!(
                "- {} [{}]: {}\n",
                e.label,
                kind_label(&e.kind),
                e.status
            ));
        }
    }
    out.push_str("\nPass the model you choose as `model` to the image, music, speech or video tool. A model that is not loaded: report its cost to the lead instead of asking for it, unless you are Ops and were asked to load it.");
    out.trim_start().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc() -> AvailableModels {
        serde_json::from_value(serde_json::json!({
            "layout": "daily",
            "aliases": {"image": "jeveration", "big": "swift", "lead": "claude-opus"},
            "aliasSources": {"image": "layout", "big": "layout", "lead": "default"},
            "models": [
                {"id": "jeveration", "kind": "image", "state": "loaded", "cards": ["C"],
                 "aliases": ["image"], "speed": {"seconds": 0.7, "samples": 12},
                 "card": {"summary": "quick concepts", "edits": true, "sizes": ["512x512"]}},
                {"id": "qwen-image-2.1", "kind": "image", "state": "on_demand", "cards": ["B"],
                 "replaces": "qwen3-9b",
                 "loadEstimate": {"seconds": 40, "low": 35, "high": 50, "samples": 3, "source": "history"},
                 "card": {"strengths": ["best text rendering"], "sizes": ["1328x1328"]}},
                {"id": "chroma", "kind": "image", "state": "down", "whyNot": "ComfyUI is down"},
                {"id": "swift", "kind": "llm", "state": "loaded", "cards": ["A", "B"], "aliases": ["big"]}
            ],
            "engines": [{"kind": "image", "engine": "comfyui", "label": "ComfyUI", "card": "C", "status": "down"}]
        }))
        .unwrap()
    }

    #[test]
    fn the_block_is_one_line_per_state_and_only_the_watched_kinds() {
        let b = block(&doc(), &["image".into()]).unwrap();
        assert!(b.contains("Image — loaded: image = jeveration (card C, ~0.7 s, edits, 512x512, quick concepts)"), "{b}");
        assert!(b.contains("on demand: qwen-image-2.1 (~40 s to load, stops qwen3-9b, 1328x1328, best text rendering)"), "{b}");
        assert!(b.contains("down: chroma (ComfyUI is down)"), "{b}");
        assert!(b.contains("engines down: ComfyUI (down)"), "{b}");
        assert!(!b.contains("big = swift"), "{b}");
        assert!(
            b.contains("Aliases — big -> swift (layout daily); image -> jeveration (layout daily); lead -> claude-opus (default)"),
            "{b}"
        );
        assert!(block(&doc(), &["music".into()]).is_none());
    }

    #[test]
    fn alias_text_names_the_source() {
        assert_eq!(
            alias_text("lead", "opus", Some("default"), Some("daily")),
            "lead -> opus (default)"
        );
        assert_eq!(
            alias_text("big", "swift", Some("layout"), Some("daily")),
            "big -> swift (layout daily)"
        );
        assert_eq!(
            alias_text("lead", "swift", Some("fallback"), Some("daily")),
            "lead -> swift (fallback: big)"
        );
        // a router before 0.17.5 sends no sources
        assert_eq!(alias_text("big", "swift", None, None), "big -> swift");
        // set to `auto` or nowhere: what is loaded now, or that nothing is
        assert_eq!(
            alias_text("big", "muse-glimmer-1.5-30b", Some("auto"), Some("daily")),
            "big -> muse-glimmer-1.5-30b (auto: loaded now)"
        );
        assert_eq!(
            alias_text("fast", "", Some("auto"), None),
            "fast -> nothing loaded now (auto)"
        );
        assert_eq!(
            alias_text("image", "", Some("auto"), None),
            "image -> whatever is loaded (auto)"
        );
    }

    #[test]
    fn an_auto_alias_with_nothing_loaded_is_still_listed() {
        let mut d = doc();
        d.alias_sources.insert("fast".into(), "auto".into());
        let lines = d.alias_lines();
        assert!(
            lines.contains(&"fast -> nothing loaded now (auto)".to_string()),
            "{lines:?}"
        );
        assert!(lines.contains(&"big -> swift (layout daily)".to_string()));
    }

    #[test]
    fn the_detail_gives_cards_and_costs() {
        let d = detail(&doc(), &["image".into()]);
        assert!(d.contains("Active layout: daily"));
        assert!(
            d.contains("Aliases: big -> swift (layout daily), image -> jeveration (layout daily), lead -> claude-opus (default)"),
            "{d}"
        );
        assert!(
            d.contains(
                "loading takes ~40 s (35-50 s, from 3 past loads) on card B and stops qwen3-9b"
            ),
            "{d}"
        );
        assert!(d.contains("- Edits images: yes"));
        assert!(d.contains("- Speed: ~0.7 s per request (from 12 requests)"));
        assert!(!d.contains("### swift"));
    }
}
