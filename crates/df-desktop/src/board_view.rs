//! The Board's data: which task goes in which column, in what order, and how many the column
//! holds after filtering. Rendering lives in `app`; this module is pure so the rules can be
//! tested without iced.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use df_core::status::AgentStatus;
use df_core::tasks::{
    ReviewDecision, Task, TaskColumn, TaskList, TaskStatus, TestStatus, parse_task_key,
};

use crate::observations;
use crate::theme::PillTone;

/// How many Done cards a column shows before the "Show older" button.
pub const DONE_PAGE: usize = 20;

/// The Board's scope: one project chip (`None` means every project) and the search text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub project: Option<String>,
    pub query: String,
}

impl Filter {
    /// Whether a task matches the current scope and search.
    pub fn matches(&self, task: &Task) -> bool {
        if let Some(project) = &self.project
            && task.project.trim() != project
        {
            return false;
        }
        let query = self.query.trim().to_lowercase();
        if query.is_empty() {
            return true;
        }
        let contains = |value: &str| value.to_lowercase().contains(&query);
        contains(&task.title)
            || contains(&task.project)
            || contains(&task.repo)
            || task.assigned_worker.as_deref().is_some_and(&contains)
            || task.agent.as_deref().is_some_and(&contains)
            || task.log.last().is_some_and(|entry| contains(&entry.text))
            || task
                .merged_prs
                .iter()
                .any(|number| number.to_string().contains(&query))
    }
}

/// A project scope chip and how many tasks it holds, before any filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectCount {
    pub project: String,
    pub count: usize,
}

/// The project chips of the scope bar, alphabetically. Counts are taken from the unfiltered list,
/// so selecting a scope or typing a search never changes them. Tasks without a project still
/// count in "All Projects" but have no chip of their own.
pub fn project_counts(list: &TaskList) -> Vec<ProjectCount> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for task in &list.tasks {
        let project = task.project.trim();
        if !project.is_empty() {
            *counts.entry(project).or_default() += 1;
        }
    }
    counts
        .into_iter()
        .map(|(project, count)| ProjectCount {
            project: project.to_string(),
            count,
        })
        .collect()
}

/// The Active Workers chip: the same value the Lab header shows, from the one selector.
pub fn active_workers(agents: &[AgentStatus]) -> usize {
    observations::derive(agents).active_count
}

/// A card's sub-status pill: what it says and the colour it is drawn in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusPill {
    pub label: &'static str,
    pub tone: PillTone,
}

/// The pill of a task's status. A pill only adds information the column does not already show,
/// so it never repeats the column name.
///
/// The task model has no separate sub-status field: `BLOCKED` comes from the waiting flag (or a
/// `blocked:` note), `FAILED` from a failed test pass (or a `failed:` note), `REOPENED` from a
/// task that was Done before, `RETRYING` from returning to Working, and `CHANGES REQUESTED` from
/// a review that asked for changes.
pub fn status_pill(task: &Task) -> Option<StatusPill> {
    match task.column() {
        TaskColumn::Backlog => backlog_pill(task),
        TaskColumn::InProgress => in_progress_pill(task),
        TaskColumn::Review => review_pill(task),
        TaskColumn::Done => done_pill(task),
    }
}

fn backlog_pill(task: &Task) -> Option<StatusPill> {
    if task.waiting.is_some() || latest_note_starts(task, "blocked:") {
        Some(StatusPill {
            label: "BLOCKED",
            tone: PillTone::Warning,
        })
    } else if task.status == TaskStatus::OnQueue {
        Some(StatusPill {
            label: "QUEUED",
            tone: PillTone::Neutral,
        })
    } else {
        None
    }
}

fn in_progress_pill(task: &Task) -> Option<StatusPill> {
    let failed_test = task
        .test_result
        .as_ref()
        .is_some_and(|result| result.status == TestStatus::Fail);
    if failed_test || latest_note_starts(task, "failed:") {
        return Some(StatusPill {
            label: "FAILED",
            tone: PillTone::Danger,
        });
    }

    let was_done = task
        .history
        .iter()
        .any(|step| step.status == TaskStatus::Done);
    if was_done || latest_note_starts(task, "reopened:") {
        return Some(StatusPill {
            label: "REOPENED",
            tone: PillTone::Warning,
        });
    }

    let working_steps = task
        .history
        .iter()
        .filter(|step| step.status == TaskStatus::Working)
        .count();
    if working_steps > 1 || latest_note_starts(task, "retrying:") {
        return Some(StatusPill {
            label: "RETRYING",
            tone: PillTone::Warning,
        });
    }
    None
}

