//! The usage meter: tokens, turns and duration per harness, role, team, project and day, from
//! every turn and worker result. Above 80% of a harness's estimated window the lab runs fewer
//! workers and prefers cheaper models; above 95% it starts no new work until the reset.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use df_core::roles::{HarnessId, Role};
use df_core::settings::Usage as UsageSettings;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRecord {
    pub ts: DateTime<Utc>,
    pub harness: HarnessId,
    pub model: String,
    pub role: Role,
    pub agent: String,
    #[serde(default)]
    pub team: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    /// Tokens that count toward the window at the default settings: input, output and cache
    /// writes (cache reads are kept apart in `cache_read`). Old records hold everything here.
    pub tokens: u64,
    /// The parts of the turn, kept separately so the window estimate can weigh cache reads.
    /// Absent (zero) in old records, which then count by `tokens` alone.
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
    pub turns: u64,
    pub duration_ms: u64,
}

impl UsageRecord {
    /// What this record adds to the window estimate: `input + output + cache_write +
    /// cache_read * cache_read_weight`. An old record without the parts counts by `tokens`.
    pub fn counted(&self, cache_read_weight: f64) -> f64 {
        if self.input == 0 && self.output == 0 && self.cache_read == 0 && self.cache_write == 0 {
            return self.tokens as f64;
        }
        (self.input + self.output + self.cache_write) as f64
            + self.cache_read as f64 * cache_read_weight.max(0.0)
    }
}

/// A utilization the harness itself reported (better than our estimate when recent).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReportedRate {
    pub harness: HarnessId,
    pub utilization: f64,
    pub resets_at: Option<i64>,
    pub ts: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Throttle {
    Normal,
    /// Above the throttle threshold: fewer workers, cheaper models.
    Reduced,
    /// Above the stop threshold: no new work until the reset.
    Stopped,
}

pub struct UsageMeter {
    path: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Totals {
    pub tokens: u64,
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
    pub turns: u64,
    pub duration_ms: u64,
}

impl Totals {
    fn add(&mut self, r: &UsageRecord) {
        self.tokens += r.tokens;
        self.input += r.input;
        self.output += r.output;
        self.cache_read += r.cache_read;
        self.cache_write += r.cache_write;
        self.turns += r.turns;
        self.duration_ms += r.duration_ms;
    }
}

/// `dark-factory usage`: totals per harness, and per role, team and project under it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub by_harness: BTreeMap<String, Totals>,
    pub by_harness_role: BTreeMap<String, Totals>,
    pub by_harness_team: BTreeMap<String, Totals>,
    pub by_harness_project: BTreeMap<String, Totals>,
    pub by_day_harness: BTreeMap<String, Totals>,
    pub window_percent: BTreeMap<String, f64>,
    /// What each window percentage rests on (estimate or harness-reported).
    #[serde(default)]
    pub window: BTreeMap<String, WindowEstimate>,
}

/// The window usage of one harness and where the number comes from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowEstimate {
    pub fraction: f64,
    /// Estimated tokens counted in the window (0 when the harness reported a utilization).
    pub used_tokens: u64,
    pub cap_tokens: u64,
    pub window_hours: u64,
    /// True when `fraction` is a utilization the harness reported itself.
    pub reported: bool,
}

impl WindowEstimate {
    /// "opencode estimate 5.8M of 6.0M tokens in 5h", or the reported utilization.
    pub fn describe(&self, harness: &str) -> String {
        if self.reported {
            format!(
                "{harness} reported {:.0}% of its window in use",
                self.fraction * 100.0
            )
        } else {
            format!(
                "{harness} estimate {} of {} tokens in {}h",
                human_tokens(self.used_tokens),
                human_tokens(self.cap_tokens),
                self.window_hours
            )
        }
    }
}

fn human_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

