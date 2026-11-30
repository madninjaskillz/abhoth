//! End to end: Nyarlathotep against the fake Home Assistant (a real WebSocket) and the fake
//! Sothoth (streamed chat with tool calls, TTS, STT), through the HTTP handlers HA and the
//! admin page use.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, Method};
use orca_avatars::Nyarlathotep;
use orca_avatars::fake::{FakeHa, FakeSothoth, HA_TOKEN};
use orca_avatars::http;
use orca_avatars::model::{Avatar, Camera, Settings};
use serde_json::{Value, json};

struct World {
    n: Arc<Nyarlathotep>,
    ha: Arc<FakeHa>,
    llm: Arc<FakeSothoth>,
    key: String,
    _dir: tempfile::TempDir,
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let ha = FakeHa::house();
    let ha_url = ha.serve().await;
    let llm = Arc::new(FakeSothoth::default());
    let llm_url = llm.serve().await;
    std::fs::write(dir.path().join("ha-token"), HA_TOKEN).unwrap();
    std::fs::write(dir.path().join("sothoth-key"), "svc-test-key\n").unwrap();
    let n = Nyarlathotep::open(Some(&dir.path().join("avatars")), &llm_url).unwrap();
    n.store
        .set_settings(Settings {
            ha_url: ha_url.clone(),
            ha_token_file: dir.path().join("ha-token").display().to_string(),
            ha_env_file: String::new(),
            sothoth_key_file: dir.path().join("sothoth-key").display().to_string(),
            public_url: "http://router.test:8010".into(),
            app_config_file: dir.path().join("config.json").display().to_string(),
            ..Default::default()
        })
        .unwrap();
    n.apply_settings();
    let (_, key) = n
        .store
        .create(Avatar {
            id: "den".into(),
            name: "Den".into(),
            area: "den".into(),
            camera: Camera {
                kind: "ha".into(),
                entity: "camera.den_camera".into(),
                url: String::new(),
            },
            brain: orca_avatars::model::Brain {
                model: "fast".into(),
                big_model: "big".into(),
                filler: "Let me think.".into(),
                ..Default::default()
            },
            audio: orca_avatars::model::AudioSource {
                kind: "ha_assist".into(),
                satellite: "assist_satellite.den_voice".into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .unwrap();
    for _ in 0..100 {
        if n.ha().view().connected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        n.ha().view().connected,
        "the fake HA connects: {:?}",
        n.ha().view().error
    );
    World {
        n,
        ha,
        llm,
        key,
        _dir: dir,
    }
}

fn auth(key: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {key}")).unwrap(),
    );
    h
}

async fn body(r: axum::response::Response) -> (u16, String) {
    let s = r.status().as_u16();
    let b = axum::body::to_bytes(r.into_body(), 10 << 20).await.unwrap();
    (s, String::from_utf8_lossy(&b).into_owned())
}

async fn converse(w: &World, text: &str, conv: &str) -> Value {
    let r = http::public(
        &w.n,
        &Method::POST,
        "/avatars/den/converse",
        &auth(&w.key),
        Bytes::from(json!({"text": text, "conversationId": conv}).to_string()),
        "test",
    )
    .await;
    let (s, b) = body(r).await;
    assert_eq!(s, 200, "{b}");
    serde_json::from_str(&b).unwrap()
}

#[tokio::test]
async fn fast_path_turns_on_the_room_lights_without_a_model() {
    let w = world().await;
    let v = converse(&w, "Turn on the lights", "c1").await;
    assert_eq!(v["timings"]["path"], "fast", "{v}");
    assert!(v["text"].as_str().unwrap().contains("lights on"), "{v}");
    let calls = w.ha.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0]["service"], "turn_on");
    let ids = calls[0]["target"]["entity_id"].as_array().unwrap();
    assert_eq!(ids.len(), 2, "both den lights, not the kitchen's");
    assert!(w.llm.chats.lock().unwrap().is_empty(), "no model call");
    // the cache follows HA's state_changed events
    for _ in 0..50 {
        if w.n.ha().view().entities["light.den_lamp"].state == "on" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(w.n.ha().view().entities["light.den_lamp"].state, "on");
    // a timer by the fast path
    let v = converse(&w, "set a timer for 10 minutes", "c1").await;
    assert_eq!(v["text"], "Timer set for 10 minutes.");
    assert_eq!(w.n.timers_of("den").len(), 1);
    let v = converse(&w, "cancel the timer", "c1").await;
    assert_eq!(v["text"], "Timer cancelled.");
}

#[tokio::test]
async fn the_model_answers_through_sothoth_with_the_key() {
    let w = world().await;
    let v = converse(&w, "hello there", "c2").await;
    assert_eq!(v["timings"]["path"], "model");
    assert!(
        v["text"].as_str().unwrap().starts_with("Hello from fast."),
        "{v}"
    );
    assert!(v["timings"]["firstTextMs"].as_u64().is_some());
    let chats = w.llm.chats.lock().unwrap().clone();
    assert_eq!(chats[0]["model"], "fast");
    assert_eq!(chats[0]["stream"], true);
    assert_eq!(chats[0]["chat_template_kwargs"]["enable_thinking"], false);
    let sys = chats[0]["messages"][0]["content"].as_str().unwrap();
    assert!(
        sys.contains("Den lamp") && sys.contains("20.5"),
        "the room's cached state is in the prompt"
    );
    assert_eq!(
        w.llm.keys.lock().unwrap()[0].as_deref(),
        Some("Bearer svc-test-key")
    );
    // the conversation remembers the turn
    converse(&w, "and again", "c2").await;
    let chats = w.llm.chats.lock().unwrap().clone();
    let m = chats[1]["messages"].as_array().unwrap();
    assert_eq!(m[1]["content"], "hello there");
}

#[tokio::test]
async fn locks_ask_first_and_other_rooms_are_read_only() {
    let w = world().await;
    let v = converse(&w, "unlock the door", "c3").await;
    assert_eq!(v["timings"]["path"], "ask", "{v}");
    assert!(v["text"].as_str().unwrap().contains("Den door?"), "{v}");
    assert!(w.ha.calls().is_empty(), "nothing unlocked yet");
    let v = converse(&w, "yes please", "c3").await;
    assert_eq!(v["timings"]["path"], "confirm");
    let calls = w.ha.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        (calls[0]["domain"].as_str(), calls[0]["service"].as_str()),
        (Some("lock"), Some("unlock"))
    );
    // a no is a no
    converse(&w, "unlock the door", "c3").await;
    let v = converse(&w, "no", "c3").await;
    assert_eq!(v["text"], "Okay, I won't.");
    assert_eq!(w.ha.calls().len(), 1);
    // the kitchen light is another room's: it asks first, and a yes switches it
    let v = converse(&w, "turn off the kitchen light", "c3").await;
    assert_eq!(v["tools"][0]["name"], "ha_control");
    assert_eq!(v["timings"]["path"], "ask", "{v}");
    assert!(
        v["text"].as_str().unwrap().contains("in the Kitchen"),
        "{v}"
    );
    assert_eq!(w.ha.calls().len(), 1, "no call to another room yet");
    let v = converse(&w, "yes", "c3").await;
    assert_eq!(v["timings"]["path"], "confirm");
    assert_eq!(w.ha.calls().len(), 2);
    assert_eq!(w.ha.calls()[1]["target"]["entity_id"], "light.kitchen");
    // reading another room is fine
    let r = orca_avatars::tools::run(
        &w.n,
        &w.n.store.get("den").unwrap(),
        &w.n.store.settings().find_set("Avatar"),
        "ha_state",
        &json!({"room": "kitchen"}),
    )
    .await;
    assert!(matches!(r, orca_avatars::tools::Outcome::Result(t) if t.contains("Kitchen light")));
}