fn review_pill(task: &Task) -> Option<StatusPill> {
    let changes = task
        .review_result
        .as_ref()
        .is_some_and(|result| result.decision == ReviewDecision::Changes);
    if changes {
        return Some(StatusPill {
            label: "CHANGES REQUESTED",
            tone: PillTone::Warning,
        });
    }
    match task.status {
        TaskStatus::Testing => Some(StatusPill {
            label: "VERIFYING",
            tone: PillTone::Info,
        }),
        TaskStatus::Review => Some(StatusPill {
            label: "REVIEWING",
            tone: PillTone::Info,
        }),
        _ => None,
    }
}

fn done_pill(task: &Task) -> Option<StatusPill> {
    match task.status {
        TaskStatus::ToCommit => Some(StatusPill {
            label: "TO COMMIT",
            tone: PillTone::Warning,
        }),
        TaskStatus::ToPush => Some(StatusPill {
            label: "TO PUSH",
            tone: PillTone::Warning,
        }),
        TaskStatus::ToOpenPr => Some(StatusPill {
            label: "TO OPEN PR",
            tone: PillTone::Warning,
        }),
        TaskStatus::ToMerge => Some(StatusPill {
            label: "TO MERGE",
            tone: PillTone::Warning,
        }),
        TaskStatus::Done if latest_note_starts(task, "cancelled") => Some(StatusPill {
            label: "CLOSED",
            tone: PillTone::Neutral,
        }),
        TaskStatus::Done if latest_note_starts(task, "closed:") => Some(StatusPill {
            label: "CLOSED",
            tone: PillTone::Neutral,
        }),
        TaskStatus::Done if !task.merged_prs.is_empty() => Some(StatusPill {
            label: "MERGED",
            tone: PillTone::Success,
        }),
        TaskStatus::Done => Some(StatusPill {
            label: "DONE",
            tone: PillTone::Success,
        }),
        _ => None,
    }
}

/// The coloured prefix of a log note, as a byte length into `text` and its tone.
pub fn note_prefix(text: &str) -> Option<(usize, PillTone)> {
    const PREFIXES: [(&str, PillTone); 3] = [
        ("reopened:", PillTone::Warning),
        ("blocked:", PillTone::Warning),
        ("failed:", PillTone::Danger),
    ];
    PREFIXES
        .iter()
        .find(|(prefix, _)| starts_with(text, prefix))
        .map(|(prefix, tone)| (prefix.len(), *tone))
}

/// Cuts `text` to `max_chars` characters, ending in an ellipsis when it does not fit.
pub fn ellipsize(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut short: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    short.push('…');
    short
}

fn latest_note_starts(task: &Task, prefix: &str) -> bool {
    task.log
        .last()
        .is_some_and(|entry| starts_with(&entry.text, prefix))
}

fn starts_with(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// The one merged-PR count text of the Board: cards and the detail drawer use the same format.
pub fn merged_prs_label(count: usize) -> String {
    format!("⤴ {count} merged PRs")
}

/// One stage of a task's history with the time that stage lasted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageSpan {
    pub status: TaskStatus,
    pub worker: Option<String>,
    /// When the task entered the stage, exactly as stored.
    pub at: String,
    /// Time between this entry and the next; for the last stage, until the task finished or now.
    pub duration: Option<String>,
}

/// The task's stage history with the time spent in each stage: from an entry to the next one.
/// The last stage lasts until the task finished (Done) or the current time.
pub fn stage_spans(task: &Task, now: DateTime<Utc>) -> Vec<StageSpan> {
    task.history
        .iter()
        .enumerate()
        .map(|(index, step)| {
            let start = parse_time(&step.at);
            let end = match task
                .history
                .get(index + 1)
                .and_then(|next| parse_time(&next.at))
            {
                Some(next) => Some(next),
                None if task.status == TaskStatus::Done => finished(task).or(start),
                None => Some(now),
            };
            let duration = match (start, end) {
                (Some(start), Some(end)) if end >= start => {
                    Some(duration_label((end - start).num_seconds()))
                }
                _ => None,
            };
            StageSpan {
                status: step.status,
                worker: step.worker.clone(),
                at: step.at.clone(),
                duration,
            }
        })
        .collect()
}

