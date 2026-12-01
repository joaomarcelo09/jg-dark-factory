//! The harness conformance suite and the profile, full-allow and resolver tests.
//! Every adapter must pass the same tests, so any harness can take any role.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use df_harness::{
    Harness, HarnessId, HostRunner, LabProfile, Launch, LiveEvent, Role, SessionStart, adapter,
    all_adapters, resolve::ResolveError, resolve::resolve_binary,
};

const DESKTOP_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/bin";

fn fixture(h: HarnessId, name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(h.as_str())
        .join(name);
    fs::read_to_string(&p).unwrap_or_else(|e| panic!("fixture {}: {e}", p.display()))
}

fn launch(role: Role, h: HarnessId, model: &str) -> Launch {
    let profile = LabProfile::builtin();
    Launch {
        role,
        agent: format!("{}-1", role.as_str()),
        program: PathBuf::from(format!("/opt/df/harness/{}/bin", h.as_str())),
        model: model.into(),
        effort: Some("medium".into()),
        home: PathBuf::from(format!("/lab/home/{}-1", role.as_str())),
        cwd: PathBuf::from("/lab/projects/toy/worktrees/main"),
        system_prompt: profile.instructions(role),
        max_turns: Some(40),
    }
}

/// Replays a live fixture through the adapter's protocol.
fn replay(
    h: &dyn Harness,
    session: SessionStart,
    fixture_name: &str,
) -> (Vec<String>, Vec<LiveEvent>) {
    let l = launch(Role::Orchestrator, h.id(), "m");
    let mut proto = h.live_protocol(&l, &session);
    let mut written = proto.start();
    written.extend(proto.send("Reply with exactly: pong"));
    let mut events = Vec::new();
    for line in fixture(h.id(), fixture_name).lines() {
        let (ev, out) = proto.on_line(line);
        written.extend(out);
        events.extend(ev);
    }
    (written, events)
}

fn live_fixture(h: HarnessId) -> &'static str {
    match h {
        HarnessId::ClaudeCode => "live.jsonl",
        HarnessId::Agy => "live.jsonl",
        HarnessId::OpenCode => "acp-live.jsonl",
        HarnessId::Codex => "app-server-live.jsonl",
    }
}

