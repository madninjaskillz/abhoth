//! `POST /v1/video/generations`: text to video over the ComfyUI engines, by the image route's
//! rules (images.rs): a model name (or alias) is a video recipe (a `kind = "video"` model with
//! `needs` by role and a `recipe` table); `auto`, an unknown name or none gets the default
//! recipe (`x-abhoth-model: auto(<name>)`); `name@server` pins; the `x-abhoth-prefer` hint, the
//! idle-ComfyUI wait and the failover are the image route's; who may call is the media API's.
//!
//! The workflow the router builds is Wan 2.2 TI2V 5B's (`recipe.workflow = "wan22"`, ComfyUI's
//! template node for node: `Wan22ImageToVideoLatent`, `ModelSamplingSD3`, `KSampler`,
//! `CreateVideo`, `SaveVideo` as MP4). With no video recipe, or no ComfyUI that has its files,
//! the answer is a 503 of type `no_video_engine`, which clients show as "add a video engine".
//!
//! Body: `{"prompt", "model"?, "size"? ("832x480"), "seconds"? (default 5), "negative"?}`.
//! Answer: `{"created", "model", "backend", "data": [{"b64_json", "mime_type": "video/mp4"}]}`.

use std::time::{Duration, Instant};

use axum::body::Bytes;
use serde_json::{Value, json};

use super::images::{self, Fail};
use super::place::{self, Target, Want};
use super::send::{self, Tried};
use crate::control::schema::{ControlConfig, MediaApi, Model, ModelKind};

/// The error type a client reads as "this router has no video engine".
pub const NO_ENGINE: &str = "no_video_engine";
const JOB_TIMEOUT: Duration = Duration::from_secs(1800);
const WAIT_TIMEOUT: Duration = Duration::from_secs(3600);
/// Sizes (multiples of 32, Wan's latent grid): landscape, portrait, square.
pub const SIZES: [(u32, u32); 3] = [(832, 480), (480, 832), (640, 640)];
const MAX_SECONDS: f64 = 10.0;
/// Wan 2.2's usual negative prompt (the template's, shortened).
const NEGATIVE: &str = "static, blurry, low quality, jpeg artifacts, worst quality, deformed, \
                        disfigured, extra fingers, watermark, subtitles, text";

/// A video recipe resolved to its files.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub model: String,
    pub unet: String,
    pub clip: String,
    pub vae: String,
    pub steps: u32,
    pub cfg: f64,
    pub shift: f64,
    pub fps: u32,
    /// The default length in frames (4k+1).
    pub frames: u32,
    pub files: Vec<String>,
    pub needs: Vec<String>,
}

fn is_recipe(m: &Model) -> bool {
    m.kind == Some(ModelKind::Video) && m.role.is_none() && !m.needs.is_empty()
}

fn model_named<'c>(c: &'c ControlConfig, name: &str) -> Option<(&'c String, &'c Model)> {
    c.models.iter().find(|(id, m)| {
        m.kind == Some(ModelKind::Video)
            && m.role.is_none()
            && (id.eq_ignore_ascii_case(name)
                || m.aliases.iter().any(|a| a.eq_ignore_ascii_case(name)))
    })
}

/// The default video recipe: `recipe.default = true`, else the first that builds.
pub fn default_recipe(c: &ControlConfig) -> Option<&String> {
    let builds = |id: &String| plan(c, id).is_ok();
    c.models
        .iter()
        .find(|(id, m)| is_recipe(m) && m.recipe.as_ref().is_some_and(|r| r.default) && builds(id))
        .or_else(|| c.models.iter().find(|(id, m)| is_recipe(m) && builds(id)))
        .map(|(k, _)| k)
}

