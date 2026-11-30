//! The GitHub broker: the only path to `git push`, pull requests, merges and CI logs. Tokens stay
//! on the host.
//!
//! The agents' clone (`/lab/projects/<p>/repo`) is untrusted: anything in its `.git/config` or
//! hooks was written by an agent. So the broker never runs a command *in* it. It fetches the
//! branch from it into a host-owned bare mirror (`<lab>/broker/<p>.git`), and pushes from the
//! mirror to the project's registered GitHub URL with hooks off. `gh` always gets `--repo`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::Utc;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum BrokerRequest {
    Push {
        project: String,
        branch: String,
    },
    PrCreate {
        project: String,
        branch: String,
        title: String,
        body: String,
    },
    PrMerge {
        project: String,
        pr: u64,
    },
    CiStatus {
        project: String,
        pr: u64,
    },
    CiLogs {
        project: String,
        pr: u64,
    },
}

impl BrokerRequest {
    pub fn project(&self) -> &str {
        match self {
            BrokerRequest::Push { project, .. }
            | BrokerRequest::PrCreate { project, .. }
            | BrokerRequest::PrMerge { project, .. }
            | BrokerRequest::CiStatus { project, .. }
            | BrokerRequest::CiLogs { project, .. } => project,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokerReply {
    pub ok: bool,
    pub output: String,
}

/// Runs host commands; faked in tests.
pub trait Runner {
    fn run(&self, cwd: &Path, program: &str, args: &[String]) -> Result<String, String>;
}

pub struct HostRunner;

impl Runner for HostRunner {
    fn run(&self, cwd: &Path, program: &str, args: &[String]) -> Result<String, String> {
        let out = Command::new(program)
            .args(args)
            .current_dir(cwd)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .map_err(|e| format!("cannot run {program}: {e}"))?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let text = df_core::redact::redact(text.trim());
        if out.status.success() {
            Ok(text)
        } else {
            Err(format!(
                "{program} {} failed ({}): {text}",
                args.first().map(String::as_str).unwrap_or(""),
                out.status
            ))
        }
    }
}

pub struct Broker<'a> {
    pub projects_dir: PathBuf,
    /// Host-owned bare mirrors, one per project.
    pub mirrors_dir: PathBuf,
    /// `owner/repo` of each project, from the board.
    pub repos: BTreeMap<String, String>,
    pub state_file: PathBuf,
    pub daily_push_cap: u32,
    pub integration_branch: String,
    pub runner: &'a dyn Runner,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PushCount {
    by_day: BTreeMap<String, u32>,
}

fn valid_branch(b: &str) -> bool {
    !b.is_empty()
        && b.len() <= 200
        && !b.starts_with('-')
        && !b.contains("..")
        && b.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_/.".contains(c))
}

impl Broker<'_> {
    fn clone_dir(&self, project: &str) -> Result<PathBuf, String> {
        if !df_core::paths::valid_name(project) {
            return Err(format!("invalid project name \"{project}\""));
        }
        let p = self.projects_dir.join(project).join("repo");
        if !p.join(".git").exists() {
            return Err(format!(
                "project {project} has no clone at /lab/projects/{project}/repo"
            ));
        }
        Ok(p)
    }

    fn slug(&self, project: &str) -> Result<String, String> {
        let slug = self
            .repos
            .get(project)
            .ok_or_else(|| format!("project {project} is not on the board"))?;
        let ok = slug.split('/').count() == 2
            && slug
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c))
            && !slug.contains("..");
        if ok {
            Ok(slug.clone())
        } else {
            Err(format!("invalid repository \"{slug}\""))
        }
    }

    /// The host-owned mirror, created on first use.
    fn mirror(&self, project: &str) -> Result<PathBuf, String> {
        let m = self.mirrors_dir.join(format!("{project}.git"));
        if !m.exists() {
            std::fs::create_dir_all(&self.mirrors_dir).map_err(|e| e.to_string())?;
            self.runner.run(
                &self.mirrors_dir,
                "git",
                &[
                    "init".into(),
                    "--bare".into(),
                    "--quiet".into(),
                    m.display().to_string(),
                ],
            )?;
        }
        Ok(m)
    }

    pub fn handle(&self, req: &BrokerRequest) -> BrokerReply {
        match self.run(req) {
            Ok(output) => BrokerReply { ok: true, output },
            Err(output) => BrokerReply { ok: false, output },
        }
    }

    fn run(&self, req: &BrokerRequest) -> Result<String, String> {
        let slug = self.slug(req.project())?;
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let gh = |args: &[&str]| -> Result<String, String> {
            let mut a = s(args);
            a.extend(["--repo".to_string(), slug.clone()]);
            self.runner.run(&self.mirrors_dir, "gh", &a)
        };
        match req {
            BrokerRequest::Push { branch, .. } => {
                if !valid_branch(branch) {
                    return Err(format!("invalid branch name \"{branch}\""));
                }
                if branch == "main" || branch == "master" || *branch == self.integration_branch {
                    return Err(format!(
                        "the broker never pushes to {branch}; push a task branch and open a pull request"
                    ));
                }
                let day = Utc::now().format("%Y-%m-%d").to_string();
                let mut count: PushCount = std::fs::read(&self.state_file)
                    .ok()
                    .and_then(|b| serde_json::from_slice(&b).ok())
                    .unwrap_or_default();
                let used = count.by_day.get(&day).copied().unwrap_or(0);
                if used >= self.daily_push_cap {
                    return Err(format!(
                        "daily push cap reached ({used} of {}); raise [broker] daily_push_cap in lab.toml or wait until tomorrow",
                        self.daily_push_cap
                    ));
                }
                let clone = self.clone_dir(req.project())?;
                let mirror = self.mirror(req.project())?;
                let safe = [
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "protocol.file.allow=always",
                ];
                let mut fetch = s(&safe);
                fetch.extend(s(&[
                    "-C",
                    &mirror.display().to_string(),
                    "fetch",
                    "--no-tags",
                    &clone.display().to_string(),
                    &format!("+refs/heads/{branch}:refs/heads/{branch}"),
                ]));
                self.runner.run(&self.mirrors_dir, "git", &fetch)?;
                let mut push = s(&safe);
                push.extend(s(&[
                    "-c",
                    "credential.helper=",
                    "-c",
                    "credential.helper=!gh auth git-credential",
                    "-C",
                    &mirror.display().to_string(),
                    "push",
                    &format!("https://github.com/{slug}.git"),
                    &format!("refs/heads/{branch}:refs/heads/{branch}"),
                ]));
                let out = self.runner.run(&self.mirrors_dir, "git", &push)?;
                count.by_day.insert(day, used + 1);
                df_core::fsutil::write_json_atomic(&self.state_file, &count, 0o600)
                    .map_err(|e| e.to_string())?;
                Ok(out)
            }
            BrokerRequest::PrCreate {
                branch,
                title,
                body,
                ..
            } => {
                if !valid_branch(branch) {
                    return Err(format!("invalid branch name \"{branch}\""));
                }
                gh(&[
                    "pr",
                    "create",
                    "--base",
                    &self.integration_branch,
                    "--head",
                    branch,
                    "--title",
                    title,
                    "--body",
                    body,
                ])
            }
            BrokerRequest::PrMerge { pr, .. } => {
                let base = gh(&[
                    "pr",
                    "view",
                    &pr.to_string(),
                    "--json",
                    "baseRefName",
                    "--jq",
                    ".baseRefName",
                ])?;
                if base.trim() != self.integration_branch {
                    return Err(format!(
                        "PR #{pr} targets {}; the factory only merges into {}",
                        base.trim(),
                        self.integration_branch
                    ));
                }
                let head = gh(&[
                    "pr",
                    "view",
                    &pr.to_string(),
                    "--json",
                    "headRefName",
                    "--jq",
                    ".headRefName",
                ])?;
                let out = gh(&[
                    "pr",
                    "merge",
                    &pr.to_string(),
                    "--squash",
                    "--delete-branch",
                ])?;
                // The merged integration branch, into the host mirror the lab reads from.
                let mirror = self.mirror(req.project())?;
                let ib = &self.integration_branch;
                let mut fetch = s(&[
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "credential.helper=",
                    "-c",
                    "credential.helper=!gh auth git-credential",
                    "-C",
                ]);
                fetch.extend(s(&[
                    &mirror.display().to_string(),
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    &format!("https://github.com/{slug}.git"),
                    &format!("+refs/heads/{ib}:refs/heads/{ib}"),
                ]));
                let synced = match self.runner.run(&self.mirrors_dir, "git", &fetch) {
                    Ok(_) => "mirror-synced: yes".to_string(),
                    Err(e) => format!("mirror-synced: no ({e})"),
                };
                Ok(format!("{out}\nmerged-branch: {}\n{synced}", head.trim()))
            }
            BrokerRequest::CiStatus { pr, .. } => gh(&["pr", "checks", &pr.to_string()]),
            BrokerRequest::CiLogs { pr, .. } => {
                let run = gh(&[
                    "pr",
                    "view",
                    &pr.to_string(),
                    "--json",
                    "statusCheckRollup",
                    "--jq",
                    "[.statusCheckRollup[] | select(.conclusion==\"FAILURE\") | .detailsUrl][0]",
                ])?;
                let id = run
                    .trim()
                    .rsplit('/')
                    .find(|p| p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty())
                    .ok_or("no failed run found for this PR")?
                    .to_string();
                gh(&["run", "view", &id, "--log-failed"])
            }
        }
    }
}