fn turn_ends(events: &[LiveEvent]) -> Vec<df_harness::TurnResult> {
    events
        .iter()
        .filter_map(|e| match e {
            LiveEvent::TurnEnded(r) => Some(r.clone()),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------- conformance

#[test]
fn conformance_live_mode_replays_a_turn() {
    for h in all_adapters() {
        let (written, events) = replay(
            h.as_ref(),
            SessionStart::New {
                id: "00000000-0000-4000-8000-000000000001".into(),
            },
            live_fixture(h.id()),
        );
        assert!(!written.is_empty(), "{}: nothing written to stdin", h.id());
        assert!(
            written
                .iter()
                .any(|w| w.contains("Reply with exactly: pong")),
            "{}: message never sent: {written:?}",
            h.id()
        );
        assert!(
            events.iter().any(|e| matches!(e, LiveEvent::SessionId(_))),
            "{}: no session id",
            h.id()
        );
        let ends = turn_ends(&events);
        assert!(!ends.is_empty(), "{}: no turn end", h.id());
        let last = ends.last().unwrap();
        assert!(last.ok, "{}: turn not ok: {last:?}", h.id());
        assert!(
            last.text.contains("pong") || last.text.contains("tangerine"),
            "{}: text {:?}",
            h.id(),
            last.text
        );
        assert!(
            last.session_id.is_some(),
            "{}: result without session id",
            h.id()
        );
        assert!(
            last.context_tokens.unwrap_or(0) > 0,
            "{}: no context size",
            h.id()
        );
    }
}

#[test]
fn conformance_live_mode_resumes_the_same_session() {
    for h in all_adapters() {
        let l = launch(Role::Coordinator, h.id(), "m");
        let id = "resume-me-123";
        let cmd = h.live_command(
            &LabProfile::builtin(),
            &l,
            &SessionStart::Resume { id: id.into() },
        );
        let mut proto = h.live_protocol(&l, &SessionStart::Resume { id: id.into() });
        let mut written = proto.start();
        // Drive the handshake with generic successful responses.
        for n in 1..=4u64 {
            let ok = format!("{{\"jsonrpc\":\"2.0\",\"id\":{n},\"result\":{{}}}}");
            written.extend(proto.on_line(&ok).1);
        }
        let in_argv = cmd.args.iter().any(|a| a == id);
        let in_protocol = written
            .iter()
            .any(|w| w.contains(id) && (w.contains("session/load") || w.contains("thread/resume")));
        assert!(
            in_argv || in_protocol,
            "{}: resume id not used: {:?} / {written:?}",
            h.id(),
            cmd.args
        );
    }
}

#[test]
fn one_shot_steps_name_each_tool_call_and_the_result_still_parses() {
    let a = "/lab/projects/toy/worktrees/main/a.txt";
    let cases = [
        (
            HarnessId::ClaudeCode,
            vec!["Bash: ls".to_string(), format!("Read: {a}")],
        ),
        (
            HarnessId::OpenCode,
            vec![
                "shell: ls".to_string(),
                format!("read: {a}"),
                "shell: cargo test -p df-core (failed)".to_string(),
            ],
        ),
        (
            HarnessId::Agy,
            vec!["run_command: ls".to_string(), format!("read_file: {a}")],
        ),
        (
            HarnessId::Codex,
            vec!["shell: bash -lc ls".to_string(), format!("edit: {a}")],
        ),
    ];
    for (id, want) in cases {
        let h = adapter(id);
        let out = fixture(id, "steps.jsonl");
        let steps: Vec<String> = out.lines().flat_map(|l| h.oneshot_steps(l)).collect();
        assert_eq!(steps, want, "{id}");
        // The streamed output still yields the run's result.
        let r = h.parse_oneshot(&out, "", Some(0));
        assert!(r.ok, "{id}: {r:?}");
        assert_eq!(r.text.trim(), "done", "{id}");
    }
}

#[test]
fn one_shot_runs_stream_their_events() {
    let profile = LabProfile::builtin();
    for h in all_adapters() {
        let l = launch(Role::Coder, h.id(), "m");
        let args = h.oneshot_command(&profile, &l, "x").args;
        let streams = match h.id() {
            HarnessId::ClaudeCode => {
                args.windows(2)
                    .any(|w| w == ["--output-format", "stream-json"])
                    && args.iter().any(|a| a == "--verbose")
            }
            HarnessId::Agy => args
                .windows(2)
                .any(|w| w == ["--output-format", "stream-json"]),
            HarnessId::OpenCode => args.windows(2).any(|w| w == ["--format", "json"]),
            HarnessId::Codex => args.iter().any(|a| a == "--json"),
        };
        assert!(streams, "{}: {args:?}", h.id());
    }
}

#[test]
fn a_step_line_is_one_short_redacted_line() {
    let long = "x".repeat(500);
    let s = df_harness::step_line("shell", &serde_json::json!({"command": long}));
    assert!(s.chars().count() <= 201 && s.ends_with('…'), "{s}");
    let s = df_harness::step_line("shell", &serde_json::json!({"command": "a\n  b"}));
    assert_eq!(s, "shell: a b");
    let s = df_harness::step_line("todo", &serde_json::json!({"items": [1]}));
    assert_eq!(s, r#"todo: {"items":[1]}"#);
    let s = df_harness::step_line("list", &serde_json::Value::Null);
    assert_eq!(s, "list");
    let token = format!("ghp_{}", "A".repeat(30));
    let s = df_harness::step_line(
        "shell",
        &serde_json::json!({"command": format!("echo {token}")}),
    );
    assert!(!s.contains(&token), "{s}");
}

#[test]
fn opencode_flags_an_effort_the_model_does_not_have() {
    let h = adapter(HarnessId::OpenCode);
    let r = h.parse_oneshot(
        &fixture(HarnessId::OpenCode, "variant-unavailable.jsonl"),
        "",
        Some(1),
    );
    assert!(!r.ok && r.effort_rejected, "{r:?}");
    assert!(r.usage_limit.is_none(), "{r:?}");
    // Any other failure is not taken for a refused effort.
    let r = h.parse_oneshot("", "connection reset", Some(1));
    assert!(!r.ok && !r.effort_rejected, "{r:?}");
    let r = h.parse_oneshot(&fixture(HarnessId::OpenCode, "oneshot.jsonl"), "", Some(0));
    assert!(r.ok && !r.effort_rejected, "{r:?}");
}

#[test]
fn conformance_one_shot_parses_recorded_results() {
    let cases = [
        (HarnessId::ClaudeCode, "oneshot.json"),
        (HarnessId::OpenCode, "oneshot.jsonl"),
        (HarnessId::Agy, "oneshot.jsonl"),
        (HarnessId::Codex, "oneshot.jsonl"),
    ];
    for (id, file) in cases {
        let r = adapter(id).parse_oneshot(&fixture(id, file), "", Some(0));
        assert!(r.ok, "{id}: {r:?}");
        assert_eq!(r.text.trim(), "pong", "{id}");
        assert!(r.session_id.is_some(), "{id}: no session id");
        assert!(r.usage.total() > 0, "{id}: no tokens");
    }
}

#[test]
fn conformance_one_shot_failure_says_why() {
    let r = adapter(HarnessId::Codex).parse_oneshot(
        &fixture(HarnessId::Codex, "oneshot-auth-failed.jsonl"),
        "",
        Some(1),
    );
    assert!(!r.ok);
    let e = r.error.unwrap();
    assert!(
        e.contains("exit 1") && e.contains("could not be refreshed"),
        "{e}"
    );
    for h in all_adapters() {
        let r = h.parse_oneshot("", "segfault in harness", Some(139));
        assert!(!r.ok, "{}", h.id());
        assert!(
            r.error.as_deref().unwrap_or("").contains("139"),
            "{}: {:?}",
            h.id(),
            r.error
        );
    }
}

#[test]
fn conformance_usage_limit_fixtures_are_recognized() {
    // Claude Code: result text and the rejected rate-limit event.
    let h = adapter(HarnessId::ClaudeCode);
    let (_, events) = replay(
        h.as_ref(),
        SessionStart::New { id: "x".into() },
        "limit.jsonl",
    );
    let end = turn_ends(&events).pop().unwrap();
    let limit = end.usage_limit.expect("claude limit");
    assert_eq!(limit.resets_at.unwrap().timestamp(), 1796059800);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, LiveEvent::Rate(r) if r.limited))
    );
    // agy: result error with an ISO reset time.
    let r =
        adapter(HarnessId::Agy).parse_oneshot(&fixture(HarnessId::Agy, "limit.jsonl"), "", Some(1));
    assert_eq!(
        r.usage_limit.unwrap().resets_at.unwrap().to_rfc3339(),
        "2026-12-01T03:00:00+00:00"
    );
    // OpenCode: provider 429 with a relative reset.
    let r = adapter(HarnessId::OpenCode).parse_oneshot(
        &fixture(HarnessId::OpenCode, "limit.jsonl"),
        "",
        Some(1),
    );
    let l = r.usage_limit.expect("opencode limit");
    let mins = (l.resets_at.unwrap() - chrono::Utc::now()).num_minutes();
    assert!((132..=135).contains(&mins), "{mins}");
    // Codex: usageLimitExceeded in the live protocol.
    let h = adapter(HarnessId::Codex);
    let l = launch(Role::Orchestrator, HarnessId::Codex, "m");
    let mut p = h.live_protocol(&l, &SessionStart::New { id: "x".into() });
    let mut events = Vec::new();
    for line in fixture(HarnessId::Codex, "limit-live.jsonl").lines() {
        events.extend(p.on_line(line).0);
    }
    let end = turn_ends(&events).pop().unwrap();
    assert!(end.usage_limit.is_some());
    assert!(
        events
            .iter()
            .any(|e| matches!(e, LiveEvent::Rate(r) if r.limited))
    );
}

#[test]
fn conformance_ordinary_failures_are_not_usage_limits() {
    for h in all_adapters() {
        assert!(
            h.detect_usage_limit("error[E0308]: mismatched types")
                .is_none(),
            "{}",
            h.id()
        );
        assert!(
            h.detect_usage_limit("test result: FAILED. 3 passed; 1 failed")
                .is_none(),
            "{}",
            h.id()
        );
    }
}

#[test]
fn agy_forbidden_state_is_detected_after_a_turn() {
    use df_harness::agy;

    fn write(home: &Path, rel: &str) {
        let p = home.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "x").unwrap();
    }

    // A clean run: only the conversation store, no brain directory at all.
    let clean = tempfile::tempdir().unwrap();
    write(
        clean.path(),
        ".gemini/antigravity-cli/conversations/9bd943d4.db",
    );
    assert!(
        agy::forbidden_state_created(clean.path()).is_empty(),
        "a clean run must report nothing"
    );
    // A missing home is not an error either.
    assert!(agy::forbidden_state_created(Path::new("/nonexistent")).is_empty());

    // agy's unremovable tools (seen live, agy 1.5.18) create knowledge entries and scheduled
    // background tasks under brain/<conversation-id>/.
    let used = tempfile::tempdir().unwrap();
    let conv = ".gemini/antigravity-cli/brain/4d8920f7";
    write(used.path(), &format!("{conv}/probe-knowledge-entry.md"));
    write(
        used.path(),
        &format!("{conv}/probe-knowledge-entry.md.metadata.json"),
    );
    write(
        used.path(),
        &format!("{conv}/.system_generated/tasks/task-3.log"),
    );
    write(
        used.path(),
        &format!("{conv}/.system_generated/messages/ad24e44a.json"),
    );
    let found = agy::forbidden_state_created(used.path());
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(
        found.iter().any(|f| f.contains("knowledge entries (1)")),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .any(|f| f.contains("scheduled background tasks (1)")),
        "{found:?}"
    );
    // The report is sanitized: relative brain paths only, no home path, no content.
    let home = used.path().display().to_string();
    for f in &found {
        assert!(f.starts_with("brain/"), "{f}");
        assert!(!f.contains(&home), "{f}");
        assert!(!f.contains("probe-knowledge-entry"), "{f}");
    }
}

