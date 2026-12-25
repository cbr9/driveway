use iced::theme::Palette;
use iced::widget::{button, container, progress_bar, rule, text_input};
use iced::{border, Background, Border, Color, Shadow, Theme, Vector};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy)]
pub struct PaletteTokens {
    pub bg_canvas: Color,
    pub bg_sidebar: Color,
    pub bg_card: Color,
    pub bg_elevated: Color,
    pub bg_hover: Color,
    pub bg_input: Color,
    pub border: Color,
    pub border_strong: Color,
    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub accent: Color,
    pub accent_hover: Color,
    pub accent_soft: Color,
    pub success: Color,
    pub success_soft: Color,
    pub info: Color,
    pub info_soft: Color,
    pub warning: Color,
    pub warning_soft: Color,
    pub danger: Color,
    pub danger_soft: Color,
    pub neutral_soft: Color,
    pub purple: Color,
}

const fn rgb(hex: u32) -> Color {
    Color::from_rgb(
        ((hex >> 16) & 0xFF) as f32 / 255.0,
        ((hex >> 8) & 0xFF) as f32 / 255.0,
        (hex & 0xFF) as f32 / 255.0,
    )
}

const fn rgba(hex: u32, alpha: f32) -> Color {
    Color::from_rgba(
        ((hex >> 16) & 0xFF) as f32 / 255.0,
        ((hex >> 8) & 0xFF) as f32 / 255.0,
        (hex & 0xFF) as f32 / 255.0,
        alpha,
    )
}

impl PaletteTokens {
    pub const fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::dark(),
            ThemeMode::Light => Self::light(),
        }
    }

    pub const fn dark() -> Self {
        Self {
            bg_canvas: rgb(0x0F1117),
            bg_sidebar: rgb(0x141821),
            bg_card: rgb(0x1A1F2B),
            bg_elevated: rgb(0x202635),
            bg_hover: rgb(0x222938),
            bg_input: rgb(0x121620),
            border: rgb(0x283042),
            border_strong: rgb(0x364158),
            text_primary: rgb(0xF1F5F9),
            text_secondary: rgb(0x94A3B8),
            text_muted: rgb(0x64748B),
            accent: rgb(0x4F8CFF),
            accent_hover: rgb(0x6BA0FF),
            accent_soft: rgba(0x4F8CFF, 0.16),
            success: rgb(0x34D399),
            success_soft: rgba(0x34D399, 0.14),
            info: rgb(0x38BDF8),
            info_soft: rgba(0x38BDF8, 0.14),
            warning: rgb(0xFBBF24),
            warning_soft: rgba(0xFBBF24, 0.14),
            danger: rgb(0xF87171),
            danger_soft: rgba(0xF87171, 0.15),
            neutral_soft: rgba(0x94A3B8, 0.14),
            purple: rgb(0xA78BFA),
        }
    }

    pub const fn light() -> Self {
        Self {
            bg_canvas: rgb(0xF4F6FA),
            bg_sidebar: rgb(0xECEFF5),
            bg_card: rgb(0xFFFFFF),
            bg_elevated: rgb(0xF8FAFC),
            bg_hover: rgb(0xE6EBF4),
            bg_input: rgb(0xF8FAFC),
            border: rgb(0xDCE2EE),
            border_strong: rgb(0xC5CEE0),
            text_primary: rgb(0x0F172A),
            text_secondary: rgb(0x475569),
            text_muted: rgb(0x94A3B8),
            accent: rgb(0x2563EB),
            accent_hover: rgb(0x1D4ED8),
            accent_soft: rgba(0x2563EB, 0.12),
            success: rgb(0x059669),
            success_soft: rgba(0x059669, 0.12),
            info: rgb(0x0284C7),
            info_soft: rgba(0x0284C7, 0.12),
            warning: rgb(0xD97706),
            warning_soft: rgba(0xD97706, 0.12),
            danger: rgb(0xDC2626),
            danger_soft: rgba(0xDC2626, 0.11),
            neutral_soft: rgba(0x64748B, 0.12),
            purple: rgb(0x7C3AED),
        }
    }
}

pub fn build_iced_theme(mode: ThemeMode) -> Theme {
    let t = PaletteTokens::for_mode(mode);
    let name = match mode {
        ThemeMode::Dark => "drivevfs Midnight Slate",
        ThemeMode::Light => "drivevfs Clean Alabaster",
    };
    Theme::custom(
        name.to_string(),
        Palette {
            background: t.bg_canvas,
            text: t.text_primary,
            primary: t.accent,
            success: t.success,
            danger: t.danger,
        },
    )
}

