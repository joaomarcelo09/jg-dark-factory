//! A stand-in for the `claude` CLI, for tests and `dark-factory e2e --dry-run`: the same
//! command line, the same stream-json and json protocols, and a real session store under
//! `$CLAUDE_CONFIG_DIR/projects/`, so session resume, supervision and handover are exercised
//! for real. Only the model is replaced, by a few deterministic rules:
//!
//! - "my <thing> is <value>" is remembered; "what is my <thing>?" is answered from the session;
//! - `FAKE:hang` never answers, `FAKE:crash` exits mid-turn, `FAKE:limit <secs>` reports a plan
//!   usage limit, `FAKE:context <tokens>` reports a large context, `FAKE:sleep <secs>` waits;
//! - lines after `FAKE-SCRIPT:` are run with `/bin/sh` and their output is the answer;
//! - a handover request is answered with every remembered fact.

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

fn arg_after(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn store(session: &str) -> PathBuf {
    let dir = std::env::var("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".claude")
        });
    dir.join("projects").join(format!("{session}.jsonl"))
}

fn history(session: &str) -> Vec<String> {
    std::fs::read_to_string(store(session))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| v.get("text").and_then(Value::as_str).map(str::to_string))
        .collect()
}

fn append(session: &str, role: &str, text: &str) {
    let p = store(session);
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(p)
        .unwrap();
    let _ = writeln!(f, "{}", json!({"role": role, "text": text}));
}

/// Facts the user stated in the conversation: "my X is Y".
fn facts(hist: &[String]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for h in hist {
        let low = h.to_lowercase();
        let mut rest = low.as_str();
        while let Some(i) = rest.find("my ") {
            let tail = &rest[i + 3..];
            if let Some(j) = tail.find(" is ") {
                let key = tail[..j].trim().to_string();
                let val: String = tail[j + 4..]
                    .split(['.', ',', '\n', ';'])
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !key.is_empty()
                    && key.split_whitespace().count() <= 3
                    && !val.is_empty()
                    && !key.contains('?')
                {
                    out.retain(|(k, _)| *k != key);
                    out.push((key, val));
                }
            }
            rest = &rest[i + 3..];
        }
    }
    out
}

fn answer(hist: &[String], text: &str) -> (String, u64) {
    let low = text.to_lowercase();
    if let Some((_, script)) = text.split_once("FAKE-SCRIPT:") {
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(script.trim())
            .output();
        return match out {
            Ok(o) => (
                format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                )
                .trim()
                .to_string(),
                2000,
            ),
            Err(e) => (format!("script failed: {e}"), 2000),
        };
    }
    // The wake-up worker's job, as its skill describes it.
    if low.contains("watchdog found the lab stalled") {
        let out = std::process::Command::new("dark-factory")
            .args(["team", "restart", "orchestrator"])
            .output();
        return match out {
            Ok(o) => (
                format!(
                    "orchestrator: restarted ({})",
                    String::from_utf8_lossy(&o.stdout).trim()
                ),
                500,
            ),
            Err(e) => (format!("could not restart the orchestrator: {e}"), 500),
        };
    }
    let ctx = text
        .split("FAKE:context ")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(1000 + 50 * hist.len() as u64);
    if low.contains("handover summary") {
        let f = facts(hist);
        let body = f
            .iter()
            .map(|(k, v)| format!("- the user's {k} is {v}"))
            .collect::<Vec<_>>()
            .join("\n");
        return (format!("HANDOVER\n{body}"), 500);
    }
    if let Some(i) = low.find("what is my ") {
        let key = low[i + 11..]
            .trim_end_matches(['?', '.', ' '])
            .trim()
            .to_string();
        let f = facts(hist);
        return match f.iter().find(|(k, _)| *k == key) {
            Some((_, v)) => (format!("Your {key} is {v}."), ctx),
            None => (format!("I don't know your {key}."), ctx),
        };
    }
    (
        format!(
            "ok: {}",
            text.chars().take(80).collect::<String>().replace('\n', " ")
        ),
        ctx,
    )
}

fn result(text: &str, session: &str, ctx: u64, started: Instant, error: bool) -> Value {
    json!({
        "type": "result",
        "subtype": "success",
        "is_error": error,
        "duration_ms": started.elapsed().as_millis() as u64,
        "num_turns": 1,
        "result": text,
        "session_id": session,
        "usage": {"input_tokens": ctx, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0, "output_tokens": 7}
    })
}

