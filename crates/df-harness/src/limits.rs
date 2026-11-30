//! Plan usage-limit recognition and reset-time parsing, shared by the adapters.

use chrono::{DateTime, Duration, Local, NaiveTime, TimeZone, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};

/// A plan usage limit hit by a turn or a job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageLimit {
    /// When the limit resets, if the harness said so.
    pub resets_at: Option<DateTime<Utc>>,
    /// The harness's own message, redacted and shortened.
    pub message: String,
}

/// Phrases that mean "your plan's usage limit is reached" across harnesses and providers.
pub fn looks_like_usage_limit(text: &str) -> bool {
    let t = text.to_lowercase();
    [
        "usage limit",
        "limit reached",
        "hit your limit",
        "hit your usage limit",
        "rate limit exceeded",
        "rate_limit_exceeded",
        "quota exceeded",
        "resource_exhausted",
        "resource exhausted",
        "too many requests",
        "usagelimitexceeded",
        "out of credits",
        "weekly limit",
        "5-hour limit",
    ]
    .iter()
    .any(|p| t.contains(p))
}

/// Parses a reset time from a limit message, relative to `now`.
///
/// Understood shapes: `...|1796059800` (unix seconds), `resets at 2026-12-01T10:00:00Z`,
/// `resets 3pm`, `resets 3:30 pm`, `try again at 5:03 PM`, `try again in 2h 30m`,
/// `try again in 37 minutes`, `retry after 120 seconds`, `in 3 days 2 hours`.
pub fn parse_reset(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let epoch = Regex::new(r"\|(\d{10})\b").unwrap();
    if let Some(c) = epoch.captures(text) {
        return Utc.timestamp_opt(c[1].parse().ok()?, 0).single();
    }
    let iso =
        Regex::new(r"(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2})?(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2}))")
            .unwrap();
    if let Some(c) = iso.captures(text)
        && let Ok(t) = DateTime::parse_from_rfc3339(&c[1])
    {
        return Some(t.with_timezone(&Utc));
    }
    let lower = text.to_lowercase();
    let rel = Regex::new(
        r"(?:in|after)\s+((?:\d+\s*(?:d|days?|h|hrs?|hours?|m|mins?|minutes?|s|secs?|seconds?)\b[\s,and]*)+)",
    )
    .unwrap();
    if let Some(c) = rel.captures(&lower) {
        let part =
            Regex::new(r"(\d+)\s*(d|days?|h|hrs?|hours?|m|mins?|minutes?|s|secs?|seconds?)\b")
                .unwrap();
        let mut total = Duration::zero();
        for p in part.captures_iter(&c[1]) {
            let n: i64 = p[1].parse().ok()?;
            total += match &p[2][..1] {
                "d" => Duration::days(n),
                "h" => Duration::hours(n),
                "m" => Duration::minutes(n),
                _ => Duration::seconds(n),
            };
        }
        if total > Duration::zero() {
            return Some(now + total);
        }
    }
    let clock =
        Regex::new(r"(?:resets?|again at|until)\s*(?:at\s*)?(\d{1,2})(?::(\d{2}))?\s*(am|pm)?")
            .unwrap();
    if let Some(c) = clock.captures(&lower) {
        let mut hour: u32 = c[1].parse().ok()?;
        let minute: u32 = c.get(2).map_or(Ok(0), |m| m.as_str().parse()).ok()?;
        match c.get(3).map(|m| m.as_str()) {
            Some("pm") if hour < 12 => hour += 12,
            Some("am") if hour == 12 => hour = 0,
            None if c.get(2).is_none() => return None,
            _ => {}
        }
        let time = NaiveTime::from_hms_opt(hour, minute, 0)?;
        let local_now = now.with_timezone(&Local);
        let mut candidate = Local
            .from_local_datetime(&local_now.date_naive().and_time(time))
            .earliest()?;
        if candidate <= local_now {
            candidate += Duration::days(1);
        }
        return Some(candidate.with_timezone(&Utc));
    }
    None
}

/// The shared detector: a usage-limit phrase, with the reset time when one is given.
pub fn detect(text: &str, now: DateTime<Utc>) -> Option<UsageLimit> {
    if !looks_like_usage_limit(text) {
        return None;
    }
    let message: String = df_core::redact::redact(text.trim())
        .chars()
        .take(300)
        .collect();
    Some(UsageLimit {
        resets_at: parse_reset(text, now),
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap()
    }

    #[test]
    fn parses_epoch_iso_and_relative() {
        assert_eq!(
            parse_reset("Claude AI usage limit reached|1796059800", now()),
            Utc.timestamp_opt(1796059800, 0).single()
        );
        assert_eq!(
            parse_reset("resets at 2026-12-01T10:00:00Z", now()),
            Some(Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap())
        );
        assert_eq!(
            parse_reset("Please try again in 2h 30m.", now()),
            Some(now() + Duration::minutes(150))
        );
        assert_eq!(
            parse_reset("try again in 3 days 2 hours", now()),
            Some(now() + Duration::hours(74))
        );
        assert_eq!(
            parse_reset("retry after 120 seconds", now()),
            Some(now() + Duration::seconds(120))
        );
    }

    #[test]
    fn parses_clock_times_as_next_occurrence() {
        let t = parse_reset("You've hit your limit · resets 3pm", now()).unwrap();
        assert!(t > now() && t <= now() + Duration::days(1));
        assert_eq!(t.with_timezone(&Local).format("%H:%M").to_string(), "15:00");
        let t = parse_reset("try again at 5:03 PM", now()).unwrap();
        assert_eq!(t.with_timezone(&Local).format("%H:%M").to_string(), "17:03");
    }

    #[test]
    fn ignores_ordinary_errors() {
        assert!(detect("error[E0425]: cannot find value", now()).is_none());
        assert!(detect("5-hour limit reached ∙ resets 3pm", now()).is_some());
    }
}
