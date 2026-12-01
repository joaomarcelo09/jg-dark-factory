//! Roles and role settings (`<state-dir>/roles.toml`).

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::fsutil;

/// Every agent role in the lab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Orchestrator,
    Coordinator,
    Coder,
    Tester,
    Reviewer,
    GitCoder,
    WakeUp,
}

impl Role {
    pub const ALL: [Role; 7] = [
        Role::Orchestrator,
        Role::Coordinator,
        Role::Coder,
        Role::Tester,
        Role::Reviewer,
        Role::GitCoder,
        Role::WakeUp,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Orchestrator => "orchestrator",
            Role::Coordinator => "coordinator",
            Role::Coder => "coder",
            Role::Tester => "tester",
            Role::Reviewer => "reviewer",
            Role::GitCoder => "git-coder",
            Role::WakeUp => "wake-up",
        }
    }

    /// The Orchestrator and the Coordinators run one live session; workers run one-shot.
    pub fn is_leading(self) -> bool {
        matches!(self, Role::Orchestrator | Role::Coordinator)
    }

    /// Which memory scopes the role may use.
    pub fn memory_access(self) -> MemoryAccess {
        match self {
            Role::Orchestrator => MemoryAccess::WholeLab,
            Role::Coordinator => MemoryAccess::OwnProject,
            _ => MemoryAccess::None,
        }
    }
}

/// What the agent slot counts separately: the lab runs one worker and one coordinator at a
/// time, and the orchestrator never waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotKind {
    Worker,
    Coordinator,
    Orchestrator,
}

impl SlotKind {
    pub fn of(role: Role) -> SlotKind {
        match role {
            Role::Orchestrator => SlotKind::Orchestrator,
            Role::Coordinator => SlotKind::Coordinator,
            _ => SlotKind::Worker,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryAccess {
    WholeLab,
    OwnProject,
    None,
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Role {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Role::ALL
            .into_iter()
            .find(|r| r.as_str() == s)
            .ok_or_else(|| {
                format!(
                    "unknown role \"{s}\"; expected one of: {}",
                    Role::ALL.map(|r| r.as_str()).join(", ")
                )
            })
    }
}

/// The four supported harness CLIs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum HarnessId {
    #[serde(rename = "claude-code")]
    ClaudeCode,
    #[serde(rename = "opencode")]
    OpenCode,
    #[serde(rename = "agy")]
    Agy,
    #[serde(rename = "codex")]
    Codex,
}

impl HarnessId {
    pub const ALL: [HarnessId; 4] = [
        HarnessId::ClaudeCode,
        HarnessId::OpenCode,
        HarnessId::Agy,
        HarnessId::Codex,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            HarnessId::ClaudeCode => "claude-code",
            HarnessId::OpenCode => "opencode",
            HarnessId::Agy => "agy",
            HarnessId::Codex => "codex",
        }
    }
}

impl fmt::Display for HarnessId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for HarnessId {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "claude-code" | "claude" => Ok(HarnessId::ClaudeCode),
            "opencode" => Ok(HarnessId::OpenCode),
            "agy" | "antigravity" => Ok(HarnessId::Agy),
            "codex" => Ok(HarnessId::Codex),
            other => Err(format!(
                "unknown harness \"{other}\"; expected one of: claude-code, opencode, agy, codex"
            )),
        }
    }
}

/// Harness, model and effort for one role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleSetting {
    pub harness: HarnessId,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl RoleSetting {
    pub fn new(harness: HarnessId, model: &str, effort: Option<&str>) -> Self {
        RoleSetting {
            harness,
            model: model.to_string(),
            effort: effort.map(str::to_string),
        }
    }
}

/// Contents of `roles.toml`: one entry per role. Missing roles take their defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RolesConfig {
    pub roles: BTreeMap<Role, RoleSetting>,
}

