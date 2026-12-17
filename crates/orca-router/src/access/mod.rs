//! Who may do what on the router (ROUTER-CONFIG.md 11.1): principals from D140 keys (checked by
//! introspection, [`keys`]), the web server's signed acting user (admin pages), loopback and
//! anonymous LAN callers; the permission table; route access (`users`, `admins`,
//! `keys:<names>`); and the gate in front of `/admin/api/*`.
//!
//! All of it is inert unless `control.enabled` is on: with it off the router keeps today's
//! data-plane behaviour (no keys needed).

pub mod keys;
pub mod local_keys;
pub mod sessions;
pub mod sso;

use std::net::IpAddr;
use std::sync::Arc;

use axum::http::HeaderMap;
use orca_core::router_link::{
    ACTING_USER_HEADER, ActingError, ActingUser, Role, verify_acting_user,
};
use serde::{Deserialize, Serialize};

pub use keys::{Identity, KeyCache, KeyError};
pub use local_keys::LocalKeys;
pub use sessions::{KeySource, Sessions};

/// `[access]` in `router.toml`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AccessSettings {
    /// The Abhoth web server (introspection, D-RC6), e.g. "http://abhoth-web:8192".
    pub accounts_url: Option<String>,
    /// The link token shared with the web server: a secret reference (`secret:<id>`), never a
    /// value.
    pub accounts_token: Option<String>,
    /// CIDRs whose callers may chat without a key during the transition (open question 6).
    /// Switching always needs a key.
    pub anonymous_lan: Vec<String>,
    /// Requests from loopback act as an admin (the CLI on the router's own host or container).
    pub loopback_admin: bool,
    /// `/v1/model/info` stays open to anonymous LAN callers until the legacy mirror ends
    /// (open question 15).
    pub model_info_lan: bool,
    /// The HTTP API (chat, models, media, `/comfyui`, the card paths and the `:8092` pool) needs
    /// a key: a caller with none is refused (401) unless it is on this machine (loopback, not
    /// passed on by a proxy). `anonymous_lan` still covers Wyoming, which carries no key. Off:
    /// keyless LAN callers are let in as before.
    pub require_keys: bool,
    pub cache_seconds: u64,
    pub negative_cache_seconds: u64,
    pub stale_seconds: u64,
    /// Sign-in with Abhoth (D154): the web UI the admin pages send people to, as their browser
    /// reaches it ("https://abhoth.example.org"). Unset: the origin of `--key-url` when the
    /// router is linked (`accounts_url`), else off.
    pub sso_url: Option<String>,
    /// Off: no "Sign in with Abhoth", even when linked.
    pub sso: bool,
    /// Router addresses ("https://router.example.org", with a proxy's prefix if any) a linked
    /// router may register its callback for by itself; IP addresses and localhost need no
    /// listing.
    pub public_urls: Vec<String>,
}

impl Default for AccessSettings {
    fn default() -> Self {
        Self {
            accounts_url: None,
            accounts_token: None,
            anonymous_lan: Vec::new(),
            loopback_admin: true,
            model_info_lan: true,
            require_keys: false,
            cache_seconds: 60,
            negative_cache_seconds: 10,
            stale_seconds: 900,
            sso_url: None,
            sso: true,
            public_urls: Vec::new(),
        }
    }
}

