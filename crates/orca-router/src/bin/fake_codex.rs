//! A stand-in for `codex app-server` in the Codex engine's tests (built with `codex-engine`).
//!
//! `--fake-scenario <file>`: JSONL played in order. A line is printed to stdout as it is (a
//! notification), unless it is a directive `{"fake": ...}`:
//! - `expect` + `method` + `result` (or `error`): read stdin until a request for `method`,
//!   answer it with that result (or error), echoing its id;
//! - `request` + `message`: send a server request (an id is added), wait for its answer;
//! - `account`: as `expect` for `account/read`, answered from `auth.json` in `$CODEX_HOME`
//!   (signed in when it exists);
//! - `sleep` + `ms`; `stderr` + `text`; `exit` + `code`; `hang` (sleep for an hour).
//!
//! `login` and `logout` as the first argument play the sign-in instead ([`login_mode`]).
//!
//! `--fake-record <file>`: append what it saw (argv, cwd, env of interest, stdin lines) as
//! JSONL, flushed per line, so a test can read it even after the process was killed.
//! Every other argument (`app-server`, ...) is accepted and ignored.

use std::io::{BufRead, Write};
use std::time::Duration;

use serde_json::{Value, json};

struct Rec(Option<std::fs::File>);

impl Rec {
    fn put(&mut self, v: Value) {
        if let Some(f) = self.0.as_mut() {
            let _ = writeln!(f, "{v}");
            let _ = f.flush();
        }
    }
}

/// `codex login --device-auth` and `codex logout`, in `$CODEX_HOME`. Everything it sees is
/// appended to `$CODEX_HOME/fake-login-record.jsonl`. `login` plays
/// `$CODEX_HOME/fake-login.txt`: each line is printed as it is (to stdout), except `@sleep MS`,
/// `@stderr TEXT`, `@auth` (writes `auth.json`), `@exit CODE` and `@hang`; at the end it exits
/// 0. Without the file it prints a device code, waits 300 ms, signs in and exits 0. `logout`
/// removes `auth.json`.
fn login_mode(args: &[String]) -> ! {
    let home = std::path::PathBuf::from(std::env::var("CODEX_HOME").unwrap_or_default());
    let mut rec = Rec(std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("fake-login-record.jsonl"))
        .ok());
    let env = |k: &str| std::env::var(k).ok();
    rec.put(json!({
        "argv": args,
        "env": {
            "CODEX_HOME": env("CODEX_HOME"),
            "OPENAI_API_KEY": env("OPENAI_API_KEY"),
            "NO_COLOR": env("NO_COLOR"),
        },
    }));
    let auth = home.join("auth.json");
    if args[0] == "logout" {
        if std::fs::remove_file(&auth).is_ok() {
            println!("Successfully logged out");
        } else {
            println!("Not logged in");
        }
        std::process::exit(0);
    }
    let script = std::fs::read_to_string(home.join("fake-login.txt")).unwrap_or_else(|_| {
        "\u{1b}[1mWelcome to Codex\u{1b}[0m\n\
         1. Open this link in your browser and sign in to your account\n   \
         https://auth.openai.com/codex/device\n\n\
         2. Enter this one-time code (expires in 15 minutes)\n   ABCD-12345\n\
         @sleep 300\n@auth\nSuccessfully logged in\n"
            .into()
    });
    let mut out = std::io::stdout();
    for line in script.lines() {
        let (d, rest) = line.split_once(' ').unwrap_or((line, ""));
        match d {
            "@sleep" => std::thread::sleep(Duration::from_millis(rest.parse().unwrap_or(0))),
            "@stderr" => eprintln!("{rest}"),
            "@auth" => {
                let _ = std::fs::write(&auth, r#"{"tokens": {"access_token": "fake-secret"}}"#);
            }
            "@exit" => std::process::exit(rest.parse().unwrap_or(1)),
            "@hang" => std::thread::sleep(Duration::from_secs(3600)),
            _ => {
                let _ = writeln!(out, "{line}");
                let _ = out.flush();
            }
        }
    }
    std::process::exit(0);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("login" | "logout")) {
        login_mode(&args);
    }
    let arg = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let mut rec = Rec(arg("--fake-record").and_then(|p| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .ok()
    }));
    let env = |k: &str| std::env::var(k).ok();
    rec.put(json!({
        "argv": args,
        "cwd": std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default(),
        "env": {
            "CODEX_HOME": env("CODEX_HOME"),
            "OPENAI_API_KEY": env("OPENAI_API_KEY"),
            "CODEX_API_KEY": env("CODEX_API_KEY"),
        },
    }));
    let Some(scenario) = arg("--fake-scenario") else {
        eprintln!("fake codex: no --fake-scenario");
        std::process::exit(2);
    };
    let text = std::fs::read_to_string(&scenario).expect("scenario");
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let mut out = std::io::stdout();
    let mut read_line = |rec: &mut Rec| -> Option<Value> {
        let mut l = String::new();
        if input.read_line(&mut l).ok()? == 0 {
            return None;
        }
        let v: Value = serde_json::from_str(l.trim()).unwrap_or(Value::Null);
        rec.put(json!({"stdin": v}));
        Some(v)
    };
    let mut put = |v: &Value| {
        let _ = writeln!(out, "{v}");
        let _ = out.flush();
    };
    let mut n = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let v: Value = serde_json::from_str(line).expect("scenario line");
        let Some(d) = v.get("fake").and_then(Value::as_str) else {
            put(&v);
            continue;
        };
        match d {
            "expect" | "account" => {
                let method = v["method"].as_str().unwrap_or("account/read");
                // `account`: answer account/read from `auth.json` in CODEX_HOME
                let mut v = v.clone();
                if d == "account" {
                    let home = std::env::var("CODEX_HOME").unwrap_or_default();
                    let signed = std::path::Path::new(&home).join("auth.json").is_file();
                    v["result"] = if signed {
                        json!({"account": {"type": "chatgpt", "email": "op@example.com",
                                           "planType": "pro"}, "requiresOpenaiAuth": true})
                    } else {
                        json!({"account": null, "requiresOpenaiAuth": true})
                    };
                }
                while let Some(m) = read_line(&mut rec) {
                    if m.get("method").and_then(Value::as_str) == Some(method)
                        && m.get("id").is_some()
                    {
                        let mut r = json!({"jsonrpc": "2.0", "id": m["id"]});
                        match v.get("error") {
                            Some(e) => r["error"] = e.clone(),
                            None => r["result"] = v.get("result").cloned().unwrap_or(json!({})),
                        }
                        put(&r);
                        break;
                    }
                }
            }
            "request" => {
                n += 1;
                let id = format!("srv-{n}");
                let mut m = v["message"].clone();
                m["id"] = json!(id);
                m["jsonrpc"] = json!("2.0");
                put(&m);
                while let Some(a) = read_line(&mut rec) {
                    if a.get("id").and_then(Value::as_str) == Some(&id) && a.get("method").is_none()
                    {
                        break;
                    }
                }
            }
            "sleep" => std::thread::sleep(Duration::from_millis(v["ms"].as_u64().unwrap_or(0))),
            "stderr" => eprintln!("{}", v["text"].as_str().unwrap_or("")),
            "exit" => std::process::exit(v["code"].as_i64().unwrap_or(0) as i32),
            "hang" => std::thread::sleep(Duration::from_secs(3600)),
            other => panic!("unknown directive {other}"),
        }
    }
}
