//! The local Sothoth (docs/design/LOCAL-ENGINES.md section 4, D156 phase 6): with no router
//! server (the connection is Local Engines), this PC's inventory is routed by a Sothoth running
//! inside the app, with the router's own code: LLM placement and failover, `/v1/models`, the
//! media routes and their adapters (ComfyUI workflows, Wyoming, synth, Stable Audio, OpenAI's),
//! `x-abhoth-prefer`, "unknown media model → auto" and the request log.
//!
//! How it is wired:
//!
//! - **Its config is made here**, from the machine folder, each time an input changes ([`build`]):
//!   - the gateway (`RouterConfig`): a card per managed LLM engine and card (through the PC's
//!     bridge, below), per unmanaged LLM endpoint (pooled by model name, so two engines serving
//!     a model fail over), and per Cloud provider (as the router's Cloud cards: a model a local
//!     engine has is `<id>/<model>`, so nobody pays by surprise);
//!   - the inventory the media routes place on (`ControlConfig`): the machine's models (image
//!     recipes included) and engines, and a server, card and external engine per unmanaged
//!     media endpoint that is exposed as a tool.
//!
//!   Both are written to `machine/sothoth/` for reading (no keys: those are files under
//!   `machine/secrets/`, read when the snapshot is made).
//! - **This PC's engines join it as a bridge.** The machine's supervisor (the one Migo Bridge
//!   mode shares) dials it with a token of its own, so the PC's engines are placed, started on
//!   demand, leased and forwarded exactly as a bridged machine's are on a real router. An LLM
//!   card of the gateway reaches its engine through `/abhoth-local/<engine>/<card>/…`, which
//!   forwards over that bridge. Media engines are offered only when exposed as a tool.
//! - **Loopback only, with a key.** It listens on `127.0.0.1` (an ephemeral port) and every call
//!   needs this process's key (made at start, never written): other programs on the PC can't
//!   use the Cloud keys through it. `/admin` is not served. Inside, the caller is the router's
//!   loopback (no Abhoth key needed, as for any caller on the router's own machine); the
//!   bridge's `/bridge/ws` has its own token.
//! - The agent reaches it through [`orca_core::local_sothoth`]: the session's config gets a
//!   runtime-only router-mode overlay on its URL, and the media tools send their kind's
//!   preference (the user's `local:<id>`, else the kind's default engine) as `x-abhoth-prefer`.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use indexmap::IndexMap;
use orca_bridge::client::{self, Options, Timing};
use orca_bridge::config::BridgeConfig;
use orca_bridge::runner::Supervisor;
use orca_router::config::{Deployment, RouterConfig, Snapshot, Upstream};
use orca_router::control::schema::{self, ControlConfig, ExecKind, ModelKind, PerCard};
use serde_json::{Value, json};
use tower_service::Service;

use crate::local_engines as le;

/// Where an LLM card of the gateway reaches a managed engine on this PC.
pub const LOCAL_PREFIX: &str = "/abhoth-local/";
/// The gateway's card for a managed engine on a card: `pc-<engine>-<card>`.
pub fn managed_card(engine: &str, card: &str) -> String {
    format!("pc-{engine}-{card}")
}
/// The server, card and gateway card of an unmanaged endpoint: `ep-<id>`.
pub fn endpoint_card(id: &str) -> String {
    format!("ep-{id}")
}

/// The kinds the media routes serve (an engine of only these kinds is offered to the local
/// Sothoth when it is exposed as a tool).
const MEDIA_KINDS: [&str; 5] = ["image", "tts", "stt", "music", "video"];

// ── the config ───────────────────────────────────────────────────────────────────────────────

/// What [`build`] reads.
pub struct Inputs<'a> {
    /// `machine/router.toml`: this PC's server, cards, engines and models.
    pub machine: &'a ControlConfig,
    pub endpoints: &'a le::Endpoints,
    pub tools: &'a le::Tools,
    /// The machine folder (its `secrets/`).
    pub dir: &'a Path,
    /// The local Sothoth's own folder (`machine/sothoth/`).
    pub own: &'a Path,
    /// Its port (the managed LLM cards' URLs).
    pub port: u16,
    /// The models config.json names for its LLM server (`lmStudio.models`): served by the
    /// default LLM endpoint when it lists none (Engine default).
    pub config_models: &'a [String],
    /// Models an Engine default endpoint listed when asked (`/models`), by endpoint id.
    pub probed: &'a BTreeMap<String, Vec<String>>,
}

