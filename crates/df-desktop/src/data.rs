//! What the desktop reads and writes: status, the conversation, the board, memory, settings and
//! the full reason behind the last error. Everything goes through the host service's files and
//! sockets; the desktop never touches the container.

use std::collections::BTreeMap;
use std::path::PathBuf;

use df_core::paths::{LabPaths, StatePaths};
use df_core::roles::{HarnessId, Role, RoleSetting, RolesConfig};
use df_core::status::LabStatus;
use df_harness::{Availability, Model};

#[derive(Debug, Clone)]
pub struct Lab {
    pub state: StatePaths,
    pub paths: LabPaths,
}

impl Lab {
    pub fn discover() -> Lab {
        let state = StatePaths::new(df_core::paths::state_dir(None));
        let name = std::env::var("DF_LAB").unwrap_or_else(|_| "main".into());
        let paths = state.lab(&name);
        Lab { state, paths }
    }

    pub fn status(&self) -> LabStatus {
        LabStatus::load(&self.paths.status())
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    pub fn conversation(&self) -> Vec<df_hub::mail::Message> {
        df_hub::mail::Mail::new(&self.paths.dir).conversation()
    }

    pub fn send(&self, text: &str) -> Result<(), String> {
        df_hub::mail::Mail::new(&self.paths.dir)
            .send("user", "orchestrator", text, df_hub::mail::Kind::Chat, None)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub fn board(&self) -> df_core::model::Board {
        df_core::model::Board::load(&self.paths.board()).unwrap_or_default()
    }

    pub fn roles(&self) -> RolesConfig {
        RolesConfig::load(&self.state.roles_toml()).unwrap_or_default()
    }

    pub fn appearance(&self) -> df_core::settings::Appearance {
        df_core::settings::Appearance::load(&self.state.desktop_toml())
    }

    pub fn memory(&self, query: &str) -> Result<Vec<df_memory::Entry>, String> {
        let m = df_memory::Memory::open(&self.paths.memory_db()).map_err(|e| e.to_string())?;
        let user = df_memory::Caller::user();
        if query.trim().is_empty() {
            m.list(&user, 200)
        } else {
            m.search(&user, query, 50, true)
        }
        .map_err(|e| e.to_string())
    }

    pub fn memory_edit(&self, id: i64, title: &str, body: &str) -> Result<(), String> {
        let m = df_memory::Memory::open(&self.paths.memory_db()).map_err(|e| e.to_string())?;
        m.edit(&df_memory::Caller::user(), id, title, body)
            .map_err(|e| e.to_string())
    }

    pub fn memory_forget(&self, id: i64) -> Result<(), String> {
        let m = df_memory::Memory::open(&self.paths.memory_db()).map_err(|e| e.to_string())?;
        m.forget(&df_memory::Caller::user(), id)
            .map_err(|e| e.to_string())
    }

    /// The `dark-factory` binary next to the desktop (or on PATH).
    pub fn cli() -> PathBuf {
        let here = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("dark-factory")));
        here.filter(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from("dark-factory"))
    }

    /// Start and Stop drive the same service as the CLI (systemd when installed).
    pub fn lifecycle(&self, verb: &str) -> Result<String, String> {
        let out = std::process::Command::new(Self::cli())
            .args([
                "--state-dir",
                &self.state.root.display().to_string(),
                "--lab",
                &self.paths.name,
                "lab",
                verb,
            ])
            .output()
            .map_err(|e| format!("cannot run dark-factory: {e}"))?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if out.status.success() {
            Ok(text)
        } else {
            Err(text.trim().to_string())
        }
    }
}

/// The last error with its full reason: status.json holds only the fixed sentence; the
/// sanitized reason is in the owner-only supervisor log.
pub fn last_error_detail(paths: &LabPaths, status: &LabStatus) -> Option<String> {
    let log = std::fs::read_to_string(paths.supervisor_log()).unwrap_or_default();
    let line = status
        .last_turn_error
        .as_deref()
        .or(status.last_error.as_deref())?;
    let reason = log
        .lines()
        .rev()
        .find(|l| l.contains(line))
        .map(|l| l.split_once(' ').map_or(l, |(_, rest)| rest).to_string());
    Some(reason.unwrap_or_else(|| line.to_string()))
}

/// The Settings model: per role, only installed and logged-in harnesses are selectable, then a
/// model from that harness's live list, then an effort that model supports.
#[derive(Debug, Clone, Default)]
pub struct SettingsModel {
    pub roles: RolesConfig,
    pub availability: BTreeMap<HarnessId, Availability>,
    pub models: BTreeMap<HarnessId, Vec<Model>>,
}

