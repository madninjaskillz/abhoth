//! Local Engines (docs/design/LOCAL-ENGINES.md, D156): the endpoints this machine uses besides
//! its managed engines, and which engines the agent may use as tools.
//!
//! - `machine/endpoints.json`: **unmanaged** engines (already running, here or elsewhere: a kind,
//!   a name and a URL, an API style, a key, models or Engine default) and **Cloud** providers.
//! - `machine/tools.json`: Expose as tool, and each tool kind's default engine.
//! - `machine/secrets/<id>`: an endpoint's key (written once, never returned).
//! - `share.json` `endpoints`: Expose on Migo Bridge.
//!
//! Pure file and validation logic here; `machine.rs` serves it at `/api/machine/local-engines`
//! and `/api/machine/endpoints/<id>`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use orca_router::control::schema::{ControlConfig, ModelKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The kinds an engine can serve (the inventory's model kinds).
pub const KINDS: [&str; 7] = ["llm", "tts", "stt", "image", "music", "embedding", "video"];

/// The API styles each kind may speak; the first is the default.
pub fn apis(kind: &str) -> &'static [&'static str] {
    match kind {
        "llm" => &["openai", "anthropic", "ollama"],
        "tts" => &["openai-speech", "wyoming", "synth"],
        "stt" => &["openai-stt", "wyoming"],
        "image" => &["openai-images", "comfyui"],
        "music" => &["sa3"],
        "embedding" => &["openai"],
        "video" => &["comfyui"],
        _ => &[],
    }
}

/// The agent tool a kind is exposed as (one per kind).
pub fn tool_of(kind: &str) -> Option<&'static str> {
    match kind {
        "image" => Some("generate_image"),
        "tts" => Some("speak"),
        "stt" => Some("transcribe"),
        "music" => Some("make_music"),
        "video" => Some("make_video"),
        _ => None,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Endpoint {
    pub title: String,
    /// `unmanaged` (default) or `cloud`.
    pub group: String,
    /// One of [`KINDS`].
    pub kind: String,
    pub url: String,
    /// One of [`apis`] for the kind.
    pub api: String,
    /// `secret:<id>` when a key is stored (the value is in `secrets/<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Empty: Engine default.
    pub models: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    /// Image engines: the model used while /uncensored is on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uncensored_model: Option<String>,
    /// Found by Detect on this PC: the process behind it, so "Find again" re-detects its port
    /// when the app picks another one ([`find_again`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub find_by: Option<FindBy>,
}

/// How to find a local engine again when its port moves: its process and its signature GET.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FindBy {
    /// The executable's file name (`python.exe`, `ollama`).
    pub process: String,
    /// A piece of its name or command line that tells this app from others (`comfyui`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needle: Option<String>,
    /// The GET that answers on its port, and the JSON key the answer has.
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Endpoints {
    pub endpoints: BTreeMap<String, Endpoint>,
    /// The migration steps already run on this folder ([`MIGRATIONS`]), so each runs once.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub migrated: Vec<String>,
}

/// The settings migrations into endpoints, in order (D156 section 3).
pub const MIGRATIONS: [&str; 3] = ["llm-server", "providers", "image-server"];

/// `tools.json`: which engines (managed or endpoints) the agent's tools may use, and the
/// default engine of each tool kind.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tools {
    /// Engine or endpoint id -> exposed.
    pub exposed: BTreeMap<String, bool>,
    /// Kind (`image`, `tts`, `stt`, `music`) -> the default engine or endpoint id.
    pub defaults: BTreeMap<String, String>,
}

