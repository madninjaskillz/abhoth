//! `TouchedPaths`: the files a project's session read or changed (the path argument of a read,
//! write or edit call that succeeded), so the file viewer can open one the agent read outside
//! the project on a server too (say /mnt/... on the server's own disk), and only that exact file.
//!
//! Only calls that succeeded count: a call refused by the directory restriction, a permission
//! or a hook must not open the file here instead.
//!
//! An index, not a transcript scan per request: it follows the session's live events, and on
//! its first miss it adds the images read earlier in the session's history once (a resumed
//! conversation's). At most [`MAX_PATHS`] paths are kept, the oldest dropped first.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};

use orca_core::live::{LiveEvent, LiveEventBus, LiveTranscriptItem, Subscription, types};
use serde_json::Value;

use crate::files::edit_tracker::{FILE_TOOLS, paths_from_args};
use crate::live::LiveSession;
use crate::paths;

/// The most paths one session's index keeps.
pub const MAX_PATHS: usize = 20_000;

/// Tools that read the file their path argument names (built-in and Pi / Claude names).
const READ_TOOLS: &[&str] = &["read_file", "read"];

/// How the Pi read tool's result starts when it read an image.
const IMAGE_READ: &str = "Read image file [";

fn touches_files(tool: &str) -> bool {
    READ_TOOLS
        .iter()
        .chain(FILE_TOOLS)
        .any(|t| t.eq_ignore_ascii_case(tool))
}

/// The calls of one tool now running. Results are paired with calls by order only, so when
/// several run at once a failure can't be pinned on one: then none of the batch counts.
#[derive(Default)]
struct Running {
    open: usize,
    failed: bool,
    paths: Vec<String>,
}

struct Index {
    running: HashMap<String, Running>,
    cwd: String,
    set: HashSet<String>,
    order: VecDeque<String>,
}

impl Index {
    /// The normalized absolute path's key (relative paths are the session folder's).
    fn key_of(&self, path: &str) -> Option<String> {
        let p = path.trim();
        if p.is_empty() || p.contains('\0') {
            return None;
        }
        let joined = if Path::new(p).is_absolute() {
            p.to_string()
        } else {
            Path::new(&self.cwd).join(p).to_string_lossy().to_string()
        };
        Some(paths::key(&paths::normalize(&joined).to_string_lossy()))
    }

    fn add(&mut self, touched: &[String]) {
        for p in touched {
            let Some(k) = self.key_of(p) else { continue };
            if self.set.insert(k.clone()) {
                self.order.push_back(k);
                if self.order.len() > MAX_PATHS
                    && let Some(old) = self.order.pop_front()
                {
                    self.set.remove(&old);
                }
            }
        }
    }

    fn on_event(&mut self, ev: &LiveEvent) {
        let text = |k: &str| ev.data.get(k).and_then(Value::as_str);
        match ev.kind.as_str() {
            // A cancelled turn's calls never get a result.
            types::TURN_START | types::TURN_END => self.running.clear(),
            types::TOOL_CALL => {
                let Some(name) = text("name").filter(|n| touches_files(n)) else {
                    return;
                };
                let r = self.running.entry(name.to_lowercase()).or_default();
                r.open += 1;
                r.paths.extend(paths_from_args(name, text("args")));
            }
            types::TOOL_RESULT => {
                let Some(name) = text("name").map(str::to_lowercase) else {
                    return;
                };
                let Some(r) = self.running.get_mut(&name) else {
                    return;
                };
                r.open = r.open.saturating_sub(1);
                // No flag: not known to have succeeded.
                r.failed |= ev.data.get("isError").and_then(Value::as_bool) != Some(false);
                if r.open == 0 {
                    let done = self.running.remove(&name).unwrap_or_default();
                    if !done.failed {
                        self.add(&done.paths);
                    }
                }
            }
            _ => {}
        }
    }

    /// A call in the stored history. Its error flag is a guess from the text (a refusal such as
    /// "Permission denied by user." isn't flagged), so only a read that returned an image counts.
    fn add_past(&mut self, item: &LiveTranscriptItem) {
        if let (Some(name), Some(result)) = (&item.tool_name, &item.result)
            && READ_TOOLS.iter().any(|t| t.eq_ignore_ascii_case(name))
            && result.starts_with(IMAGE_READ)
        {
            self.add(&paths_from_args(name, item.args.as_deref()));
        }
    }

    fn contains(&self, full: &Path) -> bool {
        self.set
            .contains(&paths::key(&paths::normalize_path(full).to_string_lossy()))
    }
}

/// One project session's touched paths. Dropping it unsubscribes.
pub struct TouchedPaths {
    index: Arc<Mutex<Index>>,
    seeded: tokio::sync::OnceCell<()>,
    _subscription: Subscription,
}

impl TouchedPaths {
    pub fn new(bus: &Arc<LiveEventBus>, working_directory: &str) -> Self {
        let index = Arc::new(Mutex::new(Index {
            running: HashMap::new(),
            cwd: working_directory.to_string(),
            set: HashSet::new(),
            order: VecDeque::new(),
        }));
        let i2 = index.clone();
        let sub = bus.subscribe(move |ev| i2.lock().unwrap().on_event(ev));
        Self {
            index,
            seeded: tokio::sync::OnceCell::new(),
            _subscription: sub,
        }
    }

