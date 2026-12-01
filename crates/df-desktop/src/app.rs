//! The desktop app (iced 0.14, native, no web view).

use std::time::Duration;

use chrono::Local;
use df_core::roles::{HarnessId, Role};
use df_core::settings::{Appearance, ThemeChoice};
use df_core::status::{AgentState, AgentStatus, LabState, LabStatus};
use iced::theme::Base as _;
use iced::widget::{
    Space, button, column, container, markdown, pick_list, responsive, row, rule, scrollable, text,
    text_editor, text_input,
};
use iced::{
    Alignment, Background, Border, Element, Font, Length, Padding, Size, Subscription, Task, Theme,
};

use crate::chat::{self, Chat, Row as ChatRow};
use crate::data::{AGENT_LOG_LINES, AgentLog, Lab, SettingsModel, last_error_detail};
use crate::failure::{FailureDrawer, LogState};
use crate::observations;
use crate::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Lab,
    Board,
    Memory,
    Settings,
}

#[derive(Debug, Clone)]
pub enum Message {
    Tick,
    Tab(Tab),
    Composer(text_editor::Action),
    Send,
    CopyMessage(String),
    CopyCode(String),
    Select(String),
    SelectAction(text_editor::Action),
    CopySelection,
    CloseSelect,
    ToggleFold(String),
    ToggleArchive(String),
    OpenFailure(String),
    CloseFailure,
    FailureLog(String, Result<Option<AgentLog>, String>),
    LoadOlder,
    Scrolled(scrollable::Viewport),
    JumpToBottom,
    Link(String),
    Retry(String),
    Start,
    Stop,
    Lifecycle(Result<String, String>),
    SetHarness(Role, HarnessId),
    SetModel(Role, String),
    SetEffort(Role, String),
    SaveRoles,
    RefreshModels(bool),
    ModelsLoaded(Vec<(HarnessId, Result<Vec<df_harness::Model>, String>)>),
    SetTheme(ThemeChoice),
    SystemTheme(iced::theme::Mode),
    MemoryQuery(String),
    MemoryEdit(i64),
    MemoryEditAction(text_editor::Action),
    MemorySave,
    MemoryForget(i64),
}

pub struct App {
    lab: Lab,
    pub tab: Tab,
    status: LabStatus,
    error_detail: Option<String>,
    pub chat: Chat,
    settings: SettingsModel,
    appearance: Appearance,
    /// The OS light/dark mode, used to resolve `ThemeChoice::System` for the view colours.
    system_theme: iced::theme::Mode,
    /// The open failure drawer, keyed by agent name; `None` when closed.
    failure: Option<FailureDrawer>,
    notice: Option<String>,
    busy: bool,
    memory_query: String,
    memory: Vec<df_memory::Entry>,
    editing: Option<(i64, String, text_editor::Content)>,
    /// Last offset the chat was snapped to; lets tests verify the snap target.
    pub last_scroll: Option<iced::widget::operation::RelativeOffset>,
}

/// The top bar's run status: the mono label next to the coloured dot.
struct RunStatus {
    label: String,
    tone: theme::Tone,
}

const CHAT_ID: &str = "chat";
/// The status subscription's interval, shown in the Lab footer.
const POLL_INTERVAL: Duration = Duration::from_millis(700);
/// The daemon rewrites status every ~2s while the lab runs and not at all while Stopped, so a
/// status older than this really means the writer stopped.
const STALE_AFTER: Duration = Duration::from_secs(6);
/// Below this window width the Lab columns stack instead of sitting side by side.
const NARROW_LAB_WIDTH: f32 = 1024.0;

/// What a Copy action puts on the clipboard: the original Markdown for a message, only the code
/// for a code block, the selected part in the Select view.
pub fn clipboard_text(chat: &Chat, m: &Message) -> Option<String> {
    match m {
        Message::CopyMessage(id) => chat.message(id).map(|m| m.source.clone()),
        Message::CopyCode(code) => Some(code.clone()),
        Message::CopySelection => chat.selected_text(),
        _ => None,
    }
}

impl App {
    pub fn boot() -> (App, Task<Message>) {
        Self::with_lab(Lab::discover())
    }

    /// The app on a given lab (tests use a temporary one).
    pub fn with_lab(lab: Lab) -> (App, Task<Message>) {
        let settings = SettingsModel {
            roles: lab.roles(),
            availability: df_harness::all_adapters()
                .into_iter()
                .map(|a| (a.id(), host_availability(a.id())))
                .collect(),
            models: Default::default(),
        };
        let mut app = App {
            appearance: lab.appearance(),
            system_theme: iced::theme::Mode::None,
            lab,
            tab: Tab::Lab,
            status: LabStatus::default(),
            error_detail: None,
            chat: Chat::default(),
            settings,
            failure: None,
            notice: None,
            busy: false,
            memory_query: String::new(),
            memory: Vec::new(),
            editing: None,
            last_scroll: None,
        };
        app.refresh();
        (
            app,
            Task::batch([
                Task::done(Message::RefreshModels(false)),
                iced::system::theme().map(Message::SystemTheme),
            ]),
        )
    }

    /// With `anchor_bottom`, relative offset 0.0 is the newest message.
    pub fn is_bottom_offset(relative_y: f32) -> bool {
        relative_y < 0.005
    }

    /// Whether a team's Historical Workers Archive is expanded; the choice lives in `desktop.toml`.
    pub fn archive_expanded(&self, team: &str) -> bool {
        self.appearance.archive_expanded(team)
    }

    /// The open failure drawer, if any.
    pub fn failure_drawer(&self) -> Option<&FailureDrawer> {
        self.failure.as_ref()
    }

    fn snap_to_bottom(&mut self) -> Task<Message> {
        let offset = iced::widget::operation::RelativeOffset::START;
        self.last_scroll = Some(offset);
        iced::widget::operation::snap_to(CHAT_ID, offset)
    }

    fn refresh(&mut self) {
        self.status = self.lab.status();
        // A drawer for a worker that left the lab (or the whole lab) closes itself.
        if let Some(drawer) = &self.failure
            && self.status.agent(&drawer.agent).is_none()
        {
            self.failure = None;
        }
        self.error_detail = last_error_detail(&self.lab.paths, &self.status);
        self.chat.sync(&self.lab.conversation());
        if self.tab == Tab::Memory && self.editing.is_none() {
            self.memory = self.lab.memory(&self.memory_query).unwrap_or_default();
        }
    }

