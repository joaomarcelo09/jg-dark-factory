//! Lab control on the host: pause (low disk, user), the kill switch and the agent slot.
//! `df-init` asks here before starting any agent. The lab does not pause for plan usage limits.
//! The slot runs one worker and one coordinator at a time; extra askers wait in a FIFO queue
//! per kind (the orchestrator never waits). `limits.max_agents` no longer governs this.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use df_core::roles::SlotKind;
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
    /// Workers waiting for the single worker slot, FIFO by agent name.
    #[serde(default)]
    pub worker_queue: Vec<Waiting>,
    /// Coordinators waiting for the single coordinator slot, FIFO by agent name.
    #[serde(default)]
    pub coordinator_queue: Vec<Waiting>,
}

/// An agent waiting for a slot. Every re-ask refreshes `last_seen` and keeps its place; an
/// entry not refreshed for [`QUEUE_STALE_SECS`] is dropped, so a dead asker never blocks the line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub name: String,
    pub last_seen: DateTime<Utc>,
}

/// How long a queued asker that stops asking stays in the queue.
const QUEUE_STALE_SECS: i64 = 60;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum SlotAnswer {
    Granted,
    /// The agent waits in the FIFO queue of its kind; `position` is 1-based and never 0.
    Queued {
        position: u32,
    },
    Refused {
        reason: String,
    },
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
    /// A pause tied to a harness only blocks agents on that harness. The kill switch and
    /// pauses refuse outright: such an ask never enters the queue. One worker and one
    /// coordinator run at a time (`running` counts the asker's kind); further askers join
    /// the FIFO queue of their kind, keep their place on every re-ask, and the front asker
    /// is granted once nothing of its kind runs. The orchestrator is never queued.
    pub fn slot(
        &mut self,
        agent: &str,
        harness: &str,
        kind: SlotKind,
        running: u32,
        now: DateTime<Utc>,
    ) -> SlotAnswer {
        self.drop_stale(now);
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
        let queue = match kind {
            SlotKind::Worker => &mut self.worker_queue,
            SlotKind::Coordinator => &mut self.coordinator_queue,
            // The orchestrator is never queued: it answers to the user, not to a slot.
            SlotKind::Orchestrator => return SlotAnswer::Granted,
        };
        let at_front = queue.first().is_none_or(|w| w.name == agent);
        if running == 0 && at_front {
            queue.retain(|w| w.name != agent);
            return SlotAnswer::Granted;
        }
        // Join the queue, or refresh the place an earlier ask already holds.
        match queue.iter_mut().find(|w| w.name == agent) {
            Some(w) => w.last_seen = now,
            None => queue.push(Waiting {
                name: agent.into(),
                last_seen: now,
            }),
        }
        let position = queue.iter().position(|w| w.name == agent).unwrap_or(0) as u32 + 1;
        SlotAnswer::Queued { position }
    }

    /// Removes an agent from both queues (it gave up or was stopped); true when it was queued.
    pub fn cancel(&mut self, agent: &str) -> bool {
        let before = self.worker_queue.len() + self.coordinator_queue.len();
        self.worker_queue.retain(|w| w.name != agent);
        self.coordinator_queue.retain(|w| w.name != agent);
        before != self.worker_queue.len() + self.coordinator_queue.len()
    }

    /// Drops queued askers that stopped asking, so a dead entry never blocks the line.
    fn drop_stale(&mut self, now: DateTime<Utc>) {
        let fresh = now - Duration::seconds(QUEUE_STALE_SECS);
        self.worker_queue.retain(|w| w.last_seen >= fresh);
        self.coordinator_queue.retain(|w| w.last_seen >= fresh);
    }
}