impl UsageMeter {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        UsageMeter { path: path.into() }
    }

    fn rates_path(&self) -> PathBuf {
        self.path.with_file_name("usage-rates.json")
    }

    pub fn record(&self, r: &UsageRecord) -> std::io::Result<()> {
        if let Some(d) = self.path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.path)?;
        writeln!(
            f,
            "{}",
            serde_json::to_string(r).map_err(std::io::Error::other)?
        )
    }

    pub fn record_rate(&self, rate: ReportedRate) -> std::io::Result<()> {
        let mut all: BTreeMap<String, ReportedRate> = std::fs::read(self.rates_path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        all.insert(rate.harness.as_str().into(), rate);
        df_core::fsutil::write_json_atomic(&self.rates_path(), &all, 0o600)
    }

    pub fn records(&self) -> Vec<UsageRecord> {
        let Ok(f) = std::fs::File::open(&self.path) else {
            return Vec::new();
        };
        BufReader::new(f)
            .lines()
            .map_while(Result::ok)
            .filter_map(|l| serde_json::from_str(&l).ok())
            .collect()
    }

    /// The window usage of `harness` at `now`. A utilization reported by the harness in the last
    /// 10 minutes wins over the estimate. The estimate counts input, output and cache writes, and
    /// cache reads at `settings.cache_read_weight` (0 by default: every step of a long session
    /// re-reads its cached context, which the plans' limits do not count).
    pub fn window_estimate(
        &self,
        harness: HarnessId,
        settings: &UsageSettings,
        now: DateTime<Utc>,
    ) -> WindowEstimate {
        let cap = settings
            .window_tokens
            .get(harness.as_str())
            .copied()
            .unwrap_or(u64::MAX)
            .max(1);
        let rates: BTreeMap<String, ReportedRate> = std::fs::read(self.rates_path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if let Some(r) = rates.get(harness.as_str()) {
            let still_valid = r.resets_at.is_none_or(|t| t > now.timestamp());
            if now - r.ts < Duration::minutes(10) && still_valid {
                return WindowEstimate {
                    fraction: r.utilization,
                    used_tokens: 0,
                    cap_tokens: cap,
                    window_hours: settings.window_hours,
                    reported: true,
                };
            }
        }
        let window = Duration::hours(settings.window_hours as i64);
        let used: f64 = self
            .records()
            .iter()
            .filter(|r| r.harness == harness && now - r.ts < window)
            .map(|r| r.counted(settings.cache_read_weight))
            .sum();
        WindowEstimate {
            fraction: used / cap as f64,
            used_tokens: used.round() as u64,
            cap_tokens: cap,
            window_hours: settings.window_hours,
            reported: false,
        }
    }

    /// Fraction of the window used by `harness`, at `now`.
    pub fn window_fraction(
        &self,
        harness: HarnessId,
        settings: &UsageSettings,
        now: DateTime<Utc>,
    ) -> f64 {
        self.window_estimate(harness, settings, now).fraction
    }

    pub fn throttle(
        &self,
        harness: HarnessId,
        settings: &UsageSettings,
        now: DateTime<Utc>,
    ) -> Throttle {
        let f = self.window_fraction(harness, settings, now) * 100.0;
        if f >= settings.stop_percent as f64 {
            Throttle::Stopped
        } else if f >= settings.throttle_percent as f64 {
            Throttle::Reduced
        } else {
            Throttle::Normal
        }
    }

    pub fn report(&self, settings: &UsageSettings, now: DateTime<Utc>) -> Report {
        let mut rep = Report::default();
        for r in self.records() {
            let h = r.harness.as_str();
            rep.by_harness.entry(h.into()).or_default().add(&r);
            rep.by_harness_role
                .entry(format!("{h}/{}", r.role))
                .or_default()
                .add(&r);
            rep.by_harness_team
                .entry(format!("{h}/{}", r.team.as_deref().unwrap_or("lab")))
                .or_default()
                .add(&r);
            rep.by_harness_project
                .entry(format!("{h}/{}", r.project.as_deref().unwrap_or("-")))
                .or_default()
                .add(&r);
            rep.by_day_harness
                .entry(format!("{}/{h}", r.ts.format("%Y-%m-%d")))
                .or_default()
                .add(&r);
        }
        for h in HarnessId::ALL {
            let w = self.window_estimate(h, settings, now);
            rep.window_percent
                .insert(h.as_str().into(), (w.fraction * 1000.0).round() / 10.0);
            rep.window.insert(h.as_str().into(), w);
        }
        rep
    }
}

/// How many workers may run at once under a throttle level.
pub fn max_workers(level: Throttle, configured: u32) -> u32 {
    match level {
        Throttle::Normal => configured,
        Throttle::Reduced => (configured / 2).max(1),
        Throttle::Stopped => 0,
    }
}

/// Under a reduced throttle, the cheaper model to prefer for a worker, if the harness has one.
pub fn cheaper_model(harness: HarnessId, model: &str) -> Option<&'static str> {
    match (harness, model) {
        (HarnessId::ClaudeCode, "opus" | "fable") => Some("sonnet"),
        (HarnessId::ClaudeCode, "sonnet") => Some("haiku"),
        (HarnessId::OpenCode, m) if !m.contains("flash") => Some("opencode-go/deepseek-v4.1-flash"),
        (HarnessId::Codex, m) if m != "gpt-5.4-mini" => Some("gpt-5.4-mini"),
        (HarnessId::Agy, m) if !m.contains("flash") => Some("gemini-3.8-flash-low"),
        _ => None,
    }
}

pub fn path_for(lab_dir: &Path) -> PathBuf {
    lab_dir.join("usage.jsonl")
}
