//! `dark-factory lab run`: the host service for one lab. It owns the container (from its main
//! thread, which lives as long as the lab: the container's parent-death signal is tied to it),
//! serves the hub and the egress proxy, and runs the monitors: heartbeat watchdog, disk guard,
//! pause expiry and the daily summary. systemd runs it as `dark-factory.service`.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use df_core::paths::{LabPaths, StatePaths};
use df_core::status::LabState;
use df_hub::control::PauseKind;
use df_sandbox::config::{Bind, CgroupLimits};
use df_sandbox::egress::{self, EgressPolicy};
use df_sandbox::{Container, ContainerConfig};
use serde_json::json;

use crate::host::hub::Hub;
use crate::host::{harness, watchdog};

/// The directory holding `dark-factory`, `df-init` and `df-sandbox-setup`.
pub fn bin_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| "/usr/bin".into())
}

pub fn companion(name: &str) -> PathBuf {
    let here = bin_dir().join(name);
    if here.exists() {
        return here;
    }
    PathBuf::from("/usr/lib/dark-factory").join(name)
}

fn daemon_pid_file(lab: &LabPaths) -> PathBuf {
    lab.run().join("daemon.pid")
}

/// The running daemon's pid, if any.
pub fn running_daemon(lab: &LabPaths) -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(daemon_pid_file(lab))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let cmd = String::from_utf8_lossy(&cmd);
    (df_core::fsutil::pid_alive(pid) && cmd.contains("dark-factory") && cmd.contains("\0run\0"))
        .then_some(pid)
}

fn build_config(
    state: &StatePaths,
    lab: &LabPaths,
    avail: &std::collections::BTreeMap<df_core::roles::HarnessId, df_harness::Availability>,
    cgroup: Option<PathBuf>,
) -> Result<ContainerConfig, String> {
    let mut binds = ContainerConfig::system_binds();
    binds.push(Bind::ro(
        std::env::current_exe().unwrap_or_else(|_| companion("dark-factory")),
        "/opt/df/bin/dark-factory",
    ));
    binds.push(Bind::ro(companion("df-init"), "/opt/df/bin/df-init"));
    binds.extend(harness::container_binds(avail, &lab.run().join("login"))?);
    // The container's resolver: hosts resolved on the host when the proxy starts, bind-mounted
    // over the host's read-only /etc (a mount on top of a read-only bind needs no write to it).
    binds.push(Bind::ro(lab.run().join("etc-hosts"), "/etc/hosts"));
    binds.push(Bind::ro(
        lab.run().join("etc-resolv.conf"),
        "/etc/resolv.conf",
    ));
    let mirrors = lab.dir.join("broker");
    let _ = std::fs::create_dir_all(&mirrors);
    binds.push(Bind::ro(&mirrors, df_core::paths::inside::MIRRORS));
    let profile = state.root.join("profile");
    if profile.is_dir() {
        binds.push(Bind::ro(&profile, df_core::paths::inside::PROFILE));
    }
    let _ = std::fs::create_dir_all(lab.specs());
    let _ = std::fs::create_dir_all(lab.root().join("specs"));
    move_old_drafts(lab);
    binds.push(Bind::ro(lab.specs(), df_core::paths::inside::SPECS));
    Ok(ContainerConfig {
        lab: lab.name.clone(),
        lab_root: lab.root(),
        run_dir: lab.run(),
        socket_dir: lab.run().join("sock"),
        binds,
        init_argv: vec![
            "/opt/df/bin/df-init".into(),
            "--lab".into(),
            lab.name.clone(),
        ],
        init_env: vec![
            (
                "PATH".into(),
                "/opt/df/bin:/usr/local/bin:/usr/bin:/bin".into(),
            ),
            ("DF_LAB".into(), lab.name.clone()),
            ("LANG".into(), "C.UTF-8".into()),
            ("HOME".into(), "/lab".into()),
        ],
        hostname: format!("lab-{}", lab.name),
        cgroup,
    })
}

