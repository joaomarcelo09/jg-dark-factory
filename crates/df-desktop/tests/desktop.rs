use std::sync::Arc;

use chrono::{Duration, Utc};
use df_core::paths::StatePaths;
use df_core::tasks::{
    Finding, ReviewDecision, ReviewResult, StageChange, Task, TaskComment, TaskList, TaskLogEntry,
    TaskStatus, TestResult, TestStatus,
};
use df_desktop::app::{App, Message, Tab, clipboard_text};
use df_desktop::board_view;
use df_desktop::chat::{self, Chat, Row, parse_count};
use df_desktop::data::{AgentLog, Lab, NotifyPolicy, SettingsModel, last_error_detail};
use df_desktop::failure::LogState;
use df_desktop::observations;
use df_hub::mail::{Kind, Message as Mail};
use iced::widget::{markdown, text_editor};

fn mail(id: &str, from: &str, body: &str, mins: i64) -> Mail {
    Mail {
        id: id.into(),
        ts: Utc::now() - Duration::minutes(1000 - mins),
        from: from.into(),
        to: if from == "user" {
            "orchestrator".into()
        } else {
            "user".into()
        },
        body: body.into(),
        kind: Kind::Chat,
        reply_to: None,
    }
}

const RICH: &str = "# Plan\n\nWe ship **two** things:\n\n- the `parser`\n- the lexer\n\n| step | owner |\n|---|---|\n| build | coder |\n\n```rust\nfn main() { println!(\"hi\"); }\n```\n\nSee [the docs](https://example.com/docs).";

fn texts(items: &[markdown::Item]) -> String {
    let style = markdown::Style::from(&iced::Theme::Light);
    let mut out = String::new();
    for i in items {
        match i {
            markdown::Item::Heading(_, t) | markdown::Item::Paragraph(t) => {
                out.extend(t.spans(style).iter().map(|s| s.text.to_string()))
            }
            markdown::Item::List { bullets, .. } => {
                for b in bullets {
                    let (markdown::Bullet::Point { items } | markdown::Bullet::Task { items, .. }) =
                        b;
                    out.push_str(&texts(items));
                }
            }
            _ => {}
        }
    }
    out
}

fn key(enter: bool, shift: bool) -> text_editor::KeyPress {
    use iced::keyboard::{Key, Modifiers, key};
    let k = if enter {
        Key::Named(key::Named::Enter)
    } else {
        Key::Character("a".into())
    };
    text_editor::KeyPress {
        key: k.clone(),
        modified_key: k,
        physical_key: key::Physical::Code(if enter {
            key::Code::Enter
        } else {
            key::Code::KeyA
        }),
        modifiers: if shift {
            Modifiers::SHIFT
        } else {
            Modifiers::empty()
        },
        text: None,
        status: text_editor::Status::Focused { is_hovered: false },
    }
}

#[test]
fn chat_renders_markdown_not_raw_text() {
    let m = chat::ChatMessage::from_mail(&mail("1", "orchestrator", RICH, 0));
    let kinds: Vec<&str> = m
        .items
        .iter()
        .map(|i| match i {
            markdown::Item::Heading(..) => "heading",
            markdown::Item::Paragraph(_) => "paragraph",
            markdown::Item::List { .. } => "list",
            markdown::Item::Table { .. } => "table",
            markdown::Item::CodeBlock { .. } => "code",
            _ => "other",
        })
        .collect();
    for k in ["heading", "list", "table", "code"] {
        assert!(kinds.contains(&k), "{k} not rendered: {kinds:?}");
    }
    let shown = texts(&m.items);
    assert!(
        shown.contains("two") && !shown.contains("**") && !shown.contains('`'),
        "raw markdown shown: {shown}"
    );
    assert_eq!(
        m.code_blocks(),
        vec!["fn main() { println!(\"hi\"); }\n".to_string()]
    );
}

#[test]
fn chat_copy_buttons_put_the_right_text_on_the_clipboard() {
    // The clipboard fake: whatever the app would write.
    let mut clipboard: Vec<String> = Vec::new();
    let mut c = Chat::default();
    c.sync(&[mail("1", "orchestrator", RICH, 0)]);
    clipboard.extend(clipboard_text(&c, &Message::CopyMessage("1".into())));
    let code = c.messages[0].code_blocks()[0].clone();
    clipboard.extend(clipboard_text(&c, &Message::CopyCode(code)));
    assert_eq!(
        clipboard[0], RICH,
        "message Copy must put the original Markdown"
    );
    assert_eq!(
        clipboard[1], "fn main() { println!(\"hi\"); }\n",
        "code Copy must put only the code"
    );
}

