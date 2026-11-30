//! `dark-factory doctor`: checks the host before long sessions and names each failed check.

use df_core::paths::StatePaths;
use df_core::roles::{Role, RolesConfig};
use df_harness::Availability;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

fn check(name: &str, r: Result<String, String>) -> Check {
    match r {
        Ok(detail) => Check {
            name: name.into(),
            ok: true,
            detail,
        },
        Err(detail) => Check {
            name: name.into(),
            ok: false,
            detail,
        },
    }
}

/// The inputs doctor looks at, so each failing check can be tested.
pub struct Env {
    pub roles: Result<RolesConfig, String>,
    pub harnesses: std::collections::BTreeMap<df_core::roles::HarnessId, Availability>,
    pub userns: Result<(), String>,
    pub free_bytes: u64,
    pub min_free_gib: u64,
    pub orphans: Vec<i32>,
    pub gh_scopes: Option<Result<(), String>>,
}

impl Env {
    pub fn probe(state: &StatePaths, lab: &str) -> Env {
        let settings = df_core::settings::LabSettings::load(&state.lab_toml()).unwrap_or_default();
        let recorded = df_sandbox::recovery::InitState::load(&state.lab(lab).init_state())
            .ok()
            .flatten()
            .filter(|s| s.is_alive())
            .map(|s| s.init_pid);
        Env {
            roles: RolesConfig::load(&state.roles_toml()).map_err(|e| e.to_string()),
            harnesses: crate::host::harness::all(),
            userns: userns(),
            free_bytes: df_core::fsutil::free_bytes(&state.root)
                .or_else(|_| df_core::fsutil::free_bytes(std::path::Path::new("/")))
                .unwrap_or(0),
            min_free_gib: settings.limits.min_free_gib,
            orphans: df_sandbox::recovery::orphan_inits(lab, recorded),
            gh_scopes: gh_scopes(),
        }
    }
}

fn userns() -> Result<(), String> {
    if let Ok(v) = std::fs::read_to_string("/proc/sys/kernel/unprivileged_userns_clone")
        && v.trim() == "0"
    {
        return Err(
            "unprivileged user namespaces are disabled (kernel.unprivileged_userns_clone = 0)"
                .into(),
        );
    }
    let max = std::fs::read_to_string("/proc/sys/user/max_user_namespaces").unwrap_or_default();
    if max.trim() == "0" {
        return Err("user namespaces are disabled (user.max_user_namespaces = 0)".into());
    }
    let ok = std::process::Command::new("unshare")
        .args(["-Ur", "true"])
        .status()
        .map(|s| s.success())
        .unwrap_or(true);
    if ok {
        Ok(())
    } else {
        Err("creating a user namespace failed (unshare -Ur true)".into())
    }
}

/// The broker's GitHub token must have the `repo` and `workflow` scopes.
fn gh_scopes() -> Option<Result<(), String>> {
    let out = std::process::Command::new("gh")
        .args(["auth", "status"])
        .output()
        .ok()?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success() {
        return Some(Err("gh is not logged in; run `gh auth login` (the broker needs it for pushes and pull requests)".into()));
    }
    let missing: Vec<&str> = ["repo", "workflow"]
        .into_iter()
        .filter(|s| !text.contains(&format!("'{s}'")))
        .collect();
    Some(if missing.is_empty() || !text.contains("Token scopes") {
        Ok(())
    } else {
        Err(format!(
            "the GitHub token lacks scopes: {}; run `gh auth refresh -s {}`",
            missing.join(", "),
            missing.join(",")
        ))
    })
}