/// Does this router have a video recipe it can build, and a ComfyUI for video? (choices.rs
/// lists the video kind, and so offers `make_video`, only then.)
pub fn handles(c: &ControlConfig) -> bool {
    default_recipe(c).is_some()
        && c.cards.values().any(|card| {
            card.engines.as_ref().is_some_and(|m| {
                m.get(ModelKind::Video.as_str()).is_some_and(|es| {
                    es.iter()
                        .any(|e| place::api_of(c, e) == Some(MediaApi::Comfyui))
                })
            })
        })
}

pub fn plan(c: &ControlConfig, id: &str) -> Result<Plan, String> {
    let m = c.models.get(id).ok_or_else(|| format!("no model {id}"))?;
    let r = m.recipe.clone().unwrap_or_default();
    let family = r
        .workflow
        .clone()
        .or_else(|| m.arch.clone())
        .unwrap_or_else(|| "wan22".into());
    if !matches!(family.as_str(), "wan22" | "wan2.2" | "wan") {
        return Err(format!(
            "{id}: video workflow {family} is not one the router builds (it builds wan22)"
        ));
    }
    let by_role = |role: &str| -> Option<String> {
        m.needs.iter().find_map(|n| {
            let cm = c.models.get(n)?;
            (cm.role.as_deref() == Some(role)).then(|| {
                cm.artifacts
                    .get("comfyui")
                    .or_else(|| cm.artifacts.values().next())
                    .map(|a| a.file.clone())
                    .filter(|f| !f.is_empty())
            })?
        })
    };
    let unet = by_role("diffusion").ok_or_else(|| format!("{id} needs a diffusion model"))?;
    let clip = by_role("text_encoder").ok_or_else(|| format!("{id} needs a text encoder"))?;
    let vae = by_role("vae").ok_or_else(|| format!("{id} needs a VAE"))?;
    let fps = r.fps.unwrap_or(24).clamp(8, 60);
    Ok(Plan {
        model: id.to_string(),
        files: vec![unet.clone(), clip.clone(), vae.clone()],
        unet,
        clip,
        vae,
        steps: r.steps.unwrap_or(20).clamp(1, 100),
        cfg: r.cfg.unwrap_or(5.0),
        shift: r.shift.unwrap_or(8.0),
        fps,
        frames: frames_for(r.frames.map(|f| f as f64 / fps as f64).unwrap_or(5.0), fps),
        needs: m.needs.clone(),
    })
}

/// `seconds` at `fps` as Wan's frame count: the nearest 4k+1, from 1 s to 10 s.
pub fn frames_for(seconds: f64, fps: u32) -> u32 {
    let s = if seconds.is_finite() { seconds } else { 5.0 };
    let n = (s.clamp(1.0, MAX_SECONDS) * fps as f64).round() as u32;
    ((n + 1) / 4) * 4 + 1
}

/// The size with the nearest aspect ratio to `WxH` (landscape when unreadable).
pub fn size(asked: Option<&str>) -> (u32, u32) {
    let ar = asked
        .and_then(|s| {
            let (w, h) = s
                .to_ascii_lowercase()
                .split_once('x')
                .map(|(a, b)| (a.trim().parse::<f64>().ok(), b.trim().parse::<f64>().ok()))?;
            Some(w? / h?)
        })
        .filter(|a| a.is_finite() && *a > 0.0)
        .unwrap_or(832.0 / 480.0);
    *SIZES
        .iter()
        .min_by(|a, b| {
            let d = |x: &(u32, u32)| ((x.0 as f64 / x.1 as f64) / ar).ln().abs();
            d(a).total_cmp(&d(b))
        })
        .expect("sizes")
}

fn unet_loader(file: &str) -> Value {
    if file.ends_with(".gguf") {
        json!({"class_type": "UnetLoaderGGUF", "inputs": {"unet_name": file}})
    } else {
        json!({"class_type": "UNETLoader", "inputs": {"unet_name": file, "weight_dtype": "default"}})
    }
}

