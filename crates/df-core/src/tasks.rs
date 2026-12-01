//! The lab's task list (`tasks.json`): the Kanban Board's cards.
//!
//! A task is modeled on the jg-team-dev Board task: a short key, the user's description, the
//! Coordinator's plan, a status with stage history, queue and waiting flags, verification
//! results, worktree, merged PRs, log and comments. A project is only the grouping chip; one
//! project may have many tasks in different columns.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::fsutil;

/// Prefix of every task key (`DF-12`).
pub const TASK_KEY_PREFIX: &str = "DF-";

/// The short key of task number `n`: `DF-<n>`.
pub fn task_key(number: u64) -> String {
    format!("{TASK_KEY_PREFIX}{number}")
}

/// The number in a task key, case-insensitive: `df-12` → 12.
pub fn parse_task_key(key: &str) -> Option<u64> {
    let key = key.trim();
    let prefix = key.get(..TASK_KEY_PREFIX.len())?;
    if !prefix.eq_ignore_ascii_case(TASK_KEY_PREFIX) {
        return None;
    }
    key[TASK_KEY_PREFIX.len()..].parse().ok().filter(|n| *n > 0)
}

/// The next free key: `DF-1` for an empty list, `DF-13` after the highest key `DF-12`.
pub fn next_task_key(tasks: &[Task]) -> String {
    let highest = tasks
        .iter()
        .filter_map(|t| parse_task_key(&t.key))
        .max()
        .unwrap_or(0);
    task_key(highest + 1)
}

/// A Board column. `ALL` is the column order, left to right.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskColumn {
    Backlog,
    InProgress,
    Review,
    Done,
}

impl TaskColumn {
    pub const ALL: [TaskColumn; 4] = [
        TaskColumn::Backlog,
        TaskColumn::InProgress,
        TaskColumn::Review,
        TaskColumn::Done,
    ];

    /// Column header text.
    pub fn label(self) -> &'static str {
        match self {
            TaskColumn::Backlog => "Backlog / Queued",
            TaskColumn::InProgress => "In Progress",
            TaskColumn::Review => "In Review / Verification",
            TaskColumn::Done => "Done / Merged",
        }
    }
}

/// A task's own status. Several statuses share a Kanban column; the stage history keeps the
/// exact step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Backlog,
    OnQueue,
    Working,
    Testing,
    Review,
    ToCommit,
    ToPush,
    ToOpenPr,
    ToMerge,
    Done,
}

impl TaskStatus {
    /// Every status in work order, `Backlog` first.
    pub const ALL: [TaskStatus; 10] = [
        TaskStatus::Backlog,
        TaskStatus::OnQueue,
        TaskStatus::Working,
        TaskStatus::Testing,
        TaskStatus::Review,
        TaskStatus::ToCommit,
        TaskStatus::ToPush,
        TaskStatus::ToOpenPr,
        TaskStatus::ToMerge,
        TaskStatus::Done,
    ];

    /// Human label, used in the log and in the stage-history view.
    pub fn label(self) -> &'static str {
        match self {
            TaskStatus::Backlog => "Backlog",
            TaskStatus::OnQueue => "On Queue",
            TaskStatus::Working => "Working",
            TaskStatus::Testing => "Testing",
            TaskStatus::Review => "Review",
            TaskStatus::ToCommit => "To commit",
            TaskStatus::ToPush => "To push",
            TaskStatus::ToOpenPr => "To open PR",
            TaskStatus::ToMerge => "To merge",
            TaskStatus::Done => "Done",
        }
    }

    /// The four git steps that wait for the user's OK inside the Done column.
    pub fn is_git_stage(self) -> bool {
        matches!(
            self,
            TaskStatus::ToCommit | TaskStatus::ToPush | TaskStatus::ToOpenPr | TaskStatus::ToMerge
        )
    }

    /// The pill shown on the card. Only statuses whose pill adds information to their column
    /// have one; the pill never repeats the column name.
    pub fn pill(self) -> Option<&'static str> {
        match self {
            TaskStatus::OnQueue => Some("QUEUED"),
            TaskStatus::ToCommit => Some("TO COMMIT"),
            TaskStatus::ToPush => Some("TO PUSH"),
            TaskStatus::ToOpenPr => Some("TO OPEN PR"),
            TaskStatus::ToMerge => Some("TO MERGE"),
            _ => None,
        }
    }
}

