//! Where everything lives. Every directory is classified as durable or throwaway.
//!
//! Durable (survives turns, Stop, crashes and reboots; removed only by `lab destroy`):
//! `labs/<lab>/root` (the container's `/lab`: projects, worktrees, agent homes, session stores,
//! caches, memory), `specs/`, `mail/`, `audit.jsonl`, `usage.jsonl`, `board.json`, `tasks.json`,
//! settings.
//! Throwaway: `labs/<lab>/run` (pid files and sockets), reclaimed on start when its owner is dead.

use std::path::{Path, PathBuf};

/// Resolves the state directory: explicit value, `DF_STATE_DIR`, `$XDG_STATE_HOME/dark-factory`,
/// then `~/.local/state/dark-factory`.
pub fn state_dir(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    if let Some(p) = std::env::var_os("DF_STATE_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(p) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(p).join("dark-factory");
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/tmp".into());
    home.join(".local/state/dark-factory")
}

/// Paths inside the container.
pub mod inside {
    pub const LAB: &str = "/lab";
    pub const PROJECTS: &str = "/lab/projects";
    pub const HOMES: &str = "/lab/home";
    pub const CACHE: &str = "/lab/cache";
    pub const MEMORY_DB: &str = "/lab/memory/memory.db";
    pub const RUN: &str = "/lab/run";
    pub const INIT_SOCKET: &str = "/lab/run/init.sock";
    pub const HUB_SOCKET: &str = "/run/df/hub.sock";
    pub const PROXY_SOCKET: &str = "/run/df/proxy.sock";
    pub const HARNESS_BIN: &str = "/opt/df/harness";
    pub const DF_BIN: &str = "/opt/df/bin";
    pub const PROFILE: &str = "/opt/df/profile";
    /// The broker's host-owned mirrors, read-only: the merged integration branch reaches the
    /// agents' clones from here (the lab cannot fetch from GitHub).
    pub const MIRRORS: &str = "/opt/df/mirrors";
    /// Frozen specs, read-only, named by their SHA-256.
    pub const SPECS: &str = "/lab/specs";
    /// Spec drafts the Orchestrator writes before registering them.
    pub const SPEC_DRAFTS: &str = "/lab/spec-drafts";
    pub const PROXY_ADDR: &str = "127.0.0.1:3128";
}

#[derive(Debug, Clone)]
pub struct StatePaths {
    pub root: PathBuf,
}

impl StatePaths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        StatePaths { root: root.into() }
    }
    pub fn roles_toml(&self) -> PathBuf {
        self.root.join("roles.toml")
    }
    pub fn lab_toml(&self) -> PathBuf {
        self.root.join("lab.toml")
    }
    pub fn desktop_toml(&self) -> PathBuf {
        self.root.join("desktop.toml")
    }
    pub fn models_cache(&self) -> PathBuf {
        self.root.join("cache/models")
    }
    pub fn lab(&self, lab: &str) -> LabPaths {
        LabPaths {
            dir: self.root.join("labs").join(lab),
            name: lab.to_string(),
        }
    }
    pub fn labs(&self) -> Vec<String> {
        let mut out: Vec<String> = std::fs::read_dir(self.root.join("labs"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        out.sort();
        out
    }
}

#[derive(Debug, Clone)]
pub struct LabPaths {
    pub dir: PathBuf,
    pub name: String,
}

impl LabPaths {
    /// The lab's cgroup leaf, `lab-<name>-<hash>`: the hash of the lab directory keeps two state
    /// roots (the user's lab and a test or e2e lab of the same name) out of each other's cgroup.
    pub fn cgroup_name(&self) -> String {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(self.dir.as_os_str().as_encoded_bytes());
        let hex: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
        format!("lab-{}-{hex}", self.name)
    }
    pub fn status(&self) -> PathBuf {
        self.dir.join("status.json")
    }
    pub fn audit(&self) -> PathBuf {
        self.dir.join("audit.jsonl")
    }
    pub fn supervisor_log(&self) -> PathBuf {
        self.dir.join("supervisor.log")
    }
    pub fn usage(&self) -> PathBuf {
        self.dir.join("usage.jsonl")
    }
    pub fn board(&self) -> PathBuf {
        self.dir.join("board.json")
    }
    pub fn tasks(&self) -> PathBuf {
        self.dir.join("tasks.json")
    }
    pub fn mail(&self) -> PathBuf {
        self.dir.join("mail")
    }
    pub fn specs(&self) -> PathBuf {
        self.dir.join("specs")
    }
    pub fn lab_json(&self) -> PathBuf {
        self.dir.join("lab.json")
    }
    /// Throwaway runtime state on the host side.
    pub fn run(&self) -> PathBuf {
        self.dir.join("run")
    }
    pub fn init_state(&self) -> PathBuf {
        self.run().join("init.json")
    }
    pub fn hub_socket(&self) -> PathBuf {
        self.run().join("hub.sock")
    }
    pub fn proxy_socket(&self) -> PathBuf {
        self.run().join("proxy.sock")
    }
    /// The container's `/lab`, durable.
    pub fn root(&self) -> PathBuf {
        self.dir.join("root")
    }
    /// Spec drafts: writable inside the lab at `/lab/spec-drafts`.
    pub fn spec_drafts(&self) -> PathBuf {
        self.root().join("spec-drafts")
    }
    pub fn projects(&self) -> PathBuf {
        self.root().join("projects")
    }
    pub fn homes(&self) -> PathBuf {
        self.root().join("home")
    }
    pub fn home(&self, agent: &str) -> PathBuf {
        self.homes().join(agent)
    }
    pub fn cache(&self) -> PathBuf {
        self.root().join("cache")
    }
    pub fn memory_db(&self) -> PathBuf {
        self.root().join("memory/memory.db")
    }
    /// The lab's own runtime directory inside the container (`/lab/run`), throwaway.
    pub fn inner_run(&self) -> PathBuf {
        self.root().join("run")
    }
    /// The host path of `/lab/run/init.sock`.
    pub fn init_socket(&self) -> PathBuf {
        self.inner_run().join("init.sock")
    }
    /// The supervisor's persisted agent table (durable: used to resume sessions after Stop).
    pub fn agents_json(&self) -> PathBuf {
        self.root().join("state/agents.json")
    }
    pub fn durable_dirs(&self) -> Vec<PathBuf> {
        vec![
            self.projects(),
            self.homes(),
            self.cache(),
            self.root().join("memory"),
            self.root().join("state"),
            self.specs(),
            self.spec_drafts(),
            self.mail(),
        ]
    }
}

/// Valid lab, project, worktree and agent names: lowercase letters, digits, `-` and `_`,
/// starting with a letter or digit, at most 64 characters. Keeps paths and argv safe.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// A project's worktree inside the container.
pub fn worktree_dir(project: &str, worktree: &str) -> PathBuf {
    Path::new(inside::PROJECTS)
        .join(project)
        .join("worktrees")
        .join(worktree)
}

/// A project's main clone inside the container.
pub fn repo_dir(project: &str) -> PathBuf {
    Path::new(inside::PROJECTS).join(project).join("repo")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_lab_name_in_two_state_roots_gets_two_cgroups() {
        let lab = |dir: &str| LabPaths {
            dir: PathBuf::from(dir),
            name: "main".into(),
        };
        let user = lab("/home/u/.local/state/dark-factory/labs/main").cgroup_name();
        let e2e = lab("/tmp/df-e2e-1/state/labs/main").cgroup_name();
        assert_ne!(user, e2e);
        assert!(user.starts_with("lab-main-") && user.len() == "lab-main-".len() + 8);
        assert_eq!(
            user,
            lab("/home/u/.local/state/dark-factory/labs/main").cgroup_name()
        );
    }

    #[test]
    fn names_are_validated() {
        assert!(valid_name("widgets-blue"));
        assert!(!valid_name("../etc"));
        assert!(!valid_name("A"));
        assert!(!valid_name("-x"));
        assert!(!valid_name(""));
    }

    #[test]
    fn layout_is_under_the_lab() {
        let s = StatePaths::new("/s");
        let l = s.lab("main");
        assert_eq!(
            l.home("coder-1"),
            Path::new("/s/labs/main/root/home/coder-1")
        );
        assert_eq!(
            l.init_socket(),
            Path::new("/s/labs/main/root/run/init.sock")
        );
    }
}