#[test]
fn chat_select_view_selects_part_and_ignores_edits() {
    let mut c = Chat::default();
    c.sync(&[mail("1", "orchestrator", "alpha beta gamma", 0)]);
    c.open_select("1");
    use text_editor::{Action, Edit, Motion};
    c.select_action(Action::Edit(Edit::Insert('X')));
    c.select_action(Action::Move(Motion::DocumentStart));
    for _ in 0..10 {
        c.select_action(Action::Select(Motion::Right));
    }
    assert_eq!(c.selected_text().as_deref(), Some("alpha beta"));
    assert_eq!(
        clipboard_text(&c, &Message::CopySelection).as_deref(),
        Some("alpha beta")
    );
    assert_eq!(
        c.selecting.as_ref().unwrap().1.text(),
        "alpha beta gamma",
        "the read-only view was edited"
    );
}

#[test]
fn chat_composer_enter_sends_and_shift_enter_adds_a_line() {
    let bind = chat::composer_binding(Message::Send);
    assert!(matches!(
        bind(key(true, false)),
        Some(text_editor::Binding::Custom(Message::Send))
    ));
    assert!(matches!(
        bind(key(true, true)),
        Some(text_editor::Binding::Enter)
    ));
    assert!(matches!(
        bind(key(false, false)),
        Some(text_editor::Binding::Insert('a')) | None
    ));
    // Pasting keeps newlines; the draft is sent without trailing newlines.
    let mut c = Chat::default();
    c.composer
        .perform(text_editor::Action::Edit(text_editor::Edit::Paste(
            Arc::new("line one\nline two\n".into()),
        )));
    assert_eq!(c.composer.text(), "line one\nline two\n");
    assert_eq!(c.take_draft().as_deref(), Some("line one\nline two"));
    assert!(c.take_draft().is_none(), "an empty draft is not sent");
    assert!(
        chat::composer_height(30, 8) == chat::composer_height(8, 8)
            && chat::composer_height(3, 8) > chat::composer_height(1, 8)
    );
}

#[test]
fn chat_long_message_in_full_behind_show_more() {
    let long: String = (0..400)
        .map(|i| format!("Line {i} of a very long report with plenty of detail.\n"))
        .collect::<String>();
    let long = long[..20_000].to_string();
    let mut c = Chat::default();
    c.sync(&[mail("1", "orchestrator", &long, 0)]);
    let m = &c.messages[0];
    assert_eq!(m.source.len(), 20_000);
    assert_eq!(m.shown, long, "the text was cut");
    assert!(m.is_folded(40), "a long message must fold behind Show more");
    c.toggle_fold("1");
    assert!(!c.messages[0].is_folded(40));
}

