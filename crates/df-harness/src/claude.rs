//! Claude Code (`claude`).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::limits;
use crate::{
    CommandSpec, Harness, HarnessId, HostRunner, LabProfile, Launch, LiveEvent, LiveProtocol,
    LoginFile, Model, RateInfo, RenderedFile, SessionStart, TokenUsage, TurnResult, UsageLimit,
    base_env, gitconfig,
};

pub struct ClaudeCode;

/// The only built-in tools agents get: no Agent/Task (subagents), no worktree, cron, todo,
/// plan-mode, web or MCP-resource tools.
pub const TOOLS: &str = "Bash,Read,Edit,Write,Glob,Grep,NotebookEdit";

pub const REMOVED_TOOLS: [&str; 12] = [
    "Agent",
    "Task",
    "EnterWorktree",
    "ExitWorktree",
    "CronCreate",
    "CronDelete",
    "TodoWrite",
    "EnterPlanMode",
    "ExitPlanMode",
    "WebFetch",
    "WebSearch",
    "SendMessage",
];

const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

fn config_dir(launch: &Launch) -> PathBuf {
    launch.home.join(".claude")
}

fn settings_json(profile: &LabProfile) -> Value {
    json!({
        "autoMemoryEnabled": false,
        "autoUpdates": false,
        "includeCoAuthoredBy": profile.settings.attribution,
        "attribution": { "commit": "", "pr": "" },
        "cleanupPeriodDays": 36500,
        "permissions": { "defaultMode": "bypassPermissions" },
        "skipDangerousModePermissionPrompt": true,
        "autoCompactEnabled": profile.settings.compaction_safety_net,
        "spinnerTipsEnabled": false,
        "feedbackSurveyRate": 0,
        "enableAllProjectMcpServers": false,
        "disableAllHooks": true,
        "env": {}
    })
}

fn mcp_json(profile: &LabProfile) -> Value {
    let servers: serde_json::Map<String, Value> = profile
        .settings
        .mcp
        .servers
        .iter()
        .map(|(name, s)| {
            (
                name.clone(),
                json!({"command": s.command, "args": s.args, "env": s.env}),
            )
        })
        .collect();
    json!({ "mcpServers": servers })
}

fn env(launch: &Launch) -> std::collections::BTreeMap<String, String> {
    let mut env = base_env(launch);
    let dir = config_dir(launch).display().to_string();
    for (k, v) in [
        ("CLAUDE_CONFIG_DIR", dir.as_str()),
        ("DISABLE_AUTOUPDATER", "1"),
        ("DISABLE_TELEMETRY", "1"),
        ("DISABLE_ERROR_REPORTING", "1"),
        ("DISABLE_BUG_COMMAND", "1"),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
        ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
        ("CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY", "1"),
        ("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1"),
        ("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1"),
    ] {
        env.insert(k.into(), v.into());
    }
    env
}

/// Flags shared by live and one-shot runs: lab config only, full allow, tools trimmed.
fn common_args(launch: &Launch) -> Vec<String> {
    let dir = config_dir(launch);
    let mut a: Vec<String> = vec!["-p".into(), "--model".into(), launch.model.clone()];
    if let Some(e) = &launch.effort {
        a.extend(["--effort".into(), e.clone()]);
    }
    a.extend([
        "--dangerously-skip-permissions".into(),
        "--setting-sources".into(),
        String::new(),
        "--settings".into(),
        dir.join("settings.json").display().to_string(),
        "--strict-mcp-config".into(),
        "--mcp-config".into(),
        dir.join("df-mcp.json").display().to_string(),
        "--disable-slash-commands".into(),
        "--append-system-prompt".into(),
        launch.system_prompt.clone(),
        "--tools".into(),
        TOOLS.into(),
    ]);
    a
}

/// Sum of the input side of a usage object: the context the model saw.
fn context_of(usage: &Value) -> Option<u64> {
    let g = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
    let total = g("input_tokens") + g("cache_creation_input_tokens") + g("cache_read_input_tokens");
    (total > 0).then_some(total + g("output_tokens"))
}

fn usage_of(usage: &Value) -> TokenUsage {
    let g = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
    TokenUsage {
        input: g("input_tokens"),
        output: g("output_tokens"),
        cache_read: g("cache_read_input_tokens"),
        cache_write: g("cache_creation_input_tokens"),
    }
}

