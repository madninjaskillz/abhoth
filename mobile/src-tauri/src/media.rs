//! The app's media folder (D160): what the Media screen makes (images, music, videos from the
//! router) is kept in the app's private files, `<files>/media`, with a small JSON beside each
//! file (its type, prompt and time). The page lists, shows, and deletes them through
//! `/local/media`; the Android side's share and save-to-gallery read the file from the path
//! `GET /local/media/<name>?where=1` gives (mobile/android/kotlin/AbhothBridge.kt).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path as UrlPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::proxy::App;

/// Most kept files; the oldest go first.
pub const KEEP: usize = 300;
/// The largest file kept (a video of a few minutes).
pub const MAX_BYTES: usize = 300 << 20;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/local/media", get(list).post(save))
        .route("/local/media/{name}", get(file).delete(remove))
        .layer(DefaultBodyLimit::max(MAX_BYTES))
}

/// A kept file's name: `abhoth-<secs>-<random>.<ext>`, letters, digits, `-` and one `.`.
pub fn valid_name(n: &str) -> bool {
    n.len() <= 80
        && !n.starts_with('.')
        && n.matches('.').count() == 1
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
}

fn valid_ext(e: &str) -> bool {
    (1..=5).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphanumeric())
}

pub fn mime_of(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("") {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn meta_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.json"))
}

/// The kept files, newest first.
pub fn kept(dir: &Path) -> Vec<Value> {
    let mut out: Vec<Value> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            let name = n.strip_suffix(".json")?.to_string();
            if !valid_name(&name) || !dir.join(&name).is_file() {
                return None;
            }
            let mut v: Value = serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok()?;
            v["name"] = json!(name);
            Some(v)
        })
        .collect();
    out.sort_by_key(|v| std::cmp::Reverse(v["at"].as_u64().unwrap_or(0)));
    out
}

fn prune(dir: &Path) {
    for v in kept(dir).into_iter().skip(KEEP) {
        if let Some(n) = v["name"].as_str() {
            let _ = std::fs::remove_file(dir.join(n));
            let _ = std::fs::remove_file(meta_path(dir, n));
        }
    }
}

fn fail(code: StatusCode, text: &str) -> Response {
    (code, axum::Json(json!({"error": text}))).into_response()
}

async fn list(State(app): State<Arc<App>>) -> Response {
    let mut r = axum::Json(json!({"files": kept(&app.media_dir)})).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

#[derive(Deserialize)]
struct SaveQuery {
    ext: String,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    kind: String,
}

async fn save(
    State(app): State<Arc<App>>,
    Query(q): Query<SaveQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !valid_ext(&q.ext) {
        return fail(StatusCode::BAD_REQUEST, "Bad file type.");
    }
    if body.is_empty() {
        return fail(StatusCode::BAD_REQUEST, "Empty file.");
    }
    let dir = &app.media_dir;
    if let Err(e) = std::fs::create_dir_all(dir) {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
    }
    let at = now();
    let name = format!(
        "abhoth-{at}-{}.{}",
        crate::device::random(6)
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>(),
        q.ext.to_ascii_lowercase()
    );
    let mime = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .filter(|m| !m.is_empty() && *m != "application/octet-stream")
        .unwrap_or_else(|| mime_of(&name))
        .to_string();
    let prompt: String = q
        .prompt
        .chars()
        .filter(|c| !c.is_control())
        .take(300)
        .collect();
    let kind: String = q
        .kind
        .chars()
        .filter(char::is_ascii_alphabetic)
        .take(10)
        .collect();
    let meta = json!({"mime": mime, "prompt": prompt, "kind": kind, "at": at, "size": body.len()});
    if let Err(e) = std::fs::write(dir.join(&name), &body)
        .and_then(|_| std::fs::write(meta_path(dir, &name), meta.to_string()))
    {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
    }
    prune(dir);
    axum::Json(json!({"name": name})).into_response()
}

#[derive(Deserialize)]
struct FileQuery {
    #[serde(default, rename = "where")]
    where_: Option<String>,
}

/// `bytes=a-b` (or `a-`, `-n`) over a file of `len` bytes: the inclusive range.
pub fn range(h: &str, len: u64) -> Option<(u64, u64)> {
    let spec = h.strip_prefix("bytes=")?.split(',').next()?.trim();
    let (a, b) = spec.split_once('-')?;
    if len == 0 {
        return None;
    }
    let (start, end) = if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        (len.saturating_sub(n), len - 1)
    } else {
        let s: u64 = a.parse().ok()?;
        let e = if b.is_empty() {
            len - 1
        } else {
            b.parse::<u64>().ok()?.min(len - 1)
        };
        (s, e)
    };
    (start <= end && start < len).then_some((start, end))
}

