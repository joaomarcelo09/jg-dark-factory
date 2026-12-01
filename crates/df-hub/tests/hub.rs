use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use chrono::{Duration, TimeZone, Utc};
use df_core::roles::{HarnessId, Role, SlotKind};
use df_core::settings::{Usage as UsageSettings, Watchdog as WatchdogSettings};
use df_hub::broker::{Broker, BrokerRequest, Runner};
use df_hub::ci::{CiRun, CiTracker, Verdict, fingerprint};
use df_hub::control::{Control, SlotAnswer};
use df_hub::mail::{Kind, Mail};
use df_hub::proto::HubRequest;
use df_hub::usage::{UsageMeter, UsageRecord};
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
        turns: 1,
        duration_ms: 1500,
    }
}

#[test]
fn usage_report_groups_by_harness_role_team_project_and_day() {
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

fn t(secs: u32) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap() + Duration::seconds(secs as i64)
}

fn ask(
    c: &mut Control,
    agent: &str,
    kind: SlotKind,
    running: u32,
    now: chrono::DateTime<Utc>,
) -> SlotAnswer {
    c.slot(agent, "claude-code", kind, running, now)
}

#[test]
fn control_slot_refuses_with_reasons_and_never_queues() {
    let now = t(0);
    let mut c = Control::default();
    assert_eq!(
        ask(&mut c, "coder-1", SlotKind::Worker, 0, now),
        SlotAnswer::Granted
    );
    // A pause tied to a harness only blocks that harness.
    let until = now + Duration::hours(2);
    c.pauses.push(df_hub::control::Pause {
        kind: df_hub::control::PauseKind::User,
        reason: "paused by the user".into(),
        until: Some(until),
        harness: Some("claude-code".into()),
    });
    match ask(&mut c, "coder-2", SlotKind::Worker, 0, now) {
        SlotAnswer::Refused { reason } => assert!(reason.contains("paused until"), "{reason}"),
        a => panic!("{a:?}"),
    }
    assert_eq!(c.worker_queue.len(), 0, "a refused ask never queues");
    assert_eq!(
        c.slot("coder-3", "opencode", SlotKind::Worker, 0, now),
        SlotAnswer::Granted
    );
    assert_eq!(
        c.slot(
            "coder-4",
            "claude-code",
            SlotKind::Worker,
            0,
            until + Duration::seconds(1)
        ),
        SlotAnswer::Granted
    );
    c.killed = true;
    assert!(
        matches!(ask(&mut c, "coder-5", SlotKind::Worker, 1, now), SlotAnswer::Refused { reason } if reason.contains("kill switch"))
    );
    assert!(
        matches!(c.slot("coordinator-1", "opencode", SlotKind::Coordinator, 1, now), SlotAnswer::Refused { reason } if reason.contains("kill switch"))
    );
    assert!(c.worker_queue.is_empty() && c.coordinator_queue.is_empty());
}

#[test]
fn control_slot_queues_workers_in_fifo_order_with_positions() {
    let mut c = Control::default();
    // While a worker runs, askers join a FIFO queue with 1-based positions.
    assert_eq!(
        ask(&mut c, "coder-1", SlotKind::Worker, 1, t(0)),
        SlotAnswer::Queued { position: 1 }
    );
    assert_eq!(
        ask(&mut c, "coder-2", SlotKind::Worker, 1, t(5)),
        SlotAnswer::Queued { position: 2 }
    );
    assert_eq!(
        ask(&mut c, "coder-3", SlotKind::Worker, 1, t(10)),
        SlotAnswer::Queued { position: 3 }
    );
    // Re-asking keeps the place and never duplicates the entry.
    assert_eq!(
        ask(&mut c, "coder-2", SlotKind::Worker, 1, t(20)),
        SlotAnswer::Queued { position: 2 }
    );
    assert_eq!(c.worker_queue.len(), 3);
    // A back-of-the-line asker is not granted even when the slot is idle: the front goes first.
    assert_eq!(
        ask(&mut c, "coder-2", SlotKind::Worker, 0, t(30)),
        SlotAnswer::Queued { position: 2 }
    );
    // The front asker is granted once nothing of its kind runs, and leaves the queue.
    assert_eq!(
        ask(&mut c, "coder-1", SlotKind::Worker, 0, t(40)),
        SlotAnswer::Granted
    );
    assert_eq!(
        ask(&mut c, "coder-2", SlotKind::Worker, 0, t(50)),
        SlotAnswer::Granted
    );
    assert_eq!(
        ask(&mut c, "coder-3", SlotKind::Worker, 0, t(55)),
        SlotAnswer::Granted
    );
    assert!(c.worker_queue.is_empty());
}

#[test]
fn control_slot_drops_stale_queue_entries() {
    let mut c = Control::default();
    assert_eq!(
        ask(&mut c, "coder-1", SlotKind::Worker, 1, t(0)),
        SlotAnswer::Queued { position: 1 }
    );
    assert_eq!(
        ask(&mut c, "coder-2", SlotKind::Worker, 1, t(30)),
        SlotAnswer::Queued { position: 2 }
    );
    // coder-1 last asked 61 s ago: it is dropped, so the line is never blocked by a dead asker.
    assert_eq!(
        ask(&mut c, "coder-2", SlotKind::Worker, 1, t(61)),
        SlotAnswer::Queued { position: 1 }
    );
    assert_eq!(c.worker_queue.len(), 1);
    // The stale drop applies to the coordinator queue too.
    assert_eq!(
        ask(&mut c, "coordinator-1", SlotKind::Coordinator, 1, t(61)),
        SlotAnswer::Queued { position: 1 }
    );
    assert_eq!(
        ask(&mut c, "coordinator-2", SlotKind::Coordinator, 1, t(130)),
        SlotAnswer::Queued { position: 1 }
    );
    assert_eq!(c.coordinator_queue.len(), 1);
}

