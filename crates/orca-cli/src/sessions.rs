//! `--continue` / `--resume <id>` (Program.cs): which saved session a run starts from;
//! `--resume` without an id picks one from a list, and `abhoth sessions` lists them.
//!
//! The notices go to stderr, which is where the C# build's console writes them in `--print`
//! mode (stdout stays the JSON). An unknown `--resume` id ends the run with exit code 0, as in C#.

use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;
use std::time::{Duration, SystemTime};

use orca_core::client::ChatMessage;
use orca_core::session::{SessionData, SessionManager, session_to_messages};

use crate::args::CliArgs;

/// A session to continue: its id and conversation (system prompt first, if it had one).
pub struct RestoredSession {
    pub id: String,
    pub messages: Vec<ChatMessage>,
    /// The bridge engine that ran it and that CLI's session id (resumed when it runs again).
    pub engine: orca_core::session::EngineRef,
}

pub enum Restore {
    /// Start a new conversation.
    Fresh,
    Resumed(RestoredSession),
    /// `--resume <id>` named no saved session: the run stops (exit code 0).
    NotFound,
    /// The session file could not be read: the run stops (exit code 1).
    Unreadable,
    /// `--resume` without an id and nothing was picked: the run stops (exit code 0, or 2
    /// when there was no terminal to ask in).
    NotPicked {
        code: i32,
    },
}

/// Pick the session for `-c` / `-r`, printing the same notices as C#.
pub fn restore_from_args(args: &CliArgs, sessions: &SessionManager, cwd: &Path) -> Restore {
    if !args.continue_session && args.resume_session_id.is_none() && !args.resume_picker {
        return Restore::Fresh;
    }
    let data = if args.resume_picker && args.resume_session_id.is_none() {
        let list = sessions.list();
        let stdin = std::io::stdin();
        if !stdin.is_terminal() {
            let mut err = std::io::stderr();
            let _ = write!(err, "{}", list_text(&list, RECENT, SystemTime::now()));
            let _ = writeln!(err, "Name one: abhoth --resume <id>");
            return Restore::NotPicked { code: 2 };
        }
        match pick(&list, &mut stdin.lock(), &mut std::io::stderr()) {
            Some(s) => s,
            None => return Restore::NotPicked { code: 0 },
        }
    } else if let Some(id) = &args.resume_session_id {
        match sessions.load(id) {
            Ok(Some(s)) => s,
            Ok(None) => {
                eprintln!("Session not found: {id}");
                return Restore::NotFound;
            }
            Err(e) => {
                // C# lets the exception end the program.
                eprintln!("Session {id} could not be read: {e}");
                return Restore::Unreadable;
            }
        }
    } else {
        // --continue: the most recent session from this directory, else from anywhere.
        match sessions.latest_for(cwd) {
            Some((s, elsewhere)) => {
                if elsewhere {
                    eprintln!(
                        "No session for this directory \u{2014} resuming most recent from elsewhere."
                    );
                }
                s
            }
            None => {
                eprintln!("No saved sessions to continue.");
                return Restore::Fresh;
            }
        }
    };
    eprintln!(
        "Resumed session: {} ({} messages)",
        data.title,
        data.messages.len()
    );
    Restore::Resumed(RestoredSession {
        id: data.id.clone(),
        messages: session_to_messages(&data),
        engine: orca_core::session::EngineRef::of(&data),
    })
}

/// How many sessions the picker and `abhoth sessions` show by default.
pub const RECENT: usize = 20;

/// "5 min ago", "3 h ago", "2 days ago".
fn ago(then: SystemTime, now: SystemTime) -> String {
    let s = now.duration_since(then).unwrap_or(Duration::ZERO).as_secs();
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        86_400..172_800 => "yesterday".into(),
        _ => format!("{} days ago", s / 86_400),
    }
}

/// One line, cut to `n` characters with an ellipsis.
fn clip(text: &str, n: usize) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= n {
        one_line
    } else {
        let cut: String = one_line.chars().take(n.saturating_sub(1)).collect();
        format!("{cut}\u{2026}")
    }
}

/// The most recent `limit` sessions, numbered: id, when, messages, title and folder.
pub fn list_text(list: &[SessionData], limit: usize, now: SystemTime) -> String {
    if list.is_empty() {
        return "No saved sessions.\n".into();
    }
    let mut out = String::new();
    for (i, s) in list.iter().take(limit).enumerate() {
        out.push_str(&format!(
            "{:>3}. {:<10} {:<13} {:>4} msgs  {}\n",
            i + 1,
            s.id,
            ago(s.updated_at.to_system_time(), now),
            s.messages.len(),
            clip(&s.title, 60),
        ));
        if let Some(dir) = &s.working_directory {
            out.push_str(&format!("     {dir}\n"));
        }
    }
    if list.len() > limit {
        out.push_str(&format!(
            "({} more; abhoth sessions --all lists every one)\n",
            list.len() - limit
        ));
    }
    out
}

