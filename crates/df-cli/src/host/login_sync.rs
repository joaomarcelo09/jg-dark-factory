//! Keeps the lab's login stage in step with the user's home.
//!
//! The container mounts `<lab>/run/login/<harness>` as a folder, so a file renamed into place in
//! the stage shows inside the lab at once (a single-file bind would stay on the old inode).
//! Every non-`copy` login file of an available harness is copied into the stage by temp file and
//! rename, mode 0600: when the lab's binds are built, and again whenever the host file's mtime
//! changes. Only mtimes are kept in memory; contents and tokens are never logged or audited.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use df_core::roles::HarnessId;
use df_harness::{Availability, adapter};

/// Copies `src` to `dest` by temp file + rename, mode 0600.
fn copy_atomic(src: &Path, dest: &Path) -> std::io::Result<()> {
    let data = std::fs::read(src)?;
    df_core::fsutil::write_atomic(dest, &data, 0o600)
}

/// The non-`copy` login files of an available harness that exist in `home`.
fn files(h: HarnessId, home: &Path) -> Vec<(PathBuf, PathBuf)> {
    adapter(h)
        .login_files()
        .into_iter()
        .filter(|lf| !lf.copy)
        .map(|lf| (home.join(&lf.user_rel), lf.user_rel))
        .filter(|(src, _)| src.is_file())
        .collect()
}

/// Copies every non-`copy` login file of every available harness into `<stage_root>/<harness>/`.
pub fn populate(
    avail: &BTreeMap<HarnessId, Availability>,
    home: &Path,
    stage_root: &Path,
) -> Result<(), String> {
    for (h, a) in avail {
        if !matches!(a, Availability::Available { .. }) {
            continue;
        }
        let dir = stage_root.join(h.as_str());
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        for (src, rel) in files(*h, home) {
            let dest = dir.join(rel);
            copy_atomic(&src, &dest)
                .map_err(|e| format!("cannot stage {}: {e}", dest.display()))?;
        }
    }
    Ok(())
}

/// The host-to-lab sync state: the host mtime seen at the last sync of each login file.
#[derive(Default)]
pub struct LoginSync {
    seen: BTreeMap<(HarnessId, PathBuf), SystemTime>,
}

impl LoginSync {
    pub fn new() -> Self {
        Self::default()
    }

    /// One sync tick. Returns the harness of every login file copied into the stage again.
    /// A file seen for the first time is copied only when the stage does not already hold the
    /// same bytes (the stage was filled when the lab's binds were built).
    pub fn tick(
        &mut self,
        avail: &BTreeMap<HarnessId, Availability>,
        home: &Path,
        stage_root: &Path,
    ) -> Vec<HarnessId> {
        let mut synced = Vec::new();
        for (h, a) in avail {
            if !matches!(a, Availability::Available { .. }) {
                continue;
            }
            for (src, rel) in files(*h, home) {
                let Some(mtime) = std::fs::metadata(&src).ok().and_then(|m| m.modified().ok())
                else {
                    continue;
                };
                let key = (*h, rel.clone());
                let dest = stage_root.join(h.as_str()).join(&rel);
                let needs = match self.seen.get(&key) {
                    Some(prev) => *prev != mtime,
                    None => match (std::fs::read(&src), std::fs::read(&dest)) {
                        (Ok(a), Ok(b)) => a != b,
                        _ => true,
                    },
                };
                if needs {
                    if copy_atomic(&src, &dest).is_err() {
                        continue;
                    }
                    synced.push(*h);
                }
                self.seen.insert(key, mtime);
            }
        }
        synced
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn avail() -> BTreeMap<HarnessId, Availability> {
        [(
            HarnessId::ClaudeCode,
            Availability::Available {
                binary: "/bin/true".into(),
            },
        )]
        .into()
    }

    #[test]
    fn login_sync_host_rename_updates_stage() {
        let home = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir().unwrap();
        let cred = home.path().join(".claude/.credentials.json");
        std::fs::create_dir_all(cred.parent().unwrap()).unwrap();
        std::fs::write(&cred, r#"{"claudeAiOauth":{"refreshToken":"fake-one"}}"#).unwrap();
        populate(&avail(), home.path(), stage.path()).unwrap();
        let staged = stage.path().join("claude-code/.claude/.credentials.json");
        assert!(
            std::fs::read_to_string(&staged)
                .unwrap()
                .contains("fake-one")
        );
        assert_eq!(std::fs::metadata(&staged).unwrap().mode() & 0o777, 0o600);

        let mut sync = LoginSync::new();
        // Nothing changed: the first tick only records the file.
        assert!(sync.tick(&avail(), home.path(), stage.path()).is_empty());

        // The host CLI refreshes: a new file renamed into place (new inode, new content).
        let old_ino = std::fs::metadata(&cred).unwrap().ino();
        let tmp = home.path().join(".claude/.tmp-refresh");
        std::fs::write(&tmp, r#"{"claudeAiOauth":{"refreshToken":"fake-two"}}"#).unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&tmp)
            .unwrap()
            .set_modified(SystemTime::now() + std::time::Duration::from_secs(5))
            .unwrap();
        std::fs::rename(&tmp, &cred).unwrap();
        assert_ne!(std::fs::metadata(&cred).unwrap().ino(), old_ino);

        assert_eq!(
            sync.tick(&avail(), home.path(), stage.path()),
            vec![HarnessId::ClaudeCode]
        );
        assert!(
            std::fs::read_to_string(&staged)
                .unwrap()
                .contains("fake-two")
        );
        assert_eq!(std::fs::metadata(&staged).unwrap().mode() & 0o777, 0o600);
        // No change, no sync.
        assert!(sync.tick(&avail(), home.path(), stage.path()).is_empty());
    }
}
