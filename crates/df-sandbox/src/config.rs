//! What a lab container is made of.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// A bind mount from a host path to a path inside the container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bind {
    pub source: PathBuf,
    /// Absolute path inside the container.
    pub target: PathBuf,
    pub read_only: bool,
}

impl Bind {
    pub fn ro(source: impl Into<PathBuf>, target: impl Into<PathBuf>) -> Self {
        Bind {
            source: source.into(),
            target: target.into(),
            read_only: true,
        }
    }
    pub fn rw(source: impl Into<PathBuf>, target: impl Into<PathBuf>) -> Self {
        Bind {
            source: source.into(),
            target: target.into(),
            read_only: false,
        }
    }
}

/// Hard limits applied through the lab's cgroup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CgroupLimits {
    /// Percent of one CPU (`cpu.max`), e.g. 400 for four cores.
    pub cpu_percent: u32,
    pub memory_mib: u64,
    pub pids_max: u64,
}

/// Everything the setup helper needs; written as JSON and passed to `df-sandbox-setup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerConfig {
    pub lab: String,
    /// Host directory that becomes `/lab` (durable).
    pub lab_root: PathBuf,
    /// Host runtime directory (throwaway): pid file, the rootfs mount point.
    pub run_dir: PathBuf,
    /// Host directory with the host services' sockets, mounted at `/run/df`.
    pub socket_dir: PathBuf,
    /// Extra bind mounts (harness binaries, login files, profile, the lab's own binaries).
    pub binds: Vec<Bind>,
    /// The init's argv inside the container (pid 1).
    pub init_argv: Vec<String>,
    /// The init's environment (nothing is inherited).
    pub init_env: Vec<(String, String)>,
    pub hostname: String,
    /// The lab's cgroup, already created by the host. `None` runs without hard limits
    /// (tests only; the host service always sets one).
    pub cgroup: Option<PathBuf>,
}

impl ContainerConfig {
    /// The standard system binds: `/usr` and `/etc` read-only; `/bin`, `/lib`, `/lib64`, `/sbin`
    /// as on the host (symlinks are recreated, directories bound read-only).
    pub fn system_binds() -> Vec<Bind> {
        let mut v = vec![Bind::ro("/usr", "/usr"), Bind::ro("/etc", "/etc")];
        for d in ["/bin", "/lib", "/lib64", "/sbin"] {
            let p = std::path::Path::new(d);
            if p.is_dir() && !p.is_symlink() {
                v.push(Bind::ro(d, d));
            }
        }
        v
    }
}