#[tokio::test]
async fn trigger_looks_through_the_camera_and_speaks_on_the_satellite() {
    let w = world().await;
    let r = http::public(
        &w.n,
        &Method::POST,
        "/avatars/den/trigger",
        &auth(&w.key),
        Bytes::from(json!({"prompt": "The doorbell was pressed. Tell them who is there.", "context": {"camera": "front"}}).to_string()),
        "ha",
    )
    .await;
    let (s, b) = body(r).await;
    assert_eq!(s, 200, "{b}");
    let v: Value = serde_json::from_str(&b).unwrap();
    assert!(v["text"].as_str().unwrap().contains("parcel"), "{v}");
    assert_eq!(v["spoken"], true);
    assert_eq!(v["timings"]["source"], "trigger");
    let chats = w.llm.chats.lock().unwrap().clone();
    assert!(
        chats.iter().any(|c| c["model"] == "vision-model"),
        "the frame went to the vision model"
    );
    let calls = w.ha.calls();
    let ann = calls
        .iter()
        .find(|c| c["service"] == "announce")
        .expect("announced");
    assert_eq!(ann["target"]["entity_id"], "assist_satellite.den_voice");
    let url = ann["service_data"]["media_id"].as_str().unwrap();
    assert!(url.starts_with("http://router.test:8010/avatars/den/clips/"));
    // HA fetches the clip without a key (the token is in the URL)
    let path = url.trim_start_matches("http://router.test:8010");
    let (s, wav) = body(
        http::public(
            &w.n,
            &Method::GET,
            path,
            &HeaderMap::new(),
            Bytes::new(),
            "ha",
        )
        .await,
    )
    .await;
    assert_eq!(s, 200);
    assert!(wav.starts_with("RIFF"));
    let audit = w.n.store.audit_rows(Some("den"), 50);
    assert!(audit.iter().any(|r| r["action"] == "look"));
    assert!(audit.iter().any(|r| r["action"] == "trigger"));
}

#[tokio::test]
async fn escalation_says_the_filler_then_the_big_model_answers() {
    let w = world().await;
    let v = converse(&w, "this one is hard", "c5").await;
    let t = v["text"].as_str().unwrap();
    assert!(t.starts_with("Let me think."), "{t}");
    assert!(t.contains("Hello from big."), "{t}");
    assert_eq!(v["timings"]["models"], json!(["fast", "big"]));
}

#[tokio::test]
async fn keys_are_checked() {
    let w = world().await;
    for h in [HeaderMap::new(), auth("nya_wrong")] {
        let r = http::public(
            &w.n,
            &Method::POST,
            "/avatars/den/converse",
            &h,
            Bytes::from("{}"),
            "x",
        )
        .await;
        assert_eq!(r.status().as_u16(), 401);
    }
    let r = http::public(
        &w.n,
        &Method::GET,
        "/avatars/den/ollama/nya_wrong/api/tags",
        &HeaderMap::new(),
        Bytes::new(),
        "x",
    )
    .await;
    assert_eq!(r.status().as_u16(), 401);
}