    pub fn update(&mut self, m: Message) -> Task<Message> {
        match m {
            Message::Tick => {
                let before = self.chat.messages.len();
                self.refresh();
                if self.chat.messages.len() > before && self.chat.at_bottom {
                    return self.snap_to_bottom();
                }
            }
            Message::Tab(t) => {
                self.tab = t;
                self.refresh();
            }
            Message::Composer(a) => self.chat.composer.perform(a),
            Message::Send => {
                if let Some(text) = self.chat.take_draft() {
                    match self.lab.send(&text) {
                        Ok(()) => {
                            self.chat.scrolled(true);
                            self.refresh();
                            return self.snap_to_bottom();
                        }
                        Err(e) => self.notice = Some(format!("Not sent: {e}")),
                    }
                }
            }
            Message::CopyMessage(_) | Message::CopyCode(_) | Message::CopySelection => {
                if let Some(s) = clipboard_text(&self.chat, &m) {
                    return iced::clipboard::write(s);
                }
            }
            Message::Select(id) => self.chat.open_select(&id),
            Message::SelectAction(a) => self.chat.select_action(a),
            Message::CloseSelect => self.chat.selecting = None,
            Message::ToggleFold(id) => self.chat.toggle_fold(&id),
            Message::ToggleArchive(team) => {
                let expanded = !self.appearance.archive_expanded(&team);
                self.appearance.set_archive_expanded(&team, expanded);
                let _ = self.appearance.save(&self.lab.state.desktop_toml());
            }
            Message::OpenFailure(agent) => {
                self.failure = Some(FailureDrawer::open(agent.clone()));
                // The log is read off the UI thread and is applied only to this drawer.
                let lab = self.lab.clone();
                let key = agent.clone();
                return Task::perform(async move { lab.agent_log(&agent) }, move |result| {
                    Message::FailureLog(key.clone(), result)
                });
            }
            Message::CloseFailure => self.failure = None,
            Message::FailureLog(agent, result) => {
                if let Some(drawer) = &mut self.failure {
                    drawer.apply_log(&agent, result);
                }
            }
            Message::LoadOlder => self.chat.load_older(),
            Message::Scrolled(v) => self
                .chat
                .scrolled(Self::is_bottom_offset(v.relative_offset().y)),
            Message::JumpToBottom => {
                self.chat.scrolled(true);
                return self.snap_to_bottom();
            }
            Message::Link(url) => open_link(&url, &self.lab),
            Message::Retry(id) => {
                let original = self
                    .lab
                    .conversation()
                    .into_iter()
                    .find(|m| m.id == id)
                    .map(|m| m.body);
                if let Some(text) = original {
                    let _ = self.lab.send(&text);
                }
            }
            Message::Start | Message::Stop => {
                self.busy = true;
                let lab = self.lab.clone();
                let verb = if matches!(m, Message::Start) {
                    "start"
                } else {
                    "stop"
                };
                return Task::perform(async move { lab.lifecycle(verb) }, Message::Lifecycle);
            }
            Message::Lifecycle(r) => {
                self.busy = false;
                self.notice = r.err();
                self.refresh();
            }
            Message::SetHarness(role, h) => self.notice = self.settings.set_harness(role, h).err(),
            Message::SetModel(role, model) => {
                self.notice = self.settings.set_model(role, &model).err()
            }
            Message::SetEffort(role, e) => {
                self.notice = self
                    .settings
                    .set_effort(role, (e != "default").then_some(e.as_str()))
                    .err()
            }
            Message::SaveRoles => {
                self.notice = Some(
                    match self.settings.roles.save(&self.lab.state.roles_toml()) {
                        Ok(()) => "Saved. Each role uses it from its next start.".into(),
                        Err(e) => format!("Not saved: {e}"),
                    },
                );
            }
            Message::RefreshModels(force) => {
                let cache = self.lab.state.models_cache();
                let hs = self.settings.selectable_harnesses();
                return Task::perform(
                    async move {
                        hs.into_iter()
                            .map(|h| (h, crate::models(h, &cache, force)))
                            .collect()
                    },
                    Message::ModelsLoaded,
                );
            }
            Message::ModelsLoaded(list) => {
                for (h, r) in list {
                    match r {
                        Ok(m) => {
                            self.settings.models.insert(h, m);
                        }
                        Err(e) => self.notice = Some(format!("{h}: {e}")),
                    }
                }
            }
            Message::SetTheme(t) => {
                self.appearance.theme = t;
                let _ = self.appearance.save(&self.lab.state.desktop_toml());
            }
            Message::SystemTheme(mode) => self.system_theme = mode,
            Message::MemoryQuery(q) => {
                self.memory_query = q;
                self.memory = self.lab.memory(&self.memory_query).unwrap_or_default();
            }
            Message::MemoryEdit(id) => {
                if let Some(e) = self.memory.iter().find(|e| e.id == id) {
                    self.editing = Some((
                        id,
                        e.title.clone(),
                        text_editor::Content::with_text(&e.body),
                    ));
                }
            }
            Message::MemoryEditAction(a) => {
                if let Some((_, _, c)) = self.editing.as_mut() {
                    c.perform(a);
                }
            }
            Message::MemorySave => {
                if let Some((id, title, c)) = self.editing.take() {
                    self.notice = self.lab.memory_edit(id, &title, &c.text()).err();
                    self.memory = self.lab.memory(&self.memory_query).unwrap_or_default();
                }
            }
            Message::MemoryForget(id) => {
                self.notice = self.lab.memory_forget(id).err();
                self.memory = self.lab.memory(&self.memory_query).unwrap_or_default();
            }
        }
        Task::none()
    }

    /// How the lab state reads in the top bar: Running is "Active"; Starting, Paused, Stopping and
    /// Killed keep their names; PausedUntil keeps its "Paused until HH:MM" label.
    fn run_status(&self) -> RunStatus {
        let label = match self.status.state {
            LabState::Running => "Active".to_string(),
            LabState::PausedUntil => format!(
                "Paused until {}",
                self.status
                    .paused_until
                    .as_deref()
                    .and_then(|u| chrono::DateTime::parse_from_rfc3339(u).ok())
                    .map(|t| t.with_timezone(&Local).format("%H:%M").to_string())
                    .unwrap_or_default()
            ),
            other => format!("{other:?}"),
        };
        let tone = match self.status.state {
            LabState::Running => theme::Tone::Ok,
            LabState::Stopped => theme::Tone::Muted,
            LabState::Killed => theme::Tone::Danger,
            LabState::Starting
            | LabState::Stopping
            | LabState::Paused
            | LabState::PausedUntil => theme::Tone::Warning,
        };
        RunStatus { label, tone }
    }

