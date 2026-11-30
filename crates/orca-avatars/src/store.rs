//! The avatars and Nyarlathotep's settings, kept in `<state_dir>/avatars/avatars.json` (written
//! whole, through a temp file and a rename), the avatars' keys (only their hashes are kept) and
//! the audit (`audit.jsonl`, one JSON object per line).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::model::{Avatar, Settings, TextKeep};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct File {
    version: u32,
    settings: Settings,
    avatars: Vec<Avatar>,
}

/// An audit row also sent to the router's own audit (who, action, target, detail).
pub type AuditHook = Arc<dyn Fn(&str, &str, &str, &str) + Send + Sync>;

pub struct Store {
    dir: Option<PathBuf>,
    data: RwLock<File>,
    audit_lock: Mutex<()>,
    hook: RwLock<Option<AuditHook>>,
    /// The audit when there is no folder (tests, the demo).
    memory_audit: Mutex<Vec<Value>>,
}

/// What was heard and said: the audit fields the transcript retention covers.
const TEXT_FIELDS: [&str; 3] = ["heard", "said", "text"];

pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn hash_key(key: &str) -> String {
    let mut h = Sha256::new();
    h.update(key.trim().as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// A new avatar key: `nya_` and 40 hex characters.
pub fn new_key() -> String {
    let mut raw = [0u8; 20];
    getrandom::fill(&mut raw).expect("random bytes");
    let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    format!("nya_{hex}")
}

/// Compare without stopping at the first difference.
fn same(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

impl Store {
    /// Open (or start) the store in `dir`; `None` keeps everything in memory.
    pub fn open(dir: Option<&Path>) -> Result<Self, String> {
        let mut file = File {
            version: 1,
            ..Default::default()
        };
        if let Some(d) = dir {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
            let p = d.join("avatars.json");
            if p.exists() {
                let text =
                    std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
                file = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?;
            }
        }
        Ok(Self {
            dir: dir.map(PathBuf::from),
            data: RwLock::new(file),
            audit_lock: Mutex::new(()),
            hook: RwLock::new(None),
            memory_audit: Mutex::new(Vec::new()),
        })
    }

    pub fn set_audit_hook(&self, hook: AuditHook) {
        *self.hook.write().unwrap() = Some(hook);
    }

    fn save(&self, f: &File) -> Result<(), String> {
        let Some(d) = &self.dir else {
            return Ok(());
        };
        let text = serde_json::to_string_pretty(f).map_err(|e| e.to_string())?;
        let tmp = d.join("avatars.json.tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, d.join("avatars.json")).map_err(|e| e.to_string())
    }

    pub fn settings(&self) -> Settings {
        self.data.read().unwrap().settings.clone()
    }

    pub fn set_settings(&self, s: Settings) -> Result<(), String> {
        let mut g = self.data.write().unwrap();
        let mut next = g.clone();
        next.settings = s;
        self.save(&next)?;
        *g = next;
        Ok(())
    }

    pub fn list(&self) -> Vec<Avatar> {
        self.data.read().unwrap().avatars.clone()
    }

    pub fn get(&self, id: &str) -> Option<Avatar> {
        self.data
            .read()
            .unwrap()
            .avatars
            .iter()
            .find(|a| a.id == id)
            .cloned()
    }

    /// Add a new avatar; returns it and its key (shown once).
    pub fn create(&self, mut a: Avatar) -> Result<(Avatar, String), String> {
        a.validate()?;
        let mut g = self.data.write().unwrap();
        if g.avatars.iter().any(|x| x.id == a.id) {
            return Err(format!("an avatar called {} exists", a.id));
        }
        let key = new_key();
        a.key_hash = hash_key(&key);
        a.key_hint = key[key.len() - 4..].to_string();
        a.created = now();
        a.updated = a.created.clone();
        let mut next = g.clone();
        next.avatars.push(a.clone());
        self.save(&next)?;
        *g = next;
        Ok((a, key))
    }

    /// Replace an avatar's settings (its key and dates are kept).
    pub fn update(&self, id: &str, mut a: Avatar) -> Result<Avatar, String> {
        a.id = id.to_string();
        a.validate()?;
        let mut g = self.data.write().unwrap();
        let Some(old) = g.avatars.iter().find(|x| x.id == id).cloned() else {
            return Err(format!("no avatar called {id}"));
        };
        a.key_hash = old.key_hash;
        a.key_hint = old.key_hint;
        a.created = old.created;
        a.updated = now();
        let mut next = g.clone();
        for x in next.avatars.iter_mut() {
            if x.id == id {
                *x = a.clone();
            }
        }
        self.save(&next)?;
        *g = next;
        Ok(a)
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        let mut g = self.data.write().unwrap();
        let mut next = g.clone();
        let before = next.avatars.len();
        next.avatars.retain(|x| x.id != id);
        if next.avatars.len() == before {
            return Err(format!("no avatar called {id}"));
        }
        self.save(&next)?;
        *g = next;
        Ok(())
    }

    /// A new key for an avatar (the old one stops working now).
    pub fn rotate_key(&self, id: &str) -> Result<String, String> {
        let mut g = self.data.write().unwrap();
        let key = new_key();
        let mut next = g.clone();
        let Some(a) = next.avatars.iter_mut().find(|x| x.id == id) else {
            return Err(format!("no avatar called {id}"));
        };
        a.key_hash = hash_key(&key);
        a.key_hint = key[key.len() - 4..].to_string();
        a.updated = now();
        self.save(&next)?;
        *g = next;
        Ok(key)
    }

    /// Is `key` this avatar's key?
    pub fn check_key(&self, id: &str, key: &str) -> bool {
        let Some(a) = self.get(id) else {
            return false;
        };
        !a.key_hash.is_empty() && same(&a.key_hash, &hash_key(key))
    }

    /// Write an audit row. Never holds a key or audio; text only when the settings keep it.
    pub fn audit(&self, who: &str, avatar: &str, action: &str, detail: Value) {
        let row =
            json!({"at": now(), "who": who, "avatar": avatar, "action": action, "detail": detail});
        if let Some(h) = self.hook.read().unwrap().as_ref() {
            // the router's own audit never gets what was heard or said
            let mut detail = row["detail"].clone();
            if let Some(o) = detail.as_object_mut() {
                for f in TEXT_FIELDS {
                    o.remove(f);
                }
            }
            let d = match &detail {
                Value::String(s) => s.clone(),
                v => v.to_string(),
            };
            let d: String = d.chars().take(300).collect();
            h(who, &format!("avatar.{action}"), avatar, &d);
        }
        let _g = self.audit_lock.lock().unwrap();
        match &self.dir {
            Some(d) => {
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(d.join("audit.jsonl"))
                {
                    let _ = writeln!(f, "{row}");
                }
            }
            None => {
                let mut m = self.memory_audit.lock().unwrap();
                m.push(row);
                if m.len() > 2000 {
                    m.drain(..500);
                }
            }
        }
    }

    /// Remove the text (heard, said, text) of audit rows the retention no longer covers, in
    /// place: the rest of each row (timings, models, actions) stays, marked `textExpired`.
    /// Off: the text of every answered turn and live proactive row goes (a dry run's preview of
    /// what it would say stays); For(d): text older than d goes, dry-run previews included;
    /// Always: nothing. Returns the rows changed.
    pub fn expire_text(&self, keep: TextKeep, now: chrono::DateTime<chrono::Utc>) -> usize {
        if keep == TextKeep::Always {
            return 0;
        }
        let cutoff = match keep {
            TextKeep::For(d) => now - chrono::Duration::from_std(d).unwrap_or_default(),
            _ => now,
        };
        let expire = |row: &mut Value| -> bool {
            let action = row["action"].as_str().unwrap_or("");
            if !matches!(action, "turn" | "proactive" | "proactive.dry") {
                return false;
            }
            if keep == TextKeep::Off && action == "proactive.dry" {
                return false;
            }
            let Some(o) = row["detail"].as_object() else {
                return false;
            };
            if !TEXT_FIELDS.iter().any(|f| o.contains_key(*f)) {
                return false;
            }
            if keep != TextKeep::Off {
                let at = row["at"]
                    .as_str()
                    .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok());
                if at.is_some_and(|t| t.with_timezone(&chrono::Utc) > cutoff) {
                    return false;
                }
            }
            let o = row["detail"].as_object_mut().unwrap();
            for f in TEXT_FIELDS {
                o.remove(f);
            }
            o.insert("textExpired".into(), Value::Bool(true));
            true
        };
        let _g = self.audit_lock.lock().unwrap();
        match &self.dir {
            Some(d) => {
                let path = d.join("audit.jsonl");
                let Ok(text) = std::fs::read_to_string(&path) else {
                    return 0;
                };
                let mut changed = 0;
                let mut out = String::with_capacity(text.len());
                for line in text.lines() {
                    match serde_json::from_str::<Value>(line) {
                        Ok(mut row) => {
                            if expire(&mut row) {
                                changed += 1;
                                out.push_str(&row.to_string());
                            } else {
                                out.push_str(line);
                            }
                        }
                        Err(_) => out.push_str(line),
                    }
                    out.push('\n');
                }
                if changed > 0 {
                    let tmp = d.join("audit.jsonl.tmp");
                    if std::fs::write(&tmp, out).is_err() || std::fs::rename(&tmp, &path).is_err() {
                        let _ = std::fs::remove_file(&tmp);
                        return 0;
                    }
                }
                changed
            }
            None => self
                .memory_audit
                .lock()
                .unwrap()
                .iter_mut()
                .map(|r| usize::from(expire(r)))
                .sum(),
        }
    }

    /// The newest audit rows first, for one avatar or all.
    pub fn audit_rows(&self, avatar: Option<&str>, limit: usize) -> Vec<Value> {
        let rows: Vec<Value> = match &self.dir {
            Some(d) => std::fs::read_to_string(d.join("audit.jsonl"))
                .unwrap_or_default()
                .lines()
                .rev()
                .take(20_000)
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect(),
            None => self
                .memory_audit
                .lock()
                .unwrap()
                .iter()
                .rev()
                .cloned()
                .collect(),
        };
        rows.into_iter()
            .filter(|r| avatar.is_none_or(|a| r["avatar"] == a))
            .take(limit)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn den() -> Avatar {
        Avatar {
            id: "den".into(),
            name: "Den".into(),
            area: "den".into(),
            ..Default::default()
        }
    }

    #[test]
    fn crud_and_keys_survive_a_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(Some(dir.path())).unwrap();
        let (a, key) = s.create(den()).unwrap();
        assert!(key.starts_with("nya_") && key.len() == 44);
        assert_eq!(a.key_hint, &key[40..]);
        assert!(s.check_key("den", &key));
        assert!(!s.check_key("den", "nya_wrong"));
        assert!(s.create(den()).is_err(), "ids are unique");
        let mut b = den();
        b.name = "The Den".into();
        b.key_hash = "forged".into();
        let b = s.update("den", b).unwrap();
        assert_eq!(b.name, "The Den");
        assert!(s.check_key("den", &key), "an update keeps the key");
        let s2 = Store::open(Some(dir.path())).unwrap();
        assert_eq!(s2.get("den").unwrap().name, "The Den");
        let k2 = s2.rotate_key("den").unwrap();
        assert!(!s2.check_key("den", &key));
        assert!(s2.check_key("den", &k2));
        s2.delete("den").unwrap();
        assert!(s2.get("den").is_none());
        let text = std::fs::read_to_string(dir.path().join("avatars.json")).unwrap();
        assert!(!text.contains(&k2), "only hashes are written");
    }

    #[test]
    fn audit_rows_newest_first_and_hooked() {
        let s = Store::open(None).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        s.set_audit_hook(Arc::new(move |w, a, t, _d| {
            seen2.lock().unwrap().push(format!("{w} {a} {t}"))
        }));
        s.audit("admin", "den", "create", json!("x"));
        s.audit("ha", "den", "trigger", json!({"prompt": "doorbell"}));
        s.audit("ha", "kitchen", "trigger", json!({}));
        let rows = s.audit_rows(Some("den"), 10);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["action"], "trigger");
        assert_eq!(seen.lock().unwrap()[0], "admin avatar.create den");
    }

    fn write_rows(dir: &Path, rows: &[Value]) {
        let text: String = rows.iter().map(|r| format!("{r}\n")).collect();
        std::fs::write(dir.join("audit.jsonl"), text).unwrap();
    }

    fn turn_at(at: &str, heard: &str) -> Value {
        json!({"at": at, "who": "ha", "avatar": "den", "action": "turn",
               "detail": {"path": "model", "models": ["auto"], "totalMs": 900, "heard": heard, "said": "Done."}})
    }

    #[test]
    fn expired_text_leaves_the_file_and_the_rest_of_the_row_stays() {
        let dir = tempfile::tempdir().unwrap();
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-30T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        write_rows(
            dir.path(),
            &[
                turn_at("2026-11-30T10:30:00.000Z", "old question"),
                json!({"at": "2026-11-30T10:30:01.000Z", "who": "avatar", "avatar": "den", "action": "proactive.dry",
                       "detail": {"what": "rule: x", "dryRun": true, "text": "old preview"}}),
                json!({"at": "2026-11-30T10:30:02.000Z", "who": "avatar", "avatar": "den", "action": "ha.call",
                       "detail": {"service": "light.turn_on"}}),
                turn_at("2026-11-30T11:50:00.000Z", "new question"),
            ],
        );
        let s = Store::open(Some(dir.path())).unwrap();
        let hour = TextKeep::For(std::time::Duration::from_secs(3600));
        assert_eq!(s.expire_text(hour, now), 2);
        let text = std::fs::read_to_string(dir.path().join("audit.jsonl")).unwrap();
        assert!(
            !text.contains("old question") && !text.contains("old preview"),
            "removed, not hidden"
        );
        assert!(text.contains("new question"), "inside the hour: kept");
        let rows = s.audit_rows(Some("den"), 10);
        let old = rows
            .iter()
            .find(|r| r["at"] == "2026-11-30T10:30:00.000Z")
            .unwrap();
        assert_eq!(old["detail"]["textExpired"], true);
        assert!(old["detail"]["said"].is_null());
        assert_eq!(old["detail"]["totalMs"], 900, "timings stay");
        assert_eq!(old["detail"]["models"], json!(["auto"]), "the model stays");
        assert_eq!(rows.len(), 4, "no row is dropped");
        assert_eq!(
            s.expire_text(hour, now),
            0,
            "a second sweep changes nothing"
        );

        // a restart: the store reopened from its files sweeps the same way
        let later = now + chrono::Duration::hours(2);
        let s2 = Store::open(Some(dir.path())).unwrap();
        assert_eq!(s2.expire_text(hour, later), 1);
        assert!(
            !std::fs::read_to_string(dir.path().join("audit.jsonl"))
                .unwrap()
                .contains("new question")
        );
    }

    #[test]
    fn off_removes_all_answered_text_always_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let now = chrono::Utc::now();
        let fresh = crate::store::now();
        write_rows(
            dir.path(),
            &[
                turn_at(&fresh, "just now"),
                json!({"at": fresh, "who": "avatar", "avatar": "den", "action": "proactive.dry",
                       "detail": {"dryRun": true, "text": "a preview"}}),
            ],
        );
        let s = Store::open(Some(dir.path())).unwrap();
        assert_eq!(s.expire_text(TextKeep::Always, now), 0);
        assert_eq!(
            s.expire_text(TextKeep::Off, now),
            1,
            "the turn's text, however new"
        );
        let text = std::fs::read_to_string(dir.path().join("audit.jsonl")).unwrap();
        assert!(!text.contains("just now"));
        assert!(
            text.contains("a preview"),
            "a dry run's preview is not heard speech"
        );
    }

    #[test]
    fn the_router_audit_never_gets_heard_or_said() {
        let s = Store::open(None).unwrap();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen2 = seen.clone();
        s.set_audit_hook(Arc::new(move |_w, _a, _t, d| {
            seen2.lock().unwrap().push(d.to_string())
        }));
        s.audit(
            "ha",
            "den",
            "turn",
            json!({"totalMs": 5, "heard": "secret plans", "said": "ok"}),
        );
        let d = seen.lock().unwrap()[0].clone();
        assert!(
            !d.contains("secret plans") && !d.contains("\"said\""),
            "{d}"
        );
        assert!(d.contains("totalMs"));
        assert!(
            s.audit_rows(None, 1)[0]["detail"]["heard"] == "secret plans",
            "the avatar's own audit has it"
        );
    }

    #[test]
    fn retention_names() {
        let mut st = Settings::default();
        assert_eq!(st.text_keep(), TextKeep::Off);
        st.log_transcripts = true;
        assert_eq!(st.text_keep(), TextKeep::Always, "as before the setting");
        st.transcript_keep = "1h".into();
        assert_eq!(
            st.text_keep(),
            TextKeep::For(std::time::Duration::from_secs(3600))
        );
        st.transcript_keep = "24h".into();
        assert_eq!(
            st.text_keep(),
            TextKeep::For(std::time::Duration::from_secs(86400))
        );
        st.transcript_keep = "nonsense".into();
        assert_eq!(
            st.text_keep(),
            TextKeep::For(std::time::Duration::from_secs(3600)),
            "unknown: the shorter keep"
        );
        st.log_transcripts = false;
        assert!(!st.keeps_text());
    }
}
