//! The task write path: the CLI/host API, the project lifecycle mapping, concurrent writers and
//! the role check inside the lab.

mod common;

use std::path::Path;
use std::process::{Command, Stdio};

use common::Lab;
use df_cli::host::project::{add, add_version, set_state};
use df_cli::host::task::{self, NewTask};
use df_core::model::{Board, Project, ProjectState, SpecVersion};
use df_core::paths::{LabPaths, StatePaths};
use df_core::status::AgentState;
use df_core::tasks::{TaskList, TaskStatus};
use df_hub::proto::HubRequest;

fn lab(root: &Path) -> LabPaths {
    let dir = root.join("lab");
    std::fs::create_dir_all(&dir).unwrap();
    LabPaths {
        dir,
        name: "t".into(),
    }
}

fn project(name: &str) -> Project {
    Project {
        name: name.into(),
        repo: format!("acme/{name}"),
        spec_sha256: "x".into(),
        specs: vec![SpecVersion {
            version: 1,
            sha256: "x".into(),
            created: "2026-01-01T00:00:00Z".into(),
        }],
        state: ProjectState::Queued,
        blocked_reason: None,
        coordinator: None,
        queued: "2026-01-01T00:00:00Z".into(),
        delivered: None,
        merged_prs: Vec::new(),
    }
}

fn seeded_lab(root: &Path) -> LabPaths {
    let lab = lab(root);
    let mut board = Board::default();
    board.projects.push(project("widgets"));
    board.save(&lab.board()).unwrap();
    lab
}

fn new_task(project: &str, title: &str) -> NewTask {
    NewTask {
        title: title.into(),
        description: String::new(),
        project: project.into(),
        repo: None,
        parent: None,
        queue: false,
        version: None,
    }
}

#[test]
fn task_api_creates_moves_and_updates() {
    let tmp = tempfile::tempdir().unwrap();
    let lab = seeded_lab(tmp.path());

    let first = task::create(
        &lab,
        NewTask {
            description: "The user's words".into(),
            queue: true,
            ..new_task("widgets", "Ship the widget")
        },
        "user",
    )
    .unwrap();
    assert_eq!(first.key, "DF-1");
    assert_eq!(first.status, TaskStatus::OnQueue);
    assert!(first.queue);
    assert_eq!(first.version, 1);
    assert_eq!(first.repo, "acme/widgets");
    assert_eq!(first.description, "The user's words");
    assert_eq!(first.log[0].text, "created");
    assert_eq!(first.log[1].text, "moved to On Queue");
    assert!(first.stage_entered_at.is_some());

    let second = task::create(
        &lab,
        NewTask {
            parent: Some(first.key.clone()),
            ..new_task("widgets", "A follow-up")
        },
        "user",
    )
    .unwrap();
    assert_eq!(second.key, "DF-2");
    assert_eq!(second.status, TaskStatus::Backlog);
    assert_eq!(second.parent.as_deref(), Some("DF-1"));

    let moved = task::move_task(
        &lab,
        "DF-1",
        TaskStatus::Working,
        Some("coder-1"),
        "coordinator-widgets",
    )
    .unwrap();
    assert_eq!(moved.status, TaskStatus::Working);
    assert!(!moved.queue);
    let last = moved.history.last().unwrap();
    assert_eq!(last.status, TaskStatus::Working);
    assert_eq!(last.worker.as_deref(), Some("coder-1"));
    assert_eq!(moved.log.last().unwrap().text, "moved to Working");

    let logged = task::log_note(&lab, "DF-1", "reading the parser", "coder-1").unwrap();
    assert_eq!(logged.log.last().unwrap().text, "reading the parser");
    assert_eq!(logged.log.last().unwrap().who, "coder-1");

    let detailed = task::set_details(&lab, "DF-1", "plan and acceptance", "user").unwrap();
    assert_eq!(detailed.details.as_deref(), Some("plan and acceptance"));
    let cleared = task::set_details(&lab, "DF-1", "", "user").unwrap();
    assert!(cleared.details.is_none());

    let assigned = task::assign(
        &lab,
        "DF-1",
        Some("coder-1"),
        Some("coordinator-widgets"),
        "coordinator-widgets",
    )
    .unwrap();
    assert_eq!(assigned.assigned_worker.as_deref(), Some("coder-1"));
    assert_eq!(assigned.agent.as_deref(), Some("coordinator-widgets"));
    let cleared = task::assign(&lab, "DF-1", Some(""), None, "user").unwrap();
    assert!(cleared.assigned_worker.is_none());

    let with_pr = task::add_merged_pr(&lab, "DF-1", 7, "broker").unwrap();
    let again = task::add_merged_pr(&lab, "DF-1", 7, "broker").unwrap();
    assert_eq!(with_pr.merged_prs, vec![7]);
    assert_eq!(again.merged_prs, vec![7]);
    assert_eq!(again.log.last().unwrap().text, "merged PR #7");

    let commented = task::add_comment(&lab, "DF-1", "looks good", "user").unwrap();
    assert_eq!(commented.comments.last().unwrap().text, "looks good");
    assert_eq!(commented.comments.last().unwrap().who, "user");

    let list = task::list(&lab).unwrap();
    assert_eq!(list.tasks.len(), 2);
    let row = task::format_task_row(&list.tasks[0]);
    assert!(
        row.contains("DF-1") && row.contains("Ship the widget"),
        "{row}"
    );
    assert!(task::format_task_list(&list).contains("A follow-up"));

    assert!(task::create(&lab, new_task("widgets", "  "), "user").is_err());
    assert!(task::create(&lab, new_task("ghost", "x"), "user").is_err());
    assert!(
        task::create(
            &lab,
            NewTask {
                parent: Some("DF-99".into()),
                ..new_task("widgets", "orphan")
            },
            "user"
        )
        .is_err()
    );
    assert!(task::move_task(&lab, "DF-99", TaskStatus::Working, None, "user").is_err());
    assert!(task::log_note(&lab, "DF-1", " ", "user").is_err());
    assert!(task::add_comment(&lab, "DF-1", "", "user").is_err());
    assert!(task::assign(&lab, "DF-1", None, None, "user").is_err());
    assert_eq!(
        task::parse_status("in-progress").unwrap(),
        TaskStatus::Working
    );
    assert_eq!(task::parse_status("queued").unwrap(), TaskStatus::OnQueue);
    assert!(task::parse_status("shipped").is_err());
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@localhost"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
}