#[test]
fn chat_never_shows_a_first_line_twice_and_groups_runs() {
    assert_eq!(
        chat::dedup_first_line("Deploy plan\n\nDeploy plan\nstep one"),
        "Deploy plan\nstep one"
    );
    assert_eq!(
        chat::dedup_first_line("# Deploy plan\nDeploy plan\nx"),
        "Deploy plan\nx"
    );
    assert_eq!(chat::dedup_first_line("hello\nworld"), "hello\nworld");
    let mut c = Chat::default();
    let day_before = Mail {
        ts: Utc::now() - Duration::days(3),
        ..mail("0", "user", "three days ago", 0)
    };
    c.sync(&[
        day_before,
        mail("1", "user", "a", 1),
        mail("2", "user", "b", 2),
        mail("3", "orchestrator", "c", 3),
        mail("4", "orchestrator", "d", 4),
    ]);
    let rows = c.rows();
    let seps = rows
        .iter()
        .filter(|r| matches!(r, Row::DateSeparator(_)))
        .count();
    assert_eq!(seps, 2, "{rows:?}");
    let labels: Vec<Option<String>> = rows
        .iter()
        .filter_map(|r| match r {
            Row::Message { label, .. } => Some(label.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        labels,
        vec![
            Some("You".into()),
            Some("You".into()),
            None,
            Some("Orchestrator".into()),
            None
        ]
    );
}

#[test]
fn chat_scrolling_1000_messages_never_reparses() {
    let msgs: Vec<Mail> = (0..1000)
        .map(|i| {
            mail(
                &i.to_string(),
                if i % 2 == 0 { "user" } else { "orchestrator" },
                &format!("**message** {i}\n\n- item"),
                i,
            )
        })
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let state = StatePaths::new(dir.path());
    let lab = Lab {
        paths: state.lab("main"),
        state,
    };
    let (mut app, _) = App::with_lab(lab);
    assert_eq!(
        app.tab,
        Tab::Lab,
        "the app opens on Lab now that Chat is gone"
    );
    let before = parse_count();
    app.chat.sync(&msgs);
    let parsed = parse_count() - before;
    assert_eq!(parsed, 1000);
    let after_sync = parse_count();
    for _ in 0..5 {
        let _ = app.view();
        app.chat.sync(&msgs);
        let _ = app.update(Message::LoadOlder);
        let _ = app.update(Message::ToggleFold("7".into()));
        let _ = app.view();
    }
    assert_eq!(
        parse_count(),
        after_sync,
        "scrolling or redrawing re-parsed Markdown"
    );
    // New messages while scrolled up show the pill; reaching the bottom clears it.
    app.chat.scrolled(false);
    app.chat.sync(&[mail("new", "orchestrator", "fresh", 2000)]);
    assert_eq!(app.chat.unseen, 1);
    app.chat.scrolled(true);
    assert_eq!(app.chat.unseen, 0);
    // The draft survives switching tabs.
    app.chat
        .composer
        .perform(text_editor::Action::Edit(text_editor::Edit::Insert('x')));
    let _ = app.update(Message::Tab(Tab::Board));
    let _ = app.update(Message::Tab(Tab::Lab));
    assert_eq!(app.chat.composer.text(), "x");
}

#[test]
fn chat_scroll_jump_to_bottom() {
    let dir = tempfile::tempdir().unwrap();
    let state = StatePaths::new(dir.path());
    let lab = Lab {
        paths: state.lab("main"),
        state,
    };
    let (mut app, _) = App::with_lab(lab);
    // Scrolled up while new messages arrive: the pill counts them.
    app.chat.scrolled(false);
    app.chat.sync(&[
        mail("1", "orchestrator", "first", 0),
        mail("2", "orchestrator", "newest", 1),
    ]);
    assert_eq!(app.chat.unseen, 2);
    // Clicking "New messages" must land on the newest message, not jump to the top.
    let _ = app.update(Message::JumpToBottom);
    assert!(
        app.chat.at_bottom,
        "the pill click leaves the chat away from the bottom"
    );
    assert_eq!(app.chat.unseen, 0, "the pill survives the click");
    let offset = app
        .last_scroll
        .expect("JumpToBottom must snap the chat scroll");
    assert_eq!(
        offset,
        iced::widget::operation::RelativeOffset::START,
        "JumpToBottom must snap to bottom (START)"
    );
    assert!(
        App::is_bottom_offset(offset.y),
        "JumpToBottom snapped to {offset:?}, away from the newest message"
    );
    assert_ne!(
        offset,
        iced::widget::operation::RelativeOffset::END,
        "with anchor_bottom, END is the top of the conversation"
    );
    assert!(
        App::is_bottom_offset(0.0),
        "relative offset 0.0 with anchor_bottom must be bottom"
    );
    assert!(
        !App::is_bottom_offset(1.0),
        "relative offset 1.0 with anchor_bottom must not be bottom"
    );
}

#[test]
fn chat_scroll_after_send() {
    let dir = tempfile::tempdir().unwrap();
    let state = StatePaths::new(dir.path());
    let lab = Lab {
        paths: state.lab("main"),
        state,
    };
    let (mut app, _) = App::with_lab(lab);
    app.chat.sync(&[mail("1", "orchestrator", "hello", 0)]);
    app.chat
        .composer
        .perform(text_editor::Action::Edit(text_editor::Edit::Insert('h')));
    let _ = app.update(Message::Send);
    assert_eq!(app.chat.messages.len(), 2, "the sent message is missing");
    assert_eq!(app.chat.messages[1].source, "h");
    assert!(
        app.chat.at_bottom,
        "sending leaves the chat away from the bottom"
    );
    let offset = app.last_scroll.expect("Send must snap the chat scroll");
    assert_eq!(
        offset,
        iced::widget::operation::RelativeOffset::START,
        "Send must snap to bottom (START)"
    );
    assert!(
        App::is_bottom_offset(offset.y),
        "Send snapped to {offset:?}, away from the newest message"
    );
    assert_ne!(
        offset,
        iced::widget::operation::RelativeOffset::END,
        "with anchor_bottom, END is the top of the conversation"
    );
}

#[test]
fn chat_links_and_references_are_clickable() {
    let refs =
        chat::references("See acme/widgets#42, /lab/projects/toy/src/main.rs and commit 3f9a2b1c.");
    let urls: Vec<&str> = refs.iter().map(|(_, u)| u.as_str()).collect();
    assert!(
        urls.contains(&"https://github.com/acme/widgets/pull/42"),
        "{urls:?}"
    );
    assert!(
        urls.contains(&"file:///lab/projects/toy/src/main.rs"),
        "{urls:?}"
    );
    assert!(urls.contains(&"commit:3f9a2b1c"), "{urls:?}");
}

#[test]
fn supervisor_log_gives_the_full_reason_of_the_last_error() {
    let dir = tempfile::tempdir().unwrap();
    let paths = StatePaths::new(dir.path()).lab("main");
    let log = df_core::fsutil::OwnerLog::new(paths.supervisor_log());
    log.append("orchestrator turn failed (exit 3) : orchestrator exited (exit 3): network unreachable for api.anthropic.com").unwrap();
    let mut st = df_core::status::LabStatus::default();
    st.set_turn_error("orchestrator", Some(3));
    let d = last_error_detail(&paths, &st).unwrap();
    assert!(
        d.contains("network unreachable for api.anthropic.com"),
        "{d}"
    );
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(paths.supervisor_log())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    // Without a log entry the status line itself is shown, never nothing.
    let st2 = df_core::status::LabStatus {
        last_error: Some("container start failed: x".into()),
        ..Default::default()
    };
    assert_eq!(
        last_error_detail(&paths, &st2).as_deref(),
        Some("container start failed: x")
    );
}

#[test]
fn archive_collapse_state_survives_polling_and_a_restart() {
    use df_core::settings::Appearance;

    let dir = tempfile::tempdir().unwrap();
    let state = StatePaths::new(dir.path());
    let lab = Lab {
        paths: state.lab("main"),
        state: state.clone(),
    };
    let (mut app, _) = App::with_lab(lab.clone());
    assert!(
        !app.archive_expanded("main"),
        "archives must start collapsed"
    );

    let _ = app.update(Message::ToggleArchive("main".into()));
    assert!(app.archive_expanded("main"));
    // Polling redraws the cards but must not reload the appearance.
    let _ = app.update(Message::Tick);
    assert!(
        app.archive_expanded("main"),
        "a polling update reset the archive state"
    );

    let saved = Appearance::load(&state.desktop_toml());
    assert!(
        saved.archive_expanded("main"),
        "the choice was not written to desktop.toml"
    );

    // A new app on the same state starts with the saved choice.
    let (mut restarted, _) = App::with_lab(lab);
    assert!(restarted.archive_expanded("main"));
    let _ = restarted.update(Message::ToggleArchive("main".into()));
    assert!(!restarted.archive_expanded("main"));
    assert!(!Appearance::load(&state.desktop_toml()).archive_expanded("main"));
}

#[test]
fn the_lab_view_renders_every_team_section() {
    use df_core::status::{AgentStatus, LabState, LabStatus};

    fn agent(name: &str, role: &str, team: &str, state: &str) -> AgentStatus {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "role": role,
            "team": team,
            "harness": "claude-code",
            "model": "sonnet",
            "state": state,
        }))
        .unwrap()
    }

    let dir = tempfile::tempdir().unwrap();
    let state = StatePaths::new(dir.path());
    let lab = Lab {
        paths: state.lab("main"),
        state,
    };
    let mut status = LabStatus {
        lab: "main".into(),
        state: LabState::Running,
        ..LabStatus::default()
    };
    status.agents = vec![
        agent("orchestrator", "orchestrator", "main", "working"),
        agent("coordinator-main", "coordinator", "main", "failed"),
        agent("coder-1", "coder", "main", "working"),
        agent("reviewer-2", "reviewer", "main", "failed"),
        agent("tester-3", "tester", "main", "hung"),
        agent("coder-4", "coder", "main", "done"),
        agent("coder-5", "coder", "main", "stopped"),
        agent("wake-up-6", "wake-up", "solo", "done"),
    ];
    status.save(&lab.paths.status()).unwrap();

    let (mut app, _) = App::with_lab(lab);
    assert!(!app.archive_expanded("main"));
    // Active, failed and archive sections all render; the leaders never make a card of their own.
    let _ = app.view();
    let _ = app.update(Message::ToggleArchive("main".into()));
    let _ = app.update(Message::Tick);
    let _ = app.view();
    assert!(app.archive_expanded("main"));
}

