//! Lab lifecycle and live sessions, on a real container with the fake harness.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use common::Lab;
use df_core::status::{AgentState, LabState};

fn session_files(lab: &Lab, agent: &str) -> Vec<String> {
    std::fs::read_dir(lab.paths.home(agent).join(".claude/projects"))
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn init_log(lab: &Lab) -> String {
    std::fs::read_to_string(lab.paths.root().join("run/init.log")).unwrap_or_default()
}

#[test]
fn stop_keeps_the_lab() {
    let lab = Lab::new("stop_keeps");
    // A draft left where /lab/specs used to be writable moves to the drafts folder.
    std::fs::create_dir_all(lab.paths.root().join("specs")).unwrap();
    std::fs::write(lab.paths.root().join("specs/old.md"), "old draft").unwrap();
    lab.start();
    // Frozen specs are visible, read-only, at /lab/specs; drafts are writable beside them.
    std::fs::write(lab.paths.specs().join("frozen.md"), "frozen").unwrap();
    let (out, err, code) = lab.inside(
        "orchestrator",
        "cat /lab/specs/frozen.md; touch /lab/specs/x 2>/dev/null && echo WRITABLE; \
         cat /lab/spec-drafts/old.md; printf '# T\\n' > /lab/spec-drafts/new.md && echo DRAFTED",
    );
    assert_eq!(code, Some(0), "{err}");
    assert!(
        out.contains("frozen")
            && !out.contains("WRITABLE")
            && out.contains("old draft")
            && out.contains("DRAFTED"),
        "{out} {err}"
    );
    assert!(lab.paths.spec_drafts().join("new.md").exists());
    // Specs lint inside the lab, a bare name being a draft.
    let (_, err, code) = lab.inside("orchestrator", "dark-factory spec lint new.md");
    assert_eq!(code, Some(1), "{err}");
    assert!(
        err.contains("/lab/spec-drafts/new.md") && err.contains("Goal"),
        "{err}"
    );
    // The lab's own resolver files are what the container sees, even when the host's
    // /etc/resolv.conf is a symlink into /run (systemd-resolved).
    let (out, err, code) = lab.inside("orchestrator", "cat /etc/resolv.conf");
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out, df_sandbox::egress::resolv_conf(), "{err}");
    assert!(
        lab.ask("my repository is acme/widgets.", 10)
            .starts_with("ok")
    );
    lab.ok(&[
        "team",
        "start",
        "--role",
        "coordinator",
        "--project",
        "toy",
        "--brief",
        "Plan the toy project.",
    ]);
    let coord = lab.wait_agent("coordinator-toy", |s| s == AgentState::Idle, 20);
    let orch = lab.status().agent("orchestrator").unwrap().clone();
    let out = lab.stop();
    assert!(out.contains("Stopped"), "{out}");
    let st = lab.status();
    assert_eq!(st.state, LabState::Stopped);
    assert_eq!(st.last_error, None, "stop reported an error");
    assert!(
        st.agents
            .iter()
            .all(|a| a.pid.is_none() && !a.state.is_alive()),
        "{:#?}",
        st.agents
    );
    // No agent and no df-init left.
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        lab.lab_processes().is_empty(),
        "processes left: {:?}",
        lab.lab_processes()
    );
    assert!(df_sandbox::recovery::orphan_inits(&lab.name, None).is_empty());
    // Every file of the lab is kept.
    assert_eq!(session_files(&lab, "orchestrator").len(), 1);
    assert_eq!(session_files(&lab, "coordinator-toy").len(), 1);
    assert!(lab.paths.projects().join("toy").is_dir());
    // The next start resumes the Orchestrator and the Coordinator on their saved sessions.
    lab.start();
    let coord2 = lab.wait_agent("coordinator-toy", |s| s == AgentState::Idle, 20);
    let orch2 = lab.status().agent("orchestrator").unwrap().clone();
    assert_eq!(orch2.session_id, orch.session_id);
    assert_eq!(coord2.session_id, coord.session_id);
    assert!(
        lab.launch_argv("orchestrator")
            .windows(2)
            .any(|w| w[0] == "--resume" && Some(&w[1]) == orch.session_id.as_ref())
    );
    assert!(
        lab.ask("what is my repository?", 10)
            .contains("acme/widgets")
    );
}