/// `--resume` without an id: the recent sessions, then a number (or an id) read from `input`.
/// Enter, or an answer that names none, picks nothing.
pub fn pick(
    list: &[SessionData],
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> Option<SessionData> {
    let _ = write!(out, "{}", list_text(list, RECENT, SystemTime::now()));
    if list.is_empty() {
        return None;
    }
    let shown = list.len().min(RECENT);
    let _ = write!(out, "Resume which? [1-{shown}, or an id; Enter cancels] ");
    let _ = out.flush();
    let mut line = String::new();
    input.read_line(&mut line).ok()?;
    let answer = line.trim();
    if answer.is_empty() {
        return None;
    }
    let found = match answer.parse::<usize>() {
        Ok(n) if (1..=shown).contains(&n) => list.get(n - 1).cloned(),
        _ => list.iter().find(|s| s.id == answer).cloned(),
    };
    if found.is_none() {
        let _ = writeln!(out, "No such session: {answer}");
    }
    found
}

/// `abhoth sessions [--all] [-n <count>]`: the saved sessions, most recent first; exit code.
pub fn list_command(args: &[String], sessions: &SessionManager) -> i32 {
    let mut limit = RECENT;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--all" | "-a" => limit = usize::MAX,
            "-n" | "--limit" => {
                match args.get(i + 1).and_then(|v| v.parse::<usize>().ok()) {
                    Some(n) => limit = n.max(1),
                    None => {
                        eprintln!("abhoth sessions: -n needs a number");
                        return 2;
                    }
                }
                i += 1;
            }
            "--help" | "-h" => {
                println!(
                    "abhoth sessions [--all] [-n <count>]: the saved sessions, most recent first.\n\
                     Resume one with abhoth --resume <id> (abhoth --resume alone asks which), or\n\
                     the last one in this folder with abhoth --continue. abhoth-desktop takes the\n\
                     same flags: --resume <id> opens that session's folder and resumes it."
                );
                return 0;
            }
            other => {
                eprintln!("abhoth sessions: unknown option {other}");
                return 2;
            }
        }
        i += 1;
    }
    print!("{}", list_text(&sessions.list(), limit, SystemTime::now()));
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use orca_core::session::EngineRef;

    fn saved(m: &SessionManager, text: &str) -> String {
        m.save(
            &[ChatMessage::user(text), ChatMessage::assistant("ok")],
            None,
            None,
        )
        .unwrap()
    }

    #[test]
    fn the_list_numbers_recent_sessions_with_their_folder() {
        let dir = tempfile::tempdir().unwrap();
        let m = SessionManager::with_dir(dir.path());
        let id = saved(&m, "fix the parser");
        let text = list_text(&m.list(), RECENT, SystemTime::now());
        assert!(text.contains(&id), "{text}");
        assert!(text.contains("  1. "), "{text}");
        assert!(text.contains("fix the parser"), "{text}");
        assert!(text.contains("2 msgs"), "{text}");
        assert_eq!(
            list_text(&[], RECENT, SystemTime::now()),
            "No saved sessions.\n"
        );
    }

    #[test]
    fn the_picker_takes_a_number_or_an_id_and_enter_cancels() {
        let dir = tempfile::tempdir().unwrap();
        let m = SessionManager::with_dir(dir.path());
        let id = saved(&m, "only one");
        let list = m.list();
        let mut out = Vec::new();
        let got = pick(&list, &mut "1\n".as_bytes(), &mut out).unwrap();
        assert_eq!(got.id, id);
        let line = format!("{id}\n");
        let got = pick(&list, &mut line.as_bytes(), &mut out).unwrap();
        assert_eq!(got.id, id);
        assert!(pick(&list, &mut "\n".as_bytes(), &mut out).is_none());
        assert!(pick(&list, &mut "7\n".as_bytes(), &mut out).is_none());
        assert!(String::from_utf8(out).unwrap().contains("Resume which?"));
    }

    #[test]
    fn ago_reads_naturally() {
        let now = SystemTime::now();
        let back = |s: u64| now - Duration::from_secs(s);
        assert_eq!(ago(back(5), now), "just now");
        assert_eq!(ago(back(300), now), "5 min ago");
        assert_eq!(ago(back(7200), now), "2 h ago");
        assert_eq!(ago(back(90_000), now), "yesterday");
        assert_eq!(ago(back(3 * 86_400), now), "3 days ago");
    }

    #[test]
    fn resume_carries_the_engine_and_its_session_id() {
        let dir = tempfile::tempdir().unwrap();
        let m = SessionManager::with_dir(dir.path());
        let engine = EngineRef {
            engine: Some("codex".into()),
            engine_session_id: Some("thread-1".into()),
        };
        let id = m
            .save_with_engine(&[ChatMessage::user("hi")], None, None, &engine)
            .unwrap();
        let args = CliArgs::parse(&["--resume".to_string(), id.clone()], dir.path());
        let Restore::Resumed(r) = restore_from_args(&args, &m, dir.path()) else {
            panic!("not resumed");
        };
        assert_eq!(r.id, id);
        assert_eq!(r.engine, engine);
    }
}
