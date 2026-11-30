//! `dark-factory e2e [--dry-run]`: an end-to-end run on a small fixture project: spec intake,
//! team formed, coder, CI fix cycle, review, merge into `develop`, kill switch.
//!
//! The dry run needs no network: every role runs on the fake harness (`df-fake-harness`, the
//! same protocols as Claude Code with scripted answers), "GitHub" is a local bare repository, and
//! the broker's `gh` actions are carried out with local git ([`LocalGitRunner`]). The container,
//! `df-init`, the supervisor, the hub, mail, memory and the audit log are all the real ones.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use df_core::audit::{AuditLog, Verify};
use df_core::paths::StatePaths;
use df_hub::broker::Runner;
use serde_json::json;

/// The broker runner of the dry run: `git` as is (with GitHub URLs rewritten to the local
/// remote), and the few `gh` actions the factory uses, done with local git.
pub struct LocalGitRunner;

fn remote() -> Result<PathBuf, String> {
    std::env::var_os("DF_E2E_REMOTE")
        .map(PathBuf::from)
        .ok_or_else(|| "DF_E2E_REMOTE is not set (dry-run broker)".into())
}

fn git_in(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| e.to_string())?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if out.status.success() {
        Ok(text.trim().to_string())
    } else {
        Err(format!("git {} failed: {}", args.join(" "), text.trim()))
    }
}

fn prs_file() -> Result<PathBuf, String> {
    Ok(remote()?.join("df-prs.json"))
}

impl Runner for LocalGitRunner {
    fn run(&self, cwd: &Path, program: &str, args: &[String]) -> Result<String, String> {
        let remote = remote()?;
        match program {
            "git" => {
                let args: Vec<String> = args
                    .iter()
                    .map(|a| {
                        if a.starts_with("https://github.com/") {
                            remote.display().to_string()
                        } else {
                            a.clone()
                        }
                    })
                    .collect();
                let out = Command::new("git")
                    .args(&args)
                    .current_dir(cwd)
                    .output()
                    .map_err(|e| e.to_string())?;
                let text = format!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                if out.status.success() {
                    Ok(text)
                } else {
                    Err(format!("git failed: {text}"))
                }
            }
            "gh" => {
                let a: Vec<&str> = args.iter().map(String::as_str).collect();
                let mut prs: Vec<serde_json::Value> = std::fs::read(prs_file()?)
                    .ok()
                    .and_then(|b| serde_json::from_slice(&b).ok())
                    .unwrap_or_default();
                let flag = |f: &str| a.windows(2).find(|w| w[0] == f).map(|w| w[1].to_string());
                match (a.first().copied(), a.get(1).copied()) {
                    (Some("pr"), Some("create")) => {
                        let n = prs.len() as u64 + 1;
                        prs.push(json!({"number": n, "base": flag("--base"), "head": flag("--head"), "title": flag("--title"), "state": "open"}));
                        std::fs::write(prs_file()?, serde_json::to_vec(&prs).unwrap())
                            .map_err(|e| e.to_string())?;
                        Ok(format!("https://github.com/local/pull/{n}"))
                    }
                    (Some("pr"), Some("view")) => {
                        let n: u64 = a
                            .get(2)
                            .and_then(|s| s.parse().ok())
                            .ok_or("no PR number")?;
                        let pr = prs.iter().find(|p| p["number"] == n).ok_or("no such PR")?;
                        if a.contains(&"statusCheckRollup") {
                            // The local toy remote has no CI: one passing check.
                            return Ok(json!({"statusCheckRollup": [{"name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS", "detailsUrl": ""}]}).to_string());
                        }
                        let field = if a.contains(&"headRefName") {
                            "head"
                        } else {
                            "base"
                        };
                        Ok(pr[field].as_str().unwrap_or("").to_string())
                    }
                    (Some("pr"), Some("merge")) => {
                        let n: u64 = a
                            .get(2)
                            .and_then(|s| s.parse().ok())
                            .ok_or("no PR number")?;
                        let pr = prs
                            .iter_mut()
                            .find(|p| p["number"] == n)
                            .ok_or("no such PR")?;
                        let (base, head) = (
                            pr["base"].as_str().unwrap_or("develop").to_string(),
                            pr["head"].as_str().unwrap_or("").to_string(),
                        );
                        let work = remote.join("df-merge-work");
                        let _ = std::fs::remove_dir_all(&work);
                        git_in(
                            &remote,
                            &[
                                "clone",
                                "--quiet",
                                "--branch",
                                &base,
                                remote.to_str().unwrap(),
                                work.to_str().unwrap(),
                            ],
                        )?;
                        git_in(
                            &work,
                            &[
                                "-c",
                                "user.name=Dark Factory",
                                "-c",
                                "user.email=dark-factory@localhost",
                                "merge",
                                "--squash",
                                &format!("origin/{head}"),
                            ],
                        )?;
                        git_in(
                            &work,
                            &[
                                "-c",
                                "user.name=Dark Factory",
                                "-c",
                                "user.email=dark-factory@localhost",
                                "commit",
                                "--quiet",
                                "-m",
                                &format!("Merge PR #{n}: {}", pr["title"].as_str().unwrap_or("")),
                            ],
                        )?;
                        git_in(&work, &["push", "--quiet", "origin", &base])?;
                        let _ = std::fs::remove_dir_all(&work);
                        pr["state"] = json!("merged");
                        std::fs::write(prs_file()?, serde_json::to_vec(&prs).unwrap())
                            .map_err(|e| e.to_string())?;
                        Ok(format!("merged #{n} into {base}"))
                    }
                    _ => Err(format!(
                        "gh {} is not supported in the dry run",
                        a.join(" ")
                    )),
                }
            }
            other => Err(format!("{other} is not available to the dry-run broker")),
        }
    }
}

