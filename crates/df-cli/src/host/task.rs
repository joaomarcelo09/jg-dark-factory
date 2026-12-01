//! The task list's write API (`tasks.json`): create cards, move them, log, assign and comment,
//! and keep the cards in step with the project lifecycle.
//!
//! Every change is a locked read-modify-write of the list, so the host CLI, the hub and the
//! `df-init` path can write at the same time without losing an update.

use std::io;

use chrono::Utc;
use df_core::model::{Board, Project, ProjectState};
use df_core::paths::LabPaths;
use df_core::spec::Spec;
use df_core::tasks::{Task, TaskComment, TaskList, TaskLogEntry, TaskStatus, Waiting};
use serde_json::json;

use crate::TaskCmd;

/// The fields of a new task. `None` means "take it from the project".
pub struct NewTask {
    pub title: String,
    pub description: String,
    pub project: String,
    pub repo: Option<String>,
    pub parent: Option<String>,
    pub queue: bool,
    pub version: Option<usize>,
}

/// Creates a task card on the project's board. The project must exist; `repo` and `version`
/// default to its current ones.
pub fn create(lab: &LabPaths, new: NewTask, actor: &str) -> Result<Task, String> {
    if new.title.trim().is_empty() {
        return Err("a task needs a title".into());
    }
    let board = Board::load(&lab.board()).map_err(|e| e.to_string())?;
    let project = board
        .get(&new.project)
        .cloned()
        .ok_or_else(|| format!("no project {}", new.project))?;
    let task = TaskList::update(&lab.tasks(), |list| {
        if let Some(parent) = &new.parent
            && list.get(parent).is_none()
        {
            return Err(io::Error::other(format!("no parent task {parent}")));
        }
        let now = Utc::now().to_rfc3339();
        let task = build_task(list.next_key(), new, &project, actor, &now);
        list.tasks.push(task.clone());
        Ok(task)
    })
    .map_err(|e| e.to_string())?;
    audit(
        lab,
        actor,
        "task_created",
        json!({"task": task.key, "project": task.project, "title": task.title}),
    );
    Ok(task)
}

/// Moves a task with [`Task::move_to`], so its stage history and log stay consistent. A move to
/// `OnQueue` queues it; any other move takes it out of the queue.
pub fn move_task(
    lab: &LabPaths,
    key: &str,
    status: TaskStatus,
    who: Option<&str>,
    actor: &str,
) -> Result<Task, String> {
    let task = update_task(lab, key, |task, now| {
        task.move_to(status, who.unwrap_or(actor), now);
        task.queue = status == TaskStatus::OnQueue;
        Ok(())
    })?;
    audit(
        lab,
        actor,
        "task_moved",
        json!({"task": key, "status": status}),
    );
    Ok(task)
}

/// Appends one note to the task's log.
pub fn log_note(lab: &LabPaths, key: &str, text: &str, actor: &str) -> Result<Task, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("a log note cannot be empty".into());
    }
    let task = update_task(lab, key, |task, now| {
        task.log.push(TaskLogEntry {
            at: now.to_string(),
            who: actor.to_string(),
            text: text.to_string(),
        });
        Ok(())
    })?;
    audit(lab, actor, "task_log", json!({"task": key, "text": text}));
    Ok(task)
}

/// Sets the task's plan and acceptance criteria; an empty text clears them.
pub fn set_details(lab: &LabPaths, key: &str, details: &str, actor: &str) -> Result<Task, String> {
    let details = details.trim();
    let value = (!details.is_empty()).then(|| details.to_string());
    let task = update_task(lab, key, |task, _| {
        task.details = value;
        Ok(())
    })?;
    audit(lab, actor, "task_details", json!({"task": key}));
    Ok(task)
}

/// Sets the assigned worker and/or agent. A `Some("")` clears that field; `None` leaves it.
pub fn assign(
    lab: &LabPaths,
    key: &str,
    worker: Option<&str>,
    agent: Option<&str>,
    actor: &str,
) -> Result<Task, String> {
    if worker.is_none() && agent.is_none() {
        return Err("pass --worker and/or --agent".into());
    }
    let worker = worker.map(str::to_string);
    let agent = agent.map(str::to_string);
    let task = update_task(lab, key, |task, _| {
        set_optional(&mut task.assigned_worker, worker.as_deref());
        set_optional(&mut task.agent, agent.as_deref());
        Ok(())
    })?;
    audit(
        lab,
        actor,
        "task_assigned",
        json!({"task": key, "worker": task.assigned_worker, "agent": task.agent}),
    );
    Ok(task)
}

/// Records a merged PR on the task once, with a log line.
pub fn add_merged_pr(lab: &LabPaths, key: &str, pr: u64, actor: &str) -> Result<Task, String> {
    let task = update_task(lab, key, |task, now| {
        if !task.merged_prs.contains(&pr) {
            task.merged_prs.push(pr);
            task.log.push(TaskLogEntry {
                at: now.to_string(),
                who: actor.to_string(),
                text: format!("merged PR #{pr}"),
            });
        }
        Ok(())
    })?;
    audit(lab, actor, "task_pr", json!({"task": key, "pr": pr}));
    Ok(task)
}

