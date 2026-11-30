//! A killed lab leaves no blocker (pitfalls 1, 3 and 8). Leftover runtime state whose owner is
//! dead is reclaimed; a live init, a socket with a listener, a non-socket file and an unreadable
//! state file are refused; no lab file is ever deleted by start.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::time::Duration;

use df_sandbox::recovery::{self, InitState, RecoveryError};
use df_sandbox::{Container, StartError};

fn setup_bin() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_df-sandbox-setup"))
}

fn plant_lab_files(lab: &common::TestLab) -> Vec<std::path::PathBuf> {
    let files = vec![
        lab.paths.projects().join("toy/repo/README.md"),
        lab.paths.projects().join("toy/worktrees/main/src/lib.rs"),
        lab.paths
            .home("orchestrator")
            .join(".claude/projects/x/session.jsonl"),
        lab.paths.memory_db(),
    ];
    for f in &files {
        fs::create_dir_all(f.parent().unwrap()).unwrap();
        fs::write(f, "keep me").unwrap();
    }
    files
}

fn kill9(pid: i32) {
    // SAFETY: test kills a process it started.
    unsafe { libc::kill(pid, libc::SIGKILL) };
}

#[test]
fn recovery_after_kill9_the_next_start_works() {
    let lab = common::TestLab::new("killed");
    let files = plant_lab_files(&lab);
    let c = lab.start(vec![]);
    let state = InitState::load(&lab.paths.init_state()).unwrap().unwrap();
    assert_eq!(state.init_pid, c.init_pid);
    // kill -9 the setup helper (as if the host service died) and the init.
    kill9(state.setup_pid);
    kill9(state.init_pid);
    std::thread::sleep(Duration::from_millis(300));
    std::mem::forget(c);
    assert!(lab.paths.init_state().exists(), "state left behind");
    assert!(lab.paths.init_socket().exists(), "socket left behind");
    let mut c2 = lab.start(vec![]);
    let (out, _, code) = lab.sh("cat /lab/projects/toy/repo/README.md");
    assert_eq!((out.as_str(), code), ("keep me", Some(0)));
    c2.stop(Duration::from_secs(1));
    for f in files {
        assert_eq!(
            fs::read_to_string(&f).unwrap(),
            "keep me",
            "{} lost",
            f.display()
        );
    }
}

#[test]
fn recovery_refuses_a_live_init() {
    let lab = common::TestLab::new("live");
    let mut c = lab.start(vec![]);
    let err = Container::start(&lab.config(vec![]), setup_bin(), &lab.paths)
        .err()
        .expect("second start refused");
    assert!(
        matches!(err, StartError::Recovery(RecoveryError::Live { pid, .. }) if pid == c.init_pid),
        "{err}"
    );
    assert!(err.to_string().contains("already running"));
    c.stop(Duration::from_secs(1));
}

#[test]
fn recovery_refuses_a_socket_with_a_listener() {
    let lab = common::TestLab::new("listener");
    // The init socket with a live listener: the container start is refused.
    fs::create_dir_all(lab.paths.inner_run()).unwrap();
    let _l = UnixListener::bind(lab.paths.init_socket()).unwrap();
    let err = Container::start(&lab.config(vec![]), setup_bin(), &lab.paths)
        .err()
        .expect("refused");
    assert!(
        matches!(err, StartError::Recovery(RecoveryError::Listening { .. })),
        "{err}"
    );
    assert!(lab.paths.init_socket().exists(), "live socket removed");
    // The host service's socket with a live listener: the service's own reclaim is refused.
    let sock = lab.paths.run().join("sock/hub.sock");
    fs::create_dir_all(sock.parent().unwrap()).unwrap();
    let _h = UnixListener::bind(&sock).unwrap();
    let err = recovery::reclaim(&lab.paths, None).unwrap_err();
    assert!(matches!(err, RecoveryError::Listening { .. }), "{err}");
    assert!(sock.exists(), "live socket removed");
}

#[test]
fn recovery_refuses_a_non_socket_file() {
    let lab = common::TestLab::new("nonsock");
    fs::create_dir_all(lab.paths.inner_run()).unwrap();
    fs::write(lab.paths.init_socket(), "not a socket").unwrap();
    let err = Container::start(&lab.config(vec![]), setup_bin(), &lab.paths)
        .err()
        .expect("refused");
    assert!(
        matches!(err, StartError::Recovery(RecoveryError::NotSocket { .. })),
        "{err}"
    );
    assert_eq!(
        fs::read_to_string(lab.paths.init_socket()).unwrap(),
        "not a socket"
    );
}