/// Wan 2.2 TI2V 5B text to video (ComfyUI's template).
pub fn workflow(
    p: &Plan,
    prompt: &str,
    negative: &str,
    wh: (u32, u32),
    frames: u32,
    seed: u64,
) -> Value {
    json!({
        "1": unet_loader(&p.unet),
        "2": {"class_type": "CLIPLoader",
              "inputs": {"clip_name": p.clip, "type": "wan", "device": "default"}},
        "3": {"class_type": "VAELoader", "inputs": {"vae_name": p.vae}},
        "4": {"class_type": "ModelSamplingSD3", "inputs": {"model": ["1", 0], "shift": p.shift}},
        "5": {"class_type": "CLIPTextEncode", "inputs": {"clip": ["2", 0], "text": prompt}},
        "6": {"class_type": "CLIPTextEncode", "inputs": {"clip": ["2", 0], "text": negative}},
        "7": {"class_type": "Wan22ImageToVideoLatent",
              "inputs": {"vae": ["3", 0], "width": wh.0, "height": wh.1, "length": frames,
                         "batch_size": 1}},
        "8": {"class_type": "KSampler",
              "inputs": {"model": ["4", 0], "positive": ["5", 0], "negative": ["6", 0],
                         "latent_image": ["7", 0], "seed": seed, "steps": p.steps, "cfg": p.cfg,
                         "sampler_name": "uni_pc", "scheduler": "simple", "denoise": 1.0}},
        "9": {"class_type": "VAEDecode", "inputs": {"samples": ["8", 0], "vae": ["3", 0]}},
        "10": {"class_type": "CreateVideo", "inputs": {"images": ["9", 0], "fps": p.fps}},
        "11": {"class_type": "SaveVideo",
               "inputs": {"video": ["10", 0], "filename_prefix": "abhoth-video/video",
                          "format": "mp4", "codec": "h264"}},
    })
}

/// What a client asked for.
#[derive(Debug, Default, PartialEq)]
pub struct Ask {
    pub prompt: String,
    pub model: Option<String>,
    pub size: Option<String>,
    pub seconds: Option<f64>,
    pub negative: Option<String>,
}

pub fn parse(raw: &[u8]) -> Result<Ask, String> {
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
        seconds: v
            .get("seconds")
            .or_else(|| v.get("duration"))
            .and_then(|x| x.as_f64().or_else(|| x.as_str()?.trim().parse().ok())),
        negative: s("negative").or_else(|| s("negative_prompt")),
    })
}

fn fail(status: u16, msg: &str) -> Tried {
    Tried {
        response: super::error(status, msg),
        target: None,
        failed: vec![],
    }
}

/// The clean "nothing here makes video" answer.
pub fn no_engine(why: &str) -> Tried {
    Tried {
        response: crate::proxy::error(
            503,
            &format!(
                "no video engine: {why}. Add a video model (e.g. Wan 2.2 TI2V 5B) on a ComfyUI in the router's Engine store."
            ),
            NO_ENGINE,
            None,
        ),
        target: None,
        failed: vec![],
    }
}

/// The ComfyUIs that may render `p` (video engines with its files).
pub fn targets(
    c: &ControlConfig,
    p: &Plan,
    pin: Option<&str>,
    bridge_priority: &dyn Fn(&str) -> Option<i32>,
) -> Vec<Target> {
    let server = pin.map(|s| images::pin_server(c, s));
    place::candidates(
        c,
        &Want {
            kinds: &[ModelKind::Video],
            apis: &[MediaApi::Comfyui],
            model: Some(&p.model),
            server: server.as_deref(),
        },
        bridge_priority,
    )
    .into_iter()
    .filter(|t| images::has_all(c, t, &p.files, &p.needs))
    .collect()
}

fn seed() -> u64 {
    let mut b = [0u8; 4];
    let _ = getrandom::fill(&mut b);
    (u32::from_le_bytes(b) >> 1) as u64
}

