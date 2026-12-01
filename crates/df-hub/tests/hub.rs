use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use chrono::{Duration, TimeZone, Utc};
use df_core::roles::{HarnessId, Role};
use df_core::settings::{Usage as UsageSettings, Watchdog as WatchdogSettings};
use df_hub::broker::{Broker, BrokerRequest, Runner};
use df_hub::ci::{CiRun, CiTracker, Verdict, fingerprint};
use df_hub::control::{Control, SlotAnswer};
use df_hub::mail::{Kind, Mail};
use df_hub::usage::{ReportedRate, Throttle, UsageMeter, UsageRecord, max_workers};
use df_hub::watchdog::{Action, Inputs, WatchdogState, decide};

// ---------------------------------------------------------------- usage

fn rec(h: HarnessId, tokens: u64, ts: chrono::DateTime<Utc>) -> UsageRecord {
    UsageRecord {
        ts,
        harness: h,
        model: "m".into(),
        role: Role::Coder,
        agent: "coder-1".into(),
        team: Some("toy".into()),
        project: Some("toy".into()),
        tokens,
        input: 0,
        output: 0,
        cache_read: 0,
        cache_write: 0,
        turns: 1,
        duration_ms: 1500,
    }
}

#[test]
fn usage_throttle_thresholds_change_how_many_workers_run() {
    let dir = tempfile::tempdir().unwrap();
    let meter = UsageMeter::new(dir.path().join("usage.jsonl"));
    let mut s = UsageSettings::default();
    s.window_tokens.insert("claude-code".into(), 1000);
    let now = Utc::now();
    assert_eq!(
        meter.throttle(HarnessId::ClaudeCode, &s, now),
        Throttle::Normal
    );
    assert_eq!(max_workers(Throttle::Normal, 6), 6);
    meter.record(&rec(HarnessId::ClaudeCode, 810, now)).unwrap();
    assert_eq!(
        meter.throttle(HarnessId::ClaudeCode, &s, now),
        Throttle::Reduced
    );
    assert_eq!(max_workers(Throttle::Reduced, 6), 3);
    meter.record(&rec(HarnessId::ClaudeCode, 150, now)).unwrap();
    assert_eq!(
        meter.throttle(HarnessId::ClaudeCode, &s, now),
        Throttle::Stopped
    );
    assert_eq!(max_workers(Throttle::Stopped, 6), 0);
    // Other harnesses are metered separately, and old records leave the window.
    assert_eq!(
        meter.throttle(HarnessId::OpenCode, &s, now),
        Throttle::Normal
    );
    assert_eq!(
        meter.throttle(HarnessId::ClaudeCode, &s, now + Duration::hours(6)),
        Throttle::Normal
    );
}

#[test]
fn usage_throttle_prefers_the_harness_reported_utilization() {
    let dir = tempfile::tempdir().unwrap();
    let meter = UsageMeter::new(dir.path().join("usage.jsonl"));
    let s = UsageSettings::default();
    let now = Utc::now();
    meter
        .record_rate(ReportedRate {
            harness: HarnessId::ClaudeCode,
            utilization: 0.97,
            resets_at: Some((now + Duration::hours(1)).timestamp()),
            ts: now,
        })
        .unwrap();
    assert_eq!(
        meter.throttle(HarnessId::ClaudeCode, &s, now),
        Throttle::Stopped
    );
}

#[test]
fn usage_throttle_report_groups_by_harness_role_team_project_and_day() {
    let dir = tempfile::tempdir().unwrap();
    let meter = UsageMeter::new(dir.path().join("usage.jsonl"));
    let now = Utc::now();
    meter.record(&rec(HarnessId::ClaudeCode, 100, now)).unwrap();
    meter.record(&rec(HarnessId::OpenCode, 40, now)).unwrap();
    let r = meter.report(&UsageSettings::default(), now);
    assert_eq!(r.by_harness["claude-code"].tokens, 100);
    assert_eq!(r.by_harness_role["opencode/coder"].tokens, 40);
    assert_eq!(r.by_harness_team["claude-code/toy"].duration_ms, 1500);
    assert_eq!(r.by_harness_project["opencode/toy"].turns, 1);
    assert!(r.by_day_harness.keys().any(|k| k.ends_with("/claude-code")));
}

