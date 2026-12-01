//! Commands for the Orchestrator and the Coordinators inside the container, served by `df-init`
//! over `/lab/run/init.sock` with no host round trip (except the slot check and outward actions).

use std::path::PathBuf;

use df_init::proto::{InitReply, InitRequest, TeamStart};
use serde_json::{Value, json};

pub fn socket() -> PathBuf {
    std::env::var_os("DF_INIT_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(df_core::paths::inside::INIT_SOCKET))
}

pub fn inside_container() -> bool {
    std::env::var_os("DF_INIT_SOCKET").is_some()
        || (socket().exists() && std::path::Path::new("/opt/df/bin/df-init").exists())
}

fn call(req: InitRequest) -> Result<Value, String> {
    let agent = std::env::var("DF_AGENT").ok();
    match df_init::proto::call(&socket(), &req, agent.as_deref()) {
        Ok(InitReply { ok: true, data, .. }) => Ok(data),
        Ok(InitReply { error, .. }) => Err(error.unwrap_or_else(|| "refused".into())),
        Err(e) => Err(format!(
            "cannot reach the lab init at {}: {e}",
            socket().display()
        )),
    }
}

fn read_arg(v: &str) -> Result<String, String> {
    match v.strip_prefix('@') {
        Some(f) => std::fs::read_to_string(f).map_err(|e| format!("cannot read {f}: {e}")),
        None => Ok(v.to_string()),
    }
}

fn print(v: &Value, json_out: bool) {
    if json_out {
        println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
        return;
    }
    match v {
        Value::String(s) => println!("{s}"),
        Value::Null => {}
        Value::Array(items)
            if items
                .iter()
                .all(|i| i.get("name").is_some() && i.get("state").is_some()) =>
        {
            for a in items {
                println!(
                    "{:<22} {:<12} {:<10} {:<12} {:<28} pid {:<7} {}{}",
                    a["name"].as_str().unwrap_or(""),
                    a["role"].as_str().unwrap_or(""),
                    a["team"].as_str().unwrap_or("-"),
                    a["harness"].as_str().unwrap_or(""),
                    a["model"].as_str().unwrap_or(""),
                    a["pid"].as_i64().map_or("-".into(), |p| p.to_string()),
                    a["state"].as_str().unwrap_or(""),
                    a["turn_started"]
                        .as_str()
                        .map(|t| format!(" since {t}"))
                        .unwrap_or_default()
                );
            }
        }
        other => println!(
            "{}",
            serde_json::to_string_pretty(other).unwrap_or_default()
        ),
    }
}

pub fn team(cmd: crate::TeamCmd) -> Result<(), String> {
    use crate::TeamCmd::*;
    let (v, j) = match cmd {
        Start {
            role,
            project,
            worktree,
            harness,
            model,
            effort,
            brief,
            name,
            json,
        } => {
            let v = call(InitRequest::TeamStart(TeamStart {
                role,
                project,
                worktree,
                harness,
                model,
                effort,
                brief: read_arg(&brief)?,
                name,
            }))?;
            if !json {
                println!("{}", v["agent"].as_str().unwrap_or(""));
                return Ok(());
            }
            (v, true)
        }
        Send { agent, message } => (
            call(InitRequest::TeamSend {
                agent,
                message: read_arg(&message.join(" "))?,
            })?,
            false,
        ),
        Status { agent, json } => (call(InitRequest::TeamStatus { agent })?, json),
        Logs { agent, lines } => (call(InitRequest::TeamLogs { agent, lines })?, false),
        Stop { agent } => (call(InitRequest::TeamStop { agent })?, false),
        Restart { agent } => (call(InitRequest::TeamRestart { agent })?, false),
    };
    print(&v, j);
    Ok(())
}

pub fn project(cmd: crate::ProjectInnerCmd) -> Result<(), String> {
    use crate::ProjectInnerCmd::*;
    let v = match cmd {
        WorktreeAdd {
            project,
            name,
            branch,
        } => call(InitRequest::ProjectWorktreeAdd {
            project,
            name,
            branch,
        })?,
        WorktreeRemove { project, name } => {
            call(InitRequest::ProjectWorktreeRemove { project, name })?
        }
        Clone { project } => call(InitRequest::ProjectClone { project })?,
        AddVersion { project, spec } => call(InitRequest::SpecRequest { project, spec })?,
        Request { link, name, spec } => call(InitRequest::ProjectRequest { link, name, spec })?,
        Remove { project } => call(InitRequest::ProjectRemove { project })?,
        List => {
            let board: df_core::model::Board =
                serde_json::from_value(call(InitRequest::ProjectList)?)
                    .map_err(|e| format!("bad board: {e}"))?;
            print!("{}", crate::host::project::format_project_list(&board));
            return Ok(());
        }
        State {
            project,
            state,
            reason,
        } => call(InitRequest::ProjectState {
            project,
            state,
            reason,
        })?,
    };
    print(&v, false);
    Ok(())
}

pub fn task(cmd: crate::TaskCmd) -> Result<(), String> {
    use crate::TaskCmd::*;
    let created = matches!(&cmd, Create { .. });
    let v = match cmd {
        Create {
            title,
            description,
            project,
            repo,
            parent,
            queue,
        } => call(InitRequest::TaskCreate {
            title,
            description,
            project,
            repo,
            parent,
            queue,
        })?,
        Move { key, status, who } => call(InitRequest::TaskMove {
            key,
            status: crate::host::task::parse_status(&status)?,
            who,
        })?,
        Log { key, text } => call(InitRequest::TaskLog {
            key,
            text: text.join(" "),
        })?,
        Details { key, text } => call(InitRequest::TaskDetails {
            key,
            details: text.join(" "),
        })?,
        Assign { key, worker, agent } => call(InitRequest::TaskAssign { key, worker, agent })?,
        Pr { key, pr } => call(InitRequest::TaskPr { key, pr })?,
        Comment { key, text } => call(InitRequest::TaskComment {
            key,
            text: text.join(" "),
        })?,
        List { json } => {
            let list: df_core::tasks::TaskList =
                serde_json::from_value(call(InitRequest::TaskList)?)
                    .map_err(|e| format!("bad task list: {e}"))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&list).unwrap_or_default()
                );
            } else {
                print!("{}", crate::host::task::format_task_list(&list));
            }
            return Ok(());
        }
    };
    let task: df_core::tasks::Task =
        serde_json::from_value(v).map_err(|e| format!("bad task: {e}"))?;
    crate::host::task::print_task(&task, created);
    Ok(())
}

