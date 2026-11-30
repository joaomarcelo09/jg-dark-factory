//! Reclaiming runtime state left by a killed lab (pitfall 1), and finding orphans (pitfall 8).
//!
//! Start reclaims only runtime state whose owner is **provably dead**: the recorded init pid is
//! gone (or was reused, or the machine rebooted), and each socket has no listener. Anything live
//! or unreadable is refused with the reason. Only the named runtime paths are ever removed; no
//! lab file is deleted.

use std::fs;
use std::io;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use df_core::paths::LabPaths;
use serde::{Deserialize, Serialize};

/// `run/init.json`: who owns the running container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitState {
    pub lab: String,
    pub init_pid: i32,
    pub init_starttime: u64,
    pub setup_pid: i32,
    pub host_pid: i32,
    pub boot_id: String,
    pub started: String,
    #[serde(default)]
    pub cgroup: Option<PathBuf>,
}

pub fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Field 22 of `/proc/<pid>/stat`: the process start time, to detect pid reuse.
pub fn starttime(pid: i32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = &stat[stat.rfind(')')? + 2..];
    after.split_whitespace().nth(19)?.parse().ok()
}

impl InitState {
    /// The recorded init is still the same running process.
    pub fn is_alive(&self) -> bool {
        self.boot_id == boot_id()
            && df_core::fsutil::pid_alive(self.init_pid)
            && starttime(self.init_pid) == Some(self.init_starttime)
    }

    pub fn load(path: &Path) -> Result<Option<InitState>, RecoveryError> {
        match fs::read(path) {
            Ok(b) => serde_json::from_slice(&b)
                .map(Some)
                .map_err(|e| RecoveryError::Unreadable {
                    path: path.to_path_buf(),
                    reason: format!("not valid init state: {e}"),
                }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(RecoveryError::Unreadable {
                path: path.to_path_buf(),
                reason: e.to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RecoveryError {
    #[error(
        "lab {lab} is already running (init pid {pid}); stop it first with `dark-factory lab stop`"
    )]
    Live { lab: String, pid: i32 },
    #[error("{path} has a live listener; another lab service is using it")]
    Listening { path: PathBuf },
    #[error("{path} is not a socket; refusing to remove it (move it away if it is yours)")]
    NotSocket { path: PathBuf },
    #[error("cannot read runtime state {path}: {reason}; fix its permissions or remove it by hand")]
    Unreadable { path: PathBuf, reason: String },
    #[error("cannot reclaim {path}: {reason}")]
    Io { path: PathBuf, reason: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reclaimed {
    pub paths: Vec<PathBuf>,
    pub orphans_killed: usize,
}

impl Reclaimed {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.orphans_killed == 0
    }
}

/// Sockets a lab owns at runtime.
pub fn runtime_sockets(paths: &LabPaths) -> Vec<PathBuf> {
    vec![
        paths.run().join("sock/hub.sock"),
        paths.run().join("sock/proxy.sock"),
        paths.init_socket(),
    ]
}

/// Checks a socket path: missing or dead is reclaimable, live or not-a-socket is refused.
fn check_socket(path: &Path) -> Result<bool, RecoveryError> {
    let md = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return Err(RecoveryError::Unreadable {
                path: path.to_path_buf(),
                reason: e.to_string(),
            });
        }
    };
    if !md.file_type().is_socket() {
        return Err(RecoveryError::NotSocket {
            path: path.to_path_buf(),
        });
    }
    match UnixStream::connect(path) {
        Ok(_) => Err(RecoveryError::Listening {
            path: path.to_path_buf(),
        }),
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::ECONNREFUSED) | Some(libc::ENOENT)
            ) =>
        {
            Ok(true)
        }
        Err(e) => Err(RecoveryError::Unreadable {
            path: path.to_path_buf(),
            reason: e.to_string(),
        }),
    }
}

/// Inspects the lab's runtime state without changing anything.
pub fn check(paths: &LabPaths) -> Result<Vec<PathBuf>, RecoveryError> {
    check_sockets(paths, &runtime_sockets(paths))
}

fn check_sockets(paths: &LabPaths, sockets: &[PathBuf]) -> Result<Vec<PathBuf>, RecoveryError> {
    let mut stale = Vec::new();
    if let Some(state) = InitState::load(&paths.init_state())? {
        if state.is_alive() {
            return Err(RecoveryError::Live {
                lab: paths.name.clone(),
                pid: state.init_pid,
            });
        }
        stale.push(paths.init_state());
    }
    for s in sockets {
        if check_socket(s)? {
            stale.push(s.clone());
        }
    }
    Ok(stale)
}

/// Reclaims all of the lab's dead runtime state (the host service's sockets included).
/// Refuses (and changes nothing) if anything is live or unreadable.
pub fn reclaim(paths: &LabPaths, cgroup: Option<&Path>) -> Result<Reclaimed, RecoveryError> {
    reclaim_from(paths, check(paths)?, cgroup)
}

/// Reclaims the container's own runtime state only (init state, init socket, rootfs, cgroup):
/// what a container start needs, once the host service holds its own sockets.
pub fn reclaim_container(
    paths: &LabPaths,
    cgroup: Option<&Path>,
) -> Result<Reclaimed, RecoveryError> {
    reclaim_from(paths, check_sockets(paths, &[paths.init_socket()])?, cgroup)
}

fn reclaim_from(
    paths: &LabPaths,
    stale: Vec<PathBuf>,
    cgroup: Option<&Path>,
) -> Result<Reclaimed, RecoveryError> {
    let mut out = Reclaimed::default();
    for p in stale {
        fs::remove_file(&p).map_err(|e| RecoveryError::Io {
            path: p.clone(),
            reason: e.to_string(),
        })?;
        out.paths.push(p);
    }
    // The rootfs mount point: its mount died with the namespace; an empty dir is left.
    let rootfs = paths.run().join("rootfs");
    if rootfs.is_dir() && fs::remove_dir(&rootfs).is_ok() {
        out.paths.push(rootfs);
    }
    // Processes left in the lab's cgroup by a dead init are orphans: kill them. The cgroup
    // itself is kept for the new container.
    if let Some(cg) = cgroup.filter(|c| c.exists()) {
        let procs = crate::cgroup::procs(cg).unwrap_or_default();
        if !procs.is_empty() {
            let _ = std::fs::write(cg.join("cgroup.kill"), "1");
            for _ in 0..100 {
                if crate::cgroup::procs(cg)
                    .map(|p| p.is_empty())
                    .unwrap_or(true)
                {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            out.orphans_killed = procs.len();
        }
    }
    Ok(out)
}

/// `df-init` processes for this lab that are not the recorded live init (pitfall 8).
pub fn orphan_inits(lab: &str, recorded: Option<i32>) -> Vec<i32> {
    let needle = format!("--lab\0{lab}\0");
    let mut out = Vec::new();
    for e in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        if Some(pid) == recorded {
            continue;
        }
        let Ok(cmd) = fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        let cmd = String::from_utf8_lossy(&cmd);
        let first = cmd.split('\0').next().unwrap_or("");
        if first.ends_with("df-init") && cmd.contains(&needle) {
            out.push(pid);
        }
    }
    out
}