impl AccessSettings {
    /// Validation messages (field path, problem).
    pub fn problems(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (i, c) in self.anonymous_lan.iter().enumerate() {
            if Cidr::parse(c).is_none() {
                out.push((
                    format!("access.anonymous_lan[{i}]"),
                    format!("not a CIDR: {c}"),
                ));
            }
        }
        if let Some(t) = &self.accounts_token
            && !t.starts_with("secret:")
        {
            out.push((
                "access.accounts_token".into(),
                "must be a secret reference (secret:<id>), never the token".into(),
            ));
        }
        if let Some(u) = &self.accounts_url
            && let Err(e) = orca_core::router_link::link_url_ok(u)
        {
            out.push(("access.accounts_url".into(), e));
        }
        if let Some(u) = &self.sso_url
            && !(u.starts_with("https://") || u.starts_with("http://"))
        {
            out.push(("access.sso_url".into(), "must be an http(s) URL".into()));
        }
        for (i, u) in self.public_urls.iter().enumerate() {
            if let Err(e) = orca_core::sso::redirect_uri_ok(&orca_core::sso::callback_for(u)) {
                out.push((format!("access.public_urls[{i}]"), e));
            }
        }
        if self.accounts_url.is_some() != self.accounts_token.is_some() {
            out.push((
                "access".into(),
                "accounts_url and accounts_token go together".into(),
            ));
        }
        out
    }
}

/// An IPv4/IPv6 network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    net: IpAddr,
    bits: u8,
}

impl Cidr {
    pub fn parse(s: &str) -> Option<Self> {
        let (a, b) = s.trim().split_once('/').unwrap_or((s.trim(), ""));
        let net: IpAddr = a.parse().ok()?;
        let max = if net.is_ipv4() { 32 } else { 128 };
        let bits = if b.is_empty() { max } else { b.parse().ok()? };
        (bits <= max).then_some(Self { net, bits })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
            v4 => v4,
        };
        match (self.net, ip) {
            (IpAddr::V4(n), IpAddr::V4(i)) => {
                let m = if self.bits == 0 {
                    0
                } else {
                    u32::MAX << (32 - self.bits)
                };
                (u32::from(n) & m) == (u32::from(i) & m)
            }
            (IpAddr::V6(n), IpAddr::V6(i)) => {
                let m = if self.bits == 0 {
                    0
                } else {
                    u128::MAX << (128 - self.bits)
                };
                (u128::from(n) & m) == (u128::from(i) & m)
            }
            _ => false,
        }
    }
}

/// The scope of an identity made by Sign-in with Abhoth (D154): a web UI admin's session.
pub const SSO_SCOPE: &str = "webui-sso";

/// Who a request comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    /// No credentials; `lan`: from an `anonymous_lan` network.
    Anonymous { lan: bool },
    /// From loopback with `loopback_admin`.
    Loopback,
    /// An `abk_…` key (user, admin or service).
    Key(Identity),
    /// A signed-in web UI user, through the web server's proxy.
    Acting(ActingUser),
}

/// What a principal may do (the table in 11.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Perm {
    Models,
    Chat,
    /// Start an on-demand switch (also needs the route to allow it).
    OnDemand,
    Leases,
    ModelInfo,
    /// Read config, state, jobs, plans, audit.
    ReadControl,
    /// Edit config, offline/online, holds, release others' leases.
    EditControl,
    /// Switch layouts (admins; service keys with `switch`).
    Switch,
}

impl Principal {
    pub fn is_admin(&self) -> bool {
        match self {
            Principal::Loopback => true,
            Principal::Key(i) => i.role == Role::Admin,
            Principal::Acting(a) => a.admin,
            Principal::Anonymous { .. } => false,
        }
    }

    fn scoped(&self, scope: &str) -> bool {
        matches!(self, Principal::Key(i) if i.role == Role::Service && i.scopes.iter().any(|s| s == scope))
    }

