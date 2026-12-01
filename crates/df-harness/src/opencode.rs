//! OpenCode (`opencode`), on the OpenCode Go plan (provider `opencode-go`).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::limits;
use crate::{
    CommandSpec, Harness, HarnessId, HostRunner, LabProfile, Launch, LiveEvent, LiveProtocol,
    LoginFile, Model, RenderedFile, SessionStart, TokenUsage, TurnResult, UsageLimit, base_env,
    gitconfig,
};

pub struct OpenCode;

/// The provider of the user's plan. Models from other providers are not offered.
pub const PLAN_PROVIDER: &str = "opencode-go";

pub const EFFORTS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];

/// Built-in tools removed from the agent (not just denied).
pub const REMOVED_TOOLS: [&str; 5] = ["task", "todowrite", "todoread", "webfetch", "websearch"];

fn config_path(launch: &Launch) -> PathBuf {
    launch.home.join(".config/opencode/opencode.json")
}

fn instructions_path(launch: &Launch) -> PathBuf {
    launch.home.join(".config/opencode/LAB.md")
}

/// The rendered config: every permission allowed (nothing denied, so `--auto` approves all),
/// orchestration tools removed, no plugins, no MCP servers beyond the profile, no sharing,
/// no auto-update.
fn config(profile: &LabProfile, launch: &Launch) -> Value {
    let mcp: serde_json::Map<String, Value> = profile
        .settings
        .mcp
        .servers
        .iter()
        .map(|(n, s)| {
            let mut cmd = vec![s.command.clone()];
            cmd.extend(s.args.iter().cloned());
            (
                n.clone(),
                json!({"type": "local", "command": cmd, "environment": s.env, "enabled": true}),
            )
        })
        .collect();
    let tools: serde_json::Map<String, Value> = REMOVED_TOOLS
        .iter()
        .map(|t| (t.to_string(), Value::Bool(false)))
        .collect();
    json!({
        "$schema": "https://opencode.ai/config.json",
        "autoupdate": false,
        "share": "disabled",
        "instructions": [instructions_path(launch).display().to_string()],
        "plugin": [],
        "mcp": mcp,
        "tools": tools,
        "permission": {
            "edit": "allow",
            "bash": "allow",
            "webfetch": "allow",
            "external_directory": "allow",
            "doom_loop": "allow"
        },
        "lsp": false,
        "formatter": false
    })
}

fn env(launch: &Launch) -> std::collections::BTreeMap<String, String> {
    let mut env = base_env(launch);
    for (k, v) in [
        ("OPENCODE_CONFIG", config_path(launch).display().to_string()),
        ("OPENCODE_DISABLE_AUTOUPDATE", "1".into()),
        ("OPENCODE_DISABLE_DEFAULT_PLUGINS", "1".into()),
        ("OPENCODE_DISABLE_LSP_DOWNLOAD", "1".into()),
        ("OPENCODE_DISABLE_CLAUDE_CODE", "1".into()),
        ("OPENCODE_DISABLE_SHARE", "1".into()),
    ] {
        env.insert(k.into(), v);
    }
    env
}

fn model_arg(launch: &Launch) -> String {
    match &launch.effort {
        Some(e) => format!("{}#{e}", launch.model),
        None => launch.model.clone(),
    }
}

/// The tables that hold the login in `opencode.db`. Everything else — sessions, messages,
/// projects: the user's own transcripts and history — is dropped from the staged snapshot and
/// never enters the lab.
const LOGIN_TABLES: [&str; 6] = [
    "account",
    "account_state",
    "credential",
    "control_account",
    "migration",
    "kv",
];

/// Whether `opencode.db` holds a usable login: an account and an active credential.
pub fn db_has_login(db: &Path) -> bool {
    use rusqlite::OpenFlags;
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return false;
    };
    let count = |sql: &str| {
        conn.query_row(sql, [], |r| r.get::<_, i64>(0))
            .unwrap_or(-1)
    };
    count("SELECT count(*) FROM account") > 0
        && count("SELECT count(*) FROM credential WHERE active = 1") > 0
}

