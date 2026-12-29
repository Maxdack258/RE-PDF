//! Design-system color tokens, dark/light theme palettes, crisp vector icons,
//! and `egui` styling helpers for **RE PDF**.
//!
//! Launches in the soft dark-grey palette by default (`ThemeMode::Dark`) while
//! keeping the original warm-editorial light tokens (`ThemeMode::Light`) ready
//! for instant toggling.

use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Frame, Margin, Pos2, Rect, Response, Sense,
    Stroke, StrokeKind, TextStyle, Vec2, Visuals,
};
use std::collections::BTreeMap;

/// Active UI theme mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    /// Soft warm slate-grey dark mode (default).
    #[default]
    Dark,
    /// Original warm-editorial light palette.
    Light,
}

impl ThemeMode {
    pub fn toggled(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }

    pub fn palette(self) -> ThemePalette {
        match self {
            Self::Dark => DARK_PALETTE,
            Self::Light => LIGHT_PALETTE,
        }
    }
}

/// Complete color palette backing all UI surfaces.
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub accent_primary: Color32,
    pub bg_desk: Color32,
    pub bg_chrome: Color32,
    pub surface_elevated: Color32,
    pub surface_paper: Color32,
    pub border_muted: Color32,
    pub text_ink: Color32,
    pub text_muted: Color32,
    shadow_rgba: [u8; 4],
}

impl ThemePalette {
    pub fn shadow_color(self) -> Color32 {
        let [r, g, b, a] = self.shadow_rgba;
        Color32::from_rgba_unmultiplied(r, g, b, a)
    }
}

/// Shared terracotta accent (`#C15F3C`).
pub const ACCENT_PRIMARY: Color32 = Color32::from_rgb(193, 95, 60);

/// Always-crisp paper white backdrop for PDF pages (`#FFFFFF`).
pub const SURFACE_CANVAS: Color32 = Color32::from_rgb(255, 255, 255);

/// Warm-editorial light palette tokens (original specification).
pub const LIGHT_PALETTE: ThemePalette = ThemePalette {
    accent_primary: ACCENT_PRIMARY,
    bg_desk: Color32::from_rgb(244, 243, 238),         // #F4F3EE
    bg_chrome: Color32::from_rgb(244, 243, 238),       // #F4F3EE
    surface_elevated: SURFACE_CANVAS,                  // #FFFFFF
    surface_paper: SURFACE_CANVAS,                     // #FFFFFF
    border_muted: Color32::from_rgb(177, 173, 161),    // #B1ADA1
    text_ink: Color32::from_rgb(42, 40, 37),           // #2A2825
    text_muted: Color32::from_rgb(109, 106, 99),       // warm muted ink
    shadow_rgba: [42, 40, 37, 26],
};

/// Soft muted dark-grey palette tokens (default dark mode).
pub const DARK_PALETTE: ThemePalette = ThemePalette {
    accent_primary: ACCENT_PRIMARY,
    bg_desk: Color32::from_rgb(43, 44, 46),            // #2B2C2E
    bg_chrome: Color32::from_rgb(53, 54, 57),          // #353639
    surface_elevated: Color32::from_rgb(64, 65, 69),   // #404145
    surface_paper: SURFACE_CANVAS,                     // #FFFFFF (paper stays crisp white)
    border_muted: Color32::from_rgb(82, 84, 90),       // #52545A
    text_ink: Color32::from_rgb(233, 231, 226),        // #E9E7E2
    text_muted: Color32::from_rgb(168, 167, 163),      // #A8A7A3
    shadow_rgba: [0, 0, 0, 72],
};

/// Standard corner radius for compact controls.
pub const RADIUS_CONTROL: u8 = 3;

/// Standard corner radius for cards, popovers, and modal dialogs.
pub const RADIUS_PANEL: u8 = 5;

/// Converts a `Color32` directly into gamma-space `[f32; 4]` for `App::clear_color`.
pub fn to_clear_color(color: Color32) -> [f32; 4] {
    [
        color.r() as f32 / 255.0,
        color.g() as f32 / 255.0,
        color.b() as f32 / 255.0,
        1.0,
    ]
}