/// Parses a `{"type":"result",...}` object (one-shot output and the end of a live turn).
pub fn parse_result(v: &Value) -> TurnResult {
    let is_error = v.get("is_error").and_then(Value::as_bool).unwrap_or(true)
        || v.get("subtype").and_then(Value::as_str) != Some("success");
    let text = v
        .get("result")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let usage = v.get("usage").cloned().unwrap_or(Value::Null);
    let usage_limit = if is_error {
        ClaudeCode.detect_usage_limit(&text)
    } else {
        None
    };
    let error = is_error.then(|| {
        let subtype = v.get("subtype").and_then(Value::as_str).unwrap_or("error");
        if text.is_empty() {
            subtype.to_string()
        } else {
            format!(
                "{subtype}: {}",
                df_core::redact::redact(&text)
                    .chars()
                    .take(500)
                    .collect::<String>()
            )
        }
    });
    TurnResult {
        ok: !is_error,
        text,
        error,
        session_id: v
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        usage: usage_of(&usage),
        duration_ms: v.get("duration_ms").and_then(Value::as_u64),
        context_tokens: context_of(&usage),
        usage_limit,
        login_problem: None,
        effort_rejected: false,
    }
}

impl Harness for ClaudeCode {
    fn id(&self) -> HarnessId {
        HarnessId::ClaudeCode
    }
    fn binary_name(&self) -> &'static str {
        "claude"
    }
    fn native_candidates(&self, home: &Path) -> Vec<PathBuf> {
        vec![
            home.join(".local/bin/claude"),
            home.join(".claude/local/claude"),
        ]
    }
    fn login_files(&self) -> Vec<LoginFile> {
        vec![LoginFile::linked(
            ".claude/.credentials.json",
            ".claude/.credentials.json",
        )]
    }
    fn egress_hosts(&self) -> Vec<String> {
        [
            "api.anthropic.com:443",
            "claude.ai:443",
            "platform.claude.com:443",
        ]
        .map(String::from)
        .to_vec()
    }
    fn check_login(&self, home: &Path) -> Result<(), String> {
        let path = home.join(".claude/.credentials.json");
        let text = std::fs::read_to_string(&path).map_err(|_| {
            format!(
                "no Claude Code login at {}; run `claude` and log in",
                path.display()
            )
        })?;
        let v: Value = serde_json::from_str(&text)
            .map_err(|_| format!("{} is not valid JSON", path.display()))?;
        let oauth = v
            .get("claudeAiOauth")
            .ok_or("Claude Code is not logged in with a subscription (no claudeAiOauth login)")?;
        if oauth
            .get("refreshToken")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            return Err(
                "the Claude Code subscription login has no refresh token; log in again".into(),
            );
        }
        Ok(())
    }
    fn list_models(
        &self,
        _binary: &Path,
        _home: &Path,
        _runner: &dyn HostRunner,
    ) -> Result<Vec<Model>, String> {
        // Claude Code has no list command; its aliases always map to the plan's current models.
        Ok(["opus", "sonnet", "haiku", "fable"]
            .into_iter()
            .map(|m| Model::new(m, &EFFORTS))
            .collect())
    }
    fn render_profile(&self, profile: &LabProfile, launch: &Launch) -> Vec<RenderedFile> {
        vec![
            RenderedFile {
                home_rel: ".claude/settings.json".into(),
                contents: serde_json::to_string_pretty(&settings_json(profile)).unwrap() + "\n",
            },
            RenderedFile {
                home_rel: ".claude/df-mcp.json".into(),
                contents: serde_json::to_string_pretty(&mcp_json(profile)).unwrap() + "\n",
            },
            gitconfig(&launch.agent),
        ]
    }
    fn live_command(
        &self,
        _profile: &LabProfile,
        launch: &Launch,
        session: &SessionStart,
    ) -> CommandSpec {
        let mut args = common_args(launch);
        args.extend([
            "--input-format".into(),
            "stream-json".into(),
            "--output-format".into(),
            "stream-json".into(),
            "--verbose".into(),
        ]);
        match session {
            SessionStart::New { id } => args.extend(["--session-id".into(), id.clone()]),
            SessionStart::Resume { id } => args.extend(["--resume".into(), id.clone()]),
        }
        CommandSpec {
            program: launch.program.clone(),
            args,
            env: env(launch),
            cwd: launch.cwd.clone(),
        }
    }
    fn live_protocol(&self, _launch: &Launch, session: &SessionStart) -> Box<dyn LiveProtocol> {
        Box::new(StreamJson {
            session: session.id().to_string(),
        })
    }
    fn oneshot_command(&self, _profile: &LabProfile, launch: &Launch, prompt: &str) -> CommandSpec {
        let mut args = common_args(launch);
        // Streamed, so each tool call can be logged as it happens; the last line is the result.
        args.extend([
            "--output-format".into(),
            "stream-json".into(),
            "--verbose".into(),
            "--no-session-persistence".into(),
        ]);
        if let Some(n) = launch.max_turns {
            args.extend(["--max-turns".into(), n.to_string()]);
        }
        // `--tools` is variadic: the prompt must follow `--`.
        args.extend(["--".into(), prompt.to_string()]);
        CommandSpec {
            program: launch.program.clone(),
            args,
            env: env(launch),
            cwd: launch.cwd.clone(),
        }
    }
    fn parse_oneshot(&self, stdout: &str, stderr: &str, exit_code: Option<i32>) -> TurnResult {
        let parsed = stdout
            .lines()
            .rev()
            .find_map(|l| {
                serde_json::from_str::<Value>(l.trim())
                    .ok()
                    .filter(|v| v.get("type").and_then(Value::as_str) == Some("result"))
            })
            .or_else(|| serde_json::from_str::<Value>(stdout.trim()).ok());
        match parsed {
            Some(v) => parse_result(&v),
            None => {
                let err = if stderr.trim().is_empty() {
                    stdout
                } else {
                    stderr
                };
                TurnResult {
                    ok: false,
                    error: Some(format!(
                        "claude exited {} without a result: {}",
                        exit_code.map_or("by signal".into(), |c| format!("with {c}")),
                        df_core::redact::redact(err.trim())
                            .chars()
                            .take(500)
                            .collect::<String>()
                    )),
                    usage_limit: self.detect_usage_limit(err),
                    ..Default::default()
                }
            }
        }
    }
    fn oneshot_steps(&self, line: &str) -> Vec<String> {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
            return Vec::new();
        };
        if v.get("type").and_then(Value::as_str) != Some("assistant") {
            return Vec::new();
        }
        v.pointer("/message/content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
            .map(|b| {
                crate::step_line(
                    b.get("name").and_then(Value::as_str).unwrap_or("tool"),
                    &b["input"],
                )
            })
            .collect()
    }
    fn detect_usage_limit(&self, text: &str) -> Option<UsageLimit> {
        limits::detect(text, chrono::Utc::now())
    }
    fn full_allow_args(&self, _live: bool) -> Vec<&'static str> {
        vec!["--dangerously-skip-permissions"]
    }
    fn removed_native_tools(&self) -> Vec<&'static str> {
        REMOVED_TOOLS.to_vec()
    }
    fn caller_chooses_session_id(&self) -> bool {
        true
    }
}

