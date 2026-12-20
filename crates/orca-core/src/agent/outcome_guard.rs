//! Loop guards that look at what tools returned rather than at their arguments:
//!
//! - **Soft errors**: a shell call that exits 0 while its output plainly says it failed
//!   (`curl ... | head -5` over an HTTP 400, `cmd || true`, a pipe that swallows the status).
//!   Only the guards' bookkeeping sees it; the model's tool result is unchanged.
//! - **Error signatures**: a failure's key error lines with numbers, paths, URLs, file names
//!   and ids taken out, so `probe1.tar.zst` … `probe15.tar.zst` failing the same way share one.
//! - **Repeated outcomes** ([`OutcomeTracker`]): different arguments that keep producing the
//!   same failure, with no file change between them. The doom-loop and retry-loop guards
//!   only catch identical arguments; this one catches the model varying them around a wall.
//!
//! Deterministic and pure: the turn loop feeds it each call's outcome and acts on the verdict.

use std::sync::LazyLock;

use regex::Regex;

/// Same-signature failures (since the last file change) that earn a corrective nudge.
pub const REPEATED_OUTCOME_THRESHOLD: usize = 4;
/// Further failures with the nudged signature that end the turn.
pub const REPEATED_OUTCOME_AFTER_NUDGE: usize = 2;
/// Calls the count looks back over (older ones fall out of the window).
pub const REPEATED_OUTCOME_WINDOW: usize = 12;

/// Most characters of a signature (whole) and of one of its lines.
const SIGNATURE_MAX_CHARS: usize = 300;
const SIGNATURE_LINE_MAX_CHARS: usize = 160;

/// Shell tools whose exit-0 output is checked for soft errors (the names models and engines
/// use for the shell; compared case-insensitively).
const SHELL_TOOLS: &[&str] = &[
    "bash",
    "shell",
    "sh",
    "run_command",
    "execute",
    "execute_command",
    "exec_command",
    "powershell",
    "pwsh",
    "terminal",
];

/// Whether `name` is a shell tool for soft-error detection.
pub fn is_shell_tool(name: &str) -> bool {
    SHELL_TOOLS.iter().any(|t| t.eq_ignore_ascii_case(name))
}

/// The output line that shows a shell call failed although it exited 0, or `None`.
///
/// Conservative on purpose: only well-known failure shapes (an `error:` / `fatal:` line, an
/// HTTP 4xx/5xx status, a JSON error body, a Python traceback, `command not found`,
/// `No such file or directory`, `Permission denied`, a `FAILED` line, `npm ERR!`). Never for a
/// command whose output is text it read or searched (`grep error src/`, `cat log`, `echo`):
/// the word "error" there is content, not an outcome. The word in ordinary prose
/// ("0 errors", "Error handling improved") does not match.
pub fn soft_error(tool_name: &str, command: Option<&str>, output: &str) -> Option<String> {
    if !is_shell_tool(tool_name) {
        return None;
    }
    if command.is_some_and(output_is_read_text) {
        return None;
    }
    let output = STREAM_PREFIX.replace_all(output, "");
    output
        .lines()
        .find(|l| SOFT_ERROR_LINE.is_match(l))
        .map(|l| truncate(l.trim(), SIGNATURE_LINE_MAX_CHARS))
}

/// The command text of a shell call's arguments (`command` / `cmd` / `script`), or the raw
/// text when it isn't a JSON object.
pub fn shell_command(args_json: &str) -> Option<String> {
    match serde_json::from_str::<serde_json::Value>(args_json) {
        Ok(serde_json::Value::Object(map)) => ["command", "cmd", "script"].iter().find_map(|k| {
            match map.get(*k)? {
                serde_json::Value::String(s) => Some(s.clone()),
                // argv form: ["bash", "-lc", "..."]
                serde_json::Value::Array(a) => Some(
                    a.iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join(" "),
                ),
                _ => None,
            }
        }),
        Ok(_) => None,
        Err(_) => Some(args_json.to_string()),
    }
}