/// The gateway and the media inventory, and what was left out (for the log and status).
#[derive(Debug, Clone, Default)]
pub struct Built {
    pub router: RouterConfig,
    pub inventory: ControlConfig,
    pub notes: Vec<String>,
}

/// The default LLM endpoint: the one migrated from the LLM server setting.
pub fn default_llm(eps: &le::Endpoints) -> Option<String> {
    ["llm-server", "anthropic"]
        .into_iter()
        .find(|id| eps.endpoints.get(*id).is_some_and(|e| e.kind == "llm"))
        .map(String::from)
}

/// An endpoint's URL as the router reaches it: host, port, and whether it is on this PC.
fn host_port(url: &str) -> Option<(String, u16, bool)> {
    let u = reqwest::Url::parse(&url.replace("tcp://", "http://")).ok()?;
    if u.scheme() != "http" {
        return None;
    }
    let host = u.host_str()?.trim_matches(['[', ']']).to_string();
    let port = u.port_or_known_default()?;
    let local = matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1");
    Some((host, port, local))
}

fn key_file(dir: &Path, e: &le::Endpoint) -> Option<String> {
    let id = e.key.as_deref()?.strip_prefix("secret:")?;
    let p = le::secret_path(dir, id);
    p.is_file().then(|| p.to_string_lossy().replace('\\', "/"))
}

fn from_json<T: serde::de::DeserializeOwned>(v: Value) -> Option<T> {
    serde_json::from_value(v).ok()
}