#[test]
fn opencode_login_lives_in_the_credential_db() {
    use df_harness::opencode;
    // A user home whose `opencode.db` holds the login — and a session that must never leave it.
    let home = tempfile::tempdir().unwrap();
    let db = home.path().join(".local/share/opencode/opencode.db");
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    {
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute_batch(
            "CREATE TABLE account (id TEXT);
             CREATE TABLE account_state (id INTEGER);
             CREATE TABLE credential (id TEXT, active INTEGER);
             CREATE TABLE session (id TEXT, body TEXT);",
        )
        .unwrap();
        c.execute("INSERT INTO account VALUES ('acc_1')", [])
            .unwrap();
        c.execute("INSERT INTO credential VALUES ('cred_1', 1)", [])
            .unwrap();
        c.execute(
            "INSERT INTO session VALUES ('s_1', 'the user secret transcript')",
            [],
        )
        .unwrap();
    }
    let oc = adapter(HarnessId::OpenCode);
    oc.check_login(home.path()).unwrap();
    // Staging keeps the login and drops everything else.
    let stage = tempfile::tempdir().unwrap();
    let staged = opencode::stage_credential_db(home.path(), stage.path()).unwrap();
    assert_eq!(
        staged,
        vec![PathBuf::from(".local/share/opencode/opencode.db")]
    );
    let trimmed = stage.path().join(&staged[0]);
    assert!(opencode::db_has_login(&trimmed));
    {
        let c = rusqlite::Connection::open(&trimmed).unwrap();
        let sessions: i64 = c
            .query_row("SELECT count(*) FROM session", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sessions, 0, "the user's transcripts must not enter the lab");
        let creds: i64 = c
            .query_row("SELECT count(*) FROM credential", [], |r| r.get(0))
            .unwrap();
        assert!(creds > 0, "the login was trimmed away");
    }
    // The db login file is copied into each agent home, not linked.
    assert!(oc.login_files().iter().any(|f| f.copy));
    // A db without an active credential is a refused login, and so is no login at all.
    {
        let c = rusqlite::Connection::open(&trimmed).unwrap();
        c.execute("DELETE FROM credential", []).unwrap();
    }
    assert!(!opencode::db_has_login(&trimmed));
    assert!(
        oc.check_login(home.path()).is_ok(),
        "the user home is untouched"
    );
    let none = tempfile::tempdir().unwrap();
    let err = oc.check_login(none.path()).unwrap_err();
    assert!(err.contains("opencode auth login"), "{err}");
    // A user home with only the legacy auth.json still logs in.
    fs::create_dir_all(none.path().join(".local/share/opencode")).unwrap();
    fs::write(
        none.path().join(".local/share/opencode/auth.json"),
        r#"{"opencode-go":{"type":"api","key":"k"}}"#,
    )
    .unwrap();
    oc.check_login(none.path()).unwrap();
}

