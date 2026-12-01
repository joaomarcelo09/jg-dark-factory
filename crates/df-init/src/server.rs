//! The init socket: streaming exec plus the in-container team, project, memory, mail and broker
//! commands. The caller's identity comes from the socket's peer credentials: the agent whose
//! process tree the caller belongs to. A host process (peer pid 0 from inside the namespace) is
//! the host; a process outside every agent tree (an exec from the host) may claim an identity.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::thread;

use df_core::roles::Role;
use df_hub::mail::Kind;
use df_hub::proto::HubRequest;
use df_memory::{Caller, Memory, NewEntry, Scope, Source};
use serde_json::{Value, json};

use crate::proto::{InitReply, InitRequest};
use crate::supervisor::Supervisor;

fn peer_pid(s: &UnixStream) -> i32 {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: getsockopt with a correctly sized ucred out pointer.
    let r = unsafe {
        libc::getsockopt(
            std::os::fd::AsRawFd::as_raw_fd(s),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    if r == 0 { cred.pid } else { -1 }
}

pub fn serve(
    sup: Arc<Supervisor>,
    path: &Path,
    shutdown: Arc<dyn Fn() + Send + Sync>,
) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    for conn in listener.incoming() {
        let Ok(conn) = conn else { continue };
        let sup = sup.clone();
        let shutdown = shutdown.clone();
        thread::spawn(move || {
            let pid = peer_pid(&conn);
            let Ok(clone) = conn.try_clone() else { return };
            let mut reader = BufReader::new(clone);
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                return;
            }
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                return;
            };
            if v.get("op").and_then(Value::as_str) == Some("exec") {
                if let Ok(df_sandbox::exec::Request::Exec(spec)) = serde_json::from_value(v) {
                    let _ = df_sandbox::exec::serve(conn, reader, spec);
                }
                return;
            }
            let claimed = v
                .get("as_agent")
                .and_then(Value::as_str)
                .map(str::to_string);
            // The socket's peer credentials decide: a process inside an agent's tree is that
            // agent, whatever it claims. A host process (its pid is invisible from inside the
            // container, so the peer pid reads 0) is trusted infrastructure and may act as an
            // agent (the desktop and the live checks do); an unclaimed one is the host.
            let caller = sup
                .caller_of_pid(pid)
                .or(claimed)
                .unwrap_or_else(|| "host".into());
            let reply = match serde_json::from_value::<InitRequest>(v) {
                Ok(InitRequest::Shutdown) => {
                    let mut c = conn;
                    let _ = writeln!(c, "{}", json!(InitReply::ok(json!("stopping"))));
                    drop(c);
                    sup.shutdown();
                    shutdown();
                    return;
                }
                Ok(req) => handle(&sup, &caller, req),
                Err(e) => InitReply::err(format!("bad request: {e}")),
            };
            let mut c = conn;
            let _ = writeln!(c, "{}", serde_json::to_string(&reply).unwrap_or_default());
        });
    }
    Ok(())
}

fn memory_caller(sup: &Supervisor, caller: &str) -> Result<Caller, String> {
    if caller == "host" {
        return Ok(Caller::user());
    }
    let rec = sup
        .record(caller)
        .ok_or_else(|| format!("unknown agent {caller}"))?;
    Ok(Caller {
        agent: caller.into(),
        role: rec.role,
        project: rec.project,
    })
}

fn hub_call(sup: &Supervisor, req: HubRequest) -> InitReply {
    match df_hub::proto::call(&sup.paths.hub_socket, &req) {
        Ok(r) if r.ok => InitReply::ok(r.data),
        Ok(r) => InitReply::err(r.error.unwrap_or_default()),
        Err(e) => InitReply::err(format!("the host is unreachable: {e}")),
    }
}

/// Tasks are written by the host/user, the Orchestrator and the project's own Coordinator;
/// workers and other Coordinators keep the read-only view they have of the board.
fn task_writer(sup: &Supervisor, caller: &str, project: Option<&str>) -> Result<(), String> {
    if caller == "host" {
        return Ok(());
    }
    let Some(rec) = sup.record(caller) else {
        return Err(format!(
            "{caller} cannot write tasks; the Orchestrator and Coordinators can"
        ));
    };
    match rec.role {
        Role::Orchestrator => Ok(()),
        Role::Coordinator if rec.project.as_deref() == project => Ok(()),
        Role::Coordinator => Err(format!(
            "{caller} cannot write tasks of project {}; its Coordinator or the Orchestrator can",
            project.unwrap_or("")
        )),
        _ => Err(format!(
            "{caller} cannot write tasks; the Orchestrator and Coordinators can"
        )),
    }
}

