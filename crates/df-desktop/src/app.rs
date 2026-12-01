//! The desktop app (iced 0.14, native, no web view).

use std::time::Duration;

use chrono::Local;
use df_core::roles::{HarnessId, Role};
use df_core::settings::{Appearance, ThemeChoice};
use df_core::status::{AgentState, LabState, LabStatus};
use iced::widget::{
    Space, button, column, container, markdown, pick_list, row, rule, scrollable, text,
    text_editor, text_input,
};
use iced::{Alignment, Element, Font, Length, Subscription, Task, Theme};

use crate::chat::{self, Chat, Row as ChatRow, Side};
use crate::data::{Lab, SettingsModel, last_error_detail};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Lab,
    Board,
    Chat,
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
    notice: Option<String>,
    busy: bool,
    memory_query: String,
    memory: Vec<df_memory::Entry>,
    editing: Option<(i64, String, text_editor::Content)>,
    /// Last offset the chat was snapped to; lets tests verify the snap target.
    pub last_scroll: Option<iced::widget::operation::RelativeOffset>,
}

const CHAT_ID: &str = "chat";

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
            lab,
            tab: Tab::Chat,
            status: LabStatus::default(),
            error_detail: None,
            chat: Chat::default(),
            settings,
            notice: None,
            busy: false,
            memory_query: String::new(),
            memory: Vec::new(),
            editing: None,
            last_scroll: None,
        };
        app.refresh();
        (app, Task::done(Message::RefreshModels(false)))
    }

    /// With `anchor_bottom`, relative offset 0.0 is the newest message.
    pub fn is_bottom_offset(relative_y: f32) -> bool {
        relative_y < 0.005
    }

    fn snap_to_bottom(&mut self) -> Task<Message> {
        let offset = iced::widget::operation::RelativeOffset::START;
        self.last_scroll = Some(offset);
        iced::widget::operation::snap_to(CHAT_ID, offset)
    }

    fn refresh(&mut self) {
        self.status = self.lab.status();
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

    pub fn view(&self) -> Element<'_, Message> {
        let tabs = row(
            [Tab::Lab, Tab::Board, Tab::Chat, Tab::Memory, Tab::Settings].map(|t| {
                let b = button(text(format!("{t:?}"))).on_press(Message::Tab(t));
                (if t == self.tab {
                    b.style(button::primary)
                } else {
                    b.style(button::text)
                })
                .into()
            }),
        )
        .spacing(4);
        let state = match self.status.state {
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
        let lifecycle = if matches!(self.status.state, LabState::Stopped) {
            button("Start")
                .on_press_maybe((!self.busy).then_some(Message::Start))
                .style(button::success)
        } else {
            button("Stop")
                .on_press_maybe((!self.busy).then_some(Message::Stop))
                .style(button::danger)
        };
        let header = row![
            tabs,
            Space::new().width(Length::Fill),
            text(state),
            lifecycle
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .padding(8);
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
            Tab::Chat => self.view_chat(),
            Tab::Memory => self.view_memory(),
            Tab::Settings => self.view_settings(),
        };
        body.push(page).into()
    }

    /// `  queued #N` while the agent waits for a slot in the Lab view; empty otherwise.
    fn queued_suffix(a: &df_core::status::AgentStatus) -> String {
        a.queued_position
            .map(|position| format!("  queued #{position}"))
            .unwrap_or_default()
    }

    fn view_lab(&self) -> Element<'_, Message> {
        let mut c = column![text(format!("Lab {}", self.lab.paths.name)).size(22)]
            .spacing(10)
            .padding(16);
        if let Some(reason) = &self.status.pause_reason {
            c = c.push(text(format!("Paused: {reason}")));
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
        let mut teams: std::collections::BTreeMap<String, Vec<&df_core::status::AgentStatus>> =
            Default::default();
        for a in &self.status.agents {
            teams
                .entry(a.team.clone().unwrap_or_else(|| "lab".into()))
                .or_default()
                .push(a);
        }
        for (team, agents) in teams {
            let mut t = column![text(format!("Team {team}")).size(17)].spacing(4);
            for a in agents {
                let since = a
                    .turn_started
                    .as_deref()
                    .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                    .map(|t| format!(" since {}", t.with_timezone(&Local).format("%H:%M:%S")))
                    .unwrap_or_default();
                let queued = Self::queued_suffix(a);
                t = t.push(
                    text(format!(
                        "{:<20} {:<12} {} {}  pid {}  {:?}{queued}{since}",
                        a.name,
                        a.role,
                        a.harness,
                        a.model,
                        a.pid.map_or("-".into(), |p| p.to_string()),
                        a.state
                    ))
                    .font(Font::MONOSPACE),
                );
            }
            c = c.push(
                container(t)
                    .padding(10)
                    .style(container::rounded_box)
                    .width(Length::Fill),
            );
        }
        scrollable(c).into()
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

    fn view_chat(&self) -> Element<'_, Message> {
        let width = chat_width(&self.appearance);
        let mut col = column![].spacing(10).padding(16).max_width(width);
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
        let mut stack = column![list];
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
        let bottom = container(
            container(row![composer, send].spacing(8).align_y(Alignment::End)).max_width(width),
        )
        .center_x(Length::Fill)
        .padding(12);
        let mut page = column![stack.height(Length::Fill), bottom];
        if let Some((_, content)) = &self.chat.selecting {
            let sel = container(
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
            .style(container::rounded_box)
            .max_width(width);
            page = page.push(container(sel).center_x(Length::Fill).padding(8));
        }
        page.into()
    }

    fn view_message<'a>(
        &'a self,
        m: &'a chat::ChatMessage,
        label: Option<String>,
    ) -> Element<'a, Message> {
        let settings = markdown::Settings::with_text_size(
            15,
            markdown::Style::from(&theme_for(&self.appearance).unwrap_or(Theme::Light)),
        );
        let folded = m.is_folded(self.appearance.fold_lines);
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
        let content = markdown::view_with(items, settings, &viewer);
        let time = text(m.ts.with_timezone(&Local).format("%H:%M").to_string()).size(12);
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
        let mut c = column![].spacing(6);
        if let Some(l) = label {
            c = c.push(text(l).size(13).font(Font {
                weight: iced::font::Weight::Bold,
                ..Font::DEFAULT
            }));
        }
        c = c.push(content);
        if folded {
            c = c.push(
                button(text("Show more").size(13))
                    .style(button::secondary)
                    .on_press(Message::ToggleFold(m.id.clone())),
            );
        } else if m.lines > self.appearance.fold_lines {
            c = c.push(
                button(text("Show less").size(13))
                    .style(button::secondary)
                    .on_press(Message::ToggleFold(m.id.clone())),
            );
        }
        c = c.push(actions);
        let bubble = container(c)
            .padding(12)
            .width(Length::Fill)
            .style(if m.side == Side::User {
                container::bordered_box
            } else {
                container::rounded_box
            });
        bubble.into()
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
        iced::time::every(Duration::from_millis(700)).map(|_| Message::Tick)
    }

    pub fn theme(&self) -> Option<Theme> {
        theme_for(&self.appearance)
    }
}

/// The chat column's width from the appearance setting.
pub fn chat_width(a: &Appearance) -> f32 {
    a.chat_width.clamp(420.0, 1600.0)
}

/// The app's theme from the appearance setting (`None`: follow the system).
pub fn theme_for(a: &Appearance) -> Option<Theme> {
    match a.theme {
        ThemeChoice::System => None,
        ThemeChoice::Light => Some(Theme::Light),
        ThemeChoice::Dark => Some(Theme::Dark),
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
}
