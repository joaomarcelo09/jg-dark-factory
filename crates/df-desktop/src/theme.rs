//! Design tokens and the custom styles of the top bar.
//!
//! The colours come from the Lab redesign spec (section 3) and have a dark and a light variant.
//! Fonts are the iced system defaults: no font is bundled.

use df_core::tasks::TaskColumn;
use iced::widget::{button, container};
use iced::{Background, Border, Color, Font, Theme};

/// A colour and metric palette for one variant of the app chrome.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tokens {
    pub bg_app: Color,
    pub bg_panel: Color,
    pub bg_card: Color,
    pub bg_card_user: Color,
    pub border: Color,
    pub text: Color,
    pub text_muted: Color,
    pub accent: Color,
    pub ok: Color,
    pub warning: Color,
    pub danger: Color,
    pub danger_bg: Color,
    pub danger_border: Color,
    pub neutral_badge: Color,
    /// The stage colours of the Board's column headers.
    pub stage_backlog: Color,
    pub stage_progress: Color,
    pub stage_review: Color,
    pub stage_done: Color,
    /// The stable project-chip palette; a project always gets the same entry.
    pub project_chips: [Color; 4],
    /// The background of a card's log block.
    pub bg_log: Color,
    /// Corner radius shared by pills, cards and badges, in logical pixels.
    pub radius: f32,
}

/// The system sans font (iced's default) for prose written by people or the orchestrator.
pub const SANS: Font = Font::DEFAULT;
/// The system monospace font for identifiers, machine data and status labels.
pub const MONO: Font = Font::MONOSPACE;

/// The dark palette: the tokens from the spec.
pub const DARK: Tokens = Tokens {
    bg_app: Color::from_rgb8(0x1b, 0x1e, 0x24),
    bg_panel: Color::from_rgb8(0x20, 0x24, 0x2b),
    bg_card: Color::from_rgb8(0x26, 0x2a, 0x32),
    bg_card_user: Color::from_rgb8(0x1e, 0x24, 0x33),
    border: Color::from_rgb8(0x31, 0x36, 0x41),
    text: Color::from_rgb8(0xe6, 0xe8, 0xeb),
    text_muted: Color::from_rgb8(0x8a, 0x90, 0x9b),
    accent: Color::from_rgb8(0x5b, 0x5c, 0xf0),
    ok: Color::from_rgb8(0x22, 0xc5, 0x5e),
    warning: Color::from_rgb8(0xf5, 0x9e, 0x0b),
    danger: Color::from_rgb8(0xef, 0x44, 0x44),
    danger_bg: Color::from_rgba8(0xef, 0x44, 0x44, 0.08),
    danger_border: Color::from_rgba8(0xef, 0x44, 0x44, 0.35),
    neutral_badge: Color::from_rgb8(0x3a, 0x3f, 0x4a),
    stage_backlog: Color::from_rgb8(0x8a, 0x90, 0x9b),
    stage_progress: Color::from_rgb8(0xf5, 0xb8, 0x2e),
    stage_review: Color::from_rgb8(0x38, 0xbd, 0xf8),
    stage_done: Color::from_rgb8(0x22, 0xc5, 0x5e),
    project_chips: [
        Color::from_rgb8(0x63, 0x66, 0xf1),
        Color::from_rgb8(0x22, 0xa6, 0xc9),
        Color::from_rgb8(0xa8, 0x55, 0xf7),
        Color::from_rgb8(0xf9, 0x73, 0x16),
    ],
    bg_log: Color::from_rgb8(0x16, 0x19, 0x1e),
    radius: 6.0,
};

