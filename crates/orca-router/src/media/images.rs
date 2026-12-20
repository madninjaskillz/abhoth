//! `/v1/images/generations` and `/v1/images/edits` in the router (D153 phase 4,
//! ROUTER-MEDIA-PLAN.md 4.3): the image API shim's logic over the ComfyUI engines.
//!
//! - A model name (or alias) is a recipe: an image model with `needs` (its components by
//!   role) and an optional `recipe` table; an unknown name, or `auto`, gets the default recipe
//!   (answered with `x-abhoth-model: auto(<name>)`); an unknown name pinned `@server` is a 400.
//! - Sizes snap to the nearest ~1 MP bucket (2K is off, as in the shim).
//! - A request waits (FIFO, up to an hour) for an idle ComfyUI that has the recipe's files:
//!   none of this router's renders on it and an empty ComfyUI queue. A render that fails there
//!   (connection lost, a timeout, an execution error) is tried once on each other one.
//! - Edits upload the picture(s) to the chosen ComfyUI (`/upload/image`) and run the recipe's
//!   edit workflow (the reference images through the Qwen-Image 2.1 text encoder).
//! - A **direct** model is one an OpenAI-compatible image engine (`media_api = "openai-images"`,
//!   e.g. Jeveration) serves whole: an image model with no `needs` whose `primary` or an
//!   artifact names such an engine. Its requests go to that engine as they came (the engine
//!   key as Bearer), one at a time per engine, the next one tried when it fails.
//! - Without a model (or `auto`, or an unknown name) the default goes first and every other
//!   model that can run after it, ComfyUI's default recipe and the direct models: a paused or
//!   down ComfyUI falls through to Jeveration, and is used again once it answers. A model asked
//!   for by name is strict.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue};
use serde_json::{Value, json};

use super::place::{self, Target, Want};
use super::send::{self, Patience, Prepared, Tried};
use crate::control::caps;
use crate::control::schema::{ControlConfig, MediaApi, Model, ModelKind};

/// Qwen-Image 2.1 Turbo's schedule (the ComfyUI template): 8 steps, euler, cfg 1.
pub const QWEN21_SIGMAS: &str =
    "1.0, 0.978453, 0.95418, 0.926626, 0.89508, 0.845148, 0.704534, 0.414568, 0";
/// ~1 MP buckets, multiples of 32.
pub const BUCKETS: [(u32, u32); 7] = [
    (1024, 1024),
    (1184, 896),
    (896, 1184),
    (1248, 832),
    (832, 1248),
    (1376, 768),
    (768, 1376),
];
const JOB_TIMEOUT: Duration = Duration::from_secs(900);
/// A direct engine's answer (Jeveration takes about a second; a batch and a cold decoder more).
const DIRECT_TIMEOUT: Duration = Duration::from_secs(300);
const WAIT_TIMEOUT: Duration = Duration::from_secs(3600);
const POLL: Duration = Duration::from_secs(2);
const POLL_FAILS: u32 = 4;
pub const EDIT_MAX_IMAGES: usize = 4;

/// A recipe resolved to its files.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub model: String,
    pub unet: String,
    pub clip: String,
    pub vae: String,
    pub lora: Option<String>,
    pub sigmas: String,
    pub cfg: f64,
    pub edits: bool,
    /// Every file the workflow loads.
    pub files: Vec<String>,
    /// The component models (for "which server has them").
    pub needs: Vec<String>,
}

fn model_named<'c>(c: &'c ControlConfig, name: &str) -> Option<(&'c String, &'c Model)> {
    let lower = name.to_ascii_lowercase();
    c.models.iter().find(|(id, m)| {
        m.kind == Some(ModelKind::Image)
            && m.role.is_none()
            && (id.eq_ignore_ascii_case(&lower)
                || m.aliases.iter().any(|a| a.eq_ignore_ascii_case(&lower)))
    })
}

fn is_recipe(m: &Model) -> bool {
    m.kind == Some(ModelKind::Image) && m.role.is_none() && !m.needs.is_empty()
}

/// Does an OpenAI-compatible image engine (`openai-images`) serve `m` whole (no workflow)?
pub fn is_direct(c: &ControlConfig, m: &Model) -> bool {
    m.kind == Some(ModelKind::Image)
        && m.role.is_none()
        && m.needs.is_empty()
        && m.primary
            .iter()
            .chain(m.artifacts.keys())
            .any(|e| place::api_of(c, e) == Some(MediaApi::OpenaiImages))
}

/// A direct model, as a request runs it.
#[derive(Debug, Clone, PartialEq)]
pub struct Direct {
    pub model: String,
    pub edits: bool,
}

fn direct(c: &ControlConfig, id: &str) -> Option<Direct> {
    let m = c.models.get(id).filter(|m| is_direct(c, m))?;
    Some(Direct {
        model: id.to_string(),
        edits: m.recipe.as_ref().and_then(|r| r.edits).unwrap_or(true),
    })
}

/// What renders a request: a ComfyUI recipe or a direct model.
#[derive(Debug, Clone, PartialEq)]
pub enum Pick {
    Comfy(Plan),
    Direct(Direct),
}

impl Pick {
    pub fn model(&self) -> &str {
        match self {
            Pick::Comfy(p) => &p.model,
            Pick::Direct(d) => &d.model,
        }
    }
    pub fn edits(&self) -> bool {
        match self {
            Pick::Comfy(p) => p.edits,
            Pick::Direct(d) => d.edits,
        }
    }
}

/// The default when no model is named: a recipe or direct model with `recipe.default = true`,
/// else ComfyUI's default recipe, else the first direct model.
pub fn default_model(c: &ControlConfig) -> Option<&String> {
    c.models
        .iter()
        .find(|(_, m)| {
            (is_recipe(m) || is_direct(c, m)) && m.recipe.as_ref().is_some_and(|r| r.default)
        })
        .map(|(k, _)| k)
        .or_else(|| default_recipe(c))
        .or_else(|| {
            c.models
                .iter()
                .find(|(_, m)| is_direct(c, m))
                .map(|(k, _)| k)
        })
}