/// Adds a comment the user or an agent left on the task.
pub fn add_comment(lab: &LabPaths, key: &str, text: &str, actor: &str) -> Result<Task, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("a comment cannot be empty".into());
    }
    let task = update_task(lab, key, |task, now| {
        task.comments.push(TaskComment {
            at: now.to_string(),
            who: actor.to_string(),
            text: text.to_string(),
        });
        Ok(())
    })?;
    audit(
        lab,
        actor,
        "task_comment",
        json!({"task": key, "text": text}),
    );
    Ok(task)
}

pub fn list(lab: &LabPaths) -> Result<TaskList, String> {
    TaskList::load(&lab.tasks()).map_err(|e| e.to_string())
}

/// Creates the task of a spec version. The title is the spec's own title and the description its
/// Goal, so a card appears as soon as a project is queued or gets a new spec version.
pub fn create_for_spec(
    lab: &LabPaths,
    project: &Project,
    text: &str,
    version: usize,
    queue: bool,
    actor: &str,
) -> Result<Task, String> {
    let spec = Spec::parse(text);
    let description = spec
        .section("Goal")
        .map(|s| s.body.trim().to_string())
        .unwrap_or_default();
    let title = spec
        .title
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| project.name.clone());
    create(
        lab,
        NewTask {
            title,
            description,
            project: project.name.clone(),
            repo: Some(project.repo.clone()),
            parent: None,
            queue,
            version: Some(version),
        },
        actor,
    )
}

/// Keeps the project's current spec-version task in step with its board state: queued and
/// in-progress move it, blocked flags it as waiting for the user, delivered and cancelled finish
/// it. A project that predates `tasks.json` gets its task here.
pub fn sync_project_state(
    lab: &LabPaths,
    project: &Project,
    reason: Option<&str>,
    actor: &str,
) -> Result<(), String> {
    let target = match project.state {
        ProjectState::Queued => Some(TaskStatus::OnQueue),
        ProjectState::InProgress => Some(TaskStatus::Working),
        ProjectState::Delivered | ProjectState::Cancelled => Some(TaskStatus::Done),
        ProjectState::Blocked => None,
    };
    TaskList::update(&lab.tasks(), |list| {
        let now = Utc::now().to_rfc3339();
        let task = current_task(list, project, actor, &now);
        task.waiting = (project.state == ProjectState::Blocked).then(|| Waiting {
            reason: reason.unwrap_or_default().to_string(),
            question: None,
        });
        if project.state == ProjectState::Blocked
            && let Some(reason) = reason
        {
            task.log.push(TaskLogEntry {
                at: now.clone(),
                who: actor.to_string(),
                text: format!("blocked: {reason}"),
            });
        }
        if let Some(status) = target {
            if task.status != status {
                task.move_to(status, actor, &now);
            }
            task.queue = status == TaskStatus::OnQueue;
        }
        // After the move, so it is the latest note and the Done column shows the CLOSED pill.
        if project.state == ProjectState::Cancelled {
            task.log.push(TaskLogEntry {
                at: now.clone(),
                who: actor.to_string(),
                text: "cancelled".into(),
            });
        }
        Ok(())
    })
    .map_err(|e| e.to_string())
}

/// Records a merged PR on the project's current spec-version task, creating the task when the
/// project predates `tasks.json`.
pub fn record_merged_pr(lab: &LabPaths, project: &str, pr: u64, actor: &str) -> Result<(), String> {
    let board = Board::load(&lab.board()).map_err(|e| e.to_string())?;
    let project = board
        .get(project)
        .cloned()
        .ok_or_else(|| format!("no project {project}"))?;
    TaskList::update(&lab.tasks(), |list| {
        let now = Utc::now().to_rfc3339();
        let task = current_task(list, &project, actor, &now);
        if !task.merged_prs.contains(&pr) {
            task.merged_prs.push(pr);
            task.log.push(TaskLogEntry {
                at: now.clone(),
                who: actor.to_string(),
                text: format!("merged PR #{pr}"),
            });
        }
        Ok(())
    })
    .map_err(|e| e.to_string())
}

/// Parses a status name for `df task move`, accepting hyphens and the project-state spellings
/// `queued` and `in_progress`.
pub fn parse_status(text: &str) -> Result<TaskStatus, String> {
    let name = text.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    match name.as_str() {
        "backlog" => Ok(TaskStatus::Backlog),
        "on_queue" | "queued" => Ok(TaskStatus::OnQueue),
        "working" | "in_progress" => Ok(TaskStatus::Working),
        "testing" => Ok(TaskStatus::Testing),
        "review" => Ok(TaskStatus::Review),
        "to_commit" => Ok(TaskStatus::ToCommit),
        "to_push" => Ok(TaskStatus::ToPush),
        "to_open_pr" => Ok(TaskStatus::ToOpenPr),
        "to_merge" => Ok(TaskStatus::ToMerge),
        "done" => Ok(TaskStatus::Done),
        _ => Err(format!(
            "unknown status \"{text}\": use backlog, on_queue, working, testing, review, to_commit, to_push, to_open_pr, to_merge or done"
        )),
    }
}