#[test]
fn the_failure_drawer_survives_polling_and_closes() {
    use df_core::status::{AgentStatus, LabState, LabStatus};

    fn agent(name: &str, state: &str) -> AgentStatus {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "role": "coder",
            "team": "main",
            "harness": "claude-code",
            "model": "sonnet",
            "state": state,
        }))
        .unwrap()
    }

    let dir = tempfile::tempdir().unwrap();
    let state = StatePaths::new(dir.path());
    let lab = Lab {
        paths: state.lab("main"),
        state,
    };
    let mut status = LabStatus {
        lab: "main".into(),
        state: LabState::Running,
        ..LabStatus::default()
    };
    status.agents = vec![agent("coder-1", "failed"), agent("coder-2", "hung")];
    status.save(&lab.paths.status()).unwrap();

    let (mut app, _) = App::with_lab(lab.clone());
    assert!(app.failure_drawer().is_none(), "the drawer starts closed");

    let _ = app.update(Message::OpenFailure("coder-1".into()));
    let drawer = app
        .failure_drawer()
        .expect("clicking a failed row must open the drawer");
    assert_eq!(drawer.agent, "coder-1");
    assert_eq!(drawer.log, LogState::Loading);

    // A late log for another worker never lands in this drawer.
    let _ = app.update(Message::FailureLog("coder-2".into(), Ok(None)));
    assert_eq!(app.failure_drawer().unwrap().log, LogState::Loading);
    let log = AgentLog {
        file: ".df/transcript.log".into(),
        text: "boom".into(),
    };
    let _ = app.update(Message::FailureLog("coder-1".into(), Ok(Some(log.clone()))));
    assert_eq!(
        app.failure_drawer().unwrap().log,
        LogState::Loaded(Some(log))
    );

    // Polling redraws while the worker exists, keyed by agent id.
    let _ = app.update(Message::Tick);
    assert_eq!(
        app.failure_drawer().map(|d| d.agent.as_str()),
        Some("coder-1"),
        "a polling update closed the drawer"
    );
    let _ = app.view();

    // Close, reopen, then let the worker disappear from status: the next poll closes it.
    let _ = app.update(Message::CloseFailure);
    assert!(app.failure_drawer().is_none());
    let _ = app.update(Message::OpenFailure("coder-1".into()));
    assert!(app.failure_drawer().is_some());
    let mut status = LabStatus {
        lab: "main".into(),
        state: LabState::Running,
        ..LabStatus::default()
    };
    status.agents = vec![agent("coder-2", "hung")];
    status.save(&lab.paths.status()).unwrap();
    let _ = app.update(Message::Tick);
    assert!(
        app.failure_drawer().is_none(),
        "the drawer stayed open for a worker that left the lab"
    );
    let _ = app.view();
}

