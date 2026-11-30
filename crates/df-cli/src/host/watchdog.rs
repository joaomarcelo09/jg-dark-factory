//! `dark-factory watchdog check`: run by a systemd timer every 2 hours, and by the host service
//! every minute (which acts once the Orchestrator heartbeat is older than 15 minutes).

use chrono::{DateTime, Utc};
use df_core::paths::{LabPaths, StatePaths};
use df_core::settings::LabSettings;
use df_core::status::{AgentState, LabState, LabStatus};
use df_hub::control::{Control, PauseKind};
use df_hub::mail::{Kind, Mail};
use df_hub::watchdog::{Action, Inputs, WatchdogState, decide};
use df_init::proto::{InitRequest, TeamStart};

fn state_file(lab: &LabPaths) -> std::path::PathBuf {
    lab.dir.join("watchdog.json")
}

const WAKE_BRIEF: &str = "The host watchdog found the lab stalled: the Orchestrator heartbeat is stale or the Orchestrator is down. Follow your skill: check `dark-factory team status`, restart the Orchestrator (and any Coordinator of a project in progress that is down) with `dark-factory team restart <agent>`, and report one line per agent.";

pub fn check(state: &StatePaths, lab: &LabPaths, in_daemon: bool) -> Result<Action, String> {
    let settings = LabSettings::load(&state.lab_toml())?;
    let status = LabStatus::load(&lab.status())
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let daemon = crate::host::daemon::running_daemon(lab);
    // The service itself is down although nobody stopped it: start it again.
    if daemon.is_none() && !in_daemon {
        if matches!(status.state, LabState::Stopped) || !df_sandbox::lab::exists(lab) {
            return Ok(Action::Healthy);
        }
        crate::host::lab::start(state, &lab.name, std::time::Duration::from_secs(60))?;
        return Ok(Action::Wake { attempt: 0 });
    }
    let control = Control::load(&lab.dir);
    let now = Utc::now();
    let orch = status.agent("orchestrator");
    let inputs = Inputs {
        now,
        heartbeat: status
            .heartbeat
            .as_deref()
            .and_then(|h| DateTime::parse_from_rfc3339(h).ok())
            .map(|h| h.with_timezone(&Utc)),
        orchestrator_alive: orch.is_some_and(|a| a.state.is_alive() && a.state != AgentState::Hung),
        paused_for_usage: control
            .pauses
            .iter()
            .any(|p| p.kind == PauseKind::UsageLimit && p.until.is_some_and(|u| u > now)),
        lab_running: matches!(
            status.state,
            LabState::Running | LabState::PausedUntil | LabState::Paused
        ),
    };
    let mut st: WatchdogState = std::fs::read(state_file(lab))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let action = decide(&settings.watchdog, &mut st, &inputs);
    let _ = df_core::fsutil::write_json_atomic(&state_file(lab), &st, 0o600);
    match &action {
        Action::Wake { attempt } => {
            let req = InitRequest::TeamStart(TeamStart {
                role: "wake-up".into(),
                project: None,
                worktree: None,
                harness: None,
                model: None,
                effort: None,
                brief: WAKE_BRIEF.into(),
                name: Some(format!("wake-up-{attempt}-{}", now.format("%H%M%S"))),
            });
            let r = df_init::proto::call(&lab.init_socket(), &req, Some("host"))
                .map_err(|e| format!("cannot reach the lab init: {e}"))?;
            df_core::audit::AuditLog::new(lab.audit())
                .append(
                    "watchdog",
                    "wake",
                    serde_json::json!({"attempt": attempt, "ok": r.ok, "error": r.error}),
                )
                .ok();
            if !r.ok {
                return Err(r.error.unwrap_or_default());
            }
        }
        Action::Escalate { reason } => {
            let _ = Mail::new(&lab.dir).send("watchdog", "user", &format!("The lab needs you: {reason}. Check `dark-factory lab status` and the supervisor log."), Kind::Question, None);
            df_core::audit::AuditLog::new(lab.audit())
                .append(
                    "watchdog",
                    "escalate",
                    serde_json::json!({"reason": reason}),
                )
                .ok();
        }
        _ => {}
    }
    Ok(action)
}