/// One card on the Board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Task {
    /// Short key, `DF-<number>`.
    pub key: String,
    pub title: String,
    /// The user's text; agents never edit it.
    #[serde(default)]
    pub description: String,
    /// Plan, files and acceptance criteria written by the Coordinator (markdown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    /// Key of the task this one is a subtask or a follow-up of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// The project chip this task belongs to.
    #[serde(default)]
    pub project: String,
    /// `owner/repo` on GitHub.
    #[serde(default)]
    pub repo: String,
    /// Whole spec/revision number, shown as `vN`.
    #[serde(default)]
    pub version: usize,
    #[serde(default)]
    pub status: TaskStatus,
    /// Queued for a worker but not started yet.
    #[serde(default)]
    pub queue: bool,
    /// Waiting for the user's answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Waiting>,
    /// The test of the current pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_result: Option<TestResult>,
    /// The review of the current pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_result: Option<ReviewResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// PRs merged for this task; a PR merged once counts once in the lab total.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub merged_prs: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_worker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// When the task entered its current status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_entered_at: Option<String>,
    /// When the task reached Done; cleared when it is reopened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log: Vec<TaskLogEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<TaskComment>,
    /// Every status the task went through, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<StageChange>,
}

impl Task {
    /// The Kanban column this task is in. `OnQueue` is a pill inside Backlog; the git statuses
    /// are pills inside Done.
    pub fn column(&self) -> TaskColumn {
        match self.status {
            TaskStatus::Backlog | TaskStatus::OnQueue => TaskColumn::Backlog,
            TaskStatus::Working => TaskColumn::InProgress,
            TaskStatus::Testing | TaskStatus::Review => TaskColumn::Review,
            TaskStatus::ToCommit
            | TaskStatus::ToPush
            | TaskStatus::ToOpenPr
            | TaskStatus::ToMerge
            | TaskStatus::Done => TaskColumn::Done,
        }
    }

    /// The card's pill, if its status has one.
    pub fn pill(&self) -> Option<&'static str> {
        self.status.pill()
    }

    /// Moves the task to `status`: appends a stage-history entry and a log entry, and updates
    /// the stage and finish times. A task moved out of Done is no longer finished.
    pub fn move_to(&mut self, status: TaskStatus, who: &str, now: &str) {
        self.status = status;
        self.stage_entered_at = Some(now.to_string());
        self.finished_at = (status == TaskStatus::Done).then(|| now.to_string());
        self.history.push(StageChange {
            status,
            worker: non_empty(who),
            at: now.to_string(),
        });
        self.log.push(TaskLogEntry {
            at: now.to_string(),
            who: who.to_string(),
            text: format!("moved to {}", status.label()),
        });
    }
}

fn non_empty(value: &str) -> Option<String> {
    (!value.trim().is_empty()).then(|| value.to_string())
}

/// The *waiting for you* flag: why the task is blocked and the question it waits on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub reason: String,
    /// The question asked, or its id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestStatus {
    Pass,
    Fail,
}

/// The result of a test pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestResult {
    pub status: TestStatus,
    /// The worker that ran the tests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<String>,
    pub at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    Approved,
    Changes,
}

/// The result of a review pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewResult {
    pub decision: ReviewDecision,
    /// The worker that reviewed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<Finding>,
    pub at: String,
}

/// One review finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    #[serde(default)]
    pub critical: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub location: String,
    pub problem: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub required_action: String,
}

/// One line of a task's log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskLogEntry {
    pub at: String,
    pub who: String,
    pub text: String,
}

/// A comment the user or an agent left on a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskComment {
    pub at: String,
    pub who: String,
    pub text: String,
}

/// One stage change: where the task went, who moved it and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageChange {
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
    pub at: String,
}

/// Every task of a lab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct TaskList {
    #[serde(default)]
    pub tasks: Vec<Task>,
}