#[test]
fn live_orchestrator_is_one_process_and_picks_up_messages_fast() {
    let lab = Lab::new("live_orch");
    lab.start();
    let pid = lab.status().agent("orchestrator").unwrap().pid;
    for i in 0..5 {
        let t = Instant::now();
        let reply = lab.ask(&format!("message number {i}"), 10);
        assert!(reply.contains(&format!("message number {i}")), "{reply}");
        assert!(
            t.elapsed() < Duration::from_secs(2),
            "message {i} took {:?}",
            t.elapsed()
        );
    }
    assert_eq!(
        lab.status().agent("orchestrator").unwrap().pid,
        pid,
        "a new Orchestrator process was started"
    );
    assert_eq!(
        session_files(&lab, "orchestrator").len(),
        1,
        "more than one session transcript"
    );
    let argv = lab.launch_argv("orchestrator");
    assert!(argv.iter().any(|a| a == "stream-json"));
}

#[test]
fn orchestrator_memory_through_session_resume() {
    let lab = Lab::new("orch_memory");
    lab.start();
    lab.ask("my repository is acme/widgets", 10);
    assert!(
        lab.ask("what is my repository?", 10)
            .contains("acme/widgets")
    );
    let sid = lab
        .status()
        .agent("orchestrator")
        .unwrap()
        .session_id
        .clone();
    lab.stop();
    lab.start();
    assert_eq!(lab.status().agent("orchestrator").unwrap().session_id, sid);
    assert!(
        lab.ask("what is my repository?", 10)
            .contains("acme/widgets")
    );
    let logs = format!("{}{}", lab.supervisor_log(), init_log(&lab));
    assert!(
        !logs.contains("resume failed") && !logs.contains("is gone"),
        "{logs}"
    );
    // The fact also went to the lab memory automatically.
    let m = df_memory::Memory::open(&lab.paths.memory_db()).unwrap();
    assert!(
        !m.search(&df_memory::Caller::orchestrator(), "acme/widgets", 3, false)
            .unwrap()
            .is_empty()
    );
    // Only a session that is truly gone starts fresh, with a warning.
    for f in session_files(&lab, "orchestrator") {
        std::fs::remove_file(
            lab.paths
                .home("orchestrator")
                .join(".claude/projects")
                .join(f),
        )
        .unwrap();
    }
    lab.ok(&["team", "restart", "orchestrator"]);
    lab.wait_for("a fresh session after the gone one", 20, || {
        init_log(&lab).contains("is gone")
            && lab.agent_state("orchestrator") == Some(AgentState::Idle)
    });
    assert!(init_log(&lab).contains("warning"));
}

#[test]
fn live_session_supervision_restarts_resumes_and_detects_hangs() {
    let lab = Lab::new("supervision");
    lab.start();
    lab.ask("my repository is acme/widgets", 10);
    let before = lab.status().agent("orchestrator").unwrap().clone();
    // Killed: restarted on the same session, still knows the conversation.
    lab.kill_agent("orchestrator");
    lab.wait_for("a restarted orchestrator", 20, || {
        lab.status()
            .agent("orchestrator")
            .is_some_and(|a| a.state == AgentState::Idle && a.pid.is_some() && a.pid != before.pid)
    });
    let after = lab.status().agent("orchestrator").unwrap().clone();
    assert_eq!(after.session_id, before.session_id);
    assert!(after.restarts >= 1);
    assert!(
        lab.ask("what is my repository?", 10)
            .contains("acme/widgets")
    );
    // Hung: no output for longer than the hang limit (4 s in tests): reported, then restarted.
    let mail = df_hub::mail::Mail::new(&lab.paths.dir);
    mail.send(
        "user",
        "orchestrator",
        "FAKE:hang",
        df_hub::mail::Kind::Chat,
        None,
    )
    .unwrap();
    lab.wait_for("hung or restarted", 30, || {
        lab.supervisor_log().contains("hung") || init_log(&lab).contains("is hung")
    });
    lab.wait_for("idle after the hang", 30, || {
        lab.agent_state("orchestrator") == Some(AgentState::Idle)
            && lab.status().agent("orchestrator").unwrap().session_id == before.session_id
    });
    // Stop ends every live session and leaves no agent process.
    lab.stop();
    std::thread::sleep(Duration::from_millis(300));
    assert!(lab.lab_processes().is_empty(), "{:?}", lab.lab_processes());
}