/// Snapshots the user's `opencode.db` into `stage`, keeping only the login tables. Returns the
/// staged file's path relative to `stage` (empty when the user has no db). The snapshot is
/// consistent, WAL included, and vacuumed, so it opens cleanly read-only in the container.
pub fn stage_credential_db(user_home: &Path, stage: &Path) -> Result<Vec<PathBuf>, String> {
    let src = user_home.join(".local/share/opencode/opencode.db");
    if !src.exists() {
        return Ok(Vec::new());
    }
    let rel = PathBuf::from(".local/share/opencode/opencode.db");
    let dest = stage.join(&rel);
    let parent = dest.parent().expect("a parent");
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    let from = rusqlite::Connection::open_with_flags(
        &src,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot read {}: {e}", src.display()))?;
    let mut to = rusqlite::Connection::open(&dest)
        .map_err(|e| format!("cannot create {}: {e}", dest.display()))?;
    {
        let bk = rusqlite::backup::Backup::new(&from, &mut to)
            .map_err(|e| format!("cannot snapshot {}: {e}", src.display()))?;
        bk.run_to_completion(5, std::time::Duration::ZERO, None)
            .map_err(|e| format!("snapshot of {} failed: {e}", src.display()))?;
    }
    let tables: Vec<String> = {
        let mut stmt = to
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .map_err(|e| format!("{} is not a database: {e}", src.display()))?;
        let names = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| format!("{} is not a database: {e}", src.display()))?;
        names
            .filter_map(|n| n.ok())
            .filter(|n| n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            .collect()
    };
    for t in &tables {
        if !LOGIN_TABLES.contains(&t.as_str()) {
            let _ = to.execute(&format!("DELETE FROM {t}"), []);
        }
    }
    to.pragma_update(None, "journal_mode", "DELETE")
        .map_err(|e| format!("cannot finish {}: {e}", dest.display()))?;
    to.execute("VACUUM", [])
        .map_err(|e| format!("cannot compact {}: {e}", dest.display()))?;
    drop(to);
    drop(from);
    let _ = std::fs::set_permissions(&dest, std::os::unix::fs::PermissionsExt::from_mode(0o600));
    if !db_has_login(&dest) {
        return Err(format!(
            "{} holds no OpenCode login; run `opencode auth login`",
            src.display()
        ));
    }
    Ok(vec![rel])
}

impl Harness for OpenCode {
    fn id(&self) -> HarnessId {
        HarnessId::OpenCode
    }
    fn binary_name(&self) -> &'static str {
        "opencode"
    }
    fn native_candidates(&self, home: &Path) -> Vec<PathBuf> {
        vec![home.join(".opencode/bin/opencode")]
    }
    fn login_files(&self) -> Vec<LoginFile> {
        // OpenCode 2.3.0 keeps the Go-plan login in `opencode.db` (tables `account` and
        // `credential`), which is also the session store: the host stages a credentials-only
        // snapshot (see `stage_login`) and each agent gets its own copy to write sessions to.
        vec![
            LoginFile::copied(
                ".local/share/opencode/opencode.db",
                ".local/share/opencode/opencode.db",
            ),
            // Legacy: an API-key `auth.json` still authenticates the CLI.
            LoginFile::linked(
                ".local/share/opencode/auth.json",
                ".local/share/opencode/auth.json",
            ),
        ]
    }
    fn stage_login(&self, user_home: &Path, stage: &Path) -> Result<Vec<PathBuf>, String> {
        stage_credential_db(user_home, stage)
    }
    fn egress_hosts(&self) -> Vec<String> {
        // `models.opencode.ai` serves the model catalog since OpenCode 2.3; without it a
        // provider model such as `opencode-go/glm-5.3` is unknown and the run hangs silently.
        [
            "opencode.ai:443",
            "api.opencode.ai:443",
            "models.opencode.ai:443",
            "models.dev:443",
        ]
        .map(String::from)
        .to_vec()
    }
    fn check_login(&self, home: &Path) -> Result<(), String> {
        // OpenCode 2.3.0 keeps the login in `opencode.db`: an account row plus an active
        // `opencode-go` credential. The old `auth.json` (an API key) still authenticates.
        let db = home.join(".local/share/opencode/opencode.db");
        if db.exists() {
            if db_has_login(&db) {
                return Ok(());
            }
            return Err(format!(
                "OpenCode has no active {PLAN_PROVIDER} credential in {}; run `opencode auth login`",
                db.display()
            ));
        }
        let p = home.join(".local/share/opencode/auth.json");
        let text = std::fs::read_to_string(&p).map_err(|_| {
            format!(
                "no OpenCode login at {}; run `opencode auth login`",
                p.display()
            )
        })?;
        let v: Value = serde_json::from_str(&text)
            .map_err(|_| format!("{} is not valid JSON", p.display()))?;
        if v.get(PLAN_PROVIDER).is_none() {
            return Err(format!(
                "OpenCode is not logged in to the {PLAN_PROVIDER} plan; run `opencode auth login`"
            ));
        }
        Ok(())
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
                home_rel: ".config/opencode/opencode.json".into(),
                contents: serde_json::to_string_pretty(&config(profile, launch)).unwrap() + "\n",
            },
            RenderedFile {
                home_rel: ".config/opencode/LAB.md".into(),
                contents: launch.system_prompt.clone(),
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
        CommandSpec {
            program: launch.program.clone(),
            // `opencode acp` takes no `--auto`: full allow comes from the rendered config (nothing
            // denied) and from the ACP client answering every permission request with allow.
            args: vec!["acp".into()],
            env: env(launch),
            cwd: launch.cwd.clone(),
        }
    }
    fn live_protocol(&self, launch: &Launch, session: &SessionStart) -> Box<dyn LiveProtocol> {
        Box::new(Acp::new(launch, session))
    }
    fn oneshot_command(&self, _profile: &LabProfile, launch: &Launch, prompt: &str) -> CommandSpec {
        let args = vec![
            "run".into(),
            "--format".into(),
            "json".into(),
            "--auto".into(),
            "--archived".into(),
            "-m".into(),
            model_arg(launch),
            "--".into(),
            prompt.to_string(),
        ];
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
        let mut first_ts = None;
        let mut last_ts = None;
        let mut error = None;
        for line in stdout.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if let Some(s) = v.get("sessionID").and_then(Value::as_str) {
                r.session_id.get_or_insert_with(|| s.to_string());
            }
            if let Some(ts) = v.get("timestamp").and_then(Value::as_u64) {
                first_ts.get_or_insert(ts);
                last_ts = Some(ts);
            }
            match v.get("type").and_then(Value::as_str) {
                Some("text") => text.push_str(
                    v.pointer("/part/text")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                ),
                Some("step_finish") => {
                    let t = &v["part"]["tokens"];
                    let g = |p: &str| t.pointer(p).and_then(Value::as_u64).unwrap_or(0);
                    let u = TokenUsage {
                        input: g("/input"),
                        output: g("/output") + g("/reasoning"),
                        cache_read: g("/cache/read"),
                        cache_write: g("/cache/write"),
                    };
                    r.usage.input += u.input;
                    r.usage.output += u.output;
                    r.usage.cache_read += u.cache_read;
                    r.usage.cache_write += u.cache_write;
                    r.context_tokens = Some(u.total());
                }
                Some("error") => {
                    let msg = v
                        .pointer("/error/data/message")
                        .or_else(|| v.pointer("/error/message"))
                        .or_else(|| v.get("message"));
                    error = Some(
                        msg.and_then(Value::as_str)
                            .map_or_else(|| v.to_string(), str::to_string),
                    );
                }
                _ => {}
            }
        }
        if let (Some(a), Some(b)) = (first_ts, last_ts) {
            r.duration_ms = Some(b.saturating_sub(a));
        }
        let failed = exit_code != Some(0) || error.is_some();
        r.ok = !failed;
        r.text = text;
        // Effort levels differ by model (glm has low, high and max; gpt also has medium), and
        // opencode refuses an unknown one before any work.
        r.effort_rejected = error
            .as_deref()
            .is_some_and(|e| e.starts_with("Variant unavailable for "));
        if failed {
            let detail = error.clone().unwrap_or_else(|| stderr.trim().to_string());
            r.usage_limit = self.detect_usage_limit(&detail);
            r.error = Some(format!(
                "opencode run failed (exit {}): {}",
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
        if v.get("type").and_then(Value::as_str) != Some("tool_use") {
            return Vec::new();
        }
        let p = &v["part"];
        let step = crate::step_line(
            p.get("tool").and_then(Value::as_str).unwrap_or("tool"),
            &p["state"]["input"],
        );
        if p.pointer("/state/status").and_then(Value::as_str) == Some("error") {
            vec![format!("{step} (failed)")]
        } else {
            vec![step]
        }
    }
    fn detect_usage_limit(&self, text: &str) -> Option<UsageLimit> {
        limits::detect(text, chrono::Utc::now())
    }
    fn full_allow_args(&self, live: bool) -> Vec<&'static str> {
        if live { Vec::new() } else { vec!["--auto"] }
    }
    fn removed_native_tools(&self) -> Vec<&'static str> {
        REMOVED_TOOLS.to_vec()
    }
    fn caller_chooses_session_id(&self) -> bool {
        false
    }
}