/// Make the gateway and the media inventory from the machine folder.
pub fn build(i: &Inputs) -> Built {
    let mut b = Built::default();
    let mut rc = RouterConfig::default();
    rc.settings.failovers = 3;
    rc.settings.cooldown_seconds = 15;
    rc.settings.request_log = Some(
        i.own
            .join("requests.jsonl")
            .to_string_lossy()
            .replace('\\', "/"),
    );
    // name -> (served id -> cards), in the order met
    let mut pools: IndexMap<String, IndexMap<String, Vec<String>>> = IndexMap::new();
    let mut info: BTreeMap<String, serde_json::Map<String, Value>> = BTreeMap::new();
    let add = |pools: &mut IndexMap<String, IndexMap<String, Vec<String>>>,
               name: &str,
               served: &str,
               card: &str| {
        let cards = pools
            .entry(name.to_string())
            .or_default()
            .entry(served.to_string())
            .or_default();
        if !cards.iter().any(|c| c == card) {
            cards.push(card.to_string());
        }
    };

    // managed LLM engines: the router's placement over this one machine
    let mut c = i.machine.clone();
    for k in c.cards.values_mut() {
        if k.managed {
            k.on_demand = true;
        }
    }
    let pin = orca_router::control::inventory::Pin::default();
    for (id, m) in c.models.iter().filter(|(_, m)| !m.is_component()) {
        if m.kind() != ModelKind::Llm {
            continue;
        }
        let opts = orca_router::control::inventory::place(&c, id, &pin);
        let ok: Vec<_> = opts
            .iter()
            .filter(|o| o.ok && !o.engine.is_empty())
            .collect();
        if ok.is_empty() {
            let why: Vec<String> = opts
                .iter()
                .map(|o| format!("{}: {}", o.card, o.why.join(", ")))
                .collect();
            b.notes.push(format!(
                "{id}: no card here can run it ({})",
                why.join("; ")
            ));
            continue;
        }
        for o in ok {
            let card = managed_card(&o.engine, &o.card);
            rc.upstreams
                .entry(card.clone())
                .or_insert_with(|| Upstream {
                    url: format!(
                        "http://127.0.0.1:{}{LOCAL_PREFIX}{}/{}",
                        i.port, o.engine, o.card
                    ),
                    engine: o.engine.clone(),
                    served_id: String::new(),
                    lanes: 4,
                    key_file: None,
                    online: true,
                    catalog_model: Some(id.clone()),
                    held: false,
                    cloud: false,
                    key_env: None,
                });
            let served = c
                .engines
                .get(&o.engine)
                .map(|e| e.served_id.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| id.clone());
            for name in std::iter::once(id).chain(m.aliases.iter()) {
                add(&mut pools, name, &served, &card);
            }
        }
        let mi = info.entry(id.clone()).or_default();
        mi.insert("engine".into(), json!("this-pc"));
        if let Some(n) = m.context {
            mi.insert("max_input_tokens".into(), json!(n));
        }
        if m.vision {
            mi.insert("supports_vision".into(), json!(true));
        }
    }

    // unmanaged LLM endpoints, pooled by model name
    let default_llm = default_llm(i.endpoints);
    let mut cloud: Vec<(&String, &le::Endpoint)> = Vec::new();
    for (id, e) in &i.endpoints.endpoints {
        if e.kind != "llm" {
            continue;
        }
        if e.group == "cloud" {
            cloud.push((id, e));
            continue;
        }
        let card = endpoint_card(id);
        let root = orca_router::control::cloud::root_of(&le::openai_base(e));
        if !(root.starts_with("http://") || root.starts_with("https://")) {
            b.notes
                .push(format!("{id}: {} is not an http(s) URL", e.url));
            continue;
        }
        let mut models = e.models.clone();
        if models.is_empty() {
            models = i.probed.get(id).cloned().unwrap_or_default();
            if default_llm.as_deref() == Some(id.as_str()) {
                for m in i.config_models {
                    if !models.contains(m) {
                        models.push(m.clone());
                    }
                }
            }
        }
        if models.is_empty() {
            b.notes.push(format!(
                "{id}: Engine default, and its models are not known yet (it did not answer /models)"
            ));
            continue;
        }
        rc.upstreams.insert(
            card.clone(),
            Upstream {
                url: root,
                engine: id.clone(),
                served_id: String::new(),
                lanes: 4,
                key_file: key_file(i.dir, e),
                online: true,
                catalog_model: None,
                held: false,
                cloud: false,
                key_env: None,
            },
        );
        for m in &models {
            add(&mut pools, m, m, &card);
        }
    }

    // Cloud providers: their own card each, a model a local engine has is `<id>/<model>`
    for (id, e) in cloud {
        let card = orca_router::control::cloud::card_of(id);
        let root = orca_router::control::cloud::root_of(&le::openai_base(e));
        if e.models.is_empty() || !root.starts_with("http") {
            b.notes
                .push(format!("{id}: a Cloud provider needs its models listed"));
            continue;
        }
        rc.upstreams.insert(
            card.clone(),
            Upstream {
                url: root,
                engine: if e.api == "anthropic" {
                    "cloud-anthropic".into()
                } else {
                    "cloud-openai".into()
                },
                served_id: String::new(),
                lanes: orca_router::control::cloud::DEFAULT_LANES,
                key_file: key_file(i.dir, e),
                online: true,
                catalog_model: None,
                held: false,
                cloud: true,
                key_env: None,
            },
        );
        for m in &e.models {
            let name = if pools.contains_key(m) {
                format!("{id}/{m}")
            } else {
                m.clone()
            };
            add(&mut pools, &name, m, &card);
            info.entry(name)
                .or_default()
                .insert("engine".into(), json!("cloud"));
        }
    }

    for (name, by_served) in pools {
        for (served, cards) in by_served {
            rc.deployments.push(Deployment {
                name: name.clone(),
                cards,
                served_id: served,
                model_info: info.get(&name).cloned().unwrap_or_default(),
                ..Default::default()
            });
        }
    }
    rc.rev = orca_bridge::proto::token_hash(&serde_json::to_string(&rc).unwrap_or_default())[..12]
        .to_string();

    // the media inventory: the machine's models and engines (the PC's cards and ports come from
    // its bridge), and the unmanaged media endpoints exposed as tools
    let mut inv = ControlConfig {
        version: schema::SCHEMA_VERSION,
        models: i.machine.models.clone(),
        ..Default::default()
    };
    inv.router.state_dir = i.own.join("state").to_string_lossy().replace('\\', "/");
    inv.control.enabled = false;
    for (id, e) in &i.machine.engines {
        let mut e = e.clone();
        e.port = PerCard::Each(IndexMap::new());
        inv.engines.insert(id.clone(), e);
    }
    for (id, e) in &i.endpoints.endpoints {
        if !MEDIA_KINDS.contains(&e.kind.as_str()) {
            continue;
        }
        if !i.tools.exposed.get(id).copied().unwrap_or(false) {
            continue;
        }
        let Some((host, port, local)) = host_port(&e.url) else {
            b.notes.push(format!(
                "{id}: {} can't be routed (the media routes need http:// or tcp:// host:port)",
                e.url
            ));
            continue;
        };
        let sid = endpoint_card(id);
        let server: Option<schema::Server> = from_json(json!({
            "title": if e.title.is_empty() { id.as_str() } else { e.title.as_str() },
            "host": host,
        }));
        let card: Option<schema::Card> = from_json(json!({
            "server": sid, "device": "cpu", "label": e.title, "managed": false,
            "engines": { e.kind.clone(): [id] },
        }));
        let engine: Option<schema::Engine> = from_json(json!({
            "title": e.title, "driver": "external", "media_api": e.api,
            "port": { sid.clone(): port },
        }));
        match (server, card, engine) {
            (Some(mut s), Some(k), Some(en)) => {
                s.exec = if local {
                    ExecKind::Local
                } else {
                    ExecKind::Ssh
                };
                inv.servers.insert(sid.clone(), s);
                inv.cards.insert(sid.clone(), k);
                inv.engines.insert(id.clone(), en);
            }
            _ => b
                .notes
                .push(format!("{id}: its API `{}` is not a media API", e.api)),
        }
    }
    b.router = rc;
    b.inventory = inv;
    b
}

