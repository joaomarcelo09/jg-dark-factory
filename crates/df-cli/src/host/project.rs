//! Spec intake, project queueing, and the daily summary.

use std::process::Command;

use chrono::{Local, Timelike, Utc};
use df_core::model::{Board, Project, ProjectState, SpecVersion};
use df_core::paths::LabPaths;
use df_hub::mail::{Kind, Mail};
use df_memory::{Caller, Memory, NewEntry, Scope, Source};

use crate::host::task;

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
        specs: vec![SpecVersion {
            version: 1,
            sha256: frozen.sha256.clone(),
            created: Utc::now().to_rfc3339(),
        }],
        state: ProjectState::Queued,
        blocked_reason: None,
        coordinator: None,
        queued: Utc::now().to_rfc3339(),
        delivered: None,
        merged_prs: Vec::new(),
    };
    board.projects.push(project.clone());
    board.save(&lab.board()).map_err(|e| e.to_string())?;
    // The queued project gets its first card: one task per spec version.
    let _ = task::create_for_spec(lab, &project, &text, 1, true, "user");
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
        "lab",
        "orchestrator",
        &format!("New project queued: **{name}** ({repo}). The frozen spec is /lab/specs/{}.md (sha256 {}); the clone is /lab/projects/{name}/repo. Form its team.", frozen.sha256, frozen.sha256),
        Kind::Report,
        None,
    );
    Ok(project)
}

/// Where a spec named by an agent is on the host: a bare file name is a draft, and the lab's own
/// paths (`/lab/spec-drafts/...`, `/lab/specs/...`) map to their host folders. Any other path is
/// taken as given (a host caller's own path).
pub fn resolve_spec(lab: &LabPaths, spec: &str) -> std::path::PathBuf {
    use df_core::paths::inside::{SPEC_DRAFTS, SPECS};
    let under = |prefix: &str| {
        spec.strip_prefix(prefix)
            .and_then(|r| r.strip_prefix('/'))
            .filter(|r| !r.is_empty())
    };
    if let Some(rest) = under(SPEC_DRAFTS) {
        lab.spec_drafts().join(rest)
    } else if let Some(rest) = under(SPECS) {
        lab.specs().join(rest)
    } else if !spec.contains('/') {
        lab.spec_drafts().join(spec)
    } else {
        std::path::PathBuf::from(spec)
    }
}

/// Checks that `path` is a spec file under the lab's drafts or frozen specs folder, with no `..`.
fn check_spec_path(lab: &LabPaths, path: &std::path::Path) -> Result<(), String> {
    use std::path::Component;
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(format!(
            "spec path {} must not contain \"..\"",
            path.display()
        ));
    }
    let folders = [lab.spec_drafts(), lab.specs()];
    let Some(folder) = folders.iter().find(|f| path.starts_with(f)) else {
        return Err(format!(
            "spec path {} is outside {} (/lab/spec-drafts in the lab) and {}",
            path.display(),
            lab.spec_drafts().display(),
            lab.specs().display()
        ));
    };
    // Resolve symlinks: the real file must still be under the real folder.
    let real = path
        .canonicalize()
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let real_folder = folder.canonicalize().map_err(|e| e.to_string())?;
    if !real.starts_with(&real_folder) {
        return Err(format!(
            "spec path {} resolves outside {}",
            path.display(),
            folder.display()
        ));
    }
    Ok(())
}