impl SettingsModel {
    pub fn selectable_harnesses(&self) -> Vec<HarnessId> {
        HarnessId::ALL
            .into_iter()
            .filter(|h| {
                self.availability
                    .get(h)
                    .is_some_and(Availability::is_available)
            })
            .collect()
    }

    pub fn models_for(&self, h: HarnessId) -> Vec<String> {
        self.models
            .get(&h)
            .map(|m| m.iter().map(|m| m.id.clone()).collect())
            .unwrap_or_default()
    }

    pub fn efforts_for(&self, h: HarnessId, model: &str) -> Vec<String> {
        self.models
            .get(&h)
            .and_then(|ms| ms.iter().find(|m| m.id == model))
            .map(|m| m.efforts.clone())
            .unwrap_or_default()
    }

    /// Picks a harness for a role: refused if not selectable; the model falls back to the
    /// harness's first model, the effort to none, so no unrunnable option is ever saved.
    pub fn set_harness(&mut self, role: Role, h: HarnessId) -> Result<(), String> {
        if !self.selectable_harnesses().contains(&h) {
            let a = self
                .availability
                .get(&h)
                .cloned()
                .unwrap_or(Availability::NotInstalled {
                    reason: "unknown".into(),
                });
            return Err(format!("{role} cannot use {h}: it is {}", a.word()));
        }
        let model = self.models_for(h).into_iter().next().unwrap_or_default();
        self.roles.set(
            role,
            RoleSetting {
                harness: h,
                model,
                effort: None,
            },
        );
        Ok(())
    }

    pub fn set_model(&mut self, role: Role, model: &str) -> Result<(), String> {
        let mut s = self.roles.get(role);
        if !self.models_for(s.harness).iter().any(|m| m == model) {
            return Err(format!(
                "{model} is not offered by {} on your plan",
                s.harness
            ));
        }
        s.model = model.into();
        if s.effort
            .as_ref()
            .is_some_and(|e| !self.efforts_for(s.harness, model).contains(e))
        {
            s.effort = None;
        }
        self.roles.set(role, s);
        Ok(())
    }

    pub fn set_effort(&mut self, role: Role, effort: Option<&str>) -> Result<(), String> {
        let mut s = self.roles.get(role);
        if let Some(e) = effort
            && !self.efforts_for(s.harness, &s.model).iter().any(|x| x == e)
        {
            return Err(format!("{} does not support effort {e}", s.model));
        }
        s.effort = effort.map(str::to_string);
        self.roles.set(role, s);
        Ok(())
    }

    /// Whether the role's saved model is still offered by its harness. `true` without a loaded
    /// list, so a model is never flagged without evidence that it is gone.
    pub fn model_offered(&self, role: Role) -> bool {
        let s = self.roles.get(role);
        match self.models.get(&s.harness) {
            None => true,
            Some(ms) => ms.is_empty() || ms.iter().any(|m| m.id == s.model),
        }
    }
}

/// Notification policy for the desktop's own use (shared with the host service).
pub trait NotifyPolicy {
    fn should_notify(&self, kind: df_hub::mail::Kind) -> bool;
}

impl NotifyPolicy for df_core::settings::Appearance {
    fn should_notify(&self, kind: df_hub::mail::Kind) -> bool {
        self.should_notify_kind(kind == df_hub::mail::Kind::Question)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Settings model whose one role uses `harness`, with the harness offering `models`.
    fn settings(harness: HarnessId, model: &str, models: Vec<Model>) -> SettingsModel {
        let mut roles = RolesConfig::default();
        roles.set(Role::Orchestrator, RoleSetting::new(harness, model, None));
        SettingsModel {
            roles,
            models: [(harness, models)].into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_model_the_harness_still_offers_is_not_flagged() {
        let s = settings(
            HarnessId::Agy,
            "gemini-3.8-flash",
            vec![Model::new("gemini-3.8-flash", &["medium", "high"])],
        );
        assert!(s.model_offered(Role::Orchestrator));
    }

    #[test]
    fn a_model_the_harness_no_longer_offers_is_flagged() {
        let s = settings(
            HarnessId::Agy,
            "gemini-3.8-flash",
            vec![Model::new("gemini-4.0-pro", &["high"])],
        );
        assert!(!s.model_offered(Role::Orchestrator));
    }

    #[test]
    fn without_a_loaded_list_nothing_is_flagged() {
        let s = settings(HarnessId::Agy, "gemini-3.8-flash", Vec::new());
        let mut none = s.clone();
        none.models.clear();
        assert!(none.model_offered(Role::Orchestrator));
        // An empty list is no evidence either: the harness may report no models at all.
        assert!(s.model_offered(Role::Orchestrator));
    }
}