/// Parses `opencode models`, keeping only the plan's provider.
pub fn parse_models(out: &str) -> Vec<Model> {
    out.lines()
        .map(str::trim)
        .filter(|l| l.starts_with(&format!("{PLAN_PROVIDER}/")))
        .map(|l| Model::new(l, &EFFORTS))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AcpState {
    Initializing,
    OpeningSession,
    Configuring(u8),
    Ready,
}

/// OpenCode's live protocol: the Agent Client Protocol (JSON-RPC 2.0 over stdio).
pub struct Acp {
    state: AcpState,
    next_id: u64,
    cwd: String,
    model: String,
    effort: Option<String>,
    resume: Option<String>,
    session: Option<String>,
    queued: Vec<String>,
    turn_text: String,
    prompt_ids: Vec<u64>,
    open_id: u64,
    config_ids: Vec<u64>,
    usage: TokenUsage,
    context: Option<u64>,
}

impl Acp {
    pub fn new(launch: &Launch, session: &SessionStart) -> Self {
        Acp {
            state: AcpState::Initializing,
            next_id: 1,
            cwd: launch.cwd.display().to_string(),
            model: launch.model.clone(),
            effort: launch.effort.clone(),
            resume: match session {
                SessionStart::Resume { id } => Some(id.clone()),
                SessionStart::New { .. } => None,
            },
            session: None,
            queued: Vec::new(),
            turn_text: String::new(),
            prompt_ids: Vec::new(),
            open_id: 0,
            config_ids: Vec::new(),
            usage: TokenUsage::default(),
            context: None,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> (u64, String) {
        let id = self.next_id;
        self.next_id += 1;
        (
            id,
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string(),
        )
    }

    fn prompt(&mut self, text: &str) -> String {
        let session = self.session.clone().unwrap_or_default();
        let (id, line) = self.request(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]}),
        );
        self.prompt_ids.push(id);
        line
    }
}