// --- Container Styles ---

pub fn canvas_style(t: PaletteTokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(t.bg_canvas)),
        text_color: Some(t.text_primary),
        ..Default::default()
    }
}

pub fn sidebar_style(t: PaletteTokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(t.bg_sidebar)),
        text_color: Some(t.text_primary),
        ..Default::default()
    }
}

pub fn card_style(t: PaletteTokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(t.bg_card)),
        text_color: Some(t.text_primary),
        border: Border {
            color: t.border,
            width: 1.0,
            radius: border::rounded(12).radius,
        },
        shadow: Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.10),
            offset: Vector::new(0.0, 2.0),
            blur_radius: 8.0,
        },
    }
}

pub fn row_item_style(t: PaletteTokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(t.bg_elevated)),
        text_color: Some(t.text_primary),
        border: Border {
            color: t.border,
            width: 1.0,
            radius: border::rounded(8).radius,
        },
        ..Default::default()
    }
}

pub fn metric_card_style(t: PaletteTokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(t.bg_card)),
        text_color: Some(t.text_primary),
        border: Border {
            color: t.border,
            width: 1.0,
            radius: border::rounded(10).radius,
        },
        ..Default::default()
    }
}

pub fn conflict_card_style(t: PaletteTokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(t.bg_card)),
        text_color: Some(t.text_primary),
        border: Border {
            color: t.danger,
            width: 1.5,
            radius: border::rounded(12).radius,
        },
        shadow: Shadow {
            color: Color::from_rgba(0.97, 0.44, 0.44, 0.08),
            offset: Vector::new(0.0, 2.0),
            blur_radius: 10.0,
        },
    }
}

pub fn brand_badge_style(t: PaletteTokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(t.accent)),
        text_color: Some(Color::WHITE),
        border: border::rounded(10),
        ..Default::default()
    }
}

pub fn pill_style(bg: Color, fg: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(bg)),
        text_color: Some(fg),
        border: border::rounded(999),
        ..Default::default()
    }
}

pub fn banner_style(
    bg: Color,
    border_color: Color,
    fg: Color,
) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(bg)),
        text_color: Some(fg),
        border: Border {
            color: border_color,
            width: 1.0,
            radius: border::rounded(8).radius,
        },
        ..Default::default()
    }
}

// --- Button Styles ---

pub fn nav_button_style(
    t: PaletteTokens,
    active: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let (bg, fg) = if active {
            (Some(Background::Color(t.accent_soft)), t.accent)
        } else {
            match status {
                button::Status::Hovered => (Some(Background::Color(t.bg_hover)), t.text_primary),
                button::Status::Pressed => (Some(Background::Color(t.bg_elevated)), t.text_primary),
                _ => (None, t.text_secondary),
            }
        };
        button::Style {
            background: bg,
            text_color: fg,
            border: border::rounded(8),
            ..Default::default()
        }
    }
}

pub fn primary_button_style(t: PaletteTokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered => t.accent_hover,
            button::Status::Pressed => t.accent,
            button::Status::Disabled => t.border_strong,
            button::Status::Active => t.accent,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: Color::WHITE,
            border: border::rounded(8),
            ..Default::default()
        }
    }
}

pub fn secondary_button_style(t: PaletteTokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered => t.bg_hover,
            button::Status::Pressed => t.bg_elevated,
            _ => t.bg_card,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: t.text_primary,
            border: Border {
                color: t.border_strong,
                width: 1.0,
                radius: border::rounded(8).radius,
            },
            ..Default::default()
        }
    }
}

pub fn ghost_button_style(t: PaletteTokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let (bg, fg) = match status {
            button::Status::Hovered => (Some(Background::Color(t.bg_hover)), t.text_primary),
            button::Status::Pressed => (Some(Background::Color(t.bg_elevated)), t.text_primary),
            _ => (None, t.text_secondary),
        };
        button::Style {
            background: bg,
            text_color: fg,
            border: border::rounded(8),
            ..Default::default()
        }
    }
}

pub fn danger_button_style(t: PaletteTokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let (bg, fg) = match status {
            button::Status::Hovered => (t.danger, Color::WHITE),
            button::Status::Pressed => (t.danger, Color::WHITE),
            _ => (t.danger_soft, t.danger),
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: fg,
            border: Border {
                color: t.danger,
                width: 1.0,
                radius: border::rounded(8).radius,
            },
            ..Default::default()
        }
    }
}