fn load_json<T: Default + for<'a> Deserialize<'a>>(p: &Path) -> Result<T, String> {
    match std::fs::read_to_string(p) {
        Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

impl Endpoints {
    pub fn load(p: &Path) -> Result<Endpoints, String> {
        load_json(p)
    }
    pub fn rev(&self) -> String {
        orca_bridge::proto::token_hash(&serde_json::to_string(self).unwrap_or_default())[..12]
            .to_string()
    }
}

impl Tools {
    pub fn load(p: &Path) -> Tools {
        load_json(p).unwrap_or_default()
    }
}

/// An id for an engine or endpoint: `a-z`, `0-9`, `-` and `_`, 1-40 long, starting with a
/// letter or digit.
pub fn valid_id(id: &str) -> bool {
    (1..=40).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && id.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
}

/// An id made from a title (`LM Studio` -> `lm-studio`), not one of `taken`.
pub fn id_from(title: &str, taken: &BTreeSet<String>) -> String {
    let mut s = String::new();
    for c in title.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c);
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
    }
    let base: String = s.trim_end_matches('-').chars().take(32).collect();
    let base = if base.is_empty() {
        "engine".to_string()
    } else {
        base
    };
    let mut id = base.clone();
    let mut n = 2;
    while taken.contains(&id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

/// Ids of managed engines (the inventory's engines).
pub fn managed_ids(c: &ControlConfig) -> BTreeSet<String> {
    c.engines.keys().cloned().collect()
}

/// An endpoint as typed, cleaned and checked. `others`: ids already used by managed engines.
pub fn check(id: &str, e: &Endpoint, managed: &BTreeSet<String>) -> Result<Endpoint, String> {
    if !valid_id(id) {
        return Err("The id may only have a-z, 0-9, - and _ (at most 40).".into());
    }
    if managed.contains(id) {
        return Err(format!(
            "`{id}` is already a managed engine on this machine."
        ));
    }
    let mut e = e.clone();
    e.title = e.title.trim().to_string();
    if e.title.is_empty() {
        e.title = id.to_string();
    }
    e.group = match e.group.trim() {
        "" | "unmanaged" => "unmanaged".into(),
        "cloud" => "cloud".into(),
        g => return Err(format!("Unknown group `{g}` (unmanaged or cloud).")),
    };
    e.kind = e.kind.trim().to_lowercase();
    if !KINDS.contains(&e.kind.as_str()) {
        return Err(format!("Pick a kind: {}.", KINDS.join(", ")));
    }
    let allowed = apis(&e.kind);
    e.api = e.api.trim().to_lowercase();
    if e.api.is_empty() {
        e.api = allowed[0].to_string();
    }
    if !allowed.contains(&e.api.as_str()) {
        return Err(format!(
            "A {} engine speaks {}.",
            e.kind,
            allowed.join(" or ")
        ));
    }
    e.url = e.url.trim().trim_end_matches('/').to_string();
    if e.api == "ollama" {
        // Ollama's root (its own API at /api, the OpenAI-compatible one at /v1)
        e.url = e.url.trim_end_matches("/v1").to_string();
    }
    let scheme_ok = e.url.starts_with("http://")
        || e.url.starts_with("https://")
        || (e.api == "wyoming" && e.url.starts_with("tcp://"));
    let parsed = reqwest::Url::parse(&e.url).ok();
    if !scheme_ok || parsed.as_ref().and_then(|u| u.host_str()).is_none() {
        return Err(if e.api == "wyoming" {
            "The URL is tcp://host:port (Wyoming) or http(s)://….".into()
        } else {
            "The URL starts with http:// or https:// and names a host.".into()
        });
    }
    let mut seen = BTreeSet::new();
    e.models = e
        .models
        .iter()
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty() && seen.insert(m.clone()))
        .collect();
    e.uncensored_model = e
        .uncensored_model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    if e.timeout_seconds == Some(0) {
        e.timeout_seconds = None;
    }
    Ok(e)
}

/// The model ids served by more than one place (endpoints and the inventory's models), each with
/// where: a model name must lead to one engine.
pub fn clashes(c: &ControlConfig, eps: &Endpoints) -> Vec<String> {
    let mut by: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, m) in &c.models {
        if !m.is_component() {
            by.entry(id.clone())
                .or_default()
                .push("this machine's models".into());
        }
    }
    for (id, e) in &eps.endpoints {
        for m in &e.models {
            by.entry(m.clone()).or_default().push(format!("`{id}`"));
        }
    }
    by.into_iter()
        .filter(|(_, w)| w.len() > 1)
        .map(|(m, w)| format!("`{m}` is served by {}", w.join(" and ")))
        .collect()
}

// ── keys ─────────────────────────────────────────────────────────────────────────────────────

pub fn secret_path(dir: &Path, id: &str) -> PathBuf {
    dir.join("secrets").join(id)
}

