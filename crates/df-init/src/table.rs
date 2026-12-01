//! The agent table, persisted durably at `/lab/state/agents.json` so the next start resumes every
//! session that was running.

use std::collections::BTreeMap;
use std::path::Path;

use df_core::roles::{HarnessId, Role};
use df_core::status::{AgentState, AgentStatus};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRecord {
    pub name: String,
    pub role: Role,
    pub project: Option<String>,
    pub worktree: Option<String>,
    pub harness: HarnessId,
    pub model: String,
    pub effort: Option<String>,
    pub cwd: String,
    pub brief: String,
    pub started_by: String,
    pub session_id: Option<String>,
    /// The session has at least one finished turn: resume it rather than start it new.
    #[serde(default)]
    pub session_started: bool,
    pub state: AgentState,
    /// Restart this live session at the next lab start.
    pub resume_on_start: bool,
    #[serde(default)]
    pub restarts: u32,
    pub created: String,
    #[serde(default)]
    pub pid: Option<i32>,
    /// Set while the agent waits in the hub's slot queue: its 1-based place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_position: Option<u32>,
    #[serde(default)]
    pub turn_started: Option<String>,
    #[serde(default)]
    pub last_event: Option<String>,
    #[serde(default)]
    pub result: Option<String>,
    /// Sanitized supervisor findings (for example agy orchestration state), shown in status.
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl AgentRecord {
    pub fn is_live(&self) -> bool {
        self.role.is_leading()
    }
    pub fn status(&self) -> AgentStatus {
        AgentStatus {
            name: self.name.clone(),
            role: self.role,
            team: self.project.clone(),
            project: self.project.clone(),
            harness: self.harness,
            model: self.model.clone(),
            effort: self.effort.clone(),
            pid: self.pid,
            state: self.state,
            queued_position: self.queued_position,
            session_id: self.session_id.clone(),
            turn_started: self.turn_started.clone(),
            last_event: self.last_event.clone(),
            restarts: self.restarts,
            started_by: Some(self.started_by.clone()),
            cwd: Some(self.cwd.clone()),
            warnings: self.warnings.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTable {
    pub agents: BTreeMap<String, AgentRecord>,
}

impl AgentTable {
    pub fn load(path: &Path) -> AgentTable {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        df_core::fsutil::write_json_atomic(path, self, 0o600)
    }
    /// A fresh agent name for a role: `<role>-<project>` for Coordinators, `<role>-<n>` otherwise.
    pub fn new_name(&self, role: Role, project: Option<&str>) -> String {
        if role == Role::Orchestrator {
            return "orchestrator".into();
        }
        if role == Role::Coordinator
            && let Some(p) = project
        {
            return format!("coordinator-{p}");
        }
        (1..)
            .map(|n| format!("{}-{n}", role.as_str()))
            .find(|n| !self.agents.contains_key(n))
            .expect("a free name")
    }
}
