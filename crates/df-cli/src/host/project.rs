//! Spec intake, project queueing, and the daily summary.

use std::process::Command;

use chrono::{Local, Timelike, Utc};
use df_core::model::{Board, Project, ProjectState};
use df_core::paths::LabPaths;
use df_hub::mail::{Kind, Mail};
use df_memory::{Caller, Memory, NewEntry, Scope, Source};

/// Lints, freezes and queues a spec as a project; clones the repository (on the host, with the
/// host's credentials) into the lab; tells the Orchestrator.
pub fn add(
    lab: &LabPaths,
    name: &str,
    repo: &str,
    spec_path: &std::path::Path,
    clone_from: Option<&str>,
) -> Result<Project, String> {
    if !df_core::paths::valid_name(name) {
        return Err(format!(
            "invalid project name \"{name}\": use lowercase letters, digits, - and _"
        ));
    }
    if repo.split('/').count() != 2 || repo.contains("..") || repo.starts_with('-') {
        return Err(format!("invalid repository \"{repo}\": use owner/repo"));
    }
    let text = std::fs::read_to_string(spec_path)
        .map_err(|e| format!("cannot read {}: {e}", spec_path.display()))?;
    let frozen = df_core::spec::freeze(&text, &lab.specs()).map_err(|e| e.to_string())?;
    let mut board = Board::load(&lab.board()).map_err(|e| e.to_string())?;
    if board.get(name).is_some() {
        return Err(format!("project {name} is already on the board"));
    }
    let dir = lab.projects().join(name);
    std::fs::create_dir_all(dir.join("worktrees")).map_err(|e| e.to_string())?;
    let clone = dir.join("repo");
    if !clone.join(".git").exists() {
        let url = clone_from
            .map(str::to_string)
            .unwrap_or_else(|| format!("https://github.com/{repo}.git"));
        let out = Command::new("git")
            .args(["clone", "--quiet", &url])
            .arg(&clone)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git clone {url} failed: {}",
                df_core::redact::redact(String::from_utf8_lossy(&out.stderr).trim())
            ));
        }
        // The agents' clone has no credentials and no push URL: outward actions use the broker.
        let _ = Command::new("git")
            .args(["-C"])
            .arg(&clone)
            .args([
                "remote",
                "set-url",
                "--push",
                "origin",
                "df-broker://use-dark-factory-broker",
            ])
            .status();
    }
    let project = Project {
        name: name.into(),
        repo: repo.into(),
        spec_sha256: frozen.sha256.clone(),
        state: ProjectState::Queued,
        blocked_reason: None,
        coordinator: None,
        queued: Utc::now().to_rfc3339(),
        delivered: None,
        merged_prs: Vec::new(),
    };
    board.projects.push(project.clone());
    board.save(&lab.board()).map_err(|e| e.to_string())?;
    // Every frozen spec goes to the lab memory without anyone having to remember.
    if let Ok(m) = Memory::open(&lab.memory_db()) {
        let goal = df_core::spec::Spec::parse(&text)
            .section("Goal")
            .map(|s| s.body.trim().to_string())
            .unwrap_or_default();
        let _ = m.add(&Caller::orchestrator(), NewEntry { scope: Scope::Lab, shared: false, source: Source::Spec, title: format!("spec of {name} ({repo})"), body: format!("Project {name}, repository {repo}, spec /lab/specs/{}.md (sha256 {}).\nGoal: {goal}", frozen.sha256, frozen.sha256), links: vec![format!("/lab/specs/{}.md", frozen.sha256)] });
    }
    df_core::audit::AuditLog::new(lab.audit())
        .append(
            "user",
            "project_queued",
            serde_json::json!({"project": name, "repo": repo, "spec_sha256": frozen.sha256}),
        )
        .ok();
    let _ = Mail::new(&lab.dir).send(
        "user",
        "orchestrator",
        &format!("New project queued: **{name}** ({repo}). The frozen spec is /lab/specs/{}.md (sha256 {}); the clone is /lab/projects/{name}/repo. Form its team.", frozen.sha256, frozen.sha256),
        Kind::Chat,
        None,
    );
    Ok(project)
}

pub fn set_state(
    lab: &LabPaths,
    name: &str,
    state: ProjectState,
    reason: Option<String>,
    actor: &str,
) -> Result<(), String> {
    let mut board = Board::load(&lab.board()).map_err(|e| e.to_string())?;
    let p = board
        .get_mut(name)
        .ok_or_else(|| format!("no project {name}"))?;
    p.state = state;
    p.blocked_reason = reason;
    if state == ProjectState::Delivered {
        p.delivered = Some(Utc::now().to_rfc3339());
    }
    board.save(&lab.board()).map_err(|e| e.to_string())?;
    df_core::audit::AuditLog::new(lab.audit())
        .append(
            actor,
            "project_state",
            serde_json::json!({"project": name, "state": state}),
        )
        .ok();
    Ok(())
}

/// Posts the daily summary to the chat now.
pub fn post_summary(lab: &LabPaths) -> Result<String, String> {
    let board = Board::load(&lab.board()).map_err(|e| e.to_string())?;
    let usage = df_hub::usage::UsageMeter::new(lab.usage()).records();
    let text = df_hub::summary::daily(&board, &usage, Utc::now());
    Mail::new(&lab.dir)
        .send("orchestrator", "user", &text, Kind::Summary, None)
        .map_err(|e| e.to_string())?;
    let _ = std::fs::write(
        lab.dir.join("summary.last"),
        Local::now().format("%Y-%m-%d").to_string(),
    );
    Ok(text)
}

/// Once a day, after 18:00 local time.
pub fn maybe_daily_summary(lab: &LabPaths) {
    let today = Local::now().format("%Y-%m-%d").to_string();
    let last = std::fs::read_to_string(lab.dir.join("summary.last")).unwrap_or_default();
    if Local::now().hour() >= 18 && last.trim() != today {
        let _ = post_summary(lab);
    }
}