#[test]
fn recovery_refuses_an_unreadable_state_file() {
    let lab = common::TestLab::new("unreadable");
    fs::create_dir_all(lab.paths.run()).unwrap();
    fs::write(lab.paths.init_state(), "{}").unwrap();
    fs::set_permissions(lab.paths.init_state(), fs::Permissions::from_mode(0o000)).unwrap();
    let err = Container::start(&lab.config(vec![]), setup_bin(), &lab.paths)
        .err()
        .expect("refused");
    assert!(
        matches!(err, StartError::Recovery(RecoveryError::Unreadable { .. })),
        "{err}"
    );
    fs::set_permissions(lab.paths.init_state(), fs::Permissions::from_mode(0o600)).unwrap();
    // Garbage content is also refused, not deleted.
    fs::write(lab.paths.init_state(), "garbage").unwrap();
    let err = recovery::reclaim(&lab.paths, None).unwrap_err();
    assert!(matches!(err, RecoveryError::Unreadable { .. }));
    assert!(lab.paths.init_state().exists());
}

#[test]
fn recovery_reclaims_a_dead_state_and_dead_sockets_only() {
    let lab = common::TestLab::new("dead");
    let files = plant_lab_files(&lab);
    fs::create_dir_all(lab.paths.run().join("sock")).unwrap();
    // A state whose pid is long gone, and sockets whose listener was dropped.
    let dead = InitState {
        lab: "dead".into(),
        init_pid: i32::MAX - 3,
        init_starttime: 1,
        setup_pid: i32::MAX - 4,
        host_pid: i32::MAX - 5,
        boot_id: recovery::boot_id(),
        started: "x".into(),
        cgroup: None,
    };
    df_core::fsutil::write_json_atomic(&lab.paths.init_state(), &dead, 0o600).unwrap();
    for s in recovery::runtime_sockets(&lab.paths) {
        fs::create_dir_all(s.parent().unwrap()).unwrap();
        drop(UnixListener::bind(&s).unwrap());
    }
    // Other tests fork children concurrently; a fork briefly holds a copy of every fd until its
    // exec closes it. Let that window pass so the listeners are really gone.
    std::thread::sleep(std::time::Duration::from_millis(500));
    let r = recovery::reclaim(&lab.paths, None).unwrap();
    assert_eq!(r.paths.len(), 4, "{r:?}");
    for f in files {
        assert!(f.exists(), "{} deleted", f.display());
    }
    // A state from before a reboot is dead even if its pid exists now.
    let rebooted = InitState {
        init_pid: std::process::id() as i32,
        boot_id: "another-boot".into(),
        ..dead
    };
    assert!(!rebooted.is_alive());
}

#[test]
fn recovery_stop_leaves_no_init_and_is_repeatable() {
    let lab = common::TestLab::new("stopped");
    let mut c = lab.start(vec![]);
    let pid = c.init_pid;
    let first = c.stop(Duration::from_millis(300));
    assert!(first.graceful || first.forced);
    let second = c.stop(Duration::from_millis(300));
    assert!(
        !second.graceful && !second.forced,
        "second stop is a no-op, not an error"
    );
    assert!(!df_core::fsutil::pid_alive(pid), "init survived stop");
    assert!(
        recovery::orphan_inits("stopped", None).is_empty(),
        "orphan df-init left"
    );
    assert!(!lab.paths.init_state().exists());
    let mut c = lab.start(vec![]);
    c.stop(Duration::from_millis(300));
}

#[test]
fn recovery_kills_orphans_left_in_the_lab_cgroup() {
    let limits = df_sandbox::config::CgroupLimits {
        cpu_percent: 100,
        memory_mib: 256,
        pids_max: 64,
    };
    let Ok(cg) = df_sandbox::cgroup::create("df-test-recovery", &limits) else {
        eprintln!("skipped: no delegated cgroup on this machine");
        return;
    };
    let mut orphan = std::process::Command::new("sleep")
        .arg("300")
        .spawn()
        .unwrap();
    fs::write(cg.join("cgroup.procs"), orphan.id().to_string()).unwrap();
    let lab = common::TestLab::new("cg");
    let r = recovery::reclaim(&lab.paths, Some(&cg)).unwrap();
    assert_eq!(r.orphans_killed, 1);
    let status = orphan.wait().unwrap();
    assert!(!status.success(), "orphan survived");
    assert!(cg.exists(), "the lab cgroup is kept for the next container");
    df_sandbox::cgroup::remove(&cg).unwrap();
}
