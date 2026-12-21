//! Whether a shell command changed the workspace's files. The progress check behind the
//! iteration budget ([`super::long_task::LongTaskMonitor::assess_progress`]) counts only
//! file-editing tools as code changes, so a turn that edits through `bash` (`sed -i`, a heredoc,
//! a generator script) looked like "no file changes" and was stopped while it was working.
//!
//! A snapshot before and after each shell call settles it cheaply:
//! - in a git work tree, `git status --porcelain=v2 --branch` over the workspace (changed and
//!   untracked files, gitignored ones left out, plus HEAD) and each listed file's size and
//!   modification time: an edit, a new file, a deletion, a revert or a commit all show;
//! - elsewhere, a bounded walk of the workspace (size and modification time of each file); a
//!   workspace too big to walk quickly is not checked.
//!
//! Build output never counts: paths under `target/`, `build/`, `dist/`, `obj/`, `node_modules/`
//! (and similar) are left out, as are gitignored files, so a build is not progress.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// Directories whose files are build output or caches, never progress.
const IGNORED_DIRS: &[&str] = &[
    "target",
    "build",
    "dist",
    "obj",
    "node_modules",
    "__pycache__",
    ".git",
    ".gradle",
    ".next",
    ".venv",
];

/// The fallback walk gives up past this many files (the workspace is then not checked).
const MAX_WALK_FILES: usize = 3000;
/// ... or this deep.
const MAX_WALK_DEPTH: usize = 12;
/// A snapshot slower than this turns the check off for the session (a huge repo or a slow
/// network share must not slow every shell call down).
pub const SLOW_SNAPSHOT: Duration = Duration::from_millis(1500);

/// Size and modification time of one file (`None` when it does not exist).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    meta.is_file().then(|| Stamp {
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

/// The workspace's files as far as change detection cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceSnapshot {
    /// The directory paths are resolved against (the repository root in git mode).
    root: PathBuf,
    /// The commit checked out (git mode).
    head: Option<String>,
    /// Relative path ('/' separated) -> stamp (`None`: listed by git but gone).
    files: BTreeMap<String, Option<Stamp>>,
}

/// What changed between two snapshots.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceDiff {
    /// Files created, changed or deleted (absolute, '/' separated), sorted.
    pub paths: Vec<String>,
    /// A commit, checkout or reset moved HEAD.
    pub head_moved: bool,
}

impl WorkspaceDiff {
    pub fn is_change(&self) -> bool {
        self.head_moved || !self.paths.is_empty()
    }
}

impl WorkspaceSnapshot {
    /// Snapshot `dir` (blocking: run it off the async runtime). `None`: not checked (no such
    /// directory, or too big to walk without git).
    pub fn take(dir: &Path) -> Option<Self> {
        if !dir.is_dir() {
            return None;
        }
        match git_root(dir) {
            Some(root) => Self::from_git(dir, &root),
            None => Self::from_walk(dir),
        }
    }

    fn from_git(dir: &Path, root: &Path) -> Option<Self> {
        let out = git_command()
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "core.quotepath=off",
                "status",
                "--porcelain=v2",
                "--branch",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=all",
                "--",
                ".",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let (head, paths) = parse_porcelain_v2(&text);
        let files = paths
            .into_iter()
            .filter(|p| !is_build_output(p))
            .map(|p| {
                let s = stamp(&root.join(&p));
                (p, s)
            })
            .collect();
        Some(Self {
            root: root.to_path_buf(),
            head,
            files,
        })
    }

    fn from_walk(dir: &Path) -> Option<Self> {
        let mut files = BTreeMap::new();
        let mut stack: Vec<(PathBuf, usize)> = vec![(dir.to_path_buf(), 0)];
        while let Some((d, depth)) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&d) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if kind.is_dir() {
                    if is_ignored_dir(&name) || name.starts_with('.') {
                        continue;
                    }
                    if depth + 1 > MAX_WALK_DEPTH {
                        return None;
                    }
                    stack.push((entry.path(), depth + 1));
                } else if kind.is_file() {
                    if files.len() >= MAX_WALK_FILES {
                        return None;
                    }
                    let path = entry.path();
                    let rel = path
                        .strip_prefix(dir)
                        .unwrap_or(&path)
                        .to_string_lossy()
                        .replace('\\', "/");
                    files.insert(rel, stamp(&path));
                }
            }
        }
        Some(Self {
            root: dir.to_path_buf(),
            head: None,
            files,
        })
    }

    /// What changed from `self` (before) to `after`. Snapshots of different kinds or roots
    /// (the command changed what the workspace is) compare as unchanged.
    pub fn diff(&self, after: &WorkspaceSnapshot) -> WorkspaceDiff {
        if self.root != after.root {
            return WorkspaceDiff::default();
        }
        let mut changed: Vec<&str> = Vec::new();
        for (path, before) in &self.files {
            match after.files.get(path) {
                Some(now) if now == before => {}
                Some(_) => changed.push(path),
                // No longer listed (git: reverted, or committed): a change when the file itself
                // differs now; a commit alone shows as HEAD moving.
                None => {
                    let now = stamp(&self.root.join(path));
                    if now != *before {
                        changed.push(path);
                    }
                }
            }
        }
        for (path, now) in &after.files {
            if !self.files.contains_key(path) {
                // Newly listed: a new file, or (git) a clean tracked file edited or deleted.
                if now.is_some() || self.head.is_some() {
                    changed.push(path);
                }
            }
        }
        changed.sort_unstable();
        changed.dedup();
        let root = self.root.to_string_lossy().replace('\\', "/");
        let root = root.trim_end_matches('/');
        WorkspaceDiff {
            paths: changed.iter().map(|p| format!("{root}/{p}")).collect(),
            head_moved: self.head.is_some() && after.head.is_some() && self.head != after.head,
        }
    }
}