/// Claude Code's stream-json live protocol.
pub struct StreamJson {
    session: String,
}

impl LiveProtocol for StreamJson {
    fn start(&mut self) -> Vec<String> {
        Vec::new()
    }
    fn send(&mut self, text: &str) -> Vec<String> {
        vec![json!({"type": "user", "message": {"role": "user", "content": text}}).to_string()]
    }
    fn on_line(&mut self, line: &str) -> (Vec<LiveEvent>, Vec<String>) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return (vec![LiveEvent::Activity], Vec::new());
        };
        let mut events = Vec::new();
        match v.get("type").and_then(Value::as_str) {
            Some("system") if v.get("subtype").and_then(Value::as_str) == Some("init") => {
                if let Some(id) = v.get("session_id").and_then(Value::as_str) {
                    self.session = id.to_string();
                    events.push(LiveEvent::SessionId(id.to_string()));
                }
                events.push(LiveEvent::TurnStarted);
            }
            Some("assistant") => {
                let content = v.pointer("/message/content").and_then(Value::as_array);
                for c in content.into_iter().flatten() {
                    if let Some(t) = c.get("text").and_then(Value::as_str) {
                        events.push(LiveEvent::TextDelta(t.to_string()));
                    }
                }
                if events.is_empty() {
                    events.push(LiveEvent::Activity);
                }
            }
            Some("rate_limit_event") => {
                let info = v.get("rate_limit_info").cloned().unwrap_or(Value::Null);
                let windows = info.get("unifiedWindows").and_then(Value::as_object);
                for (name, w) in windows.into_iter().flatten() {
                    events.push(LiveEvent::Rate(RateInfo {
                        window: name.clone(),
                        utilization: w.get("utilization").and_then(Value::as_f64).unwrap_or(0.0),
                        resets_at: w.get("resetsAt").and_then(Value::as_i64),
                        limited: w.get("status").and_then(Value::as_str) == Some("rejected"),
                    }));
                }
                if events.is_empty() {
                    events.push(LiveEvent::Rate(RateInfo {
                        window: info
                            .get("rateLimitType")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                            .into(),
                        utilization: 0.0,
                        resets_at: info.get("resetsAt").and_then(Value::as_i64),
                        limited: info.get("status").and_then(Value::as_str) == Some("rejected"),
                    }));
                }
            }
            Some("result") => {
                let mut r = parse_result(&v);
                if r.session_id.is_none() {
                    r.session_id = Some(self.session.clone());
                }
                events.push(LiveEvent::TurnEnded(r));
            }
            _ => events.push(LiveEvent::Activity),
        }
        (events, Vec::new())
    }
}