    pub fn view(&self) -> Element<'_, Message> {
        let tabs = row([Tab::Lab, Tab::Board, Tab::Memory, Tab::Settings].map(|t| {
            let active = t == self.tab;
            button(text(format!("{t:?}")).size(13))
                .padding([4.0, 12.0])
                .on_press(Message::Tab(t))
                .style(theme::tab(active))
                .into()
        }))
        .spacing(4);

        let run = self.run_status();
        let run_status = row![
            container(Space::new().width(8.0).height(8.0)).style(theme::dot(run.tone)),
            text(run.label).font(theme::MONO).size(13),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let stopped = matches!(self.status.state, LabState::Stopped);
        let controls_locked = self.busy
            || matches!(self.status.state, LabState::Starting | LabState::Stopping);
        let start = button(text("Start").size(13))
            .padding([4.0, 12.0])
            .on_press_maybe((!controls_locked && stopped).then_some(Message::Start))
            .style(theme::segment(theme::Segment::Start, stopped));
        let stop = button(text("Stop").size(13))
            .padding([4.0, 12.0])
            .on_press_maybe((!controls_locked && !stopped).then_some(Message::Stop))
            .style(theme::segment(theme::Segment::Stop, !stopped));
        let run_control = row![start, stop].spacing(0);

        let header = row![
            tabs,
            Space::new().width(Length::Fill),
            run_status,
            run_control
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .padding(8);
        let header = container(header).style(theme::top_bar);
        let mut body = column![header, rule::horizontal(1)];
        if let Some(n) = &self.notice {
            body = body.push(
                container(text(n.clone()))
                    .padding(8)
                    .style(container::rounded_box),
            );
        }
        let page: Element<'_, Message> = match self.tab {
            Tab::Lab => self.view_lab(),
            Tab::Board => self.view_board(),
            Tab::Memory => self.view_memory(),
            Tab::Settings => self.view_settings(),
        };
        body.push(container(page).height(Length::Fill))
            .height(Length::Fill)
            .into()
    }

    /// `  queued #N` while the agent waits for a slot in the Lab view; empty otherwise.
    fn queued_suffix(a: &df_core::status::AgentStatus) -> String {
        a.queued_position
            .map(|position| format!("  queued #{position}"))
            .unwrap_or_default()
    }