impl Default for RolesConfig {
    fn default() -> Self {
        let roles = Role::ALL
            .into_iter()
            .map(|r| (r, Self::default_for(r)))
            .collect();
        RolesConfig { roles }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RolesError {
    #[error("cannot read {path}: {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
    #[error("{path} is not valid: {message}")]
    Invalid { path: String, message: String },
}

impl RolesConfig {
    pub fn default_for(role: Role) -> RoleSetting {
        let model = match role {
            Role::Orchestrator | Role::Coordinator | Role::Coder | Role::Tester => "sonnet",
            Role::Reviewer => "opus",
            Role::GitCoder | Role::WakeUp => "haiku",
        };
        RoleSetting::new(HarnessId::ClaudeCode, model, None)
    }

    pub fn get(&self, role: Role) -> RoleSetting {
        self.roles
            .get(&role)
            .cloned()
            .unwrap_or_else(|| Self::default_for(role))
    }

    pub fn set(&mut self, role: Role, setting: RoleSetting) {
        self.roles.insert(role, setting);
    }

    /// Harnesses used by at least one role, without duplicates.
    pub fn harnesses_in_use(&self) -> Vec<HarnessId> {
        let mut out: Vec<HarnessId> = Role::ALL.iter().map(|r| self.get(*r).harness).collect();
        out.sort();
        out.dedup();
        out
    }

    pub fn parse(text: &str, path: &str) -> Result<Self, RolesError> {
        let parsed: RolesConfig = toml::from_str(text).map_err(|e| RolesError::Invalid {
            path: path.to_string(),
            message: e.message().to_string(),
        })?;
        for (role, setting) in &parsed.roles {
            if setting.model.trim().is_empty() {
                return Err(RolesError::Invalid {
                    path: path.to_string(),
                    message: format!("role {role} has an empty model"),
                });
            }
        }
        Ok(parsed)
    }

    /// Reads `roles.toml`; a missing file means every role takes its default.
    /// The file is read at the moment of use, so edits apply to the next start.
    pub fn load(path: &Path) -> Result<Self, RolesError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text, &path.display().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(RolesError::Io {
                path: path.display().to_string(),
                source,
            }),
        }
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("roles serialize")
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        fsutil::write_atomic(path, self.to_toml().as_bytes(), 0o644)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_spec() {
        let c = RolesConfig::default();
        assert_eq!(c.get(Role::Orchestrator).model, "sonnet");
        assert_eq!(c.get(Role::Reviewer).model, "opus");
        assert_eq!(c.get(Role::GitCoder).model, "haiku");
        assert_eq!(c.get(Role::WakeUp).model, "haiku");
        assert!(
            Role::ALL
                .iter()
                .all(|r| c.get(*r).harness == HarnessId::ClaudeCode)
        );
    }

    #[test]
    fn roles_toml_round_trips_and_fills_defaults() {
        let text = "[orchestrator]\nharness = \"opencode\"\nmodel = \"opencode-go/glm-5.3\"\neffort = \"high\"\n";
        let c = RolesConfig::parse(text, "roles.toml").unwrap();
        assert_eq!(
            c.get(Role::Orchestrator),
            RoleSetting::new(HarnessId::OpenCode, "opencode-go/glm-5.3", Some("high"))
        );
        assert_eq!(c.get(Role::Coder).model, "sonnet");
        let again = RolesConfig::parse(&c.to_toml(), "roles.toml").unwrap();
        assert_eq!(again, c);
    }

    #[test]
    fn roles_toml_rejects_unknown_keys_and_empty_models() {
        assert!(
            RolesConfig::parse(
                "[coder]\nharness=\"claude-code\"\nmodel=\"x\"\nmodle=\"y\"\n",
                "r"
            )
            .is_err()
        );
        assert!(RolesConfig::parse("[coder]\nharness=\"claude-code\"\nmodel=\"\"\n", "r").is_err());
        assert!(RolesConfig::parse("[boss]\nharness=\"claude-code\"\nmodel=\"x\"\n", "r").is_err());
    }
}