#[tokio::test]
async fn ollama_shim_streams_like_ollama() {
    let w = world().await;
    let base = format!("/avatars/den/ollama/{}", w.key);
    let (s, b) = body(
        http::public(
            &w.n,
            &Method::GET,
            &format!("{base}/api/tags"),
            &HeaderMap::new(),
            Bytes::new(),
            "ha",
        )
        .await,
    )
    .await;
    assert_eq!(s, 200);
    let v: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(v["models"][0]["model"], "den");
    let req = json!({"model": "den", "stream": true, "messages": [
        {"role": "system", "content": "HA's own prompt"},
        {"role": "user", "content": "hello"}]});
    let (s, b) = body(
        http::public(
            &w.n,
            &Method::POST,
            &format!("{base}/api/chat"),
            &HeaderMap::new(),
            Bytes::from(req.to_string()),
            "ha",
        )
        .await,
    )
    .await;
    assert_eq!(s, 200);
    let lines: Vec<Value> = b
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(lines.len() > 3);
    let text: String = lines
        .iter()
        .filter_map(|l| l["message"]["content"].as_str())
        .collect();
    assert!(text.starts_with("Hello from fast."), "{text}");
    assert_eq!(lines.last().unwrap()["done"], true);
    assert!(lines[..lines.len() - 1].iter().all(|l| l["done"] == false));
    // the fast path through the shim too
    let req = json!({"model": "den", "messages": [{"role": "user", "content": "lights off"}], "stream": false});
    let (_, b) = body(
        http::public(
            &w.n,
            &Method::POST,
            &format!("{base}/api/chat"),
            &HeaderMap::new(),
            Bytes::from(req.to_string()),
            "ha",
        )
        .await,
    )
    .await;
    let v: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(v["message"]["content"], "Den lights off.");
}

#[tokio::test]
async fn openai_shim_streams_chunks() {
    let w = world().await;
    let req =
        json!({"model": "den", "stream": true, "messages": [{"role": "user", "content": "hello"}]});
    let (s, b) = body(
        http::public(
            &w.n,
            &Method::POST,
            "/avatars/den/v1/chat/completions",
            &auth(&w.key),
            Bytes::from(req.to_string()),
            "x",
        )
        .await,
    )
    .await;
    assert_eq!(s, 200);
    assert!(
        b.contains("chat.completion.chunk") && b.trim_end().ends_with("data: [DONE]"),
        "{b}"
    );
}

#[tokio::test]
async fn admin_test_box_streams_transcript_tools_audio_and_timings() {
    let w = world().await;
    let r = http::admin(
        &w.n,
        &Method::POST,
        "/admin/api/avatars/den/test",
        None,
        Bytes::from(
            json!({"text": "turn on the lights", "asSpeech": true, "speak": true}).to_string(),
        ),
        "admin",
    )
    .await;
    let (s, b) = body(r).await;
    assert_eq!(s, 200);
    let events: Vec<Value> = b
        .split("\n\n")
        .filter_map(|e| e.lines().find_map(|l| l.strip_prefix("data: ")))
        .map(|d| serde_json::from_str(d).unwrap())
        .collect();
    let kinds: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(kinds[0], "transcript", "{kinds:?}");
    assert!(kinds.contains(&"audio"), "{kinds:?}");
    let done = events.last().unwrap();
    assert_eq!(done["type"], "done");
    let t = &done["timings"];
    assert!(
        t["sttMs"].as_u64().is_some() && t["firstAudioMs"].as_u64().is_some(),
        "{t}"
    );
    assert!(t["firstAudioMs"].as_u64() >= t["firstSentenceMs"].as_u64());
    // admin CRUD and pickers
    let (_, b) = body(
        http::admin(
            &w.n,
            &Method::GET,
            "/admin/api/avatars/ha",
            None,
            Bytes::new(),
            "admin",
        )
        .await,
    )
    .await;
    let v: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(v["areas"].as_array().unwrap().len(), 3);
    let den = v["detected"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["area"] == "den")
        .unwrap()
        .clone();
    assert_eq!(den["video"]["id"], "media_player.den_tv");
    let (s, b) = body(
        http::admin(
            &w.n,
            &Method::POST,
            "/admin/api/avatars",
            None,
            Bytes::from(json!({"name": "Kitchen", "area": "kitchen"}).to_string()),
            "admin",
        )
        .await,
    )
    .await;
    assert_eq!(s, 200, "{b}");
    let v: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(v["avatar"]["id"], "kitchen");
    assert!(v["key"].as_str().unwrap().starts_with("nya_"));
    assert!(v["avatar"].get("keyHash").is_none());
    let (_, b) = body(
        http::admin(
            &w.n,
            &Method::GET,
            "/admin/api/avatars",
            None,
            Bytes::new(),
            "admin",
        )
        .await,
    )
    .await;
    assert!(!b.contains("keyHash") && !b.contains(HA_TOKEN));
    let (s, _) = body(
        http::admin(
            &w.n,
            &Method::DELETE,
            "/admin/api/avatars/kitchen",
            None,
            Bytes::new(),
            "admin",
        )
        .await,
    )
    .await;
    assert_eq!(s, 200);
}

