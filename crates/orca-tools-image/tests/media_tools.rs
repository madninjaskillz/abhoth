//! `speak`, `transcribe` and `make_music` against Local Engines (`media_route::LocalMedia`):
//! each goes to the kind's engine with its API's request shape and key, and says which engine
//! did it; an engine whose API the tool can't call directly is refused with a reason.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::http::HeaderMap;
use axum::routing::post;
use orca_abstractions::{Tool, ToolContext};
use orca_core::config::LmStudioConfig;
use orca_core::media_route::{self, LocalEngine, LocalMedia};
use orca_tools_image::{MakeMusicTool, SpeakTool, TranscribeTool};
use serde_json::{Value, json};

type Seen = Arc<Mutex<Vec<(String, String, String)>>>;

fn recorder(
    path: &'static str,
    seen: Seen,
    ct: &'static str,
    answer: &'static [u8],
) -> axum::routing::MethodRouter {
    post(move |h: HeaderMap, b: Bytes| {
        let seen = seen.clone();
        async move {
            let auth = h
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            seen.lock().unwrap().push((
                path.to_string(),
                auth,
                String::from_utf8_lossy(&b).to_string(),
            ));
            ([("content-type", ct)], answer.to_vec())
        }
    })
}

async fn engine(seen: Seen) -> SocketAddr {
    let app = Router::new()
        .route(
            "/v1/audio/speech",
            recorder("speech", seen.clone(), "audio/mpeg", b"MP3"),
        )
        .route(
            "/v1/audio/transcriptions",
            recorder(
                "stt",
                seen.clone(),
                "application/json",
                b"{\"text\":\"hello there\"}",
            ),
        )
        .route(
            "/generate",
            recorder("music", seen.clone(), "audio/mpeg", b"SONG"),
        )
        .route(
            "/v1/images/generations",
            recorder(
                "image",
                seen.clone(),
                "application/json",
                b"{\"data\":[{\"b64_json\":\"UE5H\"}]}",
            ),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    a
}

struct Engines(SocketAddr);
impl LocalMedia for Engines {
    fn available(&self, _: &str) -> bool {
        true
    }
    fn resolve(&self, kind: &str, model: Option<&str>) -> Result<LocalEngine, String> {
        let (id, url, api) = match kind {
            "tts" => ("kokoro", format!("http://{}/v1", self.0), "openai-speech"),
            "stt" => ("whisper", format!("http://{}/v1", self.0), "openai-stt"),
            "music" => ("sa3", format!("http://{}", self.0), "sa3"),
            "image" => ("img", format!("http://{}/v1", self.0), "openai-images"),
            _ => return Err("none".into()),
        };
        Ok(LocalEngine {
            id: id.into(),
            url,
            api: api.into(),
            key: (kind == "tts").then(|| "placeholder-key".into()),
            model: model
                .map(String::from)
                .or((kind == "image").then(|| "image-model".into())),
            timeout_seconds: Some(30),
            uncensored_model: None,
        })
    }
}

struct Wyoming;
impl LocalMedia for Wyoming {
    fn available(&self, _: &str) -> bool {
        true
    }
    fn resolve(&self, _: &str, _: Option<&str>) -> Result<LocalEngine, String> {
        Ok(LocalEngine {
            id: "piper".into(),
            url: "tcp://127.0.0.1:10200".into(),
            api: "wyoming".into(),
            key: None,
            model: None,
            timeout_seconds: None,
            uncensored_model: None,
        })
    }
}

// One test: the resolver is process-wide.
#[tokio::test]
async fn media_tools_call_the_kinds_local_engine() {
    let seen: Seen = Default::default();
    let a = engine(seen.clone()).await;
    media_route::set_local(Arc::new(Engines(a)));
    let lm = LmStudioConfig::default();
    let work = tempfile::tempdir().unwrap();
    let ctx = ToolContext::new(work.path());
    let out = |n: &str| work.path().join(n).display().to_string();

    let r = SpeakTool { lm: lm.clone() }
        .execute(
            &json!({"text": "Good evening", "voice": "bm_fable", "save_path": out("s.mp3")}),
            &ctx,
        )
        .await;
    assert!(!r.is_error, "{}", r.content);
    assert!(
        r.content.contains("Served by: kokoro (Local Engines)"),
        "{}",
        r.content
    );
    assert_eq!(std::fs::read(work.path().join("s.mp3")).unwrap(), b"MP3");

    let wav = work.path().join("in.wav");
    std::fs::write(&wav, b"RIFFdata").unwrap();
    let r = TranscribeTool { lm: lm.clone() }
        .execute(
            &json!({"path": wav.display().to_string(), "language": "en"}),
            &ctx,
        )
        .await;
    assert!(!r.is_error, "{}", r.content);
    assert!(r.content.starts_with("hello there"), "{}", r.content);

    let r = MakeMusicTool { lm: lm.clone() }
        .execute(
            &json!({"prompt": "calm piano", "seconds": 20, "save_path": out("m.mp3")}),
            &ctx,
        )
        .await;
    assert!(!r.is_error, "{}", r.content);
    assert_eq!(std::fs::read(work.path().join("m.mp3")).unwrap(), b"SONG");

    let s = seen.lock().unwrap().clone();
    assert_eq!(s[0].0, "speech");
    assert_eq!(s[0].1, "Bearer placeholder-key");
    let body: Value = serde_json::from_str(&s[0].2).unwrap();
    assert_eq!(body["input"], "Good evening");
    assert_eq!(body["voice"], "bm_fable");
    assert_eq!(s[1].0, "stt");
    assert_eq!(s[1].1, "", "no key: no Authorization");
    assert!(s[1].2.contains("name=\"language\"") && s[1].2.contains("RIFFdata"));
    assert_eq!(s[2].0, "music");
    let body: Value = serde_json::from_str(&s[2].2).unwrap();
    assert_eq!(
        body,
        json!({"prompt": "calm piano", "seconds": 20, "wait": true})
    );

    // generate_image: imageGen off, but an image engine is exposed: it goes there
    let img =
        orca_tools_image::GenerateImageTool::new(Default::default(), None).with_connection(&lm);
    let r = img
        .execute(
            &json!({"prompt": "a cube", "save_path": out("i.png")}),
            &ctx,
        )
        .await;
    assert!(!r.is_error, "{}", r.content);
    assert!(
        r.content.contains("Served by: img (Local Engines)"),
        "{}",
        r.content
    );
    assert_eq!(std::fs::read(work.path().join("i.png")).unwrap(), b"PNG");
    let s = seen.lock().unwrap().clone();
    let body: Value = serde_json::from_str(&s[3].2).unwrap();
    assert_eq!(body["model"], "image-model");

    // a Wyoming engine: only through a router for now, and the tool says so
    media_route::set_local(Arc::new(Wyoming));
    let r = SpeakTool { lm }.execute(&json!({"text": "x"}), &ctx).await;
    assert!(r.is_error);
    assert!(
        r.content.contains("piper") && r.content.contains("wyoming"),
        "{}",
        r.content
    );
}