/// Stores (Some) or removes (None) an endpoint's key; returns the reference to keep.
pub fn store_key(dir: &Path, id: &str, key: Option<&str>) -> Result<Option<String>, String> {
    let p = secret_path(dir, id);
    match key.map(str::trim).filter(|k| !k.is_empty()) {
        None => {
            let _ = std::fs::remove_file(&p);
            Ok(None)
        }
        Some(k) => {
            if let Some(d) = p.parent() {
                std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
            }
            std::fs::write(&p, k).map_err(|e| format!("{}: {e}", p.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
            }
            Ok(Some(format!("secret:{id}")))
        }
    }
}

pub fn read_key(dir: &Path, e: &Endpoint) -> Option<String> {
    let id = e.key.as_deref()?.strip_prefix("secret:")?;
    std::fs::read_to_string(secret_path(dir, id))
        .ok()
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
}

// ── the page's view ──────────────────────────────────────────────────────────────────────────

/// Kinds each managed engine serves: from the cards' engines per kind and the models' artifacts.
pub fn managed_kinds(c: &ControlConfig) -> BTreeMap<String, BTreeSet<String>> {
    let name = |k: ModelKind| {
        serde_json::to_value(k)
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default()
    };
    let mut out: BTreeMap<String, BTreeSet<String>> = c
        .engines
        .keys()
        .map(|k| (k.clone(), BTreeSet::new()))
        .collect();
    for card in c.cards.values() {
        for (kind, engines) in card.engines.iter().flatten() {
            for e in engines {
                if let Some(s) = out.get_mut(e) {
                    s.insert(kind.clone());
                }
            }
        }
    }
    for m in c.models.values().filter(|m| !m.is_component()) {
        for e in m.artifacts.keys() {
            if let Some(s) = out.get_mut(e) {
                s.insert(name(m.kind()));
            }
        }
    }
    out
}

/// The models a managed engine serves (the inventory's models with an artifact for it).
pub fn managed_models(c: &ControlConfig, engine: &str) -> Vec<String> {
    c.models
        .iter()
        .filter(|(_, m)| !m.is_component() && m.artifacts.contains_key(engine))
        .map(|(id, _)| id.clone())
        .collect()
}

/// What `/api/machine/local-engines` answers: managed engines, endpoints (keys only as "set"),
/// sharing and tools. `states`: engine id -> its state on its cards (from the supervisor).
pub fn view(
    c: Option<&ControlConfig>,
    eps: &Endpoints,
    dir: &Path,
    share: &BTreeMap<String, bool>,
    engines_share: &BTreeMap<String, bool>,
    tools: &Tools,
    states: &BTreeMap<String, Vec<Value>>,
) -> Value {
    let mut managed = Vec::new();
    if let Some(c) = c {
        let kinds = managed_kinds(c);
        for (id, e) in &c.engines {
            managed.push(json!({
                "id": id,
                "title": if e.title.is_empty() { id.clone() } else { e.title.clone() },
                "kinds": kinds.get(id).cloned().unwrap_or_default(),
                "driver": serde_json::to_value(e.driver).unwrap_or(Value::Null),
                "models": managed_models(c, id),
                "cards": match e.port.cards() {
                    v if v.is_empty() => c.cards.keys().cloned().collect::<Vec<_>>(),
                    v => v.into_iter().map(String::from).collect(),
                },
                "states": states.get(id).cloned().unwrap_or_default(),
                "shared": engines_share.get(id).copied().unwrap_or(false),
                "tool": tools.exposed.get(id).copied().unwrap_or(false),
            }));
        }
    }
    let endpoints: Vec<Value> = eps
        .endpoints
        .iter()
        .map(|(id, e)| {
            let mut v = serde_json::to_value(e).unwrap_or(json!({}));
            v["id"] = json!(id);
            v.as_object_mut().map(|o| o.remove("key"));
            v["keySet"] = json!(read_key(dir, e).is_some());
            v["shared"] = json!(share.get(id).copied().unwrap_or(false));
            v["tool"] = json!(tools.exposed.get(id).copied().unwrap_or(false));
            v
        })
        .collect();
    json!({
        "managed": managed,
        "endpoints": endpoints,
        "defaults": tools.defaults,
        "kinds": KINDS,
        "apis": KINDS.iter().map(|k| (k.to_string(), json!(apis(k)))).collect::<BTreeMap<_, _>>(),
        "tools": KINDS.iter().filter_map(|k| tool_of(k).map(|t| (k.to_string(), json!(t)))).collect::<BTreeMap<_, _>>(),
        "rev": eps.rev(),
        "clashes": c.map(|c| clashes(c, eps)).unwrap_or_default(),
    })
}

/// Tools after `exposed`/`defaults` changes: a kind's default must be an exposed engine of that
/// kind (else the first exposed one, else none). `kind_of`: engine or endpoint id -> kinds.
pub fn settle_defaults(t: &mut Tools, kind_of: &BTreeMap<String, BTreeSet<String>>) {
    t.exposed.retain(|id, _| kind_of.contains_key(id));
    for kind in KINDS.iter().filter(|k| tool_of(k).is_some()) {
        let exposed: Vec<&String> = kind_of
            .iter()
            .filter(|(id, ks)| ks.contains(*kind) && t.exposed.get(*id).copied().unwrap_or(false))
            .map(|(id, _)| id)
            .collect();
        let keep = t.defaults.get(*kind).is_some_and(|d| exposed.contains(&d));
        if !keep {
            match exposed.first() {
                Some(first) => {
                    t.defaults.insert(kind.to_string(), (*first).clone());
                }
                None => {
                    t.defaults.remove(*kind);
                }
            }
        }
    }
}

/// The OpenAI-compatible base of an LLM endpoint (Ollama's is `/v1` under its root).
pub fn openai_base(e: &Endpoint) -> String {
    if e.api == "ollama" {
        format!("{}/v1", e.url)
    } else {
        e.url.clone()
    }
}

// ── Check ────────────────────────────────────────────────────────────────────────────────────

/// Asks an endpoint whether it is there (and, for LLMs, its models): `{ok, models?, error?}`.
pub async fn probe(http: &reqwest::Client, e: &Endpoint, key: Option<&str>) -> Value {
    if e.url.starts_with("tcp://") {
        let addr = e.url.trim_start_matches("tcp://").to_string();
        let r = tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(addr))
            .await;
        return match r {
            Ok(Ok(_)) => json!({"ok": true}),
            Ok(Err(err)) => json!({"ok": false, "error": err.to_string()}),
            Err(_) => json!({"ok": false, "error": "no answer in 5 s"}),
        };
    }
    let (url, list) = match (e.kind.as_str(), e.api.as_str()) {
        ("llm" | "embedding", "ollama") => (format!("{}/api/tags", e.url), true),
        ("llm" | "embedding", _) => (format!("{}/models", e.url), true),
        (_, "comfyui") => (format!("{}/system_stats", e.url), false),
        _ => (e.url.clone(), false),
    };
    let mut rb = http.get(&url).timeout(Duration::from_secs(8));
    if let Some(k) = key {
        rb = if e.api == "anthropic" {
            rb.header("x-api-key", k)
                .header("anthropic-version", "2023-06-01")
        } else {
            rb.bearer_auth(k)
        };
    }
    match rb.send().await {
        Ok(r) => {
            let status = r.status();
            let body: Value = r.json().await.unwrap_or(Value::Null);
            if list && status.is_success() {
                let models: Vec<String> = body["data"]
                    .as_array()
                    .or_else(|| body["models"].as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|m| m["id"].as_str().or_else(|| m["name"].as_str()))
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default();
                json!({"ok": true, "models": models})
            } else if list {
                json!({"ok": false, "error": format!("{url} answered {status}")})
            } else {
                // Any answer means something is listening (media servers' roots often 404).
                json!({"ok": true, "status": status.as_u16()})
            }
        }
        Err(err) => json!({"ok": false, "error": err.without_url().to_string()}),
    }
}

