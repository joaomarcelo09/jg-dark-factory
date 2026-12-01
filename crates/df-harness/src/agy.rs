//! Antigravity (`agy`).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::limits;
use crate::{
    CommandSpec, Harness, HarnessId, HostRunner, LabProfile, Launch, LiveEvent, LiveProtocol,
    LoginFile, Model, RenderedFile, SessionStart, TokenUsage, TurnResult, UsageLimit, base_env,
    gitconfig,
};

pub struct Agy;

/// agy 1.5.18 cannot remove these by config (see docs/spike.md); they are denied in the rendered
/// settings, forbidden by the lab standards, and checked for after each run.
pub const UNREMOVABLE_TOOLS: [&str; 8] = [
    "invoke_subagent",
    "define_subagent",
    "manage_subagents",
    "browser_subagent",
    "schedule",
    "manage_task",
    "delete_knowledge",
    "run_workflow",
];

fn settings(profile: &LabProfile) -> Value {
    let _ = profile;
    json!({
        "enableTerminalSandbox": false,
        "showFeedbackSurvey": false,
        "permissions": { "deny": UNREMOVABLE_TOOLS }
    })
}

fn settings_path(launch: &Launch) -> PathBuf {
    launch.home.join(".gemini/antigravity-cli/df-settings.json")
}

fn args(launch: &Launch) -> Vec<String> {
    let mut a = vec![
        "--model".to_string(),
        launch.model.clone(),
        "--dangerously-skip-permissions".into(),
        "--disable-slash-commands".into(),
        "--settings".into(),
        settings_path(launch).display().to_string(),
    ];
    if let Some(e) = &launch.effort {
        a.extend(["--effort".into(), e.clone()]);
    }
    a
}

/// agy has no system-prompt flag: the role instructions open the first message of a session.
pub fn with_instructions(system_prompt: &str, text: &str) -> String {
    format!("<lab-instructions>\n{system_prompt}\n</lab-instructions>\n\n{text}")
}

fn parse_usage(v: &Value) -> TokenUsage {
    let g = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    TokenUsage {
        input: g("input_tokens"),
        output: g("output_tokens") + g("thinking_tokens"),
        cache_read: g("cache_read_tokens"),
        cache_write: 0,
    }
}