#[test]
fn settings_are_applied_every_saved_field_has_a_reader() {
    use df_core::roles::{HarnessId, Role, RoleSetting, RolesConfig};
    use df_core::settings::{Appearance, ThemeChoice};
    // roles.toml: every field of a role setting changes the launch command line.
    let fields: Vec<String> =
        toml::Value::try_from(RoleSetting::new(HarnessId::ClaudeCode, "m", Some("e")))
            .unwrap()
            .as_table()
            .unwrap()
            .keys()
            .cloned()
            .collect();
    assert_eq!(
        fields,
        ["effort", "harness", "model"],
        "a new role field needs a reader and a check here"
    );
    let profile = df_harness::LabProfile::builtin();
    let argv = |s: &RoleSetting| {
        let l = df_harness::Launch {
            role: Role::Coder,
            agent: "coder-1".into(),
            program: format!("/opt/df/harness/{}/bin", s.harness).into(),
            model: s.model.clone(),
            effort: s.effort.clone(),
            home: "/lab/home/coder-1".into(),
            cwd: "/lab".into(),
            system_prompt: "x".into(),
            max_turns: None,
        };
        df_harness::adapter(s.harness)
            .oneshot_command(&profile, &l, "brief")
            .argv()
    };
    let base = RoleSetting::new(HarnessId::ClaudeCode, "sonnet", Some("medium"));
    assert_ne!(
        argv(&base),
        argv(&RoleSetting {
            harness: HarnessId::Codex,
            ..base.clone()
        }),
        "harness not read"
    );
    assert_ne!(
        argv(&base),
        argv(&RoleSetting {
            model: "opus".into(),
            ..base.clone()
        }),
        "model not read"
    );
    assert_ne!(
        argv(&base),
        argv(&RoleSetting {
            effort: Some("high".into()),
            ..base.clone()
        }),
        "effort not read"
    );
    let _ = RolesConfig::default();
    // desktop.toml: every appearance field changes what the app or the host service does.
    let a = Appearance::default();
    let fields: Vec<String> = toml::Value::try_from(&a)
        .unwrap()
        .as_table()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    for f in &fields {
        let changed = match f.as_str() {
            "theme" => {
                df_desktop::app::theme_for(&a)
                    != df_desktop::app::theme_for(&Appearance {
                        theme: ThemeChoice::Dark,
                        ..a.clone()
                    })
            }
            "fold_lines" => {
                let m = chat::ChatMessage::from_mail(&mail("1", "o", &"x\n".repeat(30), 0));
                m.is_folded(a.fold_lines)
                    != m.is_folded(
                        Appearance {
                            fold_lines: 10,
                            ..a.clone()
                        }
                        .fold_lines,
                    )
            }
            "composer_max_lines" => {
                chat::composer_height(20, a.composer_max_lines) != chat::composer_height(20, 3)
            }
            "notifications" => {
                a.should_notify(Kind::Report)
                    != Appearance {
                        notifications: false,
                        ..a.clone()
                    }
                    .should_notify(Kind::Report)
            }
            "expanded_teams" => {
                let mut expanded = a.clone();
                expanded.set_archive_expanded("main", true);
                a.archive_expanded("main") != expanded.archive_expanded("main")
            }
            "board_project" => {
                let list = df_core::tasks::TaskList {
                    tasks: vec![df_core::tasks::Task {
                        project: "toy".into(),
                        ..df_core::tasks::Task::default()
                    }],
                };
                let toy = df_desktop::board_view::build(
                    &list,
                    &df_desktop::board_view::Filter {
                        project: Some("toy".into()),
                        ..df_desktop::board_view::Filter::default()
                    },
                    true,
                );
                let shop = df_desktop::board_view::build(
                    &list,
                    &df_desktop::board_view::Filter {
                        project: Some("shop".into()),
                        ..df_desktop::board_view::Filter::default()
                    },
                    true,
                );
                toy.columns[0].count != shop.columns[0].count
            }
            "board_query" => {
                let list = df_core::tasks::TaskList {
                    tasks: vec![df_core::tasks::Task {
                        title: "parser".into(),
                        ..df_core::tasks::Task::default()
                    }],
                };
                let matching = df_desktop::board_view::build(
                    &list,
                    &df_desktop::board_view::Filter {
                        query: "parser".into(),
                        ..df_desktop::board_view::Filter::default()
                    },
                    true,
                );
                let missing = df_desktop::board_view::build(
                    &list,
                    &df_desktop::board_view::Filter {
                        query: "lexer".into(),
                        ..df_desktop::board_view::Filter::default()
                    },
                    true,
                );
                matching.columns[0].count != missing.columns[0].count
            }
            other => panic!("appearance field {other} has no reader; wire it or remove it"),
        };
        assert!(changed, "saving {f} changes nothing");
    }
    // Settings never offers what cannot run.
    let mut s = SettingsModel::default();
    s.availability.insert(
        HarnessId::ClaudeCode,
        df_harness::Availability::Available {
            binary: "/x".into(),
        },
    );
    s.availability.insert(
        HarnessId::Agy,
        df_harness::Availability::NotInstalled {
            reason: "agy not found".into(),
        },
    );
    s.models.insert(
        HarnessId::ClaudeCode,
        vec![df_harness::Model::new("sonnet", &["low", "high"])],
    );
    assert_eq!(s.selectable_harnesses(), vec![HarnessId::ClaudeCode]);
    assert!(
        s.set_harness(Role::Coder, HarnessId::Agy)
            .unwrap_err()
            .contains("not installed")
    );
    assert!(s.set_model(Role::Coder, "gpt-9").is_err());
    assert!(s.set_effort(Role::Coder, Some("max")).is_err());
    s.set_effort(Role::Coder, Some("high")).unwrap();
}

