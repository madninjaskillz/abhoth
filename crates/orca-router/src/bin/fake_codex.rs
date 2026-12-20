//! A stand-in for `codex app-server` in the Codex engine's tests (built with `codex-engine`).
//!
//! `--fake-scenario <file>`: JSONL played in order. A line is printed to stdout as it is (a
//! notification), unless it is a directive `{"fake": ...}`:
//! - `expect` + `method` + `result` (or `error`): read stdin until a request for `method`,
//!   answer it with that result (or error), echoing its id;
//! - `request` + `message`: send a server request (an id is added), wait for its answer;
//! - `sleep` + `ms`; `stderr` + `text`; `exit` + `code`; `hang` (sleep for an hour).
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

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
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
            "expect" => {
                let method = v["method"].as_str().unwrap_or("");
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
