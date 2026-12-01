//! The host service's request handler: slots, usage, pauses, mail, broker, CI, status and audit.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use df_core::audit::AuditLog;
use df_core::fsutil::OwnerLog;
use df_core::model::Board;
use df_core::paths::{LabPaths, StatePaths};
use df_core::roles::{HarnessId, RolesConfig};
use df_core::settings::LabSettings;
use df_core::status::{LabState, LabStatus};
use df_hub::broker::{Broker, HostRunner, Runner};
use df_hub::ci::{CiTracker, Verdict};
use df_hub::control::{Control, PauseKind, SlotAnswer};
use df_hub::mail::{Kind, Mail};
use df_hub::proto::{HubReply, HubRequest};
use df_hub::usage::{Throttle, UsageMeter, WindowEstimate, max_workers};
use serde_json::json;

/// The refusal for a new worker on a harness whose window is above the stop threshold: it names
/// the number it rests on, so the user can tell an estimate from a real limit.
pub fn stop_reason(harness: &str, w: &WindowEstimate, stop_percent: u32) -> String {
    format!(
        "{}, at or above the {stop_percent}% stop threshold; no new {harness} worker until the window resets (another harness may still have room)",
        w.describe(harness)
    )
}

pub struct Hub {
    pub state: StatePaths,
    pub lab: LabPaths,
    pub status: Mutex<LabStatus>,
    pub stop: AtomicBool,
    pub heartbeat: Mutex<Option<DateTime<Utc>>>,
    pub broker_runner: Box<dyn Runner + Send + Sync>,
    lock: Mutex<()>,
}

impl Hub {
    pub fn new(state: StatePaths, lab: LabPaths) -> Arc<Hub> {
        let mut status = LabStatus::load(&lab.status())
            .ok()
            .flatten()
            .unwrap_or_default();
        status.lab = lab.name.clone();
        let dry = std::env::var_os("DF_BROKER_DRY_RUN").is_some();
        Arc::new(Hub {
            state,
            lab,
            status: Mutex::new(status),
            stop: AtomicBool::new(false),
            heartbeat: Mutex::new(None),
            broker_runner: if dry {
                Box::new(crate::host::e2e::LocalGitRunner)
            } else {
                Box::new(HostRunner)
            },
            lock: Mutex::new(()),
        })
    }

    pub fn settings(&self) -> LabSettings {
        LabSettings::load(&self.state.lab_toml()).unwrap_or_default()
    }

    pub fn roles(&self) -> RolesConfig {
        RolesConfig::load(&self.state.roles_toml()).unwrap_or_default()
    }

    pub fn log(&self) -> OwnerLog {
        OwnerLog::new(self.lab.supervisor_log())
    }

    pub fn audit(&self, actor: &str, action: &str, detail: serde_json::Value) {
        let _ = AuditLog::new(self.lab.audit()).append(actor, action, detail);
    }

