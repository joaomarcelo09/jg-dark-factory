//! Labs, projects and teams.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::fsutil;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lab {
    pub name: String,
    pub created: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectState {
    Queued,
    InProgress,
    Blocked,
    Delivered,
    Cancelled,
}

impl ProjectState {
    pub fn is_terminal(self) -> bool {
        matches!(self, ProjectState::Delivered | ProjectState::Cancelled)
    }
}

/// One frozen version of a project's spec.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecVersion {
    pub version: usize,
    pub sha256: String,
    pub created: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RawProject")]
pub struct Project {
    pub name: String,
    /// `owner/repo` on GitHub.
    pub repo: String,
    /// The current (newest) spec's SHA-256.
    pub spec_sha256: String,
    /// The spec history, oldest first; the last entry is current.
    pub specs: Vec<SpecVersion>,
    pub state: ProjectState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    /// The team's Coordinator agent, once formed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinator: Option<String>,
    pub queued: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered: Option<String>,
    #[serde(default)]
    pub merged_prs: Vec<u64>,
}

impl Project {
    /// The current spec version number (1 for a project with a single spec).
    pub fn current_spec_version(&self) -> usize {
        self.specs.last().map(|s| s.version).unwrap_or(1)
    }
}

/// Wire form of [`Project`]: state written before spec history has no `specs`; its single spec
/// loads as version 1.
#[derive(Deserialize)]
struct RawProject {
    name: String,
    repo: String,
    spec_sha256: String,
    #[serde(default)]
    specs: Vec<SpecVersion>,
    state: ProjectState,
    #[serde(default)]
    blocked_reason: Option<String>,
    #[serde(default)]
    coordinator: Option<String>,
    queued: String,
    #[serde(default)]
    delivered: Option<String>,
    #[serde(default)]
    merged_prs: Vec<u64>,
}

impl From<RawProject> for Project {
    fn from(r: RawProject) -> Project {
        let specs = if r.specs.is_empty() {
            vec![SpecVersion {
                version: 1,
                sha256: r.spec_sha256.clone(),
                created: r.queued.clone(),
            }]
        } else {
            r.specs
        };
        Project {
            name: r.name,
            repo: r.repo,
            spec_sha256: r.spec_sha256,
            specs,
            state: r.state,
            blocked_reason: r.blocked_reason,
            coordinator: r.coordinator,
            queued: r.queued,
            delivered: r.delivered,
            merged_prs: r.merged_prs,
        }
    }
}

/// The board: every project of a lab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Board {
    pub projects: Vec<Project>,
}

impl Board {
    pub fn load(path: &Path) -> std::io::Result<Board> {
        match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b).map_err(std::io::Error::other),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Board::default()),
            Err(e) => Err(e),
        }
    }
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        fsutil::write_json_atomic(path, self, 0o644)
    }
    pub fn get_mut(&mut self, name: &str) -> Option<&mut Project> {
        self.projects.iter_mut().find(|p| p.name == name)
    }
    pub fn get(&self, name: &str) -> Option<&Project> {
        self.projects.iter().find(|p| p.name == name)
    }
}
