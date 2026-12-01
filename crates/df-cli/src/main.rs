//! `dark-factory`: the Dark Factory command line. On the host it manages the lab; inside the lab
//! container the same binary gives the Orchestrator and the Coordinators their team commands.

use df_cli::{
    BrokerCmd, LabCmd, MailCmd, MailInnerCmd, MemoryCmd, ProjectInnerCmd, RolesCmd, TaskCmd,
    TeamCmd, host, inner,
};

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use df_core::paths::StatePaths;

#[derive(Parser)]
#[command(
    name = "dark-factory",
    version,
    about = "An autonomous software factory: AI coding agents turn specs into reviewed, tested, merged code"
)]
struct Cli {
    /// State directory (default: $DF_STATE_DIR, $XDG_STATE_HOME/dark-factory, ~/.local/state/dark-factory).
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
    /// Lab name.
    #[arg(long, global = true, default_value = "main")]
    lab: String,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create, start, stop, inspect or destroy the lab.
    #[command(subcommand)]
    Lab(LabCmd),
    /// Talk to the Orchestrator (host) or to other agents (inside the lab).
    #[command(subcommand)]
    Mail(MailCmd),
    /// List the models a harness offers on your plan.
    Models {
        harness: String,
        #[arg(long)]
        refresh: bool,
    },
    /// Tokens, turns and time per harness, role, team, project and day.
    Usage {
        #[arg(long)]
        json: bool,
    },
    #[command(subcommand)]
    Watchdog(WatchdogCmd),
    #[command(subcommand)]
    Spec(SpecCmd),
    #[command(subcommand)]
    Audit(AuditCmd),
    /// The end-to-end run on the toy fixture project.
    E2e {
        #[arg(long)]
        dry_run: bool,
        /// Add the unattended-day events: a usage limit, kills mid-turn, a service restart.
        #[arg(long)]
        chaos: bool,
        #[command(subcommand)]
        verify: Option<E2eCmd>,
    },
    /// Check the host before long sessions.
    Doctor,
    #[command(subcommand)]
    Project(ProjectCmd),
    /// Read and write the lab's task cards.
    #[command(subcommand)]
    Task(TaskCmd),
    /// Post the daily summary to the chat now.
    Summary,
    #[command(subcommand)]
    Roles(RolesCmd),
    /// Turn the kill switch on (stops the lab, nothing may start) or off.
    KillSwitch { state: String },
    /// Inside the lab: run your team.
    #[command(subcommand)]
    Team(TeamCmd),
    /// Inside the lab: search and record the lab memory.
    #[command(subcommand)]
    Memory(MemoryCmd),
    /// Inside the lab: outward actions through the host broker.
    #[command(subcommand)]
    Broker(BrokerCmd),
}

#[derive(Subcommand)]
enum WatchdogCmd {
    Check,
}

#[derive(Subcommand)]
enum SpecCmd {
    Lint { file: PathBuf },
}

#[derive(Subcommand)]
enum AuditCmd {
    Verify,
}

#[derive(Subcommand)]
enum E2eCmd {
    Verify {
        #[arg(long)]
        state_dir: PathBuf,
    },
}

#[derive(Subcommand)]
enum ProjectCmd {
    /// Queue a project: lint and freeze its spec, clone its repository.
    Add {
        name: String,
        #[arg(long)]
        repo: String,
        #[arg(long)]
        spec: PathBuf,
        #[arg(long)]
        clone_from: Option<String>,
    },
    List,
    /// Ask the host to register and clone a project from a GitHub link (SSH or HTTPS).
    Request {
        link: String,
        /// Project name (default: the repository's name).
        #[arg(long)]
        name: Option<String>,
        /// First spec: a draft in /lab/spec-drafts (default: a generated registration spec).
        #[arg(long)]
        spec: Option<String>,
    },
    /// Remove a project: stop its team, drop it from the board, delete its clone, worktrees,
    /// broker mirror and build cache. Frozen specs and memory are kept.
    Remove {
        project: String,
    },
    /// Add a spec version to a project from a file under the lab's specs directory.
    AddVersion {
        project: String,
        spec: PathBuf,
    },
    /// List a project's spec versions, oldest first.
    Versions {
        project: String,
    },
    /// Set a project's state (queued, in_progress, blocked, delivered, cancelled).
    State {
        name: String,
        state: String,
        reason: Option<String>,
    },
    #[command(subcommand)]
    Worktree(WorktreeCmd),
    Clone {
        project: String,
    },
}