// ── Detect ───────────────────────────────────────────────────────────────────────────────────

/// A well-known local engine: where it listens and how to tell it is there. Probing is
/// read-only: GETs (or a TCP connect for Wyoming) to loopback, with a short timeout.
#[derive(Debug, Clone)]
pub struct Probe {
    pub port: u16,
    pub title: &'static str,
    pub kind: &'static str,
    pub api: &'static str,
    /// Path to GET (`None`: a TCP connect, for Wyoming).
    pub path: Option<&'static str>,
    /// The endpoint's URL is the root plus this (`/v1` for OpenAI-compatible LLMs).
    pub base: &'static str,
    /// The answer must be JSON with this top-level key (`None`: any 2xx).
    pub needs: Option<&'static str>,
}

const fn p(
    port: u16,
    title: &'static str,
    kind: &'static str,
    api: &'static str,
    path: Option<&'static str>,
    base: &'static str,
    needs: Option<&'static str>,
) -> Probe {
    Probe {
        port,
        title,
        kind,
        api,
        path,
        base,
        needs,
    }
}

/// What "Detect" looks for. Several apps share a port (8000, 8080): the first that answers wins.
pub const PROBES: &[Probe] = &[
    p(
        1234,
        "LM Studio",
        "llm",
        "openai",
        Some("/v1/models"),
        "/v1",
        Some("data"),
    ),
    p(
        11434,
        "Ollama",
        "llm",
        "ollama",
        Some("/api/tags"),
        "",
        Some("models"),
    ),
    p(
        8080,
        "llama.cpp server",
        "llm",
        "openai",
        Some("/v1/models"),
        "/v1",
        Some("data"),
    ),
    p(
        5001,
        "KoboldCpp",
        "llm",
        "openai",
        Some("/v1/models"),
        "/v1",
        Some("data"),
    ),
    p(
        5000,
        "text-generation-webui",
        "llm",
        "openai",
        Some("/v1/models"),
        "/v1",
        Some("data"),
    ),
    p(
        1337,
        "Jan",
        "llm",
        "openai",
        Some("/v1/models"),
        "/v1",
        Some("data"),
    ),
    p(
        8188,
        "ComfyUI",
        "image",
        "comfyui",
        Some("/system_stats"),
        "",
        Some("system"),
    ),
    p(
        8000,
        "ComfyUI Desktop",
        "image",
        "comfyui",
        Some("/system_stats"),
        "",
        Some("system"),
    ),
    p(
        8000,
        "OpenAI-compatible server",
        "llm",
        "openai",
        Some("/v1/models"),
        "/v1",
        Some("data"),
    ),
    p(
        8880,
        "Kokoro (FastAPI)",
        "tts",
        "openai-speech",
        Some("/v1/models"),
        "/v1",
        None,
    ),
    p(10300, "Whisper (Wyoming)", "stt", "wyoming", None, "", None),
    p(10200, "Piper (Wyoming)", "tts", "wyoming", None, "", None),
];

/// One engine found running (or in the LLM server setting).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    /// A free id for it.
    pub id: String,
    pub endpoint: Endpoint,
    /// What it reported (LLMs).
    pub seen_models: Vec<String>,
    /// `probe` (found running here) or `setting` (the LLM server setting).
    pub source: String,
    /// What to show: `ComfyUI (Comfy Desktop) on port 7791`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// The process listening there (`python3.12.exe`), when it could be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    /// Found on a port the app picked (not its usual one): it may move when the app restarts.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub port_may_move: bool,
}

/// How each kind of engine answers on a port nobody told us about, most specific first
/// (Ollama and KoboldCpp also answer `/v1/models`). The port in these is unused.
pub const SIGNATURES: &[Probe] = &[
    p(
        0,
        "ComfyUI",
        "image",
        "comfyui",
        Some("/system_stats"),
        "",
        Some("system"),
    ),
    p(
        0,
        "Ollama",
        "llm",
        "ollama",
        Some("/api/tags"),
        "",
        Some("models"),
    ),
    p(
        0,
        "KoboldCpp",
        "llm",
        "openai",
        Some("/api/v1/model"),
        "/v1",
        Some("result"),
    ),
    p(
        0,
        "llama.cpp server",
        "llm",
        "openai",
        Some("/props"),
        "/v1",
        Some("default_generation_settings"),
    ),
    p(
        0,
        "OpenAI-compatible server",
        "llm",
        "openai",
        Some("/v1/models"),
        "/v1",
        Some("data"),
    ),
];