/// The light variant, derived from the dark tokens.
pub const LIGHT: Tokens = Tokens {
    bg_app: Color::from_rgb8(0xf4, 0xf5, 0xf7),
    bg_panel: Color::from_rgb8(0xff, 0xff, 0xff),
    bg_card: Color::from_rgb8(0xec, 0xee, 0xf2),
    bg_card_user: Color::from_rgb8(0xee, 0xf2, 0xfb),
    border: Color::from_rgb8(0xd7, 0xda, 0xe1),
    text: Color::from_rgb8(0x1b, 0x1e, 0x24),
    text_muted: Color::from_rgb8(0x5c, 0x63, 0x70),
    accent: Color::from_rgb8(0x5b, 0x5c, 0xf0),
    ok: Color::from_rgb8(0x16, 0xa3, 0x4a),
    warning: Color::from_rgb8(0xd9, 0x77, 0x06),
    danger: Color::from_rgb8(0xdc, 0x26, 0x26),
    danger_bg: Color::from_rgba8(0xdc, 0x26, 0x26, 0.06),
    danger_border: Color::from_rgba8(0xdc, 0x26, 0x26, 0.35),
    neutral_badge: Color::from_rgb8(0xe2, 0xe5, 0xea),
    stage_backlog: Color::from_rgb8(0x6b, 0x72, 0x80),
    stage_progress: Color::from_rgb8(0xb4, 0x53, 0x09),
    stage_review: Color::from_rgb8(0x02, 0x84, 0xc7),
    stage_done: Color::from_rgb8(0x16, 0xa3, 0x4a),
    project_chips: [
        Color::from_rgb8(0x63, 0x66, 0xf1),
        Color::from_rgb8(0x22, 0xa6, 0xc9),
        Color::from_rgb8(0xa8, 0x55, 0xf7),
        Color::from_rgb8(0xf9, 0x73, 0x16),
    ],
    bg_log: Color::from_rgb8(0xf4, 0xf5, 0xf7),
    radius: 6.0,
};

/// The tokens for the theme the renderer actually resolved, which also covers `System`.
pub fn tokens_for_theme(theme: &Theme) -> &'static Tokens {
    if theme.extended_palette().is_dark {
        &DARK
    } else {
        &LIGHT
    }
}

/// A top bar tab: the active one is a filled indigo pill with white text.
pub fn tab(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style + 'static {
    move |theme, status| {
        let t = tokens_for_theme(theme);
        if active {
            let base = button::Style {
                background: Some(Background::Color(t.accent)),
                text_color: Color::WHITE,
                border: Border::default().rounded(t.radius),
                ..button::Style::default()
            };
            match status {
                button::Status::Hovered | button::Status::Pressed => button::Style {
                    background: Some(Background::Color(shade(t.accent, 0.9))),
                    ..base
                },
                _ => base,
            }
        } else {
            let base = button::Style {
                text_color: t.text_muted,
                border: Border::default().rounded(t.radius),
                ..button::Style::default()
            };
            match status {
                button::Status::Hovered => button::Style {
                    background: Some(Background::Color(t.bg_card)),
                    text_color: t.text,
                    ..base
                },
                _ => base,
            }
        }
    }
}

/// One half of the segmented run control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Segment {
    Start,
    Stop,
}

/// A run control segment. The one matching the current run state is filled in its own colour.
pub fn segment(
    segment: Segment,
    filled: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style + 'static {
    move |theme, status| {
        let t = tokens_for_theme(theme);
        let tone = match segment {
            Segment::Start => t.ok,
            Segment::Stop => t.danger,
        };
        let base = if filled {
            button::Style {
                background: Some(Background::Color(tone)),
                text_color: Color::WHITE,
                border: Border::default().rounded(t.radius),
                ..button::Style::default()
            }
        } else {
            button::Style {
                background: Some(Background::Color(t.bg_card)),
                text_color: t.text_muted,
                border: Border {
                    color: t.border,
                    width: 1.0,
                    radius: t.radius.into(),
                },
                ..button::Style::default()
            }
        };
        match status {
            button::Status::Hovered if filled => button::Style {
                background: Some(Background::Color(shade(tone, 0.9))),
                ..base
            },
            button::Status::Hovered => button::Style {
                background: Some(Background::Color(t.bg_panel)),
                text_color: t.text,
                ..base
            },
            button::Status::Disabled => button::Style {
                background: base.background.map(|b| match b {
                    Background::Color(c) => Background::Color(c.scale_alpha(0.5)),
                    other => other,
                }),
                text_color: base.text_color.scale_alpha(0.5),
                ..base
            },
            _ => base,
        }
    }
}

/// The semantic colour of a run status dot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warning,
    Danger,
    Muted,
}