    fn view_lab(&self) -> Element<'_, Message> {
        responsive(move |size| self.view_lab_layout(size)).into()
    }

    /// Two columns side by side, or stacked (observations first) in a narrow window.
    fn view_lab_layout(&self, size: Size) -> Element<'_, Message> {
        if size.width < NARROW_LAB_WIDTH {
            column![
                container(self.view_observations())
                    .width(Length::Fill)
                    .height(Length::FillPortion(45)),
                rule::horizontal(1),
                container(self.view_conversation())
                    .width(Length::Fill)
                    .height(Length::FillPortion(55)),
            ]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
        } else {
            row![
                container(self.view_conversation())
                    .width(Length::FillPortion(58))
                    .height(Length::Fill),
                rule::vertical(1),
                container(self.view_observations())
                    .width(Length::FillPortion(42))
                    .height(Length::Fill),
            ]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
        }
    }

    /// The left column: a fixed header, the conversation and the composer pinned to the bottom.
    fn view_conversation(&self) -> Element<'_, Message> {
        let t = self.tokens();
        let header = container(
            row![
                text("ORCHESTRATOR CONVERSATION LOG")
                    .font(theme::MONO)
                    .size(12)
                    .color(t.text_muted),
                Space::new().width(Length::Fill),
                text("Channel: #lab-orchestration")
                    .font(theme::MONO)
                    .size(12)
                    .color(t.text_muted),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([8, 12])
        .style(theme::panel_header);
        let mut page = column![header, rule::horizontal(1), self.view_chat_log()];
        if let Some(select) = self.view_select() {
            page = page.push(select);
        }
        page = page
            .push(rule::horizontal(1))
            .push(container(self.view_composer()).padding(12))
            .height(Length::Fill);
        page.into()
    }

    /// The right column: the failure drawer when one is open, else the observations.
    fn view_observations(&self) -> Element<'_, Message> {
        if let Some(drawer) = &self.failure {
            return self.view_failure_drawer(drawer);
        }
        let t = self.tokens();
        let observed = observations::derive(&self.status.agents);
        let mut counters = row![].spacing(12).align_y(Alignment::Center);
        if observed.active_count > 0 {
            counters = counters.push(
                text(format!("● {} Active", observed.active_count))
                    .font(theme::MONO)
                    .size(12)
                    .color(t.ok),
            );
        }
        if observed.failed_count > 0 {
            counters = counters.push(
                text(format!("● {} Failed", observed.failed_count))
                    .font(theme::MONO)
                    .size(12)
                    .color(t.danger),
            );
        }
        let header = container(
            row![
                text("LIVE LAB OBSERVATIONS")
                    .font(theme::MONO)
                    .size(12)
                    .color(t.text_muted),
                container(
                    text("Real-time")
                        .font(theme::MONO)
                        .size(11)
                        .color(t.text_muted),
                )
                .padding([2, 8])
                .style(theme::badge),
                Space::new().width(Length::Fill),
                counters,
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([8, 12])
        .style(theme::panel_header);
        let mut c = column![].spacing(10).padding(16);
        if let Some(reason) = &self.status.pause_reason {
            c = c.push(text(format!("Paused: {reason}")).size(13).color(t.warning));
        }
        if let Some(detail) = &self.error_detail {
            c = c.push(
                container(
                    column![
                        text("Last error").size(16),
                        text(detail.clone()).font(Font::MONOSPACE)
                    ]
                    .spacing(4),
                )
                .padding(10)
                .style(container::rounded_box),
            );
        }
        for team in &observed.teams {
            c = c.push(self.view_team_card(team));
        }
        column![
            header,
            rule::horizontal(1),
            scrollable(c).height(Length::Fill),
            rule::horizontal(1),
            self.view_lab_footer(),
        ]
        .height(Length::Fill)
        .into()
    }

    /// The failure drawer in the right column: the worker's fields, its error lines and the tail
    /// of its own log. `Close` or Esc brings the observations back.
    fn view_failure_drawer(&self, drawer: &FailureDrawer) -> Element<'_, Message> {
        let t = self.tokens();
        let header = container(
            row![
                text("WORKER FAILURE")
                    .font(theme::MONO)
                    .size(12)
                    .color(t.text_muted),
                Space::new().width(Length::Fill),
                button(text("Close").size(12))
                    .padding([2, 10])
                    .on_press(Message::CloseFailure)
                    .style(button::secondary),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([8, 12])
        .style(theme::panel_header);

        let mut body = column![].spacing(10).padding(16);
        if let Some(a) = self.status.agent(&drawer.agent) {
            body = body.push(
                text(a.name.clone())
                    .font(Font {
                        weight: iced::font::Weight::Bold,
                        ..theme::MONO
                    })
                    .size(20)
                    .color(t.danger),
            );
            body = body.push(
                column![
                    self.detail_row("Role", a.role.to_string()),
                    self.detail_row("Team", a.team.clone().unwrap_or_else(|| "lab".into())),
                    self.detail_row(
                        "Harness",
                        match &a.effort {
                            Some(e) => format!("{} / {} (effort {e})", a.harness, a.model),
                            None => format!("{} / {}", a.harness, a.model),
                        },
                    ),
                    self.detail_row("PID", a.pid.map_or_else(|| "-".into(), |p| p.to_string())),
                    self.detail_row("State", format!("{:?}", a.state)),
                ]
                .spacing(4),
            );

            body = body.push(section_label("LAST EVENT", t.text_muted));
            body = body.push(
                text(a.last_event.clone().unwrap_or_else(|| "none".into()))
                    .font(theme::MONO)
                    .size(12)
                    .color(t.text),
            );

            let warning_tone = if a.warnings.is_empty() {
                t.text_muted
            } else {
                t.warning
            };
            body = body.push(section_label(
                &format!("WARNINGS ({})", a.warnings.len()),
                warning_tone,
            ));
            if a.warnings.is_empty() {
                body = body.push(text("none").font(theme::MONO).size(12).color(t.text_muted));
            } else {
                for warning in &a.warnings {
                    body = body.push(
                        text(warning.clone())
                            .font(theme::MONO)
                            .size(12)
                            .color(t.warning),
                    );
                }
            }

            if let Some(turn_error) = turn_error_for(&a.name, &self.status) {
                body = body.push(section_label("LAST TURN ERROR", t.danger));
                body = body.push(
                    text(turn_error.to_string())
                        .font(theme::MONO)
                        .size(12)
                        .color(t.text),
                );
                if let Some(detail) = &self.error_detail {
                    body = body.push(
                        text(detail.clone())
                            .font(theme::MONO)
                            .size(12)
                            .color(t.text_muted),
                    );
                }
            }
        } else {
            body = body.push(
                text(format!("{} is no longer in the lab.", drawer.agent))
                    .font(theme::MONO)
                    .size(13)
                    .color(t.text_muted),
            );
        }

        let log_label = match &drawer.log {
            LogState::Loaded(Some(log)) => {
                format!("AGENT LOG · {} · last {AGENT_LOG_LINES} lines", log.file)
            }
            _ => "AGENT LOG".to_string(),
        };
        body = body.push(section_label(&log_label, t.text_muted));
        let log_body: Element<'_, Message> = match &drawer.log {
            LogState::Loading => text("Loading log…")
                .font(theme::MONO)
                .size(12)
                .color(t.text_muted)
                .into(),
            LogState::Failed(e) => text(format!("Could not read the log: {e}"))
                .font(theme::MONO)
                .size(12)
                .color(t.danger)
                .into(),
            LogState::Loaded(None) => text("no log file")
                .font(theme::MONO)
                .size(12)
                .color(t.text_muted)
                .into(),
            LogState::Loaded(Some(log)) => container(
                text(log.text.clone())
                    .font(theme::MONO)
                    .size(11)
                    .color(t.text),
            )
            .padding(8)
            .width(Length::Fill)
            .style(theme::team_card)
            .into(),
        };
        body = body.push(log_body);

        column![
            header,
            rule::horizontal(1),
            scrollable(body).height(Length::Fill),
            rule::horizontal(1),
            self.view_lab_footer(),
        ]
        .height(Length::Fill)
        .into()
    }

    /// One field row of the failure drawer: a muted label and a mono value.
    fn detail_row(&self, label: &str, value: String) -> Element<'_, Message> {
        let t = self.tokens();
        row![
            text(label.to_string())
                .font(theme::MONO)
                .size(11)
                .color(t.text_muted)
                .width(Length::Fixed(96.0)),
            text(value).font(theme::MONO).size(12).color(t.text),
        ]
        .spacing(8)
        .into()
    }

    /// One team card: the header, then active workers, failed workers and the archive, in order.
    fn view_team_card<'a>(&'a self, team: &observations::Team<'a>) -> Element<'a, Message> {
        let t = self.tokens();
        let badge_tone = match team.badge {
            observations::TeamBadge::Attention(_) => theme::Tone::Danger,
            observations::TeamBadge::Working => theme::Tone::Ok,
            observations::TeamBadge::Inactive => theme::Tone::Muted,
        };
        let mut header = row![
            text(format!("Team {}", team.name))
                .font(Font {
                    weight: iced::font::Weight::Bold,
                    ..theme::MONO
                })
                .size(14)
                .color(t.text),
        ]
        .spacing(4)
        .align_y(Alignment::Center);
        if let Some(role) = team.role {
            header = header.push(
                text(format!(" / {role}"))
                    .font(theme::MONO)
                    .size(12)
                    .color(t.text_muted),
            );
        }
        header = header.push(Space::new().width(Length::Fill)).push(
            container(text(team.badge.label()).font(theme::MONO).size(11))
                .padding([2, 8])
                .style(theme::team_badge(badge_tone)),
        );

        let mut body = column![].spacing(6);
        for a in &team.working {
            body = body.push(self.view_active_row(a));
        }
        if !team.failed.is_empty() {
            body = body.push(
                text("FAILED WORKERS (NEEDS REVIEW)")
                    .font(theme::MONO)
                    .size(11)
                    .color(t.danger),
            );
            for a in &team.failed {
                body = body.push(self.view_failed_row(a));
            }
        }
        if !team.archive.is_empty() {
            body = body.push(self.view_archive(team));
        }
        container(column![header, rule::horizontal(1).style(card_divider), body].spacing(8))
            .padding(12)
            .width(Length::Fill)
            .style(theme::team_card)
            .into()
    }

    /// An active worker: green dot, bold name, harness/model, pid, and when its turn started.
    fn view_active_row(&self, a: &AgentStatus) -> Element<'_, Message> {
        let t = self.tokens();
        let pid = a
            .pid
            .map_or_else(|| "pid -".to_string(), |p| format!("pid {p}"));
        let queued = Self::queued_suffix(a);
        let since = Self::since_label(a)
            .map(|s| format!("Working since {s}"))
            .unwrap_or_default();
        row![
            container(Space::new().width(8.0).height(8.0)).style(theme::dot(theme::Tone::Ok)),
            text(a.name.clone())
                .font(Font {
                    weight: iced::font::Weight::Bold,
                    ..theme::MONO
                })
                .size(13)
                .color(t.text),
            text(format!("{}/{}", a.harness, a.model))
                .font(theme::MONO)
                .size(11)
                .color(t.text_muted),
            text(format!("{pid}{queued}"))
                .font(theme::MONO)
                .size(11)
                .color(t.text_muted),
            Space::new().width(Length::Fill),
            text(since).font(theme::MONO).size(11).color(t.ok),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .into()
    }

    /// A failed or hung worker: the whole row is a button for the future failure drawer.
    fn view_failed_row(&self, a: &AgentStatus) -> Element<'_, Message> {
        let t = self.tokens();
        let label = if a.state == AgentState::Hung {
            "Hung"
        } else {
            "Failed"
        };
        button(
            row![
                text(a.name.clone())
                    .font(Font {
                        weight: iced::font::Weight::Bold,
                        ..theme::MONO
                    })
                    .size(13)
                    .color(t.danger),
                text(format!("{}/{}", a.harness, a.model))
                    .font(theme::MONO)
                    .size(11)
                    .color(t.text_muted),
                Space::new().width(Length::Fill),
                container(text(label).font(theme::MONO).size(11))
                    .padding([1, 6])
                    .style(theme::danger_pill),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .width(Length::Fill),
        )
        .padding([6, 8])
        .width(Length::Fill)
        .on_press(Message::OpenFailure(a.name.clone()))
        .style(theme::failed_row)
        .into()
    }

    /// The collapsible archive, collapsed unless the user expanded this team before.
    fn view_archive<'a>(&'a self, team: &observations::Team<'a>) -> Element<'a, Message> {
        let t = self.tokens();
        let expanded = self.appearance.archive_expanded(&team.name);
        let chevron = if expanded { "⌄" } else { "›" };
        let pill = format!("{} Done · {} Stopped", team.done_count, team.stopped_count);
        let mut section = column![
            button(
                row![
                    text(chevron).font(theme::MONO).size(14).color(t.text_muted),
                    text("Historical Workers Archive")
                        .font(theme::MONO)
                        .size(12)
                        .color(t.text_muted),
                    Space::new().width(Length::Fill),
                    container(text(pill).font(theme::MONO).size(11))
                        .padding([1, 6])
                        .style(theme::badge),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            )
            .padding([4, 6])
            .width(Length::Fill)
            .on_press(Message::ToggleArchive(team.name.clone()))
            .style(theme::archive_row)
        ]
        .spacing(4);
        if expanded {
            for a in &team.archive {
                section = section.push(
                    text(Self::archive_line(a))
                        .font(theme::MONO)
                        .size(11)
                        .color(t.text_muted),
                );
            }
        }
        section.into()
    }

    /// `HH:mm:ss` of the worker's current turn, when it has one.
    fn since_label(a: &AgentStatus) -> Option<String> {
        a.turn_started
            .as_deref()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.with_timezone(&Local).format("%H:%M:%S").to_string())
    }

    /// The compact one-line archive row of the old Lab screen.
    fn archive_line(a: &AgentStatus) -> String {
        let pid = a.pid.map_or_else(|| "-".to_string(), |p| p.to_string());
        let since = Self::since_label(a)
            .map(|t| format!(" since {t}"))
            .unwrap_or_default();
        format!(
            "{:<20} {:<12} {} {}  pid {pid}  {:?}{}{since}",
            a.name,
            a.role,
            a.harness,
            a.model,
            a.state,
            Self::queued_suffix(a)
        )
    }

    /// The right column's status bar: the lab name and the real polling interval, amber when the
    /// last status update is stale.
    fn view_lab_footer(&self) -> Element<'_, Message> {
        let t = self.tokens();
        let lab = if self.status.lab.trim().is_empty() {
            self.lab.paths.name.as_str()
        } else {
            self.status.lab.as_str()
        };
        let stale = is_stale(
            self.status.updated.as_deref(),
            self.status.state,
            chrono::Utc::now(),
        );
        let mut polling = format!("Polling: {}", polling_label(POLL_INTERVAL));
        if stale {
            polling.push_str(" · stale");
        }
        let polling_color = if stale { t.warning } else { t.text_muted };
        container(
            row![
                text(lab.to_string())
                    .font(theme::MONO)
                    .size(12)
                    .color(t.text_muted),
                Space::new().width(Length::Fill),
                text(polling)
                    .font(theme::MONO)
                    .size(12)
                    .color(polling_color),
            ]
            .align_y(Alignment::Center),
        )
        .padding([6, 12])
        .style(theme::panel_header)
        .into()
    }

    fn view_board(&self) -> Element<'_, Message> {
        let mut c = column![text("Board").size(22)].spacing(8).padding(16);
        for p in self.lab.board().projects {
            let reason = p
                .blocked_reason
                .as_ref()
                .map(|r| format!(" — {r}"))
                .unwrap_or_default();
            c = c.push(
                container(text(format!(
                    "{}  ({})  v{}  {:?}{reason}  merged PRs: {}",
                    p.name,
                    p.repo,
                    p.current_spec_version(),
                    p.state,
                    p.merged_prs.len()
                )))
                .padding(10)
                .style(container::rounded_box)
                .width(Length::Fill),
            );
        }
        scrollable(c).into()
    }

    /// The scrolling message list and the "new messages" pill in the Lab's conversation column.
    fn view_chat_log(&self) -> Element<'_, Message> {
        let mut col = column![].spacing(10).padding(16);
        if self.chat.has_older() {
            col = col.push(
                button("Load older messages")
                    .style(button::secondary)
                    .on_press(Message::LoadOlder),
            );
        }
        for r in self.chat.rows() {
            match r {
                ChatRow::DateSeparator(d) => {
                    col = col.push(container(text(d).size(13)).center_x(Length::Fill))
                }
                ChatRow::Message { index, label } => {
                    col = col.push(self.view_message(&self.chat.messages[index], label))
                }
            }
        }
        let working = self
            .status
            .agent("orchestrator")
            .filter(|a| a.state == AgentState::Working)
            .map(|a| {
                let since = a
                    .turn_started
                    .as_deref()
                    .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                    .map(|t| t.with_timezone(&Local).format("%H:%M:%S").to_string())
                    .unwrap_or_default();
                text(format!("The Orchestrator is working (since {since})…")).size(13)
            });
        if let Some(w) = working {
            col = col.push(w);
        }
        let list = scrollable(container(col).center_x(Length::Fill))
            .id(CHAT_ID)
            .on_scroll(Message::Scrolled)
            .anchor_bottom()
            .height(Length::Fill);
        let mut stack = column![list].height(Length::Fill);
        if self.chat.unseen > 0 {
            stack = stack.push(
                container(
                    button(text(format!("New messages ({})", self.chat.unseen)))
                        .on_press(Message::JumpToBottom)
                        .style(button::primary),
                )
                .center_x(Length::Fill),
            );
        }
        stack.into()
    }

    /// The read-only Select view for the picked message in the Lab's conversation column.
    fn view_select(&self) -> Option<Element<'_, Message>> {
        let (_, content) = self.chat.selecting.as_ref()?;
        let select = container(
            column![
                text("Select text, then Copy (or Ctrl+C)").size(13),
                text_editor(content)
                    .on_action(Message::SelectAction)
                    .height(240)
                    .font(Font::MONOSPACE),
                row![
                    button("Copy selection").on_press(Message::CopySelection),
                    button("Close")
                        .on_press(Message::CloseSelect)
                        .style(button::secondary)
                ]
                .spacing(8)
            ]
            .spacing(6),
        )
        .padding(12)
        .style(container::rounded_box);
        Some(container(select).center_x(Length::Fill).padding(8).into())
    }

    /// The composer row: the multiline editor plus Send at the bottom of the Lab conversation.
    fn view_composer(&self) -> Element<'_, Message> {
        let lines = self.chat.composer.line_count();
        let composer = text_editor(&self.chat.composer)
            .placeholder("Message the Orchestrator — Enter sends, Shift+Enter adds a line")
            .on_action(Message::Composer)
            .key_binding(chat::composer_binding(Message::Send))
            .height(chat::composer_height(
                lines,
                self.appearance.composer_max_lines,
            ));
        let send = button("Send")
            .on_press(Message::Send)
            .style(button::primary);
        row![composer, send]
            .spacing(8)
            .align_y(Alignment::End)
            .into()
    }

    fn view_message<'a>(
        &'a self,
        m: &'a chat::ChatMessage,
        label: Option<String>,
    ) -> Element<'a, Message> {
        let t = self.tokens();
        let variant = m.variant();
        let is_system = variant == chat::Variant::System;
        let settings = markdown::Settings::with_text_size(
            15,
            markdown::Style::from(&self.resolved_theme()),
        );
        let folded = !is_system && m.is_folded(self.appearance.fold_lines);
        let items: Vec<&markdown::Item> = if folded {
            let mut lines = 0;
            m.items
                .iter()
                .take_while(|i| {
                    lines += item_lines(i);
                    lines <= self.appearance.fold_lines
                })
                .collect()
        } else {
            m.items.iter().collect()
        };
        let viewer = ChatViewer;
        let content: Element<'a, Message> = if is_system {
            text(m.shown.clone())
                .font(theme::MONO)
                .size(13)
                .color(t.text_muted)
                .into()
        } else {
            markdown::view_with(items, settings, &viewer)
        };
        let mut body = column![].spacing(6);
        let heading = match variant {
            chat::Variant::User => Some("You".to_string()),
            chat::Variant::System | chat::Variant::Orchestrator => label,
        };
        if let Some(l) = heading {
            body = body.push(match variant {
                chat::Variant::User => text(l).font(theme::MONO).size(12).color(t.accent),
                chat::Variant::System => text(l)
                    .font(Font {
                        weight: iced::font::Weight::Bold,
                        ..theme::MONO
                    })
                    .size(13)
                    .color(t.text),
                chat::Variant::Orchestrator => text(l)
                    .font(Font {
                        weight: iced::font::Weight::Bold,
                        ..Font::DEFAULT
                    })
                    .size(13)
                    .color(t.text),
            });
        }
        body = body.push(content);
        if !is_system {
            if folded {
                body = body.push(
                    button(text("Show more").size(13))
                        .style(button::secondary)
                        .on_press(Message::ToggleFold(m.id.clone())),
                );
            } else if m.lines > self.appearance.fold_lines {
                body = body.push(
                    button(text("Show less").size(13))
                        .style(button::secondary)
                        .on_press(Message::ToggleFold(m.id.clone())),
                );
            }
        }
        let time = text(m.ts.with_timezone(&Local).format("%H:%M").to_string())
            .font(theme::MONO)
            .size(11)
            .color(t.text_muted);
        let mut actions = row![
            time,
            Space::new().width(Length::Fill),
            button(text("Copy").size(12))
                .style(button::text)
                .on_press(Message::CopyMessage(m.id.clone())),
            button(text("Select").size(12))
                .style(button::text)
                .on_press(Message::Select(m.id.clone()))
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        if m.kind == df_hub::mail::Kind::TurnError
            && let Some(orig) = self
                .lab
                .conversation()
                .into_iter()
                .rev()
                .find(|x| x.from == "user" && x.ts <= m.ts)
        {
            actions = actions.push(
                button(text("Retry").size(12))
                    .on_press(Message::Retry(orig.id))
                    .style(button::danger),
            );
        }
        let card = column![body, rule::horizontal(1).style(card_divider), actions].spacing(8);
        let card = container(card)
            .padding(12)
            .width(Length::Fill)
            .style(message_card_style(variant == chat::Variant::User));
        if variant == chat::Variant::User {
            container(card)
                .padding(Padding::ZERO.left(32.0))
                .width(Length::Fill)
                .into()
        } else {
            card.into()
        }
    }

    fn view_memory(&self) -> Element<'_, Message> {
        let mut c = column![
            text("Lab memory").size(22),
            text_input("Search the lab memory…", &self.memory_query).on_input(Message::MemoryQuery)
        ]
        .spacing(8)
        .padding(16);
        if let Some((id, title, content)) = &self.editing {
            c = c.push(
                column![
                    text(format!("Editing #{id} {title}")),
                    text_editor(content)
                        .on_action(Message::MemoryEditAction)
                        .height(160),
                    button("Save").on_press(Message::MemorySave)
                ]
                .spacing(6),
            );
        }
        for e in &self.memory {
            let line = format!(
                "#{} [{}] [{}] {}{}",
                e.id,
                e.scope.key(),
                e.source.as_str(),
                if e.title.is_empty() {
                    String::new()
                } else {
                    format!("{}: ", e.title)
                },
                e.body
            );
            c = c.push(
                container(
                    row![
                        text(line).width(Length::Fill),
                        button("Edit")
                            .on_press(Message::MemoryEdit(e.id))
                            .style(button::secondary),
                        button("Delete")
                            .on_press(Message::MemoryForget(e.id))
                            .style(button::danger)
                    ]
                    .spacing(8),
                )
                .padding(8)
                .style(container::rounded_box),
            );
        }
        scrollable(c).into()
    }

    fn view_settings(&self) -> Element<'_, Message> {
        let mut c = column![text("Role settings").size(22), text("Only installed and logged-in harnesses can be picked. Models come from each harness's own list.").size(13)].spacing(10).padding(16);
        let harnesses = self.settings.selectable_harnesses();
        for (h, a) in &self.settings.availability {
            if let Some(r) = a.reason() {
                c = c.push(text(format!("{h}: unavailable — {} ({r})", a.word())).size(12));
            }
        }
        for role in Role::ALL {
            let s = self.settings.roles.get(role);
            let models = self.settings.models_for(s.harness);
            let mut efforts = vec!["default".to_string()];
            efforts.extend(self.settings.efforts_for(s.harness, &s.model));
            let mut r = row![
                text(role.to_string()).width(120),
                pick_list(harnesses.clone(), Some(s.harness), move |h| {
                    Message::SetHarness(role, h)
                })
                .width(160),
                pick_list(models, Some(s.model.clone()), move |m| Message::SetModel(
                    role, m
                ))
                .width(320),
                pick_list(
                    efforts,
                    Some(s.effort.clone().unwrap_or_else(|| "default".into())),
                    move |e| Message::SetEffort(role, e)
                )
                .width(120),
            ];
            if !self.settings.model_offered(role) {
                r = r.push(
                    text(format!(
                        "{} is no longer offered by {}; pick another before saving.",
                        s.model, s.harness
                    ))
                    .size(12),
                );
            }
            c = c.push(r.spacing(8).align_y(Alignment::Center));
        }
        c = c.push(
            row![
                button("Save")
                    .on_press(Message::SaveRoles)
                    .style(button::primary),
                button("Refresh model lists")
                    .on_press(Message::RefreshModels(true))
                    .style(button::secondary)
            ]
            .spacing(8),
        );
        c = c.push(text("Appearance").size(18));
        c = c.push(pick_list(
            [ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark],
            Some(self.appearance.theme),
            Message::SetTheme,
        ));
        scrollable(c).into()
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let ticks = iced::time::every(POLL_INTERVAL).map(|_| Message::Tick);
        let theme = iced::system::theme_changes().map(Message::SystemTheme);
        if self.failure.is_none() {
            return Subscription::batch([ticks, theme]);
        }
        Subscription::batch([
            ticks,
            theme,
            iced::event::listen_with(escape_event),
        ])
    }

    pub fn theme(&self) -> Option<Theme> {
        theme_for(&self.appearance)
    }

    /// The theme the renderer uses: the explicit choice, or the system's resolved theme.
    fn resolved_theme(&self) -> Theme {
        resolved_theme(&self.appearance, self.system_theme)
    }

    /// The colour palette for the theme the renderer resolved, including the system theme.
    fn tokens(&self) -> &'static theme::Tokens {
        theme::tokens_for_theme(&self.resolved_theme())
    }
}