/// A stage duration: `5m 0s`, `1h 4m` or `2d 3h`.
fn duration_label(seconds: i64) -> String {
    let seconds = seconds.max(0);
    if seconds >= 86_400 {
        format!("{}d {}h", seconds / 86_400, (seconds % 86_400) / 3_600)
    } else if seconds >= 3_600 {
        format!("{}h {}m", seconds / 3_600, (seconds % 3_600) / 60)
    } else {
        format!("{}m {}s", seconds / 60, seconds % 60)
    }
}

/// The meta row's time text, which depends on the column: how long the task has been queued,
/// active, in its stage, or finished.
pub fn time_label(task: &Task, now: DateTime<Utc>) -> Option<String> {
    Some(match task.column() {
        TaskColumn::Backlog => format!("queued {}", ago(now, queue_time(task)?)),
        TaskColumn::InProgress => format!(
            "active {}",
            ago(now, stage_time(task).or_else(|| activity(task))?)
        ),
        TaskColumn::Review => format!("elapsed: {}", elapsed(now, stage_time(task)?)),
        TaskColumn::Done => ago(now, finished(task)?),
    })
}

/// `2h ago`-style age of a timestamp; future timestamps are "just now".
fn ago(now: DateTime<Utc>, then: DateTime<Utc>) -> String {
    let seconds = (now - then).num_seconds().max(0);
    match seconds {
        0..=9 => "just now".to_string(),
        10..=59 => format!("{seconds}s ago"),
        60..=3599 => format!("{}m ago", seconds / 60),
        3600..=86399 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86400),
    }
}

/// `6m 12s` spent in a stage, or `1h 4m` once it passes an hour.
fn elapsed(now: DateTime<Utc>, since: DateTime<Utc>) -> String {
    let seconds = (now - since).num_seconds().max(0);
    if seconds >= 3600 {
        format!("{}h {}m", seconds / 3600, (seconds % 3600) / 60)
    } else {
        format!("{}m {}s", seconds / 60, seconds % 60)
    }
}

/// One column: its cards in display order and the count for the header badge.
#[derive(Debug)]
pub struct Column<'a> {
    pub column: TaskColumn,
    /// The cards to draw, sorted and (for Done) capped to [`DONE_PAGE`].
    pub tasks: Vec<&'a Task>,
    /// Every matching task in the column, including the Done cards "Show older" would reveal.
    pub count: usize,
}

impl Column<'_> {
    /// Done cards hidden behind the "Show older" button.
    pub fn hidden(&self) -> usize {
        self.count - self.tasks.len()
    }
}

/// The four columns in their left-to-right order.
#[derive(Debug)]
pub struct Board<'a> {
    pub columns: [Column<'a>; 4],
}

/// Builds the Board from the task list. Every task lands in exactly one column; Done keeps only
/// the newest [`DONE_PAGE`] cards unless `show_older` is set.
pub fn build<'a>(list: &'a TaskList, filter: &Filter, show_older: bool) -> Board<'a> {
    let mut buckets: [Vec<&Task>; 4] = std::array::from_fn(|_| Vec::new());
    for task in list.tasks.iter().filter(|task| filter.matches(task)) {
        let index = TaskColumn::ALL
            .iter()
            .position(|column| *column == task.column())
            .expect("every task column is one of the four Board columns");
        buckets[index].push(task);
    }

    let columns = TaskColumn::ALL
        .into_iter()
        .zip(buckets)
        .map(|(column, mut tasks)| {
            sort(column, &mut tasks);
            let count = tasks.len();
            if column == TaskColumn::Done && !show_older {
                tasks.truncate(DONE_PAGE);
            }
            Column {
                column,
                tasks,
                count,
            }
        })
        .collect::<Vec<_>>()
        .try_into()
        .expect("one column per Board column");

    Board { columns }
}