#[tokio::test]
async fn media_goes_to_the_rooms_tv_and_plays_in_a_named_room() {
    let w = world().await;
    let v = converse(&w, "play some jazz", "c9").await;
    assert_eq!(v["tools"][0]["name"], "media_play");
    let calls = w.ha.calls();
    assert_eq!(calls[0]["service"], "play_media");
    assert_eq!(
        calls[0]["target"]["entity_id"], "media_player.den_tv",
        "the den has no speaker; music goes to its TV"
    );
    let r = orca_avatars::tools::run(
        &w.n,
        &w.n.store.get("den").unwrap(),
        &w.n.store.settings().find_set("Avatar"),
        "media_play",
        &json!({"kind": "music", "query": "jazz", "room": "kitchen"}),
    )
    .await;
    assert!(
        matches!(r, orca_avatars::tools::Outcome::Result(_)),
        "a named room plays at once"
    );
    let last = w.ha.calls().last().cloned().unwrap();
    assert_eq!(last["target"]["entity_id"], "media_player.kitchen");
}

#[tokio::test]
async fn dry_run_describes_ha_calls_without_making_them() {
    let w = world().await;
    let r = http::admin(
        &w.n,
        &Method::POST,
        "/admin/api/avatars/den/test",
        None,
        Bytes::from(json!({"text": "turn on the lights", "dryRun": true}).to_string()),
        "admin",
    )
    .await;
    let (s, b) = body(r).await;
    assert_eq!(s, 200);
    assert!(b.contains("Den lights on."), "{b}");
    assert!(w.ha.calls().is_empty(), "nothing reached HA");
    let audit = w.n.store.audit_rows(Some("den"), 10);
    assert!(audit.iter().any(|r| r["action"] == "ha.call.dry"));
    // a dry-run timer is not started
    http::admin(
        &w.n,
        &Method::POST,
        "/admin/api/avatars/den/test",
        None,
        Bytes::from(json!({"text": "set a timer for 5 minutes", "dryRun": true}).to_string()),
        "admin",
    )
    .await;
    assert!(w.n.timers_of("den").is_empty());
}

#[tokio::test]
async fn the_apps_tool_sets_apply_to_avatars() {
    let w = world().await;
    let cfg = std::path::PathBuf::from(w.n.store.settings().app_config_file);
    // no config.json: only the avatars' built-in sets
    assert!(w.n.app_sets().is_empty());
    std::fs::write(
        &cfg,
        json!({"tools": {"sets": {
            "Avatar": {"modes": {"ha_control": "ask"}, "unlisted": "allow"},
            "Quiet": {"modes": {"look": "allow"}, "unlisted": "off"}
        }}})
        .to_string(),
    )
    .unwrap();
    let set = w.n.find_set("avatar");
    assert_eq!(
        orca_avatars::model::tool_mode(&set, "ha_control"),
        orca_core::agent::tool_sets::ToolMode::Ask,
        "the app's Avatar set wins over the built-in one"
    );
    let r = http::admin(
        &w.n,
        &Method::GET,
        "/admin/api/avatars",
        None,
        Bytes::new(),
        "admin",
    )
    .await;
    let (_, b) = body(r).await;
    let v: Value = serde_json::from_str(&b).unwrap();
    let sets = v["settings"]["sets"]
        .as_array()
        .or(v["sets"].as_array())
        .cloned()
        .unwrap_or_default();
    let src = |n: &str| {
        sets.iter()
            .find(|s| s["name"] == n)
            .map(|s| s["source"].clone())
    };
    assert_eq!(src("Quiet"), Some(json!("app")), "{b}");
    assert_eq!(src("Avatar"), Some(json!("app")));
    assert_eq!(src("Chat only"), Some(json!("built-in")));
    // with ha_control on Ask, the fast path stands aside and nothing is switched unasked
    let before = w.ha.calls().len();
    let v = converse(&w, "turn on the lights", "s1").await;
    assert_ne!(v["timings"]["path"], "fast", "{v}");
    assert_eq!(w.ha.calls().len(), before, "{v}");
}

#[tokio::test]
async fn keep_warm_sends_a_silent_clip_to_named_stt_models() {
    let w = world().await;
    let mut last = std::collections::HashMap::new();
    assert!(
        w.n.keep_warm_once(&mut last).await.is_empty(),
        "off by default"
    );
    let mut s = w.n.store.settings();
    s.keep_warm_minutes = 5;
    w.n.store.set_settings(s).unwrap();
    let mut a = w.n.store.get("den").unwrap();
    a.stt.model = "whisper-gpu".into();
    w.n.store.update("den", a).unwrap();
    assert_eq!(
        w.n.keep_warm_once(&mut last).await,
        vec!["whisper-gpu".to_string()]
    );
    assert!(
        w.n.keep_warm_once(&mut last).await.is_empty(),
        "not again within 5 minutes"
    );
}