/// An uppercase mono section label of the failure drawer.
fn section_label(label: &str, color: iced::Color) -> Element<'static, Message> {
    text(label.to_string())
        .font(theme::MONO)
        .size(11)
        .color(color)
        .into()
}

/// The lab's last turn error when its first word is this agent; another worker's error is not
/// this worker's failure reason.
pub fn turn_error_for<'a>(agent: &str, status: &'a LabStatus) -> Option<&'a str> {
    let error = status.last_turn_error.as_deref()?;
    let (who, _) = error.split_once(' ')?;
    (who == agent).then_some(error)
}

/// Esc closes the failure drawer.
fn escape_message(event: &iced::keyboard::Event) -> Option<Message> {
    match event {
        iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
            ..
        } => Some(Message::CloseFailure),
        _ => None,
    }
}

/// The subscription adapter: it takes every event, not only the ignored ones, so Esc also closes
/// the drawer while the composer or the Select editor holds focus (its default Esc unfocuses).
fn escape_event(
    event: iced::Event,
    _status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Keyboard(event) => escape_message(&event),
        _ => None,
    }
}

/// The polling interval as the Lab footer shows it: `700ms`, `1s` or `1.5s`.
pub fn polling_label(interval: Duration) -> String {
    let millis = interval.as_millis();
    if millis < 1000 {
        format!("{millis}ms")
    } else if millis.is_multiple_of(1000) {
        format!("{}s", millis / 1000)
    } else {
        format!("{:.1}s", interval.as_secs_f64())
    }
}

