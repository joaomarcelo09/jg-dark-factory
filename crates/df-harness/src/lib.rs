//! Harness adapters. The Dark Factory is the harness: each CLI is driven only as a model with
//! tools, in one of two modes:
//!
//! - **live mode** for the Orchestrator and the Coordinators: one long-running process that takes
//!   messages on stdin and reports events on stdout, driven through a [`LiveProtocol`];
//! - **one-shot mode** for workers: one bounded job whose output is parsed by
//!   [`Harness::parse_oneshot`].
//!
//! Every adapter also detects its native install, checks the login, lists models, recognizes
//! plan usage limits, renders the lab profile into native config, and declares what the container
//! needs (login files and egress hosts).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use df_core::roles::{HarnessId, Role};

pub mod agy;
pub mod claude;
pub mod codex;
pub mod limits;
pub mod opencode;
pub mod profile;
pub mod resolve;

pub use limits::UsageLimit;
pub use profile::LabProfile;

/// A model a harness offers, with the effort levels it supports (empty: no effort setting).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Model {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub efforts: Vec<String>,
}

impl Model {
    pub fn new(id: &str, efforts: &[&str]) -> Self {
        Model {
            id: id.to_string(),
            name: id.to_string(),
            efforts: efforts.iter().map(|s| s.to_string()).collect(),
        }
    }
}

/// Whether a harness can be used, and why not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Availability {
    Available { binary: PathBuf },
    NotInstalled { reason: String },
    NotLoggedIn { binary: PathBuf, reason: String },
}

impl Availability {
    pub fn is_available(&self) -> bool {
        matches!(self, Availability::Available { .. })
    }
    /// The word used in user-facing refusals.
    pub fn word(&self) -> &'static str {
        match self {
            Availability::Available { .. } => "available",
            Availability::NotInstalled { .. } => "not installed",
            Availability::NotLoggedIn { .. } => "not logged in",
        }
    }
    pub fn reason(&self) -> Option<&str> {
        match self {
            Availability::Available { .. } => None,
            Availability::NotInstalled { reason } | Availability::NotLoggedIn { reason, .. } => {
                Some(reason)
            }
        }
    }
}

/// How a live session starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionStart {
    /// A new session. Harnesses that let the caller choose the id use this one.
    New { id: String },
    /// Resume a saved session by id.
    Resume { id: String },
}

impl SessionStart {
    pub fn id(&self) -> &str {
        match self {
            SessionStart::New { id } | SessionStart::Resume { id } => id,
        }
    }
}

/// Everything an adapter needs to build a command line. Paths are as seen inside the container.
#[derive(Debug, Clone)]
pub struct Launch {
    pub role: Role,
    pub agent: String,
    /// The harness binary inside the container.
    pub program: PathBuf,
    pub model: String,
    pub effort: Option<String>,
    /// The agent's durable home.
    pub home: PathBuf,
    pub cwd: PathBuf,
    /// Role skill plus lab standards.
    pub system_prompt: String,
    pub max_turns: Option<u32>,
}

/// A command ready to spawn. The environment is complete: nothing is inherited.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
}

impl CommandSpec {
    /// The full argv, as recorded in the supervisor's launch record.
    pub fn argv(&self) -> Vec<String> {
        std::iter::once(self.program.display().to_string())
            .chain(self.args.iter().cloned())
            .collect()
    }
    pub fn has_args(&self, needle: &[&str]) -> bool {
        self.args.windows(needle.len()).any(|w| w == needle)
    }
}

/// Token counts of one turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl TokenUsage {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }

    /// Tokens that count toward a plan window by default: cache reads are left out.
    pub fn counted(&self) -> u64 {
        self.input + self.output + self.cache_write
    }
}

