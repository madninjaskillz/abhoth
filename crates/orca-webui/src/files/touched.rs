//! `TouchedPaths`: the files a project's session named in its tool calls (a read, write or edit
//! call's path argument), so the file viewer can open one the agent read outside the project on
//! a server too (say /mnt/... on the server's own disk), and only that exact file.
//!
//! An index, not a transcript scan per request: it follows the session's live events, and on
//! its first miss it adds the tool calls already in the session's history once (a resumed
//! conversation's). At most [`MAX_PATHS`] paths are kept, the oldest dropped first.

use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};

use orca_core::live::{LiveEvent, LiveEventBus, Subscription, types};
use serde_json::Value;

use crate::files::edit_tracker::paths_from_args;
use crate::live::LiveSession;
use crate::paths;

/// The most paths one session's index keeps.
pub const MAX_PATHS: usize = 20_000;

struct Index {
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

    fn add_call(&mut self, name: &str, args: Option<&str>) {
        for p in paths_from_args(name, args) {
            let Some(k) = self.key_of(&p) else { continue };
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
        if ev.kind == types::TOOL_CALL {
            let s = |k: &str| ev.data.get(k).and_then(Value::as_str);
            if let Some(name) = s("name") {
                self.add_call(name, s("args"));
            }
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

    /// Did a tool call of this session name exactly this absolute path?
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
                    if let Some(name) = &item.tool_name {
                        index.add_call(name, item.args.as_deref());
                    }
                }
                for ev in &snap.current_turn {
                    index.on_event(ev);
                }
            })
            .await;
        self.index.lock().unwrap().contains(full)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_call_paths_are_indexed_exactly() {
        let bus = Arc::new(LiveEventBus::new());
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("proj");
        let touched = TouchedPaths::new(&bus, &cwd.to_string_lossy());
        let out = dir.path().join("out");
        let pic = out.join("shot.png");
        bus.publish_tool_call(
            "read_file",
            &serde_json::json!({"path": pic.to_string_lossy()}).to_string(),
        );
        bus.publish_tool_call("edit_file", r#"{"file_path":"../notes.md"}"#);
        let index = touched.index.lock().unwrap();
        assert!(index.contains(&pic));
        // Normalized: a dot segment names the same file.
        assert!(index.contains(&out.join(".").join("shot.png")));
        // Relative paths are the session folder's.
        assert!(index.contains(&dir.path().join("notes.md")));
        // Exact, not a prefix: the folder and a sibling are not touched.
        assert!(!index.contains(&out));
        assert!(!index.contains(&out.join("other.png")));
        assert!(!index.contains(&out.join("shot.png.bak")));
    }

    #[test]
    fn the_oldest_paths_go_first_past_the_limit() {
        let mut index = Index {
            cwd: "/".into(),
            set: HashSet::new(),
            order: VecDeque::new(),
        };
        let dir = tempfile::tempdir().unwrap();
        let p = |i: usize| dir.path().join(format!("{i}.txt"));
        for i in 0..=MAX_PATHS {
            let args = serde_json::json!({"path": p(i).to_string_lossy()}).to_string();
            index.add_call("read_file", Some(&args));
        }
        assert_eq!(index.set.len(), MAX_PATHS);
        assert!(!index.contains(&p(0)));
        assert!(index.contains(&p(1)));
        assert!(index.contains(&p(MAX_PATHS)));
    }
}