fn fake_remote(root: &Path) -> String {
    let dir = root.join("remote");
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "--quiet"]);
    std::fs::write(dir.join("README.md"), "hi\n").unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "--quiet", "-m", "init"]);
    dir.to_string_lossy().into_owned()
}

fn spec_text(title: &str, goal: &str) -> String {
    format!(
        "# {title}\n\n## Goal\n{goal}\n\n## Scope\n- Do it.\n\n## Out of scope\nNothing else.\n\n## Acceptance criteria\n- It works: `cargo test`\n\n## Constraints\n- None.\n"
    )
}

#[test]
fn project_lifecycle_creates_and_moves_the_task() {
    let tmp = tempfile::tempdir().unwrap();
    let lab = lab(tmp.path());
    std::fs::create_dir_all(lab.specs()).unwrap();
    let remote = fake_remote(tmp.path());
    let first = tmp.path().join("first.md");
    std::fs::write(&first, spec_text("Widgets", "Ship the widget.")).unwrap();

    add(&lab, "widgets", "acme/widgets", &first, Some(&remote)).unwrap();
    let tasks = TaskList::load(&lab.tasks()).unwrap();
    assert_eq!(tasks.tasks.len(), 1);
    let task = &tasks.tasks[0];
    assert_eq!(task.key, "DF-1");
    assert_eq!(task.project, "widgets");
    assert_eq!(task.repo, "acme/widgets");
    assert_eq!(task.title, "Widgets");
    assert_eq!(task.description, "Ship the widget.");
    assert_eq!(task.version, 1);
    assert_eq!(task.status, TaskStatus::OnQueue);
    assert!(task.queue);

    set_state(
        &lab,
        "widgets",
        ProjectState::InProgress,
        None,
        "coordinator-widgets",
    )
    .unwrap();
    let task = TaskList::load(&lab.tasks()).unwrap().tasks[0].clone();
    assert_eq!(task.status, TaskStatus::Working);
    assert!(!task.queue);

    set_state(
        &lab,
        "widgets",
        ProjectState::Blocked,
        Some("CI problem survived three attempts".into()),
        "coordinator-widgets",
    )
    .unwrap();
    let task = TaskList::load(&lab.tasks()).unwrap().tasks[0].clone();
    assert_eq!(task.status, TaskStatus::Working);
    let waiting = task.waiting.as_ref().unwrap();
    assert_eq!(waiting.reason, "CI problem survived three attempts");
    assert_eq!(
        task.log.last().unwrap().text,
        "blocked: CI problem survived three attempts"
    );

    set_state(
        &lab,
        "widgets",
        ProjectState::InProgress,
        None,
        "coordinator-widgets",
    )
    .unwrap();
    let task = TaskList::load(&lab.tasks()).unwrap().tasks[0].clone();
    assert!(task.waiting.is_none());

    let second = lab.specs().join("second.md");
    std::fs::write(&second, spec_text("Widgets v2", "Ship version two.")).unwrap();
    add_version(&lab, "widgets", &second).unwrap();
    let tasks = TaskList::load(&lab.tasks()).unwrap();
    assert_eq!(tasks.tasks.len(), 2);
    assert_eq!(tasks.tasks[1].version, 2);
    assert_eq!(tasks.tasks[1].title, "Widgets v2");
    assert_eq!(tasks.tasks[1].status, TaskStatus::OnQueue);

    set_state(
        &lab,
        "widgets",
        ProjectState::Delivered,
        None,
        "coordinator-widgets",
    )
    .unwrap();
    let tasks = TaskList::load(&lab.tasks()).unwrap();
    // The current spec version's card is the delivered one; the old version keeps its stage.
    assert_eq!(tasks.tasks[1].status, TaskStatus::Done);
    assert!(tasks.tasks[1].finished_at.is_some());
    assert_eq!(tasks.tasks[0].status, TaskStatus::Working);

    task::record_merged_pr(&lab, "widgets", 42, "broker").unwrap();
    let tasks = TaskList::load(&lab.tasks()).unwrap();
    assert_eq!(tasks.tasks[1].merged_prs, vec![42]);
    assert_eq!(tasks.tasks[1].log.last().unwrap().text, "merged PR #42");
    assert!(tasks.tasks[0].merged_prs.is_empty());
}

