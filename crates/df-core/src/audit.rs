//! Hash-chained, append-only audit log (`audit.jsonl`), one per lab.
//!
//! Each line is `{"seq":n,"ts":..,"actor":..,"action":..,"detail":..,"prev":<hash>,"hash":<hash>}`
//! where `hash = sha256(prev || canonical json of seq, ts, actor, action, detail)`.

use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::redact::redact;

pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub seq: u64,
    pub ts: String,
    pub actor: String,
    pub action: String,
    pub detail: serde_json::Value,
    pub prev: String,
    pub hash: String,
}

#[derive(Serialize)]
struct Body<'a> {
    seq: u64,
    ts: &'a str,
    actor: &'a str,
    action: &'a str,
    detail: &'a serde_json::Value,
}

fn compute_hash(
    prev: &str,
    seq: u64,
    ts: &str,
    actor: &str,
    action: &str,
    detail: &serde_json::Value,
) -> String {
    let body = serde_json::to_string(&Body {
        seq,
        ts,
        actor,
        action,
        detail,
    })
    .expect("audit body serializes");
    let mut h = Sha256::new();
    h.update(prev.as_bytes());
    h.update(body.as_bytes());
    hex::encode(h.finalize())
}

fn redact_value(v: &serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::String(s) => serde_json::Value::String(redact(s)),
        serde_json::Value::Array(a) => {
            serde_json::Value::Array(a.iter().map(redact_value).collect())
        }
        serde_json::Value::Object(o) => serde_json::Value::Object(
            o.iter()
                .map(|(k, v)| (k.clone(), redact_value(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[derive(Debug, Clone)]
pub struct AuditLog {
    path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verify {
    Valid { entries: u64 },
    Broken { line: u64, reason: String },
}

impl AuditLog {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        AuditLog { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn last(&self) -> io::Result<Option<AuditEntry>> {
        let f = match fs::File::open(&self.path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut last = None;
        for line in BufReader::new(f).lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            last = Some(serde_json::from_str(&line).map_err(io::Error::other)?);
        }
        Ok(last)
    }

    /// Appends one entry. Strings in `detail` are redacted first.
    pub fn append(
        &self,
        actor: &str,
        action: &str,
        detail: serde_json::Value,
    ) -> io::Result<AuditEntry> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let lock = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.path.with_extension("lock"))?;
        // SAFETY: flock on a valid fd; released when `lock` drops.
        unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX) };
        let (seq, prev) = match self.last()? {
            Some(e) => (e.seq + 1, e.hash),
            None => (0, GENESIS.to_string()),
        };
        let ts = chrono::Utc::now().to_rfc3339();
        let detail = redact_value(&detail);
        let actor = redact(actor);
        let hash = compute_hash(&prev, seq, &ts, &actor, action, &detail);
        let entry = AuditEntry {
            seq,
            ts,
            actor,
            action: action.to_string(),
            detail,
            prev,
            hash,
        };
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.path)?;
        writeln!(
            f,
            "{}",
            serde_json::to_string(&entry).map_err(io::Error::other)?
        )?;
        f.sync_data()?;
        Ok(entry)
    }

    pub fn entries(&self) -> io::Result<Vec<AuditEntry>> {
        let text = match fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).map_err(io::Error::other))
            .collect()
    }

    /// Walks the chain and reports the first broken link.
    pub fn verify(&self) -> io::Result<Verify> {
        let text = match fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Verify::Valid { entries: 0 });
            }
            Err(e) => return Err(e),
        };
        let mut prev = GENESIS.to_string();
        let mut n = 0u64;
        for (i, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let line_no = i as u64 + 1;
            let e: AuditEntry = match serde_json::from_str(line) {
                Ok(e) => e,
                Err(err) => {
                    return Ok(Verify::Broken {
                        line: line_no,
                        reason: format!("not a valid entry: {err}"),
                    });
                }
            };
            if e.seq != n {
                return Ok(Verify::Broken {
                    line: line_no,
                    reason: format!("sequence {} where {} was expected", e.seq, n),
                });
            }
            if e.prev != prev {
                return Ok(Verify::Broken {
                    line: line_no,
                    reason: "prev hash does not match the previous entry".into(),
                });
            }
            let expected = compute_hash(&e.prev, e.seq, &e.ts, &e.actor, &e.action, &e.detail);
            if e.hash != expected {
                return Ok(Verify::Broken {
                    line: line_no,
                    reason: "entry hash does not match its content".into(),
                });
            }
            prev = e.hash;
            n += 1;
        }
        Ok(Verify::Valid { entries: n })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chain_verifies_and_detects_tampering() {
        let dir = tempfile::tempdir().unwrap();
        let log = AuditLog::new(dir.path().join("audit.jsonl"));
        for i in 0..5 {
            log.append("orchestrator", "test", serde_json::json!({ "i": i }))
                .unwrap();
        }
        assert_eq!(log.verify().unwrap(), Verify::Valid { entries: 5 });
        let text = fs::read_to_string(log.path()).unwrap();
        fs::write(log.path(), text.replacen("\"i\":2", "\"i\":9", 1)).unwrap();
        assert!(matches!(
            log.verify().unwrap(),
            Verify::Broken { line: 3, .. }
        ));
    }

    #[test]
    fn deleted_line_breaks_the_chain() {
        let dir = tempfile::tempdir().unwrap();
        let log = AuditLog::new(dir.path().join("audit.jsonl"));
        for i in 0..3 {
            log.append("a", "x", serde_json::json!(i)).unwrap();
        }
        let text = fs::read_to_string(log.path()).unwrap();
        let kept: Vec<&str> = text
            .lines()
            .enumerate()
            .filter(|(i, _)| *i != 1)
            .map(|(_, l)| l)
            .collect();
        fs::write(log.path(), kept.join("\n")).unwrap();
        assert!(matches!(
            log.verify().unwrap(),
            Verify::Broken { line: 2, .. }
        ));
    }

    #[test]
    fn details_are_redacted() {
        let dir = tempfile::tempdir().unwrap();
        let log = AuditLog::new(dir.path().join("audit.jsonl"));
        log.append(
            "a",
            "push",
            serde_json::json!({"t": "ghp_0123456789abcdefghijklmnopqrstuvwxyz"}),
        )
        .unwrap();
        assert!(!fs::read_to_string(log.path()).unwrap().contains("ghp_0123"));
        assert_eq!(log.verify().unwrap(), Verify::Valid { entries: 1 });
    }
}