/// `git` with no console window: from the GUI desktop app a console child otherwise gets a new
/// console, which Windows Terminal opens as a tab that flashes up on every shell call.
fn git_command() -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut cmd = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

/// The git work tree root `dir` is in, cached per directory (`None`: not in one, or no git).
fn git_root(dir: &Path) -> Option<PathBuf> {
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, Option<PathBuf>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    if let Some(hit) = CACHE.lock().unwrap().get(dir) {
        return hit.clone();
    }
    let root = git_command()
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|r| !r.is_empty())
        .map(PathBuf::from);
    CACHE
        .lock()
        .unwrap()
        .insert(dir.to_path_buf(), root.clone());
    root
}

/// HEAD and the listed paths (relative to the repository root) of `git status --porcelain=v2
/// --branch -z` output.
pub fn parse_porcelain_v2(text: &str) -> (Option<String>, Vec<String>) {
    let mut head = None;
    let mut paths = Vec::new();
    let mut fields = text.split('\0');
    while let Some(entry) = fields.next() {
        if let Some(oid) = entry.strip_prefix("# branch.oid ") {
            head = Some(oid.to_string());
            continue;
        }
        let path = match entry.as_bytes().first() {
            // "1 XY sub mH mI mW hH hI path"
            Some(b'1') => entry.splitn(9, ' ').nth(8),
            // "2 XY sub mH mI mW hH hI Xscore path", then the original path as its own field
            Some(b'2') => {
                let p = entry.splitn(10, ' ').nth(9);
                if let Some(orig) = fields.next().filter(|o| !o.is_empty()) {
                    paths.push(orig.to_string());
                }
                p
            }
            // "u XY sub m1 m2 m3 mW h1 h2 h3 path"
            Some(b'u') => entry.splitn(11, ' ').nth(10),
            // "? path"
            Some(b'?') => entry.get(2..),
            _ => None,
        };
        if let Some(p) = path.filter(|p| !p.is_empty()) {
            paths.push(p.to_string());
        }
    }
    (head, paths)
}

fn is_ignored_dir(name: &str) -> bool {
    IGNORED_DIRS.iter().any(|d| d.eq_ignore_ascii_case(name))
}

/// A path inside a build-output or cache directory (any component).
pub fn is_build_output(rel: &str) -> bool {
    let mut parts: Vec<&str> = rel.split(['/', '\\']).collect();
    parts.pop(); // the file name itself
    parts.iter().any(|p| is_ignored_dir(p))
}

/// Shell tools whose calls are checked.
pub fn is_shell_tool(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "bash" | "shell" | "run_command" | "execute_command" | "powershell"
    )
}

