//! Lab control on the host: pause (usage limit, low disk, user), the kill switch, the agent slot
//! limit and the parked-work queue. `df-init` asks here before starting any agent.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseKind {
    UsageLimit,
    LowDisk,
    User,
    UsageThreshold,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pause {
    pub kind: PauseKind,
    pub reason: String,
    /// `None`: until lifted (low disk, user).
    pub until: Option<DateTime<Utc>>,
    #[serde(default)]
    pub harness: Option<String>,
}

/// Work interrupted by a pause, resumed after it ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Parked {
    pub agent: String,
    /// The message to deliver again when the lab resumes.
    pub message: String,
    pub parked_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Control {
    #[serde(default)]
    pub pauses: Vec<Pause>,
    #[serde(default)]
    pub killed: bool,
    #[serde(default)]
    pub parked: Vec<Parked>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum SlotAnswer {
    Granted,
    Refused { reason: String },
}

impl Control {
    pub fn path(lab_dir: &Path) -> PathBuf {
        lab_dir.join("control.json")
    }
    pub fn load(lab_dir: &Path) -> Control {
        std::fs::read(Self::path(lab_dir))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, lab_dir: &Path) -> std::io::Result<()> {
        df_core::fsutil::write_json_atomic(&Self::path(lab_dir), self, 0o600)
    }

    /// Drops pauses that are over at `now`.
    pub fn expire(&mut self, now: DateTime<Utc>) -> bool {
        let before = self.pauses.len();
        self.pauses.retain(|p| p.until.is_none_or(|u| u > now));
        before != self.pauses.len()
    }

    pub fn active_pause(&self, now: DateTime<Utc>) -> Option<&Pause> {
        self.pauses
            .iter()
            .filter(|p| p.until.is_none_or(|u| u > now))
            .max_by_key(|p| p.until.unwrap_or(DateTime::<Utc>::MAX_UTC))
    }

    /// Pauses for a usage limit until `reset` plus the resume delay (about 2 minutes). Without a
    /// reset time, waits one hour and checks again. Repeated limits never shorten a pause.
    pub fn pause_for_limit(
        &mut self,
        harness: &str,
        reset: Option<DateTime<Utc>>,
        message: &str,
        resume_after_secs: u64,
        now: DateTime<Utc>,
    ) -> DateTime<Utc> {
        let until =
            reset.unwrap_or(now + Duration::hours(1)) + Duration::seconds(resume_after_secs as i64);
        let reason = format!(
            "{harness} usage limit reached: {}",
            df_core::redact::redact(message)
                .chars()
                .take(200)
                .collect::<String>()
        );
        if let Some(p) = self
            .pauses
            .iter_mut()
            .find(|p| p.kind == PauseKind::UsageLimit && p.harness.as_deref() == Some(harness))
        {
            if p.until.is_some_and(|u| u >= until) {
                return p.until.unwrap();
            }
            p.until = Some(until);
            p.reason = reason;
        } else {
            self.pauses.push(Pause {
                kind: PauseKind::UsageLimit,
                reason,
                until: Some(until),
                harness: Some(harness.into()),
            });
        }
        until
    }

    pub fn set_pause(&mut self, kind: PauseKind, reason: &str, until: Option<DateTime<Utc>>) {
        self.pauses.retain(|p| p.kind != kind);
        self.pauses.push(Pause {
            kind,
            reason: reason.into(),
            until,
            harness: None,
        });
    }

    pub fn lift(&mut self, kind: &PauseKind) {
        self.pauses.retain(|p| &p.kind != kind);
    }

    /// The slot check `df-init` makes before starting an agent.
    /// A pause tied to a harness only blocks agents on that harness.
    pub fn slot(
        &self,
        harness: &str,
        running: u32,
        max_agents: u32,
        now: DateTime<Utc>,
    ) -> SlotAnswer {
        if self.killed {
            return SlotAnswer::Refused {
                reason: "the kill switch is on; no agent may start until the user turns it off"
                    .into(),
            };
        }
        for p in self
            .pauses
            .iter()
            .filter(|p| p.until.is_none_or(|u| u > now))
        {
            if p.harness.as_deref().is_none_or(|h| h == harness) {
                let until = p.until.map_or("it is lifted".to_string(), |u| {
                    u.with_timezone(&chrono::Local).format("%H:%M").to_string()
                });
                return SlotAnswer::Refused {
                    reason: format!("lab paused until {until}: {}", p.reason),
                };
            }
        }
        if running >= max_agents {
            return SlotAnswer::Refused {
                reason: format!(
                    "agent slot limit reached ({running} of {max_agents} running); wait for an agent to finish"
                ),
            };
        }
        SlotAnswer::Granted
    }

    pub fn park(&mut self, agent: &str, message: &str, now: DateTime<Utc>) {
        if !self
            .parked
            .iter()
            .any(|p| p.agent == agent && p.message == message)
        {
            self.parked.push(Parked {
                agent: agent.into(),
                message: message.into(),
                parked_at: now,
            });
        }
    }

    /// Parked work whose harness pause is over.
    pub fn take_parked(&mut self) -> Vec<Parked> {
        std::mem::take(&mut self.parked)
    }
}