/// Programs whose output is text they read or print, not an outcome of their own.
const READERS: &[&str] = &[
    "cat",
    "bat",
    "less",
    "more",
    "head",
    "tail",
    "sed",
    "awk",
    "ls",
    "dir",
    "tree",
    "find",
    "diff",
    "echo",
    "printf",
    "type",
    "get-content",
    "gc",
    "strings",
    "xxd",
    "hexdump",
    "wc",
    "file",
    "stat",
    "journalctl",
];
/// Programs whose output is matches of a search (anywhere in the pipeline).
const SEARCHERS: &[&str] = &[
    "grep",
    "egrep",
    "fgrep",
    "zgrep",
    "rg",
    "ag",
    "ack",
    "findstr",
    "select-string",
    "sls",
];
const GIT_READERS: &[&str] = &["grep", "log", "show", "diff", "blame", "status"];

/// The command's output is file or search text: it starts with a reader (after `cd` /
/// variable assignments / `sudo`) or a pipeline stage searches.
fn output_is_read_text(command: &str) -> bool {
    let segments: Vec<Vec<&str>> = SEGMENT_SPLIT
        .split(command)
        .map(|s| s.split_whitespace().collect::<Vec<_>>())
        .filter(|w| !w.is_empty())
        .collect();
    let program = |words: &[&str]| -> Option<(String, Option<String>)> {
        let mut it = words
            .iter()
            .copied()
            .skip_while(|w| *w == "sudo" || *w == "env" || is_assignment(w));
        let first = it.next()?;
        let base = first
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(first)
            .trim_end_matches(".exe")
            .to_ascii_lowercase();
        Some((base, it.next().map(str::to_ascii_lowercase)))
    };
    if segments.iter().any(|w| {
        program(w).is_some_and(|(p, sub)| {
            SEARCHERS.contains(&p.as_str()) || (p == "git" && sub.as_deref() == Some("grep"))
        })
    }) {
        return true;
    }
    let first = segments
        .iter()
        .find(|w| program(w).is_some_and(|(p, _)| p != "cd" && p != "set" && p != "export"));
    first.and_then(|w| program(w)).is_some_and(|(p, sub)| {
        READERS.contains(&p.as_str())
            || (p == "git" && sub.is_some_and(|s| GIT_READERS.contains(&s.as_str())))
    })
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(k, _)| {
        !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// A failure's signature: its key error lines (up to the first two and the last), each with
/// URLs, paths, file names, ids and numbers replaced by placeholders and lower-cased, joined
/// with ` | `. Without a recognisable error line: its last two non-empty lines, normalised
/// the same way. `None` for empty output.
pub fn error_signature(output: &str) -> Option<String> {
    let output = STREAM_PREFIX.replace_all(output, "");
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let (status, body): (Vec<&str>, Vec<&str>) =
        lines.iter().partition(|l| EXIT_STATUS_LINE.is_match(l));
    let errors: Vec<&str> = body
        .iter()
        .copied()
        .filter(|l| ERROR_HINT.is_match(l))
        .collect();
    let picked: Vec<&str> = if !errors.is_empty() {
        let mut p: Vec<&str> = errors.iter().take(2).copied().collect();
        if let Some(last) = errors.last() {
            p.push(last);
        }
        p
    } else if !body.is_empty() {
        body[body.len().saturating_sub(2)..].to_vec()
    } else {
        // Only "Command exited with code N": keep the code (it is all there is).
        return status
            .last()
            .map(|s| truncate(&s.to_lowercase(), SIGNATURE_LINE_MAX_CHARS));
    };
    let mut normalised: Vec<String> = Vec::new();
    for line in picked {
        let n = normalise_line(line);
        if !n.is_empty() && !normalised.contains(&n) {
            normalised.push(n);
        }
    }
    if normalised.is_empty() {
        return None;
    }
    Some(truncate(&normalised.join(" | "), SIGNATURE_MAX_CHARS))
}

/// One line with its varying parts replaced: URLs, paths, file names, uuids / hex ids and
/// numbers; lower-cased, whitespace collapsed.
pub fn normalise_line(line: &str) -> String {
    let s = line.to_lowercase();
    let s = URL.replace_all(&s, "<url>");
    let s = PATH.replace_all(&s, "<path>");
    let s = UUID.replace_all(&s, "<id>");
    let s = HEX_ID.replace_all(&s, "<id>");
    let s = FILE_NAME.replace_all(&s, "<file>");
    let s = DIGITS.replace_all(&s, "N");
    let s = WHITESPACE.replace_all(&s, " ");
    truncate(s.trim(), SIGNATURE_LINE_MAX_CHARS)
}

/// What the repeated-outcome guard asks the loop to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutcomeVerdict {
    None,
    /// First detection: steer the model away (`count` failures shared `signature`).
    Nudge {
        signature: String,
        count: usize,
    },
    /// The same failure kept coming after the nudge: end the turn.
    Stop {
        signature: String,
        count: usize,
    },
}

/// The last calls' outcomes since the last file change, and the escalation so far.
#[derive(Debug, Clone, Default)]
pub struct OutcomeTracker {
    /// One entry per call, oldest first (at most [`REPEATED_OUTCOME_WINDOW`]): the failure's
    /// signature, or `None` for a call that succeeded without changing files. Failures must
    /// be dense to count: a few misses spread over a long exploration are not a loop.
    recent: Vec<Option<String>>,
    /// The signature the model was nudged about, and how many failures had it then.
    nudged: Option<(String, usize)>,
}

impl OutcomeTracker {
    /// Forget everything (a new turn, a model switch).
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Record one call: `failure` is its signature when it failed (hard or soft error);
    /// `progress` when it changed files (a successful edit/write, a shell call that changed
    /// the workspace), which starts everything afresh. A success that changed nothing only
    /// takes a place in the window: reading around a wall is not getting past it.
    pub fn record(&mut self, failure: Option<String>, progress: bool) {
        if progress {
            self.clear();
            return;
        }
        self.recent.push(failure);
        if self.recent.len() > REPEATED_OUTCOME_WINDOW {
            let excess = self.recent.len() - REPEATED_OUTCOME_WINDOW;
            self.recent.drain(..excess);
        }
    }

    /// The verdict after this round's calls: a nudge the first time one signature fails
    /// [`REPEATED_OUTCOME_THRESHOLD`] times in the window; the end of the turn once the nudged
    /// signature fails [`REPEATED_OUTCOME_AFTER_NUDGE`] more times in it (or another one
    /// reaches the threshold after the nudge).
    pub fn check(&mut self) -> OutcomeVerdict {
        if let Some((sig, at_nudge)) = &self.nudged {
            let since = self.count(sig);
            if since >= REPEATED_OUTCOME_AFTER_NUDGE {
                return OutcomeVerdict::Stop {
                    signature: sig.clone(),
                    count: at_nudge + since,
                };
            }
        }
        let Some((sig, count)) = self.most_repeated() else {
            return OutcomeVerdict::None;
        };
        if count < REPEATED_OUTCOME_THRESHOLD {
            return OutcomeVerdict::None;
        }
        if self.nudged.is_some() {
            return OutcomeVerdict::Stop {
                signature: sig,
                count,
            };
        }
        // The nudged signature is counted afresh from here.
        for entry in &mut self.recent {
            if entry.as_ref() == Some(&sig) {
                *entry = None;
            }
        }
        self.nudged = Some((sig.clone(), count));
        OutcomeVerdict::Nudge {
            signature: sig,
            count,
        }
    }

    fn count(&self, sig: &str) -> usize {
        self.recent
            .iter()
            .filter(|f| f.as_deref() == Some(sig))
            .count()
    }

    /// The signature with the most failures in the window (the latest of equals).
    fn most_repeated(&self) -> Option<(String, usize)> {
        let mut best: Option<(&String, usize)> = None;
        for sig in self.recent.iter().rev().flatten() {
            let n = self.count(sig);
            if best.is_none_or(|(_, b)| n > b) {
                best = Some((sig, n));
            }
        }
        best.map(|(s, n)| (s.clone(), n))
    }
}

/// C# `s.Length <= max ? s : s[..(max - 1)] + "…"` in chars.
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max - 1).collect();
    out.push('…');
    out
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid built-in regex")
}