    /// The permission table. `model_info_lan`: the transition rule for `/v1/model/info`.
    pub fn allows(&self, perm: Perm, model_info_lan: bool) -> bool {
        if self.is_admin() {
            return true;
        }
        match self {
            // Whoever may chat may load a model on request (0.16.89: everyone may load
            // everything from the chat's picker; the router picks the card, and the hourly
            // limits and the guards still apply).
            Principal::Anonymous { lan } => match perm {
                Perm::Models | Perm::Chat | Perm::Leases | Perm::OnDemand => *lan,
                Perm::ModelInfo => *lan && model_info_lan,
                _ => false,
            },
            Principal::Key(i) if i.role == Role::User => {
                matches!(
                    perm,
                    Perm::Models | Perm::Chat | Perm::Leases | Perm::OnDemand
                )
            }
            Principal::Key(_) => match perm {
                Perm::Models => self.scoped("models") || self.scoped("chat"),
                Perm::Chat => self.scoped("chat"),
                Perm::OnDemand | Perm::Switch => self.scoped("switch"),
                Perm::Leases => self.scoped("leases"),
                Perm::ReadControl | Perm::ModelInfo => self.scoped("read"),
                Perm::EditControl => false,
            },
            // A signed-in user who is not an admin (the web server only proxies admin calls).
            Principal::Acting(_) => matches!(perm, Perm::Models),
            Principal::Loopback => true,
        }
    }

    /// May this principal use a route whose `access` is `users`, `admins` or `keys:<a,b>`
    /// (a list of key names or `group:` scopes)?
    pub fn may_use_route(&self, access: &str) -> bool {
        if self.is_admin() {
            return true;
        }
        let access = access.trim();
        if access == "anonymous" {
            return true;
        }
        if access.is_empty() || access == "users" {
            return match self {
                Principal::Key(i) if i.role == Role::Service => {
                    self.scoped("chat") || self.scoped("models")
                }
                Principal::Key(_) => true,
                Principal::Anonymous { lan } => *lan,
                Principal::Acting(_) => true,
                Principal::Loopback => true,
            };
        }
        if access == "admins" {
            return false;
        }
        if let Some(list) = access.strip_prefix("keys:") {
            let Principal::Key(i) = self else {
                return false;
            };
            return list.split(',').map(str::trim).any(|n| {
                !n.is_empty()
                    && (n == i.key_name || i.scopes.iter().any(|s| s == &format!("group:{n}")))
            });
        }
        false
    }

    /// For logs and the audit: never a key.
    pub fn label(&self) -> String {
        match self {
            Principal::Anonymous { lan: true } => "anonymous-lan".into(),
            Principal::Anonymous { lan: false } => "anonymous".into(),
            Principal::Loopback => "loopback".into(),
            Principal::Key(i) if i.scopes.iter().any(|s| s == SSO_SCOPE) => {
                format!("webui:{}", i.name)
            }
            Principal::Key(i) if i.scopes.iter().any(|s| s == local_keys::LOCAL_SCOPE) => {
                format!("router-key:{}#{}", i.key_name, i.key_id)
            }
            Principal::Key(i) if i.scopes.iter().any(|s| s == local_keys::SERVICE_SCOPE) => {
                format!("router-service:{}#{}", i.key_name, i.key_id)
            }
            Principal::Key(i) => match i.role {
                Role::Service => format!("service:{}#{}", i.key_name, i.key_id),
                _ => format!("user:{}#{}", i.name, i.key_id),
            },
            Principal::Acting(a) => format!("web:{}#{}", a.name, a.user_id),
        }
    }

    /// The JSON the admin pages show for "who am I".
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "principal": self.label(),
            "admin": self.is_admin(),
        })
    }
}

/// Why a request could not be authenticated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    /// 401: a key or signature that is not valid.
    Unauthorized(&'static str),
    /// 503: the accounts server could not vouch for the key.
    Unavailable,
}

