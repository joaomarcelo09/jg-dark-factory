//! The watchdog: a systemd timer runs `dark-factory watchdog check` every 2 hours, and the host
//! triggers a check at once when the Orchestrator's heartbeat is older than 15 minutes. On "wake"
//! it starts the wake-up worker: at most 3 attempts in a row, 10 minutes apart, then it escalates
//! to the user. A usage-limit pause is not a fall.

use chrono::{DateTime, Duration, Utc};
use df_core::settings::Watchdog as Settings;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogState {
    pub attempts: u32,
    pub last_attempt: Option<DateTime<Utc>>,
    pub escalated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    /// All is well (or the lab is paused for a usage limit, or stopped on purpose).
    Healthy,
    Wait {
        reason: String,
    },
    /// Start the wake-up worker (attempt `n`).
    Wake {
        attempt: u32,
    },
    /// Give up and tell the user.
    Escalate {
        reason: String,
    },
}

pub struct Inputs {
    pub now: DateTime<Utc>,
    pub heartbeat: Option<DateTime<Utc>>,
    pub orchestrator_alive: bool,
    pub paused_for_usage: bool,
    pub lab_running: bool,
}

pub fn decide(s: &Settings, st: &mut WatchdogState, i: &Inputs) -> Action {
    if !i.lab_running {
        return Action::Healthy;
    }
    let stale = i
        .heartbeat
        .is_none_or(|h| i.now - h > Duration::minutes(s.heartbeat_stale_mins as i64));
    if i.paused_for_usage || (i.orchestrator_alive && !stale) {
        *st = WatchdogState::default();
        return Action::Healthy;
    }
    if st.escalated {
        return Action::Wait {
            reason: "already escalated to the user".into(),
        };
    }
    if let Some(last) = st.last_attempt
        && i.now - last < Duration::minutes(s.attempt_gap_mins as i64)
    {
        return Action::Wait {
            reason: format!("last wake-up attempt at {}", last.format("%H:%M")),
        };
    }
    if st.attempts >= s.max_attempts {
        st.escalated = true;
        return Action::Escalate {
            reason: format!(
                "the Orchestrator is still down after {} wake-up attempts {} minutes apart (heartbeat {})",
                st.attempts,
                s.attempt_gap_mins,
                i.heartbeat.map_or("never".into(), |h| h.to_rfc3339())
            ),
        };
    }
    st.attempts += 1;
    st.last_attempt = Some(i.now);
    Action::Wake {
        attempt: st.attempts,
    }
}