/// The column order: Backlog by queue order, active work by latest activity (newest first),
/// Done by finish time (newest first).
fn sort(column: TaskColumn, tasks: &mut [&Task]) {
    match column {
        TaskColumn::Backlog => tasks.sort_by_key(|task| (queue_time(task), key_number(task))),
        TaskColumn::InProgress | TaskColumn::Review => tasks.sort_by(|a, b| {
            activity(b)
                .cmp(&activity(a))
                .then_with(|| key_number(a).cmp(&key_number(b)))
        }),
        TaskColumn::Done => tasks.sort_by(|a, b| {
            finished(b)
                .cmp(&finished(a))
                .then_with(|| key_number(a).cmp(&key_number(b)))
        }),
    }
}

/// Queue order is when the task entered its current stage, oldest first; its first log entry is
/// the fallback for older files.
fn queue_time(task: &Task) -> Option<DateTime<Utc>> {
    stage_time(task).or_else(|| task.log.first().and_then(|entry| parse_time(&entry.at)))
}

/// The latest activity: entering the current stage, or its most recent log entry.
fn activity(task: &Task) -> Option<DateTime<Utc>> {
    let log = task
        .log
        .iter()
        .rev()
        .find_map(|entry| parse_time(&entry.at));
    match (stage_time(task), log) {
        (Some(stage), Some(log)) => Some(stage.max(log)),
        (stage, log) => stage.or(log),
    }
}

/// When the task reached Done, falling back to its latest activity.
fn finished(task: &Task) -> Option<DateTime<Utc>> {
    task.finished_at
        .as_deref()
        .and_then(parse_time)
        .or_else(|| activity(task))
}

fn stage_time(task: &Task) -> Option<DateTime<Utc>> {
    task.stage_entered_at.as_deref().and_then(parse_time)
}

fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