#[test]
fn session_handover_past_the_context_limit() {
    let lab = Lab::with("handover", |s| {
        let t = std::fs::read_to_string(s.lab_toml()).unwrap();
        std::fs::write(
            s.lab_toml(),
            t.replace("[sessions]\n", "[sessions]\nhandover_tokens = 5000\n"),
        )
        .unwrap();
    });
    lab.start();
    lab.ask("my repository is acme/widgets", 10);
    let first = lab
        .status()
        .agent("orchestrator")
        .unwrap()
        .session_id
        .clone();
    lab.ask("FAKE:context 9000 a long turn", 10);
    lab.wait_for("a fresh session after the handover", 30, || {
        let a = lab.status().agent("orchestrator").cloned();
        a.is_some_and(|a| a.session_id != first && a.state == AgentState::Idle)
    });
    assert!(
        lab.ask("what is my repository?", 10)
            .contains("acme/widgets"),
        "fact lost in the handover"
    );
    let m = df_memory::Memory::open(&lab.paths.memory_db()).unwrap();
    let h = m
        .search(&df_memory::Caller::orchestrator(), "handover", 5, false)
        .unwrap();
    assert!(
        h.iter().any(|e| e.source == df_memory::Source::Handover),
        "no handover entry in memory"
    );
}

#[test]
fn turn_failure_says_why_without_agent_output_in_status() {
    let lab = Lab::new("turn_failure");
    lab.start();
    let mail = df_hub::mail::Mail::new(&lab.paths.dir);
    mail.send(
        "user",
        "orchestrator",
        "FAKE:crash secret-marker-output",
        df_hub::mail::Kind::Chat,
        None,
    )
    .unwrap();
    lab.wait_for("a turn error", 20, || {
        lab.status().last_turn_error.is_some()
    });
    let st = lab.status();
    assert_eq!(
        st.last_turn_error.as_deref(),
        Some("orchestrator turn failed (exit 3)")
    );
    let raw = std::fs::read_to_string(lab.paths.status()).unwrap();
    assert!(
        !raw.contains("crashing as asked") && !raw.contains("secret-marker-output"),
        "agent output in status.json"
    );
    let log = lab.supervisor_log();
    assert!(
        log.contains("crashing as asked"),
        "reason missing from supervisor.log: {log}"
    );
    let mode = std::fs::metadata(lab.paths.supervisor_log())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn status_keeps_turn_error_apart_from_lifecycle_errors() {
    let lab = Lab::new("keeps_turn_err");
    lab.start();
    df_hub::mail::Mail::new(&lab.paths.dir)
        .send(
            "user",
            "orchestrator",
            "FAKE:crash",
            df_hub::mail::Kind::Chat,
            None,
        )
        .unwrap();
    lab.wait_for("a turn error", 20, || {
        lab.status().last_turn_error.is_some()
    });
    lab.stop();
    assert_eq!(
        lab.status().last_turn_error.as_deref(),
        Some("orchestrator turn failed (exit 3)")
    );
    // A start-up error lands in last_error and leaves the turn error alone.
    std::fs::write(
        lab.state.roles_toml(),
        "[orchestrator]\nharness = \"nope\"\n",
    )
    .unwrap();
    let o = lab.cmd(&["lab", "start", "--timeout", "10"]);
    assert!(!o.status.success());
    let st = lab.status();
    assert!(st.last_error.is_some(), "{st:#?}");
    assert_eq!(
        st.last_turn_error.as_deref(),
        Some("orchestrator turn failed (exit 3)")
    );
}

#[test]
fn role_settings_reach_the_command_line_and_apply_at_the_next_start() {
    let lab = Lab::with("role_settings", |s| {
        std::fs::write(
            s.roles_toml(),
            "[orchestrator]\nharness = \"claude-code\"\nmodel = \"sonnet\"\neffort = \"medium\"\n",
        )
        .unwrap();
    });
    lab.start();
    let argv = lab.launch_argv("orchestrator");
    assert!(
        argv.windows(2).any(|w| w == ["--model", "sonnet"]),
        "{argv:?}"
    );
    assert!(
        argv.windows(2).any(|w| w == ["--effort", "medium"]),
        "{argv:?}"
    );
    std::fs::write(
        lab.state.roles_toml(),
        "[orchestrator]\nharness = \"claude-code\"\nmodel = \"opus\"\neffort = \"high\"\n",
    )
    .unwrap();
    lab.ok(&["team", "restart", "orchestrator"]);
    lab.wait_agent("orchestrator", |s| s == AgentState::Idle, 20);
    let argv = lab.launch_argv("orchestrator");
    assert!(
        argv.windows(2).any(|w| w == ["--model", "opus"])
            && argv.windows(2).any(|w| w == ["--effort", "high"]),
        "{argv:?}"
    );
    // Workers read their role's settings at their own start too.
    std::fs::write(
        lab.state.roles_toml(),
        "[coder]\nharness = \"claude-code\"\nmodel = \"haiku\"\neffort = \"low\"\n",
    )
    .unwrap();
    lab.ok(&[
        "team",
        "start",
        "--role",
        "coder",
        "--brief",
        "do a thing",
        "--name",
        "coder-7",
    ]);
    let argv = lab.launch_argv("coder-7");
    assert!(
        argv.windows(2).any(|w| w == ["--model", "haiku"])
            && argv.windows(2).any(|w| w == ["--effort", "low"]),
        "{argv:?}"
    );
}

#[test]
fn unavailable_harness_is_refused_before_launch() {
    let lab = Lab::with("unavailable", |s| {
        std::fs::write(
            s.roles_toml(),
            "[orchestrator]\nharness = \"agy\"\nmodel = \"gemini-3.8-flash-low\"\n",
        )
        .unwrap();
    });
    let o = lab.cmd(&["lab", "start", "--timeout", "10"]);
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("orchestrator is set to agy, which is not installed; install or log in, or pick another harness in Settings"), "{err}");
    // Logged out: the binary is there but the login is not.
    std::fs::write(lab.state.roles_toml(), "").unwrap();
    std::fs::remove_file(lab.home.join(".claude/.credentials.json")).unwrap();
    let o = lab.cmd(&["lab", "start", "--timeout", "10"]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("is set to claude-code, which is not logged in; install or log in, or pick another harness in Settings"), "{err}");
    // Settings (roles set) refuses it as well.
    let o = lab.cmd(&["roles", "set", "coder", "--harness", "agy", "--model", "x"]);
    assert!(
        !o.status.success()
            && String::from_utf8_lossy(&o.stderr).contains("which is not installed")
    );
}

