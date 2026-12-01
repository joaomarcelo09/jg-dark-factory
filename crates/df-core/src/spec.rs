//! Spec intake: parse a markdown spec, lint it and freeze it read-only with a SHA-256 hash.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Sections every spec must have, in the order they are reported when missing.
pub const REQUIRED_SECTIONS: [&str; 5] = [
    "Goal",
    "Scope",
    "Out of scope",
    "Acceptance criteria",
    "Constraints",
];

/// One `## ` section of a spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub title: String,
    /// 1-based line number of the heading.
    pub line: usize,
    pub body: String,
}

/// A parsed spec.
#[derive(Debug, Clone)]
pub struct Spec {
    pub title: Option<String>,
    pub sections: Vec<Section>,
}

/// One acceptance criterion: a top-level list item of the "Acceptance criteria" section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Criterion {
    pub line: usize,
    pub text: String,
}

/// A lint problem, always with a line and a reason the user can act on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintProblem {
    pub line: usize,
    pub message: String,
}

impl std::fmt::Display for LintProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl Spec {
    /// Parses `## ` headings outside fenced code blocks into sections.
    pub fn parse(text: &str) -> Spec {
        let mut title = None;
        let mut sections: Vec<Section> = Vec::new();
        let mut in_fence = false;
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                in_fence = !in_fence;
            }
            if !in_fence {
                if let Some(rest) = line.strip_prefix("# ")
                    && title.is_none()
                    && sections.is_empty()
                {
                    title = Some(rest.trim().to_string());
                    continue;
                }
                if let Some(rest) = line.strip_prefix("## ") {
                    sections.push(Section {
                        title: rest.trim().to_string(),
                        line: idx + 1,
                        body: String::new(),
                    });
                    continue;
                }
            }
            if let Some(section) = sections.last_mut() {
                section.body.push_str(line);
                section.body.push('\n');
            }
        }
        Spec { title, sections }
    }

    pub fn section(&self, title: &str) -> Option<&Section> {
        self.sections
            .iter()
            .find(|s| s.title.eq_ignore_ascii_case(title))
    }

    /// Top-level list items of the "Acceptance criteria" section, continuation lines joined.
    pub fn acceptance_criteria(&self) -> Vec<Criterion> {
        let Some(section) = self.section("Acceptance criteria") else {
            return Vec::new();
        };
        let mut out: Vec<Criterion> = Vec::new();
        for (offset, line) in section.body.lines().enumerate() {
            let line_no = section.line + 1 + offset;
            if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
                out.push(Criterion {
                    line: line_no,
                    text: rest.trim().to_string(),
                });
            } else if line.starts_with(char::is_whitespace)
                && !line.trim().is_empty()
                && let Some(last) = out.last_mut()
            {
                last.text.push(' ');
                last.text.push_str(line.trim());
            }
        }
        out
    }
}

/// Returns the runnable commands named in backticks in `text`.
///
/// A code span counts as a command when its first word looks like a program (a plain name or a
/// path, not a placeholder or a flag) and it either has arguments or names a script.
pub fn commands_in(text: &str) -> Vec<String> {
    let span = Regex::new(r"`([^`]+)`").expect("static regex");
    let program = Regex::new(r"^[A-Za-z0-9_.][A-Za-z0-9_./+-]*$").expect("static regex");
    span.captures_iter(text)
        .map(|c| c[1].trim().to_string())
        .filter(|code| {
            // `! cmd` passes when cmd fails: the command is what follows the `!`.
            let code = code
                .strip_prefix('!')
                .map_or(code.as_str(), str::trim_start);
            let mut words = code.split_whitespace();
            let Some(first) = words.next() else {
                return false;
            };
            if !program.is_match(first) {
                return false;
            }
            let has_args = words.next().is_some();
            let is_script = first.ends_with(".sh") || first.starts_with("./");
            has_args || is_script
        })
        .collect()
}

/// Lints a spec. An empty result means the spec is accepted.
pub fn lint(text: &str) -> Vec<LintProblem> {
    let spec = Spec::parse(text);
    let mut problems = Vec::new();
    for required in REQUIRED_SECTIONS {
        match spec.section(required) {
            None => problems.push(LintProblem {
                line: 1,
                message: format!("missing required section \"## {required}\""),
            }),
            Some(section) if section.body.trim().is_empty() => problems.push(LintProblem {
                line: section.line,
                message: format!("section \"## {required}\" is empty"),
            }),
            Some(_) => {}
        }
    }
    if spec.section("Acceptance criteria").is_some() {
        let criteria = spec.acceptance_criteria();
        if criteria.is_empty() {
            let line = spec.section("Acceptance criteria").map_or(1, |s| s.line);
            problems.push(LintProblem {
                line,
                message: "\"## Acceptance criteria\" has no list items".into(),
            });
        }
        for criterion in criteria {
            if commands_in(&criterion.text).is_empty() {
                let preview: String = criterion.text.chars().take(60).collect();
                problems.push(LintProblem {
                    line: criterion.line,
                    message: format!(
                        "acceptance criterion names no runnable command in backticks: \"{preview}\""
                    ),
                });
            }
        }
    }
    problems
}

