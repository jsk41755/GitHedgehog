use gpui_kit::{App, Hsla, rgb, rgba};

/// GitHedgehog Signature Design Tokens (Light & Dark themes),
/// derived from the mascot's Midnight Navy (`#13223D`), Cobalt (`#1D6FE8`),
/// Sky Quill (`#38BDF8`), and Cheek Blush (`#EC4899`) palette.
#[derive(Debug, Clone, Copy)]
pub struct HedgehogPalette {
    pub is_dark: bool,
    pub bg_base: Hsla,
    pub bg_sidebar: Hsla,
    pub bg_toolbar: Hsla,
    pub bg_panel: Hsla,
    pub bg_surface: Hsla,
    pub bg_elevated: Hsla,
    pub bg_hover: Hsla,
    pub bg_selected: Hsla,
    pub border: Hsla,
    pub border_subtle: Hsla,
    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub accent_blue: Hsla,
    pub accent_coral: Hsla,
    pub accent_amber: Hsla,
    pub accent_teal: Hsla,
    pub accent_green: Hsla,
    pub accent_red: Hsla,
    pub accent_purple: Hsla,
    pub diff_add_bg: Hsla,
    pub diff_del_bg: Hsla,
    pub conflict_ours_bg: Hsla,
    pub conflict_theirs_bg: Hsla,
}

impl HedgehogPalette {
    /// GitHedgehog Midnight Dark Theme
    pub fn dark() -> Self {
        Self {
            is_dark: true,
            bg_base: rgb(0x0F1724).into(),
            bg_sidebar: rgb(0x131E30).into(),
            bg_toolbar: rgb(0x162338).into(),
            bg_panel: rgb(0x152033).into(),
            bg_surface: rgb(0x1B2940).into(),
            bg_elevated: rgb(0x233450).into(),
            bg_hover: rgb(0x21334F).into(),
            bg_selected: rgba(0x38BDF826).into(),
            border: rgb(0x263854).into(),
            border_subtle: rgb(0x1C2A42).into(),
            text_primary: rgb(0xF1F5F9).into(),
            text_secondary: rgb(0xCBD5E1).into(),
            text_muted: rgb(0x8296B3).into(),
            accent_blue: rgb(0x3B82F6).into(),
            accent_coral: rgb(0xFB923C).into(),
            accent_amber: rgb(0xFBBF24).into(),
            accent_teal: rgb(0x38BDF8).into(),
            accent_green: rgb(0x34D399).into(),
            accent_red: rgb(0xF87171).into(),
            accent_purple: rgb(0xA78BFA).into(),
            diff_add_bg: rgba(0x34D39922).into(),
            diff_del_bg: rgba(0xF8717122).into(),
            conflict_ours_bg: rgba(0x3B82F622).into(),
            conflict_theirs_bg: rgba(0xFBBF2422).into(),
        }
    }

    /// GitHedgehog Crisp Light Theme
    pub fn light() -> Self {
        Self {
            is_dark: false,
            bg_base: rgb(0xFFFFFF).into(),
            bg_sidebar: rgb(0xF6F8FC).into(),
            bg_toolbar: rgb(0xF9FBFE).into(),
            bg_panel: rgb(0xFAFBFD).into(),
            bg_surface: rgb(0xF1F5FA).into(),
            bg_elevated: rgb(0xE6ECF5).into(),
            bg_hover: rgb(0xE8F0FE).into(),
            bg_selected: rgba(0x1D6FE820).into(),
            border: rgb(0xDCE3EE).into(),
            border_subtle: rgb(0xEBF0F7).into(),
            text_primary: rgb(0x13223D).into(),
            text_secondary: rgb(0x3B4D6B).into(),
            text_muted: rgb(0x64748B).into(),
            accent_blue: rgb(0x1D6FE8).into(),
            accent_coral: rgb(0xF97316).into(),
            accent_amber: rgb(0xEAB308).into(),
            accent_teal: rgb(0x0EA5E9).into(),
            accent_green: rgb(0x10B981).into(),
            accent_red: rgb(0xEF4444).into(),
            accent_purple: rgb(0x7C3AED).into(),
            diff_add_bg: rgba(0x10B9811A).into(),
            diff_del_bg: rgba(0xEF444418).into(),
            conflict_ours_bg: rgba(0x1D6FE818).into(),
            conflict_theirs_bg: rgba(0xEAB3081C).into(),
        }
    }
}

/// Crisp GitHedgehog branch graph lane colors.
pub fn lane_color(idx: usize) -> Hsla {
    const COLORS: [u32; 8] = [
        0x1D6FE8, // Hedgehog Cobalt (main)
        0x10B981, // Emerald Green
        0xF97316, // Sunset Orange
        0x8B5CF6, // Vivid Violet
        0x0EA5E9, // Sky Quill Blue
        0xEC4899, // Cheek Blush Pink
        0xEAB308, // Golden Amber
        0xEF4444, // Vermilion Red
    ];
    rgb(COLORS[idx % COLORS.len()]).into()
}

/// Configures global `gpui-component` tooltip/popover surfaces and borders so
/// hover tooltips maintain sharp contrast in both Crisp Light and Midnight Dark modes.
pub fn apply_tooltip_theme_colors(is_dark: bool, cx: &mut App) {
    let (popover_bg, popover_fg, border_color): (Hsla, Hsla, Hsla) = if is_dark {
        (
            rgb(0x223656).into(), // Elevated cool slate distinct from #0F1724 / #152033 panels
            rgb(0xF8FAFC).into(), // Crisp snow-white tooltip text
            rgb(0x5273A6).into(), // Visible slate-blue rim for dark tooltips & inputs
        )
    } else {
        (
            rgb(0x13223D).into(), // High-contrast inverted Midnight Navy over light surfaces
            rgb(0xF8FAFC).into(), // Crisp snow-white tooltip text
            rgb(0xB8C7DC).into(), // Clean border for inputs and subtle tooltip framing
        )
    };

    let theme = gpui_kit::component::theme::Theme::global_mut(cx);
    theme.colors.popover = popover_bg;
    theme.tokens.popover = popover_bg.into();
    theme.colors.popover_foreground = popover_fg;
    theme.colors.border = border_color;
}

pub fn format_relative_time_localized(ts: i64, lang: crate::i18n::AppLanguage) -> String {
    let now = chrono::Utc::now().timestamp();
    let diff = (now - ts).max(0);
    match lang {
        crate::i18n::AppLanguage::En => {
            if diff < 60 {
                format!("{diff}s ago")
            } else if diff < 3600 {
                format!("{}m ago", diff / 60)
            } else if diff < 86_400 {
                format!("{}h ago", diff / 3600)
            } else if diff < 86_400 * 30 {
                format!("{}d ago", diff / 86_400)
            } else if diff < 86_400 * 365 {
                format!("{}mo ago", diff / (86_400 * 30))
            } else {
                format!("{}y ago", diff / (86_400 * 365))
            }
        }
        crate::i18n::AppLanguage::Ko => {
            if diff < 60 {
                "방금 전".to_string()
            } else if diff < 3600 {
                format!("{}분 전", diff / 60)
            } else if diff < 86_400 {
                format!("{}시간 전", diff / 3600)
            } else if diff < 86_400 * 30 {
                format!("{}일 전", diff / 86_400)
            } else if diff < 86_400 * 365 {
                format!("{}개월 전", diff / (86_400 * 30))
            } else {
                format!("{}년 전", diff / (86_400 * 365))
            }
        }
    }
}
