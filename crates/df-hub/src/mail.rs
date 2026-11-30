//! Mail between the user (desktop) and the Orchestrator, and between agents. One append-only
//! JSON-lines file per mailbox under `<lab>/mail/`, mode 0600, every body redacted.

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Chat,
    /// An escalation: needs the user's answer (desktop notification).
    Question,
    Report,
    Summary,
    /// A failed turn, shown inline with Retry.
    TurnError,
    /// A worker's result for its Coordinator.
    Result,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub from: String,
    pub to: String,
    pub body: String,
    #[serde(default)]
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
}

pub struct Mail {
    dir: PathBuf,
}

impl Mail {
    pub fn new(lab_dir: &Path) -> Mail {
        Mail {
            dir: lab_dir.join("mail"),
        }
    }

    fn file(&self, mailbox: &str) -> PathBuf {
        self.dir.join(format!("{mailbox}.jsonl"))
    }

    pub fn send(
        &self,
        from: &str,
        to: &str,
        body: &str,
        kind: Kind,
        reply_to: Option<String>,
    ) -> std::io::Result<Message> {
        if !df_core::paths::valid_name(to) {
            return Err(std::io::Error::other(format!("invalid mailbox \"{to}\"")));
        }
        std::fs::create_dir_all(&self.dir)?;
        let m = Message {
            id: uuid::Uuid::new_v4().to_string(),
            ts: Utc::now(),
            from: from.into(),
            to: to.into(),
            body: df_core::redact::redact(body),
            kind,
            reply_to,
        };
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.file(to))?;
        writeln!(
            f,
            "{}",
            serde_json::to_string(&m).map_err(std::io::Error::other)?
        )?;
        Ok(m)
    }

    pub fn read(&self, mailbox: &str) -> Vec<Message> {
        let Ok(f) = std::fs::File::open(self.file(mailbox)) else {
            return Vec::new();
        };
        BufReader::new(f)
            .lines()
            .map_while(Result::ok)
            .filter_map(|l| serde_json::from_str(&l).ok())
            .collect()
    }

    /// Messages after the one with id `after` (all when `None`).
    pub fn read_after(&self, mailbox: &str, after: Option<&str>) -> Vec<Message> {
        let all = self.read(mailbox);
        match after.and_then(|a| all.iter().position(|m| m.id == a)) {
            Some(i) => all[i + 1..].to_vec(),
            None if after.is_some() => Vec::new(),
            None => all,
        }
    }

    /// The conversation the desktop shows: the user's mailbox and the Orchestrator's, merged.
    pub fn conversation(&self) -> Vec<Message> {
        let mut all: Vec<Message> = self
            .read("user")
            .into_iter()
            .chain(
                self.read("orchestrator")
                    .into_iter()
                    .filter(|m| m.from == "user"),
            )
            .collect();
        all.sort_by_key(|m| m.ts);
        all
    }

    /// Acknowledged message ids for a mailbox (delivered and handled by a finished turn).
    pub fn acked(&self, mailbox: &str) -> Vec<String> {
        std::fs::read_to_string(self.dir.join(format!("{mailbox}.acks")))
            .map(|s| s.lines().map(str::to_string).collect())
            .unwrap_or_default()
    }

    pub fn ack(&self, mailbox: &str, id: &str) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.dir.join(format!("{mailbox}.acks")))?;
        writeln!(f, "{id}")
    }

    /// Messages not yet acknowledged, oldest first.
    pub fn pending(&self, mailbox: &str) -> Vec<Message> {
        let acked = self.acked(mailbox);
        self.read(mailbox)
            .into_iter()
            .filter(|m| !acked.contains(&m.id))
            .collect()
    }
}