/// At most this many ports are probed by process.
pub const MAX_SCANNED: usize = 24;

/// The engine's title with its app: `ComfyUI (Comfy Desktop)`; an app named by an OpenAI-style
/// answer is just the app (`LM Studio`).
fn titled(sig: &Probe, app: Option<crate::listeners::App>) -> String {
    match app {
        Some(a) if a.label == sig.title => sig.title.to_string(),
        Some(a) if sig.title == "OpenAI-compatible server" => a.label.to_string(),
        Some(a) => format!("{} ({})", sig.title, a.label),
        None => sig.title.to_string(),
    }
}

fn find_by(l: &crate::listeners::Listener, pr: &Probe) -> Option<FindBy> {
    (!l.name.is_empty() && pr.path.is_some()).then(|| FindBy {
        process: l.name.clone(),
        needle: crate::listeners::app_of(l).map(|a| a.needle.to_string()),
        path: pr.path.unwrap_or_default().to_string(),
        needs: pr.needs.map(String::from),
    })
}

/// Detect by process: probe the ports `listeners` hold (known engine apps first, then runtimes
/// engines run under; never system processes, never `skip` ports, at most [`MAX_SCANNED`])
/// with [`SIGNATURES`], read-only GETs with short timeouts. Each answer is labelled by its
/// process and marked as a port that may move.
pub async fn detect_listeners(
    http: &reqwest::Client,
    host: &str,
    listeners: &[crate::listeners::Listener],
    skip: &BTreeSet<u16>,
    taken: &BTreeSet<String>,
) -> Vec<Found> {
    use crate::listeners::{app_of, worth_probing};
    let me = std::process::id();
    let mut cands: Vec<&crate::listeners::Listener> = listeners
        .iter()
        .filter(|l| l.pid != me && l.port >= 1024 && !skip.contains(&l.port) && worth_probing(l))
        .collect();
    cands.sort_by_key(|l| (app_of(l).is_none(), l.port));
    cands.truncate(MAX_SCANNED);
    let tries = cands.into_iter().map(|l| async move {
        for sig in SIGNATURES {
            let pr = Probe {
                port: l.port,
                ..sig.clone()
            };
            if let Some(models) = try_probe(http, host, &pr).await {
                return Some((l, sig, models));
            }
        }
        None
    });
    let mut taken = taken.clone();
    let mut out = Vec::new();
    for (l, sig, models) in futures_util::future::join_all(tries)
        .await
        .into_iter()
        .flatten()
    {
        let app = app_of(l);
        let mut kind = sig.kind;
        let mut api = sig.api;
        if app.is_some_and(|a| a.label == "Kokoro") && sig.api == "openai" {
            (kind, api) = ("tts", "openai-speech");
        }
        let title = titled(sig, app);
        let id = id_from(&title, &taken);
        taken.insert(id.clone());
        let pr = Probe {
            port: l.port,
            ..sig.clone()
        };
        out.push(Found {
            id,
            label: format!("{title} on port {}", l.port),
            endpoint: Endpoint {
                title,
                group: "unmanaged".into(),
                kind: kind.into(),
                url: format!("http://{host}:{}{}", l.port, sig.base),
                api: api.into(),
                find_by: find_by(l, &pr),
                ..Default::default()
            },
            seen_models: models,
            source: "probe".into(),
            process: Some(l.name.clone()).filter(|n| !n.is_empty()),
            port_may_move: true,
        });
    }
    out
}

/// "Find again": the port the engine's process listens on now, if it answers its signature
/// there. `Ok(None)`: it is where it was. Read-only, like Detect.
pub async fn find_again(
    http: &reqwest::Client,
    host: &str,
    e: &Endpoint,
    listeners: &[crate::listeners::Listener],
) -> Result<Option<u16>, String> {
    let fb = e
        .find_by
        .as_ref()
        .ok_or("This engine was not found by Detect, so there is no process to look for.")?;
    let now = loopback_port(&e.url);
    let mut ports: Vec<u16> = listeners
        .iter()
        .filter(|l| crate::listeners::matches(l, &fb.process, fb.needle.as_deref()))
        .map(|l| l.port)
        .collect();
    // where it was first, then the others
    ports.sort_by_key(|p| Some(*p) != now);
    ports.dedup();
    for port in ports.into_iter().take(MAX_SCANNED) {
        if signature_get(http, host, port, &fb.path, fb.needs.as_deref())
            .await
            .is_some()
        {
            return Ok((Some(port) != now).then_some(port));
        }
    }
    Err(format!(
        "{} is not answering on any port now: start it and try again.",
        fb.process
    ))
}

/// `url` with its port changed.
pub fn with_port(url: &str, port: u16) -> String {
    match reqwest::Url::parse(url) {
        Ok(mut u) => {
            let _ = u.set_port(Some(port));
            u.to_string().trim_end_matches('/').to_string()
        }
        Err(_) => url.to_string(),
    }
}

async fn try_probe(http: &reqwest::Client, host: &str, pr: &Probe) -> Option<Vec<String>> {
    let Some(path) = pr.path else {
        let addr = format!("{host}:{}", pr.port);
        let r = tokio::time::timeout(
            Duration::from_millis(800),
            tokio::net::TcpStream::connect(addr),
        )
        .await;
        return matches!(r, Ok(Ok(_))).then(Vec::new);
    };
    signature_get(http, host, pr.port, path, pr.needs).await
}