/// The managed engines the PC's bridge offers the local Sothoth: every engine that serves
/// anything but media, and media engines exposed as a tool.
pub fn offered(machine: &ControlConfig, tools: &le::Tools) -> BTreeSet<String> {
    le::managed_kinds(machine)
        .into_iter()
        .filter(|(id, kinds)| {
            tools.exposed.get(id).copied().unwrap_or(false)
                || kinds.is_empty()
                || kinds.iter().any(|k| !MEDIA_KINDS.contains(&k.as_str()))
        })
        .map(|(id, _)| id)
        .collect()
}

/// The local Sothoth's `x-abhoth-prefer` for a Local Engine (`id`), or the kind's default:
/// a managed engine is `<pc server>//<engine>` (any card), an endpoint `ep-<id>/ep-<id>/<id>`.
pub fn hint_for(
    machine: Option<&ControlConfig>,
    eps: &le::Endpoints,
    tools: &le::Tools,
    kind: &str,
    id: Option<&str>,
) -> Option<String> {
    let id = id.or_else(|| tools.defaults.get(kind).map(String::as_str))?;
    if eps.endpoints.contains_key(id) {
        let s = endpoint_card(id);
        return Some(format!("{s}/{s}/{id}"));
    }
    let c = machine?;
    if !c.engines.contains_key(id) {
        return None;
    }
    let (server, _) = crate::machine::the_server(c)?;
    Some(format!("{server}//{id}"))
}

// ── running it ───────────────────────────────────────────────────────────────────────────────

struct Bridge {
    sig: String,
    handle: client::Handle,
}

pub struct LocalSothoth {
    st: Arc<orca_router::state::AppState>,
    hub: Arc<orca_router::bridges::Hub>,
    port: u16,
    key: String,
    /// The machine folder and `machine/sothoth/`.
    dir: PathBuf,
    own: PathBuf,
    /// The inputs the config in force was made from.
    sig: Mutex<String>,
    /// This PC's server id (the bridge's), for the `/abhoth-local/` forwards.
    pc: RwLock<String>,
    /// The managed engines offered (the bridge's descriptor is shaped by it).
    offered: Arc<RwLock<BTreeSet<String>>>,
    bridge: Mutex<Option<Bridge>>,
    probed: Mutex<BTreeMap<String, (Vec<String>, Instant)>>,
    notes: Mutex<Vec<String>>,
    stop: tokio::sync::watch::Sender<bool>,
    http: reqwest::Client,
}

