//! The usage meter: tokens, turns and duration per harness, role, team, project and day, from
//! every turn and worker result. It only reports: the lab does not pause or limit work by it.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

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
    pub tokens: u64,
    pub turns: u64,
    pub duration_ms: u64,
}

/// A utilization the harness itself reported (better than our estimate when recent).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReportedRate {
    pub harness: HarnessId,
    pub utilization: f64,
    pub resets_at: Option<i64>,
    pub ts: DateTime<Utc>,
}

pub struct UsageMeter {
    path: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Totals {
    pub tokens: u64,
    pub turns: u64,
    pub duration_ms: u64,
}

impl Totals {
    fn add(&mut self, r: &UsageRecord) {
        self.tokens += r.tokens;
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

    /// Fraction of the estimated window used by `harness`, at `now`. A utilization reported by the
    /// harness in the last 10 minutes wins over the estimate.
    pub fn window_fraction(
        &self,
        harness: HarnessId,
        settings: &UsageSettings,
        now: DateTime<Utc>,
    ) -> f64 {
        let rates: BTreeMap<String, ReportedRate> = std::fs::read(self.rates_path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if let Some(r) = rates.get(harness.as_str()) {
            let still_valid = r.resets_at.is_none_or(|t| t > now.timestamp());
            if now - r.ts < Duration::minutes(10) && still_valid {
                return r.utilization;
            }
        }
        let window = Duration::hours(settings.window_hours as i64);
        let used: u64 = self
            .records()
            .iter()
            .filter(|r| r.harness == harness && now - r.ts < window)
            .map(|r| r.tokens)
            .sum();
        let cap = settings
            .window_tokens
            .get(harness.as_str())
            .copied()
            .unwrap_or(u64::MAX)
            .max(1);
        used as f64 / cap as f64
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
            rep.window_percent.insert(
                h.as_str().into(),
                (self.window_fraction(h, settings, now) * 1000.0).round() / 10.0,
            );
        }
        rep
    }
}