/// A small round dot in the given tone, used by the run status.
pub fn dot(tone: Tone) -> impl Fn(&Theme) -> container::Style + 'static {
    move |theme| {
        let t = tokens_for_theme(theme);
        let color = match tone {
            Tone::Ok => t.ok,
            Tone::Warning => t.warning,
            Tone::Danger => t.danger,
            Tone::Muted => t.text_muted,
        };
        container::Style {
            background: Some(Background::Color(color)),
            border: Border::default().rounded(999.0),
            ..container::Style::default()
        }
    }
}

/// The colour of a Board stage: the column header text and dot.
pub fn stage_color(tokens: &Tokens, column: TaskColumn) -> Color {
    match column {
        TaskColumn::Backlog => tokens.stage_backlog,
        TaskColumn::InProgress => tokens.stage_progress,
        TaskColumn::Review => tokens.stage_review,
        TaskColumn::Done => tokens.stage_done,
    }
}

/// A small round dot in a Board stage colour, next to the column title.
pub fn stage_dot(column: TaskColumn) -> impl Fn(&Theme) -> container::Style + 'static {
    move |theme| {
        let color = stage_color(tokens_for_theme(theme), column);
        container::Style {
            background: Some(Background::Color(color)),
            border: Border::default().rounded(999.0),
            ..container::Style::default()
        }
    }
}

/// The project chip's colour, stable for the project's name.
pub fn project_color(tokens: &Tokens, project: &str) -> Color {
    let hash = project
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    tokens.project_chips[(hash % tokens.project_chips.len() as u64) as usize]
}

/// A colour at the ~15% opacity used by tinted chips, keeping the text in full colour.
pub fn tint(color: Color) -> Color {
    color.scale_alpha(0.15)
}

/// The top bar's background.
pub fn top_bar(theme: &Theme) -> container::Style {
    let t = tokens_for_theme(theme);
    container::Style {
        text_color: Some(t.text),
        background: Some(Background::Color(t.bg_panel)),
        ..container::Style::default()
    }
}

/// The surface of a Lab column header or footer status bar.
pub fn panel_header(theme: &Theme) -> container::Style {
    let t = tokens_for_theme(theme);
    container::Style {
        text_color: Some(t.text),
        background: Some(Background::Color(t.bg_panel)),
        ..container::Style::default()
    }
}

/// The surface of one Board column.
pub fn board_column(theme: &Theme) -> container::Style {
    let t = tokens_for_theme(theme);
    container::Style {
        text_color: Some(t.text),
        background: Some(Background::Color(t.bg_panel)),
        border: Border {
            color: t.border,
            width: 1.0,
            radius: t.radius.into(),
        },
        ..container::Style::default()
    }
}

/// The Board's task drawer: a panel surface that sits above the columns.
pub fn task_drawer(theme: &Theme) -> container::Style {
    let t = tokens_for_theme(theme);
    container::Style {
        text_color: Some(t.text),
        background: Some(Background::Color(t.bg_panel)),
        border: Border {
            color: t.border,
            width: 1.0,
            radius: t.radius.into(),
        },
        ..container::Style::default()
    }
}

/// The semantic colour of a card's sub-status pill or a log-note prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PillTone {
    Neutral,
    Info,
    Success,
    Warning,
    Danger,
}

/// The full-colour text of a pill tone.
pub fn tone_color(tokens: &Tokens, tone: PillTone) -> Color {
    match tone {
        PillTone::Neutral => tokens.text_muted,
        PillTone::Info => tokens.stage_review,
        PillTone::Success => tokens.ok,
        PillTone::Warning => tokens.warning,
        PillTone::Danger => tokens.danger,
    }
}

/// A sub-status pill: full-colour text on a 15% tint of the same colour.
pub fn pill(tone: PillTone) -> impl Fn(&Theme) -> container::Style + 'static {
    move |theme| {
        let tokens = tokens_for_theme(theme);
        let color = tone_color(tokens, tone);
        container::Style {
            text_color: Some(color),
            background: Some(Background::Color(tint(color))),
            border: Border::default().rounded(tokens.radius),
            ..container::Style::default()
        }
    }
}

