//! The container's streaming exec writes to and reads from a running process, signals it, and
//! reports its exit; stopping the container kills the process.

mod common;

use std::time::Duration;

use df_sandbox::exec::{ExecProcess, ExecSpec, ServerMsg};

fn spec(script: &str) -> ExecSpec {
    ExecSpec {
        argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
        env: [("PATH".to_string(), "/usr/bin:/bin".to_string())].into(),
        cwd: "/lab".into(),
    }
}

fn next_stdout(p: &ExecProcess) -> String {
    loop {
        match p
            .events
            .recv_timeout(Duration::from_secs(10))
            .expect("output in time")
        {
            ServerMsg::Stdout(s) => return s,
            ServerMsg::Stderr(_) => continue,
            other => panic!("unexpected {other:?}"),
        }
    }
}

#[test]
fn streaming_exec_talks_to_a_running_process() {
    let lab = common::TestLab::new("exec");
    let mut c = lab.start(vec![]);
    let mut p = ExecProcess::spawn(
        &lab.sock(),
        &spec("while read l; do echo \"got:$l\"; done; echo bye; exit 7"),
    )
    .unwrap();
    assert!(p.pid > 1, "pid inside the container");
    p.write_stdin("one\n").unwrap();
    assert_eq!(next_stdout(&p), "got:one\n");
    p.write_stdin("two\n").unwrap();
    assert_eq!(next_stdout(&p), "got:two\n");
    p.close_stdin().unwrap();
    let (out, _, exit) = p.wait_output(Duration::from_secs(10));
    assert_eq!(out, "bye\n");
    assert_eq!(
        exit,
        Some(ServerMsg::Exit {
            code: Some(7),
            signal: None
        })
    );
    c.stop(Duration::from_secs(2));
}

#[test]
fn streaming_exec_signals_and_reports_the_signal() {
    let lab = common::TestLab::new("signal");
    let mut c = lab.start(vec![]);
    let mut p = ExecProcess::spawn(&lab.sock(), &spec("echo ready; exec sleep 300")).unwrap();
    assert_eq!(next_stdout(&p), "ready\n");
    p.signal(libc::SIGTERM).unwrap();
    let (_, _, exit) = p.wait_output(Duration::from_secs(10));
    assert_eq!(
        exit,
        Some(ServerMsg::Exit {
            code: None,
            signal: Some(libc::SIGTERM)
        })
    );
    c.stop(Duration::from_secs(2));
}

#[test]
fn streaming_exec_process_dies_with_the_container() {
    let lab = common::TestLab::new("dies");
    let mut c = lab.start(vec![]);
    let p = ExecProcess::spawn(&lab.sock(), &spec("echo $$; exec sleep 300")).unwrap();
    assert_eq!(next_stdout(&p), "1\n".replace('1', &p.pid.to_string()));
    // Find the host pid of the sleeper: it is a descendant of the init.
    let host_sleepers = || -> Vec<i32> {
        std::fs::read_dir("/proc")
            .unwrap()
            .flatten()
            .filter_map(|e| {
                let pid: i32 = e.file_name().to_string_lossy().parse().ok()?;
                let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
                let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
                let nspid = status
                    .lines()
                    .find(|l| l.starts_with("NSpid:"))?
                    .to_string();
                (cmd.starts_with(b"sleep\x00300") && nspid.split_whitespace().count() == 3)
                    .then_some(pid)
            })
            .collect()
    };
    // The shell printed its pid before it exec'd sleep: wait for the exec.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut before = host_sleepers();
    while before.is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        before = host_sleepers();
    }
    assert!(!before.is_empty(), "sleeper visible from the host");
    let r = c.stop(Duration::from_secs(1));
    assert!(r.graceful || r.forced);
    // The kernel kills the namespace's processes when its init dies; on a loaded machine that
    // takes more than a moment, so wait for it rather than sleep a fixed time.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while before.iter().any(|p| df_core::fsutil::pid_alive(*p))
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    for pid in before {
        assert!(
            !df_core::fsutil::pid_alive(pid),
            "process {pid} survived the container stop"
        );
    }
    assert!(matches!(
        p.events.recv_timeout(Duration::from_secs(5)),
        Ok(ServerMsg::Exit { .. }) | Err(_)
    ));
}
