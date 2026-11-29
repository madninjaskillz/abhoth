//! The avatars and Nyarlathotep's settings, kept in `<state_dir>/avatars/avatars.json` (written
//! whole, through a temp file and a rename), the avatars' keys (only their hashes are kept) and
//! the audit (`audit.jsonl`, one JSON object per line).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::model::{Avatar, Settings};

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
            let d = match &row["detail"] {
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
}