/// Snapshot off the async runtime; also reports how long it took.
pub async fn snapshot(dir: PathBuf) -> (Option<WorkspaceSnapshot>, Duration) {
    tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        let s = WorkspaceSnapshot::take(&dir);
        (s, started.elapsed())
    })
    .await
    .unwrap_or((None, Duration::ZERO))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> bool {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// A temp git repo with one committed file and a .gitignore for `ignored.log`, or `None`
    /// when git is not installed.
    fn repo() -> Option<tempfile::TempDir> {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        if !git(p, &["init", "-q"]) {
            return None;
        }
        std::fs::write(p.join("main.c"), "int main(){}\n").unwrap();
        std::fs::write(p.join(".gitignore"), "ignored.log\n").unwrap();
        assert!(git(p, &["add", "."]));
        assert!(git(
            p,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "init"
            ]
        ));
        Some(dir)
    }

    fn touch_later(path: &Path, content: &str) {
        // A different size is enough even on filesystems with coarse timestamps.
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn porcelain_v2_gives_head_and_every_kind_of_path() {
        let text = "# branch.oid abc123\0# branch.head main\0\
            1 .M N... 100644 100644 100644 1111 1111 src/game.c\0\
            2 R. N... 100644 100644 100644 2222 2222 R100 src/new name.c\0src/old.c\0\
            u UU N... 100644 100644 100644 100644 3 3 3 merge.txt\0\
            ? notes/todo.md\0";
        let (head, paths) = parse_porcelain_v2(text);
        assert_eq!(head.as_deref(), Some("abc123"));
        assert_eq!(
            paths,
            [
                "src/game.c",
                "src/old.c",
                "src/new name.c",
                "merge.txt",
                "notes/todo.md"
            ]
        );
    }

    #[test]
    fn build_output_paths_are_not_changes() {
        assert!(is_build_output("target/debug/app.exe"));
        assert!(is_build_output("game/build/main.o"));
        assert!(is_build_output("web/node_modules/x/index.js"));
        assert!(!is_build_output("src/build.rs"));
        assert!(!is_build_output("src/bin/tool.rs"));
        assert!(!is_build_output("main.c"));
    }

    #[test]
    fn git_edit_new_file_and_delete_are_changes() {
        let Some(dir) = repo() else { return };
        let p = dir.path();
        let before = WorkspaceSnapshot::take(p).unwrap();
        assert!(before.head.is_some());
        assert!(before.files.is_empty());
        touch_later(&p.join("main.c"), "int main(){return 1;}\n");
        std::fs::write(p.join("added.c"), "x").unwrap();
        let after = WorkspaceSnapshot::take(p).unwrap();
        let d = before.diff(&after);
        assert!(d.is_change());
        assert_eq!(d.paths.len(), 2, "{:?}", d.paths);
        assert!(d.paths.iter().any(|x| x.ends_with("/main.c")));
        assert!(d.paths.iter().any(|x| x.ends_with("/added.c")));

        // Editing an already-modified file again is a change too.
        let again = WorkspaceSnapshot::take(p).unwrap();
        touch_later(&p.join("main.c"), "int main(){return 22;}\n");
        let d = again.diff(&WorkspaceSnapshot::take(p).unwrap());
        assert_eq!(d.paths.len(), 1);

        // Deleting the new file, and reverting main.c, are changes.
        let s = WorkspaceSnapshot::take(p).unwrap();
        std::fs::remove_file(p.join("added.c")).unwrap();
        assert!(git(p, &["checkout", "--", "main.c"]));
        let d = s.diff(&WorkspaceSnapshot::take(p).unwrap());
        assert_eq!(d.paths.len(), 2, "{:?}", d.paths);
    }

    #[test]
    fn git_reads_builds_and_ignored_files_are_not_changes() {
        let Some(dir) = repo() else { return };
        let p = dir.path();
        let before = WorkspaceSnapshot::take(p).unwrap();
        let _ = std::fs::read_to_string(p.join("main.c")).unwrap();
        std::fs::create_dir_all(p.join("target/debug")).unwrap();
        std::fs::write(p.join("target/debug/app"), "bin").unwrap();
        std::fs::create_dir_all(p.join("build")).unwrap();
        std::fs::write(p.join("build/main.o"), "obj").unwrap();
        std::fs::write(p.join("ignored.log"), "log").unwrap();
        let after = WorkspaceSnapshot::take(p).unwrap();
        assert!(
            !before.diff(&after).is_change(),
            "{:?}",
            before.diff(&after)
        );
    }

    #[test]
    fn git_commit_moves_head() {
        let Some(dir) = repo() else { return };
        let p = dir.path();
        let before = WorkspaceSnapshot::take(p).unwrap();
        touch_later(&p.join("main.c"), "changed\n");
        assert!(git(p, &["add", "."]));
        assert!(git(
            p,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "2"
            ]
        ));
        let d = before.diff(&WorkspaceSnapshot::take(p).unwrap());
        assert!(d.head_moved);
        assert!(d.is_change());
    }

    #[test]
    fn walk_outside_git_sees_edits_and_skips_build_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        // (a temp dir is outside any repository on CI and dev machines)
        if git_root(p).is_some() {
            return;
        }
        std::fs::write(p.join("a.txt"), "1").unwrap();
        let before = WorkspaceSnapshot::take(p).unwrap();
        std::fs::create_dir_all(p.join("target")).unwrap();
        std::fs::write(p.join("target/out.bin"), "x").unwrap();
        let mid = WorkspaceSnapshot::take(p).unwrap();
        assert!(!before.diff(&mid).is_change());
        std::fs::write(p.join("a.txt"), "22").unwrap();
        std::fs::create_dir_all(p.join("src")).unwrap();
        std::fs::write(p.join("src/b.txt"), "b").unwrap();
        let d = mid.diff(&WorkspaceSnapshot::take(p).unwrap());
        assert_eq!(d.paths.len(), 2, "{:?}", d.paths);
    }

    #[test]
    fn walk_gives_up_on_a_huge_tree() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        if git_root(p).is_some() {
            return;
        }
        for i in 0..=MAX_WALK_FILES {
            std::fs::write(p.join(format!("f{i}")), "").unwrap();
        }
        assert!(WorkspaceSnapshot::take(p).is_none());
    }

    #[test]
    fn shell_tools_are_checked() {
        assert!(is_shell_tool("bash"));
        assert!(is_shell_tool("Bash"));
        assert!(is_shell_tool("run_command"));
        assert!(!is_shell_tool("read_file"));
        assert!(!is_shell_tool("run_tests"));
    }
}