fn sh(dir: &Path, script: &str) -> Result<(), String> {
    let out = Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .current_dir(dir)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{script}: {}",
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

const SPEC: &str = "# Toy greeter\n\n## Goal\nA greeting library.\n\n## Scope\n- `greet(name)` returns `Hello, <name>!`.\n\n## Out of scope\n- Anything else.\n\n## Acceptance criteria\n- The check passes: `sh check.sh`\n\n## Constraints\n- POSIX shell only.\n";

/// The Coordinator's whole job in the dry run, as one scripted turn of the fake harness.
fn coordinator_script() -> String {
    r##"FAKE-SCRIPT:
set -e
wait_done() { for i in $(seq 1 600); do s=$(dark-factory team status "$1" --json | grep -o '"state": *"[a-z]*"' | head -1); case "$s" in *done*|*failed*|*stopped*) echo "$1 $s"; return 0;; esac; sleep 0.2; done; echo "$1 timed out"; return 1; }
dark-factory project worktree add toy greet
cat > /lab/projects/toy/coder-brief.md <<'BRIEF'
FAKE-SCRIPT:
printf 'greet() { echo "Hello, $1!"; }\n' > greet.sh
printf '#!/bin/sh\n. ./greet.sh\n[ "$(greet World)" = "Hello, World!" ]\n' > check.sh
git add greet.sh check.sh
git commit -q -m "Add greet"
echo committed
BRIEF
cat > /lab/projects/toy/reviewer-brief.md <<'BRIEF'
FAKE-SCRIPT:
sh check.sh && echo approve
BRIEF
c=$(dark-factory team start --role coder --project toy --worktree greet --brief @/lab/projects/toy/coder-brief.md)
wait_done "$c"
printf '{"workflow":"CI","job":"check","failing_tests":["check"],"log":"error: greet.sh:1: syntax error near unexpected token"}' > /tmp/run1.json
printf '{"workflow":"CI","job":"check","failing_tests":["check"],"log":"error: expected Hello, World! got Hello World"}' > /tmp/run2.json
dark-factory broker ci-fail --project toy --pr 1 --run @/tmp/run1.json
dark-factory broker ci-fail --project toy --pr 1 --run @/tmp/run2.json
r=$(dark-factory team start --role reviewer --project toy --worktree greet --brief @/lab/projects/toy/reviewer-brief.md)
wait_done "$r"
dark-factory broker push --project toy --branch df/greet
dark-factory broker pr-create --project toy --branch df/greet --title "Add greet" --body "Implements the toy spec."
dark-factory broker merge --project toy --pr 1
dark-factory project worktree remove toy greet
dark-factory mail send --to orchestrator "toy delivered: PR #1 merged into develop"
echo coordinator-done"##
        .to_string()
}

