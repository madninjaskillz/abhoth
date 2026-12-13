//! Restore tabs on launch: each project tab keeps its conversation in the sessions folder
//! (`~/.abhoth/sessions/<id>.json`, the CLI's own format) and `project-sessions.json` says which
//! session each tab is on. At the next launch a tab resumes that session: the chat shows again
//! and the model gets the conversation back. A session that can't be read never blocks the
//! start: the tab opens a new conversation with a notice saying why.

use std::path::{Path, PathBuf};

use orca_core::session::{SessionManager, is_session_id, new_session_id};

use super::store::EngineChoiceStore;
use crate::live::{LiveSession, SavedSession};

/// What the host asks for (the desktop app; `--continue` / `--resume` on the command line).
#[derive(Debug, Clone, Default)]
pub struct SessionKeeping {
    /// The sessions folder (`<home>/sessions`).
    pub dir: PathBuf,
    /// Each tab resumes its last conversation (`desktop.restoreTabs`, or `--continue`).
    pub restore: bool,
    /// `--resume <id>`: the session the primary tab (the folder it was started in) resumes,
    /// whatever `restore` says.
    pub resume: Option<String>,
}

/// Saves each tab's conversation and resumes it at the next launch.
pub struct SessionKeeper {
    opts: SessionKeeping,
    links: EngineChoiceStore,
}

impl SessionKeeper {
    /// `state_dir`: where `project-sessions.json` lives (next to projects.json).
    pub fn new(state_dir: &Path, opts: SessionKeeping) -> Self {
        Self {
            links: EngineChoiceStore::new(state_dir, "project-sessions.json", ""),
            opts,
        }
    }

    /// The session a project tab is on (none before its first launch with keeping on).
    pub fn linked(&self, project_id: &str) -> Option<String> {
        self.links.get(project_id)
    }

    /// Tabs resume their last conversation (and the client reopens their editor tabs).
    pub fn restores(&self) -> bool {
        self.opts.restore
    }

    /// `--resume <id>` was given (the primary tab is the one to show first).
    pub fn resumes(&self) -> bool {
        self.opts.resume.is_some()
    }

    /// Which session a tab saves to and what it starts from; the tab is linked to it.
    pub fn plan(&self, project_id: &str, primary: bool) -> SavedSession {
        let linked = self.links.get(project_id).filter(|id| is_session_id(id));
        let asked = if primary {
            self.opts.resume.clone()
        } else {
            None
        };
        let wanted = match &asked {
            Some(id) => Some(id.clone()),
            // Another tab on the session --resume named would write the same file.
            None if self.opts.restore && linked != self.opts.resume => linked.clone(),
            None => None,
        };
        let fresh = |id: Option<String>, notice: Option<String>| SavedSession {
            dir: self.opts.dir.clone(),
            id: id.unwrap_or_else(new_session_id),
            restored: None,
            warn: notice.is_some(),
            notice,
        };
        let planned = match wanted {
            None => fresh(None, None),
            Some(id) => match SessionManager::with_dir(&self.opts.dir).load(&id) {
                Ok(Some(data)) if !data.messages.is_empty() => {
                    let n = data.messages.len();
                    let notice = format!(
                        "Resumed \u{201c}{}\u{201d} ({n} message{}). The model has the conversation; carry on below.",
                        data.title,
                        if n == 1 { "" } else { "s" }
                    );
                    SavedSession {
                        dir: self.opts.dir.clone(),
                        id,
                        restored: Some(data),
                        notice: Some(notice),
                        warn: false,
                    }
                }
                // Nothing said yet in the last one: carry on with the same id.
                Ok(Some(_)) => fresh(Some(id), None),
                Ok(None) if asked.is_some() => fresh(
                    None,
                    Some(format!(
                        "Session {id} was not found, so this is a new conversation."
                    )),
                ),
                Ok(None) => fresh(Some(id), None),
                Err(e) => {
                    tracing::warn!("restore tabs: session {id} could not be read: {e}");
                    fresh(
                        None,
                        Some(format!(
                            "The last conversation (session {id}) could not be read, so this is a new one. Its file is still in the sessions folder. ({e})"
                        )),
                    )
                }
            },
        };
        self.links.set(project_id, &planned.id);
        planned
    }

    /// Plan the tab's session and hand it to the session.
    pub fn attach(&self, project_id: &str, primary: bool, session: &dyn LiveSession) {
        session.keep_saved(self.plan(project_id, primary));
    }

    /// `/clear` started a new conversation in the tab, saved as `id`: the next launch resumes
    /// that one (the old one's file stays in the sessions folder).
    pub fn relink(&self, project_id: &str, id: &str) {
        if is_session_id(id) {
            self.links.set(project_id, id);
        }
    }