/// A temporary lab with an empty tasks.json (and status.json when given agents).
fn task_lab(dir: &tempfile::TempDir) -> Lab {
    let state = StatePaths::new(dir.path());
    let lab = Lab {
        paths: state.lab("main"),
        state,
    };
    std::fs::create_dir_all(&lab.paths.dir).unwrap();
    lab
}

fn task(key: &str, status: TaskStatus) -> Task {
    Task {
        key: key.into(),
        title: format!("Task {key}"),
        project: "toy".into(),
        status,
        ..Task::default()
    }
}

#[test]
fn a_lab_with_tasks_json_renders_each_task_in_its_column() {
    let dir = tempfile::tempdir().unwrap();
    let lab = task_lab(&dir);
    let mut tasks = Vec::new();
    for (number, status) in [
        (1, TaskStatus::Backlog),
        (2, TaskStatus::OnQueue),
        (3, TaskStatus::Working),
        (4, TaskStatus::Testing),
        (5, TaskStatus::Review),
        (6, TaskStatus::ToMerge),
        (7, TaskStatus::Done),
    ] {
        tasks.push(task(&format!("DF-{number}"), status));
    }
    TaskList { tasks }.save(&lab.paths.tasks()).unwrap();

    let (mut app, _) = App::with_lab(lab);
    let _ = app.update(Message::Tab(Tab::Board));
    let _ = app.view();
    assert_eq!(app.tasks().tasks.len(), 7);

    let board = board_view::build(app.tasks(), &board_view::Filter::default(), true);
    let keys = |column: usize| -> Vec<&str> {
        board.columns[column]
            .tasks
            .iter()
            .map(|task| task.key.as_str())
            .collect()
    };
    assert_eq!(keys(0), ["DF-1", "DF-2"], "Backlog / Queued");
    assert_eq!(keys(1), ["DF-3"], "In Progress");
    assert_eq!(keys(2), ["DF-4", "DF-5"], "In Review / Verification");
    assert_eq!(keys(3), ["DF-6", "DF-7"], "Done / Merged");
    let counts: Vec<usize> = board.columns.iter().map(|column| column.count).collect();
    assert_eq!(counts, [2, 1, 2, 2]);

    // The same project is on several columns, because each task is its own card.
    assert!(
        board
            .columns
            .iter()
            .all(|column| column.tasks.iter().all(|task| task.project == "toy"))
    );
}