fn new_key() -> String {
    let mut b = [0u8; 24];
    let _ = getrandom::fill(&mut b);
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("abhoth-local-{hex}")
}

fn bearer(h: &HeaderMap) -> Option<&str> {
    h.get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .or_else(|| h.get("x-api-key").and_then(|v| v.to_str().ok()))
        .map(str::trim)
}

fn error(status: u16, msg: &str) -> Response {
    let mut r = (
        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
        json!({"error": {"message": msg, "type": "local_sothoth"}}).to_string(),
    )
        .into_response();
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    r
}

impl LocalSothoth {
    /// Start it on a loopback port, with an empty config (the first [`Self::update`] fills it).
    pub async fn start(dir: &Path) -> Result<Arc<LocalSothoth>, String> {
        let own = dir.join("sothoth");
        let state_dir = own.join("state");
        std::fs::create_dir_all(&state_dir).map_err(|e| format!("{}: {e}", own.display()))?;
        let snap = Snapshot::build(RouterConfig::default(), None)?;
        let st = orca_router::state::AppState::new(snap, None);
        let hub = orca_router::bridges::Hub::new(&state_dir, Arc::new(ControlConfig::default()));
        let _ = st.bridges.set(hub.clone());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| format!("the local Sothoth could not listen: {e}"))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let (stop, mut stopped) = tokio::sync::watch::channel(false);
        let me = Arc::new(LocalSothoth {
            st: st.clone(),
            hub,
            port,
            key: new_key(),
            dir: dir.to_path_buf(),
            own,
            sig: Mutex::new(String::new()),
            pc: RwLock::new(String::new()),
            offered: Default::default(),
            bridge: Mutex::new(None),
            probed: Default::default(),
            notes: Default::default(),
            stop,
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(2))
                .build()
                .map_err(|e| e.to_string())?,
        });
        let inner = orca_router::server::app(st, orca_router::server::Mode::Gateway);
        let app = axum::Router::new()
            .fallback(entry)
            .with_state((Arc::downgrade(&me), inner));
        tokio::spawn(async move {
            let shutdown = async move {
                while !*stopped.borrow() {
                    if stopped.changed().await.is_err() {
                        break;
                    }
                }
            };
            if let Err(e) = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(shutdown)
            .await
            {
                tracing::warn!("local sothoth: {e}");
            }
        });
        tracing::info!("local sothoth: listening on 127.0.0.1:{port} (loopback only, keyed)");
        Ok(me)
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// What the agent's connection uses.
    pub fn embedded(&self) -> orca_core::local_sothoth::Embedded {
        orca_core::local_sothoth::Embedded {
            base: format!("http://127.0.0.1:{}/v1", self.port),
            key: self.key.clone(),
        }
    }

    /// Stop serving and drop the bridge.
    pub fn stop(&self) {
        let _ = self.stop.send(true);
        if let Some(b) = self.bridge.lock().unwrap().take() {
            b.handle.stop();
        }
    }

    /// Ask Engine default LLM endpoints for their models (once a minute each, short timeouts).
    async fn probe(&self, eps: &le::Endpoints) -> BTreeMap<String, Vec<String>> {
        let due: Vec<(String, le::Endpoint)> = {
            let g = self.probed.lock().unwrap();
            eps.endpoints
                .iter()
                .filter(|(_, e)| e.kind == "llm" && e.models.is_empty() && e.group != "cloud")
                .filter(|(id, _)| {
                    g.get(*id)
                        .is_none_or(|(_, at)| at.elapsed() > Duration::from_secs(60))
                })
                .map(|(id, e)| (id.clone(), e.clone()))
                .collect()
        };
        for (id, e) in due {
            let key = le::read_key(&self.dir, &e);
            let got = tokio::time::timeout(
                Duration::from_secs(3),
                le::probe(&self.http, &e, key.as_deref()),
            )
            .await
            .ok();
            let models: Vec<String> = got
                .and_then(|v| v["models"].as_array().cloned())
                .into_iter()
                .flatten()
                .filter_map(|m| m.as_str().map(String::from))
                .collect();
            let mut g = self.probed.lock().unwrap();
            // a miss keeps what it said before
            let keep = g.get(&id).map(|(m, _)| m.clone()).unwrap_or_default();
            g.insert(
                id,
                (
                    if models.is_empty() { keep } else { models },
                    Instant::now(),
                ),
            );
        }
        let g = self.probed.lock().unwrap();
        g.iter()
            .filter(|(id, _)| eps.endpoints.contains_key(*id))
            .map(|(id, (m, _))| (id.clone(), m.clone()))
            .collect()
    }

    /// Make the config again from the machine folder when an input changed, and swap it in.
    pub async fn update(&self, machine: &ControlConfig, config_models: &[String]) {
        let paths = crate::machine::Paths::of(self.dir.parent().unwrap_or(&self.dir));
        let eps = le::Endpoints::load(&paths.endpoints).unwrap_or_default();
        let tools = le::Tools::load(&paths.tools);
        let probed = self.probe(&eps).await;
        let secrets: Vec<(String, bool)> = eps
            .endpoints
            .iter()
            .map(|(id, e)| (id.clone(), key_file(&self.dir, e).is_some()))
            .collect();
        let sig = orca_bridge::proto::token_hash(
            &serde_json::to_string(&(machine, &eps, &tools, config_models, &probed, &secrets))
                .unwrap_or_default(),
        );
        if *self.sig.lock().unwrap() == sig {
            return;
        }
        let built = build(&Inputs {
            machine,
            endpoints: &eps,
            tools: &tools,
            dir: &self.dir,
            own: &self.own,
            port: self.port,
            config_models,
            probed: &probed,
        });
        let snap = match Snapshot::build(built.router.clone(), None) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("local sothoth: the config was refused: {e}");
                *self.notes.lock().unwrap() = vec![format!("config refused: {e}")];
                return;
            }
        };
        self.st.swap(snap);
        self.hub.set_base(Arc::new(built.inventory.clone()));
        *self.pc.write().unwrap() = crate::machine::the_server(machine)
            .map(|(id, _)| id.clone())
            .unwrap_or_default();
        let offered = offered(machine, &tools);
        let changed = *self.offered.read().unwrap() != offered;
        *self.offered.write().unwrap() = offered;
        if changed && let Some(b) = self.bridge.lock().unwrap().as_ref() {
            b.handle.refresh();
        }
        for n in &built.notes {
            tracing::info!("local sothoth: {n}");
        }
        *self.notes.lock().unwrap() = built.notes;
        // for reading: what it routes (keys are never in these)
        let _ = std::fs::write(
            self.own.join("router.json"),
            serde_json::to_string_pretty(&built.router).unwrap_or_default(),
        );
        let _ = std::fs::write(
            self.own.join("inventory.json"),
            serde_json::to_string_pretty(&built.inventory).unwrap_or_default(),
        );
        *self.sig.lock().unwrap() = sig;
    }

    /// Connect (or reconnect) this PC's supervisor as a bridge of the local Sothoth: when the
    /// supervisor or what it runs changed. `None`: no supervisor (the bridge goes).
    pub fn bridge(&self, run: Option<(&BridgeConfig, Arc<Supervisor>)>) {
        let mut g = self.bridge.lock().unwrap();
        let Some((bc, sup)) = run else {
            if let Some(b) = g.take() {
                b.handle.stop();
            }
            return;
        };
        let sig = format!(
            "{:p}|{}|{}",
            Arc::as_ptr(&sup),
            bc.bridge.id,
            serde_json::to_string(&(&bc.cards, &bc.engines)).unwrap_or_default()
        );
        if g.as_ref().is_some_and(|b| b.sig == sig) {
            return;
        }
        if let Some(b) = g.take() {
            b.handle.stop();
        }
        if !orca_bridge::proto::valid_id(&bc.bridge.id) {
            return;
        }
        let state = self.own.join("state");
        let token = match orca_router::bridges::tokens::mint(&state, &bc.bridge.id, true) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!("local sothoth: no bridge token: {e}");
                return;
            }
        };
        let mut c = bc.clone();
        c.bridge.router = format!("http://127.0.0.1:{}", self.port);
        c.token_value = Some(token);
        let o1 = self.offered.clone();
        let o2 = self.offered.clone();
        let opts = Options {
            sup: Some(sup),
            shape: Some(Arc::new(move |d: &mut orca_bridge::proto::Descriptor| {
                let o = o1.read().unwrap();
                orca_bridge::detect::share_only(d, &|e| o.contains(e), &[]);
            })),
            allow: Some(Arc::new(move |e: &str| o2.read().unwrap().contains(e))),
            remote: None,
        };
        let log: orca_bridge::Log =
            Arc::new(|line: &str| tracing::debug!("local sothoth bridge: {line}"));
        let handle = client::spawn_with(c, env!("CARGO_PKG_VERSION"), log, fast(), opts);
        *g = Some(Bridge { sig, handle });
    }

    /// `GET /api/machine/local-sothoth`.
    pub fn status(&self) -> Value {
        let snap = self.st.snapshot();
        let mut models: Vec<String> = snap
            .config
            .deployments
            .iter()
            .map(|d| d.name.clone())
            .collect();
        models.dedup();
        let bridge = self.bridge.lock().unwrap().as_ref().map(|b| {
            let s = b.handle.status();
            json!({"connected": s.connected, "lastError": s.last_error})
        });
        json!({
            "running": true,
            "models": models,
            "cards": snap.config.upstreams.len(),
            "bridge": bridge,
            "notes": *self.notes.lock().unwrap(),
            "requestLog": snap.config.settings.request_log,
        })
    }
}