#[test]
fn control_slot_never_queues_the_orchestrator() {
    let mut c = Control::default();
    for running in [0u32, 5] {
        assert_eq!(
            c.slot(
                "orchestrator",
                "claude-code",
                SlotKind::Orchestrator,
                running,
                t(0)
            ),
            SlotAnswer::Granted
        );
    }
    assert!(c.worker_queue.is_empty() && c.coordinator_queue.is_empty());
}

#[test]
fn control_slot_keeps_separate_queues_per_kind() {
    let mut c = Control::default();
    // A busy coordinator slot queues coordinators, not workers.
    assert_eq!(
        ask(&mut c, "coordinator-2", SlotKind::Coordinator, 1, t(0)),
        SlotAnswer::Queued { position: 1 }
    );
    assert_eq!(
        ask(&mut c, "coder-1", SlotKind::Worker, 1, t(0)),
        SlotAnswer::Queued { position: 1 }
    );
    assert_eq!(c.worker_queue.len(), 1);
    assert_eq!(c.coordinator_queue.len(), 1);
    // Each kind is granted on its own: the queued coordinator gets the coordinator slot
    // while the worker is still waiting behind a running worker.
    assert_eq!(
        ask(&mut c, "coordinator-2", SlotKind::Coordinator, 0, t(10)),
        SlotAnswer::Granted
    );
    assert_eq!(
        ask(&mut c, "coder-1", SlotKind::Worker, 1, t(10)),
        SlotAnswer::Queued { position: 1 }
    );
}

#[test]
fn control_slot_cancel_removes_a_queued_agent() {
    let mut c = Control::default();
    ask(&mut c, "coder-1", SlotKind::Worker, 1, t(0));
    ask(&mut c, "coder-2", SlotKind::Worker, 1, t(0));
    ask(&mut c, "coordinator-1", SlotKind::Coordinator, 1, t(0));
    assert!(c.cancel("coder-1"));
    assert_eq!(
        ask(&mut c, "coder-2", SlotKind::Worker, 1, t(10)),
        SlotAnswer::Queued { position: 1 }
    );
    // Cancelling an agent that is not queued is a no-op that reports false.
    assert!(!c.cancel("coder-1"));
    assert!(!c.cancel("orchestrator"));
    assert!(c.cancel("coordinator-1"));
    assert!(c.worker_queue.len() == 1 && c.coordinator_queue.is_empty());
}

#[test]
fn control_and_slot_requests_survive_repeated_polls_and_old_payloads() {
    // The queue is persisted in control.json, so it survives repeated polls and reloads.
    let dir = tempfile::tempdir().unwrap();
    let mut c = Control::default();
    assert_eq!(
        ask(&mut c, "coder-1", SlotKind::Worker, 1, t(0)),
        SlotAnswer::Queued { position: 1 }
    );
    c.save(dir.path()).unwrap();
    let mut c2 = Control::load(dir.path());
    assert_eq!(
        ask(&mut c2, "coder-1", SlotKind::Worker, 1, t(30)),
        SlotAnswer::Queued { position: 1 }
    );
    // A slot request from before the role field existed still parses.
    let old =
        r#"{"op":"slot","agent":"coder-1","harness":"claude-code","running":3,"worker":true}"#;
    match serde_json::from_str::<HubRequest>(old).unwrap() {
        HubRequest::Slot { role, worker, .. } => {
            assert!(role.is_none() && worker);
        }
        r => panic!("{r:?}"),
    }
    // A request with a role keeps it, and the answer carries the queue position.
    let new = r#"{"op":"slot","agent":"coder-1","harness":"claude-code","running":3,"worker":true,"role":"coder"}"#;
    match serde_json::from_str::<HubRequest>(new).unwrap() {
        HubRequest::Slot {
            role: Some(role), ..
        } => assert_eq!(role, Role::Coder),
        r => panic!("{r:?}"),
    }
    assert_eq!(
        serde_json::to_value(SlotAnswer::Queued { position: 1 }).unwrap(),
        serde_json::json!({"answer": "queued", "position": 1})
    );
}

// ---------------------------------------------------------------- watchdog

#[test]
fn watchdog_wakes_three_times_then_escalates() {
    let s = WatchdogSettings::default();
    let mut st = WatchdogState::default();
    let t0 = Utc::now();
    let down = |now| Inputs {
        now,
        heartbeat: Some(t0 - Duration::minutes(30)),
        orchestrator_alive: false,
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

#[test]
fn control_drops_old_usage_limit_pauses_on_load() {
    // A control.json written before the lab stopped pausing for usage limits.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        Control::path(dir.path()),
        r#"{"pauses":[{"kind":"usage_limit","reason":"opencode usage limit reached","until":"2099-01-01T00:00:00Z","harness":"opencode"},{"kind":"user","reason":"paused by the user","until":null}],"killed":true,"parked":[{"agent":"coder-30","message":"worker:coder-30","parked_at":"2026-12-01T11:27:07Z"}]}"#,
    )
    .unwrap();
    let c = Control::load(dir.path());
    assert!(c.killed);
    assert_eq!(c.pauses.len(), 1);
    assert_eq!(c.pauses[0].kind, df_hub::control::PauseKind::User);
}
