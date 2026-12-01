//! Requests served by `df-init` on `/lab/run/init.sock`, besides streaming exec.

use df_core::tasks::TaskStatus;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum InitRequest {
    TeamStart(TeamStart),
    TeamSend {
        agent: String,
        message: String,
    },
    TeamStatus {
        agent: Option<String>,
    },
    TeamLogs {
        agent: String,
        lines: Option<usize>,
    },
    TeamStop {
        agent: String,
    },
    TeamRestart {
        agent: String,
    },
    MemoryAdd {
        scope: Option<String>,
        source: String,
        title: String,
        body: String,
        shared: bool,
        links: Vec<String>,
    },
    MemorySearch {
        query: String,
        limit: Option<usize>,
        all: bool,
    },
    MemoryGet {
        id: i64,
    },
    MemorySupersede {
        old: i64,
        new: i64,
    },
    MemoryForget {
        id: i64,
    },
    ProjectWorktreeAdd {
        project: String,
        name: String,
        branch: Option<String>,
    },
    ProjectWorktreeRemove {
        project: String,
        name: String,
    },
    ProjectClone {
        project: String,
    },
    /// Sets a project's board state (Orchestrator, or the project's Coordinator). Delivered or
    /// cancelled stops the project's Coordinator once its turn ends.
    ProjectState {
        project: String,
        state: String,
        reason: Option<String>,
    },
    /// Asks the host to register and clone a project from a GitHub link (Orchestrator), named
    /// after the repository unless `name` is given, with a generated registration spec unless
    /// `spec` names a draft.
    ProjectRequest {
        link: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spec: Option<String>,
    },
    /// Removes a project from the lab: stops its team, then the host drops it from the board and
    /// deletes its clone, worktrees, broker mirror and build cache (Orchestrator).
    ProjectRemove {
        project: String,
    },
    /// The board (any agent).
    ProjectList,
    /// Creates a task card (host, Orchestrator or the project's Coordinator).
    TaskCreate {
        title: String,
        description: String,
        project: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
        queue: bool,
    },
    /// The task list (any agent).
    TaskList,
    TaskMove {
        key: String,
        status: TaskStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        who: Option<String>,
    },
    TaskLog {
        key: String,
        text: String,
    },
    TaskDetails {
        key: String,
        details: String,
    },
    TaskAssign {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },
    TaskPr {
        key: String,
        pr: u64,
    },
    TaskComment {
        key: String,
        text: String,
    },
    /// Asks the host to add a spec version to a project from a file under `/lab/specs`
    /// (Orchestrator).
    SpecRequest {
        project: String,
        spec: String,
    },
    /// Updates `origin/<integration branch>` in the agents' clone from the broker's mirror.
    ProjectSync {
        project: String,
    },
    MailSend {
        to: String,
        body: String,
        question: bool,
    },
    MailRead,
    Broker {
        action: serde_json::Value,
    },
    CiFail {
        project: String,
        pr: u64,
        run: serde_json::Value,
    },
    /// Graceful lab stop: finish turns, stop every agent, exit.
    Shutdown,
    Ping,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamStart {
    pub role: String,
    pub project: Option<String>,
    pub worktree: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub brief: String,
    /// Optional agent name; generated when absent.
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InitReply {
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub data: serde_json::Value,
}

impl InitReply {
    pub fn ok(data: serde_json::Value) -> Self {
        InitReply {
            ok: true,
            error: None,
            data,
        }
    }
    pub fn err(e: impl Into<String>) -> Self {
        InitReply {
            ok: false,
            error: Some(e.into()),
            data: serde_json::Value::Null,
        }
    }
}

/// Sends a request to the init socket. `agent` is the caller's claimed identity. The init checks
/// the socket's peer credentials: a process inside an agent's process tree is that agent,
/// whatever it claims; a host process (peer pid 0, invisible from inside the container) is
/// trusted infrastructure and may act as an agent; anything else falls back to `host`.
pub fn call(
    socket: &std::path::Path,
    req: &InitRequest,
    agent: Option<&str>,
) -> std::io::Result<InitReply> {
    use std::io::{BufRead, BufReader, Write};
    let mut s = std::os::unix::net::UnixStream::connect(socket)?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(900)))?;
    let mut v = serde_json::to_value(req).map_err(std::io::Error::other)?;
    if let Some(a) = agent {
        v["as_agent"] = serde_json::Value::String(a.to_string());
    }
    let mut line = v.to_string();
    line.push('\n');
    s.write_all(line.as_bytes())?;
    let mut reply = String::new();
    BufReader::new(s).read_line(&mut reply)?;
    serde_json::from_str(&reply)
        .map_err(|e| std::io::Error::other(format!("bad init reply: {e}: {reply}")))
}