impl TaskList {
    pub fn load(path: &Path) -> std::io::Result<TaskList> {
        match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b).map_err(std::io::Error::other),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(TaskList::default()),
            Err(e) => Err(e),
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        fsutil::write_json_atomic(path, self, 0o644)
    }

    pub fn get(&self, key: &str) -> Option<&Task> {
        self.tasks.iter().find(|t| t.key == key)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Task> {
        self.tasks.iter_mut().find(|t| t.key == key)
    }

    /// The next free key in this list.
    pub fn next_key(&self) -> String {
        next_task_key(&self.tasks)
    }

    /// Takes the list's exclusive write lock (`tasks.lock` beside the file). Released when the
    /// guard drops.
    pub fn lock(path: &Path) -> io::Result<TaskListLock> {
        use std::os::unix::fs::OpenOptionsExt;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o644)
            .open(path.with_extension("lock"))?;
        // SAFETY: flock on a valid fd; the kernel releases it when the file drops. Writers in
        // other processes (the host CLI, the hub, df-init) take the same lock.
        if unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&file), libc::LOCK_EX) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(TaskListLock { _file: file })
    }

    /// Read-modify-write under the list's write lock: `f` sees the current file, and its change
    /// is saved only when it returns `Ok`. Two writers therefore never erase each other's update
    /// with a stale copy.
    pub fn update<R>(path: &Path, f: impl FnOnce(&mut TaskList) -> io::Result<R>) -> io::Result<R> {
        let _lock = TaskList::lock(path)?;
        let mut list = TaskList::load(path)?;
        let result = f(&mut list)?;
        list.save(path)?;
        Ok(result)
    }
}

/// An exclusive lock on a task list, held across a writer's load, change and save.
pub struct TaskListLock {
    _file: fs::File,
}