// ---------------------------------------------------------------- CI

fn run(test: &str, log: &str) -> CiRun {
    CiRun {
        workflow: "CI".into(),
        job: "test".into(),
        failing_steps: vec!["cargo test".into()],
        failing_tests: vec![test.into()],
        log: log.into(),
    }
}

#[test]
fn ci_fingerprint_ignores_paths_lines_hashes_and_times() {
    let a = run(
        "parser::tests::empty",
        "2026-11-30T10:00:01Z error[E0308]: mismatched types\n --> /home/runner/work/x/x/src/parser.rs:42:13\nhash 3f9a2b1c0d\nfinished in 1.52s",
    );
    let b = run(
        "parser::tests::empty",
        "2026-12-01T22:13:44Z error[E0308]: mismatched types\n --> /Users/ci/build/src/parser.rs:57:9\nhash 77aa01bc9e\nfinished in 0.98s",
    );
    assert_eq!(
        fingerprint(&a).id,
        fingerprint(&b).id,
        "{:?}\n{:?}",
        fingerprint(&a),
        fingerprint(&b)
    );
    let c = run(
        "parser::tests::empty",
        "error[E0425]: cannot find value `x` in this scope",
    );
    assert_ne!(fingerprint(&a).id, fingerprint(&c).id);
    let d = run("lexer::tests::eof", "error[E0308]: mismatched types");
    assert_ne!(
        fingerprint(&a).id,
        fingerprint(&d).id,
        "different failing test, different problem"
    );
}

#[test]
fn ci_same_problem_limit_counts_per_fingerprint() {
    let mut t = CiTracker::default();
    // Three red runs, three different problems: progress, never escalated.
    for (i, err) in [
        "error[E0308]: mismatched types",
        "error[E0425]: cannot find value",
        "test x panicked at assertion failed",
    ]
    .iter()
    .enumerate()
    {
        match t.record_failure("toy#7", &run(&format!("t{i}"), err), 3, 10) {
            Verdict::FixAgain {
                attempt,
                new_problem,
                ..
            } => assert_eq!((attempt, new_problem), (1, true)),
            v => panic!("escalated on a new problem: {v:?}"),
        }
    }
    // The same problem three times: escalated with the fingerprint and logs.
    let mut t = CiTracker::default();
    let same = run("t", "error[E0308]: mismatched types\n --> src/a.rs:1:1");
    assert!(matches!(
        t.record_failure("toy#8", &same, 3, 10),
        Verdict::FixAgain { attempt: 1, .. }
    ));
    assert!(matches!(
        t.record_failure("toy#8", &same, 3, 10),
        Verdict::FixAgain { attempt: 2, .. }
    ));
    match t.record_failure("toy#8", &same, 3, 10) {
        Verdict::Escalate {
            attempts,
            fingerprint,
            logs,
        } => {
            assert_eq!(attempts, 3);
            assert!(fingerprint.signature.contains("mismatched types"));
            assert!(logs.contains("E0308"));
        }
        v => panic!("not escalated: {v:?}"),
    }
}

#[test]
fn ci_same_problem_limit_backstop_stops_churn_and_zero_turns_it_off() {
    let mut t = CiTracker::default();
    let mut last = None;
    for i in 0..5 {
        last = Some(t.record_failure(
            "toy#9",
            &run(
                &format!("t{i}"),
                &format!("error kind {}", ["a", "b", "c", "d", "e"][i]),
            ),
            3,
            4,
        ));
    }
    assert!(matches!(
        last.unwrap(),
        Verdict::Backstop {
            cycles: 5,
            limit: 4,
            ..
        }
    ));
    let mut t = CiTracker::default();
    for i in 0..30 {
        let v = t.record_failure(
            "toy#10",
            &run(
                &format!("t{i}"),
                &format!("error number {i} unique{}", "x".repeat(i)),
            ),
            3,
            0,
        );
        assert!(
            matches!(v, Verdict::FixAgain { .. }),
            "backstop 0 must be off: {v:?}"
        );
    }
}

// ---------------------------------------------------------------- control

