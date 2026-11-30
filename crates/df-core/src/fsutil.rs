//! Crash-safe file helpers: atomic writes and owner-only, size-capped logs.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::redact::redact;

/// Writes `data` to `path` atomically: a temporary file in the same directory, fsync, rename.
pub fn write_atomic(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
    fs::rename(&tmp, path)?;
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Serializes `value` as pretty JSON and writes it atomically.
pub fn write_json_atomic<T: serde::Serialize>(path: &Path, value: &T, mode: u32) -> io::Result<()> {
    let data = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    write_atomic(path, &data, mode)
}

/// Default size at which an owner-only log is rotated.
pub const LOG_ROTATE_BYTES: u64 = 1024 * 1024;

/// An append-only log that may hold agent output: mode 0600, every line redacted,
/// rotated to `<name>.1` once it passes the size limit.
#[derive(Debug, Clone)]
pub struct OwnerLog {
    path: PathBuf,
    limit: u64,
}

impl OwnerLog {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        OwnerLog {
            path: path.into(),
            limit: LOG_ROTATE_BYTES,
        }
    }

    pub fn with_limit(mut self, limit: u64) -> Self {
        self.limit = limit;
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends one timestamped, redacted entry.
    pub fn append(&self, message: &str) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        if fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0) >= self.limit {
            let rotated = self.path.with_extension("log.1");
            fs::rename(&self.path, rotated)?;
        }
        let mut f = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(&self.path)?;
        // A file created by someone else with a wider mode is tightened.
        f.set_permissions(fs::Permissions::from_mode(0o600))?;
        let stamp = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
        let clean = redact(message);
        for line in clean.lines() {
            writeln!(f, "{stamp} {line}")?;
        }
        Ok(())
    }
}

/// Whether a process with this pid exists and has not exited. A zombie (exited, not yet reaped
/// by its parent) counts as gone: waiting on it would never end.
pub fn pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: kill with signal 0 only checks for existence and permission.
    let r = unsafe { libc::kill(pid, 0) };
    let exists = r == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    if !exists {
        return false;
    }
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => !stat
            .rsplit_once(") ")
            .is_some_and(|(_, rest)| rest.starts_with('Z') || rest.starts_with('X')),
        Err(_) => true,
    }
}

/// Free bytes on the filesystem holding `path`.
pub fn free_bytes(path: &Path) -> io::Result<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is a valid NUL-terminated path and st is a valid out pointer.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(st.f_bavail as u64 * st.f_frsize as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_sets_mode_and_content() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a/b.json");
        write_atomic(&p, b"x", 0o600).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"x");
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn owner_log_is_private_redacted_and_rotates() {
        let dir = tempfile::tempdir().unwrap();
        let log = OwnerLog::new(dir.path().join("supervisor.log")).with_limit(32);
        log.append("token ghp_abcdefghijklmnopqrstuvwxyz0123456789 leaked")
            .unwrap();
        let text = fs::read_to_string(log.path()).unwrap();
        assert!(!text.contains("ghp_abcdef"), "{text}");
        assert_eq!(
            fs::metadata(log.path()).unwrap().permissions().mode() & 0o777,
            0o600
        );
        log.append("second entry pushes it over the limit").unwrap();
        assert!(dir.path().join("supervisor.log.1").exists());
    }

    #[test]
    fn pid_alive_treats_a_zombie_as_gone() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id() as i32;
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            !pid_alive(pid),
            "an exited, unreaped child counted as alive"
        );
        child.wait().unwrap();
    }

    #[test]
    fn pid_alive_detects_self_and_dead() {
        assert!(pid_alive(std::process::id() as i32));
        assert!(!pid_alive(0));
        assert!(!pid_alive(i32::MAX - 7));
    }
}