/// Adds a new spec version to an existing project: lints and freezes the file, makes it current,
/// keeps the older versions. On any failure nothing changes on the board.
pub fn add_version(
    lab: &LabPaths,
    name: &str,
    spec_path: &std::path::Path,
) -> Result<SpecVersion, String> {
    check_spec_path(lab, spec_path)?;
    let mut board = Board::load(&lab.board()).map_err(|e| e.to_string())?;
    let project = board
        .get_mut(name)
        .ok_or_else(|| format!("no project {name}"))?;
    let text = std::fs::read_to_string(spec_path)
        .map_err(|e| format!("cannot read {}: {e}", spec_path.display()))?;
    let frozen = df_core::spec::freeze(&text, &lab.specs()).map_err(|e| e.to_string())?;
    let version = SpecVersion {
        version: project.current_spec_version() + 1,
        sha256: frozen.sha256.clone(),
        created: Utc::now().to_rfc3339(),
    };
    project.specs.push(version.clone());
    project.spec_sha256 = frozen.sha256.clone();
    let repo = project.repo.clone();
    let coordinator = project.coordinator.clone();
    let updated = project.clone();
    board.save(&lab.board()).map_err(|e| e.to_string())?;
    // Every spec version has its own card.
    let _ = task::create_for_spec(lab, &updated, &text, version.version, true, "user");
    if let Ok(m) = Memory::open(&lab.memory_db()) {
        let _ = m.add(&Caller::orchestrator(), NewEntry { scope: Scope::Lab, shared: false, source: Source::Spec, title: format!("spec {} of {name} ({repo})", version.version), body: format!("Project {name}, repository {repo}: spec version {} is /lab/specs/{}.md (sha256 {}).", version.version, frozen.sha256, frozen.sha256), links: vec![format!("/lab/specs/{}.md", frozen.sha256)] });
    }
    df_core::audit::AuditLog::new(lab.audit())
        .append(
            "user",
            "spec_version_added",
            serde_json::json!({"project": name, "version": version.version, "spec_sha256": frozen.sha256}),
        )
        .ok();
    let mail = Mail::new(&lab.dir);
    let _ = mail.send(
        "lab",
        "orchestrator",
        &format!(
            "Spec version {} added to **{name}**: /lab/specs/{}.md (sha256 {}).",
            version.version, frozen.sha256, frozen.sha256
        ),
        Kind::Report,
        None,
    );
    if let Some(c) = coordinator {
        let _ = mail.send(
            "lab",
            &c,
            &format!(
                "The current spec of {name} changed to version {} (sha256 {}): read /lab/specs/{}.md.",
                version.version, frozen.sha256, frozen.sha256
            ),
            Kind::Report,
            None,
        );
    }
    Ok(version)
}

/// Handles a spec request from the Orchestrator: adds the version; a failure is mailed to the
/// Orchestrator.
pub fn handle_spec_request(
    lab: &LabPaths,
    project: &str,
    spec: &str,
) -> Result<SpecVersion, String> {
    // The caller gets any error in its reply; it is not mailed again later.
    add_version(lab, project, &resolve_spec(lab, spec))
}

/// One line of `project list`, with the current spec version.
pub fn format_project_row(p: &Project) -> String {
    format!(
        "{:<20} {:<30} v{:<3} {:?}{}",
        p.name,
        p.repo,
        p.current_spec_version(),
        p.state,
        p.blocked_reason
            .as_ref()
            .map(|r| format!(" — {r}"))
            .unwrap_or_default()
    )
}

pub fn format_project_list(board: &Board) -> String {
    board
        .projects
        .iter()
        .map(|p| format_project_row(p) + "\n")
        .collect()
}

/// Normalizes a GitHub SSH or HTTPS link to `owner/repo`.
pub fn parse_repo_link(link: &str) -> Result<String, String> {
    let bad = || format!("not a GitHub repository link: \"{link}\"");
    let l = link.trim();
    let rest = [
        "git@github.com:",
        "ssh://git@github.com/",
        "https://github.com/",
        "http://github.com/",
    ]
    .iter()
    .find_map(|p| l.strip_prefix(p))
    .ok_or_else(bad)?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let (owner, repo) = rest.split_once('/').ok_or_else(bad)?;
    let ok = |s: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && !s.starts_with('.')
            && !s.contains("..")
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if !ok(owner) || !ok(repo) {
        return Err(bad());
    }
    Ok(format!("{owner}/{repo}"))
}

/// The default project name: the repository name, lowercased.
pub fn project_name_from_repo(repo: &str) -> Result<String, String> {
    let name = repo
        .split('/')
        .nth(1)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !df_core::paths::valid_name(&name) {
        return Err(format!(
            "cannot use \"{name}\" as a project name: use lowercase letters, digits, - and _"
        ));
    }
    Ok(name)
}

