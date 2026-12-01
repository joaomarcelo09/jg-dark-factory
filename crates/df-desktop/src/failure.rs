//! The failure drawer's state: which worker is open and the tail of its own log.
//!
//! It is keyed by agent name so a poll (`Tick`) redraws the drawer without closing it, while a
//! late log result for another worker can never replace the open one.

use crate::data::AgentLog;

/// The log section of the drawer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LogState {
    /// The log is being read off the UI thread.
    #[default]
    Loading,
    /// The worker has no log file (`None`) or this is its tail.
    Loaded(Option<AgentLog>),
    /// The log exists but could not be read.
    Failed(String),
}

/// One open failure drawer, keyed by the worker's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureDrawer {
    pub agent: String,
    pub log: LogState,
}

impl FailureDrawer {
    pub fn open(agent: impl Into<String>) -> Self {
        FailureDrawer {
            agent: agent.into(),
            log: LogState::Loading,
        }
    }

    /// Applies a log result only when it belongs to the open worker; returns whether it did.
    pub fn apply_log(&mut self, agent: &str, result: Result<Option<AgentLog>, String>) -> bool {
        if self.agent != agent {
            return false;
        }
        self.log = match result {
            Ok(log) => LogState::Loaded(log),
            Err(e) => LogState::Failed(e),
        };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(text: &str) -> AgentLog {
        AgentLog {
            file: ".df/transcript.log".into(),
            text: text.into(),
        }
    }

    #[test]
    fn a_log_result_only_lands_on_its_own_drawer() {
        let mut drawer = FailureDrawer::open("coder-1");
        assert_eq!(drawer.log, LogState::Loading);

        assert!(!drawer.apply_log("coder-2", Ok(Some(log("other")))));
        assert_eq!(drawer.log, LogState::Loading, "another worker's log landed");

        assert!(drawer.apply_log("coder-1", Ok(Some(log("mine")))));
        assert_eq!(drawer.log, LogState::Loaded(Some(log("mine"))));

        assert!(drawer.apply_log("coder-1", Err("permission denied".into())));
        assert_eq!(drawer.log, LogState::Failed("permission denied".into()));

        assert!(drawer.apply_log("coder-1", Ok(None)));
        assert_eq!(drawer.log, LogState::Loaded(None));
    }
}