fn task_project(sup: &Supervisor, key: &str) -> Result<String, String> {
    let r = hub_call(sup, HubRequest::TaskList);
    if !r.ok {
        return Err(r.error.unwrap_or_default());
    }
    let list: df_core::tasks::TaskList =
        serde_json::from_value(r.data).map_err(|e| format!("bad task list: {e}"))?;
    list.get(key)
        .map(|t| t.project.clone())
        .ok_or_else(|| format!("no task {key}"))
}

/// A task key write: a Coordinator may only touch the tasks of its own project.
fn task_key_writer(sup: &Supervisor, caller: &str, key: &str) -> Result<(), String> {
    if caller == "host" {
        return Ok(());
    }
    let Some(rec) = sup.record(caller) else {
        return Err(format!(
            "{caller} cannot write tasks; the Orchestrator and Coordinators can"
        ));
    };
    match rec.role {
        Role::Orchestrator => Ok(()),
        Role::Coordinator => {
            let project = task_project(sup, key)?;
            task_writer(sup, caller, Some(&project))
        }
        _ => Err(format!(
            "{caller} cannot write tasks; the Orchestrator and Coordinators can"
        )),
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    // Tracked: the init is pid 1 and its orphan reaper would otherwise steal git's exit status.
    let out = df_sandbox::exec::output_tracked(
        Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_TERMINAL_PROMPT", "0"),
    )
    .map_err(|e| format!("cannot run git: {e}"))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if out.status.success() {
        Ok(text)
    } else {
        Err(format!("git {} failed: {}", args.join(" "), text.trim()))
    }
}

pub fn handle(sup: &Arc<Supervisor>, caller: &str, req: InitRequest) -> InitReply {
    let r: Result<Value, String> = (|| match req {
        InitRequest::Ping => Ok(json!({"caller": caller})),
        InitRequest::TeamStart(t) => sup.team_start(caller, t).map(|n| json!({"agent": n})),
        InitRequest::TeamSend { agent, message } => sup
            .send(caller, &agent, &message)
            .map(|_| json!({"sent": agent})),
        InitRequest::TeamStatus { agent } => sup.status(agent.as_deref()),
        InitRequest::TeamLogs { agent, lines } => {
            sup.logs(&agent, lines.unwrap_or(200)).map(Value::String)
        }
        InitRequest::TeamStop { agent } => sup
            .team_stop(&agent, false, caller)
            .map(|_| json!({"stopped": agent})),
        InitRequest::TeamRestart { agent } => sup
            .team_restart(&agent)
            .map(|_| json!({"restarted": agent})),
        InitRequest::MemoryAdd {
            scope,
            source,
            title,
            body,
            shared,
            links,
        } => {
            let c = memory_caller(sup, caller)?;
            let scope = match scope {
                Some(s) => Scope::parse(&s).map_err(|e| e.to_string())?,
                None => match (&c.role, &c.project) {
                    (Role::Coordinator, Some(p)) => Scope::Project(p.clone()),
                    _ => Scope::Lab,
                },
            };
            let m = Memory::open(&sup.paths.memory_db()).map_err(|e| e.to_string())?;
            let id = m
                .add(
                    &c,
                    NewEntry {
                        scope,
                        shared,
                        source: Source::parse(&source).map_err(|e| e.to_string())?,
                        title,
                        body,
                        links,
                    },
                )
                .map_err(|e| e.to_string())?;
            Ok(json!({"id": id}))
        }
        InitRequest::MemorySearch { query, limit, all } => {
            let c = memory_caller(sup, caller)?;
            let m = Memory::open(&sup.paths.memory_db()).map_err(|e| e.to_string())?;
            Ok(json!(
                m.search(&c, &query, limit.unwrap_or(10), all)
                    .map_err(|e| e.to_string())?
            ))
        }
        InitRequest::MemoryGet { id } => {
            let c = memory_caller(sup, caller)?;
            let m = Memory::open(&sup.paths.memory_db()).map_err(|e| e.to_string())?;
            Ok(json!(m.get(&c, id).map_err(|e| e.to_string())?))
        }
        InitRequest::MemorySupersede { old, new } => {
            let c = memory_caller(sup, caller)?;
            let m = Memory::open(&sup.paths.memory_db()).map_err(|e| e.to_string())?;
            m.supersede(&c, old, new).map_err(|e| e.to_string())?;
            Ok(json!({"superseded": old, "by": new}))
        }
        InitRequest::MemoryForget { id } => {
            let c = memory_caller(sup, caller)?;
            let m = Memory::open(&sup.paths.memory_db()).map_err(|e| e.to_string())?;
            m.forget(&c, id).map_err(|e| e.to_string())?;
            Ok(json!({"forgotten": id}))
        }
        InitRequest::ProjectClone { project } => {
            if !df_core::paths::valid_name(&project) {
                return Err(format!("invalid project name \"{project}\""));
            }
            let repo = sup.paths.lab.join("projects").join(&project).join("repo");
            if repo.join(".git").exists() {
                return Ok(
                    json!({"repo": format!("/lab/projects/{project}/repo"), "existing": true}),
                );
            }
            // The clone is made by the host broker (it holds the credentials) into the lab.
            match hub_call(
                sup,
                HubRequest::Audit {
                    actor: caller.into(),
                    action: "project_clone_requested".into(),
                    detail: json!({"project": project}),
                },
            ) {
                r if r.ok => Err(format!(
                    "project {project} has no clone yet; the host creates it when the project is queued (`dark-factory project add`)"
                )),
                r => Err(r.error.unwrap_or_default()),
            }
        }
        InitRequest::ProjectState {
            project,
            state,
            reason,
        } => {
            let st: df_core::model::ProjectState =
                serde_json::from_value(serde_json::Value::String(state.clone()))
                    .map_err(|_| format!("unknown state \"{state}\""))?;
            let coordinator = format!("coordinator-{project}");
            let rec = sup.record(caller);
            let allowed = caller == "host"
                || rec.as_ref().is_some_and(|r| {
                    r.role == Role::Orchestrator
                        || (r.role == Role::Coordinator && r.project.as_deref() == Some(&project))
                });
            if !allowed {
                return Err(format!(
                    "{caller} cannot change the state of project {project}; its Coordinator or the Orchestrator can"
                ));
            }
            let r = hub_call(
                sup,
                HubRequest::ProjectState {
                    actor: caller.into(),
                    project: project.clone(),
                    state: st,
                    reason,
                },
            );
            if !r.ok {
                return Err(r.error.unwrap_or_default());
            }
            if st.is_terminal() {
                sup.stop_when_idle(&coordinator);
            }
            Ok(r.data)
        }
        InitRequest::ProjectRemove { project } => {
            let allowed = caller == "host"
                || sup
                    .record(caller)
                    .is_some_and(|r| r.role == Role::Orchestrator);
            if !allowed {
                return Err(format!(
                    "{caller} cannot remove a project; only the Orchestrator can"
                ));
            }
            if !df_core::paths::valid_name(&project) {
                return Err(format!("invalid project name \"{project}\""));
            }
            // Its team stops first: nothing keeps working in files about to be deleted.
            let stopped = sup.stop_project(&project, caller);
            let r = hub_call(
                sup,
                HubRequest::ProjectRemove {
                    actor: caller.into(),
                    project,
                },
            );
            if !r.ok {
                return Err(r.error.unwrap_or_default());
            }
            let mut data = r.data;
            data["stopped"] = json!(stopped);
            Ok(data)
        }
        InitRequest::ProjectList => {
            let r = hub_call(sup, HubRequest::ProjectList);
            if !r.ok {
                return Err(r.error.unwrap_or_default());
            }
            Ok(r.data)
        }
        InitRequest::TaskCreate {
            title,
            description,
            project,
            repo,
            parent,
            queue,
        } => {
            task_writer(sup, caller, Some(&project))?;
            let r = hub_call(
                sup,
                HubRequest::TaskCreate {
                    actor: caller.into(),
                    title,
                    description,
                    project,
                    repo,
                    parent,
                    queue,
                },
            );
            if !r.ok {
                return Err(r.error.unwrap_or_default());
            }
            Ok(r.data)
        }
        InitRequest::TaskList => {
            let r = hub_call(sup, HubRequest::TaskList);
            if !r.ok {
                return Err(r.error.unwrap_or_default());
            }
            Ok(r.data)
        }
        InitRequest::TaskMove { key, status, who } => {
            task_key_writer(sup, caller, &key)?;
            let r = hub_call(
                sup,
                HubRequest::TaskMove {
                    actor: caller.into(),
                    key,
                    status,
                    who,
                },
            );
            if !r.ok {
                return Err(r.error.unwrap_or_default());
            }
            Ok(r.data)
        }
        InitRequest::TaskLog { key, text } => {
            task_key_writer(sup, caller, &key)?;
            let r = hub_call(
                sup,
                HubRequest::TaskLog {
                    actor: caller.into(),
                    key,
                    text,
                },
            );
            if !r.ok {
                return Err(r.error.unwrap_or_default());
            }
            Ok(r.data)
        }
        InitRequest::TaskDetails { key, details } => {
            task_key_writer(sup, caller, &key)?;
            let r = hub_call(
                sup,
                HubRequest::TaskDetails {
                    actor: caller.into(),
                    key,
                    details,
                },
            );
            if !r.ok {
                return Err(r.error.unwrap_or_default());
            }
            Ok(r.data)
        }
        InitRequest::TaskAssign { key, worker, agent } => {
            task_key_writer(sup, caller, &key)?;
            let r = hub_call(
                sup,
                HubRequest::TaskAssign {
                    actor: caller.into(),
                    key,
                    worker,
                    agent,
                },
            );
            if !r.ok {
                return Err(r.error.unwrap_or_default());
            }
            Ok(r.data)
        }
        InitRequest::TaskPr { key, pr } => {
            task_key_writer(sup, caller, &key)?;
            let r = hub_call(
                sup,
                HubRequest::TaskPr {
                    actor: caller.into(),
                    key,
                    pr,
                },
            );
            if !r.ok {
                return Err(r.error.unwrap_or_default());
            }
            Ok(r.data)
        }
        InitRequest::TaskComment { key, text } => {
            task_key_writer(sup, caller, &key)?;
            let r = hub_call(
                sup,
                HubRequest::TaskComment {
                    actor: caller.into(),
                    key,
                    text,
                },
            );
            if !r.ok {
                return Err(r.error.unwrap_or_default());
            }
            Ok(r.data)
        }
        InitRequest::ProjectRequest { link, name, spec } => {
            let allowed = caller == "host"
                || sup
                    .record(caller)
                    .is_some_and(|r| r.role == Role::Orchestrator);
            if !allowed {
                return Err(format!(
                    "{caller} cannot request a project; only the Orchestrator can"
                ));
            }
            let r = hub_call(sup, HubRequest::ProjectRequest { link, name, spec });
            if !r.ok {
                return Err(r.error.unwrap_or_default());
            }
            Ok(r.data)
        }
        InitRequest::SpecRequest { project, spec } => {
            let allowed = caller == "host"
                || sup
                    .record(caller)
                    .is_some_and(|r| r.role == Role::Orchestrator);
            if !allowed {
                return Err(format!(
                    "{caller} cannot add a spec version; only the Orchestrator can"
                ));
            }
            let r = hub_call(sup, HubRequest::SpecRequest { project, spec });
            if !r.ok {
                return Err(r.error.unwrap_or_default());
            }
            Ok(r.data)
        }
        InitRequest::ProjectSync { project } => {
            if !df_core::paths::valid_name(&project) {
                return Err(format!("invalid project name \"{project}\""));
            }
            let repo = sup.paths.lab.join("projects").join(&project).join("repo");
            if !repo.join(".git").exists() {
                return Err(format!("project {project} has no clone"));
            }
            let ib = sup.integration_branch();
            let mirror = format!("{}/{project}.git", df_core::paths::inside::MIRRORS);
            git(
                &repo,
                &[
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    &mirror,
                    &format!("+refs/heads/{ib}:refs/remotes/origin/{ib}"),
                ],
            )?;
            let head = git(&repo, &["rev-parse", &format!("origin/{ib}")])?;
            Ok(json!({"branch": format!("origin/{ib}"), "commit": head.trim()}))
        }
        InitRequest::ProjectWorktreeAdd {
            project,
            name,
            branch,
        } => {
            for n in [&project, &name] {
                if !df_core::paths::valid_name(n) {
                    return Err(format!("invalid name \"{n}\""));
                }
            }
            let base = sup.paths.lab.join("projects").join(&project);
            let repo = base.join("repo");
            if !repo.join(".git").exists() {
                return Err(format!(
                    "project {project} has no clone at /lab/projects/{project}/repo"
                ));
            }
            let wt = base.join("worktrees").join(&name);
            if wt.exists() {
                return Ok(
                    json!({"worktree": format!("/lab/projects/{project}/worktrees/{name}"), "existing": true}),
                );
            }
            let branch = branch.unwrap_or_else(|| format!("df/{name}"));
            // A new task branch starts from the integration branch, never from whatever the
            // clone has checked out (the GitHub default branch, or nothing at all).
            let ib = sup.integration_branch();
            let mut tried = Vec::new();
            let start = [format!("origin/{ib}"), ib.clone()]
                .into_iter()
                .find(|r| {
                    match git(&repo, &["rev-parse", "--verify", &format!("{r}^{{commit}}")]) {
                        Ok(_) => true,
                        Err(e) => {
                            tried.push(e);
                            false
                        }
                    }
                })
                .ok_or_else(|| {
                    let refs = git(&repo, &["for-each-ref", "--format=%(refname)"])
                        .unwrap_or_else(|e| e);
                    format!(
                        "project {project} has no {ib} branch to start a task from; the clone has: {} ({})",
                        refs.split_whitespace().collect::<Vec<_>>().join(" "),
                        tried.join("; ")
                    )
                })?;
            // An existing task branch is checked out again; a new one is created. One command
            // either way, so its own error is the one reported.
            let wt_path = wt.to_str().unwrap_or_default();
            let branch_exists = git(
                &repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{branch}"),
                ],
            )
            .is_ok();
            if branch_exists {
                git(&repo, &["worktree", "add", wt_path, &branch])?;
            } else {
                git(
                    &repo,
                    &[
                        "worktree",
                        "add",
                        "--no-track",
                        "-b",
                        &branch,
                        wt_path,
                        &start,
                    ],
                )?;
            }
            Ok(
                json!({"worktree": format!("/lab/projects/{project}/worktrees/{name}"), "branch": branch}),
            )
        }
        InitRequest::ProjectWorktreeRemove { project, name } => {
            for n in [&project, &name] {
                if !df_core::paths::valid_name(n) {
                    return Err(format!("invalid name \"{n}\""));
                }
            }
            let base = sup.paths.lab.join("projects").join(&project);
            let wt = base.join("worktrees").join(&name);
            git(
                &base.join("repo"),
                &[
                    "worktree",
                    "remove",
                    "--force",
                    wt.to_str().unwrap_or_default(),
                ],
            )?;
            // Build output is the project's shared cache (/lab/cache/target/<project>): it stays.
            Ok(json!({"removed": format!("/lab/projects/{project}/worktrees/{name}")}))
        }
        InitRequest::MailSend { to, body, question } => {
            let rec = sup.record(caller);
            if to == "user" && rec.as_ref().is_some_and(|r| r.role != Role::Orchestrator) {
                return Err(
                    "only the Orchestrator talks to the user; send it to the orchestrator".into(),
                );
            }
            let kind = if question { Kind::Question } else { Kind::Chat };
            let r = hub_call(
                sup,
                HubRequest::MailSend {
                    from: caller.into(),
                    to,
                    body,
                    kind,
                    reply_to: None,
                },
            );
            if r.ok {
                Ok(r.data)
            } else {
                Err(r.error.unwrap_or_default())
            }
        }
        InitRequest::MailRead => {
            let r = hub_call(
                sup,
                HubRequest::MailPending {
                    mailbox: caller.into(),
                },
            );
            if r.ok {
                Ok(r.data)
            } else {
                Err(r.error.unwrap_or_default())
            }
        }
        InitRequest::Broker { action } => {
            let rec = sup.record(caller);
            if rec.as_ref().is_some_and(|r| !r.role.is_leading()) {
                return Err(format!(
                    "{caller} is a worker; outward actions are the Coordinator's"
                ));
            }
            let request =
                serde_json::from_value(action).map_err(|e| format!("bad broker action: {e}"))?;
            let r = hub_call(
                sup,
                HubRequest::Broker {
                    request,
                    agent: caller.into(),
                },
            );
            if r.ok {
                Ok(r.data)
            } else {
                Err(r.error.unwrap_or_default())
            }
        }
        InitRequest::CiFail { project, pr, run } => {
            let run = serde_json::from_value(run).map_err(|e| format!("bad CI run: {e}"))?;
            let r = hub_call(sup, HubRequest::CiFail { project, pr, run });
            if r.ok {
                Ok(r.data)
            } else {
                Err(r.error.unwrap_or_default())
            }
        }
        InitRequest::Shutdown => Ok(json!("stopping")),
    })();
    match r {
        Ok(v) => InitReply::ok(v),
        Err(e) => InitReply::err(e),
    }
}
