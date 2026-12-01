//! The chat model, apart from the widgets so it can be tested: messages parsed **once** into
//! Markdown items (scrolling never re-parses), grouping into runs with one speaker label, date
//! separators, folding of long messages, the composer's key bindings, copy and select.

use std::cell::Cell;

use chrono::{DateTime, Local, Utc};
use df_hub::mail::{Kind, Message};
use iced::widget::markdown;
use iced::widget::text_editor;

thread_local! {
    static PARSES: Cell<usize> = const { Cell::new(0) };
}

/// Markdown parses done on this thread, so tests can prove scrolling never re-parses.
pub fn parse_count() -> usize {
    PARSES.with(Cell::get)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    User,
    Lab,
}

/// How a message is drawn: the Orchestrator's prose, a machine notice, or the user's own text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    Orchestrator,
    System,
    User,
}

/// One message with its parse cached.
#[derive(Debug)]
pub struct ChatMessage {
    pub id: String,
    pub side: Side,
    pub from: String,
    pub ts: DateTime<Utc>,
    pub kind: Kind,
    /// The original Markdown, exactly as sent: what Copy puts on the clipboard.
    pub source: String,
    /// What is shown: the source without a repeated first line.
    pub shown: String,
    pub items: Vec<markdown::Item>,
    pub lines: usize,
    pub expanded: bool,
}

/// Drops a first line that repeats the line before it (a subject shown above a body that
/// starts with the same line), so no first line is ever shown twice.
pub fn dedup_first_line(body: &str) -> String {
    let mut lines = body.lines();
    let (Some(first), Some(second)) = (lines.next(), lines.clone().find(|l| !l.trim().is_empty()))
    else {
        return body.to_string();
    };
    let norm = |s: &str| {
        s.trim()
            .trim_start_matches('#')
            .trim()
            .trim_matches('*')
            .trim()
            .to_lowercase()
    };
    if !first.trim().is_empty() && norm(first) == norm(second) {
        let rest: Vec<&str> = body.lines().skip(1).collect();
        return rest.join("\n").trim_start_matches('\n').to_string();
    }
    body.to_string()
}

impl ChatMessage {
    pub fn from_mail(m: &Message) -> ChatMessage {
        let shown = dedup_first_line(&m.body);
        PARSES.with(|p| p.set(p.get() + 1));
        let items: Vec<markdown::Item> = markdown::parse(&shown).collect();
        ChatMessage {
            id: m.id.clone(),
            side: if m.from == "user" {
                Side::User
            } else {
                Side::Lab
            },
            from: m.from.clone(),
            ts: m.ts,
            kind: m.kind,
            source: m.body.clone(),
            lines: shown.lines().count(),
            shown,
            items,
            expanded: false,
        }
    }

    pub fn is_folded(&self, fold_lines: usize) -> bool {
        !self.expanded && self.lines > fold_lines
    }

    /// `df_hub::mail::Kind` has no system variant (the Orchestrator writes Chat/Report/Summary
    /// like prose), so the sender decides: the user, the Orchestrator, or a machine notice such
    /// as `lab` or `watchdog`, drawn with its source.
    pub fn variant(&self) -> Variant {
        match (self.side, self.from.as_str()) {
            (Side::User, _) => Variant::User,
            (Side::Lab, "orchestrator") => Variant::Orchestrator,
            (Side::Lab, _) => Variant::System,
        }
    }

    /// The code of every fenced block, for the code-block Copy buttons.
    pub fn code_blocks(&self) -> Vec<String> {
        self.items
            .iter()
            .filter_map(|i| match i {
                markdown::Item::CodeBlock { code, .. } => Some(code.clone()),
                _ => None,
            })
            .collect()
    }
}

/// An entry in the chat column.
#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    DateSeparator(String),
    /// A message index; `label` is set on the first message of a run from the same side.
    Message {
        index: usize,
        label: Option<String>,
    },
}

/// The chat: messages, scroll position, composer draft, select view.
pub struct Chat {
    pub messages: Vec<ChatMessage>,
    /// How many of the newest messages are shown ("Load older messages" raises it).
    pub window: usize,
    pub at_bottom: bool,
    pub unseen: usize,
    pub composer: text_editor::Content,
    pub selecting: Option<(String, text_editor::Content)>,
}

pub const PAGE: usize = 200;

impl Default for Chat {
    fn default() -> Self {
        Chat {
            messages: Vec::new(),
            window: PAGE,
            at_bottom: true,
            unseen: 0,
            composer: text_editor::Content::new(),
            selecting: None,
        }
    }
}

impl Chat {
    /// Adds messages not seen yet; each is parsed exactly once.
    pub fn sync(&mut self, mail: &[Message]) -> usize {
        let mut added = 0;
        for m in mail {
            if self.messages.iter().any(|c| c.id == m.id) {
                continue;
            }
            self.messages.push(ChatMessage::from_mail(m));
            added += 1;
        }
        if added > 0 {
            self.messages.sort_by_key(|m| m.ts);
            if !self.at_bottom {
                self.unseen += added;
            }
        }
        added
    }

    pub fn first_shown(&self) -> usize {
        self.messages.len().saturating_sub(self.window)
    }