#[test]
fn control_slot_refuses_with_reasons() {
    let now = Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap();
    let mut c = Control::default();
    assert_eq!(c.slot("claude-code", 0, 2, now), SlotAnswer::Granted);
    match c.slot("claude-code", 2, 2, now) {
        SlotAnswer::Refused { reason } => assert!(reason.contains("slot limit"), "{reason}"),
        a => panic!("{a:?}"),
    }
    let until = c.pause_for_limit(
        "claude-code",
        Some(now + Duration::hours(2)),
        "limit reached",
        120,
        now,
    );
    assert_eq!(until, now + Duration::hours(2) + Duration::seconds(120));
    match c.slot("claude-code", 0, 2, now) {
        SlotAnswer::Refused { reason } => assert!(reason.contains("paused until"), "{reason}"),
        a => panic!("{a:?}"),
    }
    assert_eq!(
        c.slot("opencode", 0, 2, now),
        SlotAnswer::Granted,
        "a limit on one plan does not stop another"
    );
    assert_eq!(
        c.slot("claude-code", 0, 2, until + Duration::seconds(1)),
        SlotAnswer::Granted
    );
    c.killed = true;
    assert!(
        matches!(c.slot("opencode", 0, 2, now), SlotAnswer::Refused { reason } if reason.contains("kill switch"))
    );
}

// ---------------------------------------------------------------- watchdog

#[test]
fn watchdog_wakes_three_times_then_escalates_and_ignores_usage_pauses() {
    let s = WatchdogSettings::default();
    let mut st = WatchdogState::default();
    let t0 = Utc::now();
    let down = |now| Inputs {
        now,
        heartbeat: Some(t0 - Duration::minutes(30)),
        orchestrator_alive: false,
        paused_for_usage: false,
        lab_running: true,
    };
    assert_eq!(decide(&s, &mut st, &down(t0)), Action::Wake { attempt: 1 });
    assert!(matches!(
        decide(&s, &mut st, &down(t0 + Duration::minutes(5))),
        Action::Wait { .. }
    ));
    assert_eq!(
        decide(&s, &mut st, &down(t0 + Duration::minutes(10))),
        Action::Wake { attempt: 2 }
    );
    assert_eq!(
        decide(&s, &mut st, &down(t0 + Duration::minutes(20))),
        Action::Wake { attempt: 3 }
    );
    assert!(matches!(
        decide(&s, &mut st, &down(t0 + Duration::minutes(30))),
        Action::Escalate { .. }
    ));
    let mut st = WatchdogState::default();
    let paused = Inputs {
        paused_for_usage: true,
        ..down(t0)
    };
    assert_eq!(decide(&s, &mut st, &paused), Action::Healthy);
    let fresh = Inputs {
        heartbeat: Some(t0),
        orchestrator_alive: true,
        ..down(t0)
    };
    assert_eq!(decide(&s, &mut st, &fresh), Action::Healthy);
}

// ---------------------------------------------------------------- broker

struct FakeRunner(Mutex<Vec<String>>);

impl Runner for FakeRunner {
    fn run(&self, _cwd: &Path, program: &str, args: &[String]) -> Result<String, String> {
        let line = format!("{program} {}", args.join(" "));
        self.0.lock().unwrap().push(line.clone());
        if line.contains(" rev-parse ") {
            return Ok("abc1234\n".into());
        }
        if line.contains("mergeable") {
            return Ok(serde_json::json!({
                "state": "OPEN", "title": "Add parser", "headRefName": "feat/parser",
                "baseRefName": "develop", "mergeable": "MERGEABLE",
                "url": "https://github.com/acme/toy/pull/12",
                "statusCheckRollup": [{"name": "check", "status": "IN_PROGRESS", "conclusion": ""}]
            })
            .to_string());
        }
        if line.contains("statusCheckRollup") {
            // PR 14 is red, every other PR green.
            let failed = line.contains(" 14 ");
            return Ok(serde_json::json!({"statusCheckRollup": [
                {"name": "check", "status": "COMPLETED",
                 "conclusion": if failed { "FAILURE" } else { "SUCCESS" },
                 "detailsUrl": "https://github.com/acme/toy/actions/runs/46490207079/job/142100462987"},
                {"context": "GitGuardian", "state": "SUCCESS", "targetUrl": "https://example.invalid"}
            ]})
            .to_string());
        }
        if line.contains("baseRefName") {
            return Ok(if line.contains(" 13 ") {
                "main".into()
            } else {
                "develop".into()
            });
        }
        Ok("ok".into())
    }
}