/// The device stream (AVATARS.md 10): speech the avatar is not named in is dropped (no turn, no
/// audit, no reply); the name anywhere makes a turn whose reply streams back as PCM; the
/// follow-up window takes the next sentence without the name; while muted nothing is heard.
#[tokio::test]
async fn device_stream_name_anywhere_follow_up_and_mute() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as M;
    let w = world().await;
    // text is kept (for an hour): even so, unaddressed speech must never reach the audit
    let mut st = w.n.store.settings();
    st.log_transcripts = true;
    st.transcript_keep = "1h".into();
    w.n.store.set_settings(st).unwrap();
    let n = w.n.clone();
    let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
        let n = n.clone();
        async move { orca_avatars::listen::upgrade(n, req).await }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(l, app).await;
    });
    // no key: refused
    let bad = tokio_tungstenite::connect_async(format!("ws://{addr}/avatars/den/stream")).await;
    assert!(bad.is_err(), "the avatar's key is needed");
    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{addr}/avatars/den/stream?key={}", w.key))
            .await
            .unwrap();
    ws.send(M::Text(
        json!({"type": "hello", "rate": 16000, "muted": false})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let speech = |ms: u32, amp: f32| -> Vec<u8> {
        (0..16 * ms)
            .flat_map(|i| ((amp * (i as f32 * 0.1178).sin()) as i16).to_le_bytes())
            .collect()
    };
    // read until a turn or `quiet` of nothing; returns (texts, audio bytes, saw turn)
    async fn read(
        ws: &mut (impl StreamExt<Item = Result<M, tokio_tungstenite::tungstenite::Error>> + Unpin),
        quiet: Duration,
    ) -> (Vec<Value>, usize, bool) {
        let (mut texts, mut audio) = (Vec::new(), 0);
        loop {
            match tokio::time::timeout(quiet, ws.next()).await {
                Ok(Some(Ok(M::Text(t)))) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    let turn = v["type"] == "turn";
                    texts.push(v);
                    if turn {
                        return (texts, audio, true);
                    }
                }
                Ok(Some(Ok(M::Binary(b)))) => audio += b.len(),
                Ok(Some(Ok(_))) => {}
                _ => return (texts, audio, false),
            }
        }
    }
    macro_rules! say {
        ($text:expr) => {{
            w.llm.stt_said.lock().unwrap().push_back($text.to_string());
            ws.send(M::Binary(speech(300, 20.0).into())).await.unwrap();
            ws.send(M::Binary(speech(1000, 8000.0).into()))
                .await
                .unwrap();
            ws.send(M::Binary(speech(900, 20.0).into())).await.unwrap();
        }};
    }
    // 1. not addressed: dropped
    say!("I told him about the film");
    let (texts, audio, turn) = read(&mut ws, Duration::from_millis(1500)).await;
    assert!(!turn && audio == 0, "{texts:?}");
    assert_eq!(w.llm.stt_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let audit =
        w.n.store
            .audit_rows(Some("den"), 50)
            .iter()
            .map(|r| r.to_string())
            .collect::<String>();
    assert!(
        !audit.contains("film") && !audit.contains("stream.turn"),
        "unaddressed speech is never logged"
    );
    // 2. the name anywhere: a turn, the reply streamed back
    say!("turn on the lights please Den");
    let (texts, audio, turn) = read(&mut ws, Duration::from_secs(5)).await;
    assert!(turn, "{texts:?}");
    assert!(audio > 0, "the reply's PCM");
    assert!(texts.iter().any(|v| v["type"] == "audio-start"));
    assert!(texts.iter().any(|v| v["state"] == "thinking"));
    let kept = w.n.store.audit_rows(Some("den"), 50);
    assert!(
        kept.iter().any(|r| r["action"] == "turn"
            && r["detail"]["heard"]
                .as_str()
                .is_some_and(|h| h.contains("lights"))),
        "an addressed turn's text is kept"
    );
    assert!(
        !kept.iter().any(|r| r.to_string().contains("film")),
        "the unaddressed sentence is still nowhere"
    );
    // 3. the follow-up window: no name needed
    // the device plays the reply first (the mic is not heard meanwhile), then the window opens
    let (texts, _, _) = read(&mut ws, Duration::from_millis(3000)).await;
    assert!(texts.iter().any(|v| v["state"] == "followup"), "{texts:?}");
    say!("and the kitchen too");
    let (texts, audio, turn) = read(&mut ws, Duration::from_secs(5)).await;
    assert!(turn && audio > 0, "{texts:?}");
    // 4. muted: nothing reaches the STT
    let before = w.llm.stt_calls.load(std::sync::atomic::Ordering::SeqCst);
    ws.send(M::Text(
        json!({"type": "mute", "muted": true}).to_string().into(),
    ))
    .await
    .unwrap();
    say!("Den are you there");
    let (texts, audio, turn) = read(&mut ws, Duration::from_millis(1500)).await;
    assert!(!turn && audio == 0);
    assert!(texts.iter().any(|v| v["state"] == "muted"), "{texts:?}");
    assert_eq!(
        w.llm.stt_calls.load(std::sync::atomic::Ordering::SeqCst),
        before
    );
    w.llm.stt_said.lock().unwrap().clear();
}

/// The avatar must not hear itself (echo.rs). With always-listening on (the live loop of
/// 2026-11-30: it answered "okay" to its own "Okay"), its own reply coming back through the mic,
/// even with its name in it, makes no turn; a lone filler word makes no turn; while an
/// announcement plays the mic is not even transcribed; and normal speech after the tail works.
#[tokio::test]
async fn device_stream_never_answers_its_own_voice() {
    use futures_util::{SinkExt, StreamExt};
    use std::sync::atomic::Ordering::SeqCst;
    use tokio_tungstenite::tungstenite::Message as M;
    let w = world().await;
    let mut st = w.n.store.settings();
    st.log_transcripts = true;
    st.transcript_keep = "1h".into();
    w.n.store.set_settings(st).unwrap();
    let mut a = w.n.store.get("den").unwrap();
    a.listening.always = true;
    w.n.store.update("den", a).unwrap();
    let n = w.n.clone();
    let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
        let n = n.clone();
        async move { orca_avatars::listen::upgrade(n, req).await }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(l, app).await;
    });
    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{addr}/avatars/den/stream?key={}", w.key))
            .await
            .unwrap();
    ws.send(M::Text(
        json!({"type": "hello", "rate": 16000, "muted": false})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let speech = |ms: u32, amp: f32| -> Vec<u8> {
        (0..16 * ms)
            .flat_map(|i| ((amp * (i as f32 * 0.1178).sin()) as i16).to_le_bytes())
            .collect()
    };
    async fn read(
        ws: &mut (impl StreamExt<Item = Result<M, tokio_tungstenite::tungstenite::Error>> + Unpin),
        quiet: Duration,
    ) -> (Vec<Value>, usize, bool) {
        let (mut texts, mut audio) = (Vec::new(), 0);
        loop {
            match tokio::time::timeout(quiet, ws.next()).await {
                Ok(Some(Ok(M::Text(t)))) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    let turn = v["type"] == "turn";
                    texts.push(v);
                    if turn {
                        return (texts, audio, true);
                    }
                }
                Ok(Some(Ok(M::Binary(b)))) => audio += b.len(),
                Ok(Some(Ok(_))) => {}
                _ => return (texts, audio, false),
            }
        }
    }
    macro_rules! say {
        ($text:expr) => {{
            w.llm.stt_said.lock().unwrap().push_back($text.to_string());
            ws.send(M::Binary(speech(300, 20.0).into())).await.unwrap();
            ws.send(M::Binary(speech(1000, 8000.0).into()))
                .await
                .unwrap();
            ws.send(M::Binary(speech(900, 20.0).into())).await.unwrap();
        }};
    }
    let turns = || {
        w.n.store
            .audit_rows(Some("den"), 200)
            .iter()
            .filter(|r| r["action"] == "stream.turn")
            .count()
    };
    // a real question: a turn, and the reply is what the avatar said
    say!("what is the temperature in here");
    let (texts, audio, turn) = read(&mut ws, Duration::from_secs(5)).await;
    assert!(turn && audio > 0, "{texts:?}");
    let said =
        w.n.store
            .audit_rows(Some("den"), 50)
            .iter()
            .find(|r| r["action"] == "turn")
            .and_then(|r| r["detail"]["said"].as_str().map(str::to_string))
            .expect("the reply's text is kept");
    assert!(!said.is_empty());
    // let the device "play" it (the mic is gated meanwhile)
    let _ = read(&mut ws, Duration::from_millis(3000)).await;
    let before = turns();
    // 1. its own reply comes back through the mic: no turn
    say!(said.clone());
    let (texts, audio, turn) = read(&mut ws, Duration::from_millis(2500)).await;
    assert!(
        !turn && audio == 0,
        "its own reply is not a question: {texts:?}"
    );
    // 2. its own reply with its name in it (name-anywhere must not fire)
    w.n.echo.said("den", "Den here, the lights are on now.");
    say!("den here the lights are on now");
    let (texts, audio, turn) = read(&mut ws, Duration::from_millis(2500)).await;
    assert!(!turn && audio == 0, "its name in its own voice: {texts:?}");
    // 3. a lone filler word (what STT makes of noise), with always-listening on: no turn
    say!("you");
    let (texts, audio, turn) = read(&mut ws, Duration::from_millis(2500)).await;
    assert!(!turn && audio == 0, "{texts:?}");
    assert_eq!(turns(), before, "no turns from its own voice or noise");
    // 4. an announcement is playing in the room: the mic is not even transcribed
    let stt = w.llm.stt_calls.load(SeqCst);
    w.n.echo.playing_until(
        "den",
        std::time::Instant::now() + Duration::from_millis(1500),
    );
    say!("the washing machine has finished");
    let (_, audio, turn) = read(&mut ws, Duration::from_millis(1500)).await;
    assert!(!turn && audio == 0);
    assert_eq!(w.llm.stt_calls.load(SeqCst), stt, "gated while it plays");
    w.llm.stt_said.lock().unwrap().clear();
    // 5. after the tail, normal speech still works
    tokio::time::sleep(Duration::from_millis(800)).await;
    say!("turn on the kitchen light");
    let (texts, audio, turn) = read(&mut ws, Duration::from_secs(5)).await;
    assert!(turn && audio > 0, "normal speech after the tail: {texts:?}");
    assert_eq!(turns(), before + 1);
    w.llm.stt_said.lock().unwrap().clear();
}

