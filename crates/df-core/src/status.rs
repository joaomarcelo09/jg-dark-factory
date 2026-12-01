//! `status.json`: the lab state and every agent, as the desktop and `team status` show it.
//!
//! Only short, sanitized lines go here, never agent output. Lifecycle errors (`last_error`)
//! and turn errors (`last_turn_error`) are kept apart so one never hides the other.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::fsutil;
use crate::redact::redact;
use crate::roles::{HarnessId, Role};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LabState {
    #[default]
    Stopped,
    Starting,
    Running,
    /// New work is paused until `paused_until` (usage limit, low disk, kill switch).
    PausedUntil,
    Paused,
    Stopping,
    Killed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Starting,
    Idle,
    Working,
    Hung,
    Restarting,
    Backoff,
    Done,
    Failed,
    Stopped,
}

impl AgentState {
    pub fn is_alive(self) -> bool {
        matches!(
            self,
            AgentState::Starting | AgentState::Idle | AgentState::Working | AgentState::Hung
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStatus {
    pub name: String,
    pub role: Role,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub harness: HarnessId,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<i32>,
    pub state: AgentState,
    /// The agent waits in the hub's slot queue: its 1-based place (gone once it starts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_position: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_started: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event: Option<String>,
    #[serde(default)]
    pub restarts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Sanitized findings the supervisor wants the user to see, for example agy orchestration
    /// state created despite the lab profile (never agent output).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct LabStatus {
    pub lab: String,
    pub state: LabState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_until: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init_pid: Option<i32>,
    #[serde(default)]
    pub agents: Vec<AgentStatus>,
    /// Lifecycle errors: start, stop, container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// The last failed agent turn, e.g. `orchestrator turn failed (exit 1)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heartbeat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated: Option<String>,
}

/// The one sanctioned shape of a turn error in status: a fixed sentence, never agent output.
pub fn turn_error_line(agent: &str, exit_code: Option<i32>) -> String {
    match exit_code {
        Some(code) => format!("{agent} turn failed (exit {code})"),
        None => format!("{agent} turn failed (killed by signal)"),
    }
}

impl LabStatus {
    pub fn load(path: &Path) -> std::io::Result<Option<LabStatus>> {
        match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b)
                .map(Some)
                .map_err(std::io::Error::other),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let mut clean = self.clone();
        clean.last_error = clean.last_error.map(|e| redact(&e));
        clean.last_turn_error = clean.last_turn_error.map(|e| redact(&e));
        clean.pause_reason = clean.pause_reason.map(|e| redact(&e));
        clean.updated = Some(chrono::Utc::now().to_rfc3339());
        fsutil::write_json_atomic(path, &clean, 0o644)
    }

    pub fn agent(&self, name: &str) -> Option<&AgentStatus> {
        self.agents.iter().find(|a| a.name == name)
    }

    /// Records a lifecycle error; never touches `last_turn_error`.
    pub fn set_lifecycle_error(&mut self, e: impl Into<String>) {
        self.last_error = Some(e.into());
    }

    pub fn set_turn_error(&mut self, agent: &str, exit_code: Option<i32>) {
        self.last_turn_error = Some(turn_error_line(agent, exit_code));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_error_keeps_turn_error() {
        let mut s = LabStatus::default();
        s.set_turn_error("orchestrator", Some(1));
        s.set_lifecycle_error("stop: timed out");
        assert_eq!(
            s.last_turn_error.as_deref(),
            Some("orchestrator turn failed (exit 1)")
        );
        assert_eq!(s.last_error.as_deref(), Some("stop: timed out"));
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("status.json");
        s.save(&p).unwrap();
        let back = LabStatus::load(&p).unwrap().unwrap();
        assert_eq!(back.last_turn_error, s.last_turn_error);
    }

    #[test]
    fn agent_warnings_round_trip_and_empty_is_skipped() {
        let mut a = AgentStatus {
            name: "coder-1".into(),
            role: Role::Coder,
            team: None,
            project: None,
            harness: HarnessId::Agy,
            model: "gemini-3.8-flash-low".into(),
            effort: None,
            pid: None,
            state: AgentState::Idle,
            queued_position: None,
            session_id: None,
            turn_started: None,
            last_event: None,
            restarts: 0,
            started_by: None,
            cwd: None,
            warnings: vec!["brain/4d8920f7: knowledge entries (1)".into()],
        };
        let text = serde_json::to_string(&a).unwrap();
        assert!(text.contains("warnings"), "{text}");
        let back: AgentStatus = serde_json::from_str(&text).unwrap();
        assert_eq!(back.warnings, a.warnings);
        // A clean agent serializes without the field at all.
        a.warnings.clear();
        let text = serde_json::to_string(&a).unwrap();
        assert!(!text.contains("warnings"), "{text}");
        let back: AgentStatus = serde_json::from_str(&text).unwrap();
        assert!(back.warnings.is_empty());
    }
}
