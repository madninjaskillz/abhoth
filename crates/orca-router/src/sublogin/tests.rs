use super::*;

/// What `codex login --device-auth` prints (0.177), colours and all.
const DEVICE: &str = "\u{1b}[1mWelcome to Codex\u{1b}[0m [v0.177.4]\n\
\u{1b}[2mOpenAI's command-line coding agent\u{1b}[0m\n\
\n\
Follow these steps to sign in with ChatGPT using device code authorization:\n\
\n\
1. Open this link in your browser and sign in to your account\n\
   \u{1b}[94mhttps://auth.openai.com/codex/device\u{1b}[0m\n\
\n\
2. Enter this one-time code \u{1b}[90m(expires in 15 minutes)\u{1b}[0m\n\
   \u{1b}[94mK7QD-9XW2P\u{1b}[0m\n\
\n\
\u{1b}[90mDevice codes are a common phishing target. Never share this code.\u{1b}[0m\n";

#[test]
fn device_output_gives_the_link_and_code() {
    assert_eq!(
        parse_device(DEVICE),
        (
            Some("https://auth.openai.com/codex/device".into()),
            Some("K7QD-9XW2P".into())
        )
    );
    // only the link so far: no code yet
    let half = DEVICE.split("2. Enter").next().unwrap();
    assert_eq!(
        parse_device(half),
        (Some("https://auth.openai.com/codex/device".into()), None)
    );
    // a code after a colon, an OSC hyperlink, a trailing full stop on the link
    let other = "Open \u{1b}]8;;https://x\u{7}https://example.com/activate.\u{1b}]8;;\u{7}\n\
                 Your code: WDJB-MJHT\n";
    assert_eq!(
        parse_device(other),
        (
            Some("https://example.com/activate".into()),
            Some("WDJB-MJHT".into())
        )
    );
    // a dashed code anywhere, when nothing asks for it by name
    assert_eq!(
        parse_device("visit https://a.example/device then type ABCD-EFGH\n").1,
        Some("ABCD-EFGH".into())
    );
    assert_eq!(parse_device("Starting...\n"), (None, None));
}

#[test]
fn codes_are_short_upper_case_and_dashed() {
    for ok in ["ABCD-1234", "K7QD-9XW2P", "WDJBMJHT"] {
        assert!(is_code(ok), "{ok}");
    }
    for bad in ["2.", "abcd-1234", "-ABCD", "ABCD-", "AB", "15", "A-B-C", ""] {
        assert!(!is_code(bad), "{bad}");
    }
}

#[test]
fn escapes_are_stripped() {
    assert_eq!(strip_ansi("\u{1b}[1;32mok\u{1b}[0m\r"), "ok");
    assert_eq!(strip_ansi("a\u{1b}]8;;https://x\u{1b}\\b"), "ab");
}

#[test]
fn reasons_are_short_and_never_carry_tokens() {
    let out = "WARNING: proceeding, even though...\nError: token exchange failed for \
               eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9abcdef\n\n";
    let r = reason(out).unwrap();
    assert_eq!(r, "Error: token exchange failed for [redacted]");
    assert!(reason("WARNING: proceeding, even though\n").is_none());
    let long = "x ".repeat(400);
    assert!(reason(&long).unwrap().chars().count() <= 301);
}

#[test]
fn tokens_are_checked_before_they_are_saved() {
    let t = format!("sk-ant-oat01-{}", "a".repeat(40));
    assert_eq!(valid_token(&format!("  {t}\n")).unwrap(), t);
    assert!(valid_token("").is_err());
    assert!(
        valid_token(&format!("sk-ant-api03-{}", "a".repeat(40)))
            .unwrap_err()
            .contains("API key")
    );
    assert!(valid_token("hello there").is_err());
    assert!(valid_token(&format!("sk-ant-oat01-{} x", "a".repeat(40))).is_err());
}

#[test]
fn a_saved_token_is_private_and_replaces_the_old_one() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("sub").join("oauth-token");
    write_secret(&p, "one").unwrap();
    write_secret(&p, "two").unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "two\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let m = std::fs::metadata(&p).unwrap().permissions().mode();
        assert_eq!(m & 0o777, 0o600);
        let m = std::fs::metadata(p.parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(m & 0o777, 0o700);
    }
    let names: Vec<_> = std::fs::read_dir(p.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 1, "no temporary file left: {names:?}");
    check_writable(p.parent().unwrap()).unwrap();
}

#[test]
fn the_claude_token_goes_to_oauth_token_file_or_the_work_dir() {
    let d = tempfile::tempdir().unwrap();
    let mut c = ClaudeConfig {
        work_dir: Some(d.path().display().to_string()),
        ..ClaudeConfig::default()
    };
    assert_eq!(c.token_target(), d.path().join("oauth-token"));
    assert_eq!(
        c.token_file(),
        None,
        "nothing saved yet: the CLI's own login"
    );
    std::fs::write(d.path().join("oauth-token"), "t").unwrap();
    assert_eq!(c.token_file(), Some(d.path().join("oauth-token")));
    c.oauth_token_file = Some("/run/secrets/claude".into());
    assert_eq!(
        c.token_file(),
        Some(std::path::PathBuf::from("/run/secrets/claude"))
    );
}