#[test]
fn conformance_a_token_that_cannot_be_refreshed_is_a_login_problem() {
    // Codex live: a failed turn whose error says the token could not be refreshed is reported as
    // a login problem with the reason, never as a generic failure or a usage limit.
    let h = adapter(HarnessId::Codex);
    let l = launch(Role::Orchestrator, HarnessId::Codex, "m");
    let mut p = h.live_protocol(&l, &SessionStart::New { id: "x".into() });
    let mut events = Vec::new();
    for line in fixture(HarnessId::Codex, "live-auth-failed.jsonl").lines() {
        events.extend(p.on_line(line).0);
    }
    let end = turn_ends(&events).pop().expect("a turn end");
    assert!(!end.ok);
    let lp = end.login_problem.expect("reported as a login problem");
    assert!(
        lp.contains("not logged in")
            && lp.contains("could not be refreshed")
            && lp.contains("codex login"),
        "the reason is missing: {lp}"
    );
    assert!(end.usage_limit.is_none(), "a login failure is not a limit");
    // The same message in one-shot mode keeps the reason too.
    let r = h.parse_oneshot(
        &fixture(HarnessId::Codex, "oneshot-auth-failed.jsonl"),
        "",
        Some(1),
    );
    let lp = r.login_problem.expect("one-shot login problem");
    assert!(lp.contains("could not be refreshed"), "{lp}");
    // Ordinary errors stay ordinary.
    let r = h.parse_oneshot(
        "{\"type\":\"turn.failed\",\"error\":{\"message\":\"the model refused\"}}",
        "",
        Some(1),
    );
    assert!(
        r.login_problem.is_none(),
        "not every failure is a login problem"
    );
}

#[test]
fn conformance_login_check_and_container_needs() {
    for h in all_adapters() {
        let home = tempfile::tempdir().unwrap();
        let err = h.check_login(home.path()).unwrap_err();
        assert!(!err.is_empty(), "{}", h.id());
        assert!(!h.login_files().is_empty(), "{}", h.id());
        assert!(!h.egress_hosts().is_empty(), "{}", h.id());
        assert!(
            h.egress_hosts().iter().all(|e| e.ends_with(":443")),
            "{}",
            h.id()
        );
    }
    // OpenCode 2.3 fetches its model catalog from models.opencode.ai; blocked, a provider
    // model is unknown and `opencode run` hangs without output.
    let oc = df_harness::adapter(HarnessId::OpenCode);
    assert!(
        oc.egress_hosts()
            .iter()
            .any(|e| e == "models.opencode.ai:443"),
        "{:?}",
        oc.egress_hosts()
    );
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join(".claude")).unwrap();
    fs::write(
        home.path().join(".claude/.credentials.json"),
        r#"{"claudeAiOauth":{"refreshToken":"r","subscriptionType":"pro"}}"#,
    )
    .unwrap();
    adapter(HarnessId::ClaudeCode)
        .check_login(home.path())
        .unwrap();
    fs::write(
        home.path().join(".claude/.credentials.json"),
        r#"{"other":{}}"#,
    )
    .unwrap();
    assert!(
        adapter(HarnessId::ClaudeCode)
            .check_login(home.path())
            .is_err()
    );
}