    pub fn has_older(&self) -> bool {
        self.first_shown() > 0
    }

    pub fn load_older(&mut self) {
        self.window += PAGE;
    }

    /// The rows to draw: date separators between days, one label per run of messages from the
    /// same speaker (a system notice's source counts separately from the Orchestrator).
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut last_day = None;
        let mut last_speaker: Option<String> = None;
        for (i, m) in self.messages.iter().enumerate().skip(self.first_shown()) {
            let day = m.ts.with_timezone(&Local).date_naive();
            if last_day != Some(day) {
                rows.push(Row::DateSeparator(day.format("%A, %d %B %Y").to_string()));
                last_day = Some(day);
                last_speaker = None;
            }
            let variant = m.variant();
            let speaker = match variant {
                Variant::User => "user".to_string(),
                Variant::Orchestrator => "orchestrator".to_string(),
                Variant::System => format!("system:{}", m.from),
            };
            let label =
                (last_speaker.as_deref() != Some(speaker.as_str())).then(|| match variant {
                    Variant::User => "You".to_string(),
                    Variant::Orchestrator => pretty_name(&m.from),
                    Variant::System => m.from.clone(),
                });
            last_speaker = Some(speaker);
            rows.push(Row::Message { index: i, label });
        }
        rows
    }

    /// The scroll position changed: at the bottom, the "New messages" pill goes away.
    pub fn scrolled(&mut self, at_bottom: bool) {
        self.at_bottom = at_bottom;
        if at_bottom {
            self.unseen = 0;
        }
    }

    pub fn toggle_fold(&mut self, id: &str) {
        if let Some(m) = self.messages.iter_mut().find(|m| m.id == id) {
            m.expanded = !m.expanded;
        }
    }

    pub fn message(&self, id: &str) -> Option<&ChatMessage> {
        self.messages.iter().find(|m| m.id == id)
    }

    /// Opens the Select view: a read-only editor holding the original text.
    pub fn open_select(&mut self, id: &str) {
        if let Some(m) = self.message(id) {
            self.selecting = Some((id.to_string(), text_editor::Content::with_text(&m.source)));
        }
    }

    /// Applies an action to the Select view, but only non-edit actions (it is read-only).
    pub fn select_action(&mut self, action: text_editor::Action) {
        if action.is_edit() {
            return;
        }
        if let Some((_, c)) = self.selecting.as_mut() {
            c.perform(action);
        }
    }

    pub fn selected_text(&self) -> Option<String> {
        self.selecting.as_ref().and_then(|(_, c)| c.selection())
    }

    /// Takes the composer's draft for sending; empty drafts are not sent.
    pub fn take_draft(&mut self) -> Option<String> {
        let text = self.composer.text();
        let trimmed = text.trim_end_matches('\n');
        if trimmed.trim().is_empty() {
            return None;
        }
        let out = trimmed.to_string();
        self.composer = text_editor::Content::new();
        Some(out)
    }
}

pub fn pretty_name(agent: &str) -> String {
    match agent {
        "orchestrator" => "Orchestrator".into(),
        "watchdog" => "Watchdog".into(),
        other => other.to_string(),
    }
}

/// The composer's keys: Enter sends, Shift+Enter adds a new line; everything else as usual.
pub fn composer_binding<M: Clone>(
    send: M,
) -> impl Fn(text_editor::KeyPress) -> Option<text_editor::Binding<M>> {
    move |kp: text_editor::KeyPress| {
        use iced::keyboard::{Key, key::Named};
        if let Key::Named(Named::Enter) = kp.key {
            if !matches!(kp.status, text_editor::Status::Focused { .. }) {
                return None;
            }
            return Some(if kp.modifiers.shift() {
                text_editor::Binding::Enter
            } else {
                text_editor::Binding::Custom(send.clone())
            });
        }
        text_editor::Binding::from_key_press(kp)
    }
}

/// The composer grows with its text, up to `max_lines`, then scrolls.
pub fn composer_height(draft_lines: usize, max_lines: usize) -> f32 {
    let lines = draft_lines.clamp(1, max_lines.max(1));
    lines as f32 * 22.0 + 18.0
}

/// File paths and commit or PR references in a message, made clickable.
pub fn references(text: &str) -> Vec<(String, String)> {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"(?P<pr>\b[\w.-]+/[\w.-]+#\d+\b)|(?P<path>(?:/lab|~|\.)?/[\w.\-/]+\.\w{1,8}\b)|(?P<sha>\b[0-9a-f]{7,40}\b)").unwrap());
    re.captures_iter(text)
        .filter_map(|c| {
            if let Some(m) = c.name("pr") {
                let (repo, n) = m.as_str().split_once('#')?;
                return Some((
                    m.as_str().to_string(),
                    format!("https://github.com/{repo}/pull/{n}"),
                ));
            }
            if let Some(m) = c.name("path") {
                return Some((m.as_str().to_string(), format!("file://{}", m.as_str())));
            }
            c.name("sha")
                .map(|m| (m.as_str().to_string(), format!("commit:{}", m.as_str())))
        })
        .collect()
}
