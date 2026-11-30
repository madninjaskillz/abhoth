//! HTTP: the avatars' own endpoints (`/avatars/<id>/...`, each avatar's key) and the admin
//! API behind the Avatars tab (`/admin/api/avatars/...`, Sothoth's admin sign-in).
//!
//! Avatar endpoints (AVATARS.md 5):
//! - `POST /avatars/<id>/trigger` `{prompt, context?, speak?, wait?}`: HA automations;
//! - `POST /avatars/<id>/converse` `{text, conversationId?, stream?, speak?}`;
//! - `/avatars/<id>/ollama[/<key>]/api/{chat,tags,show,version}`: HA's Ollama integration as the
//!   Assist pipeline's conversation agent (the avatar key goes in its API key field);
//! - `POST /avatars/<id>/v1/chat/completions`, `GET /avatars/<id>/v1/models`: OpenAI-shaped,
//!   for Extended OpenAI Conversation or anything else;
//! - `GET /avatars/<id>/clips/<token>.wav`: a spoken reply HA fetches (the token is the key).

use std::convert::Infallible;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::Nyarlathotep;
use crate::brain::{self, Event, Source, Turn};
use crate::model::{Avatar, Settings, TOOLS};

pub const PUBLIC_PREFIX: &str = "/avatars/";
pub const ADMIN_PREFIX: &str = "/admin/api/avatars";

pub fn is_public_path(p: &str) -> bool {
    p.starts_with(PUBLIC_PREFIX)
}

pub fn is_admin_path(p: &str) -> bool {
    p == ADMIN_PREFIX || p.starts_with("/admin/api/avatars/")
}

fn json_resp(status: u16, v: &Value) -> Response {
    let mut r = (
        StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
        axum::Json(v.clone()),
    )
        .into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn err(status: u16, msg: &str) -> Response {
    json_resp(status, &json!({"error": msg}))
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .map(|s| s.trim().to_string())
        .or_else(|| {
            headers
                .get("x-avatar-key")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.trim().to_string())
        })
}

#[allow(clippy::result_large_err)] // the error is the response itself, sent once
fn body_json(raw: &Bytes) -> Result<Value, Response> {
    if raw.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(raw).map_err(|_| err(400, "the body must be JSON"))
}

/// A stream of lines (SSE or NDJSON) from a channel.
fn stream_body(rx: mpsc::Receiver<String>) -> Body {
    let s = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv()
            .await
            .map(|line| (Ok::<Bytes, Infallible>(Bytes::from(line)), rx))
    });
    Body::from_stream(s)
}

fn streaming(content_type: &'static str, rx: mpsc::Receiver<String>) -> Response {
    let mut r = Response::new(stream_body(rx));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    r
}

/// Start a turn; its events come back on the receiver.
fn start(n: &Arc<Nyarlathotep>, a: Avatar, turn: Turn) -> mpsc::Receiver<Event> {
    let (tx, rx) = mpsc::channel(512);
    tokio::spawn(brain::run(n.clone(), a, turn, tx));
    rx
}

/// Split an OpenAI/Ollama message list into history and the last user text.
fn split_messages(msgs: &[Value]) -> (Vec<Value>, String) {
    let text_of = |m: &Value| -> String {
        match &m["content"] {
            Value::String(s) => s.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join(" "),
            _ => String::new(),
        }
    };
    let last_user = msgs.iter().rposition(|m| m["role"] == "user");
    let Some(i) = last_user else {
        return (Vec::new(), String::new());
    };
    let mut hist: Vec<Value> = msgs[..i]
        .iter()
        .filter(|m| m["role"] == "user" || m["role"] == "assistant")
        .map(|m| json!({"role": m["role"], "content": text_of(m)}))
        .filter(|m| m["content"].as_str().is_some_and(|s| !s.trim().is_empty()))
        .collect();
    let n = hist.len();
    if n > 10 {
        hist.drain(..n - 10);
    }
    (hist, text_of(&msgs[i]))
}