/// The last status update is older than [`STALE_AFTER`]; a stopped lab writes no status at all,
/// so it is never stale.
pub fn is_stale(
    updated: Option<&str>,
    state: LabState,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    if matches!(state, LabState::Stopped) {
        return false;
    }
    let Some(updated) = updated.and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()) else {
        return false;
    };
    let age = now.signed_duration_since(updated);
    age.num_milliseconds() > STALE_AFTER.as_millis() as i64
}

/// The app's theme from the appearance setting (`None`: follow the system).
pub fn theme_for(a: &Appearance) -> Option<Theme> {
    match a.theme {
        ThemeChoice::System => None,
        ThemeChoice::Light => Some(Theme::Light),
        ThemeChoice::Dark => Some(Theme::Dark),
    }
}

/// The theme the app renders with: the explicit choice, else the system mode's default theme.
pub fn resolved_theme(a: &Appearance, system: iced::theme::Mode) -> Theme {
    theme_for(a).unwrap_or_else(|| Theme::default(system))
}

/// A message card's surface: the user's own messages use the blue-tinted background.
fn message_card_style(user: bool) -> impl Fn(&Theme) -> container::Style + 'static {
    move |theme| {
        let t = theme::tokens_for_theme(theme);
        container::Style {
            text_color: Some(t.text),
            background: Some(Background::Color(if user {
                t.bg_card_user
            } else {
                t.bg_card
            })),
            border: Border {
                color: t.border,
                width: 1.0,
                radius: t.radius.into(),
            },
            ..container::Style::default()
        }
    }
}