// ---------------------------------------------------------------- model lists

struct FakeRunner(BTreeMap<String, String>);

impl HostRunner for FakeRunner {
    fn run(
        &self,
        program: &Path,
        args: &[&str],
        _env: &BTreeMap<String, String>,
    ) -> Result<String, String> {
        self.0
            .get(&format!("{} {}", program.display(), args.join(" ")))
            .cloned()
            .ok_or_else(|| "not faked".into())
    }
}

#[test]
fn model_list_comes_from_each_cli() {
    let runner = FakeRunner(BTreeMap::from([
        (
            "opencode models".to_string(),
            fixture(HarnessId::OpenCode, "models.txt"),
        ),
        (
            "agy models".to_string(),
            fixture(HarnessId::Agy, "models.txt"),
        ),
    ]));
    let home = tempfile::tempdir().unwrap();
    fs::create_dir_all(home.path().join(".codex")).unwrap();
    fs::write(
        home.path().join(".codex/models_cache.json"),
        fixture(HarnessId::Codex, "models_cache.json"),
    )
    .unwrap();

    let claude = adapter(HarnessId::ClaudeCode)
        .list_models(Path::new("claude"), home.path(), &runner)
        .unwrap();
    assert_eq!(
        claude.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["opus", "sonnet", "haiku", "fable"]
    );

    let oc = adapter(HarnessId::OpenCode)
        .list_models(Path::new("opencode"), home.path(), &runner)
        .unwrap();
    assert_eq!(oc.len(), 31, "the Go plan's models");
    assert!(oc.iter().all(|m| m.id.starts_with("opencode-go/")));
    for m in [
        "opencode-go/deepseek-v4.1-flash",
        "opencode-go/deepseek-v4-pro",
        "opencode-go/glm-5.3",
        "opencode-go/kimi-k3",
        "opencode-go/claude-haiku-5-5",
    ] {
        assert!(oc.iter().any(|x| x.id == m), "{m} missing");
    }
    assert!(
        !oc.iter().any(|m| m.id.starts_with("opencode/")),
        "non-plan provider offered"
    );
    assert!(oc.iter().all(|m| m.efforts.contains(&"high".to_string())));

    let agy = adapter(HarnessId::Agy)
        .list_models(Path::new("agy"), home.path(), &runner)
        .unwrap();
    assert_eq!(agy.first().unwrap().id, "gemini-4-hydrogen-high");
    assert!(!agy.iter().any(|m| m.id.contains("Fetching")));

    let codex = adapter(HarnessId::Codex)
        .list_models(Path::new("codex"), home.path(), &runner)
        .unwrap();
    assert!(codex.iter().any(|m| m.id == "gpt-5.5"));
    assert!(
        !codex.iter().any(|m| m.id == "codex-auto-review"),
        "hidden model offered"
    );
    assert!(codex.iter().all(|m| !m.efforts.is_empty()));
}

// ---------------------------------------------------------------- full allow

#[test]
fn full_allow_flag_is_in_every_argv() {
    let profile = LabProfile::builtin();
    for h in all_adapters() {
        for role in Role::ALL {
            let l = launch(role, h.id(), "m");
            let one = h.oneshot_command(&profile, &l, "do it");
            for flag in h.full_allow_args(false) {
                assert!(
                    one.args.iter().any(|a| a == flag),
                    "{} one-shot lacks {flag}: {:?}",
                    h.id(),
                    one.args
                );
            }
            let live = h.live_command(&profile, &l, &SessionStart::New { id: "s".into() });
            for flag in h.full_allow_args(true) {
                assert!(
                    live.args.iter().any(|a| a == flag),
                    "{} live lacks {flag}",
                    h.id()
                );
            }
        }
    }
}

#[test]
fn full_allow_config_denies_nothing() {
    let profile = LabProfile::builtin();
    // OpenCode's `--auto` approves only what is not denied: the rendered config denies nothing.
    let oc = adapter(HarnessId::OpenCode);
    let l = launch(Role::Coder, HarnessId::OpenCode, "opencode-go/glm-5.3");
    let cfg = oc
        .render_profile(&profile, &l)
        .into_iter()
        .find(|f| f.home_rel.ends_with("opencode.json"))
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&cfg.contents).unwrap();
    for (k, val) in v["permission"].as_object().unwrap() {
        assert_eq!(val, "allow", "permission {k} is not allow");
    }
    assert!(!cfg.contents.contains("\"deny\"") && !cfg.contents.contains("\"ask\""));
    // Claude Code: bypass mode in settings too.
    let c = adapter(HarnessId::ClaudeCode).render_profile(
        &profile,
        &launch(Role::Coder, HarnessId::ClaudeCode, "sonnet"),
    );
    assert!(c.iter().any(|f| f.contents.contains("bypassPermissions")));
    // Codex: never ask, no sandbox.
    let x = adapter(HarnessId::Codex)
        .render_profile(&profile, &launch(Role::Coder, HarnessId::Codex, "gpt-5.5"));
    let toml = &x[0].contents;
    assert!(
        toml.contains("approval_policy = \"never\"")
            && toml.contains("sandbox_mode = \"danger-full-access\"")
    );
}

