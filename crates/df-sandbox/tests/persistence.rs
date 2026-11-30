//! The lab container persists: projects, worktrees, agent homes and session stores survive
//! Stop, Start, a crash and a reboot; only `lab destroy`, after confirmation, removes them.

mod common;

use std::fs;
use std::time::Duration;

#[test]
fn persistence_survives_stop_start_crash_and_reboot() {
    let lab = common::TestLab::new("persist");
    let mut c = lab.start(vec![]);
    let script = "set -e; mkdir -p /lab/projects/toy/repo /lab/projects/toy/worktrees/feat /lab/home/orchestrator/.claude/projects/p; \
        echo spec > /lab/projects/toy/repo/SPEC.md; echo wip > /lab/projects/toy/worktrees/feat/wip.rs; \
        echo '{\"turn\":1}' > /lab/home/orchestrator/.claude/projects/p/session.jsonl; mkdir -p /lab/memory; echo m > /lab/memory/memory.db";
    assert_eq!(lab.sh(script).2, Some(0));
    let check = |lab: &common::TestLab| {
        let (out, err, code) = lab.sh("cat /lab/projects/toy/repo/SPEC.md /lab/projects/toy/worktrees/feat/wip.rs /lab/home/orchestrator/.claude/projects/p/session.jsonl /lab/memory/memory.db");
        assert_eq!(code, Some(0), "{err}");
        assert_eq!(out, "spec\nwip\n{\"turn\":1}\nm\n");
    };
    // Stop and Start.
    c.stop(Duration::from_secs(1));
    let mut c = lab.start(vec![]);
    check(&lab);
    // Crash: kill -9 the init.
    // SAFETY: killing the init we started.
    unsafe { libc::kill(c.init_pid, libc::SIGKILL) };
    let _ = c.wait();
    let mut c = lab.start(vec![]);
    check(&lab);
    // Reboot: the runtime state records another boot; everything on disk stays.
    c.stop(Duration::from_secs(1));
    let mut c = lab.start(vec![]);
    check(&lab);
    c.stop(Duration::from_secs(1));
}

#[test]
fn persistence_only_destroy_with_confirmation_removes_the_lab() {
    let lab = common::TestLab::new("gone");
    fs::create_dir_all(lab.paths.projects().join("toy")).unwrap();
    let err = df_sandbox::lab::destroy(&lab.paths, "nope").unwrap_err();
    assert!(err.to_string().contains("retype the lab name"));
    assert!(lab.paths.projects().join("toy").exists());
    let mut c = lab.start(vec![]);
    let err = df_sandbox::lab::destroy(&lab.paths, "gone").unwrap_err();
    assert!(err.to_string().contains("is running"), "{err}");
    c.stop(Duration::from_secs(1));
    df_sandbox::lab::destroy(&lab.paths, "gone").unwrap();
    assert!(!lab.paths.dir.exists());
}
