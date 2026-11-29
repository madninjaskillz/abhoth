//! Nyarlathotep (docs/design/AVATARS.md) in Sothoth's process: the avatars keep their files in
//! `<state_dir>/avatars/`, call models through this router's own port, write their audit rows
//! into the router's audit too, and are served on the gateway port:
//!
//! - `/avatars/<id>/...`: Home Assistant's conversation agent, the trigger webhook, converse
//!   (each avatar's own key; not a Sothoth key);
//! - `/admin/api/avatars/...`: the Avatars tab (an admin, as every admin page).

use std::path::Path;
use std::sync::Arc;

use axum::body::Bytes;
use axum::http::{HeaderMap, Method};
use axum::response::Response;

use crate::state::AppState;

/// Open the avatars and connect them (HA, Sothoth) from their settings. `port`: the gateway's.
pub fn start(st: &Arc<AppState>, state_dir: &Path, port: u16) -> Result<String, String> {
    let n = orca_avatars::Nyarlathotep::open(
        Some(&state_dir.join("avatars")),
        &format!("http://127.0.0.1:{port}"),
    )?;
    if let Some(cp) = st.admin_plane() {
        let b = cp.backend.clone();
        n.store
            .set_audit_hook(Arc::new(move |who, action, target, detail| {
                b.record(who, action, target, "", "", "", detail)
            }));
    }
    n.apply_settings();
    n.start_background();
    let count = n.store.list().len();
    let _ = st.avatars.set(n);
    Ok(format!("Nyarlathotep: {count} avatar(s)"))
}

/// `/avatars/<id>/...`.
pub async fn public(
    n: &Arc<orca_avatars::Nyarlathotep>,
    method: &Method,
    path: &str,
    headers: &HeaderMap,
    raw: Bytes,
    client: &str,
) -> Response {
    orca_avatars::http::public(n, method, path, headers, raw, client).await
}

/// `/admin/api/avatars/...`: admins only (a session or an admin key, as `/admin/api`).
#[allow(clippy::too_many_arguments)]
pub async fn admin(
    st: &AppState,
    n: &Arc<orca_avatars::Nyarlathotep>,
    method: &Method,
    path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    peer: Option<std::net::IpAddr>,
    raw: Bytes,
) -> Response {
    let Some(cp) = st.admin_plane() else {
        return crate::proxy::error(404, "no admin pages on this router", "not_found", None);
    };
    let p = match crate::control_api::authorize(cp, method, path, headers, peer).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    if !p.is_admin() {
        return crate::proxy::error(403, "only an admin can manage avatars", "forbidden", None);
    }
    orca_avatars::http::admin(n, method, path, query, raw, &p.label()).await
}