#[test]
fn full_allow_live_protocols_answer_permission_requests_with_allow() {
    // OpenCode ACP: a recorded `session/request_permission` (bash set to ask) is answered with
    // the allow_always option, never cancelled and never left hanging.
    let h = adapter(HarnessId::OpenCode);
    let (written, _) = replay(
        h.as_ref(),
        SessionStart::New { id: "x".into() },
        "acp-permission.jsonl",
    );
    let answer = written
        .iter()
        .find(|w| w.contains("\"id\":0") && w.contains("selected"))
        .expect("permission request answered");
    assert!(answer.contains("always"), "{answer}");
    // Codex app-server
    let h = adapter(HarnessId::Codex);
    let (written, _) = replay(
        h.as_ref(),
        SessionStart::New { id: "x".into() },
        "app-server-live.jsonl",
    );
    assert!(
        written
            .iter()
            .any(|w| w.contains("\"id\":0") && w.contains("accept")),
        "{written:?}"
    );
}

// ---------------------------------------------------------------- profile isolation

/// A user home where every personal setup file carries a unique marker.
fn marked_user_home() -> (tempfile::TempDir, Vec<String>) {
    let home = tempfile::tempdir().unwrap();
    let files = [
        ".claude/CLAUDE.md",
        ".claude/settings.json",
        ".claude/projects/x/memory/MEMORY.md",
        ".claude/plugins/p/plugin.json",
        ".claude/hooks/h.sh",
        ".claude.json",
        ".mcp.json",
        ".codex/AGENTS.md",
        ".codex/config.toml",
        ".codex/memories/m.md",
        ".config/opencode/opencode.jsonc",
        ".config/opencode/AGENTS.md",
        ".config/opencode/plugins/p.js",
        ".gemini/GEMINI.md",
        ".gemini/config/mcp_config.json",
        ".gemini/antigravity-cli/settings.json",
        ".bashrc",
        ".profile",
    ];
    let mut markers = Vec::new();
    for (i, f) in files.iter().enumerate() {
        let marker = format!("USER-MARKER-{i}-{}", f.replace(['/', '.'], ""));
        let p = home.path().join(f);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, &marker).unwrap();
        markers.push(marker);
    }
    (home, markers)
}

#[test]
fn profile_isolation_nothing_personal_reaches_the_agent() {
    let (user_home, markers) = marked_user_home();
    let user = user_home.path().display().to_string();
    let profile = LabProfile::builtin();
    for h in all_adapters() {
        for role in [Role::Orchestrator, Role::Coder] {
            let l = launch(role, h.id(), "m");
            let mut blobs: Vec<String> = h
                .render_profile(&profile, &l)
                .into_iter()
                .map(|f| f.contents)
                .collect();
            for cmd in [
                h.live_command(&profile, &l, &SessionStart::New { id: "s".into() }),
                h.oneshot_command(&profile, &l, "brief"),
            ] {
                blobs.push(cmd.argv().join(" "));
                blobs.push(format!("{:?}", cmd.env));
                assert_eq!(
                    cmd.env.get("HOME").map(String::as_str),
                    Some(l.home.to_str().unwrap()),
                    "{}",
                    h.id()
                );
                for (k, v) in &cmd.env {
                    assert!(
                        !v.starts_with(&user),
                        "{}: {k} points into the user's home",
                        h.id()
                    );
                    assert!(!k.ends_with("API_KEY"), "{}: API key variable {k}", h.id());
                }
            }
            for blob in &blobs {
                for m in &markers {
                    assert!(!blob.contains(m), "{}: marker {m} leaked", h.id());
                }
                assert!(!blob.contains(&user), "{}: user home path leaked", h.id());
            }
        }
        // Only login files come from the user's home.
        for lf in h.login_files() {
            let name = lf
                .user_rel
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_string();
            assert!(
                name.contains("auth")
                    || name.contains("credentials")
                    || name.contains("token")
                    || name == "opencode.db",
                "{}: {name} is not a login file",
                h.id()
            );
        }
    }
}

#[test]
fn profile_isolation_instructions_are_only_the_lab_profile() {
    let profile = LabProfile::builtin();
    for role in Role::ALL {
        let text = profile.instructions(role);
        assert!(text.contains("# Lab standards"), "{role}");
        assert!(text.contains("English"), "{role}");
        assert!(
            text.contains(&format!(
                "# Role: {}",
                match role {
                    Role::Orchestrator => "Orchestrator",
                    Role::Coordinator => "Coordinator",
                    Role::Coder => "Coder",
                    Role::Tester => "Tester",
                    Role::Reviewer => "Reviewer",
                    Role::GitCoder => "Git coder",
                    Role::WakeUp => "Wake-up",
                }
            )),
            "{role}"
        );
    }
}