/// The outcome of one turn (live) or one job (one-shot).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TurnResult {
    pub ok: bool,
    /// The final text of the turn.
    pub text: String,
    pub error: Option<String>,
    pub session_id: Option<String>,
    pub usage: TokenUsage,
    pub duration_ms: Option<u64>,
    /// Context size after the turn, in tokens, when the harness reports it.
    pub context_tokens: Option<u64>,
    pub usage_limit: Option<UsageLimit>,
    /// The harness is logged out or its token can no longer be refreshed, with the reason
    /// (`codex login status` can claim "Logged in" while this is what a real turn sees).
    #[serde(default)]
    pub login_problem: Option<String>,
    /// The model has no such effort level: the run never started, and runs again without one.
    #[serde(default)]
    pub effort_rejected: bool,
}

/// Plan utilization reported by the harness itself (Claude Code's `rate_limit_event`,
/// Codex's `account/rateLimits/updated`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RateInfo {
    pub window: String,
    pub utilization: f64,
    pub resets_at: Option<i64>,
    pub limited: bool,
}

/// Something that happened in a live session.
#[derive(Debug, Clone, PartialEq)]
pub enum LiveEvent {
    /// The harness reported (or confirmed) the session id.
    SessionId(String),
    /// The handshake is done; messages can be delivered.
    Ready,
    TextDelta(String),
    TurnStarted,
    TurnEnded(TurnResult),
    Rate(RateInfo),
    /// Any other output; it counts as a sign of life for hang detection.
    Activity,
    /// The harness reported a fatal protocol error (e.g. resume refused).
    Fatal(String),
}

/// Drives one live session: what to write after spawn, how to send a message, how to read a line.
/// Every method returns the lines to write to the process's stdin, in order.
pub trait LiveProtocol: Send {
    fn start(&mut self) -> Vec<String>;
    fn send(&mut self, text: &str) -> Vec<String>;
    fn on_line(&mut self, line: &str) -> (Vec<LiveEvent>, Vec<String>);
}

/// A login file: where it is in the user's home and where it is mounted read-only in the agent home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginFile {
    pub user_rel: PathBuf,
    pub home_rel: PathBuf,
    /// Copied into the agent home instead of linked read-only: for a login store that doubles as
    /// a writable per-agent database (OpenCode's `opencode.db`). The copy is made once; it then
    /// belongs to the agent, sessions and token refreshes included.
    pub copy: bool,
}

impl LoginFile {
    /// Linked read-only into every agent home.
    pub fn linked(user_rel: impl Into<PathBuf>, home_rel: impl Into<PathBuf>) -> Self {
        LoginFile {
            user_rel: user_rel.into(),
            home_rel: home_rel.into(),
            copy: false,
        }
    }
    /// Copied into every agent home (once; the copy is then the agent's own).
    pub fn copied(user_rel: impl Into<PathBuf>, home_rel: impl Into<PathBuf>) -> Self {
        LoginFile {
            user_rel: user_rel.into(),
            home_rel: home_rel.into(),
            copy: true,
        }
    }
}

/// A file rendered from the lab profile into an agent home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedFile {
    pub home_rel: PathBuf,
    pub contents: String,
}

/// Runs a CLI on the host (model lists, login checks). Faked in tests.
pub trait HostRunner {
    fn run(
        &self,
        program: &Path,
        args: &[&str],
        env: &BTreeMap<String, String>,
    ) -> Result<String, String>;
}

/// Runs a command for real and returns its stdout.
pub struct RealRunner;