/// Applies the selected `ThemeMode` design system to `ctx`.
pub fn apply_theme(ctx: &egui::Context, mode: ThemeMode) {
    let p = mode.palette();
    let mut style = (*ctx.global_style()).clone();

    let mut text_styles = BTreeMap::new();
    text_styles.insert(TextStyle::Small, FontId::new(11.0, FontFamily::Proportional));
    text_styles.insert(TextStyle::Body, FontId::new(13.0, FontFamily::Proportional));
    text_styles.insert(
        TextStyle::Button,
        FontId::new(12.5, FontFamily::Proportional),
    );
    text_styles.insert(
        TextStyle::Heading,
        FontId::new(18.0, FontFamily::Proportional),
    );
    text_styles.insert(
        TextStyle::Monospace,
        FontId::new(12.0, FontFamily::Monospace),
    );
    style.text_styles = text_styles;

    style.spacing.item_spacing = egui::vec2(6.0, 6.0);
    style.spacing.button_padding = egui::vec2(9.0, 4.5);
    style.spacing.menu_margin = Margin::same(6);
    style.spacing.window_margin = Margin::same(16);
    style.spacing.interact_size = egui::vec2(26.0, 26.0);
    style.spacing.scroll.bar_width = 7.0;
    style.spacing.scroll.floating = false;
    style.spacing.scroll.bar_inner_margin = 2.0;
    style.spacing.scroll.bar_outer_margin = 2.0;
    style.spacing.scroll.foreground_color = false;
    style.spacing.scroll.handle_min_length = 28.0;

    let mut visuals = match mode {
        ThemeMode::Dark => Visuals::dark(),
        ThemeMode::Light => Visuals::light(),
    };
    visuals.panel_fill = p.bg_chrome;
    visuals.window_fill = p.surface_elevated;
    visuals.faint_bg_color = p.bg_chrome;
    visuals.extreme_bg_color = p.bg_desk;

    visuals.override_text_color = Some(p.text_ink);
    visuals.weak_text_alpha = 0.72;
    visuals.weak_text_color = Some(p.text_muted);
    visuals.hyperlink_color = p.accent_primary;
    visuals.selection.bg_fill = p.accent_primary;
    visuals.selection.stroke = Stroke::new(1.0, SURFACE_CANVAS);

    visuals.window_stroke = Stroke::new(1.0, p.border_muted);
    visuals.window_corner_radius = CornerRadius::same(RADIUS_PANEL);
    visuals.menu_corner_radius = CornerRadius::same(RADIUS_PANEL);
    visuals.window_shadow = egui::Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: p.shadow_color(),
    };
    visuals.popup_shadow = egui::Shadow {
        offset: [0, 3],
        blur: 10,
        spread: 0,
        color: p.shadow_color(),
    };

    visuals.widgets.noninteractive.bg_fill = p.bg_chrome;
    visuals.widgets.noninteractive.weak_bg_fill = p.bg_chrome;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border_muted);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text_ink);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    visuals.widgets.inactive.bg_fill = p.surface_elevated;
    visuals.widgets.inactive.weak_bg_fill = p.bg_chrome;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border_muted);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text_ink);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    visuals.widgets.hovered.bg_fill = p.surface_elevated;
    visuals.widgets.hovered.weak_bg_fill = p.surface_elevated;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, p.accent_primary);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, p.text_ink);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(RADIUS_CONTROL);
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = p.accent_primary;
    visuals.widgets.active.weak_bg_fill = p.accent_primary;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, p.accent_primary);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, SURFACE_CANVAS);
    visuals.widgets.active.corner_radius = CornerRadius::same(RADIUS_CONTROL);
    visuals.widgets.active.expansion = 0.0;

    visuals.widgets.open.bg_fill = p.surface_elevated;
    visuals.widgets.open.weak_bg_fill = p.surface_elevated;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, p.accent_primary);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0, p.text_ink);
    visuals.widgets.open.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    visuals.text_cursor.stroke = Stroke::new(1.5, p.accent_primary);
    visuals.handle_shape = egui::style::HandleShape::Rect { aspect_ratio: 0.7 };
    visuals.resize_corner_size = 6.0;

    style.visuals = visuals;
    ctx.set_global_style(style);
}

/// Frame used for top, left, right, and bottom chrome panels.
pub fn chrome_panel_frame(p: ThemePalette, inner_margin: Margin) -> Frame {
    Frame::new().fill(p.bg_chrome).inner_margin(inner_margin)
}