/// `/avatars/<id>/...`. `who`: the caller as the router logs it.
pub async fn public(
    n: &Arc<Nyarlathotep>,
    method: &Method,
    path: &str,
    headers: &HeaderMap,
    raw: Bytes,
    who: &str,
) -> Response {
    let rest = path.strip_prefix(PUBLIC_PREFIX).unwrap_or("");
    let parts: Vec<&str> = rest.split('/').collect();
    let Some(id) = parts.first().copied().filter(|s| !s.is_empty()) else {
        return err(404, "no avatar");
    };
    // the clip URL carries its own secret (played by HA's media players)
    if let (&Method::GET | &Method::HEAD, ["clips", file]) = (method, &parts[1..]) {
        let token = file.trim_end_matches(".wav");
        return match n.clip(token) {
            Some(wav) => {
                let mut r = Response::new(Body::from(wav));
                r.headers_mut()
                    .insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
                r
            }
            None => err(404, "no such clip (they last two minutes)"),
        };
    }
    let Some(a) = n.store.get(id) else {
        return err(404, "no such avatar");
    };
    // the Ollama shim: the key as the integration's API key (Bearer), or in the path for clients
    // that send no headers
    if parts.get(1) == Some(&"ollama") {
        let (key, sub) = match parts.get(2) {
            Some(k) if k.starts_with("nya_") => (Some(k.to_string()), &parts[3..]),
            _ => (bearer(headers), &parts[2..]),
        };
        if !key.is_some_and(|k| n.store.check_key(id, &k)) {
            return err(401, "this avatar's key is needed");
        }
        return ollama(n, a, method, sub, raw).await;
    }
    if !bearer(headers).is_some_and(|k| n.store.check_key(id, &k)) {
        return err(401, "send this avatar's key: Authorization: Bearer nya_...");
    }
    if !a.enabled {
        return err(409, "this avatar is switched off");
    }
    let body = match body_json(&raw) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let who = format!("{who} (avatar key)");
    match (method, &parts[1..]) {
        (&Method::POST, ["trigger"]) => trigger(n, a, body, &who).await,
        (&Method::POST, ["converse"]) => converse(n, a, body, &who).await,
        (&Method::POST, ["v1", "chat", "completions"]) => openai_chat(n, a, body, &who).await,
        (&Method::GET, ["v1", "models"]) => json_resp(
            200,
            &json!({"object": "list", "data": [{"id": a.id, "object": "model", "owned_by": "nyarlathotep"}]}),
        ),
        _ => err(404, "no such avatar endpoint"),
    }
}

async fn trigger(n: &Arc<Nyarlathotep>, a: Avatar, body: Value, who: &str) -> Response {
    if !a.answer.trigger {
        return err(403, "this avatar does not answer triggers (answer mode)");
    }
    let prompt = body["prompt"].as_str().unwrap_or("").trim().to_string();
    if prompt.is_empty() {
        return err(400, "give a prompt");
    }
    let speak = body["speak"].as_bool().unwrap_or(true);
    let wait = body["wait"].as_bool().unwrap_or(true);
    let dry = body["dryRun"].as_bool().unwrap_or(false);
    // `room`: "occupied" (where people are, presence.rs), "own", or an area; or a dry run
    if let Some(room) = body["room"]
        .as_str()
        .map(str::to_string)
        .or(dry.then(|| "own".to_string()))
    {
        n.store.audit(
            who,
            &a.id,
            "trigger",
            json!({"room": room, "dryRun": dry, "prompt": prompt.chars().take(200).collect::<String>()}),
        );
        let n2 = n.clone();
        let mut ctx = body.get("context").cloned().unwrap_or(Value::Null);
        // `look`: the camera this trigger is about (its look tool uses it, not the room's).
        if let Some(l) = body["look"].as_str().filter(|l| !l.trim().is_empty()) {
            if !ctx.is_object() {
                ctx = json!({});
            }
            ctx["look"] = json!(l.trim());
        }
        let id = a.id.clone();
        let who = who.to_string();
        let job = async move {
            let room = if speak { room } else { "nowhere".into() };
            match crate::presence::speak_proactively(
                &n2,
                &id,
                &prompt,
                ctx,
                &room,
                dry || !speak,
                &format!("trigger: {who}"),
            )
            .await
            {
                Ok(v) => v,
                Err(e) => json!({"error": e}),
            }
        };
        return if wait {
            json_resp(200, &job.await)
        } else {
            tokio::spawn(job);
            json_resp(202, &json!({"accepted": true}))
        };
    }
    n.store.audit(
        who,
        &a.id,
        "trigger",
        json!({"speak": speak, "prompt": prompt.chars().take(200).collect::<String>()}),
    );
    let turn = Turn {
        text: prompt,
        history: Vec::new(),
        source: Source::Trigger {
            context: body.get("context").cloned().unwrap_or(Value::Null),
        },
        speak: false,
        audio: None,
        who: who.to_string(),
    };
    let n2 = n.clone();
    let job = async move {
        let (text, timings, _) = brain::run_to_end(n2.clone(), a.clone(), turn).await;
        let spoken = if speak && !text.is_empty() {
            let r = n2.announce(&a, &text).await;
            n2.store.audit(
                "avatar",
                &a.id,
                "announce",
                json!({"ok": r.is_ok(), "error": r.as_ref().err()}),
            );
            Some(r.is_ok())
        } else {
            None
        };
        json!({"text": text, "spoken": spoken, "timings": timings})
    };
    if wait {
        json_resp(200, &job.await)
    } else {
        tokio::spawn(job);
        json_resp(202, &json!({"accepted": true}))
    }
}

