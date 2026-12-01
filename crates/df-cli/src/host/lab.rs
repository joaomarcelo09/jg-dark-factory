//! `dark-factory lab create|start|stop|status|destroy`.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use df_core::paths::StatePaths;
use df_core::status::{AgentState, AgentStatus, LabState, LabStatus};
use df_hub::proto::HubRequest;

use crate::host::daemon::{companion, running_daemon};

pub const SERVICE: &str = "dark-factory.service";

fn systemd_managed(lab: &str) -> bool {
    if std::env::var_os("DF_NO_SYSTEMD").is_some() || lab != "main" {
        return false;
    }
    Command::new("systemctl")
        .args(["--user", "cat", SERVICE])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Starts the lab's host service (through systemd when the unit is installed) and waits until
/// the lab is running.
pub fn start(state: &StatePaths, lab_name: &str, timeout: Duration) -> Result<LabStatus, String> {
    let lab = state.lab(lab_name);
    df_sandbox::lab::create(&lab).map_err(|e| e.to_string())?;
    if running_daemon(&lab).is_none() {
        if systemd_managed(lab_name) {
            let s = Command::new("systemctl")
                .args(["--user", "start", SERVICE])
                .status()
                .map_err(|e| format!("cannot run systemctl: {e}"))?;
            if !s.success() {
                return Err(format!(
                    "systemctl --user start {SERVICE} failed ({s}); see `journalctl --user -u {SERVICE}`"
                ));
            }
        } else {
            spawn_detached(state, lab_name)?;
        }
    }
    let end = Instant::now() + timeout;
    loop {
        let st = LabStatus::load(&lab.status())
            .ok()
            .flatten()
            .unwrap_or_default();
        let daemon = running_daemon(&lab);
        if daemon.is_some()
            && matches!(
                st.state,
                LabState::Running | LabState::PausedUntil | LabState::Paused
            )
        {
            return Ok(st);
        }
        if daemon.is_none() && Instant::now() > end - timeout + Duration::from_secs(2) {
            let why = st
                .last_error
                .clone()
                .unwrap_or_else(|| "the lab service exited; see the supervisor log".into());
            return Err(why);
        }
        if Instant::now() > end {
            return Err(format!(
                "the lab did not reach running within {timeout:?} (state {:?})",
                st.state
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Runs `dark-factory lab run` in the background, its output kept in an owner-only log.
fn spawn_detached(state: &StatePaths, lab_name: &str) -> Result<(), String> {
    let lab = state.lab(lab_name);
    let log_path = lab.dir.join("service.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| e.to_string())?;
    let _ = std::fs::set_permissions(
        &log_path,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    );
    let exe = std::env::current_exe().unwrap_or_else(|_| companion("dark-factory"));
    let mut cmd = Command::new(exe);
    cmd.args([
        "--state-dir",
        &state.root.display().to_string(),
        "lab",
        "run",
        "--lab",
        lab_name,
    ])
    .stdin(Stdio::null())
    .stdout(log.try_clone().map_err(|e| e.to_string())?)
    .stderr(log);
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    // SAFETY: setsid in the child before exec detaches it from our session.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start the lab service: {e}"))?;
    // Reap the service when it exits, so a long-lived caller never keeps a zombie.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Stops the lab: every agent and the init stop, every file stays. Waits until it is done.
pub fn stop(state: &StatePaths, lab_name: &str, timeout: Duration) -> Result<LabStatus, String> {
    let lab = state.lab(lab_name);
    let Some(pid) = running_daemon(&lab) else {
        // Nothing runs: reclaim what a crash left and report stopped.
        let _ = df_sandbox::recovery::reclaim(
            &lab,
            df_sandbox::cgroup::lab_path(&lab.cgroup_name())
                .ok()
                .as_deref(),
        );
        let mut st = LabStatus::load(&lab.status())
            .ok()
            .flatten()
            .unwrap_or_default();
        st.lab = lab_name.into();
        st.state = LabState::Stopped;
        st.init_pid = None;
        for a in st.agents.iter_mut() {
            a.pid = None;
            if a.state.is_alive() {
                a.state = df_core::status::AgentState::Stopped;
            }
        }
        let _ = st.save(&lab.status());
        return Ok(st);
    };
    let sock = lab.run().join("sock/hub.sock");
    if df_hub::proto::call(&sock, &HubRequest::Stop).is_err() {
        // SAFETY: asking our own service to stop.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    let end = Instant::now() + timeout;
    while Instant::now() < end && df_core::fsutil::pid_alive(pid) {
        std::thread::sleep(Duration::from_millis(50));
    }
    if df_core::fsutil::pid_alive(pid) {
        return Err(format!(
            "the lab service (pid {pid}) did not stop within {timeout:?}"
        ));
    }
    if systemd_managed(lab_name) {
        let _ = Command::new("systemctl")
            .args(["--user", "stop", SERVICE])
            .status();
    }
    Ok(LabStatus::load(&lab.status())
        .ok()
        .flatten()
        .unwrap_or_default())
}

pub fn status(state: &StatePaths, lab_name: &str) -> LabStatus {
    let lab = state.lab(lab_name);
    let mut st = LabStatus::load(&lab.status())
        .ok()
        .flatten()
        .unwrap_or_default();
    st.lab = lab_name.into();
    if running_daemon(&lab).is_none() && !matches!(st.state, LabState::Stopped) {
        st.state = LabState::Stopped;
        st.last_error = st.last_error.or(Some("the lab service is not running (it crashed or was killed); `dark-factory lab start` recovers it".into()));
    }
    st
}

/// The state column of `render_status`: while the agent waits for a slot it is `queued #N`,
/// not a plain `Starting` (a stale position never labels a running agent).
pub fn state_label(a: &AgentStatus) -> String {
    match (a.state, a.queued_position) {
        (AgentState::Starting, Some(position)) => format!("queued #{position}"),
        _ => format!("{:?}", a.state),
    }
}

pub fn render_status(st: &LabStatus) -> String {
    let mut s = format!("lab {}: {:?}", st.lab, st.state).replace("PausedUntil", "paused_until");
    if let Some(u) = &st.paused_until {
        let local = chrono::DateTime::parse_from_rfc3339(u)
            .map(|t| t.with_timezone(&chrono::Local).format("%H:%M").to_string())
            .unwrap_or_default();
        s.push_str(&format!(
            " (paused until {local}: {})",
            st.pause_reason.as_deref().unwrap_or("")
        ));
    }
    s.push('\n');
    for a in &st.agents {
        s.push_str(&format!(
            "  {:<22} {:<12} {:<10} {:<12} {:<28} pid {:<7} {:?}{}\n",
            a.name,
            a.role,
            a.team.as_deref().unwrap_or("-"),
            a.harness,
            a.model,
            a.pid.map_or("-".into(), |p| p.to_string()),
            state_label(a),
            a.turn_started
                .as_deref()
                .map(|t| format!(" since {t}"))
                .unwrap_or_default()
        ));
    }
    if let Some(e) = &st.last_turn_error {
        s.push_str(&format!("last turn error: {e}\n"));
    }
    if let Some(e) = &st.last_error {
        s.push_str(&format!("last error: {e}\n"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use df_core::roles::{HarnessId, Role};

    fn agent(state: AgentState, queued_position: Option<u32>) -> AgentStatus {
        AgentStatus {
            name: "coder-1".into(),
            role: Role::Coder,
            team: None,
            project: None,
            harness: HarnessId::Agy,
            model: "gemini-3.8-flash-low".into(),
            effort: None,
            pid: None,
            state,
            queued_position,
            session_id: None,
            turn_started: None,
            last_event: None,
            restarts: 0,
            started_by: None,
            cwd: None,
            warnings: vec![],
        }
    }

    #[test]
    fn a_queued_agent_shows_its_place_instead_of_starting() {
        assert_eq!(
            state_label(&agent(AgentState::Starting, Some(1))),
            "queued #1"
        );
        assert_eq!(
            state_label(&agent(AgentState::Starting, Some(3))),
            "queued #3"
        );
    }

    #[test]
    fn plain_states_are_unchanged() {
        assert_eq!(state_label(&agent(AgentState::Starting, None)), "Starting");
        assert_eq!(state_label(&agent(AgentState::Idle, None)), "Idle");
        // A stale position never labels a running or stopped agent.
        assert_eq!(state_label(&agent(AgentState::Working, Some(2))), "Working");
        assert_eq!(state_label(&agent(AgentState::Stopped, Some(2))), "Stopped");
    }
}