/// Frame used for elevated cards, empty states, and modals.
pub fn card_frame(p: ThemePalette, inner_margin: Margin) -> Frame {
    Frame::new()
        .fill(p.surface_elevated)
        .stroke(Stroke::new(1.0, p.border_muted))
        .corner_radius(CornerRadius::same(RADIUS_PANEL))
        .inner_margin(inner_margin)
}

/// Primary accent CTA button (`#C15F3C` fill, `#FFFFFF` label).
pub fn primary_button(text: impl Into<egui::WidgetText>) -> egui::Button<'static> {
    let text = text.into();
    egui::Button::new(text.color(SURFACE_CANVAS))
        .fill(ACCENT_PRIMARY)
        .stroke(Stroke::new(1.0, ACCENT_PRIMARY))
        .corner_radius(CornerRadius::same(RADIUS_CONTROL))
}

/// Subtle outlined secondary button tuned for the active palette.
pub fn secondary_button(p: ThemePalette, label: &str) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(label).color(p.text_ink))
        .fill(p.surface_elevated)
        .stroke(Stroke::new(1.0, p.border_muted))
        .corner_radius(CornerRadius::same(RADIUS_CONTROL))
}

/// Mode tab / pill button highlighted in `#C15F3C` when active.
pub fn mode_button(p: ThemePalette, label: &str, active: bool) -> egui::Button<'static> {
    if active {
        egui::Button::new(egui::RichText::new(label).color(SURFACE_CANVAS).strong())
            .fill(p.accent_primary)
            .stroke(Stroke::new(1.0, p.accent_primary))
            .corner_radius(CornerRadius::same(RADIUS_CONTROL))
    } else {
        egui::Button::new(egui::RichText::new(label).color(p.text_ink))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(RADIUS_CONTROL))
    }
}

/// Minimal custom-painted vector sidebar toggle button (no OS emoji glyphs).
pub fn panel_toggle_button(
    ui: &mut egui::Ui,
    p: ThemePalette,
    is_left_sidebar: bool,
    is_open: bool,
    tooltip: &str,
) -> Response {
    let size = Vec2::new(28.0, 24.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let hovered = response.hovered();

    let bg = if hovered {
        p.surface_elevated
    } else if is_open {
        Color32::from_rgba_unmultiplied(193, 95, 60, 32)
    } else {
        Color32::TRANSPARENT
    };
    let border = if hovered {
        p.accent_primary
    } else if is_open {
        p.accent_primary.gamma_multiply(0.65)
    } else {
        p.border_muted
    };
    let icon_color = if is_open || hovered {
        p.accent_primary
    } else {
        p.text_ink
    };

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), bg);
    painter.rect_stroke(
        rect,
        CornerRadius::same(RADIUS_CONTROL),
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );

    let icon = Rect::from_center_size(rect.center(), Vec2::new(14.0, 11.0));
    painter.rect_stroke(
        icon,
        CornerRadius::same(2),
        Stroke::new(1.25, icon_color),
        StrokeKind::Inside,
    );
    let split_x = if is_left_sidebar {
        icon.left() + 4.8
    } else {
        icon.right() - 4.8
    };
    if is_open {
        let strip = if is_left_sidebar {
            Rect::from_min_max(
                icon.min + Vec2::splat(1.2),
                Pos2::new(split_x, icon.bottom() - 1.2),
            )
        } else {
            Rect::from_min_max(
                Pos2::new(split_x, icon.top() + 1.2),
                icon.max - Vec2::splat(1.2),
            )
        };
        painter.rect_filled(strip, CornerRadius::same(1), icon_color.gamma_multiply(0.75));
    }
    painter.line_segment(
        [
            Pos2::new(split_x, icon.top() + 0.5),
            Pos2::new(split_x, icon.bottom() - 0.5),
        ],
        Stroke::new(1.25, icon_color),
    );

    response.on_hover_text(tooltip)
}