#[test]
fn the_board_active_workers_chip_equals_the_lab_counter() {
    fn agent(name: &str, role: &str, state: &str) -> df_core::status::AgentStatus {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "role": role,
            "team": "main",
            "harness": "claude-code",
            "model": "sonnet",
            "state": state,
        }))
        .unwrap()
    }

    let dir = tempfile::tempdir().unwrap();
    let lab = task_lab(&dir);
    let mut status = df_core::status::LabStatus {
        lab: "main".into(),
        state: df_core::status::LabState::Running,
        ..df_core::status::LabStatus::default()
    };
    status.agents = vec![
        agent("orchestrator", "orchestrator", "working"),
        agent("coordinator-main", "coordinator", "working"),
        agent("coder-1", "coder", "working"),
        agent("coder-2", "coder", "idle"),
        agent("reviewer-1", "reviewer", "failed"),
    ];
    status.save(&lab.paths.status()).unwrap();

    let (mut app, _) = App::with_lab(lab);
    let _ = app.update(Message::Tab(Tab::Board));
    let _ = app.view();

    let lab_counter = observations::derive(&app.status().agents).active_count;
    assert_eq!(lab_counter, 2, "only the two live workers are active");
    assert_eq!(
        app.board_active_workers(),
        lab_counter,
        "the Board chip and the Lab counter must use the same selector"
    );
}