pub fn memory(cmd: crate::MemoryCmd) -> Result<(), String> {
    use crate::MemoryCmd::*;
    let v = match cmd {
        Add {
            body,
            title,
            source,
            scope,
            shared,
            link,
        } => call(InitRequest::MemoryAdd {
            scope,
            source,
            title: title.unwrap_or_default(),
            body: read_arg(&body.join(" "))?,
            shared,
            links: link,
        })?,
        Search { query, limit, all } => {
            let v = call(InitRequest::MemorySearch {
                query: query.join(" "),
                limit,
                all,
            })?;
            for e in v.as_array().into_iter().flatten() {
                println!(
                    "#{} [{}] {}{}",
                    e["id"],
                    e["source"].as_str().unwrap_or(""),
                    e["title"]
                        .as_str()
                        .map(|t| if t.is_empty() {
                            String::new()
                        } else {
                            format!("{t}: ")
                        })
                        .unwrap_or_default(),
                    e["body"].as_str().unwrap_or("").replace('\n', " ")
                );
            }
            return Ok(());
        }
        Get { id } => call(InitRequest::MemoryGet { id })?,
        Supersede { old, new } => call(InitRequest::MemorySupersede { old, new })?,
        Forget { id } => call(InitRequest::MemoryForget { id })?,
    };
    print(&v, false);
    Ok(())
}

pub fn mail(cmd: crate::MailInnerCmd) -> Result<(), String> {
    use crate::MailInnerCmd::*;
    let v = match cmd {
        Send { to, question, body } => call(InitRequest::MailSend {
            to,
            body: read_arg(&body.join(" "))?,
            question,
        })?,
        Read => call(InitRequest::MailRead)?,
    };
    print(&v, false);
    Ok(())
}

pub fn broker(cmd: crate::BrokerCmd) -> Result<(), String> {
    use crate::BrokerCmd::*;
    let action = match cmd {
        Push { project, branch } => json!({"action": "push", "project": project, "branch": branch}),
        PrCreate {
            project,
            branch,
            title,
            body,
        } => {
            json!({"action": "pr-create", "project": project, "branch": branch, "title": title, "body": read_arg(&body)?})
        }
        Merge { project, pr } => json!({"action": "pr-merge", "project": project, "pr": pr}),
        CiStatus { project, pr } => json!({"action": "ci-status", "project": project, "pr": pr}),
        CiLogs { project, pr } => json!({"action": "ci-logs", "project": project, "pr": pr}),
        PrStatus { project, pr } => json!({"action": "pr-status", "project": project, "pr": pr}),
        Sync { project } => json!({"action": "sync", "project": project}),
        CiFail { project, pr, run } => {
            let run: Value = serde_json::from_str(&read_arg(&run)?)
                .map_err(|e| format!("--run is not a CI run JSON: {e}"))?;
            let v = call(InitRequest::CiFail { project, pr, run })?;
            print(&v, true);
            return Ok(());
        }
    };
    let v = call(InitRequest::Broker { action })?;
    print(&v, false);
    Ok(())
}