#[test]
fn a_cancelled_project_moves_its_task_to_done_then_closes_it() {
    let tmp = tempfile::tempdir().unwrap();
    let lab = seeded_lab(tmp.path());
    task::create(&lab, new_task("widgets", "Widgets"), "user").unwrap();

    set_state(
        &lab,
        "widgets",
        ProjectState::InProgress,
        None,
        "coordinator-widgets",
    )
    .unwrap();
    set_state(
        &lab,
        "widgets",
        ProjectState::Cancelled,
        Some("the user dropped it".into()),
        "coordinator-widgets",
    )
    .unwrap();

    let task = TaskList::load(&lab.tasks()).unwrap().tasks[0].clone();
    assert_eq!(task.status, TaskStatus::Done);
    assert!(task.finished_at.is_some());
    assert!(!task.queue);
    assert!(task.waiting.is_none());
    assert_eq!(task.history.last().unwrap().status, TaskStatus::Done);
    let notes: Vec<&str> = task.log.iter().map(|entry| entry.text.as_str()).collect();
    assert_eq!(&notes[notes.len() - 2..], ["moved to Done", "cancelled"]);
}

#[test]
fn hub_task_requests_write_the_lab_list() {
    let tmp = tempfile::tempdir().unwrap();
    let state = StatePaths::new(tmp.path().join("state"));
    std::fs::create_dir_all(&state.root).unwrap();
    let lab = state.lab("t-hub-tasks");
    std::fs::create_dir_all(&lab.dir).unwrap();
    let mut board = Board::default();
    board.projects.push(project("widgets"));
    board.save(&lab.board()).unwrap();

    let hub = df_cli::host::hub::Hub::new(state, lab.clone());
    let reply = hub.handle(HubRequest::TaskCreate {
        actor: "orchestrator".into(),
        title: "Hub card".into(),
        description: "from inside".into(),
        project: "widgets".into(),
        repo: None,
        parent: None,
        queue: true,
    });
    assert!(reply.ok, "{:?}", reply.error);
    let reply = hub.handle(HubRequest::TaskMove {
        actor: "coordinator-widgets".into(),
        key: "DF-1".into(),
        status: TaskStatus::Working,
        who: Some("coder-1".into()),
    });
    assert!(reply.ok, "{:?}", reply.error);
    let reply = hub.handle(HubRequest::TaskList);
    assert!(reply.ok, "{:?}", reply.error);
    let list: TaskList = serde_json::from_value(reply.data).unwrap();
    assert_eq!(list.tasks.len(), 1);
    assert_eq!(list.tasks[0].status, TaskStatus::Working);
    assert_eq!(
        list.tasks[0].history.last().unwrap().worker.as_deref(),
        Some("coder-1")
    );
}

#[test]
fn workers_cannot_write_tasks() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = df_init::InitPaths {
        lab: tmp.path().join("lab"),
        hub_socket: tmp.path().join("no-hub.sock"),
        harness_dir: tmp.path().join("harness"),
        login_dir: tmp.path().join("login"),
        profile_dir: tmp.path().join("profile"),
    };
    let sup = df_init::Supervisor::new(paths);
    let create = df_init::proto::InitRequest::TaskCreate {
        title: "x".into(),
        description: String::new(),
        project: "widgets".into(),
        repo: None,
        parent: None,
        queue: false,
    };
    for caller in ["coder-1", "coordinator-ghost"] {
        let reply = df_init::server::handle(&sup, caller, create.clone());
        assert!(!reply.ok);
        let err = reply.error.unwrap_or_default();
        assert!(err.contains("cannot write tasks"), "{caller}: {err}");
    }

    let mv = df_init::proto::InitRequest::TaskMove {
        key: "DF-1".into(),
        status: TaskStatus::Working,
        who: None,
    };
    let reply = df_init::server::handle(&sup, "coder-1", mv);
    assert!(!reply.ok);
    assert!(
        reply
            .error
            .unwrap_or_default()
            .contains("cannot write tasks")
    );

    // Reading is open to every agent: the role check lets the list request through to the hub.
    let reply = df_init::server::handle(&sup, "coder-1", df_init::proto::InitRequest::TaskList);
    assert!(!reply.ok);
    assert!(
        reply
            .error
            .unwrap_or_default()
            .contains("host is unreachable")
    );
}