pub fn run(state_dir: Option<PathBuf>, dry_run: bool, chaos: bool) -> Result<PathBuf, String> {
    if !dry_run {
        return Err("only `dark-factory e2e --dry-run` is supported; a live end-to-end run uses scripts/autonomy.sh".into());
    }
    let root = match state_dir {
        Some(d) => d,
        None => std::env::temp_dir().join(format!("df-e2e-{}", uuid::Uuid::new_v4())),
    };
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let home = root.join("home");
    let state = StatePaths::new(root.join("state"));
    let remote = root.join("remote.git");
    // A user home with only the fake harness and a fake login: nothing personal.
    let fake = crate::host::daemon::companion("df-fake-harness");
    std::fs::create_dir_all(home.join(".local/bin")).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(home.join(".claude")).map_err(|e| e.to_string())?;
    std::fs::copy(&fake, home.join(".local/bin/claude")).map_err(|e| {
        format!(
            "cannot install the fake harness from {}: {e}",
            fake.display()
        )
    })?;
    std::fs::write(
        home.join(".claude/.credentials.json"),
        r#"{"claudeAiOauth":{"refreshToken":"e2e-fake","subscriptionType":"pro"}}"#,
    )
    .map_err(|e| e.to_string())?;
    // SAFETY: the e2e driver sets its environment before starting any thread.
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("DF_NO_SYSTEMD", "1");
        std::env::set_var("DF_BROKER_DRY_RUN", "1");
        std::env::set_var("DF_NO_DESKTOP_NOTIFY", "1");
        std::env::set_var("DF_E2E_REMOTE", &remote);
        std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
    }
    // The toy project's "GitHub": a bare repo with main and develop.
    let seed = root.join("seed");
    std::fs::create_dir_all(&seed).map_err(|e| e.to_string())?;
    sh(
        &root,
        &format!(
            "git init -q --bare {r} && git init -q -b main {s} && cd {s} && echo '# toy' > README.md && git add README.md && git -c user.name=t -c user.email=t@localhost commit -q -m init && git remote add origin {r} && git push -q origin main && git push -q origin main:develop && git -C {r} symbolic-ref HEAD refs/heads/develop",
            r = remote.display(),
            s = seed.display()
        ),
    )?;
    let lab = state.lab("main");
    df_sandbox::lab::create(&lab).map_err(|e| e.to_string())?;
    let spec = root.join("toy-spec.md");
    std::fs::write(&spec, SPEC).map_err(|e| e.to_string())?;
    let audit = AuditLog::new(lab.audit());
    let outcome = (|| -> Result<(), String> {
        crate::host::project::add(
            &lab,
            "toy",
            "acme/toy",
            &spec,
            Some(remote.to_str().unwrap()),
        )?;
        if chaos {
            let t = std::fs::read_to_string(state.lab_toml()).unwrap_or_default();
            std::fs::write(state.lab_toml(), format!("{t}\n[usage]\nresume_after_reset_secs = 1\n[sessions]\nbackoff_initial_secs = 1\n")).map_err(|e| e.to_string())?;
        }
        crate::host::lab::start(&state, "main", Duration::from_secs(60))?;
        if chaos {
            chaos_before_team(&state, &lab)?;
        }
        // Team formed: the Orchestrator starts the toy team's Coordinator.
        let brief_file = lab.root().join("projects/toy/brief.md");
        std::fs::write(&brief_file, coordinator_script()).map_err(|e| e.to_string())?;
        df_hub::mail::Mail::new(&lab.dir)
            .send("user", "orchestrator", "FAKE-SCRIPT: dark-factory team start --role coordinator --project toy --brief @/lab/projects/toy/brief.md", df_hub::mail::Kind::Chat, None)
            .map_err(|e| e.to_string())?;
        // Wait for the merge into develop.
        let end = Instant::now() + Duration::from_secs(240);
        loop {
            let log = Command::new("git")
                .args([
                    "-C",
                    remote.to_str().unwrap(),
                    "log",
                    "--oneline",
                    "develop",
                ])
                .output()
                .map_err(|e| e.to_string())?;
            if String::from_utf8_lossy(&log.stdout).contains("Merge PR #1") {
                break;
            }
            if Instant::now() > end {
                return Err("the toy PR was not merged into develop in time; see the supervisor log and the agents' transcripts".into());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        if chaos {
            // A Coordinator killed after its work: restarted on the same session.
            let before = agent(&lab, "coordinator-toy").and_then(|a| a.session_id);
            kill_agent(&lab, "coordinator-toy")?;
            wait(
                &format!("coordinator-toy back on session {before:?}"),
                30,
                || {
                    agent(&lab, "coordinator-toy").is_some_and(|a| {
                        a.session_id == before
                            && a.pid.is_some()
                            && a.state == df_core::status::AgentState::Idle
                    })
                },
            )?;
        }
        let ci = std::fs::read_to_string(df_hub::ci::path_for(&lab.dir)).unwrap_or_default();
        if !ci.is_empty() && ci.contains("toy#1") {
            return Err("the CI tracker kept a merged PR".into());
        }
        crate::host::project::set_state(
            &lab,
            "toy",
            df_core::model::ProjectState::Delivered,
            None,
            "e2e",
        )?;
        // Kill switch: the lab stops and nothing may start.
        df_hub::proto::call(
            &lab.run().join("sock/hub.sock"),
            &df_hub::proto::HubRequest::KillSwitch { on: true },
        )
        .map_err(|e| e.to_string())?;
        let end = Instant::now() + Duration::from_secs(60);
        while crate::host::daemon::running_daemon(&lab).is_some() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
        }
        if crate::host::daemon::running_daemon(&lab).is_some() {
            return Err("the kill switch did not stop the lab".into());
        }
        Ok(())
    })();
    if outcome.is_err() {
        let _ = crate::host::lab::stop(&state, "main", Duration::from_secs(60));
    }
    let (result, reason) = match &outcome {
        Ok(()) => ("delivered", String::new()),
        Err(e) => ("failed", e.clone()),
    };
    audit
        .append(
            "e2e",
            "e2e_outcome",
            json!({"outcome": result, "reason": reason}),
        )
        .map_err(|e| e.to_string())?;
    outcome.map(|_| root)
}