/// Drafts written while `/lab/specs` was not mounted landed in `root/specs`, under the mount
/// point: move them to the drafts folder, where they stay visible and writable.
fn move_old_drafts(lab: &LabPaths) {
    let drafts = lab.spec_drafts();
    let _ = std::fs::create_dir_all(&drafts);
    let Ok(entries) = std::fs::read_dir(lab.root().join("specs")) else {
        return;
    };
    for e in entries.flatten() {
        let to = drafts.join(e.file_name());
        if e.file_type().is_ok_and(|t| t.is_file()) && !to.exists() {
            let _ = std::fs::rename(e.path(), to);
        }
    }
}

/// Runs the lab until it is stopped. Returns the process exit code.
pub fn run(state: StatePaths, lab_name: &str) -> i32 {
    let lab = state.lab(lab_name);
    if let Err(e) = df_sandbox::lab::create(&lab) {
        eprintln!("cannot create lab {lab_name}: {e}");
        return 1;
    }
    if let Some(pid) = running_daemon(&lab) {
        eprintln!("lab {lab_name} is already running (service pid {pid})");
        return 1;
    }
    let _ = std::fs::write(daemon_pid_file(&lab), std::process::id().to_string());
    // SAFETY: plain signal setup; the handler stores to an atomic only.
    static TERM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    extern "C" fn on_term(_: libc::c_int) {
        TERM.store(true, Ordering::SeqCst);
    }
    unsafe {
        libc::signal(libc::SIGTERM, on_term as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_term as *const () as libc::sighandler_t);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    let hub = Hub::new(state.clone(), lab.clone());
    let code = run_inner(&state, &lab, &hub, &TERM);
    let _ = std::fs::remove_file(daemon_pid_file(&lab));
    code
}

fn fail(hub: &Hub, msg: String) -> i32 {
    let _ = hub.log().append(&format!("lab start failed: {msg}"));
    hub.with_status(|s| {
        s.state = LabState::Stopped;
        s.set_lifecycle_error(msg.clone());
    });
    eprintln!("{msg}");
    1
}

fn run_inner(
    state: &StatePaths,
    lab: &LabPaths,
    hub: &Arc<Hub>,
    term: &'static std::sync::atomic::AtomicBool,
) -> i32 {
    hub.with_status(|s| {
        s.state = LabState::Starting;
        s.last_error = None;
    });
    let settings = hub.settings();
    let roles = match df_core::roles::RolesConfig::load(&state.roles_toml()) {
        Ok(r) => r,
        Err(e) => return fail(hub, e.to_string()),
    };
    let avail = harness::all();
    let problems = harness::check_roles(&roles, &avail);
    if !problems.is_empty() {
        return fail(hub, problems.join("; "));
    }
    // Hard limits.
    let limits = CgroupLimits {
        cpu_percent: settings.limits.cpu_percent,
        memory_mib: settings.limits.memory_mib,
        pids_max: settings.limits.pids_max,
    };
    let cgroup = match df_sandbox::cgroup::create(&lab.cgroup_name(), &limits) {
        Ok(p) => Some(p),
        Err(e) if std::env::var_os("DF_ALLOW_NO_CGROUP").is_some() => {
            let _ = hub
                .log()
                .append(&format!("warning: running without cgroup limits: {e}"));
            None
        }
        Err(e) => return fail(hub, format!("cannot set the lab's hard limits: {e}")),
    };
    // Host services.
    let sock_dir = lab.run().join("sock");
    let _ = std::fs::create_dir_all(&sock_dir);
    if let Err(e) = df_sandbox::recovery::reclaim(lab, None) {
        return fail(hub, e.to_string());
    }
    let hub_listener = match egress::bind(&sock_dir.join("hub.sock")) {
        Ok(l) => l,
        Err(e) => {
            return fail(
                hub,
                format!(
                    "cannot listen on {}: {e}",
                    sock_dir.join("hub.sock").display()
                ),
            );
        }
    };
    {
        let h = hub.clone();
        std::thread::spawn(move || h.serve(hub_listener));
    }
    let policy = Arc::new(RwLock::new(EgressPolicy::for_roles(
        &roles,
        &settings.egress.registries,
    )));
    write_resolver(lab, &policy.read().unwrap_or_else(|e| e.into_inner()));
    match egress::bind(&sock_dir.join("proxy.sock")) {
        Ok(l) => {
            let (p, h) = (policy.clone(), hub.clone());
            std::thread::spawn(move || {
                egress::serve(
                    l,
                    p,
                    Arc::new(move |d: egress::Decision| {
                        if !d.allowed {
                            h.audit("egress", "denied", json!({"target": d.target}));
                        }
                    }),
                )
            });
        }
        Err(e) => return fail(hub, format!("cannot start the egress proxy: {e}")),
    }
    spawn_monitors(state.clone(), lab.clone(), hub.clone(), policy);
    hub.audit("host", "lab_start", json!({"lab": lab.name}));

    let setup = companion("df-sandbox-setup");
    let mut backoff = Duration::from_secs(5);
    loop {
        let avail = harness::all();
        let cfg = match build_config(state, lab, &avail, cgroup.clone()) {
            Ok(c) => c,
            Err(e) => return fail(hub, e),
        };
        let mut container = match Container::start(&cfg, &setup, lab) {
            Ok(c) => c,
            Err(e) => return fail(hub, format!("container start failed: {e}")),
        };
        if let Err(e) = container.wait_ready(Duration::from_secs(20)) {
            container.stop(Duration::from_secs(2));
            return fail(hub, format!("lab init did not start: {e}"));
        }
        hub.with_status(|s| {
            s.state = LabState::Running;
            s.init_pid = Some(container.init_pid);
            s.last_error = None;
        });
        let started = Instant::now();
        // Wait for a stop request or an unexpected exit.
        let requested = loop {
            if hub.stop.load(Ordering::SeqCst) || term.load(Ordering::SeqCst) {
                break true;
            }
            if !container.is_running() {
                break false;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        if requested {
            hub.with_status(|s| s.state = LabState::Stopping);
            let s = hub.settings().sessions;
            let budget = Duration::from_secs(s.stop_turn_timeout_secs + 3 * s.stop_grace_secs + 10);
            let graceful = df_init::proto::call(
                &lab.init_socket(),
                &df_init::proto::InitRequest::Shutdown,
                None,
            )
            .is_ok();
            let end = Instant::now() + budget;
            while graceful && Instant::now() < end && container.is_running() {
                std::thread::sleep(Duration::from_millis(50));
            }
            let report = container.stop(Duration::from_secs(s.stop_grace_secs));
            hub.audit(
                "host",
                "lab_stop",
                json!({"graceful": graceful && !report.forced}),
            );
            hub.with_status(|st| {
                st.state = LabState::Stopped;
                st.init_pid = None;
                for a in st.agents.iter_mut() {
                    if a.state.is_alive() {
                        a.state = df_core::status::AgentState::Stopped;
                    }
                    a.pid = None;
                }
                if report.forced {
                    st.set_lifecycle_error(
                        "stop: the lab init did not exit in time and was killed",
                    );
                }
            });
            if let Some(cg) = &cgroup {
                let _ = df_sandbox::cgroup::remove(cg);
            }
            for s in ["hub.sock", "proxy.sock"] {
                let _ = std::fs::remove_file(sock_dir.join(s));
            }
            return 0;
        }
        // The init died: say why, then restart the container with backoff.
        let why = format!("lab init exited unexpectedly: {}", container.stderr_tail());
        let _ = container.wait();
        let _ = hub.log().append(&why);
        hub.with_status(|s| {
            s.set_lifecycle_error(why.lines().next().unwrap_or("lab init exited").to_string())
        });
        if started.elapsed() > Duration::from_secs(300) {
            backoff = Duration::from_secs(5);
        }
        let end = Instant::now() + backoff;
        while Instant::now() < end
            && !hub.stop.load(Ordering::SeqCst)
            && !term.load(Ordering::SeqCst)
        {
            std::thread::sleep(Duration::from_millis(100));
        }
        backoff = (backoff * 2).min(Duration::from_secs(300));
        if hub.stop.load(Ordering::SeqCst) || term.load(Ordering::SeqCst) {
            hub.with_status(|s| s.state = LabState::Stopped);
            return 0;
        }
    }
}

fn spawn_monitors(
    state: StatePaths,
    lab: LabPaths,
    hub: Arc<Hub>,
    policy: Arc<RwLock<EgressPolicy>>,
) {
    std::thread::spawn(move || {
        let mut last_disk = Instant::now() - Duration::from_secs(3600);
        let mut last_watch = Instant::now();
        let mut last_login = Instant::now();
        let mut login_sync = crate::host::login_sync::LoginSync::new();
        loop {
            std::thread::sleep(Duration::from_secs(2));
            let settings = hub.settings();
            // Roles may change while the lab runs: keep the egress allowlist in step.
            let roles = hub.roles();
            let fresh = EgressPolicy::for_roles(&roles, &settings.egress.registries);
            *policy.write().unwrap_or_else(|e| e.into_inner()) = fresh.clone();
            // The container's /etc/hosts follows the allowlist (written in place, so the
            // bind-mounted file shows the update at once).
            write_resolver(&lab, &fresh);
            // Pause expiry shows in status at once.
            hub.with_control(|c| {
                c.expire(Utc::now());
            });
            hub.with_status(|_| {});
            if last_disk.elapsed() > Duration::from_secs(60) {
                last_disk = Instant::now();
                disk_guard(&state, &lab, &hub);
            }
            if last_watch.elapsed() > Duration::from_secs(60) {
                last_watch = Instant::now();
                let _ = watchdog::check(&state, &lab, true);
            }
            if last_login.elapsed() > Duration::from_secs(60) {
                last_login = Instant::now();
                let avail = harness::all();
                let home = harness::user_home();
                login_sync.tick_all(
                    &avail,
                    &home,
                    &lab.run().join("login"),
                    &lab.homes(),
                    &mut |detail| hub.audit("host", "login_synced", detail),
                );
            }
            crate::host::project::maybe_daily_summary(&lab);
        }
    });
}

/// Resolves the lab's allowed hosts **on the host** and writes the container's resolver files,
/// bound over the host's read-only `/etc`. Written in place, never by rename: the files are
/// bind-mounted into the container, which pins the inode, so a rewrite while the lab runs is
/// visible inside at once.
pub fn write_resolver(lab: &LabPaths, policy: &EgressPolicy) {
    let hosts = egress::hosts_file(policy, &format!("lab-{}", lab.name), resolve_host);
    let _ = std::fs::write(lab.run().join("etc-hosts"), hosts);
    let _ = std::fs::write(lab.run().join("etc-resolv.conf"), egress::resolv_conf());
}

/// The host's own resolver, used when the proxy starts.
fn resolve_host(host: &str) -> Vec<std::net::IpAddr> {
    use std::net::ToSocketAddrs;
    (host, 0)
        .to_socket_addrs()
        .map(|addrs| addrs.map(|a| a.ip()).collect())
        .unwrap_or_default()
}

/// Pauses the lab below the free-space minimum on the state disk; lifts the pause when it recovers.
pub fn disk_guard(state: &StatePaths, _lab: &LabPaths, hub: &Hub) -> Option<String> {
    let min = hub.settings().limits.min_free_gib * 1024 * 1024 * 1024;
    let free = df_core::fsutil::free_bytes(&state.root).unwrap_or(u64::MAX);
    let reason = (free < min).then(|| format!("only {:.1} GiB free on the state disk (minimum {} GiB); free some space and the lab resumes by itself", free as f64 / 1073741824.0, min / 1073741824));
    let paused = reason.is_some();
    // The whole read-modify-write runs under the hub's control lock, so it cannot erase a
    // slot queue entry or kill switch another thread wrote in the meantime.
    let fresh = hub.with_control(|c| {
        let had = c.pauses.iter().any(|p| p.kind == PauseKind::LowDisk);
        match &reason {
            Some(r) => c.set_pause(PauseKind::LowDisk, r, None),
            None => c.lift(&PauseKind::LowDisk),
        }
        !had
    });
    if paused
        && fresh
        && let Some(r) = &reason
    {
        let _ = hub.log().append(&format!("disk guard: {r}"));
        hub.audit("host", "disk_pause", json!({"free_bytes": free}));
    }
    hub.with_status(|_| {});
    reason
}
