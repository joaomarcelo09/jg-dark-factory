//! `dark-factory`: the Dark Factory command line. On the host it manages the lab; inside the lab
//! container the same binary gives the Orchestrator and the Coordinators their team commands.

mod host;
mod inner;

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
enum LabCmd {
    Create,
    Start {
        #[arg(long, default_value_t = 60)]
        timeout: u64,
    },
    Stop {
        #[arg(long, default_value_t = 180)]
        timeout: u64,
    },
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Delete the lab and everything in it. Asks you to retype the lab name.
    Destroy {
        /// The lab name, retyped, to confirm without a prompt.
        #[arg(long)]
        confirm: Option<String>,
    },
    /// Run the lab's host service in the foreground (what systemd runs).
    Run,
}

#[derive(Subcommand)]
pub enum MailCmd {
    /// Send a message (host: from you to the Orchestrator).
    Send {
        #[arg(long)]
        to: Option<String>,
        /// Mark it as a question for the user (desktop notification).
        #[arg(long)]
        question: bool,
        body: Vec<String>,
    },
    /// Show the conversation (host) or your pending messages (inside the lab).
    List {
        #[arg(long)]
        json: bool,
    },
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

pub enum ProjectInnerCmd {
    WorktreeAdd {
        project: String,
        name: String,
        branch: Option<String>,
    },
    WorktreeRemove {
        project: String,
        name: String,
    },
    Clone {
        project: String,
    },
    State {
        project: String,
        state: String,
        reason: Option<String>,
    },
}

pub enum MailInnerCmd {
    Send {
        to: String,
        question: bool,
        body: Vec<String>,
    },
    Read,
}

#[derive(Subcommand)]
enum RolesCmd {
    Show,
    Set {
        role: String,
        #[arg(long)]
        harness: String,
        #[arg(long)]
        model: String,
        #[arg(long)]
        effort: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum TeamCmd {
    /// Start an agent.
    Start {
        #[arg(long)]
        role: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        worktree: Option<String>,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        /// The brief: text, or @file.
        #[arg(long)]
        brief: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Send {
        agent: String,
        message: Vec<String>,
    },
    Status {
        agent: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Logs {
        agent: String,
        #[arg(long)]
        lines: Option<usize>,
    },
    Stop {
        agent: String,
    },
    Restart {
        agent: String,
    },
}

#[derive(Subcommand)]
pub enum MemoryCmd {
    Add {
        #[arg(long)]
        title: Option<String>,
        #[arg(long, default_value = "decision")]
        source: String,
        /// `lab` or `project:<name>` (default: your own scope).
        #[arg(long)]
        scope: Option<String>,
        /// Share a lab entry with every team (Orchestrator only).
        #[arg(long)]
        shared: bool,
        #[arg(long)]
        link: Vec<String>,
        body: Vec<String>,
    },
    Search {
        #[arg(long)]
        limit: Option<usize>,
        /// Include superseded entries.
        #[arg(long)]
        all: bool,
        query: Vec<String>,
    },
    Get {
        id: i64,
    },
    Supersede {
        old: i64,
        new: i64,
    },
    Forget {
        id: i64,
    },
}

#[derive(Subcommand)]
pub enum BrokerCmd {
    Push {
        #[arg(long)]
        project: String,
        #[arg(long)]
        branch: String,
    },
    PrCreate {
        #[arg(long)]
        project: String,
        #[arg(long)]
        branch: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        body: String,
    },
    Merge {
        #[arg(long)]
        project: String,
        #[arg(long)]
        pr: u64,
    },
    CiStatus {
        #[arg(long)]
        project: String,
        #[arg(long)]
        pr: u64,
    },
    CiLogs {
        #[arg(long)]
        project: String,
        #[arg(long)]
        pr: u64,
    },
    /// Record a red CI run (JSON, or @file); prints whether to fix again or escalate.
    CiFail {
        #[arg(long)]
        project: String,
        #[arg(long)]
        pr: u64,
        #[arg(long)]
        run: String,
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
        Cmd::Spec(SpecCmd::Lint { file }) => {
            let text = std::fs::read_to_string(&file)
                .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
            let problems = df_core::spec::lint(&text);
            if problems.is_empty() {
                println!(
                    "{}: ok (sha256 {})",
                    file.display(),
                    df_core::spec::hash(&text)
                );
            } else {
                for p in &problems {
                    eprintln!("{}:{p}", file.display());
                }
                return Ok(ExitCode::from(1));
            }
        }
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
            for p in df_core::model::Board::load(&labp.board())
                .map_err(|e| e.to_string())?
                .projects
            {
                println!(
                    "{:<20} {:<30} {:?}{}",
                    p.name,
                    p.repo,
                    p.state,
                    p.blocked_reason
                        .map(|r| format!(" — {r}"))
                        .unwrap_or_default()
                );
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
