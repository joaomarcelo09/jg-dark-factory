//! Lab control on the host: pause (low disk, user), the kill switch and the agent slot limit.
//! `df-init` asks here before starting any agent. The lab does not pause for plan usage limits.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseKind {
    /// No longer set: the lab does not pause for plan usage limits. Kept so an older
    /// `control.json` still loads; such pauses are dropped on load.
    UsageLimit,
    LowDisk,
    User,
    /// No longer set, like `UsageLimit`.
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Control {
    #[serde(default)]
    pub pauses: Vec<Pause>,
    #[serde(default)]
    pub killed: bool,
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
            .and_then(|b| serde_json::from_slice::<Control>(&b).ok())
            .map(|mut c| {
                c.pauses.retain(|p| {
                    !matches!(p.kind, PauseKind::UsageLimit | PauseKind::UsageThreshold)
                });
                c
            })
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
}