pub fn parse_result(r: &Value) -> TurnResult {
    let ok = r.get("status").and_then(Value::as_str) == Some("SUCCESS");
    let text = r
        .get("response")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim_end()
        .to_string();
    let err = r
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let usage = r.get("usage").cloned().unwrap_or(Value::Null);
    let u = parse_usage(&usage);
    TurnResult {
        ok,
        text,
        error: (!ok).then(|| {
            if err.is_empty() {
                "agy turn ended with status ERROR".to_string()
            } else {
                df_core::redact::redact(&err)
            }
        }),
        session_id: r
            .get("conversation_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        usage: u,
        duration_ms: r
            .get("duration_seconds")
            .and_then(Value::as_f64)
            .map(|s| (s * 1000.0) as u64),
        context_tokens: (u.input > 0).then_some(u.input + u.cache_read + u.output),
        usage_limit: if ok {
            None
        } else {
            Agy.detect_usage_limit(&err)
        },
        login_problem: None,
        effort_rejected: false,
    }
}

impl Harness for Agy {
    fn id(&self) -> HarnessId {
        HarnessId::Agy
    }
    fn binary_name(&self) -> &'static str {
        "agy"
    }
    fn native_candidates(&self, home: &Path) -> Vec<PathBuf> {
        vec![
            home.join(".local/bin/agy"),
            home.join(".gemini/antigravity-cli/bin/agy"),
        ]
    }
    fn login_files(&self) -> Vec<LoginFile> {
        vec![LoginFile::linked(
            ".gemini/antigravity-cli/antigravity-oauth-token",
            ".gemini/antigravity-cli/antigravity-oauth-token",
        )]
    }
    fn egress_hosts(&self) -> Vec<String> {
        [
            "cloudcode-pa.googleapis.com:443",
            "daily-cloudcode-pa.googleapis.com:443",
            "oauth2.googleapis.com:443",
            "www.googleapis.com:443",
            "antigravity.google:443",
        ]
        .map(String::from)
        .to_vec()
    }
    fn check_login(&self, home: &Path) -> Result<(), String> {
        let p = home.join(".gemini/antigravity-cli/antigravity-oauth-token");
        match std::fs::metadata(&p) {
            Ok(m) if m.len() > 0 => Ok(()),
            Ok(_) => Err(format!("{} is empty; run `agy` and log in", p.display())),
            Err(_) => Err(format!(
                "no Antigravity login at {}; run `agy` and log in",
                p.display()
            )),
        }
    }
    fn list_models(
        &self,
        binary: &Path,
        _home: &Path,
        runner: &dyn HostRunner,
    ) -> Result<Vec<Model>, String> {
        let out = runner.run(binary, &["models"], &Default::default())?;
        Ok(parse_models(&out))
    }
    fn render_profile(&self, profile: &LabProfile, launch: &Launch) -> Vec<RenderedFile> {
        vec![
            RenderedFile {
                home_rel: ".gemini/antigravity-cli/df-settings.json".into(),
                contents: serde_json::to_string_pretty(&settings(profile)).unwrap() + "\n",
            },
            // An empty MCP config: agy reads only this one, in the agent home.
            RenderedFile {
                home_rel: ".gemini/config/mcp_config.json".into(),
                contents: serde_json::to_string_pretty(
                    &json!({"mcpServers": profile.settings.mcp.servers}),
                )
                .unwrap()
                    + "\n",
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
        let mut a = args(launch);
        a.extend([
            "--input-format".into(),
            "stream-json".into(),
            "--output-format".into(),
            "stream-json".into(),
        ]);
        if let SessionStart::Resume { id } = session {
            a.extend(["--conversation".into(), id.clone()]);
        }
        // `-p` takes a value: it must come last, as `--print=`, or it swallows the next flag.
        a.push("--print=".into());
        CommandSpec {
            program: launch.program.clone(),
            args: a,
            env: base_env(launch),
            cwd: launch.cwd.clone(),
        }
    }
    fn live_protocol(&self, launch: &Launch, session: &SessionStart) -> Box<dyn LiveProtocol> {
        Box::new(AgyStream {
            preamble: matches!(session, SessionStart::New { .. })
                .then(|| launch.system_prompt.clone()),
        })
    }
    fn oneshot_command(&self, _profile: &LabProfile, launch: &Launch, prompt: &str) -> CommandSpec {
        let mut a = args(launch);
        // Streamed, so each tool call can be logged as it happens; the last line is the result.
        a.extend(["--output-format".into(), "stream-json".into()]);
        a.push(format!(
            "--print={}",
            with_instructions(&launch.system_prompt, prompt)
        ));
        CommandSpec {
            program: launch.program.clone(),
            args: a,
            env: base_env(launch),
            cwd: launch.cwd.clone(),
        }
    }
    fn parse_oneshot(&self, stdout: &str, stderr: &str, exit_code: Option<i32>) -> TurnResult {
        let found = stdout.lines().rev().find_map(|l| {
            let v: Value = serde_json::from_str(l.trim()).ok()?;
            v.get("result")
                .cloned()
                .or_else(|| v.get("status").is_some().then_some(v))
        });
        match found {
            Some(r) => parse_result(&r),
            None => TurnResult {
                ok: false,
                error: Some(format!(
                    "agy exited {} without a result: {}",
                    exit_code.map_or("by signal".into(), |c| format!("with {c}")),
                    df_core::redact::redact(stderr.trim())
                        .chars()
                        .take(500)
                        .collect::<String>()
                )),
                usage_limit: self.detect_usage_limit(stderr),
                ..Default::default()
            },
        }
    }
    fn oneshot_steps(&self, line: &str) -> Vec<String> {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
            return Vec::new();
        };
        let s = &v["step_update"];
        // A tool step is reported when it starts (ACTIVE) and again when it is DONE.
        if v.get("event").and_then(Value::as_str) != Some("step_update")
            || s.get("step_type").and_then(Value::as_str) != Some("tool")
            || s.get("state").and_then(Value::as_str) != Some("ACTIVE")
        {
            return Vec::new();
        }
        let tool = s.get("tool_name").and_then(Value::as_str).unwrap_or("tool");
        vec![crate::step_line(tool, &s["tool_info"]["parameters"])]
    }
    fn detect_usage_limit(&self, text: &str) -> Option<UsageLimit> {
        limits::detect(text, chrono::Utc::now())
    }
    fn full_allow_args(&self, _live: bool) -> Vec<&'static str> {
        vec!["--dangerously-skip-permissions"]
    }
    fn removed_native_tools(&self) -> Vec<&'static str> {
        UNREMOVABLE_TOOLS.to_vec()
    }
    fn caller_chooses_session_id(&self) -> bool {
        false
    }
}

