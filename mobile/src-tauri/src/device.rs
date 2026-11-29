//! This device's sign-in at the web UI host (D160): the hub's address and the device key, kept in
//! the app's private data folder, and the "Sign in with Abhoth" steps (the public device client,
//! PKCE S256, this app's loopback callback). The shapes match `orca_core::sync`.

use std::path::{Path, PathBuf};

use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const DEVICE_CLIENT_ID: &str = "abhoth-device";
pub const DEVICE_TOKEN_PATH: &str = "/api/oauth/device-token";
pub const CALLBACK_PATH: &str = "/sso/device-callback";
pub const AUTHORIZE_PAGE: &str = "/oauth/authorize";
/// The phone's push registration at the hub (`orca_core::sync::PUSH_REGISTER_PATH`).
pub const PUSH_REGISTER_PATH: &str = "/api/push/register";

/// What the app keeps (`device.json`, in the app's own data folder).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Saved {
    pub hub: Option<String>,
    pub key: Option<String>,
    pub key_id: Option<i64>,
    pub username: Option<String>,
    pub device_name: Option<String>,
}

pub struct Store {
    file: PathBuf,
}

impl Store {
    pub fn new(dir: &Path) -> Self {
        Self {
            file: dir.join("device.json"),
        }
    }

    pub fn load(&self) -> Saved {
        std::fs::read(&self.file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, s: &Saved) -> std::io::Result<()> {
        if let Some(d) = self.file.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = self.file.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(s).unwrap_or_default())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, &self.file)
    }
}

/// `https://host:8093/x` → `https://host:8093`; only http(s) with a host.
pub fn origin(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url.trim()).ok()?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() {
        return None;
    }
    Some(u.origin().ascii_serialization())
}

/// A random URL-safe token of `bytes` random bytes.
pub fn random(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).expect("the OS's random source");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// The PKCE S256 challenge of a verifier.
pub fn pkce_challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The hub's consent page for this device.
pub fn authorize_url(hub: &str, redirect: &str, state: &str, verifier: &str, name: &str) -> String {
    let q = [
        ("response_type", "code"),
        ("client_id", DEVICE_CLIENT_ID),
        ("redirect_uri", redirect),
        ("state", state),
        ("code_challenge", &pkce_challenge(verifier)),
        ("code_challenge_method", "S256"),
        ("device_name", name),
    ];
    let q: Vec<String> = q.iter().map(|(k, v)| format!("{k}={}", enc(v))).collect();
    format!("{hub}{AUTHORIZE_PAGE}?{}", q.join("&"))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenRequest<'a> {
    pub code: &'a str,
    pub redirect_uri: &'a str,
    pub code_verifier: &'a str,
    pub device_name: &'a str,
    pub platform: &'a str,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenResponse {
    pub key: String,
    pub key_id: i64,
    pub username: String,
}

/// "0.16.44" > "0.16.43"; non-numeric parts compare as 0.
pub fn newer(latest: &str, current: &str) -> bool {
    let parse = |v: &str| -> Vec<u64> {
        v.trim_start_matches('v')
            .split(['.', '-'])
            .take(3)
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    parse(latest) > parse(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_rfc_7636() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn the_store_round_trips_privately() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(d.path());
        assert_eq!(s.load(), Saved::default());
        let v = Saved {
            hub: Some("https://hub".into()),
            key: Some("abk_x".into()),
            ..Default::default()
        };
        s.save(&v).unwrap();
        assert_eq!(s.load(), v);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = std::fs::metadata(d.path().join("device.json")).unwrap();
            assert_eq!(m.permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn urls_and_versions() {
        assert_eq!(
            origin("https://H:8093/a?b").as_deref(),
            Some("https://h:8093")
        );
        assert_eq!(origin("javascript:alert(1)"), None);
        let u = authorize_url(
            "http://hub",
            "http://127.0.0.1:9/sso/device-callback",
            "s",
            &"v".repeat(43),
            "Pixel 8",
        );
        assert!(u.starts_with("http://hub/oauth/authorize?response_type=code&client_id=abhoth-device&redirect_uri=http%3A%2F%2F127.0.0.1%3A9%2Fsso%2Fdevice-callback"));
        assert!(u.ends_with("device_name=Pixel%208"));
        assert!(newer("0.16.44", "0.16.43"));
        assert!(newer(
            "abhoth-v0.17.0".trim_start_matches("abhoth-"),
            "0.16.99"
        ));
        assert!(!newer("0.16.43", "0.16.43"));
        assert!(!newer("0.16.9", "0.16.10"));
    }
}
