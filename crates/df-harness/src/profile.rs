//! The lab profile: defined once (`profile/lab-profile.toml`, `skills/<role>/SKILL.md`,
//! `skills/standards/STANDARDS.md`) and rendered by each adapter into native config.

use std::collections::BTreeMap;
use std::path::Path;

use df_core::roles::Role;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServer {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Mcp {
    pub servers: BTreeMap<String, McpServer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProfileToml {
    pub language: String,
    pub extra_instructions: String,
    pub attribution: bool,
    pub compaction_safety_net: bool,
    pub mcp: Mcp,
}

impl Default for ProfileToml {
    fn default() -> Self {
        ProfileToml {
            language: "English".into(),
            extra_instructions: String::new(),
            attribution: false,
            compaction_safety_net: true,
            mcp: Mcp::default(),
        }
    }
}

/// The loaded lab profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabProfile {
    pub settings: ProfileToml,
    pub standards: String,
    pub skills: BTreeMap<Role, String>,
}

const BUILTIN_TOML: &str = include_str!("../../../profile/lab-profile.toml");
const BUILTIN_STANDARDS: &str = include_str!("../../../skills/standards/STANDARDS.md");

fn builtin_skill(role: Role) -> &'static str {
    match role {
        Role::Orchestrator => include_str!("../../../skills/orchestrator/SKILL.md"),
        Role::Coordinator => include_str!("../../../skills/coordinator/SKILL.md"),
        Role::Coder => include_str!("../../../skills/coder/SKILL.md"),
        Role::Tester => include_str!("../../../skills/tester/SKILL.md"),
        Role::Reviewer => include_str!("../../../skills/reviewer/SKILL.md"),
        Role::GitCoder => include_str!("../../../skills/git-coder/SKILL.md"),
        Role::WakeUp => include_str!("../../../skills/wake-up/SKILL.md"),
    }
}

impl LabProfile {
    /// The profile shipped with the binary (the repository's `profile/` and `skills/`).
    pub fn builtin() -> Self {
        LabProfile {
            settings: toml::from_str(BUILTIN_TOML).expect("built-in lab profile is valid"),
            standards: BUILTIN_STANDARDS.to_string(),
            skills: Role::ALL
                .into_iter()
                .map(|r| (r, builtin_skill(r).to_string()))
                .collect(),
        }
    }

    /// Loads a profile directory laid out like the repository (`lab-profile.toml`,
    /// `skills/<role>/SKILL.md`, `skills/standards/STANDARDS.md`); missing files fall back to
    /// the built-in ones. A missing directory means the built-in profile.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let mut p = Self::builtin();
        let read = |rel: &str| std::fs::read_to_string(dir.join(rel)).ok();
        if let Some(t) = read("lab-profile.toml") {
            p.settings = toml::from_str(&t).map_err(|e| {
                format!(
                    "{}/lab-profile.toml is not valid: {}",
                    dir.display(),
                    e.message()
                )
            })?;
        }
        if let Some(s) = read("skills/standards/STANDARDS.md") {
            p.standards = s;
        }
        for role in Role::ALL {
            if let Some(s) = read(&format!("skills/{}/SKILL.md", role.as_str())) {
                p.skills.insert(role, s);
            }
        }
        Ok(p)
    }

    /// The instructions an agent gets: its role skill, the lab standards, the language rule and
    /// the profile's extra instructions. Nothing else.
    pub fn instructions(&self, role: Role) -> String {
        let mut out = String::new();
        out.push_str(self.skills.get(&role).map(String::as_str).unwrap_or(""));
        out.push_str("\n\n");
        out.push_str(&self.standards);
        out.push_str(&format!(
            "\n\n## Language\n\nWrite everything that goes into code and version control in {}.\n",
            self.settings.language
        ));
        if !self.settings.attribution {
            out.push_str("\n## Attribution\n\nAdd no AI attribution or co-author trailers to commits or pull requests.\n");
        }
        if !self.settings.extra_instructions.trim().is_empty() {
            out.push_str("\n## Lab notes\n\n");
            out.push_str(self.settings.extra_instructions.trim());
            out.push('\n');
        }
        out
    }
}
