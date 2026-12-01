//! The hub socket protocol: one JSON request per line, one JSON reply per line. Used by `df-init`
//! from inside the container and by the CLI and desktop on the host.

use df_core::tasks::TaskStatus;
use serde::{Deserialize, Serialize};

use crate::broker::BrokerRequest;
use crate::ci::CiRun;
use crate::mail::Kind;
use crate::usage::{ReportedRate, UsageRecord};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HubRequest {
    /// Slot check before an agent starts. `role` decides the slot kind (worker, coordinator,
    /// orchestrator); payloads from before it existed still parse, with `role` unset.
    Slot {
        agent: String,
        harness: String,
        running: u32,
        worker: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<df_core::roles::Role>,
    },
    /// Removes an agent from the slot queues (it gave up waiting).
    SlotCancel {
        agent: String,
    },
    Usage {
        record: UsageRecord,
    },
    Rate {
        rate: ReportedRate,
    },
    Heartbeat,
    /// `df-init` publishes its agent table.
    Agents {
        agents: Vec<df_core::status::AgentStatus>,
    },
    TurnFailed {
        agent: String,
        exit_code: Option<i32>,
        detail: String,
    },
    /// A sanitized finding the supervisor wants in the lab's `supervisor.log` (owner-only),
    /// for example agy orchestration state found after a turn.
    SupervisorNote {
        agent: String,
        detail: String,
    },
    MailSend {
        from: String,
        to: String,
        body: String,
        kind: Kind,
        reply_to: Option<String>,
    },
    MailPending {
        mailbox: String,
    },
    MailAck {
        mailbox: String,
        id: String,
    },
    Broker {
        request: BrokerRequest,
        agent: String,
    },
    CiFail {
        project: String,
        pr: u64,
        run: CiRun,
    },
    CiClear {
        project: String,
        pr: u64,
    },
    Audit {
        actor: String,
        action: String,
        detail: serde_json::Value,
    },
    ProjectState {
        actor: String,
        project: String,
        state: df_core::model::ProjectState,
        reason: Option<String>,
    },
    /// Asks the host to add a spec version to a project from a file under `/lab/specs`
    /// (Orchestrator).
    SpecRequest {
        project: String,
        spec: String,
    },
    /// Registers and clones a project from a repository link (the user's chat intake).
    ProjectRequest {
        link: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spec: Option<String>,
    },
    /// Drops a project from the board and deletes its files (its team is already stopped).
    ProjectRemove {
        actor: String,
        project: String,
    },
    /// The board.
    ProjectList,
    /// Creates a task card for a project (host, Orchestrator or its Coordinator).
    TaskCreate {
        actor: String,
        title: String,
        description: String,
        project: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
        queue: bool,
    },
    /// The lab's task list (any agent).
    TaskList,
    TaskMove {
        actor: String,
        key: String,
        status: TaskStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        who: Option<String>,
    },
    TaskLog {
        actor: String,
        key: String,
        text: String,
    },
    TaskDetails {
        actor: String,
        key: String,
        details: String,
    },
    TaskAssign {
        actor: String,
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },
    TaskPr {
        actor: String,
        key: String,
        pr: u64,
    },
    TaskComment {
        actor: String,
        key: String,
        text: String,
    },
    /// A harness's model list, read by the supervisor inside the container. Served from the
    /// host's model cache, past its TTL (always when `refresh`).
    Models {
        harness: String,
        refresh: bool,
    },
    Roles,
    Settings,
    Status,
    Stop,
    KillSwitch {
        on: bool,
    },
    WorktreeMerged {
        project: String,
        worktree: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HubReply {
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub data: serde_json::Value,
}

impl HubReply {
    pub fn ok(data: serde_json::Value) -> Self {
        HubReply {
            ok: true,
            error: None,
            data,
        }
    }
    pub fn err(e: impl Into<String>) -> Self {
        HubReply {
            ok: false,
            error: Some(e.into()),
            data: serde_json::Value::Null,
        }
    }
}

/// Sends one request over a Unix socket and reads the reply.
pub fn call(socket: &std::path::Path, req: &HubRequest) -> std::io::Result<HubReply> {
    use std::io::{BufRead, BufReader, Write};
    let mut s = std::os::unix::net::UnixStream::connect(socket)?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(600)))?;
    let mut line = serde_json::to_string(req).map_err(std::io::Error::other)?;
    line.push('\n');
    s.write_all(line.as_bytes())?;
    let mut reply = String::new();
    BufReader::new(s).read_line(&mut reply)?;
    serde_json::from_str(&reply).map_err(|e| std::io::Error::other(format!("bad hub reply: {e}")))
}
