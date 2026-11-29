//! End to end: the agent's `speak` tool through a Sothoth Router with two fake OpenAI speech
//! engines. The user's TTS engine choice (`engine_prefs`) goes as `x-abhoth-prefer` (no tool
//! parameter), the router honours it, and the tool says who served it.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::routing::post;
use orca_abstractions::{Tool, ToolContext};
use orca_core::config::LmStudioConfig;
use orca_core::engine_prefs;
use orca_router::bridges::Hub;
use orca_router::config::{RouterConfig, Snapshot};
use orca_router::control::schema::ControlConfig;
use orca_tools_image::SpeakTool;
use serde_json::{Value, json};

async fn serve(app: Router) -> SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(l, app.into_make_service_with_connect_info::<SocketAddr>())
            .await
            .unwrap()
    });
    a
}

/// An OpenAI speech engine answering `<name>:<input>` as audio/mpeg.
async fn speech_engine(name: &'static str) -> SocketAddr {
    serve(Router::new().route(
        "/v1/audio/speech",
        post(move |b: Bytes| async move {
            let v: Value = serde_json::from_slice(&b).unwrap_or_default();
            (
                [("content-type", "audio/mpeg")],
                format!("{name}:{}", v["input"].as_str().unwrap_or("")),
            )
        }),
    ))
    .await
}

#[tokio::test]
async fn speak_sends_the_users_engine_choice_through_the_router() {
    let home = tempfile::tempdir().unwrap();
    engine_prefs::init(home.path());
    let a = speech_engine("a").await;
    let b = speech_engine("b").await;
    let c: ControlConfig = toml::from_str(&format!(
        r#"
        version = 1
        [servers.one]
        host = "127.0.0.1"
        [servers.two]
        host = "127.0.0.1"
        [cards.A1]
        server = "one"
        gpu_uuid = "GPU-a"
        engines = {{ tts = ["kokoro"] }}
        [cards.B1]
        server = "two"
        gpu_uuid = "GPU-b"
        engines = {{ tts = ["kokoro"] }}
        [engines.kokoro]
        driver = "external"
        media_api = "openai-speech"
        port = {{ A1 = {}, B1 = {} }}
        "#,
        a.port(),
        b.port()
    ))
    .unwrap();
    let d = tempfile::tempdir().unwrap();
    let st = orca_router::state::AppState::new(
        Snapshot::build(RouterConfig::default(), None).unwrap(),
        None,
    );
    st.bridges.set(Hub::new(d.path(), Arc::new(c))).ok();
    let r = serve(orca_router::server::app(
        st,
        orca_router::server::Mode::Gateway,
    ))
    .await;

    let tool = SpeakTool {
        lm: LmStudioConfig {
            base_url: format!("http://{r}/v1"),
            connection: Some("router".into()),
            ..Default::default()
        },
    };
    let work = tempfile::tempdir().unwrap();
    let ctx = ToolContext::new(work.path());
    let out = |n: &str| work.path().join(n).display().to_string();

    let res = tool
        .execute(&json!({"text": "Hello", "save_path": out("1.mp3")}), &ctx)
        .await;
    assert!(!res.is_error, "{}", res.content);
    assert!(
        res.content.contains("Served by: kokoro on one"),
        "{}",
        res.content
    );
    assert_eq!(
        std::fs::read(work.path().join("1.mp3")).unwrap(),
        b"a:Hello"
    );

    let mut ch = std::collections::BTreeMap::new();
    ch.insert("tts".to_string(), Some("two/B1/kokoro".to_string()));
    engine_prefs::update(&ch).unwrap();
    let res = tool
        .execute(&json!({"text": "Again", "save_path": out("2.mp3")}), &ctx)
        .await;
    assert!(!res.is_error, "{}", res.content);
    assert!(
        res.content.contains("on two, card B1 (preferred: hit)"),
        "{}",
        res.content
    );
    assert_eq!(
        std::fs::read(work.path().join("2.mp3")).unwrap(),
        b"b:Again"
    );
    // no engine parameter: the choice is the user's, not the model's
    let schema = tool.parameter_schema().to_string();
    assert!(
        !schema.contains("\"engine\"") && !schema.contains("prefer"),
        "{schema}"
    );
}