/// The bridge's timing for a connection on this PC: redial quickly.
fn fast() -> Timing {
    Timing {
        backoff_min: Duration::from_millis(200),
        backoff_max: Duration::from_secs(5),
        refused_wait: Duration::from_secs(5),
        ..Timing::default()
    }
}

type Entry = (std::sync::Weak<LocalSothoth>, axum::Router);

/// Every call: the bridge's WebSocket as it is; anything else needs this process's key, never
/// reaches `/admin`, and goes in as the router's loopback caller.
async fn entry(State((me, inner)): State<Entry>, mut req: Request) -> Response {
    let Some(me) = me.upgrade() else {
        return error(503, "the local Sothoth stopped");
    };
    let path = req.uri().path().to_string();
    let ws = matches!(path.as_str(), "/bridge/ws" | "/migo/ws");
    if !ws {
        let ok = bearer(req.headers()).is_some_and(|k| {
            orca_core::router_link::fixed_time_eq(k.as_bytes(), me.key.as_bytes())
        });
        if !ok {
            return error(401, "the local Sothoth takes calls from this app only");
        }
        if path == "/admin" || path.starts_with("/admin/") {
            return error(404, "the local Sothoth has no admin pages");
        }
        for h in [header::AUTHORIZATION.as_str(), "x-api-key", "cookie"] {
            req.headers_mut().remove(h);
        }
        if let Some(rest) = path.strip_prefix(LOCAL_PREFIX) {
            return forward_local(&me, rest, req).await;
        }
    }
    let mut inner = inner;
    match inner.call(req).await {
        Ok(r) => r,
        Err(e) => match e {},
    }
}

/// `/abhoth-local/<engine>/<card>/<path>`: an LLM card's request to a managed engine, over the
/// PC's bridge (started on demand and leased by the supervisor, as a bridged engine is).
async fn forward_local(me: &LocalSothoth, rest: &str, req: Request) -> Response {
    let mut parts = rest.splitn(3, '/');
    let (Some(engine), Some(card), Some(tail)) = (parts.next(), parts.next(), parts.next()) else {
        return error(404, "no such engine path");
    };
    let (engine, card) = (engine.to_string(), card.to_string());
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let path_q = format!("/{tail}{query}");
    let method = req.method().as_str().to_string();
    let headers = req.headers().clone();
    let body = match axum::body::to_bytes(req.into_body(), 64 << 20).await {
        Ok(b) => b,
        Err(_) => return error(413, "request body too large"),
    };
    let pc = me.pc.read().unwrap().clone();
    if pc.is_empty() {
        return error(503, "this PC has no server in its inventory");
    }
    orca_router::bridges::forward(
        &me.hub, &pc, &engine, &card, &method, &path_q, &headers, body,
    )
    .await
}

#[cfg(test)]
#[path = "local_sothoth_tests.rs"]
mod tests;
