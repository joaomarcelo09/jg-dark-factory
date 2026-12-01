//! Design tokens and the custom styles of the top bar.
//!
//! The colours come from the Lab redesign spec (section 3) and have a dark and a light variant.
//! Fonts are the iced system defaults: no font is bundled.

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_follow_the_resolved_theme() {
        assert_eq!(tokens_for_theme(&Theme::Light), &LIGHT);
        assert_eq!(tokens_for_theme(&Theme::Dark), &DARK);
    }
}