/// The 1px divider between a message body and its footer.
fn card_divider(theme: &Theme) -> rule::Style {
    rule::Style {
        color: theme::tokens_for_theme(theme).border,
        radius: 0.0.into(),
        fill_mode: rule::FillMode::Full,
        snap: true,
    }
}

fn item_lines(i: &markdown::Item) -> usize {
    match i {
        markdown::Item::CodeBlock { lines, .. } => lines.len() + 2,
        markdown::Item::List { bullets, .. } => bullets.len(),
        markdown::Item::Table { rows, .. } => rows.len() + 1,
        _ => 2,
    }
}

fn host_availability(h: HarnessId) -> df_harness::Availability {
    let a = df_harness::adapter(h);
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    match df_harness::resolve::resolve_binary(
        a.as_ref(),
        &home,
        &std::env::var("PATH").unwrap_or_default(),
    ) {
        Err(e) => df_harness::Availability::NotInstalled {
            reason: e.to_string(),
        },
        Ok(binary) => match a.check_login(&home) {
            Ok(()) => df_harness::Availability::Available { binary },
            Err(reason) => df_harness::Availability::NotLoggedIn { binary, reason },
        },
    }
}

/// Links open in the browser; lab paths open in the file manager; PR references on GitHub.
fn open_link(url: &str, lab: &Lab) {
    let target = if let Some(p) = url.strip_prefix("file:///lab/") {
        lab.paths.root().join(p).display().to_string()
    } else if let Some(sha) = url.strip_prefix("commit:") {
        format!("https://github.com/search?type=commits&q={sha}")
    } else {
        url.to_string()
    };
    let _ = std::process::Command::new("xdg-open")
        .arg(target)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// The chat's Markdown viewer: links produce a message, and every code block gets a Copy button
/// that copies only its code.
pub struct ChatViewer;

impl<'a> markdown::Viewer<'a, Message> for ChatViewer {
    fn on_link_click(url: markdown::Uri) -> Message {
        Message::Link(url)
    }

    fn code_block(
        &self,
        settings: markdown::Settings,
        language: Option<&'a str>,
        code: &'a str,
        lines: &'a [markdown::Text],
    ) -> Element<'a, Message> {
        let header = row![
            text(language.unwrap_or("code").to_string()).size(12),
            Space::new().width(Length::Fill),
            button(text("Copy").size(12))
                .style(button::text)
                .on_press(Message::CopyCode(code.to_string()))
        ]
        .align_y(Alignment::Center);
        column![
            header,
            markdown::code_block(settings, lines, Self::on_link_click)
        ]
        .spacing(2)
        .into()
    }
}