pub fn run(env: &Env) -> Vec<Check> {
    let mut checks = Vec::new();
    match &env.roles {
        Err(e) => checks.push(check("roles.toml", Err(e.clone()))),
        Ok(roles) => {
            checks.push(check("roles.toml", Ok("valid".into())));
            for h in roles.harnesses_in_use() {
                let users: Vec<String> = Role::ALL
                    .iter()
                    .filter(|r| roles.get(**r).harness == h)
                    .map(|r| r.to_string())
                    .collect();
                let a = env
                    .harnesses
                    .get(&h)
                    .cloned()
                    .unwrap_or(Availability::NotInstalled {
                        reason: "unknown".into(),
                    });
                let r = match &a {
                    Availability::Available { binary } => Ok(format!(
                        "native install {} (used by {})",
                        binary.display(),
                        users.join(", ")
                    )),
                    other => Err(crate::host::harness::refusal(
                        users
                            .first()
                            .map(|u| u.parse().unwrap())
                            .unwrap_or(Role::Orchestrator),
                        h,
                        other,
                    )),
                };
                checks.push(check(&format!("harness {h}"), r));
            }
        }
    }
    checks.push(check(
        "user namespaces",
        env.userns.clone().map(|_| "enabled".into()),
    ));
    let gib = env.free_bytes as f64 / 1073741824.0;
    checks.push(check(
        "state disk",
        if env.free_bytes >= env.min_free_gib * 1073741824 {
            Ok(format!("{gib:.1} GiB free"))
        } else {
            Err(format!(
                "only {gib:.1} GiB free; at least {} GiB is needed",
                env.min_free_gib
            ))
        },
    ));
    checks.push(check(
        "orphan df-init",
        if env.orphans.is_empty() {
            Ok("none".into())
        } else {
            Err(format!(
                "orphan df-init processes for this lab: {:?}; stop them with `kill {}`",
                env.orphans,
                env.orphans
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(" ")
            ))
        },
    ));
    if let Some(r) = &env.gh_scopes {
        checks.push(check(
            "github token",
            r.clone().map(|_| "logged in with the needed scopes".into()),
        ));
    }
    checks
}

#[cfg(test)]
mod tests {
    use super::*;
    use df_core::roles::HarnessId;

    fn healthy() -> Env {
        Env {
            roles: Ok(RolesConfig::default()),
            harnesses: [(
                HarnessId::ClaudeCode,
                Availability::Available {
                    binary: "/home/u/.local/bin/claude".into(),
                },
            )]
            .into(),
            userns: Ok(()),
            free_bytes: 50 * 1073741824,
            min_free_gib: 5,
            orphans: vec![],
            gh_scopes: Some(Ok(())),
        }
    }

    fn failed(env: &Env) -> Vec<Check> {
        run(env).into_iter().filter(|c| !c.ok).collect()
    }

    #[test]
    fn doctor_passes_a_healthy_host() {
        assert!(failed(&healthy()).is_empty(), "{:?}", run(&healthy()));
    }

    #[test]
    fn doctor_names_each_failed_check() {
        let mut e = healthy();
        e.harnesses.insert(
            HarnessId::ClaudeCode,
            Availability::NotInstalled {
                reason: "claude not found".into(),
            },
        );
        let f = failed(&e);
        assert_eq!(f.len(), 1);
        assert!(
            f[0].name == "harness claude-code" && f[0].detail.contains("which is not installed"),
            "{f:?}"
        );

        let mut e = healthy();
        e.harnesses.insert(
            HarnessId::ClaudeCode,
            Availability::NotLoggedIn {
                binary: "/x".into(),
                reason: "no login".into(),
            },
        );
        assert!(failed(&e)[0].detail.contains("not logged in"));

        let mut e = healthy();
        e.userns = Err("user namespaces are disabled".into());
        assert_eq!(failed(&e)[0].name, "user namespaces");

        let mut e = healthy();
        e.free_bytes = 2 * 1073741824;
        let f = failed(&e);
        assert!(
            f[0].name == "state disk" && f[0].detail.contains("at least 5 GiB"),
            "{f:?}"
        );

        let mut e = healthy();
        e.orphans = vec![4242];
        assert!(failed(&e)[0].detail.contains("4242"));

        let mut e = healthy();
        e.roles = Err("roles.toml is not valid: unknown field".into());
        assert_eq!(failed(&e)[0].name, "roles.toml");

        let mut e = healthy();
        e.gh_scopes = Some(Err("the GitHub token lacks scopes: workflow".into()));
        assert_eq!(failed(&e)[0].name, "github token");
    }
}
