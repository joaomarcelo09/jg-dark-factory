//! Coordinators run their team inside the container; the host only guards the boundary.

mod common;

use std::time::Duration;

use common::Lab;
use df_core::status::AgentState;

fn coordinator(lab: &Lab, project: &str) {
    lab.ok(&[
        "team",
        "start",
        "--role",
        "coordinator",
        "--project",
        project,
        "--brief",
        &format!("Lead {project}."),
    ]);
    lab.wait_agent(
        &format!("coordinator-{project}"),
        |s| s == AgentState::Idle,
        20,
    );
}

fn audit_actions(lab: &Lab) -> Vec<String> {
    df_core::audit::AuditLog::new(lab.paths.audit())
        .entries()
        .unwrap()
        .into_iter()
        .map(|e| e.action)
        .collect()
}

#[test]
fn team_commands_run_inside_the_container() {
    let lab = Lab::new("team_cmds");
    lab.start();
    coordinator(&lab, "toy");
    let before = audit_actions(&lab).len();
    let c = "coordinator-toy";
    let (out, err, code) = lab.inside(c, "dark-factory team start --role coder --harness claude-code --model haiku --effort low --brief 'FAKE:sleep 2 build the parser'");
    assert_eq!(code, Some(0), "{err}");
    let worker = out.trim().to_string();
    assert_eq!(worker, "coder-1");
    let (out, _, _) = lab.inside(c, "dark-factory team status coder-1");
    assert!(
        out.contains("coder-1") && out.contains("haiku") && out.contains("working"),
        "{out}"
    );
    let argv = lab.launch_argv("coder-1");
    assert!(
        argv.windows(2).any(|w| w == ["--model", "haiku"])
            && argv.windows(2).any(|w| w == ["--effort", "low"])
    );
    // A model other than the role's setting is reported to the user, never silent.
    let report = df_hub::mail::Mail::new(&lab.paths.dir)
        .read("user")
        .into_iter()
        .find(|m| m.body.contains("instead of the coder setting"))
        .expect("override reported to the user");
    assert!(
        report.body.contains("coder-1") && report.body.contains("haiku"),
        "{}",
        report.body
    );
    assert!(audit_actions(&lab).iter().any(|a| a == "role_override"));
    // A message to the running worker becomes a fresh follow-up job when it finishes.
    let (_, err, code) = lab.inside(c, "dark-factory team send coder-1 also add tests");
    assert_eq!(code, Some(0), "{err}");
    lab.wait_for("the follow-up result", 30, || {
        let (out, _, _) = lab.inside(c, "dark-factory team logs coder-1");
        out.contains("Follow-up")
            && out.contains("also add tests")
            && lab.agent_state("coder-1") == Some(AgentState::Done)
    });
    let (out, _, _) = lab.inside(c, "dark-factory team logs coder-1");
    assert!(out.contains("result"), "{out}");
    // Each tool call the worker made is in its log, written by the lab as it happened.
    assert!(out.contains("step: Bash: ls"), "{out}");
    // Stop: a new long job, then stopped.
    lab.inside(
        c,
        "dark-factory team start --role tester --name tester-1 --brief 'FAKE:sleep 60 test'",
    );
    let (_, err, code) = lab.inside(c, "dark-factory team stop tester-1");
    assert_eq!(code, Some(0), "{err}");
    let (out, _, _) = lab.inside(c, "dark-factory team status tester-1");
    assert!(out.contains("stopped"), "{out}");
    // The stop is reported as a stop by whoever asked, never as the worker failing.
    lab.wait_for("the stop in the coordinator's mail", 20, || {
        df_hub::mail::Mail::new(&lab.paths.dir)
            .read(c)
            .iter()
            .any(|m| {
                m.body.contains("Worker tester-1 (tester) was stopped")
                    && m.body.contains("STOPPED by coordinator-toy")
            })
    });
    assert_eq!(lab.agent_state("tester-1"), Some(AgentState::Stopped));
    let (out, _, _) = lab.inside(c, "dark-factory team logs tester-1");
    assert!(
        out.contains("result (stopped): STOPPED by coordinator-toy") && !out.contains("FAILED"),
        "{out}"
    );
    let audit = std::fs::read_to_string(lab.paths.dir.join("audit.jsonl")).unwrap();
    assert!(
        audit.lines().any(|l| l.contains(r#""action":"agent_stop""#)
            && l.contains(r#""actor":"coordinator-toy""#)
            && l.contains(r#""agent":"tester-1""#)),
        "{audit}"
    );
    // No host action besides the slot checks, the override report and the stop.
    let actions: Vec<String> = audit_actions(&lab)[before..].to_vec();
    assert!(
        actions
            .iter()
            .all(|a| a == "slot" || a == "role_override" || a == "agent_stop"),
        "{actions:?}"
    );
    // The worker's result reached its Coordinator.
    lab.wait_for("the result in the coordinator's transcript", 20, || {
        std::fs::read_to_string(lab.paths.home(c).join(".df/transcript.log"))
            .unwrap_or_default()
            .contains("Worker coder-1")
    });
}

#[test]
fn memory_scopes_hold_for_host_callers_acting_as_agents() {
    let lab = Lab::new("memory_scopes");
    lab.start();
    // The user tells the Orchestrator something: it lands in the lab memory, unshared.
    lab.ask("My repository is acme/widgets. Reply ok.", 30);
    // Only the Orchestrator may share a lab entry with teams; acting as the Orchestrator works.
    let o = lab.as_agent(
        "orchestrator",
        &[
            "memory",
            "add",
            "--scope",
            "lab",
            "--shared",
            "--source",
            "user",
            "--title",
            "preference",
            "The user wants small pull requests.",
        ],
    );
    assert!(
        o.status.success(),
        "sharing as the orchestrator failed: {}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    // A Coordinator on its own project: the shared fact reaches it...
    coordinator(&lab, "widgets");
    let o = lab.as_agent(
        "coordinator-widgets",
        &["memory", "search", "small pull requests"],
    );
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(
        o.status.success() && out.contains("small pull requests"),
        "{out}"
    );
    // ...and the unshared lab fact never does.
    let o = lab.as_agent("coordinator-widgets", &["memory", "search", "acme/widgets"]);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(
        o.status.success() && !out.contains("acme/widgets"),
        "an unshared lab fact reached the Coordinator: {out}"
    );
    // Workers have no memory access at all, whatever they claim from the host.
    lab.ok(&[
        "team",
        "start",
        "--role",
        "coder",
        "--brief",
        "FAKE:sleep 1",
    ]);
    lab.wait_agent("coder-1", |s| !s.is_alive(), 20);
    let o = lab.as_agent("coder-1", &["memory", "search", "small pull requests"]);
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(
        !o.status.success() && err.contains("no memory access"),
        "a worker searched the memory: {}{}",
        String::from_utf8_lossy(&o.stdout),
        err
    );
}

#[test]
fn team_start_limits_are_held_by_the_host() {
    // `limits.max_agents` is deprecated and ignored (the lab.toml from `Lab::with` still
    // carries it, proving old files load): the slot is one worker and one coordinator now.
    let lab = Lab::with("team_limits", |_| {});
    lab.start();
    coordinator(&lab, "toy");
    // One worker at a time: the first coder gets the slot even with the Orchestrator and the
    // Coordinator running (there is no total cap any more); the second is queued behind it.
    let (out, err, code) = lab.inside(
        "coordinator-toy",
        "dark-factory team start --role coder --name coder-1 --brief 'FAKE:sleep 30 job'",
    );
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out.trim(), "coder-1");
    lab.wait_agent("coder-1", |s| s.is_alive(), 20);
    // A queued start is accepted, not refused: the agent waits for the slot with its place
    // in the status, and it never runs while the first worker holds the slot.
    let (out, err, code) = lab.inside(
        "coordinator-toy",
        "dark-factory team start --role coder --name coder-2 --brief x",
    );
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out.trim(), "coder-2");
    lab.wait_for("coder-2 queued behind coder-1", 20, || {
        lab.status()
            .agent("coder-2")
            .is_some_and(|a| a.state == AgentState::Starting && a.queued_position == Some(1))
    });
    // One coordinator at a time: a second Coordinator is queued behind the running one.
    let o = lab.cmd(&[
        "team",
        "start",
        "--role",
        "coordinator",
        "--project",
        "other",
        "--brief",
        "Lead other.",
    ]);
    let started = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(
        o.status.success() && started.trim() == "coordinator-other",
        "the second coordinator was not queued: {started}{}",
        String::from_utf8_lossy(&o.stderr)
    );
    lab.wait_for(
        "coordinator-other queued behind coordinator-toy",
        20,
        || {
            lab.status()
                .agent("coordinator-other")
                .is_some_and(|a| a.state == AgentState::Starting && a.queued_position == Some(1))
        },
    );
    // Stopping a queued agent abandons its wait, and the slot stays with whoever runs.
    lab.ok(&["team", "stop", "coder-2"]);
    lab.ok(&["team", "stop", "coordinator-other"]);
    lab.ok(&["team", "stop", "coder-1"]);
    lab.ok(&["team", "stop", "coordinator-toy"]);
    // Paused by the user.
    let mut c = df_hub::control::Control::load(&lab.paths.dir);
    c.set_pause(df_hub::control::PauseKind::User, "paused by the user", None);
    c.save(&lab.paths.dir).unwrap();
    let o = lab.cmd(&["team", "start", "--role", "coder", "--brief", "x"]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        !o.status.success() && err.contains("paused until") && err.contains("paused by the user"),
        "{err}"
    );
    // Kill switch.
    let c = df_hub::control::Control {
        killed: true,
        ..Default::default()
    };
    c.save(&lab.paths.dir).unwrap();
    let o = lab.cmd(&["team", "start", "--role", "coder", "--brief", "x"]);
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("kill switch"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    // Heavy usage on the meter never refuses work: the lab does not limit by its estimate.
    df_hub::control::Control::default()
        .save(&lab.paths.dir)
        .unwrap();
    df_hub::usage::UsageMeter::new(lab.paths.usage())
        .record(&df_hub::usage::UsageRecord {
            ts: chrono::Utc::now(),
            harness: df_core::roles::HarnessId::ClaudeCode,
            model: "sonnet".into(),
            role: df_core::roles::Role::Coder,
            agent: "coder-9".into(),
            team: None,
            project: None,
            tokens: 10_000_000_000,
            turns: 1,
            duration_ms: 1,
        })
        .unwrap();
    let o = lab.cmd(&["team", "start", "--role", "coder", "--brief", "x"]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!err.contains("usage") && !err.contains("paused"), "{err}");
}

#[test]
fn workers_survive_coordinator_restart() {
    let lab = Lab::new("survive");
    lab.start();
    coordinator(&lab, "toy");
    let (out, err, code) = lab.inside(
        "coordinator-toy",
        "dark-factory team start --role coder --brief 'FAKE:sleep 6 long job'",
    );
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out.trim(), "coder-1");
    let worker_ns = lab.status().agent("coder-1").unwrap().pid.unwrap();
    let worker_host = lab.host_pid(worker_ns).unwrap();
    let session = lab
        .status()
        .agent("coordinator-toy")
        .unwrap()
        .session_id
        .clone();
    lab.kill_agent("coordinator-toy");
    lab.wait_for("the coordinator back", 20, || {
        lab.status()
            .agent("coordinator-toy")
            .is_some_and(|a| a.state == AgentState::Idle && a.pid.is_some())
    });
    assert_eq!(
        lab.status().agent("coordinator-toy").unwrap().session_id,
        session,
        "not the same session"
    );
    assert!(
        df_core::fsutil::pid_alive(worker_host),
        "the worker died with its Coordinator"
    );
    let (out, _, _) = lab.inside("coordinator-toy", "dark-factory team status");
    assert!(out.contains("coder-1") && out.contains("working"), "{out}");
    lab.wait_agent("coder-1", |s| s == AgentState::Done, 30);
    lab.wait_for(
        "the result delivered to the restarted coordinator",
        20,
        || {
            std::fs::read_to_string(lab.paths.home("coordinator-toy").join(".df/transcript.log"))
                .unwrap_or_default()
                .contains("Worker coder-1 (coder) finished ok")
        },
    );
}

#[test]
fn outward_actions_use_the_broker() {
    let lab = Lab::new("broker");
    // A local "GitHub" for the dry-run broker.
    let remote = lab.root.path().join("remote.git");
    let seed = lab.root.path().join("seed");
    let sh = |s: &str| {
        assert!(
            std::process::Command::new("sh")
                .arg("-c")
                .arg(s)
                .status()
                .unwrap()
                .success(),
            "{s}"
        )
    };
    sh(&format!(
        "git init -q --bare {r} && git init -q -b main {s} && cd {s} && echo x > a && git add a && git -c user.name=t -c user.email=t@l commit -qm i && git push -q {r} main && git push -q {r} main:develop",
        r = remote.display(),
        s = seed.display()
    ));
    let spec = lab.root.path().join("spec.md");
    std::fs::write(&spec, "# T\n## Goal\ng\n## Scope\ns\n## Out of scope\no\n## Acceptance criteria\n- `sh check.sh`\n## Constraints\nc\n").unwrap();
    lab.ok(&[
        "project",
        "add",
        "toy",
        "--repo",
        "acme/toy",
        "--spec",
        spec.to_str().unwrap(),
        "--clone-from",
        remote.to_str().unwrap(),
    ]);
    lab.start();
    coordinator(&lab, "toy");
    let c = "coordinator-toy";
    // No token, key or git credential exists in the container.
    let (out, _, _) = lab.inside(c, "env; ls -A /lab/home/*/ /lab/home/*/.config 2>/dev/null; cat /lab/projects/toy/repo/.git/config; ls /home");
    for bad in [
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "API_KEY",
        ".git-credentials",
        "hosts.yml",
        "ghp_",
        "github_pat_",
    ] {
        assert!(!out.contains(bad), "{bad} found in the lab:\n{out}");
    }
    // git push from inside fails.
    let (_, err, code) = lab.inside(c, "cd /lab/projects/toy/repo && git checkout -qb df/x && git -c user.name=a -c user.email=a@l commit -q --allow-empty -m x && git push origin df/x");
    assert_ne!(code, Some(0), "git push worked from inside the lab");
    assert!(!err.is_empty());
    // The broker push reaches the host broker.
    let (out, err, code) = lab.inside(c, "dark-factory broker push --project toy --branch df/x");
    assert_eq!(code, Some(0), "{out}{err}");
    assert!(audit_actions(&lab).contains(&"broker".to_string()));
    let refs = std::process::Command::new("git")
        .args(["-C", remote.to_str().unwrap(), "branch", "--list", "df/x"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&refs.stdout).contains("df/x"),
        "branch not on the remote"
    );
    // A worker may not use the broker.
    lab.inside(
        c,
        "dark-factory team start --role coder --name coder-9 --brief 'FAKE:sleep 20 x'",
    );
    let (_, err, code) = lab.inside(
        "coder-9",
        "dark-factory broker push --project toy --branch df/x",
    );
    assert_ne!(code, Some(0));
    assert!(err.contains("worker"), "{err}");
}

#[test]
fn escalation_reaches_the_user_and_the_team_keeps_working() {
    let lab = Lab::new("escalation");
    lab.start();
    coordinator(&lab, "alpha");
    let (_, err, code) = lab.inside("orchestrator", "dark-factory mail send --to user --question 'The alpha spec contradicts itself on storage: SQLite or Postgres?'");
    assert_eq!(code, Some(0), "{err}");
    let mail = df_hub::mail::Mail::new(&lab.paths.dir);
    let q = mail
        .read("user")
        .into_iter()
        .find(|m| m.kind == df_hub::mail::Kind::Question)
        .expect("question in the chat");
    assert!(q.body.contains("SQLite or Postgres"));
    let notes = std::fs::read_to_string(lab.paths.dir.join("notifications.jsonl")).unwrap();
    assert!(notes.contains("The Orchestrator has a question"), "{notes}");
    // While the question waits, the team keeps working.
    let (_, err, code) = lab.inside(
        "orchestrator",
        "dark-factory team send coordinator-alpha keep going with the parser",
    );
    assert_eq!(code, Some(0), "{err}");
    lab.wait_for("alpha's turn", 20, || {
        std::fs::read_to_string(
            lab.paths
                .home("coordinator-alpha")
                .join(".df/transcript.log"),
        )
        .unwrap_or_default()
        .contains("turn ok (orchestrator): ok: [message from orchestrator] keep going")
    });
    // Only the Orchestrator talks to the user.
    let (_, err, code) = lab.inside("coordinator-alpha", "dark-factory mail send --to user hi");
    assert_ne!(code, Some(0));
    assert!(err.contains("only the Orchestrator talks to the user"));
    std::thread::sleep(Duration::from_millis(10));
}

#[test]
fn delivering_a_project_stops_its_coordinator() {
    let lab = Lab::new("deliver");
    let mut board = df_core::model::Board::default();
    for name in ["toy", "other"] {
        board.projects.push(df_core::model::Project {
            name: name.into(),
            repo: format!("acme/{name}"),
            spec_sha256: "x".into(),
            specs: Vec::new(),
            state: df_core::model::ProjectState::InProgress,
            blocked_reason: None,
            coordinator: None,
            queued: chrono::Utc::now().to_rfc3339(),
            delivered: None,
            merged_prs: vec![],
        });
    }
    board.save(&lab.paths.board()).unwrap();
    lab.start();
    coordinator(&lab, "toy");
    let state = |p: &str| {
        df_core::model::Board::load(&lab.paths.board())
            .unwrap()
            .get(p)
            .unwrap()
            .state
    };
    // Only the project's own Coordinator (or the Orchestrator) may change its state.
    let (_, err, code) = lab.inside(
        "coordinator-toy",
        "dark-factory project state other delivered",
    );
    assert_ne!(code, Some(0));
    assert!(err.contains("cannot change the state"), "{err}");
    assert_eq!(state("other"), df_core::model::ProjectState::InProgress);
    let (_, err, code) = lab.inside(
        "coordinator-toy",
        "dark-factory project state toy delivered",
    );
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(state("toy"), df_core::model::ProjectState::Delivered);
    // The finished project's Coordinator ends, and with the coordinator slot free again the
    // other team's Coordinator starts (one coordinator runs at a time now).
    lab.wait_agent("coordinator-toy", |s| s == AgentState::Done, 20);
    coordinator(&lab, "other");
    assert_eq!(lab.agent_state("coordinator-other"), Some(AgentState::Idle));
    assert!(audit_actions(&lab).iter().any(|a| a == "project_state"));
}

#[test]
fn the_orchestrator_removes_a_project_and_its_team() {
    let lab = Lab::new("remove");
    let mut board = df_core::model::Board::default();
    for name in ["toy", "other"] {
        board.projects.push(df_core::model::Project {
            name: name.into(),
            repo: format!("acme/{name}"),
            spec_sha256: "x".into(),
            specs: Vec::new(),
            state: df_core::model::ProjectState::InProgress,
            blocked_reason: None,
            coordinator: None,
            queued: chrono::Utc::now().to_rfc3339(),
            delivered: None,
            merged_prs: vec![],
        });
    }
    board.save(&lab.paths.board()).unwrap();
    let clone = lab.paths.projects().join("toy/repo");
    std::fs::create_dir_all(&clone).unwrap();
    std::fs::write(clone.join("README"), "toy").unwrap();
    lab.start();
    coordinator(&lab, "toy");
    // Every agent can read the board from inside the lab.
    let (out, err, code) = lab.inside("coordinator-toy", "dark-factory project list");
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("toy") && out.contains("acme/other"), "{out}");
    // Only the Orchestrator removes a project.
    let (_, err, code) = lab.inside("coordinator-toy", "dark-factory project remove other");
    assert_ne!(code, Some(0));
    assert!(err.contains("only the Orchestrator"), "{err}");
    let (out, err, code) = lab.inside("orchestrator", "dark-factory project remove toy");
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("coordinator-toy"), "{out}");
    // Its team is stopped, its files are gone, and with the coordinator slot free again the
    // other team's Coordinator starts and keeps running (one at a time now).
    assert_eq!(
        lab.agent_state("coordinator-toy"),
        Some(AgentState::Stopped)
    );
    coordinator(&lab, "other");
    assert_eq!(lab.agent_state("coordinator-other"), Some(AgentState::Idle));
    let board = df_core::model::Board::load(&lab.paths.board()).unwrap();
    assert!(board.get("toy").is_none() && board.get("other").is_some());
    assert!(!lab.paths.projects().join("toy").exists());
    let audit = std::fs::read_to_string(lab.paths.audit()).unwrap();
    assert!(
        audit
            .lines()
            .any(|l| l.contains(r#""action":"project_removed""#)
                && l.contains(r#""actor":"orchestrator""#)),
        "{audit}"
    );
    let (_, err, code) = lab.inside("orchestrator", "dark-factory project remove toy");
    assert_ne!(code, Some(0));
    assert!(err.contains("no project toy"), "{err}");
}
