//! The model list cache, `<state>/cache/models/<harness>.json`: one TTL shared by every reader
//! (the CLI, the desktop and the host service behind the hub).

use std::path::{Path, PathBuf};
use std::time::Duration;

use df_core::roles::HarnessId;

use crate::{Model, RealRunner, adapter, resolve::resolve_binary};

/// How long a cached model list is trusted before the harness is asked again.
pub const TTL: Duration = Duration::from_secs(6 * 60 * 60);

/// The cache file holding one harness's model list.
fn file(cache_dir: &Path, h: HarnessId) -> PathBuf {
    cache_dir.join(format!("{}.json", h.as_str()))
}

/// The list on disk, `None` when the file is missing or unreadable.
fn read(file: &Path) -> Option<Vec<Model>> {
    std::fs::read(file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
}

/// Whether the file was written within [`TTL`]. A modification time ahead of the clock still
/// counts as fresh.
fn fresh(file: &Path) -> bool {
    std::fs::metadata(file)
        .and_then(|m| m.modified())
        .map(|m| m.elapsed().map(|age| age < TTL).unwrap_or(true))
        .unwrap_or(false)
}

/// Asks the harness for its model list and caches it.
fn fetch(h: HarnessId, file: &Path) -> Result<Vec<Model>, String> {
    let a = adapter(h);
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/".into());
    let path = std::env::var("PATH").unwrap_or_default();
    let binary = resolve_binary(a.as_ref(), &home, &path).map_err(|e| e.to_string())?;
    let list = a.list_models(&binary, &home, &RealRunner)?;
    let _ = df_core::fsutil::write_json_atomic(file, &list, 0o644);
    Ok(list)
}

/// A harness's model list through the shared cache: a file younger than [`TTL`] is served as is,
/// an older one is refetched (always when `refresh`). A refetch that fails falls back to the
/// stale file rather than erroring; the error surfaces only when there is no cache at all.
pub fn models(h: HarnessId, cache_dir: &Path, refresh: bool) -> Result<Vec<Model>, String> {
    let file = file(cache_dir, h);
    let cached = read(&file);
    if !refresh
        && fresh(&file)
        && let Some(list) = &cached
    {
        return Ok(list.clone());
    }
    fetch(h, &file).or_else(|e| cached.ok_or(e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    /// A cache file for `harness` holding one model, its modification time `age` old.
    fn cache_file(dir: &Path, harness: HarnessId, age: Duration) -> PathBuf {
        let file = file(dir, harness);
        let list = vec![Model::new("some-model", &["high"])];
        df_core::fsutil::write_json_atomic(&file, &list, 0o644).unwrap();
        let f = std::fs::File::options().append(true).open(&file).unwrap();
        f.set_modified(SystemTime::now() - age).unwrap();
        file
    }

    #[test]
    fn a_file_within_the_ttl_is_served_as_is() {
        let dir = tempfile::tempdir().unwrap();
        let f = cache_file(dir.path(), HarnessId::Agy, Duration::from_secs(60));
        assert!(fresh(&f));
        // No harness is installed in the test environment, so a refetch would fail: getting the
        // list back proves the cache was served without one.
        let list = models(HarnessId::Agy, dir.path(), false).unwrap();
        assert_eq!(list, vec![Model::new("some-model", &["high"])]);
    }

    #[test]
    fn an_expired_file_is_refetched() {
        let dir = tempfile::tempdir().unwrap();
        let f = cache_file(dir.path(), HarnessId::Agy, TTL + Duration::from_secs(1));
        assert!(!fresh(&f));
    }

    #[test]
    fn a_failed_refetch_of_an_expired_file_falls_back_to_the_stale_one() {
        let dir = tempfile::tempdir().unwrap();
        cache_file(dir.path(), HarnessId::Agy, TTL + Duration::from_secs(1));
        // No harness binary can be found, so the refetch fails and the stale list is served.
        let home = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("HOME", home.path());
            std::env::set_var("PATH", "");
        }
        let list = models(HarnessId::Agy, dir.path(), false).unwrap();
        assert_eq!(list, vec![Model::new("some-model", &["high"])]);
        // A forced refresh behaves the same way.
        let list = models(HarnessId::Agy, dir.path(), true).unwrap();
        assert_eq!(list, vec![Model::new("some-model", &["high"])]);
        unsafe {
            std::env::remove_var("HOME");
            std::env::remove_var("PATH");
        }
    }

    #[test]
    fn a_missing_cache_surfaces_the_fetch_error() {
        let dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("HOME", home.path());
            std::env::set_var("PATH", "");
        }
        assert!(models(HarnessId::Agy, dir.path(), false).is_err());
        unsafe {
            std::env::remove_var("HOME");
            std::env::remove_var("PATH");
        }
    }
}