#[derive(Subcommand)]
enum WorktreeCmd {
    Add {
        project: String,
        name: String,
        #[arg(long)]
        branch: Option<String>,
    },
    Remove {
        project: String,
        name: String,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}

fn host_init_socket(state: &StatePaths, lab: &str) {
    if std::env::var_os("DF_INIT_SOCKET").is_none() {
        // SAFETY: set before any thread is started.
        unsafe { std::env::set_var("DF_INIT_SOCKET", state.lab(lab).init_socket()) };
        unsafe { std::env::set_var("DF_AGENT", "host") };
    }
}

/// Lints a spec file; a bare name is looked up in `drafts` when given.
fn spec_lint(file: &std::path::Path, drafts: Option<&str>) -> Result<ExitCode, String> {
    let file = match drafts {
        Some(d) if file.components().count() == 1 && !file.exists() => {
            std::path::Path::new(d).join(file)
        }
        _ => file.to_path_buf(),
    };
    let text = std::fs::read_to_string(&file)
        .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let problems = df_core::spec::lint(&text);
    if problems.is_empty() {
        println!(
            "{}: ok (sha256 {})",
            file.display(),
            df_core::spec::hash(&text)
        );
        Ok(ExitCode::SUCCESS)
    } else {
        for p in &problems {
            eprintln!("{}:{p}", file.display());
        }
        Ok(ExitCode::from(1))
    }
}

fn run(cli: Cli) -> Result<ExitCode, String> {
    let inside = inner::inside_container();
    let state = StatePaths::new(df_core::paths::state_dir(cli.state_dir.as_deref()));
    let labp = state.lab(&cli.lab);
    match cli.cmd {
        Cmd::Team(c) => {
            if !inside {
                host_init_socket(&state, &cli.lab);
            }
            inner::team(c)?;
        }
        Cmd::Memory(c) => {
            if !inside {
                return host::memory(&labp, c).map(|_| ExitCode::SUCCESS);
            }
            inner::memory(c)?;
        }
        Cmd::Broker(c) => {
            if !inside {
                host_init_socket(&state, &cli.lab);
            }
            inner::broker(c)?;
        }
        Cmd::Mail(MailCmd::Send { to, question, body }) if inside => {
            inner::mail(MailInnerCmd::Send {
                to: to.unwrap_or_else(|| "orchestrator".into()),
                question,
                body,
            })?
        }
        Cmd::Mail(MailCmd::List { .. }) if inside => inner::mail(MailInnerCmd::Read)?,
        Cmd::Mail(MailCmd::Send { to, question, body }) => {
            let to = to.unwrap_or_else(|| "orchestrator".into());
            let kind = if question {
                df_hub::mail::Kind::Question
            } else {
                df_hub::mail::Kind::Chat
            };
            let m = df_hub::mail::Mail::new(&labp.dir)
                .send("user", &to, &body.join(" "), kind, None)
                .map_err(|e| e.to_string())?;
            println!("sent {}", m.id);
        }
        Cmd::Mail(MailCmd::List { json }) => {
            let conv = df_hub::mail::Mail::new(&labp.dir).conversation();
            if json {
                println!("{}", serde_json::to_string_pretty(&conv).unwrap());
            } else {
                for m in conv {
                    println!(
                        "[{}] {} → {}: {}",
                        m.ts.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M"),
                        m.from,
                        m.to,
                        m.body
                    );
                }
            }
        }
        Cmd::Project(ProjectCmd::Worktree(w)) => {
            if !inside {
                host_init_socket(&state, &cli.lab);
            }
            inner::project(match w {
                WorktreeCmd::Add {
                    project,
                    name,
                    branch,
                } => ProjectInnerCmd::WorktreeAdd {
                    project,
                    name,
                    branch,
                },
                WorktreeCmd::Remove { project, name } => {
                    ProjectInnerCmd::WorktreeRemove { project, name }
                }
            })?;
        }
        Cmd::Project(ProjectCmd::Clone { project }) => {
            if !inside {
                host_init_socket(&state, &cli.lab);
            }
            inner::project(ProjectInnerCmd::Clone { project })?;
        }
        Cmd::Project(ProjectCmd::Request { link, name, spec }) => {
            if !inside {
                host_init_socket(&state, &cli.lab);
            }
            inner::project(ProjectInnerCmd::Request { link, name, spec })?;
        }
        Cmd::Project(ProjectCmd::Remove { project }) => {
            if !inside {
                host_init_socket(&state, &cli.lab);
            }
            inner::project(ProjectInnerCmd::Remove { project })?;
        }
        Cmd::Project(ProjectCmd::List) if inside => inner::project(ProjectInnerCmd::List)?,
        Cmd::Project(ProjectCmd::AddVersion { project, spec }) => {
            if !inside {
                host_init_socket(&state, &cli.lab);
            }
            inner::project(ProjectInnerCmd::AddVersion {
                project,
                spec: spec.to_string_lossy().into_owned(),
            })?;
        }
        Cmd::Project(ProjectCmd::State {
            name,
            state: s,
            reason,
        }) if inside => {
            inner::project(ProjectInnerCmd::State {
                project: name,
                state: s,
                reason,
            })?;
        }
        Cmd::Task(c) if inside => inner::task(c)?,
        Cmd::Task(c) => host::task::run(&labp, c)?,
        // Inside the lab a bare file name is a draft in /lab/spec-drafts.
        Cmd::Spec(SpecCmd::Lint { file }) if inside => {
            return spec_lint(&file, Some(df_core::paths::inside::SPEC_DRAFTS));
        }
        _ if inside => return Err("this command runs on the host, not inside the lab".into()),
        Cmd::Lab(c) => return host::lab_cmd(&state, &cli.lab, c),
        Cmd::Models { harness, refresh } => {
            let h: df_core::roles::HarnessId = harness.parse()?;
            for m in host::harness::models(h, &state.models_cache(), refresh)? {
                if m.efforts.is_empty() {
                    println!("{}", m.id);
                } else {
                    println!("{}\t(effort: {})", m.id, m.efforts.join(", "));
                }
            }
        }
        Cmd::Usage { json } => {
            let settings = df_core::settings::LabSettings::load(&state.lab_toml())?;
            let r = df_hub::usage::UsageMeter::new(labp.usage())
                .report(&settings.usage, chrono::Utc::now());
            if json {
                println!("{}", serde_json::to_string_pretty(&r).unwrap());
            } else {
                println!(
                    "{:<32} {:>12} {:>8} {:>10}",
                    "harness / group", "tokens", "turns", "time"
                );
                for (title, map) in [
                    ("", &r.by_harness),
                    ("role ", &r.by_harness_role),
                    ("team ", &r.by_harness_team),
                    ("project ", &r.by_harness_project),
                    ("day ", &r.by_day_harness),
                ] {
                    for (k, t) in map {
                        println!(
                            "{:<32} {:>12} {:>8} {:>9}s",
                            format!("{title}{k}"),
                            t.tokens,
                            t.turns,
                            t.duration_ms / 1000
                        );
                    }
                }
                for (h, p) in &r.window_percent {
                    println!("window {h}: {p}%");
                }
            }
        }
        Cmd::Watchdog(WatchdogCmd::Check) => {
            let a = host::watchdog::check(&state, &labp, false)?;
            println!("{}", serde_json::to_string(&a).unwrap());
        }
        Cmd::Spec(SpecCmd::Lint { file }) => return spec_lint(&file, None),
        Cmd::Audit(AuditCmd::Verify) => match df_core::audit::AuditLog::new(labp.audit())
            .verify()
            .map_err(|e| e.to_string())?
        {
            df_core::audit::Verify::Valid { entries } => {
                println!("audit chain valid ({entries} entries)")
            }
            df_core::audit::Verify::Broken { line, reason } => {
                return Err(format!("audit chain broken at line {line}: {reason}"));
            }
        },
        Cmd::E2e {
            verify: Some(E2eCmd::Verify { state_dir }),
            ..
        } => println!("{}", host::e2e::verify(&state_dir)?),
        Cmd::E2e {
            dry_run,
            chaos,
            verify: None,
        } => {
            let dir = host::e2e::run(cli.state_dir.clone(), dry_run, chaos)?;
            println!("e2e delivered; state in {}", dir.display());
            println!("{}", host::e2e::verify(&dir)?);
        }
        Cmd::Doctor => {
            let checks = host::doctor::run(&host::doctor::Env::probe(&state, &cli.lab));
            let mut failed = 0;
            for c in &checks {
                println!(
                    "{} {:<18} {}",
                    if c.ok { "ok  " } else { "FAIL" },
                    c.name,
                    c.detail
                );
                failed += usize::from(!c.ok);
            }
            if failed > 0 {
                return Ok(ExitCode::from(1));
            }
        }
        Cmd::Project(ProjectCmd::Add {
            name,
            repo,
            spec,
            clone_from,
        }) => {
            let p = host::project::add(&labp, &name, &repo, &spec, clone_from.as_deref())?;
            println!(
                "queued {} ({}), spec sha256 {}",
                p.name, p.repo, p.spec_sha256
            );
        }
        Cmd::Project(ProjectCmd::List) => {
            let board = df_core::model::Board::load(&labp.board()).map_err(|e| e.to_string())?;
            print!("{}", host::project::format_project_list(&board));
        }
        Cmd::Project(ProjectCmd::Versions { project }) => {
            let board = df_core::model::Board::load(&labp.board()).map_err(|e| e.to_string())?;
            let p = board
                .get(&project)
                .ok_or_else(|| format!("no project {project}"))?;
            for v in &p.specs {
                println!("v{:<3} {}  {}", v.version, v.sha256, v.created);
            }
        }
        Cmd::Project(ProjectCmd::State {
            name,
            state: s,
            reason,
        }) => {
            let st: df_core::model::ProjectState =
                serde_json::from_value(serde_json::Value::String(s.clone()))
                    .map_err(|_| format!("unknown state \"{s}\""))?;
            host::project::set_state(&labp, &name, st, reason, "user")?;
        }
        Cmd::Summary => println!("{}", host::project::post_summary(&labp)?),
        Cmd::Roles(RolesCmd::Show) => print!(
            "{}",
            df_core::roles::RolesConfig::load(&state.roles_toml())
                .map_err(|e| e.to_string())?
                .to_toml()
        ),
        Cmd::Roles(RolesCmd::Set {
            role,
            harness,
            model,
            effort,
        }) => {
            let role: df_core::roles::Role = role.parse()?;
            let h: df_core::roles::HarnessId = harness.parse()?;
            let a = host::harness::availability(h);
            if !a.is_available() {
                return Err(host::harness::refusal(role, h, &a));
            }
            let mut roles = df_core::roles::RolesConfig::load(&state.roles_toml())
                .map_err(|e| e.to_string())?;
            roles.set(
                role,
                df_core::roles::RoleSetting {
                    harness: h,
                    model,
                    effort,
                },
            );
            roles.save(&state.roles_toml()).map_err(|e| e.to_string())?;
            println!("saved; it applies at the next start of a {role}");
        }
        Cmd::KillSwitch { state: on } => {
            let on = matches!(on.as_str(), "on" | "true" | "1");
            let sock = labp.run().join("sock/hub.sock");
            match df_hub::proto::call(&sock, &df_hub::proto::HubRequest::KillSwitch { on }) {
                Ok(_) => {}
                Err(_) => {
                    let mut c = df_hub::control::Control::load(&labp.dir);
                    c.killed = on;
                    c.save(&labp.dir).map_err(|e| e.to_string())?;
                }
            }
            println!("kill switch {}", if on { "on" } else { "off" });
        }
    }
    Ok(ExitCode::SUCCESS)
}