#[test]
fn workers_start_fresh_with_everything_in_their_brief() {
    let lab = Lab::new("workers_fresh");
    lab.start();
    lab.ask("my repository is acme/widgets", 10);
    lab.ok(&[
        "team",
        "start",
        "--role",
        "coder",
        "--brief",
        "what is my repository?",
        "--name",
        "coder-1",
    ]);
    lab.wait_agent("coder-1", |s| s == AgentState::Done, 20);
    let logs = lab.ok(&["team", "logs", "coder-1"]);
    assert!(
        logs.contains("I don't know your repository"),
        "a worker saw a session or memory: {logs}"
    );
    let argv = lab.launch_argv("coder-1");
    assert!(
        !argv.iter().any(|a| a == "--resume" || a == "--session-id"),
        "{argv:?}"
    );
    assert!(argv.iter().any(|a| a == "--no-session-persistence"));
    assert!(
        argv.last().unwrap().contains("what is my repository"),
        "the brief is the prompt"
    );
    // A worker's memory search is refused.
    lab.ok(&[
        "team",
        "start",
        "--role",
        "coder",
        "--brief",
        "FAKE:sleep 20 working",
        "--name",
        "coder-2",
    ]);
    let (_, err, code) = lab.inside("coder-2", "dark-factory memory search repository");
    assert_ne!(code, Some(0));
    assert!(err.contains("no memory access"), "{err}");
}

#[test]
fn login_folder_mount_sees_host_refresh() {
    use df_cli::host::login_sync::LoginSync;
    use df_core::roles::HarnessId;
    use df_harness::Availability;

    let lab = Lab::new("login_folder");
    lab.start();
    let inside = "/opt/df/login/claude-code/.claude/.credentials.json";
    let (out, err, code) = lab.inside("orchestrator", &format!("cat {inside}"));
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("test-fake"), "{out}");

    let avail = std::collections::BTreeMap::from([(
        HarnessId::ClaudeCode,
        Availability::Available {
            binary: lab.home.join(".local/bin/claude"),
        },
    )]);
    let stage = lab.paths.run().join("login");
    let mut sync = LoginSync::new();
    assert!(sync.tick(&avail, &lab.home, &stage).is_empty());

    // The host CLI refreshes its login: a new file renamed into place.
    let cred = lab.home.join(".claude/.credentials.json");
    let tmp = lab.home.join(".claude/.credentials.json.new");
    std::fs::write(
        &tmp,
        r#"{"claudeAiOauth":{"refreshToken":"test-fake-refreshed","subscriptionType":"pro"}}"#,
    )
    .unwrap();
    std::fs::File::options()
        .write(true)
        .open(&tmp)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(5))
        .unwrap();
    std::fs::rename(&tmp, &cred).unwrap();
    assert_eq!(
        sync.tick(&avail, &lab.home, &stage),
        vec![HarnessId::ClaudeCode]
    );

    // No restart: the running container sees the new file.
    let (out, err, code) = lab.inside("orchestrator", &format!("cat {inside}"));
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("test-fake-refreshed"), "{out}");
}