fn sse(event: &str, data: &Value) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

fn event_name(e: &Event) -> &'static str {
    match e {
        Event::Transcript { .. } => "transcript",
        Event::Path { .. } => "path",
        Event::Text { .. } => "text",
        Event::Sentence { .. } => "sentence",
        Event::Tool { .. } => "tool",
        Event::Escalate { .. } => "escalate",
        Event::Audio { .. } => "audio",
        Event::Done { .. } => "done",
        Event::Error { .. } => "error",
    }
}

/// Events as SSE (`event: <type>`, `data: <json>`).
fn sse_events(
    mut rx: mpsc::Receiver<Event>,
    after: impl FnOnce(&str) + Send + 'static,
) -> Response {
    let (tx, out) = mpsc::channel(512);
    tokio::spawn(async move {
        let mut after = Some(after);
        while let Some(e) = rx.recv().await {
            if let (Event::Done { text, .. }, Some(f)) = (&e, after.take()) {
                f(text);
            }
            let v = serde_json::to_value(&e).unwrap_or_default();
            if tx.send(sse(event_name(&e), &v)).await.is_err() {
                return;
            }
        }
    });
    streaming("text/event-stream", out)
}

async fn converse(n: &Arc<Nyarlathotep>, a: Avatar, body: Value, who: &str) -> Response {
    let text = body["text"].as_str().unwrap_or("").to_string();
    let conv = body["conversationId"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| crate::store::new_key().replacen("nya_", "c_", 1));
    let turn = Turn {
        text: text.clone(),
        history: n.history(&conv),
        source: Source::Converse,
        speak: body["speak"].as_bool().unwrap_or(false),
        audio: None,
        who: who.to_string(),
    };
    if body["stream"].as_bool().unwrap_or(false) {
        let rx = start(n, a, turn);
        let n2 = n.clone();
        let conv2 = conv.clone();
        return sse_events(rx, move |said| n2.remember(&conv2, &text, said));
    }
    let (said, timings, events) = brain::run_to_end(n.clone(), a, turn).await;
    n.remember(&conv, &text, &said);
    let tools: Vec<Value> = events
        .iter()
        .filter(|e| matches!(e, Event::Tool { .. }))
        .map(|e| serde_json::to_value(e).unwrap_or_default())
        .collect();
    json_resp(
        200,
        &json!({"text": said, "conversationId": conv, "timings": timings, "tools": tools}),
    )
}

