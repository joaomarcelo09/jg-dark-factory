//! Lab settings (`<state-dir>/lab.toml`) and desktop appearance (`<state-dir>/desktop.toml`).
//!
//! One definition per setting, with sane defaults, read at the moment of use.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::fsutil;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// Deprecated and ignored: the slot is a per-kind FIFO queue now (one worker, one
    /// coordinator, and the orchestrator never waits). Parsing is kept so existing
    /// `lab.toml` files still load.
    pub max_agents: u32,
    /// CPU limit for the whole lab, in percent of one core (`cpu.max`).
    pub cpu_percent: u32,
    pub memory_mib: u64,
    pub pids_max: u64,
    /// Disk quota of the lab root, in GiB (enforced by the disk guard).
    pub disk_quota_gib: u64,
    /// Pause the lab below this free space on the state disk, in GiB.
    pub min_free_gib: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_agents: 6,
            cpu_percent: 800,
            memory_mib: 12 * 1024,
            pids_max: 4096,
            disk_quota_gib: 40,
            min_free_gib: 5,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sessions {
    /// A turn with no event for this long is `hung` and restarted.
    pub hang_secs: u64,
    /// Context size (tokens) past which a live session is handed over.
    pub handover_tokens: u64,
    pub backoff_initial_secs: u64,
    pub backoff_cap_secs: u64,
    /// How long Stop waits for a turn to finish before closing stdin.
    pub stop_turn_timeout_secs: u64,
    /// Grace between closed stdin, SIGTERM and SIGKILL.
    pub stop_grace_secs: u64,
    /// Restarts in a row before a live session is left in `failed`.
    pub max_restarts: u32,
    /// `--max-turns` for workers.
    pub worker_max_turns: u32,
}

