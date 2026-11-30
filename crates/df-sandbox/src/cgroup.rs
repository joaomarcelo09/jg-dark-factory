//! Hard limits through cgroup v2, in the user's delegated subtree
//! (`/sys/fs/cgroup/.../user@<uid>.service/dark-factory.slice/<leaf>`, the leaf from
//! `LabPaths::cgroup_name`).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::config::CgroupLimits;

pub const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// The user's delegated cgroup (`user@<uid>.service`), found from our own cgroup.
pub fn delegated_base() -> io::Result<PathBuf> {
    let text = fs::read_to_string("/proc/self/cgroup")?;
    let rel = text
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .ok_or_else(|| io::Error::other("no cgroup v2 hierarchy (is cgroup v2 mounted?)"))?;
    let mut base = PathBuf::from(CGROUP_ROOT);
    for part in Path::new(rel).components().skip(1) {
        base.push(part);
        let name = part.as_os_str().to_string_lossy();
        if name.starts_with("user@") && name.ends_with(".service") {
            return Ok(base);
        }
    }
    Err(io::Error::other(format!(
        "no delegated user cgroup in {rel}; run the lab from a systemd user session"
    )))
}

/// A lab's cgroup path from its leaf name (it may not exist yet).
pub fn lab_path(leaf: &str) -> io::Result<PathBuf> {
    Ok(delegated_base()?.join("dark-factory.slice").join(leaf))
}

fn enable_controllers(dir: &Path) -> io::Result<()> {
    let available = fs::read_to_string(dir.join("cgroup.controllers"))?;
    let wanted: Vec<String> = ["cpu", "memory", "pids"]
        .into_iter()
        .filter(|c| available.split_whitespace().any(|a| a == *c))
        .map(|c| format!("+{c}"))
        .collect();
    if wanted.len() < 3 {
        return Err(io::Error::other(format!(
            "cgroup {} lacks controllers (has: {}); cpu, memory and pids must be delegated",
            dir.display(),
            available.trim()
        )));
    }
    fs::write(dir.join("cgroup.subtree_control"), wanted.join(" "))
}

/// Creates (or reuses) the lab's cgroup and applies the limits.
pub fn create(leaf: &str, limits: &CgroupLimits) -> io::Result<PathBuf> {
    let path = lab_path(leaf)?;
    let slice = path
        .parent()
        .expect("lab cgroup has a parent")
        .to_path_buf();
    let base = slice.parent().expect("slice has a parent").to_path_buf();
    enable_controllers(&base)?;
    fs::create_dir_all(&slice)?;
    enable_controllers(&slice)?;
    match fs::create_dir(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    apply(&path, limits)?;
    Ok(path)
}

pub fn apply(path: &Path, limits: &CgroupLimits) -> io::Result<()> {
    let period = 100_000u64;
    let quota = u64::from(limits.cpu_percent) * period / 100;
    fs::write(path.join("cpu.max"), format!("{quota} {period}"))?;
    fs::write(
        path.join("memory.max"),
        (limits.memory_mib * 1024 * 1024).to_string(),
    )?;
    fs::write(path.join("memory.swap.max"), "0").or_else(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            Ok(())
        } else {
            Err(e)
        }
    })?;
    fs::write(path.join("pids.max"), limits.pids_max.to_string())?;
    Ok(())
}

pub fn procs(path: &Path) -> io::Result<Vec<i32>> {
    Ok(fs::read_to_string(path.join("cgroup.procs"))?
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect())
}

/// Kills everything left in the cgroup and removes it. Missing is fine.
pub fn remove(path: &Path) -> io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    if !procs(path)?.is_empty() {
        let _ = fs::write(path.join("cgroup.kill"), "1");
        for _ in 0..100 {
            if procs(path)?.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    // Child cgroups first (none are created today, but be thorough).
    if let Ok(rd) = fs::read_dir(path) {
        for e in rd.flatten() {
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                let _ = remove(&e.path());
            }
        }
    }
    fs::remove_dir(path)
}

/// Reads `memory.current`, `pids.current` and `cpu.stat usage_usec`.
pub fn usage(path: &Path) -> io::Result<(u64, u64, u64)> {
    let num = |f: &str| -> u64 {
        fs::read_to_string(path.join(f))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0)
    };
    let cpu = fs::read_to_string(path.join("cpu.stat"))?
        .lines()
        .find_map(|l| {
            l.strip_prefix("usage_usec ")
                .and_then(|v| v.trim().parse().ok())
        })
        .unwrap_or(0);
    Ok((num("memory.current"), num("pids.current"), cpu))
}