#[test]
fn broker_pushes_from_a_host_mirror_and_only_merges_into_develop() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("projects/toy/repo/.git")).unwrap();
    let runner = FakeRunner(Mutex::new(vec![]));
    let b = Broker {
        projects_dir: dir.path().join("projects"),
        mirrors_dir: dir.path().join("broker"),
        repos: BTreeMap::from([("toy".to_string(), "acme/toy".to_string())]),
        state_file: dir.path().join("pushes.json"),
        daily_push_cap: 2,
        integration_branch: "develop".into(),
        runner: &runner,
    };
    let push = |br: &str| {
        b.handle(&BrokerRequest::Push {
            project: "toy".into(),
            branch: br.into(),
        })
    };
    assert!(push("feat/x").ok);
    let calls = runner.0.lock().unwrap().clone();
    let push_line = calls.iter().find(|c| c.contains(" push ")).unwrap();
    assert!(
        push_line.contains("core.hooksPath=/dev/null")
            && push_line.contains("https://github.com/acme/toy.git"),
        "{push_line}"
    );
    assert!(
        !calls
            .iter()
            .any(|c| c.contains(" push ") && c.contains("projects/toy/repo")),
        "pushed from the agents' clone"
    );
    for protected in ["main", "develop"] {
        let r = push(protected);
        assert!(!r.ok && r.output.contains("never pushes"), "{}", r.output);
    }
    assert!(push("feat/y").ok);
    let r = push("feat/z");
    assert!(!r.ok && r.output.contains("daily push cap"), "{}", r.output);
    let r = b.handle(&BrokerRequest::PrMerge {
        project: "toy".into(),
        pr: 13,
    });
    assert!(
        !r.ok && r.output.contains("only merges into develop"),
        "{}",
        r.output
    );
    assert!(
        b.handle(&BrokerRequest::PrMerge {
            project: "toy".into(),
            pr: 12
        })
        .ok
    );
    // A red PR is never merged; its logs come from the run, not the job id.
    let r = b.handle(&BrokerRequest::PrMerge {
        project: "toy".into(),
        pr: 14,
    });
    assert!(!r.ok && r.output.contains("not green"), "{}", r.output);
    assert!(
        !runner
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.contains("pr merge 14")),
        "merged a red PR"
    );
    let r = b.handle(&BrokerRequest::CiStatus {
        project: "toy".into(),
        pr: 14,
    });
    assert!(r.ok && r.output.starts_with("ci: fail"), "{}", r.output);
    let r = b.handle(&BrokerRequest::CiLogs {
        project: "toy".into(),
        pr: 14,
    });
    assert!(r.ok, "{}", r.output);
    assert!(
        runner
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.starts_with("gh run view 46490207079 --job 142100462987 --log-failed")),
        "{:?}",
        runner.0.lock().unwrap()
    );
    let r = b.handle(&BrokerRequest::Push {
        project: "../etc".into(),
        branch: "x".into(),
    });
    assert!(!r.ok);
}

#[test]
fn broker_syncs_the_integration_branch_and_reports_a_pr() {
    let dir = tempfile::tempdir().unwrap();
    let runner = FakeRunner(Mutex::new(vec![]));
    let b = Broker {
        projects_dir: dir.path().join("projects"),
        mirrors_dir: dir.path().join("broker"),
        repos: BTreeMap::from([("toy".to_string(), "acme/toy".to_string())]),
        state_file: dir.path().join("pushes.json"),
        daily_push_cap: 2,
        integration_branch: "develop".into(),
        runner: &runner,
    };
    let r = b.handle(&BrokerRequest::Sync {
        project: "toy".into(),
    });
    assert!(r.ok, "{}", r.output);
    assert_eq!(r.output, "mirror-synced: yes (develop at abc1234)");
    let calls = runner.0.lock().unwrap().clone();
    let fetch = calls.iter().find(|c| c.contains(" fetch ")).unwrap();
    assert!(
        fetch.contains("core.hooksPath=/dev/null")
            && fetch.contains("https://github.com/acme/toy.git")
            && fetch.contains("+refs/heads/develop:refs/heads/develop")
            && fetch.contains("broker/toy.git"),
        "{fetch}"
    );
    // Only the integration branch, only from the registered repository.
    assert!(
        !b.handle(&BrokerRequest::Sync {
            project: "ghost".into()
        })
        .ok
    );
    let r = b.handle(&BrokerRequest::PrStatus {
        project: "toy".into(),
        pr: 12,
    });
    assert!(r.ok, "{}", r.output);
    for want in [
        "pr: #12 Add parser",
        "state: OPEN",
        "branch: feat/parser -> develop",
        "mergeable: MERGEABLE",
        "ci: pending",
    ] {
        assert!(r.output.contains(want), "{want}: {}", r.output);
    }
    // The wire names the Coordinator's CLI sends.
    let v: BrokerRequest = serde_json::from_value(
        serde_json::json!({"action": "pr-status", "project": "toy", "pr": 3}),
    )
    .unwrap();
    assert_eq!(
        v,
        BrokerRequest::PrStatus {
            project: "toy".into(),
            pr: 3
        }
    );
    let v: BrokerRequest =
        serde_json::from_value(serde_json::json!({"action": "sync", "project": "toy"})).unwrap();
    assert_eq!(
        v,
        BrokerRequest::Sync {
            project: "toy".into()
        }
    );
}

