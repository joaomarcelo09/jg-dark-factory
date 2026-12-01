//! Harness availability on the host, and what the container needs from each harness.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use df_core::roles::{HarnessId, Role, RolesConfig};
use df_harness::{Availability, Model, RealRunner, adapter, resolve::resolve_binary};
use df_sandbox::config::Bind;

pub fn user_home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/".into())
}

/// Detects a harness: native binary (never a wrapper) and a subscription login.
pub fn availability(h: HarnessId) -> Availability {
    let a = adapter(h);
    let home = user_home();
    let path = std::env::var("PATH").unwrap_or_default();
    match resolve_binary(a.as_ref(), &home, &path) {
        Err(e) => Availability::NotInstalled {
            reason: e.to_string(),
        },
        Ok(binary) => match a.check_login(&home) {
            Ok(()) => Availability::Available { binary },
            Err(reason) => Availability::NotLoggedIn { binary, reason },
        },
    }
}

pub fn all() -> BTreeMap<HarnessId, Availability> {
    HarnessId::ALL
        .into_iter()
        .map(|h| (h, availability(h)))
        .collect()
}

/// The refusal for a role whose harness cannot run.
pub fn refusal(role: Role, h: HarnessId, a: &Availability) -> String {
    format!(
        "{role} is set to {h}, which is {}; install or log in, or pick another harness in Settings{}",
        a.word(),
        a.reason().map(|r| format!(" ({r})")).unwrap_or_default()
    )
}

/// Every role whose harness is unavailable, with the refusal message.
pub fn check_roles(roles: &RolesConfig, avail: &BTreeMap<HarnessId, Availability>) -> Vec<String> {
    Role::ALL
        .into_iter()
        .filter_map(|r| {
            let h = roles.get(r).harness;
            let a = avail.get(&h)?;
            (!a.is_available()).then(|| refusal(r, h, a))
        })
        .collect()
}

/// Binds for every available harness: its native binary, and its login folder
/// `<stage_root>/<harness>` read-only at `/opt/df/login/<harness>`. A folder, not single files: a
/// file renamed into the stage shows inside at once. The folder holds copies of the login files
/// (see `login_sync`) and the files the adapter derives (see `Harness::stage_login`) — a
/// credentials-only snapshot, never the user's whole store.
pub fn container_binds(
    avail: &BTreeMap<HarnessId, Availability>,
    stage_root: &Path,
) -> Result<Vec<Bind>, String> {
    let home = user_home();
    // Fresh copies of the login files at every container start; the folders are what is mounted.
    super::login_sync::populate(avail, &home, stage_root)?;
    let mut binds = Vec::new();
    for (h, a) in avail {
        let Availability::Available { binary } = a else {
            continue;
        };
        let ad = adapter(*h);
        binds.push(Bind::ro(
            binary,
            Path::new(df_core::paths::inside::HARNESS_BIN)
                .join(h.as_str())
                .join(ad.binary_name()),
        ));
        // The derived snapshot is written into the same stage folder, so the one folder bind
        // below carries it too.
        ad.stage_login(&home, &stage_root.join(h.as_str()))?;
        binds.push(Bind::ro(
            stage_root.join(h.as_str()),
            Path::new("/opt/df/login").join(h.as_str()),
        ));
    }
    Ok(binds)
}

/// The model cache: `<state>/cache/models/<harness>.json`.
pub fn models(h: HarnessId, cache_dir: &Path, refresh: bool) -> Result<Vec<Model>, String> {
    let file = cache_dir.join(format!("{}.json", h.as_str()));
    if !refresh
        && let Some(m) = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice::<Vec<Model>>(&b).ok())
    {
        return Ok(m);
    }
    let binary = match availability(h) {
        Availability::Available { binary } | Availability::NotLoggedIn { binary, .. } => binary,
        Availability::NotInstalled { reason } => return Err(reason),
    };
    let list = adapter(h).list_models(&binary, &user_home(), &RealRunner)?;
    let _ = df_core::fsutil::write_json_atomic(&file, &list, 0o644);
    Ok(list)
}