async fn file(
    State(app): State<Arc<App>>,
    UrlPath(name): UrlPath<String>,
    Query(q): Query<FileQuery>,
    headers: HeaderMap,
) -> Response {
    if !valid_name(&name) {
        return fail(StatusCode::BAD_REQUEST, "Bad name.");
    }
    let path = app.media_dir.join(&name);
    if !path.is_file() {
        return fail(StatusCode::NOT_FOUND, "No such file.");
    }
    if q.where_.is_some() {
        return axum::Json(json!({"path": path.to_string_lossy()})).into_response();
    }
    let Ok(data) = tokio::fs::read(&path).await else {
        return fail(StatusCode::NOT_FOUND, "No such file.");
    };
    let mime = std::fs::read(meta_path(&app.media_dir, &name))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v["mime"].as_str().map(str::to_string))
        .unwrap_or_else(|| mime_of(&name).to_string());
    let len = data.len() as u64;
    let ranged = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|h| range(h, len));
    let mut b = Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "private, max-age=86400");
    let body = match ranged {
        Some((s, e)) => {
            b = b
                .status(StatusCode::PARTIAL_CONTENT)
                .header(header::CONTENT_RANGE, format!("bytes {s}-{e}/{len}"));
            data[s as usize..=e as usize].to_vec()
        }
        None => data,
    };
    b.body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn remove(State(app): State<Arc<App>>, UrlPath(name): UrlPath<String>) -> Response {
    if !valid_name(&name) {
        return fail(StatusCode::BAD_REQUEST, "Bad name.");
    }
    let _ = std::fs::remove_file(app.media_dir.join(&name));
    let _ = std::fs::remove_file(meta_path(&app.media_dir, &name));
    axum::Json(json!({"ok": true})).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_inside_the_folder() {
        assert!(valid_name("abhoth-1764421234-a1B2c3.png"));
        for bad in [
            "../x.png",
            "a/b.png",
            ".png",
            "x",
            "a.b.png",
            "a%2Fb.png",
            "x.png.json/..",
        ] {
            assert!(!valid_name(bad), "{bad}");
        }
        assert!(valid_ext("mp4") && !valid_ext("") && !valid_ext("p/ng") && !valid_ext("toolong"));
    }

    #[test]
    fn ranges_for_video_seeking() {
        assert_eq!(range("bytes=0-", 100), Some((0, 99)));
        assert_eq!(range("bytes=10-19", 100), Some((10, 19)));
        assert_eq!(range("bytes=90-200", 100), Some((90, 99)));
        assert_eq!(range("bytes=-10", 100), Some((90, 99)));
        assert_eq!(range("bytes=100-", 100), None);
        assert_eq!(range("items=0-1", 100), None);
        assert_eq!(range("bytes=0-", 0), None);
    }

    #[test]
    fn the_newest_kept_files_stay() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..(KEEP + 3) {
            let n = format!("abhoth-{i}-x.png");
            std::fs::write(d.path().join(&n), b"p").unwrap();
            std::fs::write(
                meta_path(d.path(), &n),
                json!({"at": i, "mime": "image/png"}).to_string(),
            )
            .unwrap();
        }
        prune(d.path());
        let k = kept(d.path());
        assert_eq!(k.len(), KEEP);
        assert_eq!(k[0]["name"], format!("abhoth-{}-x.png", KEEP + 2));
        assert!(!d.path().join("abhoth-0-x.png").exists());
    }
}