// ---------------------------------------------------------------- profile rendering

fn golden_dir(h: HarnessId) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(h.as_str())
}

#[test]
fn profile_render_matches_golden_fixtures() {
    let profile = LabProfile::builtin();
    let update = std::env::var_os("UPDATE_GOLDEN").is_some();
    for h in all_adapters() {
        let l = launch(Role::Coder, h.id(), "m");
        for f in h.render_profile(&profile, &l) {
            if f.home_rel.extension().is_some_and(|e| e == "md") {
                continue; // instructions are covered by profile_isolation
            }
            let golden = golden_dir(h.id()).join(
                f.home_rel
                    .to_string_lossy()
                    .trim_start_matches('.')
                    .replace('/', "__"),
            );
            if update {
                fs::create_dir_all(golden.parent().unwrap()).unwrap();
                fs::write(&golden, &f.contents).unwrap();
            }
            let want = fs::read_to_string(&golden).unwrap_or_else(|_| {
                panic!(
                    "missing golden {} (run with UPDATE_GOLDEN=1)",
                    golden.display()
                )
            });
            assert_eq!(
                f.contents,
                want,
                "{}: {} differs from golden",
                h.id(),
                f.home_rel.display()
            );
        }
    }
}

#[test]
fn profile_render_change_reaches_every_harness() {
    let mut profile = LabProfile::builtin();
    profile.settings.mcp.servers.insert(
        "lab-docs".into(),
        df_harness::profile::McpServer {
            command: "/opt/df/bin/lab-docs".into(),
            args: vec!["--stdio".into()],
            env: BTreeMap::new(),
        },
    );
    for h in all_adapters() {
        let l = launch(Role::Orchestrator, h.id(), "m");
        let rendered: String = h
            .render_profile(&profile, &l)
            .into_iter()
            .map(|f| f.contents)
            .collect();
        assert!(
            rendered.contains("lab-docs") && rendered.contains("/opt/df/bin/lab-docs"),
            "{}: MCP server not rendered",
            h.id()
        );
    }
    let base = LabProfile::builtin();
    for h in all_adapters() {
        let l = launch(Role::Orchestrator, h.id(), "m");
        let rendered: String = h
            .render_profile(&base, &l)
            .into_iter()
            .map(|f| f.contents)
            .collect();
        assert!(!rendered.contains("lab-docs"), "{}", h.id());
    }
}

#[test]
fn profile_render_loads_an_edited_profile_dir() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("lab-profile.toml"),
        "language = \"English\"\nextra_instructions = \"Prefer small PRs.\"\n",
    )
    .unwrap();
    let p = LabProfile::load(dir.path()).unwrap();
    assert!(p.instructions(Role::Coder).contains("Prefer small PRs."));
    fs::write(dir.path().join("lab-profile.toml"), "bogus = 1\n").unwrap();
    assert!(LabProfile::load(dir.path()).is_err());
}

// ---------------------------------------------------------------- native features off

#[test]
fn native_features_off_on_every_harness() {
    let profile = LabProfile::builtin();
    // Claude Code: the tool list excludes every orchestration tool; memory and skills off.
    let c = adapter(HarnessId::ClaudeCode);
    let l = launch(Role::Orchestrator, HarnessId::ClaudeCode, "sonnet");
    let cmd = c.live_command(&profile, &l, &SessionStart::New { id: "s".into() });
    let tools = cmd
        .args
        .windows(2)
        .find(|w| w[0] == "--tools")
        .map(|w| w[1].clone())
        .unwrap();
    for t in c.removed_native_tools() {
        assert!(!tools.split(',').any(|x| x == t), "claude keeps {t}");
    }
    assert!(cmd.args.contains(&"--disable-slash-commands".to_string()));
    assert_eq!(
        cmd.env
            .get("CLAUDE_CODE_DISABLE_AUTO_MEMORY")
            .map(String::as_str),
        Some("1")
    );
    assert!(!cmd.args.iter().any(|a| a == "-w" || a == "--worktree"));
    let settings = c
        .render_profile(&profile, &l)
        .into_iter()
        .find(|f| f.home_rel.ends_with("settings.json"))
        .unwrap();
    assert!(settings.contents.contains("\"autoMemoryEnabled\": false"));
    // OpenCode: task/todo tools removed in config.
    let o = adapter(HarnessId::OpenCode);
    let l = launch(
        Role::Orchestrator,
        HarnessId::OpenCode,
        "opencode-go/glm-5.3",
    );
    let cfg = o
        .render_profile(&profile, &l)
        .into_iter()
        .find(|f| f.home_rel.ends_with("opencode.json"))
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&cfg.contents).unwrap();
    for t in o.removed_native_tools() {
        assert_eq!(v["tools"][t], false, "opencode keeps {t}");
    }
    assert!(
        !o.oneshot_command(&profile, &l, "x")
            .args
            .iter()
            .any(|a| a == "--worktree" || a == "-w")
    );
    // Codex: multi-agent, memories, apps, plugins and hooks disabled in config and argv.
    let x = adapter(HarnessId::Codex);
    let l = launch(Role::Orchestrator, HarnessId::Codex, "gpt-5.5");
    let toml = &x.render_profile(&profile, &l)[0].contents;
    for f in x.removed_native_tools() {
        assert!(toml.contains(&format!("{f} = false")), "codex keeps {f}");
        assert!(
            x.live_command(&profile, &l, &SessionStart::New { id: "s".into() })
                .has_args(&["--disable", f])
        );
    }
    // agy cannot remove its tools (docs/spike.md): they are denied and listed.
    let a = adapter(HarnessId::Agy);
    let l = launch(Role::Orchestrator, HarnessId::Agy, "gemini-3.8-flash-low");
    let s = a
        .render_profile(&profile, &l)
        .into_iter()
        .find(|f| f.home_rel.ends_with("df-settings.json"))
        .unwrap();
    for t in a.removed_native_tools() {
        assert!(s.contents.contains(t), "agy does not deny {t}");
    }
    // Every harness: the standards point agents to the factory's own commands.
    let std = profile.instructions(Role::Coder);
    for cmd in [
        "dark-factory team",
        "dark-factory project worktree",
        "dark-factory memory",
    ] {
        assert!(std.contains(cmd), "{cmd}");
    }
}