#[test]
fn the_task_drawer_opens_survives_ticks_closes_and_disappears() {
    let dir = tempfile::tempdir().unwrap();
    let lab = task_lab(&dir);

    let mut first = Task {
        key: "DF-1".into(),
        title: "Ship the drawer".into(),
        description: "the user's own words".into(),
        details: Some("# Plan\n\n- reuse **markdown**".into()),
        project: "toy".into(),
        repo: "acme/widgets".into(),
        version: 2,
        status: TaskStatus::Review,
        merged_prs: vec![7, 9],
        assigned_worker: Some("coder-1".into()),
        agent: Some("agent-x".into()),
        worktree: Some("wt-1".into()),
        stage_entered_at: Some("2026-01-01T10:15:00Z".into()),
        ..Task::default()
    };
    first.log = vec![
        TaskLogEntry {
            at: "2026-01-01T10:00:00Z".into(),
            who: "coordinator".into(),
            text: "moved to Working".into(),
        },
        TaskLogEntry {
            at: "2026-01-01T10:15:00Z".into(),
            who: "coder-1".into(),
            text: "moved to Review".into(),
        },
    ];
    first.comments = vec![TaskComment {
        at: "2026-01-01T10:20:00Z".into(),
        who: "user".into(),
        text: "looks good".into(),
    }];
    first.history = vec![
        StageChange {
            status: TaskStatus::Backlog,
            worker: Some("coordinator".into()),
            at: "2026-01-01T09:00:00Z".into(),
        },
        StageChange {
            status: TaskStatus::Working,
            worker: Some("coder-1".into()),
            at: "2026-01-01T10:00:00Z".into(),
        },
        StageChange {
            status: TaskStatus::Review,
            worker: Some("reviewer-1".into()),
            at: "2026-01-01T10:15:00Z".into(),
        },
    ];
    first.test_result = Some(TestResult {
        status: TestStatus::Pass,
        worker: Some("tester-1".into()),
        summary: "all green".into(),
        failures: Vec::new(),
        at: "2026-01-01T10:10:00Z".into(),
    });
    first.review_result = Some(ReviewResult {
        decision: ReviewDecision::Changes,
        worker: Some("reviewer-1".into()),
        findings: vec![Finding {
            critical: true,
            location: "src/board.rs".into(),
            problem: "counts differ".into(),
            required_action: "share the selector".into(),
        }],
        at: "2026-01-01T10:18:00Z".into(),
    });
    let second = task("DF-2", TaskStatus::Working);
    let list = TaskList {
        tasks: vec![first, second],
    };
    list.save(&lab.paths.tasks()).unwrap();

    let (mut app, _) = App::with_lab(lab.clone());
    let _ = app.update(Message::Tab(Tab::Board));
    let _ = app.view();
    assert!(app.task_drawer().is_none(), "the drawer starts closed");

    let _ = app.update(Message::OpenTask("DF-9".into()));
    assert!(
        app.task_drawer().is_none(),
        "a key that is not on the Board must not open an empty drawer"
    );

    let _ = app.update(Message::OpenTask("DF-1".into()));
    assert_eq!(app.task_drawer(), Some("DF-1"));
    let _ = app.view();

    // Polling keeps the drawer open and picks up a changed details document.
    let _ = app.update(Message::Tick);
    assert_eq!(app.task_drawer(), Some("DF-1"));
    let mut list = TaskList::load(&lab.paths.tasks()).unwrap();
    list.get_mut("DF-1").unwrap().details = Some("# Plan v2\n\n- still open".into());
    list.save(&lab.paths.tasks()).unwrap();
    let _ = app.update(Message::Tick);
    assert_eq!(app.task_drawer(), Some("DF-1"));
    assert_eq!(
        app.tasks().get("DF-1").unwrap().details.as_deref(),
        Some("# Plan v2\n\n- still open")
    );
    let _ = app.view();

    // Esc closes the drawer before it would clear the Board search.
    let _ = app.update(Message::BoardSearch("drawer".into()));
    let _ = app.update(Message::Escape);
    assert!(app.task_drawer().is_none(), "Esc must close the drawer");
    assert_eq!(
        app.board_filter().query,
        "drawer",
        "Esc closed the search too"
    );
    let _ = app.update(Message::BoardSearch(String::new()));

    // The Close button message.
    let _ = app.update(Message::OpenTask("DF-1".into()));
    let _ = app.update(Message::CloseTask);
    assert!(app.task_drawer().is_none());

    // A task that disappears from tasks.json closes its drawer on the next tick.
    let _ = app.update(Message::OpenTask("DF-1".into()));
    assert_eq!(app.task_drawer(), Some("DF-1"));
    let remaining = TaskList {
        tasks: vec![task("DF-2", TaskStatus::Working)],
    };
    remaining.save(&lab.paths.tasks()).unwrap();
    let _ = app.update(Message::Tick);
    assert!(
        app.task_drawer().is_none(),
        "the drawer stayed open for a task that disappeared"
    );
    let _ = app.view();
}

#[test]
fn refresh_now_reads_a_new_tasks_json_immediately() {
    let dir = tempfile::tempdir().unwrap();
    let lab = task_lab(&dir);
    let (mut app, _) = App::with_lab(lab.clone());
    assert!(app.tasks().tasks.is_empty());

    TaskList {
        tasks: vec![task("DF-1", TaskStatus::Working)],
    }
    .save(&lab.paths.tasks())
    .unwrap();
    let _ = app.update(Message::RefreshNow);
    assert_eq!(app.tasks().tasks.len(), 1);
    assert_eq!(app.tasks().tasks[0].key, "DF-1");
}
