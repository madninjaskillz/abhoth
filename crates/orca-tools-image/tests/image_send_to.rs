//! "Send images to" in router mode (D156 3.5): a custom image server (`imageGen` on, at an
//! address of its own) is kept until the user picks otherwise; with it off the image tool goes
//! to the Sothoth Router with the router key; a Local Engine pick (`local:<id>`) goes to that
//! engine. Its own test binary: it sets the process-wide Local Engines and preferences.

use std::collections::BTreeMap;
use std::sync::Arc;

use orca_core::config::{ImageGenerationConfig, LmStudioConfig};
use orca_core::media_route::{self, LocalEngine, LocalMedia};
use orca_tools_image::generate::resolve;

struct Engines;
impl LocalMedia for Engines {
    fn available(&self, kind: &str) -> bool {
        kind == "image"
    }
    fn resolve(&self, kind: &str, _model: Option<&str>) -> Result<LocalEngine, String> {
        let id = orca_core::engine_prefs::local_engine(kind).unwrap_or_else(|| "pc-images".into());
        Ok(LocalEngine {
            id,
            url: "http://127.0.0.1:7860/v1".into(),
            api: "openai-images".into(),
            key: None,
            model: Some("local-model".into()),
            timeout_seconds: None,
            uncensored_model: None,
        })
    }
}

#[test]
fn router_mode_sends_images_where_the_user_picked() {
    let lm = LmStudioConfig {
        connection: Some("router".into()),
        base_url: "http://router.example:8010/v1".into(),
        api_key: "abk_placeholder".into(),
        ..LmStudioConfig::default()
    };
    let shim = ImageGenerationConfig {
        enabled: true,
        base_url: "http://image-host.example:8189/v1".into(),
        ..ImageGenerationConfig::default()
    };
    // a custom server set before: kept (flagged in Settings, never changed by itself)
    let r = resolve(&shim, Some(&lm)).unwrap();
    assert_eq!(r.config.base_url, "http://image-host.example:8189/v1");
    // "Sothoth Router": imageGen off
    let off = ImageGenerationConfig {
        enabled: false,
        ..shim.clone()
    };
    let r = resolve(&off, Some(&lm)).unwrap();
    assert_eq!(r.config.base_url, "http://router.example:8010/v1");
    assert_eq!(r.config.api_key, "abk_placeholder");
    assert!(r.config.enabled);
    // a Local Engine: that engine, also in router mode
    media_route::set_local(Arc::new(Engines));
    orca_core::engine_prefs::update(&BTreeMap::from([(
        "image".to_string(),
        Some("local:pc-images".to_string()),
    )]))
    .unwrap();
    let r = resolve(&off, Some(&lm)).unwrap();
    assert_eq!(r.config.base_url, "http://127.0.0.1:7860/v1");
    assert_eq!(r.local.as_deref(), Some("pc-images"));
    // back to the router
    orca_core::engine_prefs::update(&BTreeMap::from([("image".to_string(), None)])).unwrap();
    let r = resolve(&off, Some(&lm)).unwrap();
    assert_eq!(r.config.base_url, "http://router.example:8010/v1");
}