/// What a client's name means, in the order to try, and the name it was redirected from
/// (unknown names, `auto`, none). A known name is the one model; otherwise the default first,
/// then ComfyUI's default recipe and the direct models (each once, in config order).
pub fn choose(
    c: &ControlConfig,
    name: Option<&str>,
) -> Result<(Vec<Pick>, Option<String>), String> {
    let asked = name.map(str::trim).filter(|s| !s.is_empty());
    if let Some((id, m)) = asked.and_then(|n| model_named(c, n)) {
        if is_recipe(m) {
            return Ok((vec![Pick::Comfy(plan(c, id)?)], None));
        }
        if let Some(d) = direct(c, id) {
            return Ok((vec![Pick::Direct(d)], None));
        }
        return Err(format!(
            "{id} is not an image recipe (it has no needs) or a model an image engine serves"
        ));
    }
    let first = default_model(c).ok_or("no image recipe is configured")?;
    let mut ids: Vec<&String> = vec![first];
    ids.extend(default_recipe(c));
    ids.extend(
        c.models
            .iter()
            .filter(|(_, m)| is_direct(c, m))
            .map(|(k, _)| k),
    );
    let mut picks: Vec<Pick> = Vec::new();
    let mut first_err = None;
    for id in ids {
        if picks.iter().any(|p| p.model() == id.as_str()) {
            continue;
        }
        if let Some(d) = direct(c, id) {
            picks.push(Pick::Direct(d));
            continue;
        }
        match plan(c, id) {
            Ok(p) => picks.push(Pick::Comfy(p)),
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    if picks.is_empty() {
        return Err(first_err.unwrap_or_else(|| "no image recipe is configured".into()));
    }
    Ok((picks, Some(asked.unwrap_or("(default)").to_string())))
}

/// The default recipe: `recipe.default = true`, else `qwen-image`, else the first recipe.
pub fn default_recipe(c: &ControlConfig) -> Option<&String> {
    c.models
        .iter()
        .find(|(_, m)| is_recipe(m) && m.recipe.as_ref().is_some_and(|r| r.default))
        .or_else(|| {
            c.models
                .get_key_value("qwen-image")
                .filter(|(_, m)| is_recipe(m))
        })
        .or_else(|| c.models.iter().find(|(_, m)| is_recipe(m)))
        .map(|(k, _)| k)
}

/// The recipe a client's name means, and the name it was redirected from (unknown names).
pub fn resolve(c: &ControlConfig, name: Option<&str>) -> Result<(Plan, Option<String>), String> {
    let asked = name.map(str::trim).filter(|s| !s.is_empty());
    let (id, redirected) = match asked.and_then(|n| model_named(c, n)) {
        Some((id, m)) if is_recipe(m) => (id.clone(), None),
        Some((id, _)) => return Err(format!("{id} is not an image recipe (it has no needs)")),
        None => (
            default_recipe(c)
                .ok_or("no image recipe is configured")?
                .clone(),
            Some(asked.unwrap_or("(default)").to_string()),
        ),
    };
    plan(c, &id).map(|p| (p, redirected))
}

pub fn plan(c: &ControlConfig, id: &str) -> Result<Plan, String> {
    let m = c.models.get(id).ok_or_else(|| format!("no model {id}"))?;
    let r = m.recipe.clone().unwrap_or_default();
    let family = r.workflow.clone().unwrap_or_else(|| {
        match m.arch.as_deref() {
            Some("qwen-image") | None => "qwen21",
            Some(other) => other,
        }
        .to_string()
    });
    if family != "qwen21" {
        return Err(format!(
            "{id}: workflow {family} is not one the router builds"
        ));
    }
    let by_role = |role: &str| -> Option<String> {
        m.needs.iter().find_map(|n| {
            let cm = c.models.get(n)?;
            (cm.role.as_deref() == Some(role)).then(|| file_of(cm))?
        })
    };
    let unet = by_role("diffusion").ok_or_else(|| format!("{id} needs a diffusion model"))?;
    let clip = by_role("text_encoder").ok_or_else(|| format!("{id} needs a text encoder"))?;
    let vae = by_role("vae").ok_or_else(|| format!("{id} needs a VAE"))?;
    let lora = by_role("lora");
    let mut files = vec![unet.clone(), clip.clone(), vae.clone()];
    files.extend(lora.clone());
    Ok(Plan {
        model: id.to_string(),
        unet,
        clip,
        vae,
        lora,
        sigmas: r.sigmas.unwrap_or_else(|| QWEN21_SIGMAS.into()),
        cfg: r.cfg.unwrap_or(1.0),
        edits: r.edits.unwrap_or(true),
        files,
        needs: m.needs.clone(),
    })
}

/// The file a component loads: its ComfyUI artifact's (any artifact's when none says comfyui).
fn file_of(m: &Model) -> Option<String> {
    m.artifacts
        .get("comfyui")
        .or_else(|| m.artifacts.values().next())
        .map(|a| a.file.clone())
        .filter(|f| !f.is_empty())
}

/// The 1 MP bucket with the nearest aspect ratio to `WxH` (square when unreadable).
pub fn bucket(size: Option<&str>) -> (u32, u32) {
    let ar = size
        .and_then(|s| {
            let (w, h) = s
                .to_ascii_lowercase()
                .split_once('x')
                .map(|(a, b)| (a.trim().parse::<f64>().ok(), b.trim().parse::<f64>().ok()))?;
            Some(w? / h?)
        })
        .filter(|a| a.is_finite() && *a > 0.0)
        .unwrap_or(1.0);
    *BUCKETS
        .iter()
        .min_by(|a, b| {
            let d = |x: &(u32, u32)| ((x.0 as f64 / x.1 as f64) / ar).ln().abs();
            d(a).total_cmp(&d(b))
        })
        .expect("buckets")
}

fn unet_loader(file: &str) -> Value {
    if file.ends_with(".gguf") {
        json!({"class_type": "UnetLoaderGGUF", "inputs": {"unet_name": file}})
    } else {
        json!({"class_type": "UNETLoader", "inputs": {"unet_name": file, "weight_dtype": "default"}})
    }
}

fn common(p: &Plan, enc: Value, latent: Value, seed: u64, prefix: &str) -> Value {
    let mut wf = json!({
        "1": unet_loader(&p.unet),
        "2": {"class_type": "CLIPLoader",
              "inputs": {"clip_name": p.clip, "type": "qwen_image", "device": "default"}},
        "3": {"class_type": "VAELoader", "inputs": {"vae_name": p.vae}},
        "4": {"class_type": "TextEncodeQwenImage21", "inputs": enc},
        "6": {"class_type": "CFGGuider",
              "inputs": {"model": ["1", 0], "positive": ["4", 0], "negative": ["4", 1], "cfg": p.cfg}},
        "7": {"class_type": "KSamplerSelect", "inputs": {"sampler_name": "euler"}},
        "8": {"class_type": "ManualSigmas", "inputs": {"sigmas": p.sigmas}},
        "9": {"class_type": "RandomNoise", "inputs": {"noise_seed": seed}},
        "10": {"class_type": "SamplerCustomAdvanced",
               "inputs": {"noise": ["9", 0], "guider": ["6", 0], "sampler": ["7", 0],
                          "sigmas": ["8", 0], "latent_image": latent}},
        "11": {"class_type": "VAEDecode", "inputs": {"samples": ["10", 0], "vae": ["3", 0]}},
        "12": {"class_type": "SaveImage", "inputs": {"images": ["11", 0], "filename_prefix": prefix}},
    });
    if let Some(l) = &p.lora {
        wf["13"] = json!({"class_type": "LoraLoaderModelOnly",
                          "inputs": {"model": ["1", 0], "lora_name": l, "strength_model": 1.0}});
        wf["6"]["inputs"]["model"] = json!(["13", 0]);
    }
    wf
}

/// Text to image (the shim's workflow, node for node).
pub fn workflow(p: &Plan, prompt: &str, w: u32, h: u32, seed: u64) -> Value {
    let enc =
        json!({"clip": ["2", 0], "prompt": prompt, "negative_prompt": "", "resolution": 1024});
    let mut wf = common(p, enc, json!(["5", 0]), seed, "abhoth-image");
    wf["5"] = json!({"class_type": "EmptyLatentImage",
                     "inputs": {"width": w, "height": h, "batch_size": 1}});
    wf
}

/// An edit: the uploaded images as references; the latent comes from the encoder at the first
/// image's ~1 MP size.
pub fn edit_workflow(p: &Plan, prompt: &str, names: &[String], seed: u64) -> Value {
    let mut enc = json!({"clip": ["2", 0], "prompt": prompt, "negative_prompt": "",
                         "vae": ["3", 0], "resolution": 1024});
    for i in 1..=names.len() {
        enc[format!("images.image_{i}")] = json!([format!("2{i}"), 0]);
    }
    let mut wf = common(p, enc, json!(["4", 2]), seed, "abhoth-edit");
    for (i, n) in names.iter().enumerate() {
        wf[format!("2{}", i + 1)] = json!({"class_type": "LoadImage", "inputs": {"image": n}});
    }
    wf
}

fn seed() -> u64 {
    let mut b = [0u8; 4];
    let _ = getrandom::fill(&mut b);
    (u32::from_le_bytes(b) >> 1) as u64
}

// ── placement: who has the files, who is idle ────────────────────────────────────────────────

/// The shim's backend names: `@truenas` was DeepThought's ComfyUI.
pub(super) fn pin_server(c: &ControlConfig, pin: &str) -> String {
    if c.servers.contains_key(pin) {
        return pin.to_string();
    }
    match pin {
        "truenas" => c
            .servers
            .iter()
            .find(|(_, s)| s.exec != crate::control::schema::ExecKind::Bridge)
            .map(|(k, _)| k.clone())
            .unwrap_or_else(|| pin.to_string()),
        other => other.to_string(),
    }
}

/// Does `t` have every file `p` loads? Its last probe says; with none, the components' `servers`.
pub fn has_files(c: &ControlConfig, t: &Target, p: &Plan) -> bool {
    has_all(c, t, &p.files, &p.needs)
}

/// Does `t` have every one of `files`? Its last probe says; with none, the `needs` models'
/// `servers`.
pub fn has_all(c: &ControlConfig, t: &Target, files: &[String], needs: &[String]) -> bool {
    match caps::files_on(&t.engine, &t.server) {
        Some(folders) => files.iter().all(|f| {
            folders
                .values()
                .flatten()
                .any(|x| x == f || x.rsplit(['/', '\\']).next() == Some(f.as_str()))
        }),
        None => needs
            .iter()
            .all(|n| c.models.get(n).is_none_or(|m| m.on_server(&t.server))),
    }
}

pub fn targets(
    c: &ControlConfig,
    p: &Plan,
    pin: Option<&str>,
    bridge_priority: &dyn Fn(&str) -> Option<i32>,
) -> Vec<Target> {
    let server = pin.map(|s| pin_server(c, s));
    place::candidates(
        c,
        &Want {
            kinds: &[ModelKind::Image],
            apis: &[MediaApi::Comfyui],
            model: Some(&p.model),
            server: server.as_deref(),
        },
        bridge_priority,
    )
    .into_iter()
    .filter(|t| has_files(c, t, p))
    .collect()
}

/// The OpenAI-compatible image engines that serve the direct model `d`.
pub fn direct_targets(
    c: &ControlConfig,
    d: &Direct,
    pin: Option<&str>,
    bridge_priority: &dyn Fn(&str) -> Option<i32>,
) -> Vec<Target> {
    let server = pin.map(|s| pin_server(c, s));
    place::candidates(
        c,
        &Want {
            kinds: &[ModelKind::Image],
            apis: &[MediaApi::OpenaiImages],
            model: Some(&d.model),
            server: server.as_deref(),
        },
        bridge_priority,
    )
}

fn claimed() -> &'static Mutex<HashSet<String>> {
    static C: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// One render's hold on a ComfyUI.
pub struct Claim(String);
impl Drop for Claim {
    fn drop(&mut self) {
        claimed().lock().unwrap().remove(&self.0);
    }
}

fn turn() -> &'static tokio::sync::Mutex<()> {
    static T: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    T.get_or_init(Default::default)
}

/// The direct engines' own arrival order (a request waiting for a busy Jeveration does not
/// hold up ComfyUI's).
fn direct_turn() -> &'static tokio::sync::Mutex<()> {
    static T: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    T.get_or_init(Default::default)
}

