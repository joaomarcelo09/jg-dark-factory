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

const CLAUDE_CRED: &str = ".claude/.credentials.json";

/// `claudeAiOauth.expiresAt` of a Claude credentials document, if present.
fn expires_at(doc: &serde_json::Value) -> Option<i64> {
    let v = doc.get("claudeAiOauth")?.get("expiresAt")?;
    v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))
}

/// Reads and parses a credentials file. Tokens are never logged.
fn read_doc(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

impl LoginSync {
    /// One full tick: the host-to-lab half, then the lab-to-host half. `audit` receives the
    /// `login_synced` payload of every sync (harness and direction only).
    pub fn tick_all(
        &mut self,
        avail: &BTreeMap<HarnessId, Availability>,
        home: &Path,
        stage_root: &Path,
        homes_dir: &Path,
        audit: &mut dyn FnMut(serde_json::Value),
    ) {
        for h in self.tick(avail, home, stage_root) {
            audit(serde_json::json!({"harness": h.as_str(), "direction": "host_to_lab"}));
        }
        if matches!(
            avail.get(&HarnessId::ClaudeCode),
            Some(Availability::Available { .. })
        ) && self.claude_lab_to_host(home, stage_root, homes_dir)
        {
            audit(serde_json::json!({
                "harness": HarnessId::ClaudeCode.as_str(),
                "direction": "lab_to_host",
            }));
        }
    }

    /// Carries the freshest Claude token (latest `expiresAt`) to the host file and the stage,
    /// and re-links the winning agent home. Returns true when anything was changed.
    fn claude_lab_to_host(&mut self, home: &Path, stage_root: &Path, homes_dir: &Path) -> bool {
        let id = HarnessId::ClaudeCode;
        let host_path = home.join(CLAUDE_CRED);
        let stage_path = stage_root.join(id.as_str()).join(CLAUDE_CRED);
        let host_raw = std::fs::read(&host_path).ok();
        let host_doc: Option<serde_json::Value> = match &host_raw {
            Some(raw) => match serde_json::from_slice(raw) {
                Ok(d) => Some(d),
                Err(_) => return false, // never overwrite a host file we cannot read
            },
            None => None,
        };

        // Candidates: host, stage, then plain-file agent homes. Strictly later wins.
        let mut best: Option<(i64, serde_json::Value, Option<PathBuf>)> = None;
        let mut consider = |doc: Option<serde_json::Value>, agent: Option<PathBuf>| {
            if let Some(doc) = doc
                && let Some(exp) = expires_at(&doc)
                && best.as_ref().is_none_or(|(b, _, _)| exp > *b)
            {
                best = Some((exp, doc, agent));
            }
        };
        consider(host_doc.clone(), None);
        consider(read_doc(&stage_path), None);
        let mut agents = Vec::new();
        if let Ok(rd) = std::fs::read_dir(homes_dir) {
            for e in rd.flatten() {
                let f = e.path().join(CLAUDE_CRED);
                let plain = std::fs::symlink_metadata(&f).is_ok_and(|m| m.file_type().is_file());
                if plain {
                    agents.push(f);
                }
            }
        }
        agents.sort();
        for f in agents {
            consider(read_doc(&f), Some(f));
        }
        let Some((_, win_doc, win_agent)) = best else {
            return false;
        };
        let Some(oauth) = win_doc.get("claudeAiOauth").cloned() else {
            return false;
        };

        let mut changed = false;
        // The new host document: the host's own keys, with only claudeAiOauth replaced.
        let host_bytes = if host_doc.as_ref().and_then(expires_at) == expires_at(&win_doc)
            && host_doc.as_ref().and_then(|d| d.get("claudeAiOauth")) == Some(&oauth)
        {
            host_raw.clone().unwrap_or_default()
        } else {
            let mut doc = host_doc.unwrap_or_else(|| serde_json::json!({}));
            let Some(obj) = doc.as_object_mut() else {
                return false;
            };
            obj.insert("claudeAiOauth".into(), oauth);
            let Ok(bytes) = serde_json::to_vec_pretty(&doc) else {
                return false;
            };
            if df_core::fsutil::write_atomic(&host_path, &bytes, 0o600).is_err() {
                return false;
            }
            changed = true;
            bytes
        };
        // The stage mirrors the host file.
        if std::fs::read(&stage_path).ok().as_deref() != Some(host_bytes.as_slice()) {
            if df_core::fsutil::write_atomic(&stage_path, &host_bytes, 0o600).is_err() {
                return changed;
            }
            changed = true;
        }
        // Our own host write must not look like a host refresh on the next tick.
        if changed
            && let Some(m) = std::fs::metadata(&host_path)
                .ok()
                .and_then(|m| m.modified().ok())
        {
            self.seen.insert((id, PathBuf::from(CLAUDE_CRED)), m);
        }
        // The token is safe in host and stage: link the winning agent home back to the stage.
        if let Some(f) = win_agent {
            let target = df_sandbox::home::login_stage(adapter(id).as_ref()).join(CLAUDE_CRED);
            if std::fs::remove_file(&f).is_ok() && std::os::unix::fs::symlink(&target, &f).is_ok() {
                changed = true;
            }
        }
        changed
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

    fn doc(token: &str, exp: i64) -> String {
        format!(
            r#"{{"claudeAiOauth":{{"accessToken":"{token}","expiresAt":{exp}}},"other":{{"k":1}}}}"#
        )
    }

    fn write(p: &Path, s: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }

    #[test]
    fn login_sync_lab_refresh_wins() {
        let home = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir().unwrap();
        let homes = tempfile::tempdir().unwrap();
        let host = home.path().join(CLAUDE_CRED);
        write(&host, &doc("fake-host-old", 1000));
        populate(&avail(), home.path(), stage.path()).unwrap();
        let agent = homes.path().join("coder/").join(CLAUDE_CRED);
        write(&agent, &doc("fake-agent-new", 2000));
        let mut sync = LoginSync::new();
        let mut audits = Vec::new();
        sync.tick_all(
            &avail(),
            home.path(),
            stage.path(),
            homes.path(),
            &mut |v| audits.push(v),
        );

        let h: serde_json::Value = serde_json::from_slice(&std::fs::read(&host).unwrap()).unwrap();
        assert_eq!(h["claudeAiOauth"]["expiresAt"], 2000);
        assert_eq!(h["claudeAiOauth"]["accessToken"], "fake-agent-new");
        assert_eq!(h["other"]["k"], 1);
        assert_eq!(std::fs::metadata(&host).unwrap().mode() & 0o777, 0o600);
        let staged = stage.path().join("claude-code").join(CLAUDE_CRED);
        assert_eq!(
            std::fs::read(&staged).unwrap(),
            std::fs::read(&host).unwrap()
        );
        assert_eq!(std::fs::metadata(&staged).unwrap().mode() & 0o777, 0o600);
        assert!(
            std::fs::symlink_metadata(&agent)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read_link(&agent).unwrap(),
            PathBuf::from("/opt/df/login/claude-code/.claude/.credentials.json")
        );
        assert_eq!(
            audits,
            vec![serde_json::json!({"harness": "claude-code", "direction": "lab_to_host"})]
        );
        // Nothing left to do: no further sync in either direction.
        sync.tick_all(
            &avail(),
            home.path(),
            stage.path(),
            homes.path(),
            &mut |v| audits.push(v),
        );
        assert_eq!(audits.len(), 1);
    }

    #[test]
    fn login_sync_audit_has_no_tokens() {
        let home = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir().unwrap();
        let homes = tempfile::tempdir().unwrap();
        let lab = tempfile::tempdir().unwrap();
        let host = home.path().join(CLAUDE_CRED);
        write(&host, &doc("fake-secret-host", 1000));
        populate(&avail(), home.path(), stage.path()).unwrap();
        let log = df_core::audit::AuditLog::new(lab.path().join("audit.jsonl"));
        let mut sync = LoginSync::new();
        let mut emit = |v: serde_json::Value| {
            log.append("host", "login_synced", v).unwrap();
        };
        sync.tick_all(&avail(), home.path(), stage.path(), homes.path(), &mut emit);
        // Host-to-lab: the host CLI refreshes.
        write(&host, &doc("fake-secret-host2", 1500));
        std::fs::File::options()
            .write(true)
            .open(&host)
            .unwrap()
            .set_modified(SystemTime::now() + std::time::Duration::from_secs(5))
            .unwrap();
        sync.tick_all(&avail(), home.path(), stage.path(), homes.path(), &mut emit);
        // Lab-to-host: an agent refreshes.
        write(
            &homes.path().join("a/").join(CLAUDE_CRED),
            &doc("fake-secret-agent", 3000),
        );
        sync.tick_all(&avail(), home.path(), stage.path(), homes.path(), &mut emit);

        let raw = std::fs::read_to_string(lab.path().join("audit.jsonl")).unwrap();
        for t in ["fake-secret-host", "fake-secret-host2", "fake-secret-agent"] {
            assert!(!raw.contains(t), "token leaked into audit");
        }
        let mut dirs = Vec::new();
        for line in raw.lines() {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            if v["action"] != "login_synced" {
                continue;
            }
            let d = v["detail"].as_object().expect("detail object");
            let mut keys: Vec<_> = d.keys().cloned().collect();
            keys.sort();
            assert_eq!(keys, ["direction", "harness"]);
            assert_eq!(d["harness"], "claude-code");
            dirs.push(d["direction"].as_str().unwrap().to_string());
        }
        assert!(dirs.contains(&"host_to_lab".to_string()));
        assert!(dirs.contains(&"lab_to_host".to_string()));
    }

    #[test]
    fn login_sync_lab_to_host_skips_unparseable_host_file() {
        let home = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir().unwrap();
        let homes = tempfile::tempdir().unwrap();
        let host = home.path().join(CLAUDE_CRED);
        let garbage = "{ not valid json, fake-garbage";
        write(&host, garbage);
        let agent = homes.path().join("coder/").join(CLAUDE_CRED);
        write(&agent, &doc("fake-agent-later", 5000));
        let mut sync = LoginSync::new();
        let mut audits = Vec::new();
        sync.tick_all(
            &avail(),
            home.path(),
            stage.path(),
            homes.path(),
            &mut |v| audits.push(v),
        );
        assert_eq!(std::fs::read_to_string(&host).unwrap(), garbage);
        assert!(
            !audits.iter().any(|a| a["direction"] == "lab_to_host"),
            "unexpected lab_to_host audit: {audits:?}"
        );
        // The agent's plain file is untouched too.
        assert!(
            std::fs::symlink_metadata(&agent)
                .unwrap()
                .file_type()
                .is_file()
        );
    }

    #[test]
    fn login_sync_no_host_to_lab_after_own_host_write() {
        let home = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir().unwrap();
        let homes = tempfile::tempdir().unwrap();
        let host = home.path().join(CLAUDE_CRED);
        write(&host, &doc("fake-host-old", 1000));
        populate(&avail(), home.path(), stage.path()).unwrap();
        write(
            &homes.path().join("coder/").join(CLAUDE_CRED),
            &doc("fake-agent-new", 2000),
        );
        let mut sync = LoginSync::new();
        let mut audits = Vec::new();
        sync.tick_all(
            &avail(),
            home.path(),
            stage.path(),
            homes.path(),
            &mut |v| audits.push(v),
        );
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0]["direction"], "lab_to_host");
        sync.tick_all(
            &avail(),
            home.path(),
            stage.path(),
            homes.path(),
            &mut |v| audits.push(v),
        );
        assert!(
            !audits.iter().any(|a| a["direction"] == "host_to_lab"),
            "spurious host_to_lab: {audits:?}"
        );
        assert_eq!(audits.len(), 1);
    }
}
