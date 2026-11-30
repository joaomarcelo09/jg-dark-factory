//! Every agent can see every project, and starts where its Coordinator points it.

mod common;

use std::fs;
use std::time::Duration;

#[test]
fn shared_lab_worker_starts_in_its_worktree_and_reads_other_projects() {
    let lab = common::TestLab::new("shared");
    for (p, f) in [
        ("alpha", "worktrees/w1/main.rs"),
        ("beta", "repo/README.md"),
    ] {
        let path = lab.paths.projects().join(p).join(f);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, format!("{p}\n")).unwrap();
    }
    let mut c = lab.start(vec![]);
    let cwd = df_core::paths::worktree_dir("alpha", "w1");
    let (out, err, code) = lab.sh_in(
        "pwd; cat main.rs; cat /lab/projects/beta/repo/README.md; ls /lab/projects",
        cwd.to_str().unwrap(),
    );
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(
        out,
        "/lab/projects/alpha/worktrees/w1\nalpha\nbeta\nalpha\nbeta\n"
    );
    // And it can edit another project's worktree: no isolation inside the lab.
    assert_eq!(
        lab.sh("echo edit >> /lab/projects/beta/repo/README.md").2,
        Some(0)
    );
    assert_eq!(
        fs::read_to_string(lab.paths.projects().join("beta/repo/README.md")).unwrap(),
        "beta\nedit\n"
    );
    c.stop(Duration::from_secs(1));
}

#[test]
fn shared_lab_hides_the_user_home_and_has_no_direct_network() {
    let lab = common::TestLab::new("bounds");
    let mut c = lab.start(vec![]);
    let home = std::env::var("HOME").unwrap();
    let (out, _, _) = lab.sh(&format!("ls -A /home; test -e '{home}' && echo VISIBLE; cat /proc/net/route | wc -l; cat /proc/sys/kernel/hostname; id -u"));
    let lines: Vec<&str> = out.lines().collect();
    assert!(!out.contains("VISIBLE"), "user home visible: {out}");
    assert_eq!(lines[0], "1", "routes besides the header: {out}");
    assert_eq!(lines[1], "lab-bounds");
    assert_eq!(
        lines[2],
        nix::unistd::getuid().as_raw().to_string(),
        "agents run as the user's own uid"
    );
    // A direct connection fails: only loopback exists.
    let (_, _, code) = lab.sh("exec 3<>/dev/tcp/1.1.1.1/443 && echo connected");
    assert_ne!(code, Some(0));
    c.stop(Duration::from_secs(1));
}

#[test]
fn shared_lab_every_mount_is_checked() {
    // Read-only binds are really read-only, the lab is writable, /proc is the lab's own.
    let lab = common::TestLab::new("mounts");
    let mut c = lab.start(vec![]);
    let (out, _, _) = lab.sh("touch /usr/x 2>/dev/null || echo usr-ro; touch /etc/x 2>/dev/null || echo etc-ro; touch /opt/df/bin/df-init 2>/dev/null || echo bin-ro; touch /lab/x && echo lab-rw; touch /tmp/x && echo tmp-rw; echo $$; ls /proc | grep -c '^[0-9]'");
    let l: Vec<&str> = out.lines().collect();
    assert_eq!(
        &l[..5],
        ["usr-ro", "etc-ro", "bin-ro", "lab-rw", "tmp-rw"],
        "{out}"
    );
    let procs: usize = l[6].parse().unwrap();
    assert!(procs < 10, "/proc shows host processes: {procs}");
    c.stop(Duration::from_secs(1));
}