impl HostRunner for RealRunner {
    fn run(
        &self,
        program: &Path,
        args: &[&str],
        env: &BTreeMap<String, String>,
    ) -> Result<String, String> {
        let out = std::process::Command::new(program)
            .args(args)
            .envs(env)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("cannot run {}: {e}", program.display()))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "{} {} exited with {}: {}",
                program.display(),
                args.join(" "),
                out.status,
                df_core::redact::redact(err.trim())
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

/// The arguments that say most about a tool call, in order of preference.
const STEP_KEYS: [&str; 15] = [
    "command",
    "CommandLine",
    "cmd",
    "file_path",
    "filePath",
    "path",
    "Path",
    "AbsolutePath",
    "TargetFile",
    "pattern",
    "Pattern",
    "query",
    "Query",
    "url",
    "description",
];

/// Longest step line written to a transcript, in characters.
const STEP_MAX: usize = 200;

/// One transcript line for a tool call: the tool and its most telling argument, on one line,
/// redacted and shortened.
pub fn step_line(tool: &str, input: &serde_json::Value) -> String {
    let arg = match input {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        v => STEP_KEYS
            .iter()
            .find_map(|k| v.get(*k).and_then(serde_json::Value::as_str))
            .map_or_else(|| v.to_string(), str::to_string),
    };
    let arg = arg.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = if arg.is_empty() {
        tool.to_string()
    } else {
        format!("{tool}: {arg}")
    };
    let line = df_core::redact::redact(&line);
    if line.chars().count() > STEP_MAX {
        format!("{}…", line.chars().take(STEP_MAX).collect::<String>())
    } else {
        line
    }
}

/// The adapter interface every harness implements.
pub trait Harness: Send + Sync {
    fn id(&self) -> HarnessId;
    /// The executable name on `PATH`.
    fn binary_name(&self) -> &'static str;
    /// Known native install locations, most preferred first, relative to the user's home.
    fn native_candidates(&self, user_home: &Path) -> Vec<PathBuf>;
    /// Login files to mount read-only in each agent home.
    fn login_files(&self) -> Vec<LoginFile>;
    /// Derives login files the host must stage for the container (default: none). Runs on the
    /// host with the user's home; writes into `stage` and returns the staged files' paths
    /// relative to it (mirroring the `user_rel` of a declared login file, bound read-only like
    /// the rest). Used where the harness's login lives inside a larger per-user store that must
    /// not enter the lab whole.
    fn stage_login(&self, _user_home: &Path, _stage: &Path) -> Result<Vec<PathBuf>, String> {
        Ok(Vec::new())
    }
    /// Hosts and ports the egress proxy must allow for this harness.
    fn egress_hosts(&self) -> Vec<String>;
    /// Checks the login in the user's home. `Err` holds the reason it is unusable.
    fn check_login(&self, user_home: &Path) -> Result<(), String>;
    /// Models the user's plan covers, read from the CLI where it can report them.
    fn list_models(
        &self,
        binary: &Path,
        user_home: &Path,
        runner: &dyn HostRunner,
    ) -> Result<Vec<Model>, String>;
    /// Native config files, rendered from the lab profile, relative to the agent home.
    fn render_profile(&self, profile: &LabProfile, launch: &Launch) -> Vec<RenderedFile>;
    /// The live-session command (Orchestrator, Coordinators).
    fn live_command(
        &self,
        profile: &LabProfile,
        launch: &Launch,
        session: &SessionStart,
    ) -> CommandSpec;
    fn live_protocol(&self, launch: &Launch, session: &SessionStart) -> Box<dyn LiveProtocol>;
    /// The one-shot command (workers). The prompt is the worker's brief.
    fn oneshot_command(&self, profile: &LabProfile, launch: &Launch, prompt: &str) -> CommandSpec;
    fn parse_oneshot(&self, stdout: &str, stderr: &str, exit_code: Option<i32>) -> TurnResult;
    /// The steps (tool calls) one line of a one-shot run's output reports, one short line each.
    /// The Dark Factory writes them to the worker's transcript as they happen, so the one who
    /// started the worker can tell a working worker from a stuck one. The model never sees them.
    fn oneshot_steps(&self, _line: &str) -> Vec<String> {
        Vec::new()
    }
    /// Recognizes this harness's "plan limit reached" error.
    fn detect_usage_limit(&self, text: &str) -> Option<UsageLimit>;
    /// The argv words that put the harness in full-allow mode, for each mode.
    fn full_allow_args(&self, live: bool) -> Vec<&'static str>;
    /// Built-in tools that overlap with the factory and are removed (or, where the harness cannot
    /// remove them, listed as such in `docs/spike.md`).
    fn removed_native_tools(&self) -> Vec<&'static str>;
    /// Whether the harness lets the caller choose a new session's id.
    fn caller_chooses_session_id(&self) -> bool;
}

/// The adapter for a harness id.
pub fn adapter(id: HarnessId) -> Box<dyn Harness> {
    match id {
        HarnessId::ClaudeCode => Box::new(claude::ClaudeCode),
        HarnessId::OpenCode => Box::new(opencode::OpenCode),
        HarnessId::Agy => Box::new(agy::Agy),
        HarnessId::Codex => Box::new(codex::Codex),
    }
}

pub fn all_adapters() -> Vec<Box<dyn Harness>> {
    HarnessId::ALL.into_iter().map(adapter).collect()
}

/// The environment every harness gets: the agent home as `HOME` (so the user's home is never
/// read), XDG dirs inside it, the lab proxy, and nothing inherited from the caller.
pub fn base_env(launch: &Launch) -> BTreeMap<String, String> {
    let home = launch.home.display().to_string();
    let proxy = format!("http://{}", df_core::paths::inside::PROXY_ADDR);
    let mut env = BTreeMap::new();
    let mut set = |k: &str, v: String| {
        env.insert(k.to_string(), v);
    };
    set("HOME", home.clone());
    set("USER", launch.agent.clone());
    set("LOGNAME", launch.agent.clone());
    set("XDG_CONFIG_HOME", format!("{home}/.config"));
    set("XDG_DATA_HOME", format!("{home}/.local/share"));
    set("XDG_STATE_HOME", format!("{home}/.local/state"));
    set("XDG_CACHE_HOME", format!("{home}/.cache"));
    set(
        "PATH",
        format!(
            "{}:/lab/cache/cargo/bin:/usr/local/bin:/usr/bin:/bin",
            df_core::paths::inside::DF_BIN
        ),
    );
    set("LANG", "C.UTF-8".into());
    set("TERM", "dumb".into());
    set("SHELL", "/bin/bash".into());
    set("HTTPS_PROXY", proxy.clone());
    set("HTTP_PROXY", proxy.clone());
    set("https_proxy", proxy.clone());
    set("http_proxy", proxy);
    set("NO_PROXY", "localhost,127.0.0.1".into());
    set("no_proxy", "localhost,127.0.0.1".into());
    set("CARGO_HOME", "/lab/cache/cargo".into());
    // One build cache per project, shared by its worktrees: dependencies compile once per
    // project instead of once per task (a cold iced build takes minutes). Cargo's lock on the
    // directory serializes builds that run at the same time.
    let target = match launch
        .cwd
        .strip_prefix("/lab/projects")
        .ok()
        .and_then(|p| p.components().next())
    {
        Some(project) => format!(
            "/lab/cache/target/{}",
            project.as_os_str().to_string_lossy()
        ),
        None => format!("/lab/cache/target/{}", launch.agent),
    };
    set("CARGO_TARGET_DIR", target);
    set("npm_config_cache", "/lab/cache/npm".into());
    set("PIP_CACHE_DIR", "/lab/cache/pip".into());
    set("GIT_TERMINAL_PROMPT", "0".into());
    set("GIT_CONFIG_GLOBAL", format!("{home}/.gitconfig"));
    set("DF_AGENT", launch.agent.clone());
    set("DF_ROLE", launch.role.as_str().into());
    set("DO_NOT_TRACK", "1".into());
    env
}

/// The gitconfig every agent gets: lab identity, no credential helper, pushes refused locally
/// (outward actions go through `dark-factory broker`).
pub fn gitconfig(agent: &str) -> RenderedFile {
    RenderedFile {
        home_rel: ".gitconfig".into(),
        contents: format!(
            "[user]\n\tname = Dark Factory\n\temail = dark-factory@localhost\n[init]\n\tdefaultBranch = main\n[credential]\n\thelper =\n[push]\n\tdefault = nothing\n[url \"df-broker://\"]\n\tpushInsteadOf = https://\n\tpushInsteadOf = git@\n\tpushInsteadOf = ssh://\n[safe]\n\tdirectory = *\n[df]\n\tagent = {agent}\n"
        ),
    }
}