static STREAM_PREFIX: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^\[std(err|out)\] ?"));
static SEGMENT_SPLIT: LazyLock<Regex> = LazyLock::new(|| re(r"\s*(?:&&|\|\||;|\||\r?\n)\s*"));
/// The shell tools' own status line ("Command exited with code 1").
static EXIT_STATUS_LINE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)^(?:command (?:exited with code -?\d+|terminated without an exit code)|exit (?:code|status):? -?\d+)\.?$",
    )
});
static SOFT_ERROR_LINE: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        // "error: ...", "Error: ...", "ERROR: ...", "fatal: ...", "curl: error: ..." (one
        // program prefix at most; "src/x.rs:12: error" is grep output, excluded above).
        r"^\s*(?:[\w.\-]+:\s+)?(?i:error|fatal)(?:\[[\w-]+\])?:\s+\S",
        r"|^\s*(?:npm ERR!|FAILED\b)",
        r"|^\s*Traceback \(most recent call last\):",
        r"|^\s*[A-Z]\w*(?:Error|Exception):\s",
        r"|\bcommand not found\b",
        r"|:\s*No such file or directory\b",
        r"|:\s*Permission denied\b",
        // HTTP 4xx/5xx: a status line, "HTTP 400", "HTTP error 404", curl's "returned error: 400".
        r"|\bHTTP/\d(?:\.\d)?\s+[45]\d\d\b",
        r"|\bHTTP(?:\s+(?:error|status))?:?\s+[45]\d\d\b",
        r"|\breturned error:\s*[45]\d\d\b",
        // A JSON error body: {"error": "..."} / {"error": {...}} / {"errors": [{...}]} /
        // "status": 4xx.
        r#"|^\s*\{\s*"error"\s*:\s*["{]"#,
        r#"|^\s*\{\s*"errors"\s*:\s*\[\s*[{"]"#,
        r#"|"(?:status|statusCode|status_code)"\s*:\s*[45]\d\d\b"#,
    ))
});
/// Lines that carry a failure's meaning (for the signature).
static ERROR_HINT: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        // "error", "ValueError", "errors", "IOException" ...
        r"(?i)(?:errors?|exception)\b",
        r"|\b(?:fatal|failed|failure|denied|refused|forbidden|unauthorized",
        r"|not found|no such|invalid|cannot|can't|unable|timed out|timeout|traceback|panicked",
        r"|not compatible|no compatible|incompatible|unsupported|bad request|use )\b",
        r"|\b[45]\d\d\b",
    ))
});
static URL: LazyLock<Regex> = LazyLock::new(|| re(r"\b[a-z][a-z0-9+.\-]*://\S+"));
/// A token with a path separator ("/tmp/probe3", "card:/transfer/x", "C:\dir\f").
static PATH: LazyLock<Regex> =
    LazyLock::new(|| re(r#"[^\s"'`()<>\[\]{},;]*[/\\][^\s"'`()<>\[\]{},;]*"#));
static UUID: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b"));
static HEX_ID: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(?:0x)?[0-9a-f]*\d[0-9a-f]*[a-f][0-9a-f]*\b|\b[0-9a-f]{8,}\b"));
/// "probe7.tar.zst", "out_3.json", "tmpk2x9.txt": a name with an extension.
static FILE_NAME: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b[\w\-]+(?:\.[a-z0-9]{1,8})*\.[a-z][a-z0-9]{0,7}\b"));
static DIGITS: LazyLock<Regex> = LazyLock::new(|| re(r"\d+"));
static WHITESPACE: LazyLock<Regex> = LazyLock::new(|| re(r"\s+"));

#[cfg(test)]
mod tests {
    use super::*;

    // ── signatures ──

    #[test]
    fn varying_probe_names_urls_and_ids_share_one_signature() {
        let a = error_signature(
            "HTTP/1.1 400 Bad Request\n{\"error\":\"No compatible PC64 runtime for probe1.tar.zst\"}",
        );
        let b = error_signature(
            "HTTP/1.1 400 Bad Request\n{\"error\":\"No compatible PC64 runtime for probe15.tar.zst\"}",
        );
        assert_eq!(a, b);
        assert!(a.unwrap().contains("no compatible pcN runtime for <file>"));

        let c = error_signature(
            "curl: (22) The requested URL returned error: 400 for http://console.local/api/upload?force=1",
        );
        let d = error_signature(
            "curl: (22) The requested URL returned error: 400 for http://console.local/api/upload?type=app&path=/x",
        );
        assert_eq!(c, d);

        let e = error_signature("Error: Use card:/transfer/filename (request 7f3a9c2e11)");
        let f = error_signature("Error: Use card:/transfer/other_name (request 0b12ffee99)");
        assert_eq!(e, f);
        assert_eq!(e.as_deref(), Some("error: use <path> (request <id>)"));
    }

    #[test]
    fn different_failures_have_different_signatures() {
        assert_ne!(
            error_signature("Error: No compatible PC64 runtime"),
            error_signature("Error: Use card:/transfer/filename")
        );
        assert_ne!(
            error_signature("ModuleNotFoundError: No module named 'foo'"),
            error_signature("PermissionError: [Errno 13] Permission denied")
        );
    }

    #[test]
    fn traceback_signature_keeps_the_exception_and_drops_paths_and_line_numbers() {
        let a = "Traceback (most recent call last):\n  File \"/tmp/a1.py\", line 3, in <module>\nValueError: bad value 42";
        let b = "Traceback (most recent call last):\n  File \"/tmp/b2.py\", line 9, in <module>\nValueError: bad value 7";
        assert_eq!(error_signature(a), error_signature(b));
        assert!(
            error_signature(a)
                .unwrap()
                .ends_with("valueerror: bad value N")
        );
    }

    #[test]
    fn exit_status_line_alone_keeps_its_code_and_is_ignored_beside_real_lines() {
        assert_eq!(
            error_signature("Command exited with code 2").as_deref(),
            Some("command exited with code 2")
        );
        assert_eq!(
            error_signature("make: *** [all] Error 1\nCommand exited with code 2"),
            error_signature("make: *** [all] Error 1\nCommand exited with code 1"),
        );
        assert_eq!(error_signature("  \n"), None);
    }

    #[test]
    fn no_error_line_falls_back_to_the_last_two_lines() {
        assert_eq!(
            error_signature("starting\nstep 1\nstep 2\nCommand exited with code 1").as_deref(),
            Some("step N")
        );
    }

    #[test]
    fn stream_prefixes_do_not_change_the_signature() {
        assert_eq!(
            error_signature("[stderr] fatal: not a git repository"),
            error_signature("fatal: not a git repository")
        );
    }

    // ── soft errors ──

    #[test]
    fn exit_zero_output_with_plain_failures_is_a_soft_error() {
        for (command, output) in [
            (
                "curl -s -X POST http://console/api/upload -F f=@probe3.tar.zst | head -5",
                "{\"error\":\"No compatible PC64 runtime\"}",
            ),
            (
                "curl -si http://console/api | head -5",
                "HTTP/1.1 400 Bad Request\nContent-Type: application/json",
            ),
            (
                "python app.py || true",
                "Traceback (most recent call last):\n  File \"app.py\", line 1",
            ),
            ("foo --bar; echo done", "bash: foo: command not found\ndone"),
            (
                "./run.sh | tee out.log",
                "./run.sh: line 3: /opt/x: No such file or directory",
            ),
            (
                "ssh box 'touch /root/x' | cat",
                "touch: cannot touch '/root/x': Permission denied",
            ),
            ("git push 2>&1 | head", "fatal: could not read Username"),
            (
                "cargo build 2>&1 | tail -3",
                "error: could not compile `x` due to 2 previous errors",
            ),
            ("node x.js | head", "Error: Cannot find module 'y'"),
            ("npm install | tail -2", "npm ERR! code E404"),
            (
                "pytest | tail -1",
                "FAILED tests/t.py::test_a - assert 1 == 2",
            ),
            (
                "http GET :8080/x",
                "{\"status\": 503, \"message\": \"down\"}",
            ),
            ("wget -qO- x || true", "HTTP error 404"),
        ] {
            assert!(
                soft_error("bash", Some(command), output).is_some(),
                "{command}: {output}"
            );
        }
    }

    #[test]
    fn ordinary_output_mentioning_errors_is_not_a_soft_error() {
        for (command, output) in [
            (
                "cargo test",
                "test result: ok. 12 passed; 0 failed\n0 errors",
            ),
            ("python lint.py", "No errors found."),
            ("git log --oneline -3", "abc123 Error handling improved"),
            ("make", "Built target error_reporting"),
            (
                "python report.py",
                "The error rate fell to 2% after the fix.",
            ),
            (
                "curl -s http://api/items",
                "{\"error\": null, \"items\": []}",
            ),
            (
                "curl -s http://api/items",
                "{\"errors\": [], \"items\": []}",
            ),
            ("python stats.py", "Served 400 requests in 500 ms"),
        ] {
            assert_eq!(soft_error("bash", Some(command), output), None, "{output}");
        }
    }

    #[test]
    fn searched_or_read_text_is_never_a_soft_error() {
        for command in [
            "grep -rn 'error:' src/",
            "rg 'Error:' crates | head -20",
            "cd app && grep -n fatal log.txt",
            "git grep 'error:'",
            "cat build.log",
            "tail -n 50 /var/log/app.log",
            "sed -n '1,40p' handler.py",
            "echo 'error: test'",
            "git log -5",
            "Get-Content err.txt",
            "docker logs web | grep -i error",
            "FOO=1 cat out.txt",
        ] {
            assert_eq!(
                soft_error(
                    "bash",
                    Some(command),
                    "src/x.rs:12: error: boom\nerror: boom"
                ),
                None,
                "{command}"
            );
        }
    }

    #[test]
    fn only_shell_tools_have_soft_errors() {
        assert_eq!(soft_error("read_file", None, "error: x"), None);
        assert!(soft_error("PowerShell", Some("Invoke-WebRequest x"), "Error: 403").is_some());
        assert!(soft_error("bash", None, "fatal: x").is_some());
    }

    #[test]
    fn shell_command_reads_string_argv_and_raw_forms() {
        assert_eq!(
            shell_command(r#"{"command":"ls -l"}"#).as_deref(),
            Some("ls -l")
        );
        assert_eq!(
            shell_command(r#"{"cmd":["bash","-lc","cat x"]}"#).as_deref(),
            Some("bash -lc cat x")
        );
        assert_eq!(shell_command("ls").as_deref(), Some("ls"));
        assert_eq!(shell_command(r#"{"timeout":3}"#), None);
    }

    // ── repeated outcomes ──

    fn sig(s: &str) -> Option<String> {
        Some(s.to_string())
    }

    #[test]
    fn the_same_failure_four_times_nudges_then_two_more_stop() {
        let mut t = OutcomeTracker::default();
        for _ in 0..3 {
            t.record(sig("no compatible runtime"), false);
            assert_eq!(t.check(), OutcomeVerdict::None);
        }
        t.record(sig("no compatible runtime"), false);
        assert_eq!(
            t.check(),
            OutcomeVerdict::Nudge {
                signature: "no compatible runtime".into(),
                count: 4
            }
        );
        t.record(sig("no compatible runtime"), false);
        assert_eq!(t.check(), OutcomeVerdict::None);
        t.record(sig("no compatible runtime"), false);
        assert_eq!(
            t.check(),
            OutcomeVerdict::Stop {
                signature: "no compatible runtime".into(),
                count: 6
            }
        );
    }

    #[test]
    fn interleaved_reads_and_other_failures_do_not_hide_the_repeat() {
        let mut t = OutcomeTracker::default();
        for i in 0..4 {
            t.record(sig("http N bad request"), false);
            t.record(None, false); // a successful read in between
            if i % 2 == 0 {
                t.record(sig("use <path>"), false);
            }
        }
        assert!(matches!(t.check(), OutcomeVerdict::Nudge { count: 4, .. }));
    }

    #[test]
    fn a_file_change_between_failures_resets_the_count() {
        let mut t = OutcomeTracker::default();
        for _ in 0..3 {
            t.record(sig("error: x"), false);
        }
        t.record(None, true); // an edit succeeded
        for _ in 0..3 {
            t.record(sig("error: x"), false);
            assert_eq!(t.check(), OutcomeVerdict::None);
        }
        // After a nudge, progress clears the strike too.
        t.record(sig("error: x"), false);
        assert!(matches!(t.check(), OutcomeVerdict::Nudge { .. }));
        t.record(None, true);
        for _ in 0..3 {
            t.record(sig("error: x"), false);
            assert_eq!(t.check(), OutcomeVerdict::None);
        }
    }

    #[test]
    fn the_same_failure_spread_over_a_long_exploration_is_not_a_loop() {
        let mut t = OutcomeTracker::default();
        for _ in 0..8 {
            t.record(sig("cat: <path>: no such file or directory"), false);
            for _ in 0..3 {
                t.record(None, false);
            }
            assert_eq!(t.check(), OutcomeVerdict::None);
        }
    }

    #[test]
    fn varied_failures_never_trigger() {
        let mut t = OutcomeTracker::default();
        for i in 0..20 {
            t.record(Some(format!("error {i}")), false);
            assert_eq!(t.check(), OutcomeVerdict::None);
        }
    }

    #[test]
    fn old_failures_fall_out_of_the_window() {
        let mut t = OutcomeTracker::default();
        for _ in 0..3 {
            t.record(sig("a"), false);
        }
        for i in 0..REPEATED_OUTCOME_WINDOW {
            t.record(Some(format!("b{i}")), false);
        }
        t.record(sig("a"), false);
        assert_eq!(t.check(), OutcomeVerdict::None);
    }

    #[test]
    fn signatures_from_the_incident_add_up() {
        // probe1 … probe6 with query variants: one signature, so the guard fires.
        let mut t = OutcomeTracker::default();
        let mut verdicts = Vec::new();
        for (i, q) in ["", "?force=1", "?type=app", "?file=x", "?path=/a", ""]
            .iter()
            .enumerate()
        {
            let out = format!(
                "HTTP/1.1 400 Bad Request\n{{\"error\":\"No compatible PC64 runtime\",\"url\":\"http://console/api/upload{q}\",\"file\":\"probe{i}.tar.zst\"}}"
            );
            assert!(soft_error("bash", Some("curl -si ... | head -5"), &out).is_some());
            t.record(error_signature(&out), false);
            verdicts.push(t.check());
        }
        assert!(
            matches!(verdicts[3], OutcomeVerdict::Nudge { .. }),
            "{verdicts:?}"
        );
        assert!(
            matches!(verdicts[5], OutcomeVerdict::Stop { .. }),
            "{verdicts:?}"
        );
    }
}