fn special(text: &str, session: &str, started: Instant, out: &mut impl Write) -> bool {
    if text.contains("FAKE:hang") {
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }
    if text.contains("FAKE:crash") {
        eprintln!("fake harness: crashing as asked");
        std::process::exit(3);
    }
    if let Some(secs) = text
        .split("FAKE:sleep ")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .and_then(|n| n.parse::<u64>().ok())
    {
        std::thread::sleep(Duration::from_secs(secs));
    }
    // A usage limit hits the first time a message is seen; once the plan resets, it is answered.
    let first_time = history(session)
        .iter()
        .filter(|h| h.as_str() == text)
        .count()
        <= 1;
    if let Some(secs) = text
        .split("FAKE:limit ")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .and_then(|n| n.parse::<i64>().ok())
        .filter(|_| first_time)
    {
        let reset = chrono::Utc::now().timestamp() + secs;
        let _ = writeln!(
            out,
            "{}",
            json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "resetsAt": reset, "rateLimitType": "five_hour", "unifiedWindows": {"five_hour": {"utilization": 1.0, "resetsAt": reset, "status": "rejected"}}}, "session_id": session})
        );
        let _ = writeln!(
            out,
            "{}",
            result(
                &format!("Claude AI usage limit reached|{reset}"),
                session,
                0,
                started,
                true
            )
        );
        let _ = out.flush();
        return true;
    }
    false
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The factory never passes provider API keys: refuse to run if any is present.
    if let Some((k, _)) = std::env::vars().find(|(k, _)| k.ends_with("_API_KEY")) {
        eprintln!("fake harness: {k} must never be set");
        std::process::exit(9);
    }
    if args.iter().any(|a| a == "--version") {
        println!("2.1.332 (Claude Code, fake)");
        return;
    }
    let live = arg_after(&args, "--input-format").as_deref() == Some("stream-json");
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    if live {
        let session = match (
            arg_after(&args, "--session-id"),
            arg_after(&args, "--resume"),
        ) {
            (_, Some(id)) => {
                if !store(&id).exists() {
                    eprintln!("No conversation found with session ID: {id}");
                    std::process::exit(1);
                }
                id
            }
            (Some(id), None) => {
                if store(&id).exists() {
                    eprintln!("Error: Session ID {id} is already in use.");
                    std::process::exit(1);
                }
                append(&id, "system", "session created");
                id
            }
            (None, None) => {
                eprintln!("fake harness: live mode needs --session-id or --resume");
                std::process::exit(2);
            }
        };
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let text = v
                .pointer("/message/content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let started = Instant::now();
            let _ = writeln!(
                out,
                "{}",
                json!({"type": "system", "subtype": "init", "session_id": session, "model": arg_after(&args, "--model"), "tools": arg_after(&args, "--tools")})
            );
            let _ = out.flush();
            append(&session, "user", &text);
            if special(&text, &session, started, &mut out) {
                continue;
            }
            let (reply, ctx) = answer(&history(&session), &text);
            append(&session, "assistant", &reply);
            let _ = writeln!(
                out,
                "{}",
                json!({"type": "assistant", "session_id": session, "message": {"role": "assistant", "content": [{"type": "text", "text": reply}]}})
            );
            let _ = writeln!(out, "{}", result(&reply, &session, ctx, started, false));
            let _ = out.flush();
        }
        return;
    }
    // One-shot: the prompt follows `--`.
    let prompt = args
        .iter()
        .position(|a| a == "--")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_default();
    let session = uuid::Uuid::new_v4().to_string();
    let started = Instant::now();
    if special(&prompt, &session, started, &mut out) {
        std::process::exit(1);
    }
    let (reply, ctx) = answer(&[], &prompt);
    // A streamed one-shot run reports its tool calls before the result, as the real CLI does.
    if arg_after(&args, "--output-format").as_deref() == Some("stream-json") {
        let _ = writeln!(
            out,
            "{}",
            json!({"type": "assistant", "session_id": session, "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_fake", "name": "Bash", "input": {"command": "ls", "description": "List files"}}]}})
        );
    }
    let _ = writeln!(out, "{}", result(&reply, &session, ctx, started, false));
}