/// A minimal registration spec: it registers and clones the project and defines no tasks.
pub fn generate_registration_spec(name: &str, repo: &str) -> String {
    format!(
        "# Register {name}\n\n## Goal\nRegister the repository {repo} as project {name} and make its clone available in the lab.\n\n## Scope\n- Register the project on the board.\n- Clone {repo} into the lab.\n\n## Out of scope\nAny implementation work. Real work needs a follow-up spec from the user.\n\n## Acceptance criteria\n- The clone is a git repository: `test -d .git`\n\n## Constraints\n- No tasks are defined by this spec.\n"
    )
}

/// Handles a project request from chat: validates the link, generates the registration spec,
/// registers and clones the project.
pub fn handle_project_request(
    lab: &LabPaths,
    link: &str,
    clone_from: Option<&str>,
) -> Result<Project, String> {
    handle_project_request_with(lab, link, None, None, clone_from)
}

/// A project request with the Orchestrator's own choices: the project `name` (default: the
/// repository's) and its first spec, a draft (default: a generated registration spec).
pub fn handle_project_request_with(
    lab: &LabPaths,
    link: &str,
    name: Option<&str>,
    spec: Option<&str>,
    clone_from: Option<&str>,
) -> Result<Project, String> {
    let result = (|| {
        let repo = parse_repo_link(link)?;
        let name = match name {
            Some(n) => n.to_string(),
            None => project_name_from_repo(&repo)?,
        };
        let board = Board::load(&lab.board()).map_err(|e| e.to_string())?;
        if board.get(&name).is_some() {
            return Err(format!("project {name} is already on the board"));
        }
        if let Some(spec) = spec {
            let path = resolve_spec(lab, spec);
            check_spec_path(lab, &path)?;
            return add(lab, &name, &repo, &path, clone_from);
        }
        let dir = lab.dir.join("intake");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let spec_path = dir.join(format!("{name}.md"));
        std::fs::write(&spec_path, generate_registration_spec(&name, &repo))
            .map_err(|e| e.to_string())?;
        let added = add(lab, &name, &repo, &spec_path, clone_from);
        let _ = std::fs::remove_file(&spec_path);
        added
    })();
    // The caller gets any error in its reply; it is not mailed again later.
    result
}

/// Removes a project from the lab: its board entry, clone and worktrees, broker mirror and build
/// cache. Its frozen specs (shared by hash) and its memory entries are kept. Returns what was
/// removed.
pub fn remove(lab: &LabPaths, name: &str, actor: &str) -> Result<Vec<String>, String> {
    if !df_core::paths::valid_name(name) {
        return Err(format!("invalid project name \"{name}\""));
    }
    let mut board = Board::load(&lab.board()).map_err(|e| e.to_string())?;
    let before = board.projects.len();
    board.projects.retain(|p| p.name != name);
    if board.projects.len() == before {
        return Err(format!("no project {name}"));
    }
    board.save(&lab.board()).map_err(|e| e.to_string())?;
    let mut removed = vec!["board entry".to_string()];
    for (what, dir) in [
        ("clone and worktrees", lab.projects().join(name)),
        (
            "broker mirror",
            lab.dir.join("broker").join(format!("{name}.git")),
        ),
        ("build cache", lab.cache().join("target").join(name)),
    ] {
        if dir.exists() {
            std::fs::remove_dir_all(&dir)
                .map_err(|e| format!("cannot delete {}: {e}", dir.display()))?;
            removed.push(what.to_string());
        }
    }
    df_core::audit::AuditLog::new(lab.audit())
        .append(
            actor,
            "project_removed",
            serde_json::json!({"project": name, "removed": removed}),
        )
        .ok();
    Ok(removed)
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
    p.blocked_reason = reason.clone();
    if state == ProjectState::Delivered {
        p.delivered = Some(Utc::now().to_rfc3339());
    }
    board.save(&lab.board()).map_err(|e| e.to_string())?;
    // The project's current spec-version card follows its state.
    if let Some(project) = board.get(name) {
        let _ = task::sync_project_state(lab, project, reason.as_deref(), actor);
    }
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