pub fn format_task_row(task: &Task) -> String {
    format!(
        "{:<8} {:<20} v{:<3} {:<11} {}{}",
        task.key,
        task.project,
        task.version,
        task.status.label(),
        task.title,
        task.pill().map(|p| format!(" [{p}]")).unwrap_or_default()
    )
}

pub fn format_task_list(list: &TaskList) -> String {
    list.tasks
        .iter()
        .map(|t| format_task_row(t) + "\n")
        .collect()
}

/// Prints a task the way both the host command and the in-lab command report it: a created
/// task is its new key, any other change is its row.
pub fn print_task(task: &Task, created: bool) {
    if created {
        println!("{}", task.key);
    } else {
        println!("{}", format_task_row(task));
    }
}

/// The host/user side of `df task ...`.
pub fn run(lab: &LabPaths, cmd: TaskCmd) -> Result<(), String> {
    const ACTOR: &str = "user";
    match cmd {
        TaskCmd::Create {
            title,
            description,
            project,
            repo,
            parent,
            queue,
        } => {
            let task = create(
                lab,
                NewTask {
                    title,
                    description,
                    project,
                    repo,
                    parent,
                    queue,
                    version: None,
                },
                ACTOR,
            )?;
            print_task(&task, true);
        }
        TaskCmd::Move { key, status, who } => {
            let status = parse_status(&status)?;
            let task = move_task(lab, &key, status, who.as_deref(), ACTOR)?;
            print_task(&task, false);
        }
        TaskCmd::Log { key, text } => {
            print_task(&log_note(lab, &key, &text.join(" "), ACTOR)?, false)
        }
        TaskCmd::Details { key, text } => {
            print_task(&set_details(lab, &key, &text.join(" "), ACTOR)?, false)
        }
        TaskCmd::Assign { key, worker, agent } => print_task(
            &assign(lab, &key, worker.as_deref(), agent.as_deref(), ACTOR)?,
            false,
        ),
        TaskCmd::Pr { key, pr } => print_task(&add_merged_pr(lab, &key, pr, ACTOR)?, false),
        TaskCmd::Comment { key, text } => {
            print_task(&add_comment(lab, &key, &text.join(" "), ACTOR)?, false)
        }
        TaskCmd::List { json } => {
            let list = list(lab)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&list).unwrap_or_default()
                );
            } else {
                print!("{}", format_task_list(&list));
            }
        }
    }
    Ok(())
}

fn build_task(key: String, new: NewTask, project: &Project, actor: &str, now: &str) -> Task {
    let mut task = Task {
        key,
        title: new.title.trim().to_string(),
        description: new.description,
        parent: new.parent,
        project: new.project,
        repo: new.repo.unwrap_or_else(|| project.repo.clone()),
        version: new
            .version
            .unwrap_or_else(|| project.current_spec_version()),
        ..Task::default()
    };
    task.stage_entered_at = Some(now.to_string());
    task.log.push(TaskLogEntry {
        at: now.to_string(),
        who: actor.to_string(),
        text: "created".into(),
    });
    if new.queue {
        task.move_to(TaskStatus::OnQueue, actor, now);
        task.queue = true;
    }
    task
}

/// The task of the project's current spec version, created as Backlog when missing (a project
/// from before `tasks.json`).
fn current_task<'a>(
    list: &'a mut TaskList,
    project: &Project,
    actor: &str,
    now: &str,
) -> &'a mut Task {
    let version = project.current_spec_version();
    let index = match list
        .tasks
        .iter()
        .position(|t| t.project == project.name && t.version == version)
    {
        Some(i) => i,
        None => {
            let key = list.next_key();
            let task = build_task(
                key,
                NewTask {
                    title: project.name.clone(),
                    description: String::new(),
                    project: project.name.clone(),
                    repo: Some(project.repo.clone()),
                    parent: None,
                    queue: false,
                    version: Some(version),
                },
                project,
                actor,
                now,
            );
            list.tasks.push(task);
            list.tasks.len() - 1
        }
    };
    &mut list.tasks[index]
}

fn update_task(
    lab: &LabPaths,
    key: &str,
    change: impl FnOnce(&mut Task, &str) -> io::Result<()>,
) -> Result<Task, String> {
    TaskList::update(&lab.tasks(), |list| {
        let task = list
            .get_mut(key)
            .ok_or_else(|| io::Error::other(format!("no task {key}")))?;
        let now = Utc::now().to_rfc3339();
        change(task, &now)?;
        Ok(task.clone())
    })
    .map_err(|e| e.to_string())
}

fn set_optional(field: &mut Option<String>, value: Option<&str>) {
    if let Some(value) = value {
        *field = (!value.trim().is_empty()).then(|| value.to_string());
    }
}

fn audit(lab: &LabPaths, actor: &str, action: &str, detail: serde_json::Value) {
    let _ = df_core::audit::AuditLog::new(lab.audit()).append(actor, action, detail);
}
