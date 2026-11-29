//! Shared sessions (D160, `docs/design/SESSION-SYNC.md`): the web UI host is the session hub. A
//! desktop app (or any device running agents) keeps a websocket link to it and uploads each
//! session's snapshot and live events; the web UI and the phone read them there and answer the
//! session's pending questions and tool approvals, which the hub relays back over the link to
//! the machine that runs the agent.
//!
//! Devices sign in with "Sign in with Abhoth" as a public OAuth client (PKCE, a loopback
//! redirect, RFC 8252 7.3) and get a per-device key (`abk_…`, kind `device`), which the user or an
//! admin can revoke. Both sides share the paths and message shapes here.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::live::LiveEvent;

/// The built-in public client for device sign-in (no secret; PKCE and a loopback redirect).
pub const DEVICE_CLIENT_ID: &str = "abhoth-device";
/// The code exchange for a device key (public: the code and the PKCE verifier are the proof).
pub const DEVICE_TOKEN_PATH: &str = "/api/oauth/device-token";
/// The device's loopback callback (served by the device's own local server).
pub const DEVICE_CALLBACK_PATH: &str = "/sso/device-callback";
/// The device link (websocket, a device or user key).
pub const LINK_PATH: &str = "/api/synced/link";
/// The synced sessions of the signed-in user.
pub const SESSIONS_PATH: &str = "/api/synced";
/// Longest device name kept.
pub const MAX_DEVICE_NAME: usize = 60;
/// A phone's push registration (`POST {token, platform}`, `DELETE`; a device key only).
pub const PUSH_REGISTER_PATH: &str = "/api/push/register";
/// Whether the hub sends notifications, and whether this key is registered.
pub const PUSH_STATUS_PATH: &str = "/api/push/status";

/// `POST PUSH_REGISTER_PATH` (JSON).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PushRegister {
    /// The FCM registration token.
    pub token: String,
    #[serde(default)]
    pub platform: String,
}

/// A remote change to the device's machine (a Migo Bridge config change from a router admin)
/// waiting for the user's approval: its id and a short title, nothing of the change itself.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MachineItem {
    pub id: String,
    pub title: String,
}

/// `POST DEVICE_TOKEN_PATH` (JSON).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeviceTokenRequest {
    pub code: String,
    pub redirect_uri: String,
    pub code_verifier: String,
    /// What the key is called in the key lists ("Pixel 8", "Desktop on WORKSTATION").
    pub device_name: String,
    /// "android", "windows", "linux", "macos", "web".
    #[serde(default)]
    pub platform: String,
}

/// The new device key, once.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeviceTokenResponse {
    pub key: String,
    pub key_id: i64,
    pub username: String,
    pub admin: bool,
}

/// A device's loopback redirect URI: `http://127.0.0.1:<port>/sso/device-callback` (or
/// `localhost`, `[::1]`). Any port (RFC 8252 7.3); nothing else, so a code can only ever go back
/// to the machine that asked for it.
pub fn device_redirect_ok(u: &str) -> bool {
    let Some(rest) = u.strip_prefix("http://") else {
        return false;
    };
    let Some((authority, path)) = rest.split_once('/') else {
        return false;
    };
    if format!("/{path}") != DEVICE_CALLBACK_PATH {
        return false;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p),
        None => return false,
    };
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
        && !port.is_empty()
        && port.len() <= 5
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u32>().is_ok_and(|p| (1..=65535).contains(&p))
}

/// A device name as stored: trimmed, no control characters, at most [`MAX_DEVICE_NAME`].
pub fn clean_device_name(s: &str) -> Option<String> {
    let n: String = s
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_DEVICE_NAME)
        .collect();
    let n = n.trim().to_string();
    (!n.is_empty()).then_some(n)
}

/// Device to hub, over the link (JSON, `type` tagged).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum DeviceMsg {
    /// First message: who is linking. `device_id` is stable per installation.
    #[serde(rename_all = "camelCase")]
    Hello {
        device_id: String,
        device_name: String,
        #[serde(default)]
        platform: String,
        #[serde(default)]
        version: String,
    },
    /// A session's whole state (the snapshot the web client reads); events after its `lastSeq`
    /// follow. `title` is the project or session name.
    #[serde(rename_all = "camelCase")]
    Upsert {
        sid: String,
        title: String,
        snapshot: Value,
    },
    /// One live event of a session.
    #[serde(rename_all = "camelCase")]
    Event { sid: String, event: LiveEvent },
    /// The session is gone (its project closed).
    #[serde(rename_all = "camelCase")]
    Remove { sid: String },
    /// The machine's remote changes waiting for approval (all of them, on every change).
    #[serde(rename_all = "camelCase")]
    Machine { pending: Vec<MachineItem> },
    /// What a relayed request did.
    #[serde(rename_all = "camelCase")]
    Reply {
        req: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

/// What a relayed request asks the device to do.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Relay {
    /// Answer a pending `ask_user` question.
    Answer { id: String, answer: String },
    /// Resolve a pending tool approval: "yes", "all" or "no".
    Permission { id: String, decision: String },
    /// Queue a prompt.
    Prompt { text: String },
    /// Cancel the running turn.
    Cancel,
    /// Approve or reject a waiting remote change to the machine (`sid` is empty).
    Config { id: String, approve: bool },
}