/// Numeric key order, so `DF-10` sorts after `DF-2`.
fn key_number(task: &Task) -> u64 {
    parse_task_key(&task.key).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use df_core::tasks::{TaskStatus, task_key};

    fn task(number: u64, status: TaskStatus) -> Task {
        Task {
            key: task_key(number),
            title: format!("Task {number}"),
            status,
            ..Task::default()
        }
    }

    fn keys<'a>(tasks: &[&'a Task]) -> Vec<&'a str> {
        tasks.iter().map(|task| task.key.as_str()).collect()
    }

    #[test]
    fn every_status_lands_in_its_column() {
        let list = TaskList {
            tasks: vec![
                task(1, TaskStatus::Backlog),
                task(2, TaskStatus::OnQueue),
                task(3, TaskStatus::Working),
                task(4, TaskStatus::Testing),
                task(5, TaskStatus::Review),
                task(6, TaskStatus::ToCommit),
                task(7, TaskStatus::ToPush),
                task(8, TaskStatus::ToOpenPr),
                task(9, TaskStatus::ToMerge),
                task(10, TaskStatus::Done),
            ],
        };
        let board = build(&list, &Filter::default(), true);
        let columns: Vec<Vec<&str>> = board.columns.iter().map(|c| keys(&c.tasks)).collect();
        assert_eq!(columns[0], ["DF-1", "DF-2"]);
        assert_eq!(columns[1], ["DF-3"]);
        assert_eq!(columns[2], ["DF-4", "DF-5"]);
        assert_eq!(columns[3], ["DF-6", "DF-7", "DF-8", "DF-9", "DF-10"]);
        assert_eq!(board.columns.map(|column| column.count), [2, 1, 2, 5]);
    }

    #[test]
    fn one_project_with_several_stages_is_on_several_columns() {
        let mut list = TaskList::default();
        for (number, status) in [
            (1, TaskStatus::Backlog),
            (2, TaskStatus::Working),
            (3, TaskStatus::Done),
        ] {
            let mut task = task(number, status);
            task.project = "toy".into();
            list.tasks.push(task);
        }
        let filter = Filter {
            project: Some("toy".into()),
            ..Filter::default()
        };
        let board = build(&list, &filter, true);
        assert_eq!(keys(&board.columns[0].tasks), ["DF-1"]);
        assert_eq!(keys(&board.columns[1].tasks), ["DF-2"]);
        assert_eq!(keys(&board.columns[2].tasks), Vec::<&str>::new());
        assert_eq!(keys(&board.columns[3].tasks), ["DF-3"]);
    }

    #[test]
    fn backlog_keeps_queue_order() {
        let mut list = TaskList::default();
        for (number, entered) in [
            (3, "2026-01-01T03:00:00Z"),
            (1, "2026-01-01T01:00:00Z"),
            (2, "2026-01-01T02:00:00Z"),
        ] {
            let mut task = task(number, TaskStatus::OnQueue);
            task.stage_entered_at = Some(entered.into());
            list.tasks.push(task);
        }
        let board = build(&list, &Filter::default(), true);
        assert_eq!(keys(&board.columns[0].tasks), ["DF-1", "DF-2", "DF-3"]);
    }

    #[test]
    fn active_columns_sort_by_latest_activity() {
        let mut list = TaskList::default();
        let mut oldest = task(1, TaskStatus::Working);
        oldest.stage_entered_at = Some("2026-01-01T01:00:00Z".into());
        let mut newest = task(2, TaskStatus::Working);
        newest.stage_entered_at = Some("2026-01-01T02:00:00Z".into());
        let mut logging = task(3, TaskStatus::Working);
        logging.stage_entered_at = Some("2026-01-01T01:30:00Z".into());
        logging.log.push(df_core::tasks::TaskLogEntry {
            at: "2026-01-01T04:00:00Z".into(),
            who: "coder".into(),
            text: "still working".into(),
        });
        list.tasks = vec![oldest, newest, logging];

        let board = build(&list, &Filter::default(), true);
        assert_eq!(keys(&board.columns[1].tasks), ["DF-3", "DF-2", "DF-1"]);
    }

    #[test]
    fn done_is_newest_first_and_capped_to_twenty() {
        let mut list = TaskList::default();
        for number in 1..=25 {
            let mut task = task(number, TaskStatus::Done);
            task.finished_at = Some(format!("2026-01-01T00:00:{number:02}Z"));
            list.tasks.push(task);
        }
        let board = build(&list, &Filter::default(), false);
        let done = &board.columns[3];
        assert_eq!(done.count, 25);
        assert_eq!(done.tasks.len(), DONE_PAGE);
        assert_eq!(done.hidden(), 5);
        assert_eq!(done.tasks.first().unwrap().key, "DF-25");
        assert_eq!(done.tasks.last().unwrap().key, "DF-6");

        let expanded = build(&list, &Filter::default(), true);
        assert_eq!(expanded.columns[3].tasks.len(), 25);
        assert_eq!(expanded.columns[3].hidden(), 0);
    }

    #[test]
    fn filters_narrow_the_columns_but_not_the_other_columns_matching() {
        let mut list = TaskList::default();
        let mut matched = task(1, TaskStatus::Working);
        matched.project = "toy".into();
        matched.title = "Fix the parser".into();
        let mut other = task(2, TaskStatus::Working);
        other.project = "shop".into();
        list.tasks = vec![matched, other];

        let by_project = build(
            &list,
            &Filter {
                project: Some("toy".into()),
                ..Filter::default()
            },
            true,
        );
        assert_eq!(by_project.columns[1].count, 1);

        let by_query = build(
            &list,
            &Filter {
                query: "PARSER".into(),
                ..Filter::default()
            },
            true,
        );
        assert_eq!(keys(&by_query.columns[1].tasks), ["DF-1"]);
    }

    #[test]
    fn the_search_matches_every_card_field_case_insensitively() {
        let mut task = task(1, TaskStatus::Working);
        task.title = "Fix the parser".into();
        task.project = "widgets".into();
        task.repo = "acme/widgets".into();
        task.assigned_worker = Some("coder-7".into());
        task.agent = Some("agent-x".into());
        task.merged_prs = vec![4242];
        task.log.push(note("latest note says parsed"));

        for query in [
            "PARSER", "widgets", "acme", "CODER-7", "agent-x", "parsed", "4242",
        ] {
            let filter = Filter {
                query: query.into(),
                ..Filter::default()
            };
            assert!(filter.matches(&task), "{query:?} did not match the card");
        }

        let miss = Filter {
            query: "nowhere".into(),
            ..Filter::default()
        };
        assert!(!miss.matches(&task));
    }

    #[test]
    fn the_search_uses_only_the_latest_note() {
        let mut task = task(1, TaskStatus::Working);
        task.log = vec![note("old parser detail"), note("newest line")];

        let old = Filter {
            query: "old parser".into(),
            ..Filter::default()
        };
        assert!(
            !old.matches(&task),
            "an older log entry is not the latest note"
        );

        let latest = Filter {
            query: "newest".into(),
            ..Filter::default()
        };
        assert!(latest.matches(&task));
    }

    #[test]
    fn the_project_scope_narrows_the_columns() {
        let mut list = TaskList::default();
        let mut toy = task(1, TaskStatus::Working);
        toy.project = "toy".into();
        let mut shop = task(2, TaskStatus::Working);
        shop.project = "shop".into();
        list.tasks = vec![toy, shop];

        let filter = Filter {
            project: Some("toy".into()),
            ..Filter::default()
        };
        assert!(filter.matches(&list.tasks[0]));
        assert!(!filter.matches(&list.tasks[1]));
    }

    #[test]
    fn chip_counts_ignore_filters_while_column_counts_respect_them() {
        let mut list = TaskList::default();
        let mut toy_working = task(1, TaskStatus::Working);
        toy_working.project = "toy".into();
        toy_working.title = "Fix the parser".into();
        let mut toy_done = task(2, TaskStatus::Done);
        toy_done.project = "toy".into();
        let mut shop = task(3, TaskStatus::Working);
        shop.project = "shop".into();
        list.tasks = vec![toy_working, toy_done, shop];

        assert_eq!(
            project_counts(&list),
            [
                ProjectCount {
                    project: "shop".into(),
                    count: 1,
                },
                ProjectCount {
                    project: "toy".into(),
                    count: 2,
                },
            ]
        );

        let filter = Filter {
            project: Some("toy".into()),
            query: "parser".into(),
        };
        let board = build(&list, &filter, true);
        assert_eq!(
            board.columns.map(|column| column.count),
            [0, 1, 0, 0],
            "column counts follow the scope and search"
        );

        let unfiltered = build(&list, &Filter::default(), true);
        assert_eq!(
            unfiltered.columns.map(|column| column.count),
            [0, 2, 0, 1],
            "the whole list is still there for the chips"
        );
    }

    #[test]
    fn the_active_workers_chip_is_the_lab_header_count() {
        use df_core::roles::{HarnessId, Role};
        use df_core::status::{AgentState, AgentStatus};

        let agent = |name: &str, role: Role, state: AgentState| AgentStatus {
            name: name.into(),
            role,
            team: Some("main".into()),
            project: None,
            harness: HarnessId::ClaudeCode,
            model: "sonnet".into(),
            effort: None,
            pid: None,
            state,
            queued_position: None,
            session_id: None,
            turn_started: None,
            last_event: None,
            restarts: 0,
            started_by: None,
            cwd: None,
            warnings: Vec::new(),
        };
        let agents = vec![
            agent("orchestrator", Role::Orchestrator, AgentState::Working),
            agent("coordinator-main", Role::Coordinator, AgentState::Working),
            agent("coder-1", Role::Coder, AgentState::Working),
            agent("coder-2", Role::Coder, AgentState::Idle),
            agent("reviewer-1", Role::Reviewer, AgentState::Failed),
        ];

        assert_eq!(active_workers(&agents), 2);
        assert_eq!(
            active_workers(&agents),
            observations::derive(&agents).active_count,
            "the Board chip and the Lab header must use the same selector"
        );
    }

    fn pill(label: &'static str, tone: PillTone) -> Option<StatusPill> {
        Some(StatusPill { label, tone })
    }

    fn note(text: &str) -> df_core::tasks::TaskLogEntry {
        df_core::tasks::TaskLogEntry {
            at: "2026-01-01T00:00:00Z".into(),
            who: "coder".into(),
            text: text.into(),
        }
    }

    fn stage(status: TaskStatus) -> df_core::tasks::StageChange {
        df_core::tasks::StageChange {
            status,
            worker: None,
            at: "2026-01-01T00:00:00Z".into(),
        }
    }

    #[test]
    fn backlog_pills_are_queued_and_blocked_only() {
        let mut backlog = task(1, TaskStatus::Backlog);
        assert_eq!(status_pill(&backlog), None);

        backlog.status = TaskStatus::OnQueue;
        assert_eq!(status_pill(&backlog), pill("QUEUED", PillTone::Neutral));

        backlog.waiting = Some(df_core::tasks::Waiting {
            reason: "which color?".into(),
            question: None,
        });
        assert_eq!(
            status_pill(&backlog),
            pill("BLOCKED", PillTone::Warning),
            "a waiting task is blocked before it is merely queued"
        );

        backlog.waiting = None;
        backlog.log.push(note("blocked: waiting for the user"));
        assert_eq!(status_pill(&backlog), pill("BLOCKED", PillTone::Warning));
    }

    #[test]
    fn in_progress_pills_cover_failed_reopened_retrying() {
        let mut working = task(1, TaskStatus::Working);
        assert_eq!(status_pill(&working), None, "working normally has no pill");

        working.test_result = Some(df_core::tasks::TestResult {
            status: TestStatus::Fail,
            worker: Some("tester-1".into()),
            summary: "one failure".into(),
            failures: vec!["board counts".into()],
            at: "2026-01-01T00:00:00Z".into(),
        });
        assert_eq!(
            status_pill(&working),
            pill("FAILED", PillTone::Danger),
            "a failed test is louder than any history"
        );

        working.test_result = None;
        working.history.push(stage(TaskStatus::Done));
        assert_eq!(status_pill(&working), pill("REOPENED", PillTone::Warning));

        working.history = vec![
            stage(TaskStatus::Working),
            stage(TaskStatus::Review),
            stage(TaskStatus::Working),
        ];
        assert_eq!(status_pill(&working), pill("RETRYING", PillTone::Warning));

        working.history.clear();
        working.log.push(note("failed: the parser test failed"));
        assert_eq!(status_pill(&working), pill("FAILED", PillTone::Danger));
    }

    #[test]
    fn review_pills_are_verifying_reviewing_and_changes_requested() {
        let mut testing = task(1, TaskStatus::Testing);
        assert_eq!(status_pill(&testing), pill("VERIFYING", PillTone::Info));

        testing.status = TaskStatus::Review;
        assert_eq!(status_pill(&testing), pill("REVIEWING", PillTone::Info));

        testing.review_result = Some(df_core::tasks::ReviewResult {
            decision: ReviewDecision::Changes,
            worker: Some("reviewer-1".into()),
            findings: Vec::new(),
            at: "2026-01-01T00:00:00Z".into(),
        });
        assert_eq!(
            status_pill(&testing),
            pill("CHANGES REQUESTED", PillTone::Warning)
        );
    }

    #[test]
    fn done_pills_are_done_merged_closed_or_the_git_step() {
        let mut done = task(1, TaskStatus::Done);
        assert_eq!(status_pill(&done), pill("DONE", PillTone::Success));

        done.merged_prs = vec![7];
        assert_eq!(status_pill(&done), pill("MERGED", PillTone::Success));

        done.merged_prs.clear();
        done.log.push(note("cancelled"));
        assert_eq!(status_pill(&done), pill("CLOSED", PillTone::Neutral));

        done.log.clear();
        for (status, label) in [
            (TaskStatus::ToCommit, "TO COMMIT"),
            (TaskStatus::ToPush, "TO PUSH"),
            (TaskStatus::ToOpenPr, "TO OPEN PR"),
            (TaskStatus::ToMerge, "TO MERGE"),
        ] {
            done.status = status;
            assert_eq!(status_pill(&done), pill(label, PillTone::Warning));
        }
    }

    #[test]
    fn log_note_prefixes_carry_their_tone() {
        assert_eq!(
            note_prefix("reopened: the user asked again"),
            Some((9, PillTone::Warning))
        );
        assert_eq!(
            note_prefix("blocked: need an answer"),
            Some((8, PillTone::Warning))
        );
        assert_eq!(
            note_prefix("Failed: tests are red"),
            Some((7, PillTone::Danger))
        );
        assert_eq!(note_prefix("merged PR #7"), None);
    }

    #[test]
    fn long_project_names_end_in_an_ellipsis() {
        assert_eq!(ellipsize("dark-factory", 14), "dark-factory");
        assert_eq!(ellipsize("jg-dark-factory", 8), "jg-dark…");
        assert_eq!(ellipsize("", 4), "");
    }

    fn at(value: &str) -> DateTime<Utc> {
        parse_time(value).unwrap()
    }

    #[test]
    fn merged_pr_counts_use_one_format_everywhere() {
        assert_eq!(merged_prs_label(0), "⤴ 0 merged PRs");
        assert_eq!(merged_prs_label(1), "⤴ 1 merged PRs");
        assert_eq!(merged_prs_label(19), "⤴ 19 merged PRs");
    }

    fn stage_entry(status: TaskStatus, worker: &str, at: &str) -> df_core::tasks::StageChange {
        df_core::tasks::StageChange {
            status,
            worker: Some(worker.into()),
            at: at.into(),
        }
    }

    #[test]
    fn stage_history_reports_each_stage_worker_and_duration() {
        let mut task = task(1, TaskStatus::Done);
        task.history = vec![
            stage_entry(TaskStatus::Backlog, "coordinator", "2026-01-01T10:00:00Z"),
            stage_entry(TaskStatus::Working, "coder-1", "2026-01-01T10:05:00Z"),
            stage_entry(TaskStatus::Done, "coder-1", "2026-01-01T10:20:00Z"),
        ];
        task.finished_at = Some("2026-01-01T10:45:00Z".into());

        let spans = stage_spans(&task, at("2026-01-01T12:00:00Z"));
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].status, TaskStatus::Backlog);
        assert_eq!(spans[0].worker.as_deref(), Some("coordinator"));
        assert_eq!(spans[0].at, "2026-01-01T10:00:00Z");
        assert_eq!(spans[0].duration.as_deref(), Some("5m 0s"));
        assert_eq!(spans[1].worker.as_deref(), Some("coder-1"));
        assert_eq!(spans[1].duration.as_deref(), Some("15m 0s"));
        assert_eq!(
            spans[2].duration.as_deref(),
            Some("25m 0s"),
            "the last stage runs until the task finished, not until now"
        );
    }

    #[test]
    fn the_last_open_stage_runs_until_now_and_long_durations_use_hours_and_days() {
        let mut working = task(1, TaskStatus::Working);
        working.history = vec![
            stage_entry(TaskStatus::Backlog, "coordinator", "2026-01-01T08:00:00Z"),
            stage_entry(TaskStatus::Working, "coder-1", "2026-01-01T10:00:00Z"),
        ];
        let spans = stage_spans(&working, at("2026-01-01T12:00:00Z"));
        assert_eq!(spans[0].duration.as_deref(), Some("2h 0m"));
        assert_eq!(spans[1].duration.as_deref(), Some("2h 0m"));

        assert_eq!(duration_label(90), "1m 30s");
        assert_eq!(duration_label(3_840), "1h 4m");
        assert_eq!(duration_label(180_000), "2d 2h");
        assert!(stage_spans(&task(2, TaskStatus::Working), at("2026-01-01T12:00:00Z")).is_empty());
    }

    #[test]
    fn time_labels_follow_the_column_and_use_the_stage_clock() {
        let now = at("2026-01-01T12:00:00Z");

        let mut backlog = task(1, TaskStatus::OnQueue);
        backlog.stage_entered_at = Some("2026-01-01T11:55:00Z".into());
        assert_eq!(time_label(&backlog, now).as_deref(), Some("queued 5m ago"));

        let mut working = task(2, TaskStatus::Working);
        working.stage_entered_at = Some("2026-01-01T11:57:00Z".into());
        assert_eq!(time_label(&working, now).as_deref(), Some("active 3m ago"));

        let mut review = task(3, TaskStatus::Review);
        review.stage_entered_at = Some("2026-01-01T11:53:48Z".into());
        assert_eq!(time_label(&review, now).as_deref(), Some("elapsed: 6m 12s"));

        let mut done = task(4, TaskStatus::Done);
        done.finished_at = Some("2026-01-01T10:00:00Z".into());
        assert_eq!(time_label(&done, now).as_deref(), Some("2h ago"));

        let bare = task(5, TaskStatus::Working);
        assert_eq!(time_label(&bare, now), None);
    }

    #[test]
    fn stage_elapsed_switches_to_hours_after_an_hour() {
        let now = at("2026-01-01T12:00:00Z");
        let mut review = task(1, TaskStatus::Review);
        review.stage_entered_at = Some("2026-01-01T10:56:00Z".into());
        assert_eq!(time_label(&review, now).as_deref(), Some("elapsed: 1h 4m"));
    }
}
