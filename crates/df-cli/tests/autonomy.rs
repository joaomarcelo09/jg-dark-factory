//! Autonomy parts that run in the product: watchdog, usage-limit pause, daily summary,
//! disk guard and worktree cleanup.

mod common;

use common::Lab;
use df_core::status::{AgentState, LabState};

#[test]
fn watchdog_recovers_a_down_orchestrator() {
    let lab = Lab::with("watchdog", |s| {
        let t = std::fs::read_to_string(s.lab_toml()).unwrap();
        let t = t.replace("[sessions]\n", "[sessions]\nmax_restarts = 0\n");
        std::fs::write(
            s.lab_toml(),
            format!("{t}[watchdog]\nheartbeat_stale_mins = 0\nattempt_gap_mins = 0\n"),
        )
        .unwrap();
    });
    lab.start();
    // Killed and left down: no restarts allowed, so it stays failed.
    lab.kill_agent("orchestrator");
    lab.wait_agent("orchestrator", |s| s == AgentState::Failed, 20);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let out = lab.ok(&["watchdog", "check"]);
    assert!(out.contains("wake"), "{out}");
    lab.wait_agent("orchestrator", |s| s == AgentState::Idle, 30);
    assert!(
        lab.status()
            .agents
            .iter()
            .any(|a| a.name.starts_with("wake-up-"))
    );
    assert!(lab.ask("are you back?", 10).starts_with("ok"));
}

#[test]
fn usage_limit_pause_parks_work_and_resumes_after_the_reset() {
    let lab = Lab::with("usage_limit", |s| {
        let t = std::fs::read_to_string(s.lab_toml()).unwrap();
        std::fs::write(
            s.lab_toml(),
            format!("{t}[usage]\nresume_after_reset_secs = 1\n"),
        )
        .unwrap();
    });
    lab.start();
    let mail = df_hub::mail::Mail::new(&lab.paths.dir);
    mail.send(
        "user",
        "orchestrator",
        "FAKE:limit 4 please do the work",
        df_hub::mail::Kind::Chat,
        None,
    )
    .unwrap();
    lab.wait_for("paused_until", 15, || {
        lab.status().state == LabState::PausedUntil
    });
    let st = lab.status();
    assert!(
        st.paused_until.is_some()
            && st
                .pause_reason
                .as_deref()
                .unwrap_or("")
                .contains("usage limit"),
        "{st:#?}"
    );
    // No new work while paused, with the reason.
    let o = lab.cmd(&["team", "start", "--role", "coder", "--brief", "x"]);
    assert!(String::from_utf8_lossy(&o.stderr).contains("paused until"));
    // No retry before the reset: the session saw the message once.
    let sessions = || -> String {
        let dir = lab.paths.home("orchestrator").join(".claude/projects");
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| std::fs::read_to_string(e.path()).unwrap())
            .collect()
    };
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(
        sessions().matches("please do the work").count(),
        1,
        "retried during the pause"
    );
    assert!(
        mail.read("user")
            .iter()
            .all(|m| !m.body.contains("please do the work"))
    );
    // After the reset (+ resume delay) the parked message is handled.
    lab.wait_for("the parked work resumed", 30, || {
        mail.read("user")
            .iter()
            .any(|m| m.body.contains("please do the work"))
    });
    assert_eq!(lab.status().state, LabState::Running);
    assert!(lab.supervisor_log().contains("usage limit reached"));
}

