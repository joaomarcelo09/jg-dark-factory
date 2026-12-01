//! The usage refusal and `dark-factory usage` inside the lab, through the hub (no lab start).

use std::os::unix::net::UnixListener;
use std::path::Path;

use chrono::Utc;
use df_cli::host::hub::Hub;
use df_core::paths::{LabPaths, StatePaths};
use df_core::roles::{HarnessId, Role};
use df_hub::control::SlotAnswer;
use df_hub::proto::{HubReply, HubRequest};
use df_hub::usage::{UsageMeter, UsageRecord};

fn hub(root: &Path) -> std::sync::Arc<Hub> {
    let state = StatePaths::new(root.join("state"));
    std::fs::create_dir_all(&state.root).unwrap();
    let lab = state.lab("t");
    std::fs::create_dir_all(&lab.dir).unwrap();
    Hub::new(state, LabPaths { ..lab })
}

fn record(meter: &UsageMeter, h: HarnessId, input: u64, cache_read: u64) {
    meter
        .record(&UsageRecord {
            ts: Utc::now(),
            harness: h,
            model: "m".into(),
            role: Role::Coder,
            agent: "coder-1".into(),
            team: None,
            project: None,
            tokens: input,
            input,
            output: 0,
            cache_read,
            cache_write: 0,
            turns: 1,
            duration_ms: 1000,
        })
        .unwrap();
}

fn slot(hub: &Hub, harness: &str) -> SlotAnswer {
    let r = hub.handle(HubRequest::Slot {
        agent: "coder-1".into(),
        harness: harness.into(),
        running: 0,
        worker: true,
    });
    assert!(r.ok);
    serde_json::from_value(r.data).unwrap()
}

#[test]
fn usage_refusal_names_estimate() {
    let root = tempfile::tempdir().unwrap();
    let hub = hub(root.path());
    let meter = UsageMeter::new(hub.lab.usage());
    // Cache reads alone never stop a harness.
    record(&meter, HarnessId::OpenCode, 1000, 90_000_000);
    assert_eq!(slot(&hub, "opencode"), SlotAnswer::Granted);
    // 5.9M counted tokens of the default 6.0M cap in 5h.
    record(&meter, HarnessId::OpenCode, 5_900_000, 0);
    match slot(&hub, "opencode") {
        SlotAnswer::Refused { reason } => {
            assert!(
                reason.contains("opencode estimate 5.9M of 6.0M tokens in 5h"),
                "{reason}"
            );
            assert!(
                reason.contains("another harness may still have room"),
                "{reason}"
            );
        }
        a => panic!("{a:?}"),
    }
}

#[test]
fn usage_command_works_in_lab() {
    let root = tempfile::tempdir().unwrap();
    let hub = hub(root.path());
    record(
        &UsageMeter::new(hub.lab.usage()),
        HarnessId::OpenCode,
        1200,
        7_700_000,
    );
    // A stand-in for df-init's socket that relays `usage` to the hub, as the real one does.
    let sock = root.path().join("init.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let h = hub.clone();
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Write};
        let (s, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&s).read_line(&mut line).unwrap();
        let req: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(req["op"], "usage");
        let r: HubReply = h.handle(HubRequest::UsageReport);
        let reply = serde_json::json!({"ok": r.ok, "error": r.error, "data": r.data});
        writeln!(&s, "{reply}").unwrap();
    });
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_dark-factory"))
        .arg("usage")
        .env("DF_INIT_SOCKET", &sock)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("cache read"), "{text}");
    assert!(text.contains("7700000"), "{text}");
    assert!(text.contains("window opencode:"), "{text}");
    assert!(text.contains("opencode estimate"), "{text}");
}