impl LiveProtocol for Acp {
    fn start(&mut self) -> Vec<String> {
        let (_, init) = self.request(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false}}),
        );
        vec![init]
    }
    fn send(&mut self, text: &str) -> Vec<String> {
        if self.state == AcpState::Ready {
            vec![self.prompt(text)]
        } else {
            self.queued.push(text.to_string());
            Vec::new()
        }
    }
    fn on_line(&mut self, line: &str) -> (Vec<LiveEvent>, Vec<String>) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return (vec![LiveEvent::Activity], Vec::new());
        };
        let mut events = Vec::new();
        let mut out = Vec::new();
        // A request from the agent: answer permission requests with the allow option.
        if let (Some(method), Some(id)) = (v.get("method").and_then(Value::as_str), v.get("id")) {
            if method == "session/request_permission" {
                let options = v
                    .pointer("/params/options")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let pick = options
                    .iter()
                    .find(|o| o.get("kind").and_then(Value::as_str) == Some("allow_always"))
                    .or_else(|| {
                        options
                            .iter()
                            .find(|o| o.get("kind").and_then(Value::as_str) == Some("allow_once"))
                    })
                    .and_then(|o| o.get("optionId").cloned());
                let result = match pick {
                    Some(opt) => json!({"outcome": {"outcome": "selected", "optionId": opt}}),
                    None => json!({"outcome": {"outcome": "cancelled"}}),
                };
                out.push(json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string());
            } else {
                out.push(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "method not supported by the lab client"}}).to_string());
            }
            events.push(LiveEvent::Activity);
            return (events, out);
        }
        if v.get("method").and_then(Value::as_str) == Some("session/update") {
            let u = &v["params"]["update"];
            match u.get("sessionUpdate").and_then(Value::as_str) {
                Some("agent_message_chunk") => {
                    if let Some(t) = u.pointer("/content/text").and_then(Value::as_str) {
                        self.turn_text.push_str(t);
                        events.push(LiveEvent::TextDelta(t.to_string()));
                    }
                }
                Some("usage_update") => {
                    if let Some(used) = u.get("used").and_then(Value::as_u64) {
                        self.context = Some(used);
                    }
                    events.push(LiveEvent::Activity);
                }
                _ => events.push(LiveEvent::Activity),
            }
            return (events, out);
        }
        let id = v.get("id").and_then(Value::as_u64).unwrap_or(0);
        let error = v.get("error").map(|e| {
            e.get("message")
                .and_then(Value::as_str)
                .unwrap_or("error")
                .to_string()
        });
        match self.state {
            AcpState::Initializing if id == 1 => {
                if let Some(e) = error {
                    events.push(LiveEvent::Fatal(format!("ACP initialize failed: {e}")));
                } else {
                    let mcp: Vec<Value> = Vec::new();
                    let (oid, line) = match self.resume.clone() {
                        Some(sid) => self.request(
                            "session/load",
                            json!({"sessionId": sid, "cwd": self.cwd, "mcpServers": mcp}),
                        ),
                        None => {
                            self.request("session/new", json!({"cwd": self.cwd, "mcpServers": mcp}))
                        }
                    };
                    self.open_id = oid;
                    self.state = AcpState::OpeningSession;
                    out.push(line);
                }
            }
            AcpState::OpeningSession if id == self.open_id => {
                if let Some(e) = error {
                    events.push(LiveEvent::Fatal(format!("ACP session open failed: {e}")));
                } else {
                    let sid = v
                        .pointer("/result/sessionId")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or(self.resume.clone());
                    self.session = sid.clone();
                    if let Some(s) = sid {
                        events.push(LiveEvent::SessionId(s));
                    }
                    let session = self.session.clone().unwrap_or_default();
                    let mut settings = vec![("model", self.model.clone())];
                    if let Some(e) = &self.effort {
                        settings.push(("effort", e.clone()));
                    }
                    for (key, value) in settings {
                        let (cid, line) = self.request(
                            "session/set_config_option",
                            json!({"sessionId": session, "configId": key, "value": value}),
                        );
                        self.config_ids.push(cid);
                        out.push(line);
                    }
                    self.state = AcpState::Configuring(self.config_ids.len() as u8);
                }
            }
            AcpState::Configuring(n) if self.config_ids.contains(&id) => {
                if let Some(e) = error {
                    events.push(LiveEvent::Fatal(format!(
                        "ACP could not set {}: {e}",
                        if self.config_ids[0] == id {
                            "model"
                        } else {
                            "effort"
                        }
                    )));
                } else if n <= 1 {
                    self.state = AcpState::Ready;
                    events.push(LiveEvent::Ready);
                    for text in std::mem::take(&mut self.queued) {
                        let line = self.prompt(&text);
                        out.push(line);
                    }
                } else {
                    self.state = AcpState::Configuring(n - 1);
                }
            }
            AcpState::Ready if self.prompt_ids.contains(&id) => {
                self.prompt_ids.retain(|p| *p != id);
                let stop = v
                    .pointer("/result/stopReason")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(u) = v.pointer("/result/usage") {
                    let g = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                    self.usage = TokenUsage {
                        input: g("inputTokens"),
                        output: g("outputTokens"),
                        cache_read: g("cachedReadTokens"),
                        cache_write: g("cachedWriteTokens"),
                    };
                }
                let text = std::mem::take(&mut self.turn_text);
                let err = error.or_else(|| {
                    (stop == "refusal" || stop == "cancelled")
                        .then(|| format!("turn ended: {stop}"))
                });
                let usage_limit = err.as_deref().and_then(|e| OpenCode.detect_usage_limit(e));
                events.push(LiveEvent::TurnEnded(TurnResult {
                    ok: err.is_none(),
                    text,
                    error: err,
                    session_id: self.session.clone(),
                    usage: self.usage,
                    duration_ms: None,
                    context_tokens: self
                        .context
                        .or_else(|| (self.usage.total() > 0).then(|| self.usage.total())),
                    usage_limit,
                    login_problem: None,
                    effort_rejected: false,
                }));
            }
            _ => events.push(LiveEvent::Activity),
        }
        (events, out)
    }
}