/// Sleek vector Sun / Moon toggle button placed inside the integrated title bar.
pub fn theme_toggle_button(ui: &mut egui::Ui, mode: ThemeMode, p: ThemePalette) -> Response {
    let size = Vec2::new(34.0, 28.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let hovered = response.hovered();
    if hovered {
        ui.painter().rect_filled(
            rect,
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(193, 95, 60, 32),
        );
    }
    let fg = if hovered { p.accent_primary } else { p.text_muted };
    let c = rect.center();
    let painter = ui.painter();

    match mode {
        ThemeMode::Dark => {
            // Draw crisp Sun icon indicating "switch to light theme"
            painter.circle_stroke(c, 3.6, Stroke::new(1.25, fg));
            for i in 0..8 {
                let a = (i as f32) * std::f32::consts::FRAC_PI_4;
                let (s, co) = a.sin_cos();
                painter.line_segment(
                    [
                        Pos2::new(c.x + co * 5.6, c.y + s * 5.6),
                        Pos2::new(c.x + co * 7.2, c.y + s * 7.2),
                    ],
                    Stroke::new(1.2, fg),
                );
            }
        }
        ThemeMode::Light => {
            // Draw crisp Crescent Moon icon indicating "switch to dark theme"
            painter.circle_filled(c, 5.2, fg);
            painter.circle_filled(Pos2::new(c.x + 2.4, c.y - 1.8), 4.2, p.bg_chrome);
        }
    }

    let tip = match mode {
        ThemeMode::Dark => "Switch to light mode",
        ThemeMode::Light => "Switch to dark mode",
    };
    response.on_hover_text(tip)
}

/// Vector window caption icon used inside the custom integrated title bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionButtonKind {
    Minimize,
    Maximize,
    Restore,
    Close,
}

/// Crisp vector window control button (`—`, `□`, `⧉`, `×`) integrated into chrome.
pub fn window_caption_button(
    ui: &mut egui::Ui,
    p: ThemePalette,
    kind: CaptionButtonKind,
    tooltip: &str,
) -> Response {
    let size = Vec2::new(38.0, 28.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let hovered = response.hovered();
    let is_close = kind == CaptionButtonKind::Close;

    let (bg, fg) = if hovered && is_close {
        (p.accent_primary, SURFACE_CANVAS)
    } else if hovered {
        (p.surface_elevated, p.text_ink)
    } else {
        (Color32::TRANSPARENT, p.text_ink)
    };

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::ZERO, bg);
    let c = rect.center();
    let stroke = Stroke::new(1.2, fg);

    match kind {
        CaptionButtonKind::Minimize => {
            painter.line_segment(
                [Pos2::new(c.x - 5.0, c.y + 0.5), Pos2::new(c.x + 5.0, c.y + 0.5)],
                stroke,
            );
        }
        CaptionButtonKind::Maximize => {
            let box_rect = Rect::from_center_size(c, Vec2::splat(9.0));
            painter.rect_stroke(box_rect, CornerRadius::ZERO, stroke, StrokeKind::Inside);
        }
        CaptionButtonKind::Restore => {
            let back = Rect::from_min_size(Pos2::new(c.x - 3.0, c.y - 5.0), Vec2::splat(7.5));
            let front = Rect::from_min_size(Pos2::new(c.x - 5.0, c.y - 3.0), Vec2::splat(7.5));
            painter.line_segment([back.left_top(), back.right_top()], stroke);
            painter.line_segment([back.right_top(), back.right_bottom()], stroke);
            painter.rect_filled(front, CornerRadius::ZERO, if hovered { bg } else { p.bg_chrome });
            painter.rect_stroke(front, CornerRadius::ZERO, stroke, StrokeKind::Inside);
        }
        CaptionButtonKind::Close => {
            painter.line_segment(
                [Pos2::new(c.x - 4.5, c.y - 4.5), Pos2::new(c.x + 4.5, c.y + 4.5)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + 4.5, c.y - 4.5), Pos2::new(c.x - 4.5, c.y + 4.5)],
                stroke,
            );
        }
    }

    response.on_hover_text(tooltip)
}

/// Subtle `1px` vertical divider used between toolbar groups.
pub fn ribbon_divider(ui: &mut egui::Ui, p: ThemePalette) {
    let height = 20.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(7.0, height), egui::Sense::hover());
    let x = rect.center().x.round() + 0.5;
    ui.painter().line_segment(
        [
            egui::pos2(x, rect.top() + 2.0),
            egui::pos2(x, rect.bottom() - 2.0),
        ],
        Stroke::new(1.0, p.border_muted),
    );
}