/// Wait (in arrival order) for a direct engine not yet tried and not rendering for this
/// router; claim it. The warm ones first, a preferred one (`x-abhoth-prefer`) before those.
async fn acquire_direct(
    ts: &[Target],
    tried: &[String],
    deadline: Instant,
) -> Result<(Target, Claim), String> {
    let _turn = direct_turn().lock().await;
    loop {
        let left: Vec<&Target> = ts.iter().filter(|t| !tried.contains(&t.key())).collect();
        if left.is_empty() {
            return Err("no image engine left to try".into());
        }
        let warm: Vec<&Target> = left
            .iter()
            .copied()
            .filter(|t| !place::is_cooled(t))
            .collect();
        let mut pool = if warm.is_empty() { left } else { warm };
        pool.sort_by_key(|t| !super::prefer::is_preferred(t));
        for t in pool {
            let k = t.slot();
            let mut g = claimed().lock().unwrap();
            if !g.contains(&k) {
                g.insert(k.clone());
                return Ok((t.clone(), Claim(k)));
            }
        }
        if Instant::now() > deadline {
            return Err("timed out waiting for a free image engine".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The engine key an `openai-images` engine wants (`key = "secret:…"`), as a Bearer header.
fn engine_auth(c: &ControlConfig, engine: &str) -> Option<HeaderValue> {
    let r = c.engines.get(engine)?.key.as_deref()?;
    let k = crate::control_api::resolve_secret(c, r)?;
    let k = String::from_utf8(k).ok()?;
    let k = k.trim();
    if k.is_empty() {
        return None;
    }
    let mut v = HeaderValue::from_str(&format!("Bearer {k}")).ok()?;
    v.set_sensitive(true);
    Some(v)
}

/// The engine's answer as the router gives it: its `data` (b64_json images, `n` of them when
/// asked), with the router's model name and the server, like a ComfyUI render's.
pub fn direct_answer(model: &str, server: &str, body: &[u8]) -> Result<Value, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("not JSON: {e}"))?;
    let data = v
        .get("data")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or("no images in the answer")?;
    let mut out = json!({"created": v.get("created").cloned()
                             .unwrap_or_else(|| json!(chrono::Utc::now().timestamp())),
                         "backend": server, "model": model, "data": data});
    for k in ["size", "note"] {
        if let Some(x) = v.get(k) {
            out[k] = x.clone();
        }
    }
    Ok(out)
}

/// One request on a direct model: to each of its engines in turn until one renders it.
/// `Err` is (status, why, the failed attempts) when none did.
async fn run_direct(
    cx: &super::Cx<'_>,
    d: &Direct,
    ts: &[Target],
    path: &str,
    content_type: &str,
    raw: &Bytes,
    deadline: Instant,
) -> Result<Tried, (u16, String, Vec<String>)> {
    let mut tried: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    let mut all_job = true;
    loop {
        let (t, claim) = match acquire_direct(ts, &tried, deadline).await {
            Ok(x) => x,
            Err(e) => {
                let status = if !failed.is_empty() && all_job {
                    500
                } else {
                    503
                };
                let msg = if failed.is_empty() {
                    format!("{}: {e}", d.model)
                } else {
                    format!("{} failed ({})", d.model, failed.join("; "))
                };
                return Err((status, msg, failed));
            }
        };
        let mut h = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(content_type) {
            h.insert("content-type", v);
        }
        if let Some(v) = engine_auth(cx.c, &t.engine) {
            h.insert("authorization", v);
        }
        let p = Prepared {
            method: "POST".into(),
            path_q: path.to_string(),
            headers: h,
            body: raw.clone(),
        };
        let started = Instant::now();
        let out = match send::send(cx.http, cx.hub, cx.c, &t, p, Patience(DIRECT_TIMEOUT)).await {
            send::Sent::Retry(why, _) => Err(Fail::Down(why)),
            send::Sent::Answer(r) => {
                let status = r.status().as_u16();
                match tokio::time::timeout(
                    DIRECT_TIMEOUT,
                    axum::body::to_bytes(r.into_body(), 256 << 20),
                )
                .await
                {
                    Err(_) => Err(Fail::Down(format!("{}: the answer stalled", t.key()))),
                    Ok(Err(e)) => Err(Fail::Down(format!("{}: {e}", t.key()))),
                    // the engine refused the router (its key, or no such route): another one
                    Ok(Ok(b)) if matches!(status, 401 | 403 | 404) => Err(Fail::Down(format!(
                        "answered {status}: {}",
                        send::reason_in(&b).unwrap_or_default()
                    ))),
                    // the client's mistake (an unreadable image, n too large): theirs to see
                    Ok(Ok(b)) if (400..500).contains(&status) => {
                        let mut r = crate::proxy::json_response(
                            status,
                            &serde_json::from_slice::<Value>(&b).unwrap_or_else(|_| {
                                json!({"error": {"message": String::from_utf8_lossy(&b),
                                                 "type": "media_error"}})
                            }),
                        );
                        send::mark(&mut r, &t);
                        return Ok(Tried {
                            response: r,
                            target: Some(t),
                            failed,
                        });
                    }
                    Ok(Ok(b)) if status != 200 => Err(Fail::Job(format!(
                        "answered {status}: {}",
                        send::reason_in(&b).unwrap_or_default()
                    ))),
                    Ok(Ok(b)) => direct_answer(&d.model, &t.server, &b).map_err(Fail::Job),
                }
            }
        };
        drop(claim);
        match out {
            Ok(v) => {
                tracing::info!(
                    "media: images: {} on {} in {:.1} s",
                    d.model,
                    t.key(),
                    started.elapsed().as_secs_f64()
                );
                crate::metrics::media_time(&d.model, started.elapsed().as_secs_f64());
                let mut r = crate::proxy::json_response(200, &v);
                send::mark(&mut r, &t);
                return Ok(Tried {
                    response: r,
                    target: Some(t),
                    failed,
                });
            }
            Err(Fail::Down(e)) => {
                place::cool(&t);
                all_job = false;
                failed.push(format!("{}: down: {e}", t.key()));
            }
            Err(Fail::Job(e)) => failed.push(format!("{}: job failed: {e}", t.key())),
        }
        tracing::info!("media: images: {}; trying another", failed.last().unwrap());
        tried.push(t.key());
    }
}

/// `(running, pending)` from ComfyUI's `/queue`.
async fn queue_len(cx: &super::Cx<'_>, t: &Target) -> Result<usize, String> {
    let (status, b) = call(
        cx,
        t,
        "GET",
        "/queue",
        None,
        Bytes::new(),
        Duration::from_secs(5),
    )
    .await?;
    if status != 200 {
        return Err(format!("{} /queue answered {status}", t.key()));
    }
    let v: Value = serde_json::from_slice(&b).map_err(|e| format!("{} /queue: {e}", t.key()))?;
    let n = |k: &str| v.get(k).and_then(Value::as_array).map_or(0, Vec::len);
    Ok(n("queue_running") + n("queue_pending"))
}

/// Wait (in arrival order) for an idle target not yet tried; claim it.
pub(super) async fn acquire(
    cx: &super::Cx<'_>,
    ts: &[Target],
    tried: &[String],
    deadline: Instant,
) -> Result<(Target, Claim), String> {
    let _turn = turn().lock().await;
    loop {
        let left: Vec<&Target> = ts.iter().filter(|t| !tried.contains(&t.key())).collect();
        if left.is_empty() {
            return Err("no ComfyUI left to try".into());
        }
        // cooled ones only when nothing else is left
        let warm: Vec<&Target> = left
            .iter()
            .copied()
            .filter(|t| !place::is_cooled(t))
            .collect();
        let pool = if warm.is_empty() { left } else { warm };
        // a preferred ComfyUI (x-abhoth-prefer) is waited for while it answers; once it fails
        // (and cools) the others are tried as usual
        let preferred: Vec<&Target> = pool
            .iter()
            .copied()
            .filter(|t| super::prefer::is_preferred(t))
            .collect();
        let pool = if preferred.is_empty() {
            pool
        } else {
            preferred
        };
        let mut reachable = 0;
        for t in pool {
            let k = t.slot();
            if claimed().lock().unwrap().contains(&k) {
                reachable += 1;
                continue;
            }
            match queue_len(cx, t).await {
                Ok(0) => {
                    claimed().lock().unwrap().insert(k.clone());
                    return Ok((t.clone(), Claim(k)));
                }
                Ok(_) => reachable += 1,
                Err(e) => {
                    tracing::info!("media: images: {e}");
                    place::cool(t);
                }
            }
        }
        if reachable == 0 && ts.iter().all(place::is_cooled) {
            return Err("no ComfyUI is answering".into());
        }
        if Instant::now() > deadline {
            return Err("timed out waiting for a free ComfyUI".into());
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Ask a ComfyUI to unload its models and free the card (`POST /free`): a video model is
/// loaded for its job only, so the card's other engines (images, speech) get the memory back.
/// Best effort: a ComfyUI that does not answer keeps what it has.
pub(super) async fn free(cx: &super::Cx<'_>, t: &Target) {
    let body = Bytes::from_static(br#"{"unload_models": true, "free_memory": true}"#);
    match call(
        cx,
        t,
        "POST",
        "/free",
        Some("application/json"),
        body,
        Duration::from_secs(15),
    )
    .await
    {
        Ok((s, _)) if s < 300 => tracing::info!("media: freed {} after its job", t.key()),
        Ok((s, _)) => tracing::info!("media: {} did not free its models ({s})", t.key()),
        Err(e) => tracing::info!("media: {} did not free its models: {e}", t.key()),
    }
}

/// One call to a ComfyUI: `(status, body)`, or why it could not be reached.
async fn call(
    cx: &super::Cx<'_>,
    t: &Target,
    method: &str,
    path_q: &str,
    content_type: Option<&str>,
    body: Bytes,
    patience: Duration,
) -> Result<(u16, Bytes), String> {
    let mut h = HeaderMap::new();
    if let Some(ct) = content_type
        && let Ok(v) = HeaderValue::from_str(ct)
    {
        h.insert("content-type", v);
    }
    let p = Prepared {
        method: method.into(),
        path_q: path_q.into(),
        headers: h,
        body,
    };
    let r = match send::send(cx.http, cx.hub, cx.c, t, p, Patience(patience)).await {
        send::Sent::Answer(r) => r,
        send::Sent::Retry(_, Some(r)) if r.status().as_u16() < 500 => r,
        send::Sent::Retry(why, _) => return Err(why),
    };
    let status = r.status().as_u16();
    let b = tokio::time::timeout(patience, axum::body::to_bytes(r.into_body(), 256 << 20))
        .await
        .map_err(|_| format!("{} {path_q}: the answer stalled", t.key()))?
        .map_err(|e| format!("{} {path_q}: {e}", t.key()))?;
    Ok((status, b))
}

#[derive(Debug)]
pub(super) enum Fail {
    /// Not reachable, hung, lost: cool it.
    Down(String),
    /// It answered, but the job failed (an execution error, a refused workflow).
    Job(String),
}

fn upload_body(data: &[u8], filename: &str, boundary: &str) -> Vec<u8> {
    let mut b = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"{filename}\"\r\nContent-Type: image/png\r\n\r\n"
    )
    .into_bytes();
    b.extend_from_slice(data);
    b.extend_from_slice(
        format!("\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"overwrite\"\r\n\r\ntrue\r\n--{boundary}--\r\n").as_bytes(),
    );
    b
}

async fn render(
    cx: &super::Cx<'_>,
    t: &Target,
    p: &Plan,
    prompt: &str,
    size: (u32, u32),
    edit: &[Bytes],
) -> Result<Bytes, Fail> {
    let s = seed();
    let wf = if edit.is_empty() {
        workflow(p, prompt, size.0, size.1, s)
    } else {
        let tag = seed();
        let boundary = format!("----abhoth{tag}");
        let mut names = Vec::new();
        for (i, d) in edit.iter().enumerate() {
            let body = upload_body(d, &format!("abhoth-edit-{tag}-{}.png", i + 1), &boundary);
            let (status, b) = call(
                cx,
                t,
                "POST",
                "/upload/image",
                Some(&format!("multipart/form-data; boundary={boundary}")),
                Bytes::from(body),
                Duration::from_secs(60),
            )
            .await
            .map_err(Fail::Down)?;
            if status != 200 {
                return Err(Fail::Job(format!("image upload refused ({status})")));
            }
            let v: Value = serde_json::from_slice(&b).unwrap_or_default();
            let name = v["name"]
                .as_str()
                .ok_or_else(|| Fail::Job("the upload named no file".into()))?;
            names.push(match v["subfolder"].as_str().filter(|s| !s.is_empty()) {
                Some(sub) => format!("{sub}/{name}"),
                None => name.to_string(),
            });
        }
        edit_workflow(p, prompt, &names, s)
    };
    run_prompt(cx, t, wf, JOB_TIMEOUT, &["images"]).await
}

/// Queue `wf` on `t`, wait for it (up to `timeout`), and fetch its first output file under one
/// of `keys` (`images`; a video's `SaveVideo` answers under `images` too, VHS under `gifs`).
pub(super) async fn run_prompt(
    cx: &super::Cx<'_>,
    t: &Target,
    wf: Value,
    timeout: Duration,
    keys: &[&str],
) -> Result<Bytes, Fail> {
    let body = json!({"prompt": wf, "client_id": "abhoth-router"}).to_string();
    let (status, b) = call(
        cx,
        t,
        "POST",
        "/prompt",
        Some("application/json"),
        Bytes::from(body),
        Duration::from_secs(30),
    )
    .await
    .map_err(Fail::Down)?;
    let detail = || String::from_utf8_lossy(&b[..b.len().min(400)]).to_string();
    if status >= 500 {
        return Err(Fail::Down(format!(
            "submit answered {status}: {}",
            detail()
        )));
    }
    if status != 200 {
        return Err(Fail::Job(format!(
            "workflow refused ({status}): {}",
            detail()
        )));
    }
    let v: Value = serde_json::from_slice(&b).unwrap_or_default();
    let Some(pid) = v["prompt_id"].as_str().map(str::to_string) else {
        return Err(Fail::Job("no prompt_id in ComfyUI's answer".into()));
    };
    super::comfy::remember_prompt(&pid, t);
    let end = Instant::now() + timeout;
    let mut fails = 0;
    while Instant::now() < end {
        tokio::time::sleep(POLL).await;
        let (status, b) = match call(
            cx,
            t,
            "GET",
            &format!("/history/{pid}"),
            None,
            Bytes::new(),
            Duration::from_secs(10),
        )
        .await
        {
            Ok(x) if x.0 == 200 => {
                fails = 0;
                x
            }
            Ok(x) => x,
            Err(e) => {
                fails += 1;
                if fails >= POLL_FAILS {
                    return Err(Fail::Down(format!(
                        "lost the connection while rendering: {e}"
                    )));
                }
                continue;
            }
        };
        if status != 200 {
            continue;
        }
        let h: Value = serde_json::from_slice(&b).unwrap_or_default();
        let Some(job) = h.get(&pid) else { continue };
        if job["status"]["status_str"] == "error" {
            let mut msg = "execution error".to_string();
            for m in job["status"]["messages"].as_array().into_iter().flatten() {
                if m[0] == "execution_error" {
                    msg = format!(
                        "{}: {}",
                        m[1]["exception_type"].as_str().unwrap_or("error"),
                        m[1]["exception_message"]
                            .as_str()
                            .unwrap_or_default()
                            .chars()
                            .take(300)
                            .collect::<String>()
                    );
                }
            }
            return Err(Fail::Job(msg));
        }
        let img = job["outputs"]
            .as_object()
            .into_iter()
            .flat_map(|o| o.values())
            .find_map(|o| {
                keys.iter()
                    .find_map(|k| o[*k].as_array().and_then(|a| a.first()).cloned())
            });
        if let Some(img) = img {
            let q = format!(
                "/view?filename={}&subfolder={}&type={}",
                super::speech::encode(img["filename"].as_str().unwrap_or_default()),
                super::speech::encode(img["subfolder"].as_str().unwrap_or_default()),
                super::speech::encode(img["type"].as_str().unwrap_or("output")),
            );
            let (status, png) = call(
                cx,
                t,
                "GET",
                &q,
                None,
                Bytes::new(),
                Duration::from_secs(60),
            )
            .await
            .map_err(|e| Fail::Down(format!("could not fetch the image: {e}")))?;
            if status != 200 {
                return Err(Fail::Down(format!("/view answered {status}")));
            }
            return Ok(png);
        }
    }
    // give up: drop it so it does not hold the ComfyUI
    let _ = call(
        cx,
        t,
        "POST",
        "/queue",
        Some("application/json"),
        Bytes::from(json!({"delete": [pid]}).to_string()),
        Duration::from_secs(3),
    )
    .await;
    let _ = call(
        cx,
        t,
        "POST",
        "/interrupt",
        Some("application/json"),
        Bytes::from(json!({"prompt_id": pid}).to_string()),
        Duration::from_secs(3),
    )
    .await;
    Err(Fail::Down(format!(
        "the render took longer than {} s",
        timeout.as_secs()
    )))
}

/// What a client asked for.
#[derive(Debug, Default)]
pub struct Ask {
    pub prompt: String,
    pub model: Option<String>,
    pub size: Option<String>,
    pub images: Vec<Bytes>,
}

fn fail(status: u16, msg: &str) -> Tried {
    Tried {
        response: super::error(status, msg),
        target: None,
        failed: vec![],
    }
}

/// Parse a generation's JSON body.
pub fn parse_generation(raw: &[u8]) -> Result<Ask, String> {
    let v: Value =
        serde_json::from_slice(raw).map_err(|e| format!("the body must be JSON: {e}"))?;
    let s = |k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    Ok(Ask {
        prompt: s("prompt").ok_or("prompt required")?,
        model: s("model"),
        size: s("size"),
        images: vec![],
    })
}

/// Parse an edit: multipart (`image`, `image[]`; `prompt`, `model`) or JSON with base64 or
/// `data:` images (no URLs: the router fetches nothing for a client).
pub fn parse_edit(content_type: &str, raw: &Bytes) -> Result<Ask, String> {
    let mut a = Ask::default();
    if content_type.to_ascii_lowercase().starts_with("multipart/") {
        for p in super::multipart::parse(content_type, raw)? {
            match p.name.as_str() {
                "image" | "image[]" | "images" | "images[]" if !p.data.is_empty() => {
                    a.images.push(p.data)
                }
                "prompt" if p.filename.is_none() => a.prompt = p.text(),
                "model" if p.filename.is_none() => {
                    a.model = Some(p.text()).filter(|s| !s.is_empty())
                }
                "size" if p.filename.is_none() => a.size = Some(p.text()),
                _ => {}
            }
        }
    } else {
        let v: Value = serde_json::from_slice(raw)
            .map_err(|e| format!("the body must be multipart or JSON: {e}"))?;
        let refs = match v.get("image").or_else(|| v.get("images")) {
            Some(Value::Array(a)) => a.clone(),
            Some(x) => vec![x.clone()],
            None => vec![],
        };
        for r in refs {
            let s = match &r {
                Value::String(s) => s.clone(),
                Value::Object(o) => o
                    .get("b64_json")
                    .or_else(|| o.get("image_url"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                _ => String::new(),
            };
            if s.starts_with("http") {
                return Err(
                    "image URLs are not fetched: send the image as base64 or multipart".into(),
                );
            }
            let b64 = s.split_once("base64,").map_or(s.as_str(), |(_, b)| b);
            let d = crate::control::ssh::b64_decode(b64.trim())
                .ok_or("an image is not valid base64")?;
            a.images.push(Bytes::from(d));
        }
        a.prompt = v["prompt"].as_str().unwrap_or_default().trim().to_string();
        a.model = v["model"].as_str().map(str::to_string);
    }
    if a.prompt.is_empty() {
        return Err("prompt required".into());
    }
    if a.images.is_empty() {
        return Err("image required (multipart field 'image')".into());
    }
    a.images.truncate(EDIT_MAX_IMAGES);
    Ok(a)
}

/// Does this router render `/v1/images` itself: a recipe and a ComfyUI to run it, or a direct
/// model (one an OpenAI-compatible image engine serves)? Else `/v1/images` goes to the old
/// image API shim as it is.
pub fn handles(c: &ControlConfig) -> bool {
    let comfy = default_recipe(c).is_some_and(|id| plan(c, id).is_ok())
        && c.engines
            .keys()
            .any(|e| place::api_of(c, e) == Some(MediaApi::Comfyui));
    comfy || c.models.values().any(|m| is_direct(c, m))
}

pub async fn run(cx: &super::Cx<'_>, path: &str, content_type: &str, raw: &Bytes) -> Tried {
    let edit = path.ends_with("/edits");
    let a = match if edit {
        parse_edit(content_type, raw)
    } else {
        parse_generation(raw)
    } {
        Ok(a) => a,
        Err(e) => return fail(400, &e),
    };
    let (name, pin) = match a.model.as_deref() {
        Some(m) => {
            let (n, p) = place::split_pin(m);
            (Some(n.to_string()), p.map(str::to_string))
        }
        None => (None, None),
    };
    // `auto` (or `auto@server`) is the default recipe, as is a name the router does not have
    let name = match name {
        Some(n) if super::automodel::is_auto(&n) => {
            super::automodel::note(&n);
            None
        }
        n => n,
    };
    let (picks, redirected) = match choose(cx.c, name.as_deref()) {
        Ok(x) => x,
        Err(e) => return fail(400, &e),
    };
    if let (Some(r), Some(n)) = (&redirected, &name) {
        if let Some(pin) = &pin {
            return fail(
                400,
                &format!(
                    "unknown image model '{n}': a pinned '{n}@{pin}' must name a model the                      router has (use 'auto@{pin}' to let it pick)"
                ),
            );
        }
        tracing::info!("media: images: model {r} -> {} (auto)", picks[0].model());
        super::automodel::note(r);
    }
    let first = picks[0].model().to_string();
    let picks: Vec<Pick> = picks.into_iter().filter(|p| !edit || p.edits()).collect();
    if picks.is_empty() {
        return fail(400, &format!("{first} does not do edits"));
    }
    if let Some(pin) = &pin
        && !cx.c.servers.contains_key(&pin_server(cx.c, pin))
    {
        return fail(400, &format!("unknown server '{pin}'"));
    }
    let bp = cx.bridge_priority();
    let mut stages: Vec<(Pick, Vec<Target>)> = picks
        .into_iter()
        .map(|p| {
            let ts = match &p {
                Pick::Comfy(plan) => targets(cx.c, plan, pin.as_deref(), &bp),
                Pick::Direct(d) => direct_targets(cx.c, d, pin.as_deref(), &bp),
            };
            (p, ts)
        })
        .collect();
    // a client that prefers an engine (x-abhoth-prefer) gets the model it serves first
    if redirected.is_some() {
        stages.sort_by_key(|(_, ts)| !ts.iter().any(super::prefer::is_preferred));
    }
    let deadline = Instant::now() + WAIT_TIMEOUT;
    let mut failed: Vec<String> = Vec::new();
    let mut last: Option<(u16, String)> = None;
    let many = stages.len() > 1;
    for (pick, ts) in &stages {
        let out = if ts.is_empty() {
            Err(match pick {
                Pick::Comfy(p) => (
                    503,
                    format!(
                        "no ComfyUI here has every file {} needs ({})",
                        p.model,
                        p.files.join(", ")
                    ),
                    vec![],
                ),
                Pick::Direct(d) => (
                    503,
                    format!("no image engine here serves {}", d.model),
                    vec![],
                ),
            })
        } else {
            match pick {
                Pick::Comfy(p) => run_comfy(cx, p, &a, ts, edit, deadline).await,
                Pick::Direct(d) => run_direct(cx, d, ts, path, content_type, raw, deadline).await,
            }
        };
        match out {
            Ok(mut t) => {
                failed.append(&mut t.failed);
                t.failed = failed;
                return t;
            }
            Err((status, msg, mut f)) => {
                if many {
                    tracing::info!(
                        "media: images: {}: {msg}; trying the next model",
                        pick.model()
                    );
                    if f.is_empty() {
                        f.push(format!("{}: {msg}", pick.model()));
                    }
                }
                failed.append(&mut f);
                last = Some(match last {
                    Some((s, m)) => (s.min(status), format!("{m}; {msg}")),
                    None => (status, msg),
                });
            }
        }
    }
    let (status, msg) = last.unwrap_or((503, "no image backend available".into()));
    Tried {
        response: super::error(status, &msg),
        target: None,
        failed,
    }
}

/// One request on a ComfyUI recipe: wait for an idle ComfyUI with its files, render, and try
/// each other one when it fails. `Err` is (status, why, the failed attempts) when none did.
async fn run_comfy(
    cx: &super::Cx<'_>,
    p: &Plan,
    a: &Ask,
    ts: &[Target],
    edit: bool,
    deadline: Instant,
) -> Result<Tried, (u16, String, Vec<String>)> {
    let size = if edit {
        (0, 0)
    } else {
        bucket(a.size.as_deref())
    };
    let mut tried: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    let mut all_job = true;
    loop {
        let (t, claim) = match acquire(cx, ts, &tried, deadline).await {
            Ok(x) => x,
            Err(e) => {
                let msg = if failed.is_empty() {
                    format!("no image backend available: {e}")
                } else {
                    format!("image generation failed ({})", failed.join("; "))
                };
                let status = if !failed.is_empty() && all_job {
                    500
                } else {
                    503
                };
                return Err((status, msg, failed));
            }
        };
        let started = Instant::now();
        let out = render(cx, &t, p, &a.prompt, size, &a.images).await;
        drop(claim);
        match out {
            Ok(png) => {
                tracing::info!(
                    "media: images: {} {}x{} on {} in {:.1} s",
                    p.model,
                    size.0,
                    size.1,
                    t.key(),
                    started.elapsed().as_secs_f64()
                );
                crate::metrics::media_time(&p.model, started.elapsed().as_secs_f64());
                let mut r = crate::proxy::json_response(
                    200,
                    &json!({"created": chrono::Utc::now().timestamp(), "backend": t.server,
                            "model": p.model,
                            "data": [{"b64_json": crate::control::ssh::b64_encode(&png)}]}),
                );
                send::mark(&mut r, &t);
                return Ok(Tried {
                    response: r,
                    target: Some(t),
                    failed,
                });
            }
            Err(Fail::Down(e)) => {
                place::cool(&t);
                all_job = false;
                failed.push(format!("{}: down: {e}", t.key()));
            }
            Err(Fail::Job(e)) => failed.push(format!("{}: job failed: {e}", t.key())),
        }
        tracing::info!("media: images: {}; trying another", failed.last().unwrap());
        tried.push(t.key());
    }
}

/// `GET /compat/image-api/health` in the shim's shape (the pipeline's `images.py` waits on it).
pub async fn health(cx: &super::Cx<'_>) -> Value {
    let mut backends = Vec::new();
    let all = place::candidates(
        cx.c,
        &Want {
            kinds: &[ModelKind::Image],
            apis: &[MediaApi::Comfyui],
            ..Default::default()
        },
        &cx.bridge_priority(),
    );
    for t in &all {
        let q = queue_len(cx, t).await;
        let busy = claimed().lock().unwrap().contains(&t.slot());
        backends.push(json!({"name": t.server, "card": t.card, "engine": t.engine,
                             "healthy": q.is_ok(), "inflight": u8::from(busy),
                             "queue": q.as_ref().ok(), "error": q.err()}));
    }
    let ok = backends.iter().any(|b| b["healthy"] == true);
    json!({"status": if ok { "ok" } else { "down" }, "backends": backends})
}