/// Hub to device, over the link.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum HubMsg {
    /// The link is up; the device uploads every session now.
    #[serde(rename_all = "camelCase")]
    Welcome { username: String },
    /// Do this to session `sid` and [`DeviceMsg::Reply`] with `req`.
    #[serde(rename_all = "camelCase")]
    Request {
        req: String,
        sid: String,
        #[serde(flatten)]
        relay: Relay,
    },
}

/// A synced session in the list.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SyncedSummary {
    /// `<device id>:<sid>`: what the session's URLs use.
    pub key: String,
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub title: String,
    pub model: Option<String>,
    pub busy: bool,
    /// The device's link is up (answers can be delivered).
    pub online: bool,
    pub pending_questions: usize,
    pub pending_permissions: usize,
    /// Unix seconds of the last upload.
    pub updated: i64,
}

/// A pending question or approval across the user's sessions (what a notification names: an
/// id and a short title, never the session's content).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PendingItem {
    /// "question", "permission" or "config" (a machine change; `session` is the device id).
    pub kind: String,
    pub session: String,
    pub id: String,
    pub title: String,
    pub device_name: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn device_redirects_are_loopback_callbacks_only() {
        for ok in [
            "http://127.0.0.1:53111/sso/device-callback",
            "http://localhost:8080/sso/device-callback",
            "http://[::1]:1/sso/device-callback",
        ] {
            assert!(device_redirect_ok(ok), "{ok}");
        }
        for bad in [
            "https://127.0.0.1:53111/sso/device-callback",
            "http://127.0.0.1/sso/device-callback",
            "http://127.0.0.1:0x10/sso/device-callback",
            "http://127.0.0.1:70000/sso/device-callback",
            "http://evil.example:80/sso/device-callback",
            "http://127.0.0.1.evil.example:80/sso/device-callback",
            "http://user@127.0.0.1:80/sso/device-callback",
            "http://127.0.0.1:80/sso/device-callback?x=1",
            "http://127.0.0.1:80/sso/device-callback/",
            "http://127.0.0.1:80/other",
        ] {
            assert!(!device_redirect_ok(bad), "{bad}");
        }
    }

    #[test]
    fn device_names_are_cleaned() {
        assert_eq!(clean_device_name("  Pixel\n 8 "), Some("Pixel 8".into()));
        assert_eq!(clean_device_name(" \t"), None);
        assert_eq!(clean_device_name(&"x".repeat(100)).unwrap().len(), 60);
    }

    #[test]
    fn link_messages_round_trip_in_their_wire_shape() {
        let c = HubMsg::Request {
            req: "r2".into(),
            sid: String::new(),
            relay: Relay::Config {
                id: "c1".into(),
                approve: true,
            },
        };
        assert_eq!(
            serde_json::to_value(&c).unwrap(),
            json!({"type": "request", "req": "r2", "sid": "", "kind": "config", "id": "c1", "approve": true})
        );
        let m: DeviceMsg = serde_json::from_value(
            json!({"type": "machine", "pending": [{"id": "c1", "title": "A config change"}]}),
        )
        .unwrap();
        assert!(matches!(m, DeviceMsg::Machine { pending } if pending[0].id == "c1"));
        let m = HubMsg::Request {
            req: "r1".into(),
            sid: "p1".into(),
            relay: Relay::Answer {
                id: "q1".into(),
                answer: "yes".into(),
            },
        };
        let v = serde_json::to_value(&m).unwrap();
        assert_eq!(
            v,
            json!({"type": "request", "req": "r1", "sid": "p1", "kind": "answer", "id": "q1", "answer": "yes"})
        );
        assert_eq!(serde_json::from_value::<HubMsg>(v).unwrap(), m);
        let c: HubMsg = serde_json::from_value(
            json!({"type": "request", "req": "r2", "sid": "p1", "kind": "cancel"}),
        )
        .unwrap();
        assert!(matches!(
            c,
            HubMsg::Request {
                relay: Relay::Cancel,
                ..
            }
        ));
        let d: DeviceMsg =
            serde_json::from_value(json!({"type": "hello", "deviceId": "d", "deviceName": "PC"}))
                .unwrap();
        assert!(matches!(d, DeviceMsg::Hello { platform, .. } if platform.is_empty()));
    }
}
