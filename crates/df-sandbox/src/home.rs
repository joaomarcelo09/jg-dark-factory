//! Durable agent homes: `/lab/home/<agent>/`, holding the harness's session store and the config
//! rendered from the lab profile. Login files are symlinks to the read-only staging mount
//! (`/opt/df/login/<harness>/...`), so they are linked read-only and never copied.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use df_harness::{Harness, LabProfile, Launch};

/// Where a harness's login files are mounted read-only inside the container.
pub fn login_stage(harness: &dyn Harness) -> PathBuf {
    PathBuf::from("/opt/df/login").join(harness.id().as_str())
}

/// Prepares (or refreshes) an agent home under `homes_dir` (the container's `/lab/home`, or its
/// host path in tests). Existing files, session stores included, are kept; only the rendered
/// profile files are rewritten, and login links are (re)created.
pub fn prepare(
    homes_dir: &Path,
    harness: &dyn Harness,
    profile: &LabProfile,
    launch: &Launch,
    stage: &Path,
) -> io::Result<PathBuf> {
    let home = homes_dir.join(&launch.agent);
    fs::create_dir_all(&home)?;
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
    for f in harness.render_profile(profile, launch) {
        let p = home.join(&f.home_rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent)?;
        }
        df_core::fsutil::write_atomic(&p, f.contents.as_bytes(), 0o600)?;
    }
    for lf in harness.login_files() {
        let link = home.join(&lf.home_rel);
        if let Some(parent) = link.parent() {
            fs::create_dir_all(parent)?;
        }
        let target = stage.join(&lf.user_rel);
        match fs::symlink_metadata(&link) {
            Ok(m) if m.file_type().is_symlink() && fs::read_link(&link)? == target => continue,
            Ok(_) => fs::remove_file(&link)?,
            Err(_) => {}
        }
        std::os::unix::fs::symlink(&target, &link)?;
    }
    Ok(home)
}