    /// Did this session read or change exactly this absolute path?
    pub async fn contains(&self, session: &dyn LiveSession, full: &Path) -> bool {
        if !full.is_absolute() {
            return false;
        }
        if self.index.lock().unwrap().contains(full) {
            return true;
        }
        // The calls from before this process followed the session (a resumed conversation).
        self.seeded
            .get_or_init(|| async {
                let Ok(snap) = session.get_snapshot().await else {
                    return;
                };
                let mut index = self.index.lock().unwrap();
                for item in &snap.history {
                    index.add_past(item);
                }
                // The running turn from its start, apart from the live events followed since.
                let running = std::mem::take(&mut index.running);
                for ev in &snap.current_turn {
                    index.on_event(ev);
                }
                index.running = running;
            })
            .await;
        self.index.lock().unwrap().contains(full)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(bus: &LiveEventBus, tool: &str, path: &Path) {
        bus.publish_tool_call(tool, &json!({"path": path.to_string_lossy()}).to_string());
    }

    #[test]
    fn paths_of_calls_that_succeeded_are_indexed_exactly() {
        let bus = Arc::new(LiveEventBus::new());
        let dir = tempfile::tempdir().unwrap();
        let touched = TouchedPaths::new(&bus, &dir.path().join("proj").to_string_lossy());
        let has = |p: &Path| touched.index.lock().unwrap().contains(p);
        let out = dir.path().join("out");
        let pic = out.join("shot.png");
        call(&bus, "read_file", &pic);
        assert!(!has(&pic), "not before its result");
        bus.publish_tool_result("read_file", "ok", false, None);
        bus.publish_tool_call("edit_file", r#"{"file_path":"../notes.md"}"#);
        bus.publish_tool_result("edit_file", "ok", false, None);
        assert!(has(&pic));
        // Normalized: a dot segment names the same file.
        assert!(has(&out.join(".").join("shot.png")));
        // Relative paths are the session folder's.
        assert!(has(&dir.path().join("notes.md")));
        // Exact, not a prefix: the folder and a sibling are not touched.
        assert!(!has(&out));
        assert!(!has(&out.join("other.png")));
        assert!(!has(&out.join("shot.png.bak")));
    }

    #[test]
    fn refused_and_unfinished_calls_and_other_tools_open_nothing() {
        let bus = Arc::new(LiveEventBus::new());
        let dir = tempfile::tempdir().unwrap();
        let touched = TouchedPaths::new(&bus, &dir.path().to_string_lossy());
        let has = |p: &Path| touched.index.lock().unwrap().contains(p);
        let p = |n: &str| dir.path().join(n);
        call(&bus, "read", &p("refused"));
        bus.publish_tool_result("read", "outside the allowed directory", true, None);
        assert!(!has(&p("refused")));
        // Two at once, one refused: which one isn't known, so neither.
        call(&bus, "read", &p("a"));
        call(&bus, "read", &p("b"));
        bus.publish_tool_result("read", "ok", false, None);
        bus.publish_tool_result("read", "refused", true, None);
        assert!(!has(&p("a")) && !has(&p("b")));
        // Two at once, both fine.
        call(&bus, "read", &p("c"));
        call(&bus, "read", &p("d"));
        bus.publish_tool_result("read", "ok", false, None);
        bus.publish_tool_result("read", "ok", false, None);
        assert!(has(&p("c")) && has(&p("d")));
        // A tool that ignores a path argument didn't read the file.
        call(&bus, "progress", &p("x"));
        bus.publish_tool_result("progress", "ok", false, None);
        assert!(!has(&p("x")));
        // Cancelled: a later result isn't this call's.
        call(&bus, "read", &p("cancelled"));
        bus.publish_turn_start(0, "web");
        call(&bus, "read", &p("next"));
        bus.publish_tool_result("read", "ok", false, None);
        assert!(!has(&p("cancelled")) && has(&p("next")));
    }

    #[test]
    fn of_the_history_only_images_really_read_count() {
        let dir = tempfile::tempdir().unwrap();
        let mut index = Index {
            running: HashMap::new(),
            cwd: "/".into(),
            set: HashSet::new(),
            order: VecDeque::new(),
        };
        let p = |n: &str| dir.path().join(n);
        for (name, tool, result) in [
            ("ok.png", "read", Some("Read image file [image/png]")),
            ("denied.png", "read", Some("Permission denied by user.")),
            ("bash.png", "bash", Some("Read image file [image/png]")),
            ("none.png", "read", None),
        ] {
            index.add_past(&LiveTranscriptItem {
                kind: "tool".into(),
                text: None,
                tool_id: None,
                tool_name: Some(tool.into()),
                args: Some(json!({"path": p(name).to_string_lossy()}).to_string()),
                result: result.map(str::to_string),
                is_error: false,
            });
        }
        assert!(index.contains(&p("ok.png")));
        for n in ["denied.png", "bash.png", "none.png"] {
            assert!(!index.contains(&p(n)), "{n}");
        }
    }

    #[test]
    fn the_oldest_paths_go_first_past_the_limit() {
        let mut index = Index {
            running: HashMap::new(),
            cwd: "/".into(),
            set: HashSet::new(),
            order: VecDeque::new(),
        };
        let dir = tempfile::tempdir().unwrap();
        let p = |i: usize| dir.path().join(format!("{i}.txt"));
        for i in 0..=MAX_PATHS {
            index.add(&[p(i).to_string_lossy().into_owned()]);
        }
        assert_eq!(index.set.len(), MAX_PATHS);
        assert!(!index.contains(&p(0)));
        assert!(index.contains(&p(1)));
        assert!(index.contains(&p(MAX_PATHS)));
    }
}