pub fn run() -> iced::Result {
    iced::application(App::boot, App::update, App::view)
        .title("Dark Factory")
        .subscription(App::subscription)
        .theme(App::theme)
        .window_size((1100.0, 780.0))
        .run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lab_row_appends_the_queue_place() {
        let mut a = df_core::status::AgentStatus {
            name: "coder-2".into(),
            role: Role::Coder,
            team: Some("toy".into()),
            project: None,
            harness: HarnessId::Agy,
            model: "m".into(),
            effort: None,
            pid: None,
            state: AgentState::Starting,
            queued_position: Some(2),
            session_id: None,
            turn_started: None,
            last_event: None,
            restarts: 0,
            started_by: None,
            cwd: None,
            warnings: vec![],
        };
        assert_eq!(App::queued_suffix(&a), "  queued #2");
        a.queued_position = None;
        assert_eq!(App::queued_suffix(&a), "");
    }

    #[test]
    fn the_archive_row_keeps_the_old_one_line_format() {
        let a = AgentStatus {
            name: "coder-32".into(),
            role: Role::Coder,
            team: Some("toy".into()),
            project: None,
            harness: HarnessId::ClaudeCode,
            model: "sonnet".into(),
            effort: None,
            pid: Some(1234),
            state: AgentState::Done,
            queued_position: None,
            session_id: None,
            turn_started: None,
            last_event: None,
            restarts: 0,
            started_by: None,
            cwd: None,
            warnings: vec![],
        };
        let line = App::archive_line(&a);
        for part in [
            "coder-32",
            "coder",
            "claude-code",
            "sonnet",
            "pid 1234",
            "Done",
        ] {
            assert!(line.contains(part), "{part} missing from {line:?}");
        }
    }

    #[test]
    fn the_footer_shows_the_real_polling_interval() {
        assert_eq!(polling_label(Duration::from_millis(700)), "700ms");
        assert_eq!(polling_label(Duration::from_secs(1)), "1s");
        assert_eq!(polling_label(Duration::from_millis(1500)), "1.5s");
    }

    #[test]
    fn a_status_update_older_than_the_stale_window_is_stale_unless_stopped() {
        let now = chrono::Utc::now();
        let fresh = (now - chrono::Duration::milliseconds(2500)).to_rfc3339();
        let old = (now - chrono::Duration::seconds(7)).to_rfc3339();
        assert!(!is_stale(Some(&fresh), LabState::Running, now));
        assert!(is_stale(Some(&old), LabState::Running, now));
        // A stopped lab writes no status, so its age says nothing about polling.
        assert!(!is_stale(Some(&old), LabState::Stopped, now));
        assert!(!is_stale(None, LabState::Running, now));
        assert!(!is_stale(Some("not a timestamp"), LabState::Running, now));
    }

    #[test]
    fn system_theme_tokens_match_the_resolved_theme() {
        let system = Appearance {
            theme: ThemeChoice::System,
            ..Appearance::default()
        };
        let dark = resolved_theme(&system, iced::theme::Mode::Dark);
        assert!(dark.extended_palette().is_dark);
        assert_eq!(theme::tokens_for_theme(&dark), &theme::DARK);
        let light = resolved_theme(&system, iced::theme::Mode::Light);
        assert!(!light.extended_palette().is_dark);
        assert_eq!(theme::tokens_for_theme(&light), &theme::LIGHT);
    }

    #[test]
    fn only_the_workers_own_turn_error_is_shown_in_its_drawer() {
        let status = LabStatus {
            last_turn_error: Some("coder-1 turn failed (exit 1)".into()),
            ..LabStatus::default()
        };
        assert_eq!(
            turn_error_for("coder-1", &status),
            Some("coder-1 turn failed (exit 1)")
        );
        assert_eq!(turn_error_for("coder-10", &status), None);
        assert_eq!(turn_error_for("reviewer-2", &status), None);
        assert_eq!(turn_error_for("coder-1", &LabStatus::default()), None);
    }

    #[test]
    fn escape_closes_the_failure_drawer() {
        use iced::keyboard::{Event, Key, Location, Modifiers, key};
        let press = |k: Key| Event::KeyPressed {
            key: k.clone(),
            modified_key: k,
            physical_key: key::Physical::Code(key::Code::Escape),
            location: Location::Standard,
            modifiers: Modifiers::empty(),
            text: None,
            repeat: false,
        };
        let event = press(Key::Named(key::Named::Escape));
        assert!(matches!(
            escape_message(&event),
            Some(Message::CloseFailure)
        ));
        // The subscription must close even when a focused editor captured the key.
        assert!(matches!(
            escape_event(
                iced::Event::Keyboard(event),
                iced::event::Status::Captured,
                iced::window::Id::unique()
            ),
            Some(Message::CloseFailure)
        ));
        assert!(escape_message(&press(Key::Character("x".into()))).is_none());
    }
}
