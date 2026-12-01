//! Durable agent homes: `/lab/home/<agent>/`, holding the harness's session store and the config
//! rendered from the lab profile. Login files are symlinks to the read-only staging mount
//! (`/opt/df/login/<harness>/...`), so they are linked read-only and never copied — except the
//! login files declared `copy` (a login store that doubles as a writable per-agent database):
//! those are copied in once, and the copy is then the agent's own.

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
        if lf.copy {
            // Copied once: after that it is the agent's own store (sessions, token refreshes),
            // so a re-prepare never overwrites it.
            if !link.exists() {
                fs::copy(&target, &link)?;
                fs::set_permissions(&link, fs::Permissions::from_mode(0o600))?;
            }
            continue;
        }
        match fs::symlink_metadata(&link) {
            Ok(m) if m.file_type().is_symlink() && fs::read_link(&link)? == target => continue,
            Ok(_) => fs::remove_file(&link)?,
            Err(_) => {}
        }
        std::os::unix::fs::symlink(&target, &link)?;
    }
    Ok(home)
}

#[cfg(test)]
mod tests {
    use super::*;

    use df_harness::HarnessId;

    #[test]
    fn copied_login_files_enter_the_home_once() {
        let homes = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir().unwrap();
        let h = df_harness::adapter(HarnessId::OpenCode);
        let staged = stage.path().join(".local/share/opencode/opencode.db");
        fs::create_dir_all(staged.parent().unwrap()).unwrap();
        fs::write(&staged, "credentials-only snapshot").unwrap();
        let launch = Launch {
            role: df_harness::Role::Coder,
            agent: "coder-1".into(),
            program: "/opt/df/harness/opencode/opencode".into(),
            model: "opencode-go/glm-5.3".into(),
            effort: None,
            home: homes.path().join("coder-1"),
            cwd: "/lab".into(),
            system_prompt: "x".into(),
            max_turns: None,
        };
        let home = prepare(
            homes.path(),
            h.as_ref(),
            &LabProfile::builtin(),
            &launch,
            stage.path(),
        )
        .unwrap();
        let copy = home.join(".local/share/opencode/opencode.db");
        assert_eq!(
            fs::read_to_string(&copy).unwrap(),
            "credentials-only snapshot"
        );
        let mode = fs::symlink_metadata(&copy).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o600, "a login copy is owner-only");
        // The copy is the agent's own: a new snapshot does not overwrite it.
        fs::write(&staged, "a newer snapshot").unwrap();
        prepare(
            homes.path(),
            h.as_ref(),
            &LabProfile::builtin(),
            &launch,
            stage.path(),
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&copy).unwrap(),
            "credentials-only snapshot"
        );
        // A missing staged source is an error, not a silent login-less home.
        fs::remove_file(&staged).unwrap();
        let fresh = Launch {
            agent: "coder-2".into(),
            home: homes.path().join("coder-2"),
            ..launch
        };
        assert!(
            prepare(
                homes.path(),
                h.as_ref(),
                &LabProfile::builtin(),
                &fresh,
                stage.path()
            )
            .is_err()
        );
    }

    #[test]
    fn prepare_relinks_login_on_every_start() {
        let homes = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir().unwrap();
        let h = df_harness::adapter(HarnessId::ClaudeCode);
        let launch = Launch {
            role: df_harness::Role::Coder,
            agent: "coder-1".into(),
            program: "/opt/df/harness/claude/claude".into(),
            model: "sonnet".into(),
            effort: None,
            home: homes.path().join("coder-1"),
            cwd: "/lab".into(),
            system_prompt: "x".into(),
            max_turns: None,
        };
        let run = || {
            prepare(
                homes.path(),
                h.as_ref(),
                &LabProfile::builtin(),
                &launch,
                stage.path(),
            )
            .unwrap()
        };
        let home = run();
        let lf = h.login_files().into_iter().find(|l| !l.copy).unwrap();
        let link = home.join(&lf.home_rel);
        let target = stage.path().join(&lf.user_rel);
        assert_eq!(fs::read_link(&link).unwrap(), target);
        // A token refresh in the agent: a new file renamed over the link.
        let tmp = link.with_extension("refresh.tmp");
        fs::write(&tmp, r#"{"fake":"refreshed-token"}"#).unwrap();
        fs::rename(&tmp, &link).unwrap();
        assert!(
            !fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        // The next start restores the link into the stage.
        run();
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_link(&link).unwrap(), target);
    }
}