/// OpenAI-shaped chat (streamed or whole): the last user message is the question.
async fn openai_chat(n: &Arc<Nyarlathotep>, a: Avatar, body: Value, who: &str) -> Response {
    let msgs = body["messages"].as_array().cloned().unwrap_or_default();
    let (history, text) = split_messages(&msgs);
    let turn = Turn {
        text,
        history,
        source: Source::Assist,
        speak: false,
        audio: None,
        who: who.to_string(),
    };
    let id = format!("chatcmpl-{}", &crate::store::new_key()[4..20]);
    let created = chrono::Utc::now().timestamp();
    if !body["stream"].as_bool().unwrap_or(false) {
        let (said, _, _) = brain::run_to_end(n.clone(), a.clone(), turn).await;
        return json_resp(
            200,
            &json!({"id": id, "object": "chat.completion", "created": created, "model": a.id,
                "choices": [{"index": 0, "message": {"role": "assistant", "content": said}, "finish_reason": "stop"}]}),
        );
    }
    let mut rx = start(n, a.clone(), turn);
    let (tx, out) = mpsc::channel(512);
    tokio::spawn(async move {
        let chunk = |delta: Value, finish: Value| {
            format!(
                "data: {}\n\n",
                json!({"id": id, "object": "chat.completion.chunk", "created": created, "model": a.id,
                    "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
            )
        };
        let _ = tx
            .send(chunk(json!({"role": "assistant"}), Value::Null))
            .await;
        while let Some(e) = rx.recv().await {
            if let Event::Text { text, .. } = e
                && tx
                    .send(chunk(json!({"content": text}), Value::Null))
                    .await
                    .is_err()
            {
                return;
            }
        }
        let _ = tx.send(chunk(json!({}), json!("stop"))).await;
        let _ = tx.send("data: [DONE]\n\n".into()).await;
    });
    streaming("text/event-stream", out)
}

/// Enough of Ollama's API for Home Assistant's Ollama integration.
async fn ollama(
    n: &Arc<Nyarlathotep>,
    a: Avatar,
    method: &Method,
    sub: &[&str],
    raw: Bytes,
) -> Response {
    let model = json!({
        "name": a.id, "model": a.id, "modified_at": "2026-01-01T00:00:00Z", "size": 0,
        "digest": format!("{:0>64}", a.key_hint), "details": {"format": "nyarlathotep",
        "family": "avatar", "families": ["avatar"], "parameter_size": "", "quantization_level": ""}
    });
    match (method, sub) {
        (_, [] | [""]) => (StatusCode::OK, "Ollama is running").into_response(),
        (&Method::GET, ["api", "version"]) => json_resp(200, &json!({"version": "0.12.0"})),
        (&Method::GET, ["api", "tags"]) => json_resp(200, &json!({"models": [model]})),
        (&Method::GET, ["api", "ps"]) => json_resp(200, &json!({"models": [model]})),
        (&Method::POST, ["api", "show"]) => json_resp(
            200,
            &json!({"modelfile": "", "parameters": "", "template": "", "details": model["details"],
                "model_info": {}, "capabilities": ["completion", "tools"], "modified_at": model["modified_at"]}),
        ),
        // HA offers to download a missing model: it is always "there"
        (&Method::POST, ["api", "pull"]) => json_resp(200, &json!({"status": "success"})),
        (&Method::POST, ["api", "chat"]) => {
            if !a.enabled {
                return err(409, "this avatar is switched off");
            }
            let body = match body_json(&raw) {
                Ok(b) => b,
                Err(r) => return r,
            };
            let msgs = body["messages"].as_array().cloned().unwrap_or_default();
            let (history, text) = split_messages(&msgs);
            let turn = Turn {
                text,
                history,
                source: Source::Assist,
                speak: false,
                audio: None,
                who: "ha-assist (avatar key)".into(),
            };
            let t0 = std::time::Instant::now();
            let id = a.id.clone();
            let stamp = || chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            let done = move |content: &str, t0: std::time::Instant| {
                json!({"model": id, "created_at": stamp(), "message": {"role": "assistant", "content": content},
                    "done": true, "done_reason": "stop", "total_duration": t0.elapsed().as_nanos() as u64,
                    "load_duration": 0, "prompt_eval_count": 0, "prompt_eval_duration": 0,
                    "eval_count": 0, "eval_duration": 0})
            };
            if body["stream"] == false {
                let (said, _, _) = brain::run_to_end(n.clone(), a, turn).await;
                return json_resp(200, &done(&said, t0));
            }
            let mut rx = start(n, a.clone(), turn);
            let (tx, out) = mpsc::channel(512);
            tokio::spawn(async move {
                while let Some(e) = rx.recv().await {
                    if let Event::Text { text, .. } = e {
                        let line = json!({"model": a.id, "created_at": stamp(),
                            "message": {"role": "assistant", "content": text}, "done": false});
                        if tx.send(format!("{line}\n")).await.is_err() {
                            return;
                        }
                    }
                }
                let _ = tx.send(format!("{}\n", done("", t0))).await;
            });
            streaming("application/x-ndjson", out)
        }
        _ => err(404, "not part of the Ollama API this avatar speaks"),
    }
}

/// The URLs HA is given for an avatar (without its key).
fn urls(s: &Settings, a: &Avatar) -> Value {
    let base = if s.public_url.trim().is_empty() {
        "http://<this-router>:8010".to_string()
    } else {
        s.public_url.trim_end_matches('/').to_string()
    };
    json!({
        "ollama": format!("{base}/avatars/{}/ollama", a.id),
        "trigger": format!("{base}/avatars/{}/trigger", a.id),
        "converse": format!("{base}/avatars/{}/converse", a.id),
        "openai": format!("{base}/avatars/{}/v1", a.id),
        // The Voice PE avatar firmware's secret (avatar_stream_url), the key in place of <key>.
        "stream": format!("{}/avatars/{}/stream?key=<key>", ws_base(&base), a.id),
    })
}

/// The avatar's last turns, oldest first, from the audit (so they survive a restart): timings,
/// models, tools, who asked, an error, and what was heard and said when the settings keep
/// transcripts. Before the audit has any (an in-memory store), the in-memory ring.
fn recent_turns(n: &Arc<Nyarlathotep>, id: &str) -> Vec<Value> {
    let mut turns: Vec<Value> = n
        .store
        .audit_rows(Some(id), 5_000)
        .into_iter()
        .filter(|r| r["action"] == "turn" && r["detail"].is_object())
        .take(20)
        .map(|r| {
            let mut t = r["detail"].clone();
            t["who"] = r["who"].clone();
            if t["at"].is_null() {
                t["at"] = r["at"].clone();
            }
            t
        })
        .collect();
    if turns.is_empty() {
        return n
            .recent
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or_default();
    }
    turns.reverse();
    turns
}

/// `http(s)://` to `ws(s)://` for the device stream.
fn ws_base(base: &str) -> String {
    if let Some(r) = base.strip_prefix("https://") {
        format!("wss://{r}")
    } else if let Some(r) = base.strip_prefix("http://") {
        format!("ws://{r}")
    } else {
        base.to_string()
    }
}

fn summary(n: &Arc<Nyarlathotep>) -> Value {
    let s = n.store.settings();
    let view = n.ha().view();
    json!({
        "avatars": n.store.list().iter().map(|a| {
            let mut v = a.public();
            v["urls"] = urls(&s, a);
            v
        }).collect::<Vec<_>>(),
        "settings": s,
        "sets": s.all_sets_with(&n.app_sets()).into_iter().map(|(name, set, source)| json!({"name": name, "set": set, "builtIn": source == "built-in", "source": source})).collect::<Vec<_>>(),
        "tools": TOOLS.iter().map(|(n, d)| json!({"name": n, "description": d})).collect::<Vec<_>>(),
        "ha": {"connected": view.connected, "error": view.error, "areas": view.areas.len(),
               "entities": view.entities.len(), "events": view.events},
    })
}

/// What the pickers offer: areas, and per area its media players, cameras and satellites.
fn ha_pickers(n: &Arc<Nyarlathotep>) -> Value {
    let view = n.ha().view();
    let pick = |dom: &str| -> Vec<Value> {
        view.entities
            .values()
            .filter(|e| e.domain == dom && !e.auxiliary)
            .map(|e| {
                json!({"id": e.entity_id, "name": e.name, "area": e.area, "state": e.state,
                    "deviceClass": e.device_class(), "features": e.features(), "model": e.device_model,
                    "playMedia": e.features() & crate::media::PLAY_MEDIA != 0})
            })
            .collect()
    };
    let detected: Vec<Value> = view
        .areas
        .keys()
        .map(|area| {
            let a = Avatar {
                area: area.clone(),
                ..Default::default()
            };
            let m = crate::media::route(&view, &a, crate::media::Kind::Music, None).ok();
            let v = crate::media::route(&view, &a, crate::media::Kind::Video, None).ok();
            json!({"area": area, "music": m.map(|t| json!({"id": t.entity_id, "why": t.why})),
                   "video": v.map(|t| json!({"id": t.entity_id, "why": t.why}))})
        })
        .collect();
    json!({
        "connected": view.connected, "error": view.error,
        "areas": view.areas.iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
        "mediaPlayers": pick("media_player"),
        "cameras": pick("camera"),
        "satellites": pick("assist_satellite"),
        "detected": detected,
    })
}

/// `/admin/api/avatars[/...]`, for an admin already let in by Sothoth. `query`: after `?`.
pub async fn admin(
    n: &Arc<Nyarlathotep>,
    method: &Method,
    path: &str,
    query: Option<&str>,
    raw: Bytes,
    who: &str,
) -> Response {
    let sub = path
        .strip_prefix(ADMIN_PREFIX)
        .unwrap_or("")
        .trim_start_matches('/');
    let parts: Vec<&str> = if sub.is_empty() {
        vec![]
    } else {
        sub.split('/').collect()
    };
    let qv = |k: &str| -> Option<String> {
        query?.split('&').find_map(|kv| {
            let (a, b) = kv.split_once('=')?;
            (a == k).then(|| b.to_string())
        })
    };
    let body = match body_json(&raw) {
        Ok(b) => b,
        Err(r) => return r,
    };
    match (method, parts.as_slice()) {
        (&Method::GET, []) => json_resp(200, &summary(n)),
        (&Method::POST, []) => {
            let mut a: Avatar = match serde_json::from_value(body) {
                Ok(a) => a,
                Err(e) => return err(400, &format!("not an avatar: {e}")),
            };
            if a.id.is_empty() {
                a.id = crate::model::slug(&a.name);
            }
            match n.store.create(a) {
                Ok((a, key)) => {
                    n.store.audit(who, &a.id, "create", json!({"area": a.area}));
                    json_resp(200, &json!({"avatar": a.public(), "key": key}))
                }
                Err(e) => err(422, &e),
            }
        }
        (&Method::GET, ["ha"]) => json_resp(200, &ha_pickers(n)),
        // the morning briefing now (a dry run unless dryRun is false), to try it out
        (&Method::POST, ["briefing"]) => {
            let body = match body_json(&raw) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let s = n.store.settings();
            let avatar = body["avatar"]
                .as_str()
                .unwrap_or(&s.briefing.avatar)
                .to_string();
            let room = body["room"].as_str().unwrap_or("occupied").to_string();
            let dry = body["dryRun"].as_bool().unwrap_or(true);
            let ctx = crate::presence::briefing_context(n, &s).await;
            match crate::presence::speak_proactively(
                n,
                &avatar,
                &s.briefing.prompt,
                ctx.clone(),
                &room,
                dry,
                &format!("briefing test: {who}"),
            )
            .await
            {
                Ok(mut v) => {
                    v["context"] = ctx;
                    json_resp(200, &v)
                }
                Err(e) => err(400, &e),
            }
        }
        (&Method::GET, ["presence"]) => {
            let view = n.ha().view();
            let s = n.store.settings();
            let all = n.store.list();
            let rooms = crate::presence::rooms(&view, &s, &all);
            let occupied: Vec<String> = all
                .first()
                .map(|a| {
                    crate::presence::targets(&view, &s, &all, a, "occupied")
                        .into_iter()
                        .map(|r| r.area)
                        .collect()
                })
                .unwrap_or_default();
            json_resp(
                200,
                &json!({"rooms": rooms, "speakNow": occupied, "multiple": s.presence_multiple}),
            )
        }
        (&Method::GET, ["engines"]) => json_resp(200, &n.sothoth().models().await),
        (&Method::GET, ["settings"]) => json_resp(200, &json!(n.store.settings())),
        (&Method::PUT, ["settings"]) => {
            let s: Settings = match serde_json::from_value(body) {
                Ok(s) => s,
                Err(e) => return err(400, &format!("not settings: {e}")),
            };
            match n.store.set_settings(s) {
                Ok(()) => {
                    n.apply_settings();
                    n.store.audit(who, "", "settings", json!("saved"));
                    json_resp(200, &json!(n.store.settings()))
                }
                Err(e) => err(500, &e),
            }
        }
        (&Method::GET, ["audit"]) => {
            let limit = qv("limit")
                .and_then(|l| l.parse().ok())
                .unwrap_or(100usize)
                .min(1000);
            json_resp(200, &json!({"rows": n.store.audit_rows(None, limit)}))
        }
        (&Method::GET, [id]) => match n.store.get(id) {
            Some(a) => {
                let s = n.store.settings();
                let mut v = a.public();
                v["urls"] = urls(&s, &a);
                json_resp(
                    200,
                    &json!({"avatar": v, "timers": n.timers_of(id), "recent": recent_turns(n, id)}),
                )
            }
            None => err(404, "no such avatar"),
        },
        (&Method::PUT, [id]) => {
            let a: Avatar = match serde_json::from_value(body) {
                Ok(a) => a,
                Err(e) => return err(400, &format!("not an avatar: {e}")),
            };
            match n.store.update(id, a) {
                Ok(a) => {
                    n.store.audit(
                        who,
                        id,
                        "update",
                        json!({"area": a.area, "enabled": a.enabled}),
                    );
                    json_resp(200, &json!({"avatar": a.public()}))
                }
                Err(e) => err(422, &e),
            }
        }
        (&Method::DELETE, [id]) => match n.store.delete(id) {
            Ok(()) => {
                n.cancel_timers(id);
                n.store.audit(who, id, "delete", json!(""));
                json_resp(200, &json!({"ok": true}))
            }
            Err(e) => err(404, &e),
        },
        (&Method::POST, [id, "key"]) => match n.store.rotate_key(id) {
            Ok(key) => {
                n.store.audit(who, id, "key.rotate", json!(""));
                json_resp(200, &json!({"key": key}))
            }
            Err(e) => err(404, &e),
        },
        (&Method::GET, [id, "audit"]) => {
            let limit = qv("limit")
                .and_then(|l| l.parse().ok())
                .unwrap_or(100usize)
                .min(1000);
            json_resp(200, &json!({"rows": n.store.audit_rows(Some(id), limit)}))
        }
        // The test box: say something to this avatar; the events stream back as SSE.
        (&Method::POST, [id, "test"]) => {
            let Some(a) = n.store.get(id) else {
                return err(404, "no such avatar");
            };
            let text = body["text"].as_str().unwrap_or("").to_string();
            let speak = body["speak"].as_bool().unwrap_or(false);
            let mut a = a;
            // dry run: HA calls are described, not made (try commands on a live house)
            a.dry_run = body["dryRun"].as_bool().unwrap_or(false);
            // "as speech": Sothoth's TTS says it first, and the turn starts from that audio
            let audio = if body["asSpeech"].as_bool().unwrap_or(false) && !text.trim().is_empty() {
                match n.sothoth().speech(&a.tts.model, &a.tts.voice, &text).await {
                    Ok(w) => Some(w),
                    Err(e) => return err(502, &format!("making the test speech: {e}")),
                }
            } else {
                None
            };
            let conv = format!("test:{id}");
            let turn = Turn {
                text: text.clone(),
                history: n.history(&conv),
                source: Source::Test,
                speak,
                audio,
                who: who.to_string(),
            };
            let rx = start(n, a, turn);
            let n2 = n.clone();
            sse_events(rx, move |said| n2.remember(&conv, &text, said))
        }
        (&Method::DELETE, [id, "timers"]) => {
            json_resp(200, &json!({"cancelled": n.cancel_timers(id)}))
        }
        _ => err(404, "no such avatars endpoint"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_split_into_history_and_question() {
        let (h, t) = split_messages(&[
            json!({"role": "system", "content": "HA's prompt"}),
            json!({"role": "user", "content": "hi"}),
            json!({"role": "assistant", "content": "hello"}),
            json!({"role": "tool", "content": "x"}),
            json!({"role": "user", "content": [{"type": "text", "text": "lights on"}]}),
        ]);
        assert_eq!(t, "lights on");
        assert_eq!(h.len(), 2);
        assert_eq!(h[1]["content"], "hello");
    }

    #[test]
    fn paths() {
        assert!(is_public_path("/avatars/den/trigger"));
        assert!(is_admin_path("/admin/api/avatars"));
        assert!(is_admin_path("/admin/api/avatars/den/test"));
        assert!(!is_admin_path("/admin/api/avatarsx"));
    }
}