fn agent(lab: &df_core::paths::LabPaths, name: &str) -> Option<df_core::status::AgentStatus> {
    df_core::status::LabStatus::load(&lab.status())
        .ok()
        .flatten()?
        .agent(name)
        .cloned()
}

fn wait(what: &str, secs: u64, mut f: impl FnMut() -> bool) -> Result<(), String> {
    let end = Instant::now() + Duration::from_secs(secs);
    while !f() {
        if Instant::now() > end {
            return Err(format!("chaos: timed out waiting for {what}"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Kills an agent from the host: its pid in status is the container's, so find the host pid.
fn kill_agent(lab: &df_core::paths::LabPaths, name: &str) -> Result<(), String> {
    let st = df_core::status::LabStatus::load(&lab.status())
        .ok()
        .flatten()
        .ok_or("no status")?;
    let ns_pid = st
        .agent(name)
        .and_then(|a| a.pid)
        .ok_or(format!("{name} has no pid"))?;
    let init = st.init_pid.ok_or("no init pid")?;
    let ns = std::fs::read_link(format!("/proc/{init}/ns/pid")).map_err(|e| e.to_string())?;
    for e in std::fs::read_dir("/proc")
        .map_err(|e| e.to_string())?
        .flatten()
    {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        if std::fs::read_link(format!("/proc/{pid}/ns/pid"))
            .ok()
            .as_ref()
            != Some(&ns)
        {
            continue;
        }
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        let last = status
            .lines()
            .find(|l| l.starts_with("NSpid:"))
            .and_then(|l| l.split_whitespace().last())
            .and_then(|p| p.parse::<i32>().ok());
        if last == Some(ns_pid) {
            // SAFETY: killing an agent of our own lab.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            return Ok(());
        }
    }
    Err(format!("host pid of {name} not found"))
}

/// The unattended-day events before the team forms: a plan usage limit, the Orchestrator killed
/// mid-turn, and a full service restart.
fn chaos_before_team(state: &StatePaths, lab: &df_core::paths::LabPaths) -> Result<(), String> {
    let mail = df_hub::mail::Mail::new(&lab.dir);
    let replied = |marker: &str| mail.read("user").iter().any(|m| m.body.contains(marker));
    mail.send(
        "user",
        "orchestrator",
        "FAKE:limit 3 chaos-limit",
        df_hub::mail::Kind::Chat,
        None,
    )
    .map_err(|e| e.to_string())?;
    wait("the usage-limit pause", 30, || {
        df_core::status::LabStatus::load(&lab.status())
            .ok()
            .flatten()
            .is_some_and(|s| s.state == df_core::status::LabState::PausedUntil)
    })?;
    wait("the parked message after the reset", 60, || {
        replied("chaos-limit")
    })?;
    mail.send(
        "user",
        "orchestrator",
        "FAKE-SCRIPT: sleep 3; echo survived-kill",
        df_hub::mail::Kind::Chat,
        None,
    )
    .map_err(|e| e.to_string())?;
    wait("the Orchestrator mid-turn", 30, || {
        agent(lab, "orchestrator").is_some_and(|a| a.state == df_core::status::AgentState::Working)
    })?;
    kill_agent(lab, "orchestrator")?;
    wait("the killed turn retried on the resumed session", 60, || {
        replied("survived-kill")
    })?;
    crate::host::lab::stop(state, "main", Duration::from_secs(120))?;
    crate::host::lab::start(state, "main", Duration::from_secs(60))?;
    wait("the Orchestrator after the service restart", 30, || {
        agent(lab, "orchestrator").is_some_and(|a| a.state == df_core::status::AgentState::Idle)
    })?;
    Ok(())
}

/// `dark-factory e2e verify --state-dir <dir>`: one terminal outcome and a valid hash chain.
pub fn verify(root: &Path) -> Result<String, String> {
    let state = if root.join("state").is_dir() {
        StatePaths::new(root.join("state"))
    } else {
        StatePaths::new(root)
    };
    let log = AuditLog::new(state.lab("main").audit());
    match log.verify().map_err(|e| e.to_string())? {
        Verify::Valid { entries } => {
            let outcomes: Vec<_> = log
                .entries()
                .map_err(|e| e.to_string())?
                .into_iter()
                .filter(|e| e.action == "e2e_outcome")
                .collect();
            match outcomes.as_slice() {
                [one] => Ok(format!(
                    "audit chain valid ({entries} entries); outcome: {}",
                    one.detail["outcome"].as_str().unwrap_or("?")
                )),
                [] => Err("no terminal outcome recorded".into()),
                many => Err(format!("{} outcomes recorded; expected one", many.len())),
            }
        }
        Verify::Broken { line, reason } => {
            Err(format!("audit chain broken at line {line}: {reason}"))
        }
    }
}
