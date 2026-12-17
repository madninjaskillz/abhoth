//! Job records in layoutctl's shape: `state/jobs/<id>.json` with timed steps, plus one line per
//! job in `history.jsonl` (the dash and the profiles shim read both).

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    /// Seconds since the job started, one decimal.
    pub t: f64,
    pub msg: String,
}

/// A switch job. Field names and states are layoutctl's: `running`, `done`, `rolled-back`,
/// `failed`, `refused`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRecord {
    pub id: String,
    pub layout: String,
    pub profile: Option<String>,
    pub requested_by: String,
    pub reason: String,
    pub state: String,
    pub created: String,
    pub started: String,
    pub steps: Vec<Step>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimate_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_oom_kills: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollback_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub already: Option<bool>,
    /// The order the cards restart in (0.16.93): one wave per card, or all in one with why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waves: Option<super::Waves>,
}

pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

impl JobRecord {
    pub fn new(layout: &str, requested_by: &str, reason: &str) -> Self {
        let id = format!("{}-{layout}", chrono::Utc::now().format("%Y%m%dT%H%M%SZ"));
        let t = now_iso();
        JobRecord {
            id,
            layout: layout.to_string(),
            profile: None,
            requested_by: requested_by.to_string(),
            reason: reason.to_string(),
            state: "running".into(),
            created: t.clone(),
            started: t,
            steps: Vec::new(),
            from: None,
            estimate_seconds: None,
            ended: None,
            seconds: None,
            new_oom_kills: None,
            live: None,
            error: None,
            rollback_error: None,
            already: None,
            waves: None,
        }
    }

    /// The `history.jsonl` line (layoutctl's key set).
    pub fn history_line(&self) -> Value {
        json!({"id": self.id, "layout": self.layout, "from": self.from, "profile": self.profile,
            "requestedBy": self.requested_by, "state": self.state, "seconds": self.seconds,
            "estimateSeconds": self.estimate_seconds, "error": self.error,
            "started": self.started, "ended": self.ended})
    }
}

/// One card's load in a job: from the moment its old server began to stop (or its new one
/// began to start, on a card that ran nothing) to its test reply. What estimates learn from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CardLoad {
    pub card: String,
    pub engine: String,
    pub profile: String,
    pub model: String,
    pub seconds: f64,
}

/// The card loads a job's steps record (`card B: stopping …`, `card B: starting ninfer
/// (model, 4 lanes, profile)`, `card B: healthy, chat ok in 0.3s`). A load that did not reach
/// its test reply (it exited, timed out, the switch rolled back first) is not one. Works on the
/// steps of jobs from before 0.16.93 too, which is how `router.db` learns from its history.
pub fn parse_loads(steps: &[(f64, &str)]) -> Vec<CardLoad> {
    use std::collections::HashMap;
    let mut begin: HashMap<String, f64> = HashMap::new();
    let mut spec: HashMap<String, (String, String, String)> = HashMap::new();
    let mut out = Vec::new();
    for (t, msg) in steps {
        let Some(rest) = msg.strip_prefix("card ") else {
            continue;
        };
        let Some((card, what)) = rest.split_once(": ") else {
            continue;
        };
        let card = card.to_string();
        if what.starts_with("stopping ") {
            begin.insert(card.clone(), *t);
            spec.remove(&card);
        } else if let Some(s) = what.strip_prefix("starting ") {
            // `ENGINE (MODEL, N lanes, PROFILE)`
            let Some((engine, inner)) = s.split_once(" (") else {
                continue;
            };
            let inner = inner.strip_suffix(')').unwrap_or(inner);
            let parts: Vec<&str> = inner.split(", ").collect();
            if parts.len() < 3 {
                continue;
            }
            let model = parts[0].to_string();
            let profile = parts[parts.len() - 1].to_string();
            begin.entry(card.clone()).or_insert(*t);
            spec.insert(card, (engine.to_string(), profile, model));
        } else if what.starts_with("healthy, chat ok") {
            if let (Some(b), Some((engine, profile, model))) =
                (begin.remove(&card), spec.remove(&card))
            {
                out.push(CardLoad {
                    card,
                    engine,
                    profile,
                    model,
                    seconds: ((t - b) * 10.0).round() / 10.0,
                });
            }
        } else if what.starts_with("exited")
            || what.starts_with("chat")
            || what.starts_with("start failed")
        {
            begin.remove(&card);
            spec.remove(&card);
        }
    }
    out
}

/// Where job records go.
pub trait JobSink: Send + Sync {
    fn save(&self, job: &JobRecord);
    fn finish(&self, job: &JobRecord);
}

/// `<dir>/jobs/<id>.json` and `<dir>/history.jsonl`, written atomically per file.
pub struct FileJobSink {
    pub dir: PathBuf,
}

impl JobSink for FileJobSink {
    fn save(&self, job: &JobRecord) {
        let d = self.dir.join("jobs");
        let _ = std::fs::create_dir_all(&d);
        let p = d.join(format!("{}.json", job.id));
        let tmp = p.with_extension("json.tmp");
        if let Ok(t) = serde_json::to_string_pretty(job)
            && std::fs::write(&tmp, t).is_ok()
        {
            let _ = std::fs::rename(&tmp, &p);
        }
    }

    fn finish(&self, job: &JobRecord) {
        self.save(job);
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("history.jsonl"))
        {
            let _ = writeln!(f, "{}", job.history_line());
        }
    }
}

/// In memory (tests, and the jobs API's recent list).
#[derive(Default)]
pub struct MemJobSink {
    pub saves: Mutex<u64>,
    pub done: Mutex<Vec<JobRecord>>,
}

impl JobSink for MemJobSink {
    fn save(&self, _job: &JobRecord) {
        *self.saves.lock().unwrap() += 1;
    }
    fn finish(&self, job: &JobRecord) {
        self.done.lock().unwrap().push(job.clone());
    }
}