// ---------------------------------------------------------------- mail

#[test]
fn mail_round_trip_ack_and_redaction() {
    let dir = tempfile::tempdir().unwrap();
    let mail = Mail::new(dir.path());
    let m = mail
        .send(
            "user",
            "orchestrator",
            "my repository is acme/widgets",
            Kind::Chat,
            None,
        )
        .unwrap();
    mail.send(
        "orchestrator",
        "user",
        "token ghp_0123456789abcdefghijklmnopqrstuvwxyz",
        Kind::Chat,
        Some(m.id.clone()),
    )
    .unwrap();
    assert_eq!(mail.pending("orchestrator").len(), 1);
    mail.ack("orchestrator", &m.id).unwrap();
    assert!(mail.pending("orchestrator").is_empty());
    let conv = mail.conversation();
    assert_eq!(conv.len(), 2);
    assert!(!conv[1].body.contains("ghp_"));
    assert!(mail.send("a", "../x", "b", Kind::Chat, None).is_err());
}

#[test]
fn ci_summary_reads_check_runs_and_statuses() {
    use df_hub::broker::{CiVerdict, ci_summary, run_and_job};
    let v = |j: serde_json::Value| ci_summary(&j.to_string()).unwrap();
    let pending = v(serde_json::json!({"statusCheckRollup": [
        {"name": "check", "status": "IN_PROGRESS", "conclusion": ""},
        {"context": "lint", "state": "SUCCESS"}]}));
    assert_eq!(pending.verdict, CiVerdict::Pending);
    assert!(pending.text.starts_with("ci: pending"), "{}", pending.text);
    let none = v(serde_json::json!({"statusCheckRollup": []}));
    assert_eq!(none.verdict, CiVerdict::Pass);
    assert!(none.text.contains("no checks"));
    let err = v(
        serde_json::json!({"statusCheckRollup": [{"context": "ext", "state": "ERROR", "targetUrl": "u"}]}),
    );
    assert_eq!(
        (err.verdict, err.failed_urls),
        (CiVerdict::Fail, vec!["u".to_string()])
    );
    assert_eq!(
        run_and_job("https://github.com/o/r/actions/runs/11/job/22"),
        Some(("11".into(), Some("22".into())))
    );
    assert_eq!(
        run_and_job("https://github.com/o/r/actions/runs/11"),
        Some(("11".into(), None))
    );
    assert_eq!(run_and_job("https://dashboard.gitguardian.com"), None);
}

fn parts(
    h: HarnessId,
    input: u64,
    output: u64,
    cache_write: u64,
    cache_read: u64,
    ts: chrono::DateTime<Utc>,
) -> UsageRecord {
    UsageRecord {
        input,
        output,
        cache_write,
        cache_read,
        tokens: input + output + cache_write,
        ..rec(h, 0, ts)
    }
}