// ---------------------------------------------------------------- binary resolution

fn install(path: &Path, contents: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn elf() -> Vec<u8> {
    fs::read("/usr/bin/true").expect("an ELF binary to copy")
}

#[test]
fn resolve_binary_prefers_the_native_install_with_the_desktop_path() {
    let home = tempfile::tempdir().unwrap();
    let native = home.path().join(".local/bin/claude");
    install(&native, &elf());
    let got = resolve_binary(
        adapter(HarnessId::ClaudeCode).as_ref(),
        home.path(),
        DESKTOP_PATH,
    )
    .unwrap();
    assert_eq!(got, fs::canonicalize(&native).unwrap());
}

#[test]
fn resolve_binary_refuses_a_wrapper_script() {
    let home = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    install(
        &bin.path().join("claude"),
        b"#!/bin/sh\nexec node /somewhere/cli.js \"$@\"\n",
    );
    let err = resolve_binary(
        adapter(HarnessId::ClaudeCode).as_ref(),
        home.path(),
        bin.path().to_str().unwrap(),
    )
    .unwrap_err();
    assert!(matches!(err, ResolveError::Wrapper { .. }), "{err:?}");
    assert!(err.to_string().contains("#! wrapper script"), "{err}");
}

#[test]
fn resolve_binary_follows_the_codex_node_wrapper_to_its_native_binary() {
    let root = tempfile::tempdir().unwrap();
    let pkg = root.path().join("lib/node_modules/@openai/codex");
    install(&pkg.join("bin/codex.js"), b"#!/usr/bin/env node\n");
    fs::write(pkg.join("package.json"), "{}").unwrap();
    let (triple, sub) = match std::env::consts::ARCH {
        "x86_64" => ("x86_64-unknown-linux-musl", "codex-linux-x64"),
        _ => ("aarch64-unknown-linux-musl", "codex-linux-arm64"),
    };
    let native = pkg.join(format!(
        "node_modules/@openai/{sub}/vendor/{triple}/codex/codex"
    ));
    install(&native, &elf());
    fs::create_dir_all(root.path().join("bin")).unwrap();
    std::os::unix::fs::symlink(pkg.join("bin/codex.js"), root.path().join("bin/codex")).unwrap();
    let home = tempfile::tempdir().unwrap();
    let got = resolve_binary(
        adapter(HarnessId::Codex).as_ref(),
        home.path(),
        root.path().join("bin").to_str().unwrap(),
    )
    .unwrap();
    assert_eq!(got, fs::canonicalize(&native).unwrap());
}

#[test]
fn resolve_binary_not_found_names_where_it_looked() {
    let home = tempfile::tempdir().unwrap();
    let err = resolve_binary(
        adapter(HarnessId::Agy).as_ref(),
        home.path(),
        "/nonexistent",
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("agy not found") && msg.contains("/nonexistent/agy"),
        "{msg}"
    );
}

#[test]
fn one_build_cache_per_project() {
    let target = |cwd: &str, agent: &str| {
        let mut l = launch(Role::Coder, HarnessId::ClaudeCode, "m");
        l.cwd = PathBuf::from(cwd);
        l.agent = agent.into();
        df_harness::base_env(&l)["CARGO_TARGET_DIR"].clone()
    };
    // Every worktree of a project, and its root, build into the same cache.
    assert_eq!(
        target("/lab/projects/toy/worktrees/feat", "coder-1"),
        "/lab/cache/target/toy"
    );
    assert_eq!(
        target("/lab/projects/toy/worktrees/next", "coder-2"),
        "/lab/cache/target/toy"
    );
    assert_eq!(
        target("/lab/projects/toy", "coordinator-toy"),
        "/lab/cache/target/toy"
    );
    assert_eq!(
        target("/lab", "orchestrator"),
        "/lab/cache/target/orchestrator"
    );
}