/// The number of distinct PRs across `tasks`: a PR merged by two tasks counts once.
pub fn total_merged_prs(tasks: &[Task]) -> usize {
    tasks
        .iter()
        .flat_map(|t| t.merged_prs.iter().copied())
        .collect::<BTreeSet<u64>>()
        .len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(key: &str) -> Task {
        Task {
            key: key.into(),
            title: format!("Task {key}"),
            description: "the user's text".into(),
            details: None,
            parent: None,
            project: "widgets".into(),
            repo: "acme/widgets".into(),
            version: 2,
            status: TaskStatus::Backlog,
            queue: false,
            waiting: None,
            test_result: None,
            review_result: None,
            worktree: None,
            merged_prs: Vec::new(),
            assigned_worker: None,
            agent: None,
            stage_entered_at: None,
            finished_at: None,
            log: Vec::new(),
            comments: Vec::new(),
            history: Vec::new(),
        }
    }

    #[test]
    fn task_list_round_trips() {
        let mut t = task("DF-12");
        t.details = Some("Plan and acceptance".into());
        t.waiting = Some(Waiting {
            reason: "which color?".into(),
            question: Some("q-1".into()),
        });
        t.test_result = Some(TestResult {
            status: TestStatus::Fail,
            worker: Some("coder-1".into()),
            summary: "one failure".into(),
            failures: vec!["column count".into()],
            at: "2026-01-02T00:00:00Z".into(),
        });
        t.review_result = Some(ReviewResult {
            decision: ReviewDecision::Changes,
            worker: Some("reviewer-1".into()),
            findings: vec![Finding {
                critical: true,
                location: "src/board.rs".into(),
                problem: "counts differ".into(),
                required_action: "share the selector".into(),
            }],
            at: "2026-01-02T00:10:00Z".into(),
        });
        t.merged_prs = vec![7, 9];
        t.comments = vec![TaskComment {
            at: "2026-01-02T00:20:00Z".into(),
            who: "user".into(),
            text: "looks good".into(),
        }];
        t.move_to(TaskStatus::Done, "coder-1", "2026-01-02T00:30:00Z");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks.json");
        let list = TaskList { tasks: vec![t] };
        list.save(&path).unwrap();
        assert_eq!(TaskList::load(&path).unwrap(), list);
    }

    #[test]
    fn load_tolerates_missing_optional_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks.json");
        std::fs::write(
            &path,
            r#"{"tasks":[{"key":"DF-1","title":"Old task","project":"widgets","repo":"acme/widgets"}]}"#,
        )
        .unwrap();

        let list = TaskList::load(&path).unwrap();
        let t = &list.tasks[0];
        assert_eq!(t.status, TaskStatus::Backlog);
        assert_eq!(t.description, "");
        assert_eq!(t.version, 0);
        assert!(!t.queue);
        assert!(t.details.is_none() && t.parent.is_none() && t.waiting.is_none());
        assert!(t.merged_prs.is_empty() && t.log.is_empty() && t.history.is_empty());

        let missing = TaskList::load(&dir.path().join("absent.json")).unwrap();
        assert!(missing.tasks.is_empty());
    }

    #[test]
    fn keys_are_generated_after_the_highest_number() {
        assert_eq!(next_task_key(&[]), "DF-1");
        assert_eq!(task_key(12), "DF-12");
        assert_eq!(parse_task_key(" df-12 "), Some(12));
        assert_eq!(parse_task_key("DF-0"), None);
        assert_eq!(parse_task_key("ABC-1"), None);

        let tasks = [task("DF-2"), task("df-9"), task("X-100")];
        assert_eq!(next_task_key(&tasks), "DF-10");
        assert_eq!(
            TaskList {
                tasks: tasks.to_vec()
            }
            .next_key(),
            "DF-10"
        );
    }

    #[test]
    fn columns_group_statuses_and_keep_the_git_step_as_a_pill() {
        let cases = [
            (TaskStatus::Backlog, TaskColumn::Backlog),
            (TaskStatus::OnQueue, TaskColumn::Backlog),
            (TaskStatus::Working, TaskColumn::InProgress),
            (TaskStatus::Testing, TaskColumn::Review),
            (TaskStatus::Review, TaskColumn::Review),
            (TaskStatus::ToCommit, TaskColumn::Done),
            (TaskStatus::ToPush, TaskColumn::Done),
            (TaskStatus::ToOpenPr, TaskColumn::Done),
            (TaskStatus::ToMerge, TaskColumn::Done),
            (TaskStatus::Done, TaskColumn::Done),
        ];
        for (status, column) in cases {
            let mut t = task("DF-1");
            t.status = status;
            assert_eq!(t.column(), column, "{status:?}");
        }

        assert_eq!(TaskStatus::OnQueue.pill(), Some("QUEUED"));
        assert_eq!(TaskStatus::ToCommit.pill(), Some("TO COMMIT"));
        assert_eq!(TaskStatus::ToPush.pill(), Some("TO PUSH"));
        assert_eq!(TaskStatus::ToOpenPr.pill(), Some("TO OPEN PR"));
        assert_eq!(TaskStatus::ToMerge.pill(), Some("TO MERGE"));
        assert_eq!(TaskStatus::Backlog.pill(), None);
        assert_eq!(TaskStatus::Done.pill(), None);
    }

    #[test]
    fn moving_appends_history_and_log_and_tracks_finish_time() {
        let mut t = task("DF-1");
        t.move_to(TaskStatus::Working, "coder-1", "2026-01-01T00:00:00Z");
        t.move_to(TaskStatus::Done, "coder-1", "2026-01-01T01:00:00Z");

        assert_eq!(t.status, TaskStatus::Done);
        assert_eq!(t.stage_entered_at.as_deref(), Some("2026-01-01T01:00:00Z"));
        assert_eq!(t.finished_at.as_deref(), Some("2026-01-01T01:00:00Z"));
        assert_eq!(t.history.len(), 2);
        assert_eq!(t.history[1].status, TaskStatus::Done);
        assert_eq!(t.history[1].worker.as_deref(), Some("coder-1"));
        assert_eq!(t.history[1].at, "2026-01-01T01:00:00Z");
        assert_eq!(t.log.len(), 2);
        assert_eq!(t.log[1].who, "coder-1");
        assert_eq!(t.log[1].text, "moved to Done");

        t.move_to(TaskStatus::Working, "", "2026-01-01T02:00:00Z");
        assert!(t.finished_at.is_none());
        assert!(t.history[2].worker.is_none());
    }

    #[test]
    fn merged_prs_count_once_across_tasks() {
        let mut a = task("DF-1");
        a.merged_prs = vec![1, 2, 3];
        let mut b = task("DF-2");
        b.merged_prs = vec![2, 4];
        let c = task("DF-3");

        assert_eq!(total_merged_prs(&[a, b, c]), 4);
        assert_eq!(total_merged_prs(&[]), 0);
    }

    #[test]
    fn concurrent_read_modify_writes_keep_every_update() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tasks.json");
        let mut handles = Vec::new();
        for writer in 0..8 {
            let path = path.clone();
            handles.push(std::thread::spawn(move || {
                for n in 0..20 {
                    TaskList::update(&path, |list| {
                        let key = format!("DF-{writer}{n}");
                        list.tasks.push(task(&key));
                        Ok(())
                    })
                    .unwrap();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(TaskList::load(&path).unwrap().tasks.len(), 160);
    }
}