#[test]
fn concurrent_cli_writers_keep_every_note() {
    let tmp = tempfile::tempdir().unwrap();
    let state = StatePaths::new(tmp.path().join("state"));
    let lab = state.lab("t-concurrent");
    std::fs::create_dir_all(&lab.dir).unwrap();
    let mut board = Board::default();
    board.projects.push(project("widgets"));
    board.save(&lab.board()).unwrap();
    let first = task::create(&lab, new_task("widgets", "Shared card"), "user").unwrap();

    let bin = env!("CARGO_BIN_EXE_dark-factory");
    let mut children = Vec::new();
    for writer in 0..6 {
        for n in 0..4 {
            let mut cmd = Command::new(bin);
            cmd.args([
                "--state-dir",
                state.root.to_str().unwrap(),
                "--lab",
                "t-concurrent",
                "task",
                "log",
                &first.key,
                &format!("note-{writer}-{n}"),
            ])
            .env_remove("DF_INIT_SOCKET")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
            children.push(cmd.spawn().unwrap());
        }
    }
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }

    let list = TaskList::load(&lab.tasks()).unwrap();
    let notes = list.tasks[0]
        .log
        .iter()
        .filter(|e| e.text.starts_with("note-"))
        .count();
    assert_eq!(notes, 24, "a concurrent writer lost an update");
}

#[test]
fn coordinators_write_only_their_own_projects_tasks() {
    let lab = Lab::new("task_roles");
    let mut board = Board::default();
    for name in ["toy", "other"] {
        board.projects.push(Project {
            state: ProjectState::InProgress,
            ..project(name)
        });
    }
    board.save(&lab.paths.board()).unwrap();
    lab.start();
    lab.ok(&[
        "team",
        "start",
        "--role",
        "coordinator",
        "--project",
        "toy",
        "--brief",
        "Lead toy.",
    ]);
    lab.wait_agent("coordinator-toy", |s| s == AgentState::Idle, 20);

    let create = |project: &str, title: &str| {
        let (out, err, code) = lab.inside(
            "orchestrator",
            &format!("dark-factory task create --title {title} --project {project}"),
        );
        assert_eq!(code, Some(0), "{err}");
        out.trim().to_string()
    };
    let toy = create("toy", "toy-work");
    let other = create("other", "other-work");

    // A Coordinator moves and comments on its own project's card.
    let (_, err, code) = lab.inside(
        "coordinator-toy",
        &format!("dark-factory task move {toy} working"),
    );
    assert_eq!(code, Some(0), "{err}");
    let (out, err, code) = lab.inside(
        "coordinator-toy",
        &format!("dark-factory task log {toy} started"),
    );
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains(&toy), "{out}");

    // It cannot touch the other project's card, nor create one for it.
    let (_, err, code) = lab.inside(
        "coordinator-toy",
        &format!("dark-factory task move {other} working"),
    );
    assert_ne!(code, Some(0));
    assert!(err.contains("cannot write tasks of project other"), "{err}");
    let (_, err, code) = lab.inside(
        "coordinator-toy",
        "dark-factory task create --title x --project other",
    );
    assert_ne!(code, Some(0));
    assert!(err.contains("cannot write tasks of project other"), "{err}");

    // A worker has no task write access at all, but reads the list like the board.
    let (_, err, code) = lab.inside("coder-1", &format!("dark-factory task move {toy} done"));
    assert_ne!(code, Some(0));
    assert!(err.contains("cannot write tasks"), "{err}");
    let (out, err, code) = lab.inside("coder-1", "dark-factory task list");
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains(&toy) && out.contains(&other), "{out}");

    let tasks = TaskList::load(&lab.paths.tasks()).unwrap();
    assert_eq!(tasks.get(&toy).unwrap().status, TaskStatus::Working);
    assert_eq!(tasks.get(&toy).unwrap().log.last().unwrap().text, "started");
    assert_eq!(tasks.get(&other).unwrap().status, TaskStatus::Backlog);
    assert!(
        tasks
            .get(&other)
            .unwrap()
            .log
            .iter()
            .all(|e| e.text != "started")
    );
}