/// The project chip: the project's stable colour on a tint of it.
pub fn project_chip(project: &str) -> impl Fn(&Theme) -> container::Style + 'static {
    let project = project.to_string();
    move |theme| {
        let tokens = tokens_for_theme(theme);
        let color = project_color(tokens, &project);
        container::Style {
            text_color: Some(color),
            background: Some(Background::Color(tint(color))),
            border: Border::default().rounded(tokens.radius),
            ..container::Style::default()
        }
    }
}

/// A clickable scope-bar chip: the selected one is tinted and outlined in its colour, the others
/// keep their colour on the panel with a neutral border.
pub fn scope_chip(
    color: Color,
    selected: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style + 'static {
    move |theme, status| {
        let t = tokens_for_theme(theme);
        let base = button::Style {
            text_color: color,
            background: selected.then(|| Background::Color(tint(color))),
            border: Border {
                color: if selected { color } else { t.border },
                width: 1.0,
                radius: t.radius.into(),
            },
            ..button::Style::default()
        };
        match status {
            button::Status::Hovered | button::Status::Pressed => button::Style {
                background: Some(Background::Color(tint(color))),
                border: Border {
                    color,
                    ..base.border
                },
                ..base
            },
            _ => base,
        }
    }
}

/// A Board card: a button surface whose border shifts towards the muted text colour under the
/// mouse, so it reads lighter on dark and stronger on light.
pub fn board_card(theme: &Theme, status: button::Status) -> button::Style {
    let t = tokens_for_theme(theme);
    let base = button::Style {
        background: Some(Background::Color(t.bg_card)),
        text_color: t.text,
        border: Border {
            color: t.border,
            width: 1.0,
            radius: t.radius.into(),
        },
        ..button::Style::default()
    };
    match status {
        button::Status::Hovered | button::Status::Pressed => button::Style {
            border: Border {
                color: mix(t.border, t.text_muted, 0.7),
                ..base.border
            },
            ..base
        },
        _ => base,
    }
}

/// The background of a card's log block.
pub fn log_block(theme: &Theme) -> container::Style {
    let t = tokens_for_theme(theme);
    container::Style {
        text_color: Some(t.text),
        background: Some(Background::Color(t.bg_log)),
        border: Border::default().rounded(t.radius),
        ..container::Style::default()
    }
}

/// A small rounded neutral pill, like the `Real-time` badge.
pub fn badge(theme: &Theme) -> container::Style {
    let t = tokens_for_theme(theme);
    container::Style {
        text_color: Some(t.text_muted),
        background: Some(Background::Color(t.neutral_badge)),
        border: Border::default().rounded(t.radius),
        ..container::Style::default()
    }
}

/// A team's card surface.
pub fn team_card(theme: &Theme) -> container::Style {
    let t = tokens_for_theme(theme);
    container::Style {
        text_color: Some(t.text),
        background: Some(Background::Color(t.bg_card)),
        border: Border {
            color: t.border,
            width: 1.0,
            radius: t.radius.into(),
        },
        ..container::Style::default()
    }
}

/// A team's status badge: outlined in its tone, or the neutral fill for `All Inactive`.
pub fn team_badge(tone: Tone) -> impl Fn(&Theme) -> container::Style + 'static {
    move |theme| {
        let t = tokens_for_theme(theme);
        let (text_color, background, border_color) = match tone {
            Tone::Ok => (t.ok, Color::TRANSPARENT, t.ok),
            Tone::Warning => (t.warning, Color::TRANSPARENT, t.warning),
            Tone::Danger => (t.danger, Color::TRANSPARENT, t.danger),
            Tone::Muted => (t.text_muted, t.neutral_badge, t.neutral_badge),
        };
        container::Style {
            text_color: Some(text_color),
            background: Some(Background::Color(background)),
            border: Border {
                color: border_color,
                width: 1.0,
                radius: t.radius.into(),
            },
            ..container::Style::default()
        }
    }
}

/// A failed worker row: the whole row is a button with a danger fill and border.
pub fn failed_row(theme: &Theme, status: button::Status) -> button::Style {
    let t = tokens_for_theme(theme);
    let base = button::Style {
        background: Some(Background::Color(t.danger_bg)),
        text_color: t.danger,
        border: Border {
            color: t.danger_border,
            width: 1.0,
            radius: t.radius.into(),
        },
        ..button::Style::default()
    };
    match status {
        button::Status::Hovered | button::Status::Pressed => button::Style {
            background: Some(Background::Color(t.danger_bg.scale_alpha(2.0))),
            border: Border {
                color: t.danger,
                ..base.border
            },
            ..base
        },
        _ => base,
    }
}