pub fn success_button_style(t: PaletteTokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let (bg, fg) = match status {
            button::Status::Hovered => (t.success, Color::WHITE),
            button::Status::Pressed => (t.success, Color::WHITE),
            _ => (t.success_soft, t.success),
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: fg,
            border: Border {
                color: t.success,
                width: 1.0,
                radius: border::rounded(8).radius,
            },
            ..Default::default()
        }
    }
}

pub fn pin_button_style(
    t: PaletteTokens,
    pinned: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let (bg, fg, border_color) = if pinned {
            match status {
                button::Status::Hovered => (t.warning_soft, t.warning, t.warning),
                _ => (t.success_soft, t.success, t.success),
            }
        } else {
            match status {
                button::Status::Hovered => (t.accent_soft, t.accent, t.accent),
                _ => (t.bg_card, t.text_secondary, t.border_strong),
            }
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: fg,
            border: Border {
                color: border_color,
                width: 1.0,
                radius: border::rounded(999).radius,
            },
            ..Default::default()
        }
    }
}

pub fn filter_chip_style(
    t: PaletteTokens,
    active: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let (bg, fg, border_color) = if active {
            (t.accent_soft, t.accent, t.accent)
        } else {
            match status {
                button::Status::Hovered => (t.bg_hover, t.text_primary, t.border_strong),
                _ => (t.bg_input, t.text_secondary, t.border),
            }
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: fg,
            border: Border {
                color: border_color,
                width: 1.0,
                radius: border::rounded(999).radius,
            },
            ..Default::default()
        }
    }
}

pub fn breadcrumb_button_style(
    t: PaletteTokens,
    is_current: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let fg = if is_current {
            t.text_primary
        } else if matches!(status, button::Status::Hovered) {
            t.accent
        } else {
            t.text_secondary
        };
        let bg = if matches!(status, button::Status::Hovered) && !is_current {
            Some(Background::Color(t.bg_hover))
        } else {
            None
        };
        button::Style {
            background: bg,
            text_color: fg,
            border: border::rounded(6),
            ..Default::default()
        }
    }
}

pub fn row_link_button_style(t: PaletteTokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let fg = if matches!(status, button::Status::Hovered) {
            t.accent
        } else {
            t.text_primary
        };
        button::Style {
            background: None,
            text_color: fg,
            border: border::rounded(4),
            ..Default::default()
        }
    }
}

// --- Input, Progress Bar, Rule Styles ---

pub fn input_style(
    t: PaletteTokens,
) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    move |_, status| {
        let border_color = match status {
            text_input::Status::Focused => t.accent,
            text_input::Status::Hovered => t.border_strong,
            _ => t.border,
        };
        text_input::Style {
            background: Background::Color(t.bg_input),
            border: Border {
                color: border_color,
                width: 1.0,
                radius: border::rounded(8).radius,
            },
            icon: t.text_muted,
            placeholder: t.text_muted,
            value: t.text_primary,
            selection: t.accent_soft,
        }
    }
}

pub fn progress_style(
    t: PaletteTokens,
    fill_color: Color,
) -> impl Fn(&Theme) -> progress_bar::Style {
    move |_| progress_bar::Style {
        background: Background::Color(t.bg_input),
        bar: Background::Color(fill_color),
        border: border::rounded(999),
    }
}

pub fn divider_style(t: PaletteTokens) -> impl Fn(&Theme) -> rule::Style {
    move |_| rule::Style {
        color: t.border,
        width: 1,
        radius: 0.0.into(),
        fill_mode: rule::FillMode::Full,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_dark_and_light_themes() {
        let dark = PaletteTokens::for_mode(ThemeMode::Dark);
        let light = PaletteTokens::for_mode(ThemeMode::Light);
        assert_ne!(dark.bg_canvas, light.bg_canvas);
        assert_ne!(dark.bg_card, light.bg_card);

        let t_dark = build_iced_theme(ThemeMode::Dark);
        let t_light = build_iced_theme(ThemeMode::Light);
        assert_eq!(t_dark.palette().background, dark.bg_canvas);
        assert_eq!(t_light.palette().background, light.bg_canvas);
        assert_eq!(t_dark.palette().primary, dark.accent);
        assert_eq!(t_light.palette().primary, light.accent);
    }
}