    /// Updates status.json under one lock. Pauses are reflected as `paused_until`.
    pub fn with_status(&self, f: impl FnOnce(&mut LabStatus)) {
        let mut s = self.status.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut s);
        let control = Control::load(&self.lab.dir);
        let now = Utc::now();
        if matches!(
            s.state,
            LabState::Running | LabState::PausedUntil | LabState::Paused
        ) {
            match control.active_pause(now) {
                Some(p) => {
                    s.state = if p.until.is_some() {
                        LabState::PausedUntil
                    } else {
                        LabState::Paused
                    };
                    s.paused_until = p.until.map(|u| u.to_rfc3339());
                    s.pause_reason = Some(p.reason.clone());
                }
                None => {
                    s.state = LabState::Running;
                    s.paused_until = None;
                    s.pause_reason = None;
                }
            }
        }
        if let Some(h) = *self.heartbeat.lock().unwrap_or_else(|e| e.into_inner()) {
            s.heartbeat = Some(h.to_rfc3339());
        }
        let _ = s.save(&self.lab.status());
    }

    fn mail(&self) -> Mail {
        Mail::new(&self.lab.dir)
    }

    pub fn notify(&self, title: &str, body: &str) {
        let line = json!({"ts": Utc::now().to_rfc3339(), "title": title, "body": df_core::redact::redact(body)});
        let p = self.lab.dir.join("notifications.jsonl");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&p)
        {
            let _ = writeln!(f, "{line}");
        }
        if std::env::var_os("DF_NO_DESKTOP_NOTIFY").is_none() {
            let _ = std::process::Command::new("notify-send")
                .args([
                    "--app-name=Dark Factory",
                    title,
                    &body.chars().take(300).collect::<String>(),
                ])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
    }

    pub fn handle(&self, req: HubRequest) -> HubReply {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let now = Utc::now();
        match req {
            HubRequest::Slot {
                agent,
                harness,
                running,
                worker,
            } => {
                let settings = self.settings();
                let mut control = Control::load(&self.lab.dir);
                control.expire(now);
                let h: HarnessId = harness.parse().unwrap_or(HarnessId::ClaudeCode);
                let throttle = UsageMeter::new(self.lab.usage()).throttle(h, &settings.usage, now);
                let configured = settings.limits.max_agents;
                let max = if worker {
                    max_workers(throttle, configured)
                } else {
                    configured
                };
                // A pause (with its reset time) is the most useful reason, so it is checked first;
                // then the usage throttle, named as such rather than as a slot limit of 0.
                let answer = match control.slot(&harness, running, configured, now) {
                    SlotAnswer::Granted if worker && throttle == Throttle::Stopped => {
                        SlotAnswer::Refused {
                            reason: stop_reason(
                                &harness,
                                &UsageMeter::new(self.lab.usage()).window_estimate(
                                    h,
                                    &settings.usage,
                                    now,
                                ),
                                settings.usage.stop_percent,
                            ),
                        }
                    }
                    SlotAnswer::Granted if running >= max => SlotAnswer::Refused {
                        reason: format!(
                            "{harness} usage is high, so workers are limited to {max} of the configured {configured} ({running} agents running); wait for an agent to finish"
                        ),
                    },
                    other => other,
                };
                self.audit("df-init", "slot", json!({"agent": agent, "harness": harness, "running": running, "answer": answer}));
                HubReply::ok(serde_json::to_value(&answer).unwrap())
            }
            HubRequest::Usage { record } => {
                let _ = UsageMeter::new(self.lab.usage()).record(&record);
                HubReply::ok(json!(null))
            }
            HubRequest::UsageReport => {
                let settings = self.settings();
                let r = UsageMeter::new(self.lab.usage()).report(&settings.usage, now);
                HubReply::ok(serde_json::to_value(&r).unwrap())
            }
            HubRequest::Rate { rate } => {
                let _ = UsageMeter::new(self.lab.usage()).record_rate(rate);
                HubReply::ok(json!(null))
            }
            HubRequest::UsageLimit {
                harness,
                agent,
                resets_at,
                message,
                parked_message,
            } => {
                let settings = self.settings();
                let mut control = Control::load(&self.lab.dir);
                let reset = resets_at.and_then(|t| DateTime::from_timestamp(t, 0));
                let until = control.pause_for_limit(
                    &harness,
                    reset,
                    &message,
                    settings.usage.resume_after_reset_secs,
                    now,
                );
                if let Some(m) = parked_message {
                    control.park(&agent, &m, now);
                }
                let _ = control.save(&self.lab.dir);
                let _ = self.log().append(&format!(
                    "{agent}: {harness} usage limit reached; new work paused until {} ({message})",
                    until.to_rfc3339()
                ));
                self.audit(
                    &agent,
                    "usage_limit",
                    json!({"harness": harness, "until": until.to_rfc3339()}),
                );
                self.with_status(|_| {});
                HubReply::ok(json!({"until": until.to_rfc3339()}))
            }
            HubRequest::Heartbeat => {
                *self.heartbeat.lock().unwrap_or_else(|e| e.into_inner()) = Some(now);
                let _ = std::fs::write(self.lab.dir.join("heartbeat"), now.to_rfc3339());
                self.with_status(|_| {});
                HubReply::ok(json!(null))
            }
            HubRequest::Agents { agents } => {
                self.with_status(|s| s.agents = agents);
                HubReply::ok(json!(null))
            }
            HubRequest::TurnFailed {
                agent,
                exit_code,
                detail,
            } => {
                // status.json gets a fixed sentence; the sanitized reason goes to the owner-only log.
                let _ = self.log().append(&format!(
                    "{} : {detail}",
                    df_core::status::turn_error_line(&agent, exit_code)
                ));
                self.with_status(|s| s.set_turn_error(&agent, exit_code));
                self.audit(&agent, "turn_failed", json!({"exit_code": exit_code}));
                HubReply::ok(json!(null))
            }
            HubRequest::SupervisorNote { agent, detail } => {
                // The sanitized finding goes to the owner-only log, never to status.json.
                let _ = self.log().append(&format!("{agent}: {detail}"));
                self.audit(&agent, "supervisor_note", json!({"detail": detail}));
                HubReply::ok(json!(null))
            }
            HubRequest::MailSend {
                from,
                to,
                body,
                kind,
                reply_to,
            } => match self.mail().send(&from, &to, &body, kind, reply_to) {
                Ok(m) => {
                    if to == "user" && kind == Kind::Question {
                        self.notify("The Orchestrator has a question", &body);
                        self.audit(&from, "escalation", json!({"message": m.id}));
                    } else if to == "user"
                        && matches!(kind, Kind::Report | Kind::Summary)
                        && df_core::settings::Appearance::load(&self.state.desktop_toml())
                            .should_notify_kind(false)
                    {
                        self.notify("Dark Factory report", &body);
                    }
                    HubReply::ok(json!(m))
                }
                Err(e) => HubReply::err(e.to_string()),
            },
            HubRequest::MailPending { mailbox } => {
                HubReply::ok(json!(self.mail().pending(&mailbox)))
            }
            HubRequest::MailAck { mailbox, id } => match self.mail().ack(&mailbox, &id) {
                Ok(()) => HubReply::ok(json!(null)),
                Err(e) => HubReply::err(e.to_string()),
            },
            HubRequest::Broker { request, agent } => {
                let settings = self.settings();
                let board = Board::load(&self.lab.board()).unwrap_or_default();
                let broker = Broker {
                    projects_dir: self.lab.projects(),
                    mirrors_dir: self.lab.dir.join("broker"),
                    repos: board
                        .projects
                        .iter()
                        .map(|p| (p.name.clone(), p.repo.clone()))
                        .collect::<BTreeMap<_, _>>(),
                    state_file: self.lab.dir.join("pushes.json"),
                    daily_push_cap: settings.broker.daily_push_cap,
                    integration_branch: settings.broker.integration_branch.clone(),
                    runner: self.broker_runner.as_ref(),
                };
                let reply = broker.handle(&request);
                self.audit(
                    &agent,
                    "broker",
                    json!({"request": request, "ok": reply.ok}),
                );
                if reply.ok
                    && let df_hub::broker::BrokerRequest::Sync { project } = &request
                {
                    return match self.sync_clone(project) {
                        Ok(_) => HubReply::ok(json!(format!(
                            "{}\nclone-synced: yes (origin/{} in /lab/projects/{project}/repo)",
                            reply.output, settings.broker.integration_branch
                        ))),
                        Err(e) => {
                            HubReply::err(format!("{}\nclone-synced: no ({e})", reply.output))
                        }
                    };
                }
                if reply.ok {
                    if let df_hub::broker::BrokerRequest::PrMerge { project, pr } = &request {
                        let mut b = Board::load(&self.lab.board()).unwrap_or_default();
                        if let Some(p) = b.get_mut(project) {
                            p.merged_prs.push(*pr);
                        }
                        let _ = b.save(&self.lab.board());
                        let mut t = CiTracker::load(&df_hub::ci::path_for(&self.lab.dir));
                        t.clear(&format!("{project}#{pr}"));
                        let _ = t.save(&df_hub::ci::path_for(&self.lab.dir));
                        if let Some(branch) = reply
                            .output
                            .lines()
                            .find_map(|l| l.strip_prefix("merged-branch: "))
                        {
                            self.cleanup_merged(project, branch.trim());
                        }
                        if reply.output.contains("mirror-synced: yes") {
                            let _ = self.sync_clone(project);
                        }
                    }
                    HubReply::ok(json!(reply.output))
                } else {
                    HubReply::err(reply.output)
                }
            }
            HubRequest::CiFail { project, pr, run } => {
                let s = self.settings();
                let path = df_hub::ci::path_for(&self.lab.dir);
                let mut t = CiTracker::load(&path);
                let v = t.record_failure(
                    &format!("{project}#{pr}"),
                    &run,
                    s.ci.same_problem_limit,
                    s.ci.per_pr_backstop,
                );
                let _ = t.save(&path);
                self.audit(
                    "coordinator",
                    "ci_fail",
                    json!({"project": project, "pr": pr, "verdict": &v}),
                );
                if let Verdict::FixAgain { fingerprint, .. } = &v
                    && let Ok(m) = df_memory::Memory::open(&self.lab.memory_db())
                {
                    let caller = df_memory::Caller::coordinator(&project);
                    let fp = df_hub::ci::fingerprint(&run);
                    let _ = m.add(
                        &caller,
                        df_memory::NewEntry {
                            scope: df_memory::Scope::Project(project.clone()),
                            shared: false,
                            source: df_memory::Source::Ci,
                            title: format!("CI failure {fingerprint} on PR #{pr}"),
                            body: format!("{} / {}: {}", fp.workflow, fp.job, fp.signature),
                            links: vec![],
                        },
                    );
                }
                HubReply::ok(serde_json::to_value(&v).unwrap())
            }
            HubRequest::CiClear { project, pr } => {
                let path = df_hub::ci::path_for(&self.lab.dir);
                let mut t = CiTracker::load(&path);
                t.clear(&format!("{project}#{pr}"));
                let _ = t.save(&path);
                HubReply::ok(json!(null))
            }
            HubRequest::Audit {
                actor,
                action,
                detail,
            } => {
                self.audit(&actor, &action, detail);
                HubReply::ok(json!(null))
            }
            HubRequest::ProjectState {
                actor,
                project,
                state,
                reason,
            } => {
                match crate::host::project::set_state(&self.lab, &project, state, reason, &actor) {
                    Ok(()) => HubReply::ok(json!({"project": project, "state": state})),
                    Err(e) => HubReply::err(e),
                }
            }
            HubRequest::ProjectRequest { link, name, spec } => {
                match super::project::handle_project_request_with(
                    &self.lab,
                    &link,
                    name.as_deref(),
                    spec.as_deref(),
                    None,
                ) {
                    Ok(p) => {
                        HubReply::ok(json!({"project": p.name, "repo": p.repo, "state": p.state}))
                    }
                    Err(e) => HubReply::err(e),
                }
            }
            HubRequest::ProjectRemove { actor, project } => {
                match super::project::remove(&self.lab, &project, &actor) {
                    Ok(removed) => HubReply::ok(json!({"project": project, "removed": removed})),
                    Err(e) => HubReply::err(e),
                }
            }
            HubRequest::ProjectList => match df_core::model::Board::load(&self.lab.board()) {
                Ok(b) => HubReply::ok(serde_json::to_value(&b).unwrap()),
                Err(e) => HubReply::err(e.to_string()),
            },
            HubRequest::SpecRequest { project, spec } => {
                match super::project::handle_spec_request(&self.lab, &project, &spec) {
                    Ok(v) => HubReply::ok(
                        json!({"project": project, "version": v.version, "sha256": v.sha256}),
                    ),
                    Err(e) => HubReply::err(e),
                }
            }
            HubRequest::Roles => HubReply::ok(serde_json::to_value(self.roles()).unwrap()),
            HubRequest::Settings => HubReply::ok(serde_json::to_value(self.settings()).unwrap()),
            HubRequest::Status => HubReply::ok(
                serde_json::to_value(&*self.status.lock().unwrap_or_else(|e| e.into_inner()))
                    .unwrap(),
            ),
            HubRequest::TakeParked => {
                let mut control = Control::load(&self.lab.dir);
                control.expire(now);
                if control
                    .pauses
                    .iter()
                    .any(|p| p.kind == PauseKind::UsageLimit)
                {
                    return HubReply::ok(json!([]));
                }
                let items = control.take_parked();
                let _ = control.save(&self.lab.dir);
                self.with_status(|_| {});
                HubReply::ok(json!(items))
            }
            HubRequest::Stop => {
                self.stop.store(true, Ordering::SeqCst);
                HubReply::ok(json!("stopping"))
            }
            HubRequest::KillSwitch { on } => {
                let mut control = Control::load(&self.lab.dir);
                control.killed = on;
                let _ = control.save(&self.lab.dir);
                self.audit("user", "kill_switch", json!({"on": on}));
                if on {
                    self.stop.store(true, Ordering::SeqCst);
                }
                HubReply::ok(json!({"killed": on}))
            }
            HubRequest::WorktreeMerged { project, worktree } => {
                self.audit(
                    "broker",
                    "worktree_merged",
                    json!({"project": project, "worktree": worktree}),
                );
                HubReply::ok(json!(null))
            }
        }
    }

    /// Removes the worktrees of a merged branch and their build output, through the init (the
    /// host never runs git in the agents' repositories). Only the worktree's HEAD file is read.
    pub fn cleanup_merged(&self, project: &str, branch: &str) -> Vec<String> {
        let mut removed = Vec::new();
        let dir = self.lab.projects().join(project).join("worktrees");
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let wt = e.file_name().to_string_lossy().to_string();
            let Ok(gitfile) = std::fs::read_to_string(e.path().join(".git")) else {
                continue;
            };
            let Some(gitdir) = gitfile.trim().strip_prefix("gitdir: ") else {
                continue;
            };
            let host_gitdir = self.lab.root().join(gitdir.trim_start_matches("/lab/"));
            let head = std::fs::read_to_string(host_gitdir.join("HEAD")).unwrap_or_default();
            if head.trim() == format!("ref: refs/heads/{branch}") {
                let req = df_init::proto::InitRequest::ProjectWorktreeRemove {
                    project: project.into(),
                    name: wt.clone(),
                };
                let ok = df_init::proto::call(&self.lab.init_socket(), &req, Some("host"))
                    .map(|r| r.ok)
                    .unwrap_or(false);
                if ok {
                    removed.push(wt.clone());
                    self.audit(
                        "broker",
                        "worktree_removed",
                        json!({"project": project, "worktree": wt, "branch": branch}),
                    );
                }
            }
        }
        removed
    }

    /// Brings the merged integration branch into the agents' clone, through the init (the host
    /// never runs git in the agents' repositories), so the next task starts from it.
    pub fn sync_clone(&self, project: &str) -> Result<(), String> {
        let req = df_init::proto::InitRequest::ProjectSync {
            project: project.into(),
        };
        let r = df_init::proto::call(&self.lab.init_socket(), &req, Some("host"));
        let (ok, detail) = match r {
            Ok(r) if r.ok => (true, r.data),
            Ok(r) => (false, json!(r.error)),
            Err(e) => (false, json!(e.to_string())),
        };
        self.audit(
            "broker",
            "clone_synced",
            json!({"project": project, "ok": ok, "detail": detail}),
        );
        if ok {
            Ok(())
        } else {
            Err(detail
                .as_str()
                .map_or_else(|| detail.to_string(), str::to_string))
        }
    }

    /// Serves the hub socket until the process ends.
    pub fn serve(self: &Arc<Self>, listener: UnixListener) {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { continue };
            let hub = self.clone();
            std::thread::spawn(move || {
                let Ok(clone) = conn.try_clone() else { return };
                let mut reader = BufReader::new(clone);
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    return;
                }
                let reply = match serde_json::from_str::<HubRequest>(line.trim()) {
                    Ok(r) => hub.handle(r),
                    Err(e) => HubReply::err(format!("bad request: {e}")),
                };
                let mut c = conn;
                let _ = writeln!(c, "{}", serde_json::to_string(&reply).unwrap_or_default());
            });
        }
    }
}