/// Subtle drop shadow drawn behind rendered PDF pages on the desk surface.
pub fn page_shadow(p: ThemePalette) -> egui::Shadow {
    egui::Shadow {
        offset: [0, 3],
        blur: 12,
        spread: 0,
        color: p.shadow_color(),
    }
}

/// Compact custom-painted vector action icon for thumbnail/organizer quick actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MiniIconKind {
    RotateCcw,
    RotateCw,
    Delete,
}

/// Paints a crisp 20×20 vector icon button without OS emoji glyphs.
pub fn mini_icon_button(
    ui: &mut egui::Ui,
    rect: Rect,
    p: ThemePalette,
    kind: MiniIconKind,
    tooltip: &str,
) -> Response {
    let id = ui.make_persistent_id(("mini_icon", rect.min.x.to_bits(), rect.min.y.to_bits(), kind as u8));
    let response = ui.interact(rect, id, Sense::click());
    let hovered = response.hovered();
    let is_del = kind == MiniIconKind::Delete;

    let bg = if hovered && is_del {
        p.accent_primary
    } else if hovered {
        p.surface_elevated
    } else {
        Color32::from_rgba_unmultiplied(p.bg_chrome.r(), p.bg_chrome.g(), p.bg_chrome.b(), 230)
    };
    let border = if hovered {
        p.accent_primary
    } else {
        p.border_muted
    };
    let fg = if hovered && is_del {
        SURFACE_CANVAS
    } else if hovered {
        p.accent_primary
    } else {
        p.text_ink
    };

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), bg);
    painter.rect_stroke(
        rect,
        CornerRadius::same(RADIUS_CONTROL),
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );

    let c = rect.center();
    let stroke = Stroke::new(1.3, fg);
    match kind {
        MiniIconKind::RotateCcw | MiniIconKind::RotateCw => {
            let dir = if kind == MiniIconKind::RotateCw { 1.0 } else { -1.0 };
            let r = 4.6;
            let pts: Vec<Pos2> = (0..=10)
                .map(|i| {
                    let t = i as f32 / 10.0;
                    let ang = -std::f32::consts::FRAC_PI_2 + dir * t * (std::f32::consts::PI * 1.45);
                    Pos2::new(c.x + ang.cos() * r, c.y + ang.sin() * r)
                })
                .collect();
            for pair in pts.windows(2) {
                painter.line_segment([pair[0], pair[1]], stroke);
            }
            if let Some(&tip) = pts.first() {
                painter.line_segment([tip, Pos2::new(tip.x - dir * 3.0, tip.y - 1.5)], stroke);
                painter.line_segment([tip, Pos2::new(tip.x - dir * 1.0, tip.y + 3.0)], stroke);
            }
        }
        MiniIconKind::Delete => {
            painter.line_segment(
                [Pos2::new(c.x - 3.6, c.y - 3.6), Pos2::new(c.x + 3.6, c.y + 3.6)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + 3.6, c.y - 3.6), Pos2::new(c.x - 3.6, c.y + 3.6)],
                stroke,
            );
        }
    }

    response.on_hover_text(tooltip)
}

/// Compact pill badge used for privacy risk level or diff classification.
pub fn status_pill(ui: &mut egui::Ui, label: &str, color: Color32) {
    let bg = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 36);
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.75)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(label).small().strong().color(color));
        });
}

/// Returns semantic badge color matching RE PDF's warm palette.
pub fn risk_color(p: ThemePalette, level: repdf_core::PrivacyRiskLevel) -> Color32 {
    match level {
        repdf_core::PrivacyRiskLevel::Clean => Color32::from_rgb(76, 154, 108),
        repdf_core::PrivacyRiskLevel::Low => p.text_muted,
        repdf_core::PrivacyRiskLevel::Medium => Color32::from_rgb(206, 146, 58),
        repdf_core::PrivacyRiskLevel::High => p.accent_primary,
    }
}

/// Semantic color for green valid states (XML well-formedness, added diffs).
pub const STATUS_OK: Color32 = Color32::from_rgb(76, 154, 108);

/// Semantic color for amber modified states.
pub const STATUS_WARN: Color32 = Color32::from_rgb(206, 146, 58);