#[test]
fn daily_summary_is_posted_with_usage_per_harness() {
    let lab = Lab::new("summary");
    df_sandbox::lab::create(&lab.paths).unwrap();
    let now = chrono::Utc::now();
    let mut board = df_core::model::Board::default();
    for (name, state, reason) in [
        ("shipped", df_core::model::ProjectState::Delivered, None),
        ("busy", df_core::model::ProjectState::InProgress, None),
        (
            "stuck",
            df_core::model::ProjectState::Blocked,
            Some("CI problem 3f9a survived 3 attempts; waiting for the user"),
        ),
    ] {
        board.projects.push(df_core::model::Project {
            name: name.into(),
            repo: format!("acme/{name}"),
            spec_sha256: "x".into(),
            specs: Vec::new(),
            state,
            blocked_reason: reason.map(str::to_string),
            coordinator: None,
            queued: now.to_rfc3339(),
            delivered: (state == df_core::model::ProjectState::Delivered).then(|| now.to_rfc3339()),
            merged_prs: vec![1, 2],
        });
    }
    board.save(&lab.paths.board()).unwrap();
    let meter = df_hub::usage::UsageMeter::new(lab.paths.usage());
    for (h, t) in [
        (df_core::roles::HarnessId::ClaudeCode, 12000),
        (df_core::roles::HarnessId::OpenCode, 3400),
    ] {
        meter
            .record(&df_hub::usage::UsageRecord {
                ts: now,
                harness: h,
                model: "m".into(),
                role: df_core::roles::Role::Coder,
                agent: "coder-1".into(),
                team: None,
                project: None,
                tokens: t,
                input: 0,
                output: 0,
                cache_read: 0,
                cache_write: 0,
                turns: 2,
                duration_ms: 120_000,
            })
            .unwrap();
    }
    lab.ok(&["summary"]);
    let m = df_hub::mail::Mail::new(&lab.paths.dir)
        .read("user")
        .pop()
        .unwrap();
    assert_eq!(m.kind, df_hub::mail::Kind::Summary);
    for want in [
        "### Delivered",
        "**shipped**",
        "### In progress",
        "**busy**",
        "### Blocked",
        "**stuck** — CI problem 3f9a",
        "| claude-code | 12000 | 2 |",
        "| opencode | 3400 | 2 |",
    ] {
        assert!(m.body.contains(want), "{want} missing:\n{}", m.body);
    }
}

#[test]
fn disk_guard_pauses_the_lab_below_the_minimum() {
    let lab = Lab::with("disk_guard", |s| {
        let t = std::fs::read_to_string(s.lab_toml()).unwrap();
        std::fs::write(
            s.lab_toml(),
            t.replace("min_free_gib = 1", "min_free_gib = 1000000"),
        )
        .unwrap();
    });
    lab.start();
    lab.wait_for("the disk pause", 15, || {
        lab.status().state == LabState::Paused
    });
    let reason = lab.status().pause_reason.unwrap();
    assert!(
        reason.contains("GiB free on the state disk") && reason.contains("minimum 1000000 GiB"),
        "{reason}"
    );
    let o = lab.cmd(&["team", "start", "--role", "coder", "--brief", "x"]);
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("GiB free"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    // Space back: the pause lifts by itself.
    let t = std::fs::read_to_string(lab.state.lab_toml()).unwrap();
    std::fs::write(
        lab.state.lab_toml(),
        t.replace("min_free_gib = 1000000", "min_free_gib = 1"),
    )
    .unwrap();
    lab.wait_for("the pause lifted", 90, || {
        lab.status().state == LabState::Running
    });
}

#[test]
fn worktree_cleanup_after_merge() {
    let lab = Lab::new("wt_cleanup");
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
        "git init -q --bare {r} && git init -q -b main {s} && cd {s} && echo x > a && git add a && git -c user.name=t -c user.email=t@l commit -qm i && git push -q {r} main && git push -q {r} main:develop && \
         echo m > only-on-main && git add only-on-main && git -c user.name=t -c user.email=t@l commit -qm m && git push -q {r} main && \
         git -C {r} symbolic-ref HEAD refs/heads/trunk",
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
    lab.ok(&[
        "team",
        "start",
        "--role",
        "coordinator",
        "--project",
        "toy",
        "--brief",
        "lead",
    ]);
    lab.wait_agent("coordinator-toy", |s| s == AgentState::Idle, 20);
    let c = "coordinator-toy";
    // The remote's HEAD names no branch and main is ahead of develop: the task branch must
    // still start from develop.
    let script = "set -e; dark-factory project worktree add toy feat; cd /lab/projects/toy/worktrees/feat; test -f a; test ! -e only-on-main; echo y > b; git add b; git -c user.name=a -c user.email=a@l commit -qm b; \
        mkdir -p /lab/cache/target/toy/debug && echo obj > /lab/cache/target/toy/debug/x.o; \
        dark-factory broker push --project toy --branch df/feat; dark-factory broker pr-create --project toy --branch df/feat --title b --body b; dark-factory broker merge --project toy --pr 1; \
        dark-factory project worktree add toy next; test -f /lab/projects/toy/worktrees/next/b";
    // The next task starts from develop *with* the merged change (the lab cannot fetch from
    // GitHub; the broker's mirror brings it in).
    let (out, err, code) = lab.inside(c, script);
    assert_eq!(code, Some(0), "{out}{err}");
    assert!(
        !lab.paths.projects().join("toy/worktrees/feat").exists(),
        "merged worktree kept"
    );
    assert!(
        lab.paths.cache().join("target/toy/debug/x.o").exists(),
        "the project's shared build cache was removed with a worktree"
    );
    assert!(
        lab.paths.projects().join("toy/repo/.git").exists(),
        "the clone itself must stay"
    );
}
