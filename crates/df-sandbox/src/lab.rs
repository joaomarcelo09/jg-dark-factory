//! The lab's durable world: created once, kept across everything, removed only by `lab destroy`.

use std::fs;
use std::io;

use df_core::paths::LabPaths;

use crate::recovery;

/// Creates the lab's durable directories (idempotent).
pub fn create(paths: &LabPaths) -> io::Result<()> {
    for d in paths.durable_dirs() {
        fs::create_dir_all(&d)?;
    }
    fs::create_dir_all(paths.run())?;
    fs::create_dir_all(paths.inner_run())?;
    if !paths.lab_json().exists() {
        let lab = df_core::model::Lab {
            name: paths.name.clone(),
            created: chrono::Utc::now().to_rfc3339(),
        };
        df_core::fsutil::write_json_atomic(&paths.lab_json(), &lab, 0o644)?;
    }
    Ok(())
}

pub fn exists(paths: &LabPaths) -> bool {
    paths.lab_json().exists()
}

#[derive(Debug, thiserror::Error)]
pub enum DestroyError {
    #[error("destroy needs confirmation: retype the lab name \"{0}\"")]
    NotConfirmed(String),
    #[error("lab {lab} is running (init pid {pid}); stop it first")]
    Running { lab: String, pid: i32 },
    #[error(transparent)]
    State(#[from] recovery::RecoveryError),
    #[error("cannot remove {path}: {source}")]
    Io { path: String, source: io::Error },
}

/// Deletes the whole lab. `confirmation` must equal the lab's name. Refuses while running.
pub fn destroy(paths: &LabPaths, confirmation: &str) -> Result<(), DestroyError> {
    if confirmation != paths.name {
        return Err(DestroyError::NotConfirmed(paths.name.clone()));
    }
    if let Some(s) = recovery::InitState::load(&paths.init_state())?
        && s.is_alive()
    {
        return Err(DestroyError::Running {
            lab: paths.name.clone(),
            pid: s.init_pid,
        });
    }
    if paths.dir.exists() {
        // Read-only frozen specs need write permission on their directory only.
        fs::remove_dir_all(&paths.dir).map_err(|source| DestroyError::Io {
            path: paths.dir.display().to_string(),
            source,
        })?;
    }
    Ok(())
}
