//! Host-side commands and the lab's host service.

pub mod daemon;
pub mod doctor;
pub mod e2e;
pub mod harness;
pub mod hub;
pub mod lab;
pub mod login_sync;
pub mod project;
pub mod task;
pub mod watchdog;

use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

use df_core::paths::{LabPaths, StatePaths};
use df_memory::{Caller, Memory, NewEntry, Scope, Source};

use crate::{LabCmd, MemoryCmd};

pub fn lab_cmd(state: &StatePaths, lab: &str, c: LabCmd) -> Result<ExitCode, String> {
    match c {
        LabCmd::Create => {
            df_sandbox::lab::create(&state.lab(lab)).map_err(|e| e.to_string())?;
            println!("lab {lab} created at {}", state.lab(lab).dir.display());
        }
        LabCmd::Start { timeout } => {
            let st = lab::start(state, lab, Duration::from_secs(timeout))?;
            print!("{}", lab::render_status(&st));
        }
        LabCmd::Stop { timeout } => {
            let st = lab::stop(state, lab, Duration::from_secs(timeout))?;
            print!("{}", lab::render_status(&st));
        }
        LabCmd::Status { json } => {
            let st = lab::status(state, lab);
            if json {
                println!("{}", serde_json::to_string_pretty(&st).unwrap());
            } else {
                print!("{}", lab::render_status(&st));
            }
        }
        LabCmd::Destroy { confirm } => {
            let paths = state.lab(lab);
            let typed = match confirm {
                Some(c) => c,
                None => {
                    print!(
                        "This deletes lab {lab} with every project, worktree, agent home and session. Retype the lab name to confirm: "
                    );
                    let _ = std::io::stdout().flush();
                    let mut s = String::new();
                    std::io::stdin()
                        .read_line(&mut s)
                        .map_err(|e| e.to_string())?;
                    s.trim().to_string()
                }
            };
            df_sandbox::lab::destroy(&paths, &typed).map_err(|e| e.to_string())?;
            if let Ok(cg) = df_sandbox::cgroup::lab_path(&paths.cgroup_name()) {
                let _ = df_sandbox::cgroup::remove(&cg);
            }
            println!("lab {lab} destroyed");
        }
        LabCmd::Run => {
            let code = daemon::run(state.clone(), lab);
            return Ok(ExitCode::from(code as u8));
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// The user's view of the lab memory from the host (the desktop does the same): full access.
pub fn memory(lab: &LabPaths, c: MemoryCmd) -> Result<(), String> {
    let m = Memory::open(&lab.memory_db()).map_err(|e| e.to_string())?;
    let user = Caller::user();
    match c {
        MemoryCmd::Add {
            title,
            source,
            scope,
            shared,
            link,
            body,
        } => {
            let scope = scope
                .map(|s| Scope::parse(&s))
                .transpose()
                .map_err(|e| e.to_string())?
                .unwrap_or(Scope::Lab);
            let id = m
                .add(
                    &user,
                    NewEntry {
                        scope,
                        shared,
                        source: Source::parse(&source).map_err(|e| e.to_string())?,
                        title: title.unwrap_or_default(),
                        body: body.join(" "),
                        links: link,
                    },
                )
                .map_err(|e| e.to_string())?;
            println!("{id}");
        }
        MemoryCmd::Search { limit, all, query } => {
            for e in m
                .search(&user, &query.join(" "), limit.unwrap_or(10), all)
                .map_err(|e| e.to_string())?
            {
                println!(
                    "#{} [{}] [{}] {}",
                    e.id,
                    e.scope.key(),
                    e.source.as_str(),
                    e.body.replace('\n', " ")
                );
            }
        }
        MemoryCmd::Get { id } => println!(
            "{}",
            serde_json::to_string_pretty(&m.get(&user, id).map_err(|e| e.to_string())?).unwrap()
        ),
        MemoryCmd::Supersede { old, new } => {
            m.supersede(&user, old, new).map_err(|e| e.to_string())?
        }
        MemoryCmd::Forget { id } => m.forget(&user, id).map_err(|e| e.to_string())?,
    }
    Ok(())
}
