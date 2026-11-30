//! CI failures count per problem, not per run (pitfall 15).
//!
//! Each red run gets a failure fingerprint: the failing workflow and job, the failing step or
//! test names, and a normalized error signature with paths, line numbers, hashes and timestamps
//! removed. A fix attempt that leaves the same fingerprint counts toward the same-problem limit; a
//! different fingerprint is progress and starts a new count. A separate, higher per-PR backstop
//! stops a run that keeps trading one error for another (`0` turns it off).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A red CI run, as the broker reads it from GitHub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CiRun {
    pub workflow: String,
    pub job: String,
    #[serde(default)]
    pub failing_steps: Vec<String>,
    #[serde(default)]
    pub failing_tests: Vec<String>,
    /// The failing part of the log.
    pub log: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    pub id: String,
    pub workflow: String,
    pub job: String,
    pub steps: Vec<String>,
    pub tests: Vec<String>,
    pub signature: String,
}

fn rules() -> &'static [(Regex, &'static str)] {
    static R: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    R.get_or_init(|| {
        [
            // Timestamps (ISO, with or without zone and fraction) and clock times.
            (
                r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(\.\d+)?(Z|[+-]\d{2}:?\d{2})?",
                "<ts>",
            ),
            (r"\b\d{2}:\d{2}:\d{2}(\.\d+)?\b", "<time>"),
            // Durations such as 1.23s, 450ms.
            (r"\b\d+(\.\d+)?\s?(ms|s|sec|secs|seconds)\b", "<dur>"),
            // Hex hashes and addresses.
            (r"\b0x[0-9a-fA-F]+\b", "<hex>"),
            (r"\b[0-9a-f]{7,64}\b", "<hash>"),
            // UUIDs.
            (
                r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b",
                "<uuid>",
            ),
            // Paths: keep the file name, drop directories (runner checkouts differ).
            (r"(?:[A-Za-z]:)?(?:/[\w.\-@+]+)+/([\w.\-@+]+)", "$1"),
            // file:line:col and "line N".
            (r":\d+(:\d+)?\b", ":<n>"),
            (r"(?i)\bline \d+\b", "line <n>"),
            // Any other number.
            (r"\b\d+\b", "<n>"),
            (r"[ \t]+", " "),
        ]
        .into_iter()
        .map(|(p, r)| (Regex::new(p).expect("static regex"), r))
        .collect()
    })
}

/// Normalizes an error text so that only the shape of the error remains.
pub fn normalize(text: &str) -> String {
    let mut s = text.to_string();
    for (re, rep) in rules() {
        s = re.replace_all(&s, *rep).into_owned();
    }
    s
}

/// The lines of a log that carry the error.
fn error_lines(log: &str) -> Vec<String> {
    let mut lines: Vec<String> = log
        .lines()
        .map(|l| l.trim())
        .filter(|l| {
            let low = l.to_lowercase();
            [
                "error",
                "failed",
                "panicked",
                "assertion",
                "exception",
                "fatal",
                "cannot",
                "undefined",
                "not found",
                "expected",
            ]
            .iter()
            .any(|k| low.contains(k))
        })
        .map(normalize)
        .collect();
    lines.dedup();
    lines.truncate(12);
    lines
}

pub fn fingerprint(run: &CiRun) -> Fingerprint {
    let mut steps: Vec<String> = run
        .failing_steps
        .iter()
        .map(|s| normalize(s.trim()))
        .collect();
    steps.sort();
    steps.dedup();
    let mut tests: Vec<String> = run
        .failing_tests
        .iter()
        .map(|s| s.trim().to_string())
        .collect();
    tests.sort();
    tests.dedup();
    let signature = error_lines(&run.log).join("\n");
    let mut h = Sha256::new();
    for part in [
        run.workflow.trim(),
        run.job.trim(),
        &steps.join("|"),
        &tests.join("|"),
        &signature,
    ] {
        h.update(part.as_bytes());
        h.update([0]);
    }
    Fingerprint {
        id: hex::encode(h.finalize())[..16].to_string(),
        workflow: run.workflow.trim().into(),
        job: run.job.trim().into(),
        steps,
        tests,
        signature,
    }
}

/// What the Coordinator does after a red run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    /// Fix again: `attempt` of `limit` on this problem.
    FixAgain {
        fingerprint: String,
        attempt: u32,
        limit: u32,
        new_problem: bool,
    },
    /// The same problem survived the limit: escalate to the Orchestrator, who asks the user.
    Escalate {
        fingerprint: Fingerprint,
        attempts: u32,
        logs: String,
    },
    /// Too many fix cycles on this PR, whatever the fingerprints.
    Backstop {
        cycles: u32,
        limit: u32,
        fingerprint: Fingerprint,
        logs: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrState {
    pub cycles: u32,
    pub current: Option<String>,
    pub attempts_on_current: u32,
    pub history: Vec<String>,
}

/// Per-PR fix-cycle counters, persisted under the lab (`ci.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiTracker {
    pub prs: BTreeMap<String, PrState>,
}

impl CiTracker {
    pub fn load(path: &Path) -> CiTracker {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        df_core::fsutil::write_json_atomic(path, self, 0o600)
    }

    /// Records a red run on `pr` and says what to do next.
    pub fn record_failure(
        &mut self,
        pr: &str,
        run: &CiRun,
        same_problem_limit: u32,
        backstop: u32,
    ) -> Verdict {
        let fp = fingerprint(run);
        let st = self.prs.entry(pr.to_string()).or_default();
        st.cycles += 1;
        st.history.push(fp.id.clone());
        let new_problem = st.current.as_deref() != Some(fp.id.as_str());
        if new_problem {
            st.current = Some(fp.id.clone());
            st.attempts_on_current = 1;
        } else {
            st.attempts_on_current += 1;
        }
        let logs = df_core::redact::redact(
            &run.log
                .lines()
                .rev()
                .take(80)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n"),
        );
        if backstop > 0 && st.cycles > backstop {
            return Verdict::Backstop {
                cycles: st.cycles,
                limit: backstop,
                fingerprint: fp,
                logs,
            };
        }
        if st.attempts_on_current >= same_problem_limit {
            return Verdict::Escalate {
                attempts: st.attempts_on_current,
                fingerprint: fp,
                logs,
            };
        }
        Verdict::FixAgain {
            fingerprint: fp.id,
            attempt: st.attempts_on_current,
            limit: same_problem_limit,
            new_problem,
        }
    }

    /// A green run or a merge clears the PR.
    pub fn clear(&mut self, pr: &str) {
        self.prs.remove(pr);
    }
}

pub fn path_for(lab_dir: &Path) -> PathBuf {
    lab_dir.join("ci.json")
}