/// SHA-256 of the spec text, hex encoded.
pub fn hash(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// A frozen spec on disk.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FrozenSpec {
    pub sha256: String,
    pub path: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum FreezeError {
    #[error("spec does not pass lint:\n{}", .0.iter().map(|p| format!("  {p}")).collect::<Vec<_>>().join("\n"))]
    Lint(Vec<LintProblem>),
    #[error("cannot write frozen spec {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("frozen spec {path} exists with different content (hash mismatch)")]
    Tampered { path: PathBuf },
}

/// Lints `text` and freezes it read-only (mode 0444) under `dir/<sha256>.md`.
/// Freezing the same text twice is a no-op that returns the same result.
pub fn freeze(text: &str, dir: &Path) -> Result<FrozenSpec, FreezeError> {
    let problems = lint(text);
    if !problems.is_empty() {
        return Err(FreezeError::Lint(problems));
    }
    let sha = hash(text);
    let path = dir.join(format!("{sha}.md"));
    let io = |source| FreezeError::Io {
        path: path.clone(),
        source,
    };
    if path.exists() {
        let existing = fs::read_to_string(&path).map_err(io)?;
        if hash(&existing) != sha {
            return Err(FreezeError::Tampered { path });
        }
        return Ok(FrozenSpec { sha256: sha, path });
    }
    fs::create_dir_all(dir).map_err(io)?;
    let tmp = dir.join(format!(".{sha}.tmp"));
    {
        let mut f = fs::File::create(&tmp).map_err(io)?;
        f.write_all(text.as_bytes()).map_err(io)?;
        f.sync_all().map_err(io)?;
    }
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o444)).map_err(io)?;
    fs::rename(&tmp, &path).map_err(io)?;
    Ok(FrozenSpec { sha256: sha, path })
}

/// Checks that a frozen spec still matches its hash.
pub fn verify_frozen(frozen: &FrozenSpec) -> std::io::Result<bool> {
    Ok(hash(&fs::read_to_string(&frozen.path)?) == frozen.sha256)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "# Toy\n\n## Goal\nA toy.\n\n## Scope\n- one thing\n\n## Out of scope\n- other things\n\n## Acceptance criteria\n- It builds: `cargo build --locked`\n- The script passes: `scripts/check.sh`\n  with a continuation line\n\n## Constraints\n- Rust\n";

    #[test]
    fn spec_accepts_a_complete_spec() {
        assert_eq!(lint(GOOD), Vec::<LintProblem>::new());
    }

    #[test]
    fn spec_rejects_each_missing_section() {
        for section in REQUIRED_SECTIONS {
            let text = GOOD.replace(&format!("## {section}\n"), "## Renamed\n");
            let problems = lint(&text);
            assert!(
                problems
                    .iter()
                    .any(|p| p.message.contains(&format!("\"## {section}\""))),
                "missing {section} not reported: {problems:?}"
            );
        }
    }

    #[test]
    fn spec_rejects_criterion_without_command() {
        let text = GOOD.replace("- It builds: `cargo build --locked`", "- It builds nicely");
        let problems = lint(&text);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].message.contains("no runnable command"));
        assert_eq!(problems[0].line, 13);
    }

    #[test]
    fn spec_accepts_a_negated_command() {
        for code in ["`! grep -q TODO src/lib.rs`", "`!grep -q TODO src/lib.rs`"] {
            let text = GOOD.replace("`cargo build --locked`", code);
            assert_eq!(lint(&text), Vec::<LintProblem>::new(), "{code}");
        }
        // A bare `!` or a negated placeholder is still no command.
        for code in ["`!`", "`! <agent>`"] {
            let text = GOOD.replace("`cargo build --locked`", code);
            assert_eq!(lint(&text).len(), 1, "{code} accepted as a command");
        }
    }

    #[test]
    fn spec_rejects_placeholder_or_file_name_as_command() {
        for code in [
            "`<agent> turn failed`",
            "`rustfmt.toml`",
            "`--model x`",
            "`acme/widgets`",
        ] {
            let text = GOOD.replace("`cargo build --locked`", code);
            assert_eq!(lint(&text).len(), 1, "{code} accepted as a command");
        }
    }

    #[test]
    fn spec_rejects_empty_section_and_empty_criteria() {
        let text = GOOD.replace("A toy.\n", "");
        assert!(lint(&text).iter().any(|p| p.message.contains("is empty")));
        let start = GOOD.find("- It builds").unwrap();
        let end = GOOD.find("## Constraints").unwrap();
        let text = format!("{}Prose only.\n\n{}", &GOOD[..start], &GOOD[end..]);
        assert!(
            lint(&text)
                .iter()
                .any(|p| p.message.contains("no list items"))
        );
    }

    #[test]
    fn spec_ignores_headings_inside_code_fences() {
        let text = GOOD.replace("## Goal\nA toy.", "## Goal\nA toy.\n```\n## Scope\n```");
        let spec = Spec::parse(&text);
        assert_eq!(
            spec.sections.iter().filter(|s| s.title == "Scope").count(),
            1
        );
    }

    #[test]
    fn spec_freeze_is_read_only_and_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let frozen = freeze(GOOD, dir.path()).unwrap();
        let mode = fs::metadata(&frozen.path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o444);
        assert_eq!(frozen.sha256, hash(GOOD));
        assert!(verify_frozen(&frozen).unwrap());
        assert_eq!(freeze(GOOD, dir.path()).unwrap(), frozen);
    }

    #[test]
    fn spec_accepts_the_prd() {
        let prd = include_str!("../../../prd.md");
        assert_eq!(lint(prd), Vec::<LintProblem>::new());
        assert!(Spec::parse(prd).acceptance_criteria().len() > 40);
    }

    #[test]
    fn spec_freeze_refuses_a_failing_spec() {
        let dir = tempfile::tempdir().unwrap();
        let err = freeze("# x\n## Goal\ny\n", dir.path()).unwrap_err();
        assert!(matches!(err, FreezeError::Lint(_)));
        assert!(err.to_string().contains("missing required section"));
    }
}
