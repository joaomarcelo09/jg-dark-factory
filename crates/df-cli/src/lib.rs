//! The dark-factory library: the host service and the in-lab commands, shared by the binary and tests.

pub mod host;
pub mod inner;

use clap::Subcommand;

#[derive(Subcommand)]
pub enum LabCmd {
    Create,
    Start {
        #[arg(long, default_value_t = 60)]
        timeout: u64,
    },
    Stop {
        #[arg(long, default_value_t = 180)]
        timeout: u64,
    },
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Delete the lab and everything in it. Asks you to retype the lab name.
    Destroy {
        /// The lab name, retyped, to confirm without a prompt.
        #[arg(long)]
        confirm: Option<String>,
    },
    /// Run the lab's host service in the foreground (what systemd runs).
    Run,
}

#[derive(Subcommand)]
pub enum MailCmd {
    /// Send a message (host: from you to the Orchestrator).
    Send {
        #[arg(long)]
        to: Option<String>,
        /// Mark it as a question for the user (desktop notification).
        #[arg(long)]
        question: bool,
        body: Vec<String>,
    },
    /// Show the conversation (host) or your pending messages (inside the lab).
    List {
        #[arg(long)]
        json: bool,
    },
}

pub enum ProjectInnerCmd {
    WorktreeAdd {
        project: String,
        name: String,
        branch: Option<String>,
    },
    WorktreeRemove {
        project: String,
        name: String,
    },
    Clone {
        project: String,
    },
    Request {
        link: String,
        name: Option<String>,
        spec: Option<String>,
    },
    Remove {
        project: String,
    },
    List,
    AddVersion {
        project: String,
        spec: String,
    },
    State {
        project: String,
        state: String,
        reason: Option<String>,
    },
}

pub enum MailInnerCmd {
    Send {
        to: String,
        question: bool,
        body: Vec<String>,
    },
    Read,
}

/// Read and write the lab's task cards, on the host or inside the lab.
#[derive(Subcommand)]
pub enum TaskCmd {
    /// Create a task card for a project.
    Create {
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "")]
        description: String,
        /// Project chip the task belongs to.
        #[arg(long)]
        project: String,
        /// GitHub repository (default: the project's).
        #[arg(long)]
        repo: Option<String>,
        /// Parent task key, for a subtask or follow-up.
        #[arg(long)]
        parent: Option<String>,
        /// Queue the task for a worker now.
        #[arg(long)]
        queue: bool,
    },
    /// Move a task to another status.
    Move {
        key: String,
        /// backlog, on_queue, working, testing, review, to_commit, to_push, to_open_pr, to_merge, done.
        status: String,
        /// Who moved it (default: the caller).
        #[arg(long)]
        who: Option<String>,
    },
    /// Append a note to a task's log.
    Log { key: String, text: Vec<String> },
    /// Set the task's plan, files and acceptance criteria (empty clears).
    Details { key: String, text: Vec<String> },
    /// Set the assigned worker and/or agent (empty clears).
    Assign {
        key: String,
        #[arg(long)]
        worker: Option<String>,
        #[arg(long)]
        agent: Option<String>,
    },
    /// Record a merged PR on the task.
    Pr { key: String, pr: u64 },
    /// Leave a comment on a task.
    Comment { key: String, text: Vec<String> },
    /// List the task cards.
    List {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub enum RolesCmd {
    Show,
    Set {
        role: String,
        #[arg(long)]
        harness: String,
        #[arg(long)]
        model: String,
        #[arg(long)]
        effort: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum TeamCmd {
    /// Start an agent.
    Start {
        #[arg(long)]
        role: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        worktree: Option<String>,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        /// The brief: text, or @file.
        #[arg(long)]
        brief: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Send {
        agent: String,
        message: Vec<String>,
    },
    Status {
        agent: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Logs {
        agent: String,
        #[arg(long)]
        lines: Option<usize>,
    },
    Stop {
        agent: String,
    },
    Restart {
        agent: String,
    },
}

#[derive(Subcommand)]
pub enum MemoryCmd {
    Add {
        #[arg(long)]
        title: Option<String>,
        #[arg(long, default_value = "decision")]
        source: String,
        /// `lab` or `project:<name>` (default: your own scope).
        #[arg(long)]
        scope: Option<String>,
        /// Share a lab entry with every team (Orchestrator only).
        #[arg(long)]
        shared: bool,
        #[arg(long)]
        link: Vec<String>,
        body: Vec<String>,
    },
    Search {
        #[arg(long)]
        limit: Option<usize>,
        /// Include superseded entries.
        #[arg(long)]
        all: bool,
        query: Vec<String>,
    },
    Get {
        id: i64,
    },
    Supersede {
        old: i64,
        new: i64,
    },
    Forget {
        id: i64,
    },
}

#[derive(Subcommand)]
pub enum BrokerCmd {
    Push {
        #[arg(long)]
        project: String,
        #[arg(long)]
        branch: String,
    },
    PrCreate {
        #[arg(long)]
        project: String,
        #[arg(long)]
        branch: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        body: String,
    },
    Merge {
        #[arg(long)]
        project: String,
        #[arg(long)]
        pr: u64,
    },
    CiStatus {
        #[arg(long)]
        project: String,
        #[arg(long)]
        pr: u64,
    },
    CiLogs {
        #[arg(long)]
        project: String,
        #[arg(long)]
        pr: u64,
    },
    /// A pull request's state, branch, mergeability and CI verdict.
    PrStatus {
        #[arg(long)]
        project: String,
        #[arg(long)]
        pr: u64,
    },
    /// Bring the integration branch from GitHub into the project's clone (origin/<branch>).
    Sync {
        #[arg(long)]
        project: String,
    },
    /// Record a red CI run (JSON, or @file); prints whether to fix again or escalate.
    CiFail {
        #[arg(long)]
        project: String,
        #[arg(long)]
        pr: u64,
        #[arg(long)]
        run: String,
    },
}