pub async fn run(cx: &super::Cx<'_>, raw: &Bytes) -> Tried {
    let a = match parse(raw) {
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
    let name = match name {
        Some(n) if super::automodel::is_auto(&n) => {
            super::automodel::note(&n);
            None
        }
        n => n,
    };
    let Some(default) = default_recipe(cx.c).cloned() else {
        return no_engine("this router has no video model");
    };
    let id = match name.as_deref().and_then(|n| model_named(cx.c, n)) {
        Some((id, m)) if is_recipe(m) => id.clone(),
        Some((id, _)) => {
            return fail(
                400,
                &format!("{id} is not a video recipe (it has no needs)"),
            );
        }
        None => {
            if let (Some(n), Some(pin)) = (&name, &pin) {
                return fail(
                    400,
                    &format!(
                        "unknown video model '{n}': a pinned '{n}@{pin}' must name a model the router has (use 'auto@{pin}' to let it pick)"
                    ),
                );
            }
            if let Some(n) = &name {
                tracing::info!("media: video: model {n} -> {default} (auto)");
                super::automodel::note(n);
            }
            default
        }
    };
    let p = match plan(cx.c, &id) {
        Ok(p) => p,
        Err(e) => return fail(400, &e),
    };
    if let Some(pin) = &pin
        && !cx.c.servers.contains_key(&images::pin_server(cx.c, pin))
    {
        return fail(400, &format!("unknown server '{pin}'"));
    }
    let ts = targets(cx.c, &p, pin.as_deref(), &cx.bridge_priority());
    if ts.is_empty() {
        return no_engine(&format!(
            "no ComfyUI here has every file {} needs ({})",
            p.model,
            p.files.join(", ")
        ));
    }
    let wh = size(a.size.as_deref());
    let frames = a.seconds.map_or(p.frames, |s| frames_for(s, p.fps));
    let negative = a.negative.as_deref().unwrap_or(NEGATIVE);
    let deadline = Instant::now() + WAIT_TIMEOUT;
    let mut tried: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    let mut all_job = true;
    loop {
        let (t, claim) = match images::acquire(cx, &ts, &tried, deadline).await {
            Ok(x) => x,
            Err(e) => {
                let msg = if failed.is_empty() {
                    format!("no video backend available: {e}")
                } else {
                    format!("video generation failed ({})", failed.join("; "))
                };
                let status = if !failed.is_empty() && all_job {
                    500
                } else {
                    503
                };
                return Tried {
                    response: super::error(status, &msg),
                    target: None,
                    failed,
                };
            }
        };
        let started = Instant::now();
        let wf = workflow(&p, &a.prompt, negative, wh, frames, seed());
        let out = images::run_prompt(cx, &t, wf, JOB_TIMEOUT, &["images", "videos", "gifs"]).await;
        drop(claim);
        match out {
            Ok(mp4) => {
                tracing::info!(
                    "media: video: {} {}x{} {} frames on {} in {:.1} s",
                    p.model,
                    wh.0,
                    wh.1,
                    frames,
                    t.key(),
                    started.elapsed().as_secs_f64()
                );
                let mut r = crate::proxy::json_response(
                    200,
                    &json!({"created": chrono::Utc::now().timestamp(), "backend": t.server,
                            "model": p.model, "frames": frames, "fps": p.fps,
                            "size": format!("{}x{}", wh.0, wh.1),
                            "data": [{"b64_json": crate::control::ssh::b64_encode(&mp4),
                                      "mime_type": "video/mp4"}]}),
                );
                send::mark(&mut r, &t);
                return Tried {
                    response: r,
                    target: Some(t),
                    failed,
                };
            }
            Err(Fail::Down(e)) => {
                place::cool(&t);
                all_job = false;
                failed.push(format!("{}: down: {e}", t.key()));
            }
            Err(Fail::Job(e)) => failed.push(format!("{}: job failed: {e}", t.key())),
        }
        tracing::info!("media: video: {}; trying another", failed.last().unwrap());
        tried.push(t.key());
    }
}
