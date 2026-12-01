//! Codex (`codex`), on a ChatGPT subscription login.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::limits;
use crate::{
    CommandSpec, Harness, HarnessId, HostRunner, LabProfile, Launch, LiveEvent, LiveProtocol,
    LoginFile, Model, RateInfo, RenderedFile, SessionStart, TokenUsage, TurnResult, UsageLimit,
    base_env, gitconfig,
};

pub struct Codex;

/// Codex features that overlap with the factory or reach outside the lab: removed.
pub const DISABLED_FEATURES: [&str; 10] = [
    "multi_agent",
    "memories",
    "apps",
    "plugins",
    "hooks",
    "browser_use",
    "computer_use",
    "image_generation",
    "in_app_browser",
    "goals",
];

fn codex_home(launch: &Launch) -> PathBuf {
    launch.home.join(".codex")
}

fn toml_str(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

/// `config.toml` in `CODEX_HOME`, rendered from the lab profile.
fn config_toml(profile: &LabProfile) -> String {
    let mut s = String::new();
    s.push_str("# Rendered from the Dark Factory lab profile. Do not edit.\n");
    s.push_str("approval_policy = \"never\"\n");
    s.push_str("sandbox_mode = \"danger-full-access\"\n");
    s.push_str("check_for_update_on_startup = false\n");
    s.push_str("hide_agent_reasoning = false\n");
    s.push_str("project_doc_max_bytes = 65536\n");
    s.push_str("cli_auth_credentials_store = \"file\"\n");
    s.push_str("\n[analytics]\nenabled = false\n");
    s.push_str("\n[feedback]\nenabled = false\n");
    s.push_str("\n[history]\npersistence = \"none\"\n");
    s.push_str("\n[features]\n");
    for f in DISABLED_FEATURES {
        s.push_str(&format!("{f} = false\n"));
    }
    s.push_str("\n[mcp_servers]\n");
    for (name, srv) in &profile.settings.mcp.servers {
        s.push_str(&format!(
            "\n[mcp_servers.{name}]\ncommand = {}\nargs = [{}]\n",
            toml_str(&srv.command),
            srv.args
                .iter()
                .map(|a| toml_str(a))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    s
}

fn env(launch: &Launch) -> std::collections::BTreeMap<String, String> {
    let mut env = base_env(launch);
    env.insert(
        "CODEX_HOME".into(),
        codex_home(launch).display().to_string(),
    );
    env
}

fn feature_args() -> Vec<String> {
    DISABLED_FEATURES
        .iter()
        .flat_map(|f| ["--disable".to_string(), f.to_string()])
        .collect()
}

fn instructions_arg(launch: &Launch) -> String {
    format!("developer_instructions={}", toml_str(&launch.system_prompt))
}

fn turn_error(turn: &Value) -> Option<(String, bool)> {
    let err = turn.get("error").filter(|e| !e.is_null())?;
    let msg = err
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("turn failed")
        .to_string();
    let limited = err.get("codexErrorInfo").and_then(Value::as_str) == Some("usageLimitExceeded");
    Some((msg, limited))
}

/// A stored token that can no longer be refreshed is a login problem, with its reason, not a
/// generic failure: `codex login status` still reports "Logged in", so only a real turn sees it.
pub fn login_problem(text: &str) -> Option<String> {
    let t = text.to_ascii_lowercase();
    let dead_token = t.contains("could not be refreshed") || t.contains("failed to refresh");
    let signed_out = t.contains("log in again")
        || t.contains("log out and sign in")
        || t.contains("not logged in");
    (dead_token || signed_out).then(|| {
        format!(
            "codex is not logged in ({}); run `codex login` and try again",
            df_core::redact::redact(text)
                .chars()
                .take(300)
                .collect::<String>()
                .trim_end()
        )
    })
}

impl Harness for Codex {
    fn id(&self) -> HarnessId {
        HarnessId::Codex
    }
    fn binary_name(&self) -> &'static str {
        "codex"
    }
    fn native_candidates(&self, home: &Path) -> Vec<PathBuf> {
        vec![home.join(".local/bin/codex"), home.join(".codex/bin/codex")]
    }
    fn login_files(&self) -> Vec<LoginFile> {
        vec![LoginFile::linked(".codex/auth.json", ".codex/auth.json")]
    }
    fn egress_hosts(&self) -> Vec<String> {
        [
            "chatgpt.com:443",
            "auth.openai.com:443",
            "ab.chatgpt.com:443",
        ]
        .map(String::from)
        .to_vec()
    }
    fn check_login(&self, home: &Path) -> Result<(), String> {
        let p = home.join(".codex/auth.json");
        let text = std::fs::read_to_string(&p)
            .map_err(|_| format!("no Codex login at {}; run `codex login`", p.display()))?;
        let v: Value = serde_json::from_str(&text)
            .map_err(|_| format!("{} is not valid JSON", p.display()))?;
        if v.get("tokens").is_none_or(Value::is_null) {
            return Err("Codex is not logged in with a ChatGPT subscription (API-key logins are not used); run `codex login`".into());
        }
        Ok(())
    }
    fn list_models(
        &self,
        _binary: &Path,
        home: &Path,
        _runner: &dyn HostRunner,
    ) -> Result<Vec<Model>, String> {
        let p = home.join(".codex/models_cache.json");
        let text = std::fs::read_to_string(&p).map_err(|_| {
            format!(
                "Codex has no model list yet at {}; run `codex` once to fetch it",
                p.display()
            )
        })?;
        parse_models(&text)
    }
    fn render_profile(&self, profile: &LabProfile, launch: &Launch) -> Vec<RenderedFile> {
        vec![
            RenderedFile {
                home_rel: ".codex/config.toml".into(),
                contents: config_toml(profile),
            },
            gitconfig(&launch.agent),
        ]
    }
    fn live_command(
        &self,
        _profile: &LabProfile,
        launch: &Launch,
        _session: &SessionStart,
    ) -> CommandSpec {
        let mut args = vec!["app-server".to_string()];
        args.extend(feature_args());
        args.extend([
            "-c".into(),
            "approval_policy=\"never\"".into(),
            "-c".into(),
            "sandbox_mode=\"danger-full-access\"".into(),
            "-c".into(),
            instructions_arg(launch),
        ]);
        CommandSpec {
            program: launch.program.clone(),
            args,
            env: env(launch),
            cwd: launch.cwd.clone(),
        }
    }
    fn live_protocol(&self, launch: &Launch, session: &SessionStart) -> Box<dyn LiveProtocol> {
        Box::new(AppServer::new(launch, session))
    }
    fn oneshot_command(&self, _profile: &LabProfile, launch: &Launch, prompt: &str) -> CommandSpec {
        let mut args = vec![
            "exec".to_string(),
            "--json".into(),
            "--skip-git-repo-check".into(),
            "--ephemeral".into(),
        ];
        args.extend(feature_args());
        args.extend([
            "--dangerously-bypass-approvals-and-sandbox".into(),
            "-m".into(),
            launch.model.clone(),
        ]);
        if let Some(e) = &launch.effort {
            args.extend([
                "-c".into(),
                format!("model_reasoning_effort={}", toml_str(e)),
            ]);
        }
        args.extend([
            "-c".into(),
            instructions_arg(launch),
            "--".into(),
            prompt.to_string(),
        ]);
        CommandSpec {
            program: launch.program.clone(),
            args,
            env: env(launch),
            cwd: launch.cwd.clone(),
        }
    }
    fn parse_oneshot(&self, stdout: &str, stderr: &str, exit_code: Option<i32>) -> TurnResult {
        let mut r = TurnResult::default();
        let mut text = String::new();
        let mut error = None;
        let mut completed = false;
        for line in stdout.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            match v.get("type").and_then(Value::as_str) {
                Some("thread.started") => {
                    r.session_id = v
                        .get("thread_id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                }
                Some("item.completed")
                    if v.pointer("/item/type").and_then(Value::as_str) == Some("agent_message") =>
                {
                    text = v
                        .pointer("/item/text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                }
                Some("turn.completed") => {
                    completed = true;
                    let u = &v["usage"];
                    let g = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                    r.usage = TokenUsage {
                        input: g("input_tokens").saturating_sub(g("cached_input_tokens")),
                        output: g("output_tokens"),
                        cache_read: g("cached_input_tokens"),
                        cache_write: 0,
                    };
                    r.context_tokens = Some(g("input_tokens") + g("output_tokens"));
                }
                Some("turn.failed") | Some("error") => {
                    let m = v
                        .pointer("/error/message")
                        .or_else(|| v.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or("turn failed");
                    error = Some(m.to_string());
                }
                _ => {}
            }
        }
        r.text = text;
        r.ok = completed && error.is_none() && exit_code == Some(0);
        if !r.ok {
            let detail = error.unwrap_or_else(|| stderr.trim().to_string());
            r.usage_limit = self.detect_usage_limit(&detail);
            r.login_problem = login_problem(&detail);
            r.error = Some(format!(
                "codex exec failed (exit {}): {}",
                exit_code.map_or("signal".into(), |c| c.to_string()),
                df_core::redact::redact(&detail)
                    .chars()
                    .take(500)
                    .collect::<String>()
            ));
        }
        r
    }
    fn oneshot_steps(&self, line: &str) -> Vec<String> {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
            return Vec::new();
        };
        let item = &v["item"];
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
        // Commands and tool calls are logged when they start; file edits only exist once done.
        match (v.get("type").and_then(Value::as_str), kind) {
            (Some("item.started"), "command_execution") => {
                vec![crate::step_line("shell", &item["command"])]
            }
            (Some("item.started"), "mcp_tool_call") => vec![crate::step_line(
                item.get("tool").and_then(Value::as_str).unwrap_or("tool"),
                &item["arguments"],
            )],
            (Some("item.started"), "web_search") => {
                vec![crate::step_line("web_search", &item["query"])]
            }
            (Some("item.completed"), "file_change") => {
                let paths: Vec<&str> = item["changes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c.get("path").and_then(Value::as_str))
                    .collect();
                vec![crate::step_line("edit", &Value::String(paths.join(", ")))]
            }
            _ => Vec::new(),
        }
    }
    fn detect_usage_limit(&self, text: &str) -> Option<UsageLimit> {
        limits::detect(text, chrono::Utc::now())
    }
    fn full_allow_args(&self, live: bool) -> Vec<&'static str> {
        if live {
            vec![
                "approval_policy=\"never\"",
                "sandbox_mode=\"danger-full-access\"",
            ]
        } else {
            vec!["--dangerously-bypass-approvals-and-sandbox"]
        }
    }
    fn removed_native_tools(&self) -> Vec<&'static str> {
        DISABLED_FEATURES.to_vec()
    }
    fn caller_chooses_session_id(&self) -> bool {
        false
    }
}

/// Parses `models_cache.json`: listed models only, with their reasoning levels.
pub fn parse_models(text: &str) -> Result<Vec<Model>, String> {
    let v: Value = serde_json::from_str(text)
        .map_err(|e| format!("Codex model cache is not valid JSON: {e}"))?;
    let models = v
        .get("models")
        .and_then(Value::as_array)
        .ok_or("Codex model cache has no models")?;
    Ok(models
        .iter()
        .filter(|m| {
            m.get("visibility")
                .and_then(Value::as_str)
                .unwrap_or("list")
                == "list"
        })
        .filter_map(|m| {
            let id = m
                .get("slug")
                .or_else(|| m.get("id"))
                .and_then(Value::as_str)?;
            let efforts = m
                .get("supported_reasoning_levels")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|e| {
                            e.get("effort")
                                .or(Some(e))
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(Model {
                id: id.into(),
                name: m
                    .get("display_name")
                    .and_then(Value::as_str)
                    .unwrap_or(id)
                    .into(),
                efforts,
            })
        })
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Initializing,
    Opening,
    Ready,
}

/// Codex's live protocol: `codex app-server` JSON-RPC over stdio.
pub struct AppServer {
    state: State,
    next_id: u64,
    open_id: u64,
    cwd: String,
    model: String,
    effort: Option<String>,
    resume: Option<String>,
    thread: Option<String>,
    queued: Vec<String>,
    text: String,
    usage: TokenUsage,
    context: Option<u64>,
}

impl AppServer {
    pub fn new(launch: &Launch, session: &SessionStart) -> Self {
        AppServer {
            state: State::Initializing,
            next_id: 1,
            open_id: 0,
            cwd: launch.cwd.display().to_string(),
            model: launch.model.clone(),
            effort: launch.effort.clone(),
            resume: match session {
                SessionStart::Resume { id } => Some(id.clone()),
                SessionStart::New { .. } => None,
            },
            thread: None,
            queued: Vec::new(),
            text: String::new(),
            usage: TokenUsage::default(),
            context: None,
        }
    }
    fn request(&mut self, method: &str, params: Value) -> (u64, String) {
        let id = self.next_id;
        self.next_id += 1;
        (
            id,
            json!({"id": id, "method": method, "params": params}).to_string(),
        )
    }
    fn turn(&mut self, text: &str) -> String {
        let mut params = json!({"threadId": self.thread.clone().unwrap_or_default(), "input": [{"type": "text", "text": text}]});
        if let Some(e) = &self.effort {
            params["effort"] = json!(e);
        }
        self.request("turn/start", params).1
    }
}

impl LiveProtocol for AppServer {
    fn start(&mut self) -> Vec<String> {
        vec![self.request("initialize", json!({"clientInfo": {"name": "dark-factory", "version": env!("CARGO_PKG_VERSION")}})).1]
    }
    fn send(&mut self, text: &str) -> Vec<String> {
        if self.state == State::Ready {
            vec![self.turn(text)]
        } else {
            self.queued.push(text.to_string());
            Vec::new()
        }
    }
    fn on_line(&mut self, line: &str) -> (Vec<LiveEvent>, Vec<String>) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return (vec![LiveEvent::Activity], Vec::new());
        };
        let mut ev = Vec::new();
        let mut out = Vec::new();
        let method = v.get("method").and_then(Value::as_str);
        // Server requests (approvals): approve everything; the container is the boundary.
        if let (Some(m), Some(id)) = (method, v.get("id")) {
            let result = match m {
                "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                    json!({"decision": "accept"})
                }
                "execCommandApproval" | "applyPatchApproval" => json!({"decision": "approved"}),
                "item/permissions/requestApproval" => json!({"decision": "accept"}),
                _ => {
                    out.push(json!({"id": id, "error": {"code": -32601, "message": "not supported by the lab client"}}).to_string());
                    return (vec![LiveEvent::Activity], out);
                }
            };
            out.push(json!({"id": id, "result": result}).to_string());
            return (vec![LiveEvent::Activity], out);
        }
        match method {
            Some("item/agentMessage/delta") => {
                let d = v
                    .pointer("/params/delta")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                self.text.push_str(d);
                ev.push(LiveEvent::TextDelta(d.to_string()));
            }
            Some("turn/started") => ev.push(LiveEvent::TurnStarted),
            Some("thread/tokenUsage/updated") => {
                let t = &v["params"]["tokenUsage"];
                let g = |p: &str| t.pointer(p).and_then(Value::as_u64).unwrap_or(0);
                self.usage = TokenUsage {
                    input: g("/last/inputTokens").saturating_sub(g("/last/cachedInputTokens")),
                    output: g("/last/outputTokens"),
                    cache_read: g("/last/cachedInputTokens"),
                    cache_write: 0,
                };
                self.context = Some(g("/last/totalTokens"));
                ev.push(LiveEvent::Activity);
            }
            Some("account/rateLimits/updated") => {
                let rl = &v["params"]["rateLimits"];
                for key in ["primary", "secondary"] {
                    if let Some(w) = rl.get(key).filter(|w| !w.is_null()) {
                        let used = w.get("usedPercent").and_then(Value::as_f64).unwrap_or(0.0);
                        ev.push(LiveEvent::Rate(RateInfo {
                            window: key.into(),
                            utilization: used / 100.0,
                            resets_at: w.get("resetsAt").and_then(Value::as_i64),
                            limited: used >= 100.0
                                || !rl.get("rateLimitReachedType").is_none_or(Value::is_null),
                        }));
                    }
                }
            }
            Some("turn/completed") => {
                let turn = &v["params"]["turn"];
                let status = turn.get("status").and_then(Value::as_str).unwrap_or("");
                let err = turn_error(turn);
                let ok = status == "completed" && err.is_none();
                let usage_limit = match &err {
                    Some((msg, true)) => Some(limits::detect(msg, chrono::Utc::now()).unwrap_or(
                        UsageLimit {
                            resets_at: None,
                            message: msg.clone(),
                        },
                    )),
                    Some((msg, false)) => Codex.detect_usage_limit(msg),
                    None => None,
                };
                let login_problem = err.as_ref().and_then(|(m, _)| login_problem(m));
                ev.push(LiveEvent::TurnEnded(TurnResult {
                    ok,
                    text: std::mem::take(&mut self.text),
                    error: (!ok).then(|| {
                        err.map_or(format!("turn {status}"), |(m, _)| {
                            df_core::redact::redact(&m)
                        })
                    }),
                    session_id: self.thread.clone(),
                    usage: self.usage,
                    duration_ms: turn.get("durationMs").and_then(Value::as_u64),
                    context_tokens: self.context,
                    usage_limit,
                    login_problem,
                    effort_rejected: false,
                }));
            }
            None => {
                let id = v.get("id").and_then(Value::as_u64).unwrap_or(0);
                let error = v.get("error").map(|e| {
                    e.get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("error")
                        .to_string()
                });
                match self.state {
                    State::Initializing if id == 1 => {
                        if let Some(e) = error {
                            ev.push(LiveEvent::Fatal(format!(
                                "codex app-server initialize failed: {e}"
                            )));
                        } else {
                            out.push(json!({"method": "initialized"}).to_string());
                            let common = json!({"model": self.model, "cwd": self.cwd, "approvalPolicy": "never", "sandbox": "danger-full-access"});
                            let (oid, line) = match self.resume.clone() {
                                Some(t) => {
                                    let mut p = common;
                                    p["threadId"] = json!(t);
                                    self.request("thread/resume", p)
                                }
                                None => self.request("thread/start", common),
                            };
                            self.open_id = oid;
                            self.state = State::Opening;
                            out.push(line);
                        }
                    }
                    State::Opening if id == self.open_id => {
                        if let Some(e) = error {
                            ev.push(LiveEvent::Fatal(format!(
                                "codex could not open the thread: {e}"
                            )));
                        } else {
                            self.thread = v
                                .pointer("/result/thread/id")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .or(self.resume.clone());
                            if let Some(t) = &self.thread {
                                ev.push(LiveEvent::SessionId(t.clone()));
                            }
                            self.state = State::Ready;
                            ev.push(LiveEvent::Ready);
                            for q in std::mem::take(&mut self.queued) {
                                let line = self.turn(&q);
                                out.push(line);
                            }
                        }
                    }
                    _ => {
                        if let Some(e) = error {
                            ev.push(LiveEvent::TurnEnded(TurnResult {
                                ok: false,
                                usage_limit: Codex.detect_usage_limit(&e),
                                login_problem: login_problem(&e),
                                error: Some(df_core::redact::redact(&e)),
                                session_id: self.thread.clone(),
                                ..Default::default()
                            }));
                        } else {
                            ev.push(LiveEvent::Activity);
                        }
                    }
                }
            }
            _ => ev.push(LiveEvent::Activity),
        }
        (ev, out)
    }
}