/// Proactive speech (presence.rs): `room: "occupied"` speaks where people are (the kitchen's
/// person sensor, not its dog sensor) on that room's speaker; a dry run works it all out and
/// says nothing; with nobody about it is the avatar's own room.
#[tokio::test]
async fn trigger_speaks_where_people_are_and_dry_runs_say_nothing() {
    let w = world().await;
    let trig = |b: Value| {
        let n = w.n.clone();
        let key = w.key.clone();
        async move {
            let (s, b) = body(
                http::public(
                    &n,
                    &Method::POST,
                    "/avatars/den/trigger",
                    &auth(&key),
                    Bytes::from(b.to_string()),
                    "ha",
                )
                .await,
            )
            .await;
            assert_eq!(s, 200, "{b}");
            serde_json::from_str::<Value>(&b).unwrap()
        }
    };
    // nobody about (the dog does not count): the den
    let v = trig(
        json!({"prompt": "The washing machine has finished.", "room": "occupied", "dryRun": true}),
    )
    .await;
    assert_eq!(v["rooms"][0]["area"], "den", "{v}");
    assert_eq!(v["rooms"][0]["dryRun"], true);
    assert!(
        w.ha.calls()
            .iter()
            .all(|c| c["service"] != "announce" && c["service"] != "play_media"),
        "a dry run says nothing"
    );
    // someone in the kitchen
    w.ha.set_state("binary_sensor.kitchen_person_occupancy", "on");
    for _ in 0..50 {
        if w.n.ha().view().entities["binary_sensor.kitchen_person_occupancy"].state == "on" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let v = trig(
        json!({"prompt": "The washing machine has finished.", "room": "occupied", "dryRun": true}),
    )
    .await;
    assert_eq!(v["rooms"][0]["area"], "kitchen", "{v}");
    assert_eq!(v["rooms"][0]["speaker"], "media_player.kitchen");
    assert!(!v["text"].as_str().unwrap_or("").is_empty());
    let audit = w.n.store.audit_rows(Some("den"), 50);
    assert!(audit.iter().any(|r| r["action"] == "proactive.dry"));
    // for real: played on the kitchen speaker as an announcement
    let v = trig(json!({"prompt": "The washing machine has finished.", "room": "occupied"})).await;
    assert_eq!(v["rooms"][0]["ok"], true, "{v}");
    let calls = w.ha.calls();
    let play = calls
        .iter()
        .find(|c| c["service"] == "play_media")
        .expect("played");
    assert_eq!(play["target"]["entity_id"], "media_player.kitchen");
    assert_eq!(play["service_data"]["announce"], true);
    // the presence view
    let (s, b) = body(
        http::admin(
            &w.n,
            &Method::GET,
            "/admin/api/avatars/presence",
            None,
            Bytes::new(),
            "admin",
        )
        .await,
    )
    .await;
    assert_eq!(s, 200, "{b}");
    assert!(
        b.contains("kitchen_person_occupancy") && !b.contains("dog_occupancy\""),
        "{b}"
    );
}

/// The Avatars tab's save: the page PUTs the avatar as the summary gave it (urls and all); the
/// change is in the next summary and survives a restart (the store reopened from its files). The
/// summary also gives the Voice PE stream URL for the ESPHome secret.
#[tokio::test]
async fn an_admin_save_sticks_across_a_summary_and_a_restart() {
    let w = world().await;
    let summary = |n: Arc<Nyarlathotep>| async move {
        let (s, b) = body(
            http::admin(
                &n,
                &Method::GET,
                "/admin/api/avatars",
                None,
                Bytes::new(),
                "admin",
            )
            .await,
        )
        .await;
        assert_eq!(s, 200, "{b}");
        let v: Value = serde_json::from_str(&b).unwrap();
        v["avatars"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == "den")
            .cloned()
            .unwrap()
    };
    let mut den = summary(w.n.clone()).await;
    assert_eq!(
        den["urls"]["stream"],
        "ws://router.test:8010/avatars/den/stream?key=<key>"
    );
    let was = den["listening"]["followUpSeconds"].as_u64().unwrap();
    den["listening"]["followUpSeconds"] = json!(was + 1);
    let (s, b) = body(
        http::admin(
            &w.n,
            &Method::PUT,
            "/admin/api/avatars/den",
            None,
            Bytes::from(den.to_string()),
            "admin",
        )
        .await,
    )
    .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(
        summary(w.n.clone()).await["listening"]["followUpSeconds"],
        json!(was + 1)
    );
    let again =
        Nyarlathotep::open(Some(&w._dir.path().join("avatars")), "http://127.0.0.1:9").unwrap();
    assert_eq!(
        again.store.get("den").unwrap().listening.follow_up_seconds as u64,
        was + 1
    );
    assert!(again.store.check_key("den", &w.key), "the key is kept");
}

/// The Recent turns panel reads the audit, so turns are still there after a restart; what was
/// heard and said is in them only when the settings keep transcripts.
#[tokio::test]
async fn recent_turns_come_from_the_audit_and_survive_a_restart() {
    let w = world().await;
    let recent = |n: Arc<Nyarlathotep>| async move {
        let (s, b) = body(
            http::admin(
                &n,
                &Method::GET,
                "/admin/api/avatars/den",
                None,
                Bytes::new(),
                "admin",
            )
            .await,
        )
        .await;
        assert_eq!(s, 200, "{b}");
        let v: Value = serde_json::from_str(&b).unwrap();
        v["recent"].as_array().unwrap().clone()
    };
    converse(&w, "turn on the lights", "c1").await;
    let r = recent(w.n.clone()).await;
    assert_eq!(r.len(), 1);
    assert_eq!(r[0]["path"], "fast");
    assert!(
        r[0]["heard"].is_null(),
        "no text unless transcripts are kept"
    );
    let mut s = w.n.store.settings();
    s.log_transcripts = true;
    w.n.store.set_settings(s).unwrap();
    converse(&w, "turn off the lights", "c2").await;
    let r = recent(w.n.clone()).await;
    assert_eq!(r.len(), 2, "oldest first");
    assert_eq!(r[1]["heard"], "turn off the lights");
    assert!(r[1]["said"].as_str().is_some_and(|t| !t.is_empty()));
    assert!(r[1]["who"].is_string());
    let again =
        Nyarlathotep::open(Some(&w._dir.path().join("avatars")), "http://127.0.0.1:9").unwrap();
    assert_eq!(recent(again).await.len(), 2, "kept across a restart");
}

/// A rule's `look` (the doorbell rule's camera.drive_camera) is the camera its turn looks
/// through, never the avatar's own room camera; a trigger's `look` likewise; without one, the
/// room camera. The audit names the camera.
#[tokio::test]
async fn a_rules_look_uses_the_rules_camera_not_the_room_camera() {
    let w = world().await;
    let v = orca_avatars::presence::speak_proactively(
        &w.n,
        "den",
        "The doorbell was pressed. Tell them who is there.",
        json!({"entity": "binary_sensor.drive_camera_person_occupancy", "look": "camera.drive_camera"}),
        "own",
        true,
        "rule: someone at the front",
    )
    .await
    .unwrap();
    assert!(v["text"].as_str().is_some_and(|t| !t.is_empty()), "{v}");
    assert_eq!(
        *w.ha.frames.lock().unwrap(),
        vec!["camera.drive_camera".to_string()]
    );
    let look =
        w.n.store
            .audit_rows(Some("den"), 50)
            .into_iter()
            .find(|r| r["action"] == "look")
            .unwrap();
    assert_eq!(look["detail"]["entity"], "camera.drive_camera");
    assert_eq!(
        w.n.store.get("den").unwrap().camera.entity,
        "camera.den_camera",
        "the avatar is unchanged"
    );

    // the trigger webhook's `look`
    w.ha.frames.lock().unwrap().clear();
    let (s, b) = body(
        http::public(
            &w.n,
            &Method::POST,
            "/avatars/den/trigger",
            &auth(&w.key),
            Bytes::from(json!({"prompt": "The doorbell was pressed. Tell them who is there.", "look": "camera.drive_camera", "dryRun": true}).to_string()),
            "ha",
        )
        .await,
    )
    .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(
        *w.ha.frames.lock().unwrap(),
        vec!["camera.drive_camera".to_string()]
    );

    // no `look`: the room camera
    w.ha.frames.lock().unwrap().clear();
    orca_avatars::presence::speak_proactively(
        &w.n,
        "den",
        "The doorbell was pressed. Tell them who is there.",
        json!({}),
        "own",
        true,
        "test",
    )
    .await
    .unwrap();
    assert_eq!(
        *w.ha.frames.lock().unwrap(),
        vec!["camera.den_camera".to_string()]
    );
}

/// The retention end to end: with 1 hour, a turn's text shows in Recent turns; once older than
/// that, the sweep removes it (Recent turns says textExpired, the timings stay), and a restart's
/// startup sweep does it without being asked.
#[tokio::test]
async fn transcript_retention_keeps_then_expires_and_the_startup_sweep_runs() {
    let w = world().await;
    let mut st = w.n.store.settings();
    st.log_transcripts = true;
    st.transcript_keep = "1h".into();
    w.n.store.set_settings(st).unwrap();
    converse(&w, "turn on the lights", "c1").await;
    let recent = |n: Arc<Nyarlathotep>| async move {
        let (_, b) = body(
            http::admin(
                &n,
                &Method::GET,
                "/admin/api/avatars/den",
                None,
                Bytes::new(),
                "admin",
            )
            .await,
        )
        .await;
        serde_json::from_str::<Value>(&b).unwrap()["recent"]
            .as_array()
            .unwrap()
            .clone()
    };
    let r = recent(w.n.clone()).await;
    assert_eq!(
        r[0]["heard"], "turn on the lights",
        "kept while inside the hour"
    );
    // an hour and a bit later
    let later = chrono::Utc::now() + chrono::Duration::minutes(61);
    assert_eq!(
        w.n.store
            .expire_text(w.n.store.settings().text_keep(), later),
        1
    );
    let r = recent(w.n.clone()).await;
    assert!(r[0]["heard"].is_null() && r[0]["said"].is_null());
    assert_eq!(r[0]["textExpired"], true);
    assert!(r[0]["totalMs"].is_number(), "the timings stay");

    // a turn whose hour has passed while the router was down: the startup sweep takes it
    converse(&w, "turn off the lights", "c2").await;
    let file = w._dir.path().join("avatars").join("audit.jsonl");
    let text = std::fs::read_to_string(&file).unwrap();
    let old = (chrono::Utc::now() - chrono::Duration::hours(2))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    let text: String = text
        .lines()
        .map(|l| {
            let mut v: Value = serde_json::from_str(l).unwrap();
            if v["detail"]["heard"] == "turn off the lights" {
                v["at"] = json!(old);
            }
            format!(
                "{v}
"
            )
        })
        .collect();
    std::fs::write(&file, text).unwrap();
    let again =
        Nyarlathotep::open(Some(&w._dir.path().join("avatars")), "http://127.0.0.1:9").unwrap();
    again.start_background();
    let mut gone = false;
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        if !std::fs::read_to_string(&file)
            .unwrap()
            .contains("turn off the lights")
        {
            gone = true;
            break;
        }
    }
    assert!(
        gone,
        "the startup sweep removed the expired text from the file"
    );
}