    /// A closed tab: its link goes (the session file stays; `abhoth sessions` lists it).
    pub fn forget(&self, project_id: &str) {
        self.links.remove(project_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orca_core::client::ChatMessage;
    use orca_core::session::EngineRef;

    fn keeper(state: &Path, restore: bool, resume: Option<&str>) -> SessionKeeper {
        SessionKeeper::new(
            state,
            SessionKeeping {
                dir: state.join("sessions"),
                restore,
                resume: resume.map(str::to_string),
            },
        )
    }

    fn save(state: &Path, id: &str, text: &str) {
        SessionManager::with_dir(state.join("sessions"))
            .save_in(
                &[ChatMessage::user(text), ChatMessage::assistant(text)],
                id,
                &EngineRef::default(),
                state,
            )
            .unwrap();
    }

    #[test]
    fn a_tab_resumes_its_linked_session_and_keeps_its_id() {
        let dir = tempfile::tempdir().unwrap();
        let first = keeper(dir.path(), true, None).plan("p1", false);
        assert!(first.restored.is_none() && first.notice.is_none());
        save(dir.path(), &first.id, "hello there");
        let next = keeper(dir.path(), true, None).plan("p1", false);
        assert_eq!(next.id, first.id);
        let data = next.restored.expect("restored");
        assert_eq!(data.messages.len(), 2);
        assert!(!next.warn);
        assert!(next.notice.unwrap().contains("hello there"));
    }

    /// `/clear`: the tab now resumes the new conversation; the old file is left alone.
    #[test]
    fn a_cleared_tab_resumes_its_new_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let first = keeper(dir.path(), true, None).plan("p1", false);
        save(dir.path(), &first.id, "before the clear");
        let next = new_session_id();
        keeper(dir.path(), true, None).relink("p1", &next);
        save(dir.path(), &next, "after the clear");
        let resumed = keeper(dir.path(), true, None).plan("p1", false);
        assert_eq!(resumed.id, next);
        assert!(resumed.notice.unwrap().contains("after the clear"));
        assert!(
            SessionManager::with_dir(dir.path().join("sessions"))
                .load(&first.id)
                .unwrap()
                .is_some()
        );
        // Not an id: ignored.
        keeper(dir.path(), true, None).relink("p1", "../x");
        assert_eq!(keeper(dir.path(), true, None).linked("p1"), Some(next));
    }

    #[test]
    fn restore_off_starts_each_launch_fresh_and_relinks() {
        let dir = tempfile::tempdir().unwrap();
        let first = keeper(dir.path(), true, None).plan("p1", false);
        save(dir.path(), &first.id, "old");
        let off = keeper(dir.path(), false, None).plan("p1", false);
        assert!(off.restored.is_none() && off.notice.is_none());
        assert_ne!(off.id, first.id);
        assert_eq!(
            keeper(dir.path(), false, None).linked("p1"),
            Some(off.id.clone())
        );
    }

    #[test]
    fn a_corrupt_session_opens_fresh_with_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let first = keeper(dir.path(), true, None).plan("p1", false);
        std::fs::create_dir_all(dir.path().join("sessions")).unwrap();
        std::fs::write(
            dir.path()
                .join("sessions")
                .join(format!("{}.json", first.id)),
            "{ not json",
        )
        .unwrap();
        let next = keeper(dir.path(), true, None).plan("p1", false);
        assert!(next.restored.is_none());
        assert_ne!(next.id, first.id, "the broken file is left alone");
        assert!(next.warn);
        assert!(next.notice.unwrap().contains("could not be read"));
    }

    #[test]
    fn a_missing_session_file_is_a_quiet_fresh_start() {
        let dir = tempfile::tempdir().unwrap();
        let first = keeper(dir.path(), true, None).plan("p1", false);
        // No turn was ever saved: the same id, nothing to say.
        let next = keeper(dir.path(), true, None).plan("p1", false);
        assert_eq!(next.id, first.id);
        assert!(next.restored.is_none() && next.notice.is_none());
    }

    #[test]
    fn resume_picks_the_primary_tabs_session_even_with_restore_off() {
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), "abc12345", "from the command line");
        let k = keeper(dir.path(), false, Some("abc12345"));
        assert!(k.resumes());
        let primary = k.plan("main", true);
        assert_eq!(primary.id, "abc12345");
        assert!(primary.restored.is_some());
        // Another tab never resumes it too.
        let other = k.plan("other", false);
        assert!(other.restored.is_none());
        // An unknown id says so.
        let missing = keeper(dir.path(), false, Some("nope0000")).plan("main", true);
        assert!(missing.restored.is_none() && missing.warn);
        assert!(missing.notice.unwrap().contains("not found"));
    }

    #[test]
    fn a_closed_tab_forgets_its_link_but_not_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let k = keeper(dir.path(), true, None);
        let s = k.plan("p1", false);
        save(dir.path(), &s.id, "keep me");
        k.forget("p1");
        assert_eq!(k.linked("p1"), None);
        assert!(
            dir.path()
                .join("sessions")
                .join(format!("{}.json", s.id))
                .is_file()
        );
    }
}