/// The red `Failed`/`Hung` pill inside a failed worker row.
pub fn danger_pill(theme: &Theme) -> container::Style {
    let t = tokens_for_theme(theme);
    container::Style {
        text_color: Some(Color::WHITE),
        background: Some(Background::Color(t.danger)),
        border: Border::default().rounded(999.0),
        ..container::Style::default()
    }
}

/// The clickable `Historical Workers Archive` header row.
pub fn archive_row(theme: &Theme, status: button::Status) -> button::Style {
    let t = tokens_for_theme(theme);
    let base = button::Style {
        background: Some(Background::Color(Color::TRANSPARENT)),
        text_color: t.text_muted,
        border: Border::default().rounded(t.radius),
        ..button::Style::default()
    };
    match status {
        button::Status::Hovered | button::Status::Pressed => button::Style {
            background: Some(Background::Color(t.bg_panel)),
            text_color: t.text,
            ..base
        },
        _ => base,
    }
}

/// Darkens a colour by multiplying its RGB channels, keeping the alpha.
fn shade(color: Color, factor: f32) -> Color {
    Color {
        r: color.r * factor,
        g: color.g * factor,
        b: color.b * factor,
        ..color
    }
}

/// Mixes `amount` of `to` into `from`, keeping the alpha of `from`.
fn mix(from: Color, to: Color, amount: f32) -> Color {
    let amount = amount.clamp(0.0, 1.0);
    Color {
        r: from.r + (to.r - from.r) * amount,
        g: from.g + (to.g - from.g) * amount,
        b: from.b + (to.b - from.b) * amount,
        ..from
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_follow_the_resolved_theme() {
        assert_eq!(tokens_for_theme(&Theme::Light), &LIGHT);
        assert_eq!(tokens_for_theme(&Theme::Dark), &DARK);
    }

    #[test]
    fn board_stage_colours_follow_the_column() {
        assert_eq!(stage_color(&DARK, TaskColumn::Backlog), DARK.stage_backlog);
        assert_eq!(
            stage_color(&DARK, TaskColumn::InProgress),
            DARK.stage_progress
        );
        assert_eq!(stage_color(&DARK, TaskColumn::Review), DARK.stage_review);
        assert_eq!(stage_color(&DARK, TaskColumn::Done), DARK.stage_done);
    }

    #[test]
    fn a_project_keeps_its_chip_colour() {
        let first = project_color(&DARK, "toy");
        assert_eq!(first, project_color(&DARK, "toy"));
        assert!(DARK.project_chips.contains(&first));
        assert_eq!(tint(first).a, 0.15);
    }

    #[test]
    fn pill_tones_come_from_the_resolved_palette() {
        assert_eq!(tone_color(&DARK, PillTone::Warning), DARK.warning);
        assert_eq!(tone_color(&DARK, PillTone::Danger), DARK.danger);
        assert_eq!(tone_color(&LIGHT, PillTone::Info), LIGHT.stage_review);
        assert_eq!(tone_color(&LIGHT, PillTone::Success), LIGHT.ok);
        assert_eq!(tone_color(&LIGHT, PillTone::Neutral), LIGHT.text_muted);
    }

    #[test]
    fn a_hovered_card_moves_its_border_towards_the_text() {
        let active = |theme| board_card(theme, button::Status::Active).border.color;
        let hovered = |theme| board_card(theme, button::Status::Hovered).border.color;

        let dark = active(&Theme::Dark);
        let dark_hovered = hovered(&Theme::Dark);
        assert!(
            dark_hovered.r > dark.r && dark_hovered.g > dark.g && dark_hovered.b > dark.b,
            "the dark border must lighten"
        );

        let light = active(&Theme::Light);
        let light_hovered = hovered(&Theme::Light);
        assert!(
            light_hovered.r < light.r && light_hovered.g < light.g && light_hovered.b < light.b,
            "the light border must become stronger"
        );
    }
}