#[test]
fn usage_window_ignores_cache_reads() {
    let dir = tempfile::tempdir().unwrap();
    let meter = UsageMeter::new(dir.path().join("usage.jsonl"));
    let mut s = UsageSettings::default();
    s.window_tokens.insert("opencode".into(), 1000);
    let now = Utc::now();
    // 100 counted tokens, 5000 cache reads: far above the cap if cache reads counted.
    meter
        .record(&parts(HarnessId::OpenCode, 60, 30, 10, 5000, now))
        .unwrap();
    assert_eq!(s.cache_read_weight, 0.0);
    let f = meter.window_fraction(HarnessId::OpenCode, &s, now);
    assert!((f - 0.1).abs() < 1e-9, "{f}");
    assert_eq!(
        meter.throttle(HarnessId::OpenCode, &s, now),
        Throttle::Normal
    );
    // With a weight, cache reads count at that weight.
    s.cache_read_weight = 0.1;
    let f = meter.window_fraction(HarnessId::OpenCode, &s, now);
    assert!((f - 0.6).abs() < 1e-9, "{f}");
    // The report keeps the parts apart and says what it rests on.
    let r = meter.report(&s, now);
    assert_eq!(r.by_harness["opencode"].cache_read, 5000);
    assert_eq!(r.by_harness["opencode"].input, 60);
    let w = &r.window["opencode"];
    assert_eq!(
        (w.used_tokens, w.cap_tokens, w.window_hours),
        (600, 1000, 5)
    );
    assert_eq!(
        w.describe("opencode"),
        "opencode estimate 600 of 1.0k tokens in 5h"
    );
}

#[test]
fn usage_old_records_still_parse() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("usage.jsonl");
    let now = Utc::now();
    let old = format!(
        r#"{{"ts":"{}","harness":"opencode","model":"m","role":"coder","agent":"coder-1","tokens":500,"turns":2,"duration_ms":10}}"#,
        now.to_rfc3339()
    );
    std::fs::write(&path, format!("{old}\n")).unwrap();
    let meter = UsageMeter::new(&path);
    let recs = meter.records();
    assert_eq!(recs.len(), 1);
    assert_eq!((recs[0].input, recs[0].cache_read), (0, 0));
    let mut s = UsageSettings::default();
    s.window_tokens.insert("opencode".into(), 1000);
    // It counts by its `tokens`, whatever the cache read weight.
    for w in [0.0, 1.0] {
        s.cache_read_weight = w;
        let f = meter.window_fraction(HarnessId::OpenCode, &s, now);
        assert!((f - 0.5).abs() < 1e-9, "{f}");
    }
    assert_eq!(meter.report(&s, now).by_harness["opencode"].tokens, 500);
}

#[test]
fn usage_reported_limit_still_stops() {
    let dir = tempfile::tempdir().unwrap();
    let meter = UsageMeter::new(dir.path().join("usage.jsonl"));
    let s = UsageSettings::default();
    let now = Utc::now();
    // Mostly cache reads: the estimate stays low, so only the reported limit can stop it.
    meter
        .record(&parts(HarnessId::OpenCode, 10, 10, 0, 50_000_000, now))
        .unwrap();
    assert_eq!(
        meter.throttle(HarnessId::OpenCode, &s, now),
        Throttle::Normal
    );
    let mut c = Control::default();
    assert_eq!(c.slot("opencode", 0, 4, now), SlotAnswer::Granted);
    let reset = now + Duration::hours(2);
    let until = c.pause_for_limit("opencode", Some(reset), "usage limit reached", 120, now);
    match c.slot("opencode", 0, 4, now) {
        SlotAnswer::Refused { reason } => assert!(reason.contains("paused until"), "{reason}"),
        a => panic!("{a:?}"),
    }
    // Other harnesses are unaffected; after the reset the harness is open again.
    assert_eq!(c.slot("claude-code", 0, 4, now), SlotAnswer::Granted);
    let mut c2 = c.clone();
    c2.expire(until + Duration::seconds(1));
    assert_eq!(
        c2.slot("opencode", 0, 4, until + Duration::seconds(1)),
        SlotAnswer::Granted
    );
    // A utilization the harness reports itself also stops it, whatever the estimate says.
    meter
        .record_rate(ReportedRate {
            harness: HarnessId::OpenCode,
            utilization: 0.99,
            resets_at: Some(reset.timestamp()),
            ts: now,
        })
        .unwrap();
    assert_eq!(
        meter.throttle(HarnessId::OpenCode, &s, now),
        Throttle::Stopped
    );
}
