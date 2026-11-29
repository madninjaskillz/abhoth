//! "Send images to" (Settings → Tools → generate_image, and Agent & tools → Image tool): in
//! router mode a custom image server left over from before (the retired :8189 image shim, or
//! one that doesn't answer) is flagged, never changed by itself; "Use Sothoth Router instead"
//! turns `imageGen.enabled` off, and the image tool then goes to the router.

mod common;

use common::{FakeSession, Host};
use orca_core::config::ConfigManager;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

async fn target(h: &Host) -> Value {
    let r = h
        .api(Method::GET, "/api/image-target")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    r.json().await.unwrap()
}

/// A loopback port nothing listens on.
fn closed_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_leftover_image_server_in_router_mode_is_flagged_and_the_router_is_one_click_away() {
    let home = tempfile::tempdir().unwrap();
    let mut m = ConfigManager::new(Some(home.path()));
    m.config.lm_studio.connection = Some("router".into());
    m.config.lm_studio.base_url = format!("http://127.0.0.1:{}/v1", closed_port());
    m.config.lm_studio.api_key = "abk_placeholder".into();
    m.config.image_gen.enabled = true;
    m.config.image_gen.base_url = "http://image-host.invalid:8189/v1".into();
    m.save().unwrap();
    let before = std::fs::read_to_string(home.path().join("config.json")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let hp = home.path().to_path_buf();
    let h = Host::start_with(FakeSession::new(dir.path()), move |o| {
        o.config_home = Some(hp);
    })
    .await;

    // the retired shim: flagged, and config.json is left as it is
    let v = target(&h).await;
    assert_eq!(v["mode"], "router");
    assert_eq!(v["sendTo"], "custom");
    assert_eq!(v["custom"]["url"], "http://image-host.invalid:8189/v1");
    assert_eq!(v["problem"]["kind"], "retired", "{v}");
    assert_eq!(
        std::fs::read_to_string(home.path().join("config.json")).unwrap(),
        before,
        "nothing is changed by itself"
    );

    // a custom server that doesn't answer
    let r = h
        .api(Method::PUT, "/api/settings")
        .json(&json!({"key": "imageGen.baseUrl", "value": format!("http://127.0.0.1:{}/v1", closed_port())}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK, "{}", r.text().await.unwrap());
    let v = target(&h).await;
    assert_eq!(v["problem"]["kind"], "unreachable", "{v}");

    // "Use Sothoth Router instead": imageGen off (an older version reads it the same way)
    let r = h
        .api(Method::PUT, "/api/settings")
        .json(&json!({"key": "imageGen.enabled", "value": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let v = target(&h).await;
    assert_eq!(v["sendTo"], "router");
    assert!(v["problem"].is_null(), "{v}");
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(home.path().join("config.json")).unwrap())
            .unwrap();
    assert_eq!(saved["imageGen"]["enabled"], false);
    assert_eq!(saved["lmStudio"]["connection"], "router");
}

#[test]
fn only_port_8189_is_the_retired_shim() {
    use orca_webui::engine_choices::retired_image_shim;
    assert!(retired_image_shim("http://deepthought:8189/v1"));
    assert!(retired_image_shim("http://10.0.0.5:8189"));
    assert!(!retired_image_shim("http://deepthought:8010/v1"));
    assert!(!retired_image_shim("http://localhost:7860/v1"));
    assert!(!retired_image_shim("not a url"));
}