/// Parses `agy models` (`<id>\t<name>` per line; the effort is part of the id).
pub fn parse_models(out: &str) -> Vec<Model> {
    out.lines()
        .filter_map(|l| {
            let mut parts = l.splitn(2, '\t');
            let id = parts.next()?.trim();
            let name = parts.next()?.trim();
            (!id.is_empty() && !id.contains(' ')).then(|| Model {
                id: id.into(),
                name: name.into(),
                efforts: Vec::new(),
            })
        })
        .collect()
}

/// agy 1.5.18 cannot remove its subagent, schedule and knowledge tools (see `docs/spike.md`).
/// They are denied in the rendered settings and forbidden by the lab standards; when an agent
/// uses one anyway, everything it creates lands under
/// `~/.gemini/antigravity-cli/brain/<conversation-id>/` — a **clean run never creates that
/// directory at all** (its sessions live under `conversations/`). This scan, run by `df-init`
/// after every agy turn, reports what it finds:
///
/// - `brain/<id>/<name>.md` — a knowledge entry;
/// - `brain/<id>/.system_generated/tasks/*` — a scheduled background task.
pub fn forbidden_state_created(home: &Path) -> Vec<String> {
    let brain = home.join(".gemini/antigravity-cli/brain");
    let mut found = Vec::new();
    let Ok(convs) = std::fs::read_dir(&brain) else {
        return found;
    };
    for conv in convs.flatten() {
        let dir = conv.path();
        let rel = format!("brain/{}", conv.file_name().to_string_lossy());
        let knowledge = std::fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| {
                        let n = e.file_name();
                        let n = n.to_string_lossy();
                        !n.starts_with('.')
                            && n.ends_with(".md")
                            && !n.ends_with(".md.metadata.json")
                    })
                    .count()
            })
            .unwrap_or(0);
        if knowledge > 0 {
            found.push(format!("{rel}: knowledge entries ({knowledge})"));
        }
        let tasks = dir.join(".system_generated/tasks");
        if let Ok(ts) = std::fs::read_dir(&tasks) {
            let n = ts.flatten().count();
            if n > 0 {
                found.push(format!("{rel}: scheduled background tasks ({n})"));
            }
        }
    }
    found.sort();
    found
}

/// agy's stream-json live protocol: `{"event":"user","message":{"content":..}}` in,
/// `init` / `step_update` / `result` events out.
pub struct AgyStream {
    preamble: Option<String>,
}

impl LiveProtocol for AgyStream {
    fn start(&mut self) -> Vec<String> {
        Vec::new()
    }
    fn send(&mut self, text: &str) -> Vec<String> {
        let content = match self.preamble.take() {
            Some(p) => with_instructions(&p, text),
            None => text.to_string(),
        };
        vec![json!({"event": "user", "message": {"content": content}}).to_string()]
    }
    fn on_line(&mut self, line: &str) -> (Vec<LiveEvent>, Vec<String>) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return (vec![LiveEvent::Activity], Vec::new());
        };
        let ev = match v.get("event").and_then(Value::as_str) {
            Some("init") => match v.get("conversation_id").and_then(Value::as_str) {
                Some(id) => vec![LiveEvent::SessionId(id.to_string()), LiveEvent::Ready],
                None => vec![LiveEvent::Ready],
            },
            Some("step_update") => {
                let s = &v["step_update"];
                match s.get("text_delta").and_then(Value::as_str) {
                    Some(t)
                        if s.get("step_type").and_then(Value::as_str) == Some("agent_response") =>
                    {
                        vec![LiveEvent::TextDelta(t.to_string())]
                    }
                    _ if s.get("step_type").and_then(Value::as_str) == Some("user_input") => {
                        vec![LiveEvent::TurnStarted]
                    }
                    _ => vec![LiveEvent::Activity],
                }
            }
            Some("result") => vec![LiveEvent::TurnEnded(parse_result(&v["result"]))],
            _ => vec![LiveEvent::Activity],
        };
        (ev, Vec::new())
    }
}
