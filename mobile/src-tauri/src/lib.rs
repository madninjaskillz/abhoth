//! The Abhoth Android app (D160, `docs/design/SESSION-SYNC.md` "The phone"). Router only: no
//! local engines. The window shows the web UI host's own client through [`proxy`], which adds
//! this device's key (Sign in with Abhoth), so chat with the router's models, shared sessions,
//! media tools and Sothoth admin are the host's pages at phone width.
//!
//! Links to other sites (a release's APK, docs) open in the system browser; the hub's own pages
//! (the sign-in) open in the window.

pub mod device;
pub mod proxy;

#[cfg(feature = "app")]
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
#[cfg(feature = "app")]
use tauri_plugin_opener::OpenerExt;

/// The page before sign-in (served by [`proxy`] at `/` while there is no key).
pub const CONNECT_PAGE: &str = include_str!("connect.html");

#[cfg(feature = "app")]
/// Runs in every page of the window: tells the client it is in the app, and offers a newer APK
/// (once per start) on the app's own pages.
fn init_script(port: u16, version: &str) -> String {
    format!(
        r#"(function () {{
  window.abhothApp = {{ platform: "android", version: "{version}" }};
  if (location.origin !== "http://127.0.0.1:{port}") return;
  if (sessionStorage.getItem("abhoth.updateChecked")) return;
  sessionStorage.setItem("abhoth.updateChecked", "1");
  window.addEventListener("load", function () {{
    fetch("/local/update").then(function (r) {{ return r.ok ? r.json() : null; }}).then(function (u) {{
      if (!u || !u.newer || !u.url) return;
      var b = document.createElement("a");
      b.href = u.url;
      b.textContent = "Abhoth " + u.latest + " is out: tap to download the update";
      b.setAttribute("data-testid", "app-update");
      b.style.cssText = "position:fixed;left:8px;right:8px;bottom:8px;z-index:99999;padding:10px 14px;border-radius:8px;background:#7c3aed;color:#fff;font:14px system-ui;text-align:center;text-decoration:none;box-shadow:0 2px 8px rgba(0,0,0,.3)";
      document.body.appendChild(b);
    }}).catch(function () {{}});
  }});
}})();"#
    )
}

#[cfg(feature = "app")]
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            let version = app.package_info().version.to_string();
            let platform = if cfg!(target_os = "android") {
                "android"
            } else {
                std::env::consts::OS
            };
            let local = tauri::async_runtime::block_on(proxy::start(&dir, &version, platform))?;
            let home = format!("http://127.0.0.1:{}", local.port);
            let entry = format!("{home}/local/enter?t={}", local.secret);
            let opener = app.handle().clone();
            WebviewWindowBuilder::new(app, "main", WebviewUrl::External(entry.parse()?))
                .title("Abhoth")
                .initialization_script(init_script(local.port, &version))
                .on_navigation(move |url| {
                    // The app's own pages, and the hub's pages for the sign-in, stay here.
                    let hub = local.hub_origin();
                    let o = url.origin().ascii_serialization();
                    if o == home || hub.as_deref() == Some(o.as_str()) || url.scheme() == "about" {
                        return true;
                    }
                    if matches!(url.scheme(), "http" | "https") {
                        let _ = opener.opener().open_url(url.as_str(), None::<&str>);
                    }
                    false
                })
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("the Abhoth app failed to start");
}