/// GET `path` on `host:port`; the models it lists when it answers 2xx JSON with `needs`.
async fn signature_get(
    http: &reqwest::Client,
    host: &str,
    port: u16,
    path: &str,
    needs: Option<&str>,
) -> Option<Vec<String>> {
    let url = format!("http://{host}:{port}{path}");
    let r = http
        .get(&url)
        .timeout(Duration::from_millis(1500))
        .send()
        .await
        .ok()?;
    if !r.status().is_success() {
        return None;
    }
    let body: Value = r.json().await.unwrap_or(Value::Null);
    if let Some(k) = needs
        && body.get(k).is_none()
    {
        return None;
    }
    let models = body["data"]
        .as_array()
        .or_else(|| body["models"].as_array())
        .map(|a| {
            a.iter()
                .filter_map(|m| m["id"].as_str().or_else(|| m["name"].as_str()))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    Some(models)
}

/// Probes `probes` on `host` (loopback in the app) at once and returns what answers, minus
/// ports in `skip` (managed engines, endpoints already added). One answer per port.
pub async fn detect_on(
    http: &reqwest::Client,
    host: &str,
    probes: &[Probe],
    skip: &BTreeSet<u16>,
    taken: &BTreeSet<String>,
) -> Vec<Found> {
    let tries = probes
        .iter()
        .filter(|pr| !skip.contains(&pr.port))
        .map(|pr| async move { (pr, try_probe(http, host, pr).await) });
    let answers = futures_util::future::join_all(tries).await;
    let mut taken = taken.clone();
    let mut ports = BTreeSet::new();
    let mut out = Vec::new();
    for (pr, got) in answers {
        let Some(models) = got else { continue };
        if !ports.insert(pr.port) {
            continue; // another app on this port answered first (PROBES' order)
        }
        let id = id_from(pr.title, &taken);
        taken.insert(id.clone());
        let scheme = if pr.path.is_none() { "tcp" } else { "http" };
        out.push(Found {
            id,
            endpoint: Endpoint {
                title: pr.title.into(),
                group: "unmanaged".into(),
                kind: pr.kind.into(),
                url: format!("{scheme}://{host}:{}{}", pr.port, pr.base),
                api: pr.api.into(),
                ..Default::default()
            },
            seen_models: models,
            source: "probe".into(),
            label: format!("{} on port {}", pr.title, pr.port),
            process: None,
            port_may_move: false,
        });
    }
    out
}

/// Fixed-port finds labelled by the process on their port (`LM Studio on port 1234 (LM
/// Studio.exe)`), with what it takes to find them again if the port moves.
pub fn label_by_process(found: &mut [Found], listeners: &[crate::listeners::Listener]) {
    for f in found.iter_mut() {
        let Some(port) = loopback_port(&f.endpoint.url) else {
            continue;
        };
        let Some(l) = listeners.iter().find(|l| l.port == port) else {
            continue;
        };
        if l.name.is_empty() {
            continue;
        }
        f.process = Some(l.name.clone());
        let pr = PROBES
            .iter()
            .find(|p| p.port == port && p.title == f.endpoint.title);
        if let Some(pr) = pr {
            f.endpoint.find_by = find_by(l, pr);
        }
    }
}

/// The port of a loopback URL (`http://127.0.0.1:1234/v1` -> 1234).
pub fn loopback_port(url: &str) -> Option<u16> {
    let u = reqwest::Url::parse(&url.replace("tcp://", "http://")).ok()?;
    let local = matches!(u.host_str()?, "127.0.0.1" | "localhost" | "[::1]" | "::1");
    if local {
        u.port_or_known_default()
    } else {
        None
    }
}

/// The LLM server setting (`lmStudio` in config.json, server mode) as an endpoint: the
/// address, key and models typed there. `None` when none was ever written (the built-in
/// default is not a server anyone set up), or in router mode with no server saved.
pub fn llm_setting(config_json: &Value) -> Option<(Endpoint, Option<String>)> {
    let lm = config_json.get("lmStudio")?;
    let router = lm["connection"].as_str() == Some("router");
    let src = if router { lm.get("serverMode")? } else { lm };
    let url = src["baseUrl"].as_str()?.trim().to_string();
    if url.is_empty() {
        return None;
    }
    let models: Vec<String> = src["models"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|m| m.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let anthropic = url.contains("anthropic.com");
    let cloud = anthropic || !is_private(&url);
    let e = Endpoint {
        title: if anthropic { "Anthropic" } else { "LLM server" }.into(),
        group: if cloud { "cloud" } else { "unmanaged" }.into(),
        kind: "llm".into(),
        url,
        api: if anthropic { "anthropic" } else { "openai" }.into(),
        models,
        ..Default::default()
    };
    let key = src["apiKey"]
        .as_str()
        .map(str::trim)
        .filter(|k| !k.is_empty() && *k != "lm-studio" && *k != "not-needed")
        .map(String::from);
    Some((e, key))
}

/// A host on this PC or a private network (LAN addresses, single-label and .local names).
pub fn is_private(url: &str) -> bool {
    let Some(h) = reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(String::from))
    else {
        return false;
    };
    if let Ok(ip) = h.parse::<std::net::Ipv4Addr>() {
        return ip.is_private() || ip.is_loopback() || ip.is_link_local();
    }
    h == "localhost" || !h.contains('.') || h.ends_with(".local") || h.ends_with(".lan")
}

// ── migration of the old settings (D156 section 3) ───────────────────────────────────────

/// Run the migration steps `eps.migrated` does not list yet against config.json (as JSON).
/// `store_key(id, key)` keeps a key in the machine folder and returns its `secret:<id>`.
/// Nothing in config.json changes: its old keys stay as they are, so an older version still
/// works. Returns what was added, for the log.
pub fn migrate(
    config_json: &Value,
    eps: &mut Endpoints,
    tools: &mut Tools,
    mut store_key: impl FnMut(&str, Option<&str>) -> Option<String>,
) -> Vec<String> {
    let mut added = Vec::new();
    for step in MIGRATIONS {
        if eps.migrated.iter().any(|m| m == step) {
            continue;
        }
        eps.migrated.push(step.to_string());
        let taken: BTreeSet<String> = eps.endpoints.keys().cloned().collect();
        let urls: BTreeSet<String> = eps.endpoints.values().map(|e| e.url.clone()).collect();
        match step {
            "llm-server" => {
                if let Some((e, key)) = llm_setting(config_json) {
                    let id = if e.api == "anthropic" {
                        "anthropic"
                    } else {
                        "llm-server"
                    };
                    if !taken.contains(id)
                        && let Ok(mut e) = check(id, &e, &BTreeSet::new())
                    {
                        e.key = store_key(id, key.as_deref());
                        eps.endpoints.insert(id.to_string(), e);
                        added.push(id.to_string());
                    }
                }
            }
            "providers" => {
                for (id, mut e, key) in provider_endpoints(config_json, &taken) {
                    if urls.contains(&e.url) {
                        continue;
                    }
                    e.key = store_key(&id, key.as_deref());
                    eps.endpoints.insert(id.clone(), e);
                    added.push(id);
                }
            }
            "image-server" => {
                if let Some((mut e, key, exposed)) = image_endpoint(config_json)
                    && !urls.contains(&e.url)
                {
                    let id = id_from("image-server", &taken);
                    e.key = store_key(&id, key.as_deref());
                    eps.endpoints.insert(id.clone(), e);
                    tools.exposed.insert(id.clone(), exposed);
                    tools
                        .defaults
                        .entry("image".into())
                        .or_insert_with(|| id.clone());
                    added.push(id);
                }
            }
            _ => {}
        }
    }
    added
}

/// config.json's `providers` as LLM endpoints (not the synthesized `lmstudio`): `cloud`
/// unless the URL is on this PC or the LAN. A key in `apiKeyEnv` stays there (the old
/// provider keeps working; the endpoint shows that it has no key).
fn provider_endpoints(
    config_json: &Value,
    taken: &BTreeSet<String>,
) -> Vec<(String, Endpoint, Option<String>)> {
    let mut taken = taken.clone();
    let mut out = Vec::new();
    let Some(map) = config_json.get("providers").and_then(Value::as_object) else {
        return out;
    };
    for (name, p) in map {
        if name.eq_ignore_ascii_case("lmstudio") {
            continue;
        }
        let url = p["baseUrl"]
            .as_str()
            .unwrap_or("")
            .trim()
            .trim_end_matches('/')
            .to_string();
        if url.is_empty() {
            continue;
        }
        let kind = p["type"]
            .as_str()
            .or(p["provider"].as_str())
            .unwrap_or("openai-compat");
        let api = match kind {
            "anthropic" => "anthropic",
            "ollama" => "ollama",
            _ => "openai",
        };
        let mut models: Vec<String> = p["models"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|m| m.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(m) = p["model"]
            .as_str()
            .filter(|m| !m.is_empty() && !models.iter().any(|x| x == m))
        {
            models.insert(0, m.to_string());
        }
        let e = Endpoint {
            title: name.clone(),
            group: if is_private(&url) {
                "unmanaged"
            } else {
                "cloud"
            }
            .into(),
            kind: "llm".into(),
            url,
            api: api.into(),
            models,
            ..Default::default()
        };
        let id = id_from(name, &taken);
        let Ok(e) = check(&id, &e, &BTreeSet::new()) else {
            continue;
        };
        taken.insert(id.clone());
        let key = p["apiKey"]
            .as_str()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(String::from);
        out.push((id, e, key));
    }
    out
}

/// config.json's `imageGen` as an `image` endpoint, its key, and whether the tool was on.
/// Only when it was turned on or its URL differs from the default.
fn image_endpoint(config_json: &Value) -> Option<(Endpoint, Option<String>, bool)> {
    const DEFAULT_URL: &str = "http://localhost:7860/v1";
    let ig = config_json.get("imageGen")?;
    let enabled = ig["enabled"].as_bool().unwrap_or(false);
    let url = ig["baseUrl"]
        .as_str()
        .unwrap_or(DEFAULT_URL)
        .trim()
        .trim_end_matches('/')
        .to_string();
    if url.is_empty() || (!enabled && url == DEFAULT_URL) {
        return None;
    }
    let e = Endpoint {
        title: "Image server".into(),
        group: if is_private(&url) {
            "unmanaged"
        } else {
            "cloud"
        }
        .into(),
        kind: "image".into(),
        url,
        api: "openai-images".into(),
        models: ig["model"]
            .as_str()
            .filter(|m| !m.is_empty())
            .map(|m| vec![m.to_string()])
            .unwrap_or_default(),
        timeout_seconds: ig["timeoutSeconds"].as_u64().filter(|t| *t > 0),
        uncensored_model: config_json
            .pointer("/agent/uncensored/imageModel")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
            .map(String::from),
        ..Default::default()
    };
    let e = check("image-server", &e, &BTreeSet::new()).ok()?;
    let key = ig["apiKey"]
        .as_str()
        .map(str::trim)
        .filter(|k| !k.is_empty() && *k != "none")
        .map(String::from);
    Some((e, key, enabled))
}

// ── edits written back to the old keys (D156 section 3) ─────────────────────────────────────

/// What a save did to an endpoint's key.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyChange {
    Kept,
    Set(String),
    Removed,
}

/// The endpoint config.json's LLM server setting is a copy of (the one migrated from it).
pub fn llm_mirror(eps: &Endpoints) -> Option<&str> {
    ["llm-server", "anthropic"]
        .into_iter()
        .find(|id| eps.endpoints.get(*id).is_some_and(|e| e.kind == "llm"))
}

/// The endpoint config.json's `imageGen` is a copy of: the default image engine when it speaks
/// OpenAI's images API, else `image-server` (the one migrated from it).
pub fn image_mirror<'a>(eps: &'a Endpoints, tools: &'a Tools) -> Option<&'a str> {
    let ok = |id: &str| {
        eps.endpoints
            .get(id)
            .is_some_and(|e| e.kind == "image" && e.api == "openai-images")
    };
    tools
        .defaults
        .get("image")
        .map(String::as_str)
        .filter(|id| ok(id))
        .or_else(|| ok("image-server").then_some("image-server"))
}

/// Mirror an edit of the LLM server or image engine into config.json's old keys
/// (`lmStudio.*`, `imageGen.*`), so an older version sees the change (D156 section 3: "the old
/// keys stay, kept as a copy"). `id` was saved as `e` (`None`: removed). In router mode the LLM
/// server is the one kept for switching back (`lmStudio.serverMode`). Returns whether anything
/// changed. Keys are written only when typed (a stored key is never read back into it).
pub fn write_back(
    cfg: &mut orca_core::config::OrcaConfig,
    eps: &Endpoints,
    tools: &Tools,
    id: &str,
    e: Option<&Endpoint>,
    key: &KeyChange,
) -> bool {
    let before = serde_json::to_value(&*cfg).ok();
    if let Some(e) = e.filter(|_| llm_mirror(eps) == Some(id)) {
        let lm = &mut cfg.lm_studio;
        let url = openai_base(e);
        let router = lm.is_router();
        let key_now = |old: &str| match key {
            KeyChange::Kept => old.to_string(),
            KeyChange::Set(k) => k.clone(),
            KeyChange::Removed => String::new(),
        };
        if router {
            let s = lm.server_mode.get_or_insert_with(Default::default);
            s.base_url = url;
            s.api_key = key_now(&s.api_key);
            if !e.models.is_empty() {
                s.models = e.models.clone();
            }
        } else {
            lm.base_url = url;
            lm.api_key = key_now(&lm.api_key);
            if !e.models.is_empty() {
                lm.models = e.models.clone();
            }
        }
    }
    let image = image_mirror(eps, tools) == Some(id) || (e.is_none() && id == "image-server");
    if image {
        let ig = &mut cfg.image_gen;
        match e {
            Some(e) => {
                ig.base_url = e.url.trim_end_matches('/').to_string();
                ig.model = e.models.first().cloned();
                if let Some(t) = e.timeout_seconds {
                    ig.timeout_seconds = t.min(i32::MAX as u64) as i32;
                }
                match key {
                    KeyChange::Kept => {}
                    KeyChange::Set(k) => ig.api_key = k.clone(),
                    KeyChange::Removed => ig.api_key = "none".into(),
                }
                ig.enabled = tools.exposed.get(id).copied().unwrap_or(false);
                if e.uncensored_model.is_some() {
                    cfg.agent.uncensored.image_model = e.uncensored_model.clone();
                }
            }
            None => ig.enabled = false,
        }
    }
    serde_json::to_value(&*cfg).ok() != before
}

/// After a Tools change: `imageGen.enabled` follows Expose as tool on its engine.
pub fn write_back_tools(
    cfg: &mut orca_core::config::OrcaConfig,
    eps: &Endpoints,
    tools: &Tools,
) -> bool {
    let Some(id) = image_mirror(eps, tools) else {
        return false;
    };
    let on = tools.exposed.get(id).copied().unwrap_or(false);
    let changed = cfg.image_gen.enabled != on;
    cfg.image_gen.enabled = on;
    changed
}

#[cfg(test)]
#[path = "local_engines_tests.rs"]
mod tests;
