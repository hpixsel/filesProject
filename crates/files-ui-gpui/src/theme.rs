//! One accent hue drives every panel colour (CLAUDE.md: "kolor przewodni").

use files_app::settings::Settings;
use gpui_kit::component::Size;
use gpui_kit::component::*;
use gpui_kit::*;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Quick picks in the colour picker, as hues in degrees (saturation 0.85).
pub const PRESETS: [f32; 5] = [217., 262., 152., 25., 330.];

/// The file table's size for normal, compact, very compact. The base font
/// size (settings `fonts`) scales text and rem paddings; the table's own
/// sizes keep cell text and padding matched to the row (`Size::Size` drops
/// both).
const TABLE: [Size; 3] = [Size::Medium, Size::Small, Size::XSmall];

static ROWS: AtomicUsize = AtomicUsize::new(0);

/// File table size for the density last applied.
pub fn table_size() -> Size {
    TABLE[ROWS.load(Ordering::Relaxed)]
}

/// The accent the settings ask for. "Wallpaper" is the Windows accent colour,
/// read now (shortcut: read on start and on click, not when the wallpaper
/// changes; listen for WM_SETTINGCHANGE if that matters).
pub fn accent(s: &Settings) -> Hsla {
    let preset = hsla(PRESETS[0] / 360., 0.85, 0.6, 1.);
    match s.accent {
        Some((h, sat)) => hsla(h / 360., sat, 0.6, 1.),
        None => files_win::shell::accent_colour()
            .map(|c| rgb(c).into())
            .unwrap_or(preset),
    }
}

/// WCAG contrast ratio of two opaque colours.
fn contrast(a: Hsla, b: Hsla) -> f32 {
    let lum = |c: Hsla| {
        let c = c.to_rgb();
        let f = |v: f32| {
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b)
    };
    let (x, y) = (lum(a), lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// Applies the mode, the density, and a palette derived from the accent's
/// hue and saturation. Only the window background is translucent, so the
/// blurred backdrop shows through without alphas stacking up.
pub fn apply(s: &Settings, cx: &mut App) {
    let mode = if s.dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, None, cx); // resets the colours set below
    files_win::shell::set_menu_dark(s.dark);
    let accent = accent(s);
    // Presets have saturation 0.85, so for them the values below stay as tuned.
    let (h, k, dark) = (accent.h, accent.s / 0.85, s.dark);
    let theme = Theme::global_mut(cx);
    let c = |sat: f32, l: f32, a: f32| hsla(h, (sat * k).min(1.), l, a);
    let l = |d: f32, li: f32| if dark { d } else { li };
    let t = &mut theme.colors;

    // Light needs a nearly opaque window: over a dark wallpaper's blur a
    // thinner one turns mid-gray and text drops under 4.5:1.
    t.background = c(0.14, l(0.07, 0.97), l(0.55, 0.88));
    t.foreground = c(0.10, l(0.94, 0.13), 1.);
    t.muted = c(0.12, l(0.15, 0.93), 1.);
    t.muted_foreground = c(0.08, l(0.64, 0.33), 1.);
    t.secondary = c(0.12, l(0.17, 0.93), 0.9);
    t.border = c(0.14, l(0.21, 0.87), 1.);
    t.input = c(0.14, l(0.24, 0.84), 1.);
    t.popover = c(0.14, l(0.11, 0.99), 0.98);

    // Light: darkened until icons in the accent reach 3:1 on the background
    // (about L 0.86 once the acrylic blends in),
    // since bright hues (yellow, lime) need far more than blue.
    let mut primary = c(0.85, l(0.62, 0.52), 1.);
    while !dark && primary.l > 0.2 && contrast(primary, hsla(0., 0., 0.86, 1.)) < 3. {
        primary.l -= 0.02;
    }
    t.primary = primary;
    t.primary_hover = c(0.85, l(0.68, 0.47), 1.);
    t.primary_active = c(0.85, l(0.56, 0.42), 1.);
    t.primary_foreground = c(0.2, l(0.08, 0.99), 1.);
    t.button_primary = t.primary;
    t.button_primary_hover = t.primary_hover;
    t.button_primary_active = t.primary_active;
    t.button_primary_foreground = t.primary_foreground;
    t.ring = primary;
    t.accent = c(0.7, 0.6, l(0.16, 0.12));
    t.accent_foreground = t.foreground;
    t.selection = c(0.85, 0.6, 0.35);
    t.drag_border = primary;

    t.title_bar = c(0., 0., 0.);
    t.tab_bar = c(0., 0., 0.);
    t.tab = c(0., 0., 0.);
    t.tab_active = c(0.7, 0.6, l(0.16, 0.12));
    t.tab_foreground = t.muted_foreground;
    t.tab_active_foreground = t.foreground;
    t.title_bar_border = c(0., 0., 0.);
    t.table = c(0., 0., 0.);
    t.table_head = c(0.14, 0.5, 0.06);
    t.table_head_foreground = t.muted_foreground;
    t.table_even = c(0.14, 0.5, 0.03);
    t.table_hover = c(0.7, 0.6, l(0.10, 0.08));
    t.table_active = c(0.8, 0.6, l(0.24, 0.18));
    t.table_active_border = primary;
    t.list_active = t.table_active;
    t.list_active_border = primary;
    t.list_hover = t.table_hover;

    // Components read tokens derived from the colours, not the colours.
    theme.tokens = ThemeTokens::from(theme.colors);
    theme.radius = px(8.);
    theme.radius_lg = px(12.);
    theme.shadow = true;
    theme.font_family = "Segoe UI Variable Text".into();
    theme.font_size = px(s.fonts[s.density]);
    ROWS.store(s.density, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::contrast;
    use gpui_kit::hsla;

    #[test]
    fn contrast_ratio() {
        let (black, white) = (hsla(0., 0., 0., 1.), hsla(0., 0., 1., 1.));
        assert!((contrast(black, white) - 21.).abs() < 0.1);
        assert!((contrast(white, white) - 1.).abs() < 0.01);
        // Lime at the old light-mode lightness was under 3:1 on near-white.
        assert!(contrast(hsla(74. / 360., 0.72, 0.52, 1.), hsla(0., 0., 0.94, 1.)) < 3.);
    }
}
