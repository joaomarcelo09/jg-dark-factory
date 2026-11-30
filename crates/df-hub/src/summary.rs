//! The daily summary posted to the chat: delivered, in progress, blocked (and why), and usage
//! spent per harness.

use chrono::{DateTime, Duration, Utc};
use df_core::model::{Board, ProjectState};

use crate::usage::UsageRecord;

pub fn daily(board: &Board, usage: &[UsageRecord], now: DateTime<Utc>) -> String {
    let since = now - Duration::hours(24);
    let mut s = format!("## Daily summary — {}\n\n", now.format("%Y-%m-%d"));
    let section = |title: &str, items: Vec<String>, s: &mut String| {
        s.push_str(&format!("### {title}\n\n"));
        if items.is_empty() {
            s.push_str("- none\n");
        } else {
            for i in items {
                s.push_str(&format!("- {i}\n"));
            }
        }
        s.push('\n');
    };
    let delivered = board
        .projects
        .iter()
        .filter(|p| {
            p.state == ProjectState::Delivered
                && p.delivered
                    .as_deref()
                    .and_then(|d| DateTime::parse_from_rfc3339(d).ok())
                    .is_some_and(|d| d.with_timezone(&Utc) >= since)
        })
        .map(|p| {
            format!(
                "**{}** ({}) — {} PR(s) merged",
                p.name,
                p.repo,
                p.merged_prs.len()
            )
        })
        .collect();
    section("Delivered", delivered, &mut s);
    let progress = board
        .projects
        .iter()
        .filter(|p| matches!(p.state, ProjectState::InProgress | ProjectState::Queued))
        .map(|p| {
            format!("**{}** ({}) — {:?}", p.name, p.repo, p.state)
                .replace("InProgress", "in progress")
                .replace("Queued", "queued")
        })
        .collect();
    section("In progress", progress, &mut s);
    let blocked = board
        .projects
        .iter()
        .filter(|p| p.state == ProjectState::Blocked)
        .map(|p| {
            format!(
                "**{}** — {}",
                p.name,
                p.blocked_reason.as_deref().unwrap_or("no reason recorded")
            )
        })
        .collect();
    section("Blocked", blocked, &mut s);
    s.push_str(
        "### Usage (last 24 h)\n\n| Harness | Tokens | Turns | Time |\n|---|---:|---:|---:|\n",
    );
    let mut per: std::collections::BTreeMap<&str, (u64, u64, u64)> = Default::default();
    for r in usage.iter().filter(|r| r.ts >= since) {
        let e = per.entry(r.harness.as_str()).or_default();
        e.0 += r.tokens;
        e.1 += r.turns;
        e.2 += r.duration_ms;
    }
    if per.is_empty() {
        s.push_str("| — | 0 | 0 | 0 min |\n");
    }
    for (h, (t, n, ms)) in per {
        s.push_str(&format!("| {h} | {t} | {n} | {} min |\n", ms / 60_000));
    }
    s
}