impl Default for Sessions {
    fn default() -> Self {
        Sessions {
            hang_secs: 900,
            handover_tokens: 140_000,
            backoff_initial_secs: 5,
            backoff_cap_secs: 300,
            stop_turn_timeout_secs: 60,
            stop_grace_secs: 5,
            max_restarts: 20,
            worker_max_turns: 60,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ci {
    /// Fix attempts on the same failure fingerprint before escalating.
    pub same_problem_limit: u32,
    /// Fix cycles per PR, whatever the fingerprint. `0` turns the backstop off.
    pub per_pr_backstop: u32,
}

impl Default for Ci {
    fn default() -> Self {
        Ci {
            same_problem_limit: 3,
            per_pr_backstop: 10,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Broker {
    pub daily_push_cap: u32,
    /// The only branch the broker merges into.
    pub integration_branch: String,
}

impl Default for Broker {
    fn default() -> Self {
        Broker {
            daily_push_cap: 100,
            integration_branch: "develop".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Egress {
    /// Package registries the agents may reach, as `host:port`.
    pub registries: Vec<String>,
}

impl Default for Egress {
    fn default() -> Self {
        Egress {
            registries: [
                "index.crates.io:443",
                "static.crates.io:443",
                "crates.io:443",
                "registry.npmjs.org:443",
                "pypi.org:443",
                "files.pythonhosted.org:443",
            ]
            .map(String::from)
            .to_vec(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Watchdog {
    pub heartbeat_stale_mins: u64,
    pub max_attempts: u32,
    pub attempt_gap_mins: u64,
}

impl Default for Watchdog {
    fn default() -> Self {
        Watchdog {
            heartbeat_stale_mins: 15,
            max_attempts: 3,
            attempt_gap_mins: 10,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Usage {
    /// Estimated tokens per usage window, per harness id (the plans publish no exact number).
    pub window_tokens: std::collections::BTreeMap<String, u64>,
    pub window_hours: u64,
}

impl Default for Usage {
    fn default() -> Self {
        Usage {
            window_tokens: [
                ("claude-code", 4_000_000u64),
                ("opencode", 6_000_000),
                ("agy", 4_000_000),
                ("codex", 4_000_000),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
            window_hours: 5,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct LabSettings {
    pub limits: Limits,
    pub sessions: Sessions,
    pub ci: Ci,
    pub broker: Broker,
    pub egress: Egress,
    pub watchdog: Watchdog,
    pub usage: Usage,
}

impl LabSettings {
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(t) => toml::from_str(&t)
                .map_err(|e| format!("{} is not valid: {}", path.display(), e.message())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("cannot read {}: {e}", path.display())),
        }
    }
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        fsutil::write_atomic(
            path,
            toml::to_string_pretty(self)
                .map_err(std::io::Error::other)?
                .as_bytes(),
            0o644,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl std::fmt::Display for ThemeChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ThemeChoice::System => "Follow the system",
            ThemeChoice::Light => "Light",
            ThemeChoice::Dark => "Dark",
        })
    }
}

/// Desktop appearance (`desktop.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Appearance {
    pub theme: ThemeChoice,
    /// Retired: the old Chat tab capped its centered column at this width. The Lab conversation
    /// uses its column width, so the value is ignored and no longer written; parsing is kept so
    /// existing `desktop.toml` files still load.
    #[serde(skip_serializing)]
    pub chat_width: f32,
    /// Messages taller than this many lines fold behind "Show more".
    pub fold_lines: usize,
    /// Rows the composer grows to before it scrolls.
    pub composer_max_lines: usize,
    pub notifications: bool,
    /// Teams whose Historical Workers Archive the user expanded; every other team stays collapsed.
    pub expanded_teams: Vec<String>,
    /// The Board's selected project scope; `None` is "All Projects".
    #[serde(default)]
    pub board_project: Option<String>,
    /// The Board's search text.
    #[serde(default)]
    pub board_query: String,
}

impl Default for Appearance {
    fn default() -> Self {
        Appearance {
            theme: ThemeChoice::System,
            chat_width: 760.0,
            fold_lines: 40,
            composer_max_lines: 8,
            notifications: true,
            expanded_teams: Vec::new(),
            board_project: None,
            board_query: String::new(),
        }
    }
}

impl Appearance {
    /// Whether a message to the user also raises a desktop notification. Questions always do;
    /// reports and summaries follow the `notifications` setting.
    pub fn should_notify_kind(&self, question: bool) -> bool {
        question || self.notifications
    }

    /// Whether a team's Historical Workers Archive is expanded; archives start collapsed.
    pub fn archive_expanded(&self, team: &str) -> bool {
        self.expanded_teams.iter().any(|t| t == team)
    }

    /// Expands or collapses a team's Historical Workers Archive, keeping the list sorted so
    /// `desktop.toml` does not churn.
    pub fn set_archive_expanded(&mut self, team: &str, expanded: bool) {
        if expanded {
            if !self.archive_expanded(team) {
                self.expanded_teams.push(team.to_string());
                self.expanded_teams.sort();
            }
        } else {
            self.expanded_teams.retain(|t| t != team);
        }
    }

    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        fsutil::write_atomic(
            path,
            toml::to_string_pretty(self)
                .map_err(std::io::Error::other)?
                .as_bytes(),
            0o644,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_partial_files_fill_defaults() {
        let s: LabSettings = toml::from_str("[ci]\nper_pr_backstop = 0\n").unwrap();
        assert_eq!(s.ci.per_pr_backstop, 0);
        assert_eq!(s.ci.same_problem_limit, 3);
        assert_eq!(s.limits.min_free_gib, 5);
        let back: LabSettings = toml::from_str(&toml::to_string_pretty(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        assert!(toml::from_str::<LabSettings>("[ci]\nbogus = 1\n").is_err());
    }

    #[test]
    fn the_expanded_archive_teams_round_trip_through_desktop_toml() {
        let mut a = Appearance::default();
        assert!(!a.archive_expanded("main"), "archives start collapsed");
        a.set_archive_expanded("main", true);
        a.set_archive_expanded("toy", true);
        a.set_archive_expanded("main", false);
        assert!(!a.archive_expanded("main"));
        assert!(a.archive_expanded("toy"));

        let back: Appearance = toml::from_str(&toml::to_string_pretty(&a).unwrap()).unwrap();
        assert_eq!(back, a);
        assert!(a.expanded_teams.contains(&"toy".to_string()));
        // A desktop.toml from before the field still loads, with every archive collapsed.
        let old: Appearance = toml::from_str("theme = \"dark\"\n").unwrap();
        assert!(!old.archive_expanded("toy"));
    }

    #[test]
    fn the_board_scope_and_search_round_trip_through_desktop_toml() {
        let mut a = Appearance::default();
        assert_eq!(a.board_project, None);
        assert_eq!(a.board_query, "");
        let default_back: Appearance =
            toml::from_str(&toml::to_string_pretty(&a).unwrap()).unwrap();
        assert_eq!(
            default_back, a,
            "All Projects and no search must round trip"
        );

        a.board_project = Some("toy".into());
        a.board_query = "parser".into();
        let back: Appearance = toml::from_str(&toml::to_string_pretty(&a).unwrap()).unwrap();
        assert_eq!(back, a);

        // A desktop.toml from before the fields still loads on All Projects with no search.
        let old: Appearance = toml::from_str("theme = \"dark\"\n").unwrap();
        assert_eq!(old.board_project, None);
        assert_eq!(old.board_query, "");
    }

    #[test]
    fn the_retired_chat_width_still_parses_but_is_not_written_back() {
        let old: Appearance = toml::from_str("chat_width = 500.0\n").unwrap();
        assert_eq!(old.chat_width, 500.0);
        let saved = toml::to_string_pretty(&old).unwrap();
        assert!(
            !saved.contains("chat_width"),
            "the retired setting is still written: {saved}"
        );
    }
}