/// The runtime side of `[access]`.
pub struct Access {
    pub settings: AccessSettings,
    lan: Vec<Cidr>,
    token: Option<Vec<u8>>,
    pub keys: Option<KeyCache>,
    /// Key requests go to the web server over the same link (`crate::key_requests`); `None`
    /// without the link.
    pub key_requests: Option<Arc<dyn crate::key_requests::KeyRequestLink>>,
    /// Per-IP limits on key requests and polls.
    pub key_request_limits: crate::key_requests::Limiter,
    /// The router's own admin keys (D151), when it has a `router.db`.
    pub local_keys: Option<LocalKeys>,
    /// Signed-in browser sessions of the router's own admin pages (D151).
    pub sessions: Sessions,
    /// Sign-in with Abhoth (D154): the client's credentials and sign-ins in progress; `None`
    /// without a state directory.
    pub sso: Option<sso::SsoClient>,
    now_unix: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl Access {
    /// `token`: the resolved link token (from `accounts_token`); `None` disables key checks and
    /// the acting-user header (every key is then refused).
    pub fn new(settings: AccessSettings, token: Option<Vec<u8>>) -> Self {
        let keys = match (&settings.accounts_url, &token) {
            // Never send the link token in plain HTTP across a LAN (validation reports it too).
            (Some(url), Some(_)) if orca_core::router_link::link_url_ok(url).is_err() => {
                tracing::warn!(
                    "access.accounts_url refused: plain http off this machine; keys are refused"
                );
                None
            }
            (Some(url), Some(t)) => Some(KeyCache::new(
                Arc::new(keys::HttpIntrospector::new(
                    url,
                    String::from_utf8_lossy(t).trim().to_string(),
                )),
                keys::CacheTimes {
                    positive: std::time::Duration::from_secs(settings.cache_seconds),
                    negative: std::time::Duration::from_secs(settings.negative_cache_seconds),
                    stale: std::time::Duration::from_secs(settings.stale_seconds),
                },
                keys::system_clock(),
            )),
            _ => None,
        };
        let link: Option<Arc<dyn crate::key_requests::KeyRequestLink>> =
            match (&settings.accounts_url, &token, &keys) {
                (Some(url), Some(t), Some(_)) => {
                    Some(Arc::new(crate::key_requests::HttpKeyRequestLink::new(
                        url,
                        String::from_utf8_lossy(t).trim().to_string(),
                    )))
                }
                _ => None,
            };
        let mut a = Self::with_parts(
            settings,
            token,
            keys,
            Arc::new(|| chrono::Utc::now().timestamp()),
        );
        a.key_requests = link;
        a
    }

    /// Tests: key requests passed on to `link`.
    pub fn with_key_requests(mut self, link: Arc<dyn crate::key_requests::KeyRequestLink>) -> Self {
        self.key_requests = Some(link);
        self
    }

    /// Tests: a given key cache and clock.
    pub fn with_parts(
        settings: AccessSettings,
        token: Option<Vec<u8>>,
        keys: Option<KeyCache>,
        now_unix: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        let lan = settings
            .anonymous_lan
            .iter()
            .filter_map(|c| Cidr::parse(c))
            .collect();
        Self {
            settings,
            lan,
            token: token.map(|t| String::from_utf8_lossy(&t).trim().as_bytes().to_vec()),
            keys,
            key_requests: None,
            key_request_limits: Default::default(),
            local_keys: None,
            sessions: Sessions::default(),
            sso: None,
            now_unix,
        }
    }

    /// With the router's own admin keys (`router.db`).
    pub fn with_local_keys(mut self, keys: LocalKeys) -> Self {
        self.local_keys = Some(keys);
        self
    }

    /// With Sign-in with Abhoth's client, its credentials in `state_dir` (D154).
    pub fn with_sso(mut self, state_dir: &std::path::Path) -> Self {
        self.sso = Some(sso::SsoClient::open(state_dir));
        self
    }

    /// The link token, for the registration over the link.
    pub fn link_token(&self) -> Option<&[u8]> {
        self.token.as_deref()
    }

    fn in_lan(&self, ip: Option<IpAddr>) -> bool {
        ip.is_some_and(|ip| self.lan.iter().any(|c| c.contains(ip)))
    }

    /// Who is calling. `peer`: the TCP peer (not X-Forwarded-For: a header can't make a caller
    /// local or LAN). `path`: without the query.
    pub async fn authenticate(
        &self,
        headers: &HeaderMap,
        peer: Option<IpAddr>,
        method: &str,
        path: &str,
    ) -> Result<Principal, AuthError> {
        self.authenticate_session(headers, peer, method, path)
            .await
            .map(|(p, _)| p)
    }

    /// [`Self::authenticate`], plus the CSRF token when the caller is a signed-in browser
    /// session (D151). In order: the web server's signed acting user, a bearer key (the
    /// router's own admin keys first, then the web server's), the session cookie, loopback,
    /// anonymous. A session's state-changing calls need its CSRF token in `x-router-csrf`.
    pub async fn authenticate_session(
        &self,
        headers: &HeaderMap,
        peer: Option<IpAddr>,
        method: &str,
        path: &str,
    ) -> Result<(Principal, Option<String>), AuthError> {
        if let Some(h) = headers
            .get(ACTING_USER_HEADER)
            .and_then(|v| v.to_str().ok())
        {
            let Some(token) = &self.token else {
                return Err(AuthError::Unauthorized("no link token is configured"));
            };
            return match verify_acting_user(token, h, (self.now_unix)(), method, path) {
                Ok(u) => Ok((Principal::Acting(u), None)),
                Err(ActingError::Expired) => Err(AuthError::Unauthorized("acting user expired")),
                Err(_) => Err(AuthError::Unauthorized("acting user not signed")),
            };
        }
        if let Some(key) = bearer(headers) {
            if let Some(i) = self.local_keys.as_ref().and_then(|l| l.check(key)) {
                return Ok((Principal::Key(i), None));
            }
            let Some(cache) = &self.keys else {
                return Err(AuthError::Unauthorized(if self.local_keys.is_some() {
                    "not a valid API key"
                } else {
                    "keys are not checked here"
                }));
            };
            return match cache.check(key).await {
                Ok(i) => Ok((Principal::Key(i), None)),
                Err(KeyError::Invalid) => Err(AuthError::Unauthorized("not a valid API key")),
                Err(KeyError::Unavailable(_)) => Err(AuthError::Unavailable),
            };
        }
        if let Some(id) = sessions::cookie(headers)
            && let Some(s) = self.sessions.get(id)
        {
            // The key behind the session must still be good.
            let still = match &s.source {
                KeySource::Local(d) => self
                    .local_keys
                    .as_ref()
                    .and_then(|l| l.check_digest(d))
                    .is_some(),
                KeySource::Remote(d) => match &self.keys {
                    Some(c) => match c.check_digest(d).await {
                        Ok(i) => i.role == Role::Admin,
                        Err(KeyError::Invalid) => false,
                        Err(KeyError::Unavailable(_)) => return Err(AuthError::Unavailable),
                    },
                    None => false,
                },
                // The web UI vouched for an admin at sign-in; the session's limits apply.
                KeySource::Sso(_) => true,
            };
            if !still {
                self.sessions.remove(id);
                return Err(AuthError::Unauthorized(
                    "the key you signed in with no longer works; sign in again",
                ));
            }
            if !matches!(method, "GET" | "HEAD" | "OPTIONS") {
                let sent = headers
                    .get(sessions::CSRF_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if !orca_core::router_link::fixed_time_eq(sent.as_bytes(), s.csrf.as_bytes()) {
                    return Err(AuthError::Unauthorized("missing or wrong CSRF token"));
                }
            }
            return Ok((s.principal, Some(s.csrf)));
        }
        // A request a proxy passed on is not local, whatever its TCP peer (a reverse proxy on
        // the same host would otherwise make every visitor an admin).
        if self.settings.loopback_admin
            && peer.is_some_and(|p| p.is_loopback())
            && !forwarded(headers)
        {
            return Ok((Principal::Loopback, None));
        }
        Ok((
            Principal::Anonymous {
                lan: self.in_lan(peer),
            },
            None,
        ))
    }

    /// Check a key for the admin pages' sign-in (D151): the router's own admin keys first, then
    /// the web server's (its admins only). Rate limited per address and in total.
    pub async fn sign_in(
        &self,
        key: &str,
        peer: Option<IpAddr>,
    ) -> Result<(Identity, KeySource), SignInError> {
        if !self.sessions.may_try(peer) {
            return Err(SignInError::TooMany);
        }
        let key = key.trim();
        let digest = orca_core::router_link::key_digest(key);
        if let Some(i) = self.local_keys.as_ref().and_then(|l| l.check(key)) {
            if i.role != Role::Admin {
                self.sessions.failed(peer);
                return Err(SignInError::NotAdmin);
            }
            return Ok((i, KeySource::Local(digest)));
        }
        let answer = match &self.keys {
            Some(c) => c.check(key).await,
            None => Err(KeyError::Invalid),
        };
        match answer {
            Ok(i) if i.role == Role::Admin => Ok((i, KeySource::Remote(digest))),
            Ok(_) => {
                self.sessions.failed(peer);
                Err(SignInError::NotAdmin)
            }
            Err(KeyError::Invalid) => {
                self.sessions.failed(peer);
                Err(SignInError::Invalid)
            }
            Err(KeyError::Unavailable(_)) => Err(SignInError::Unavailable),
        }
    }

    pub fn allows(&self, p: &Principal, perm: Perm) -> bool {
        p.allows(perm, self.settings.model_info_lan)
    }

    /// With `require_keys`, is this keyless caller refused on the HTTP API? Callers on this
    /// machine (loopback, not passed on by a proxy) keep working without a key.
    pub fn keyless_refused(
        &self,
        p: &Principal,
        peer: Option<IpAddr>,
        headers: &HeaderMap,
    ) -> bool {
        self.settings.require_keys
            && matches!(p, Principal::Anonymous { .. })
            && !local_direct(peer, headers)
    }

    /// With `require_keys`, is a key that is not good (or cannot be checked) refused? Callers
    /// on this machine keep working whatever they send (some clients always send a key, even
    /// an empty or made-up one).
    pub fn bad_key_refused(&self, peer: Option<IpAddr>, headers: &HeaderMap) -> bool {
        self.settings.require_keys && !local_direct(peer, headers)
    }
}

/// Why a sign-in was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInError {
    /// 401
    Invalid,
    /// 403: a good key, but not an admin's.
    NotAdmin,
    /// 429
    TooMany,
    /// 503: the web server can't vouch for keys right now.
    Unavailable,
}

impl SignInError {
    pub fn status(self) -> u16 {
        match self {
            SignInError::Invalid => 401,
            SignInError::NotAdmin => 403,
            SignInError::TooMany => 429,
            SignInError::Unavailable => 503,
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            SignInError::Invalid => "That is not a valid admin key.",
            SignInError::NotAdmin => "That key works, but it is not an admin key.",
            SignInError::TooMany => "Too many failed sign-ins; wait a few minutes.",
            SignInError::Unavailable => {
                "The accounts server can't vouch for keys right now; try again soon."
            }
        }
    }
}

/// Did a proxy pass this request on (`X-Forwarded-For`, `Forwarded`, `X-Real-IP`)?
/// A caller on this machine: loopback, and not passed on by a proxy.
pub fn local_direct(peer: Option<IpAddr>, headers: &HeaderMap) -> bool {
    peer.is_some_and(|ip| ip.is_loopback()) && !forwarded(headers)
}

pub fn forwarded(headers: &HeaderMap) -> bool {
    ["x-forwarded-for", "forwarded", "x-real-ip"]
        .iter()
        .any(|h| headers.contains_key(*h))
}

/// The bearer token of a request (`Authorization: Bearer x` or `x-api-key: x`).
pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    if let Some(a) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
        let (scheme, key) = a.split_once(' ')?;
        return scheme
            .eq_ignore_ascii_case("bearer")
            .then(|| key.trim())
            .filter(|k| !k.is_empty());
    }
    headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|k| !k.is_empty())
}

#[cfg(test)]
mod tests;
