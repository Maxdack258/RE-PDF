//! Inline on-canvas text editor overlay and right-inspector **Text & Font**
//! controls for **RE PDF** (Phase 4).

use crate::theme::{self, ThemePalette};
use eframe::egui::{
    self, Color32, CornerRadius, Frame, Key, Margin, Pos2, Rect, RichText, ScrollArea, Stroke,
    StrokeKind, Vec2,
};
use repdf_core::{
    PageCoordinateTransform, PdfRectPt, Point2D, TextAlign, TextBlock, TextStyle,
};

const QUICK_SWATCHES: &[[u8; 4]] = &[
    [0, 0, 0, 255],
    [42, 40, 37, 255],
    [109, 106, 99, 255],
    [193, 95, 60, 255],
    [28, 72, 134, 255],
    [39, 104, 72, 255],
];

const BUILTIN_FAMILY_DEFAULTS: &[&str] = &[
    "Arial",
    "Calibri",
    "Consolas",
    "Courier New",
    "Georgia",
    "Helvetica",
    "Segoe UI",
    "Times New Roman",
];

/// An active inline text editing session floating directly over a PDF page.
#[derive(Debug, Clone)]
pub struct ActiveTextEdit {
    pub page_index: usize,
    /// Original clustered `PdfPageObject` indices (empty when placing a brand-new box).
    pub member_indices: Vec<usize>,
    pub is_new_box: bool,
    pub block_bounds_pt: PdfRectPt,
    pub baseline_origin_pt: Point2D,
    pub line_height_pt: f32,
    pub rotation_deg: f32,
    pub raw_font_name: String,
    pub has_subset_font: bool,
    pub orig_font_family: String,
    pub orig_bold: bool,
    pub orig_italic: bool,
    pub text: String,
    pub style: TextStyle,
    pub focus_requested: bool,
}

impl ActiveTextEdit {
    pub fn from_block(page_index: usize, block: &TextBlock) -> Self {
        Self {
            page_index,
            member_indices: block.member_object_indices.clone(),
            is_new_box: false,
            block_bounds_pt: block.bounds_pt,
            baseline_origin_pt: block.baseline_origin_pt,
            line_height_pt: block.line_height_pt,
            rotation_deg: block.rotation_deg,
            raw_font_name: block.raw_font_name.clone(),
            has_subset_font: block.has_subset_font,
            orig_font_family: block.style.font_family.clone(),
            orig_bold: block.style.bold,
            orig_italic: block.style.italic,
            text: block.text.clone(),
            style: block.style.clone(),
            focus_requested: true,
        }
    }

    pub fn new_box(page_index: usize, origin_pt: Point2D, default_style: TextStyle) -> Self {
        let size = default_style.font_size_pt.max(6.0);
        let bounds = PdfRectPt::new(
            origin_pt.x,
            origin_pt.y - size * 0.3,
            origin_pt.x + 180.0,
            origin_pt.y + size * 1.15,
        );
        Self {
            page_index,
            member_indices: Vec::new(),
            is_new_box: true,
            block_bounds_pt: bounds,
            baseline_origin_pt: origin_pt,
            line_height_pt: size * 1.25,
            rotation_deg: 0.0,
            raw_font_name: default_style.font_family.clone(),
            has_subset_font: false,
            orig_font_family: default_style.font_family.clone(),
            orig_bold: default_style.bold,
            orig_italic: default_style.italic,
            text: String::new(),
            style: default_style,
            focus_requested: true,
        }
    }

    pub fn preserves_original_font(&self) -> bool {
        !self.is_new_box
            && self
                .style
                .font_family
                .eq_ignore_ascii_case(&self.orig_font_family)
            && self.style.bold == self.orig_bold
            && self.style.italic == self.orig_italic
    }
}

/// Persistent UI state for the Phase 4 inline text editor & font picker.
pub struct TextEditorState {
    pub system_families: Vec<String>,
    pub fonts_requested: bool,
    pub font_filter: String,
    pub last_fallback_note: Option<String>,
    pub default_new_style: TextStyle,
    pub active_edit: Option<ActiveTextEdit>,
}

impl Default for TextEditorState {
    fn default() -> Self {
        Self {
            system_families: Vec::new(),
            fonts_requested: false,
            font_filter: String::new(),
            last_fallback_note: None,
            default_new_style: TextStyle::default(),
            active_edit: None,
        }
    }
}

/// Actions emitted by text editing UI widgets back to `RePdfApp`.
pub enum TextEditAction {
    Commit(ActiveTextEdit),
    Cancel,
    ApplyStyleToBlock {
        page_index: usize,
        block: TextBlock,
        style: TextStyle,
    },
}

/// Paints and handles the inline floating `TextEdit` directly over the PDF page.
///
/// The temporary editor backdrop disappears cleanly upon commit so zero opaque
/// white cover-up boxes are ever written into the PDF content stream.
pub fn render_inline_text_editor(
    ui: &mut egui::Ui,
    p: ThemePalette,
    state: &mut TextEditorState,
    page_index: usize,
    xform: &PageCoordinateTransform,
) -> Option<TextEditAction> {
    let Some(edit) = state.active_edit.as_mut() else {
        return None;
    };
    if edit.page_index != page_index {
        return None;
    }

    let sr = xform.pdf_rect_to_screen(edit.block_bounds_pt);
    let min_w = (sr.max_x - sr.min_x).max(if edit.is_new_box { 160.0 } else { 64.0 });
    let line_count = edit.text.lines().count().max(1) as f32;
    let font_px = (edit.style.font_size_pt * xform.scale()).clamp(8.0, 96.0);
    let min_h = (sr.max_y - sr.min_y).max(line_count * font_px * 1.2 + 4.0).max(20.0);

    let editor_rect = Rect::from_min_size(Pos2::new(sr.min_x - 2.0, sr.min_y - 2.0), Vec2::new(min_w + 14.0, min_h + 4.0));
    let mut result = None;

    // Temporary translucent paper backdrop during typing only (never saved to PDF).
    let painter = ui.painter();
    painter.rect_filled(
        editor_rect,
        CornerRadius::same(2),
        Color32::from_rgba_unmultiplied(255, 255, 255, 238),
    );
    painter.rect_stroke(
        editor_rect,
        CornerRadius::same(2),
        Stroke::new(1.5, p.accent_primary),
        StrokeKind::Outside,
    );

    let text_color = Color32::from_rgba_unmultiplied(
        edit.style.color_rgba[0],
        edit.style.color_rgba[1],
        edit.style.color_rgba[2],
        edit.style.color_rgba[3].max(180),
    );

    let mut commit_clicked = false;
    let mut cancel_clicked = false;

    let desired_rows = edit.text.lines().count().max(1);
    ui.scope_builder(egui::UiBuilder::new().max_rect(editor_rect.shrink(2.0)), |ui| {
        let resp = ui.add(
            egui::TextEdit::multiline(&mut edit.text)
                .id(egui::Id::unique("inline_pdf_text_editor"))
                .frame(egui::Frame::NONE)
                .font(egui::FontId::proportional(font_px))
                .text_color(text_color)
                .desired_width(f32::INFINITY)
                .desired_rows(desired_rows),
        );
        if edit.focus_requested {
            resp.request_focus();
            edit.focus_requested = false;
        }
        let (esc, ctrl_enter) = ui.input(|i| {
            let ctrl = i.modifiers.ctrl || i.modifiers.command;
            (i.key_pressed(Key::Escape), ctrl && i.key_pressed(Key::Enter))
        });
        if esc {
            cancel_clicked = true;
        } else if ctrl_enter {
            commit_clicked = true;
        }
    });

    // Floating mini action bar positioned neatly beneath the block.
    // Rendered in a Foreground Area with explicit pointer cursors so the
    // multiline TextEdit's I-beam never bleeds over Apply / Cancel.
    let bar_pos = Pos2::new(editor_rect.left(), editor_rect.bottom() + 6.0);
    let mut bar_hovered = false;
    egui::Area::new(egui::Id::unique("inline_pdf_text_action_bar"))
        .fixed_pos(bar_pos)
        .order(egui::Order::Foreground)
        .show(ui.ctx(), |ui| {
            let bar_resp = Frame::new()
                .fill(p.surface_elevated)
                .stroke(Stroke::new(1.0, p.border_muted))
                .corner_radius(CornerRadius::same(theme::RADIUS_CONTROL))
                .inner_margin(Margin::symmetric(6, 3))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let apply_resp = ui
                            .add(theme::primary_button("Apply"))
                            .on_hover_text("Commit text edit (Ctrl+Enter)")
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if apply_resp.clicked() {
                            commit_clicked = true;
                        }
                        let cancel_resp = ui
                            .add(theme::secondary_button(p, "Cancel"))
                            .on_hover_text("Discard edit (Esc)")
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if cancel_resp.clicked() {
                            cancel_clicked = true;
                        }
                        if apply_resp.hovered() || cancel_resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if edit.has_subset_font {
                            theme::status_pill(ui, "Subset", theme::STATUS_WARN);
                        }
                    });
                })
                .response;
            if bar_resp.hovered() {
                bar_hovered = true;
            }
        });
    if bar_hovered && ui.input(|i| i.pointer.hover_pos().is_some()) {
        // Ensure hovering action bar padding uses standard pointer rather than I-beam.
        if ui.ctx().output(|o| o.cursor_icon == egui::CursorIcon::Text) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Default);
        }
    }

    if cancel_clicked {
        state.active_edit = None;
        result = Some(TextEditAction::Cancel);
    } else if commit_clicked {
        if let Some(finished) = state.active_edit.take() {
            if finished.is_new_box && finished.text.trim().is_empty() {
                result = Some(TextEditAction::Cancel);
            } else {
                result = Some(TextEditAction::Commit(finished));
            }
        }
    }

    result
}

/// Renders right-inspector controls for font family, size, color, bold/italic,
/// alignment, and subset/fallback status.
pub fn render_text_inspector_section(
    ui: &mut egui::Ui,
    p: ThemePalette,
    state: &mut TextEditorState,
    selected_block: Option<(usize, TextBlock)>,
) -> Option<TextEditAction> {
    let mut action = None;

    ui.label(RichText::new("TEXT & FONT").small().strong().color(p.accent_primary));
    ui.add_space(4.0);

    // Edit the active inline draft style if open; else edit selected block style; else default new-box style.
    let (target_label, subset_info, style_snapshot) = if let Some(edit) = state.active_edit.as_ref() {
        (
            if edit.is_new_box {
                "New Text Box (editing)"
            } else {
                "Editing Block Inline"
            },
            Some((edit.raw_font_name.clone(), edit.has_subset_font)),
            edit.style.clone(),
        )
    } else if let Some((_, ref block)) = selected_block {
        (
            "Selected Text Block",
            Some((block.raw_font_name.clone(), block.has_subset_font)),
            block.style.clone(),
        )
    } else {
        ("Default New Text Style", None, state.default_new_style.clone())
    };

    ui.label(RichText::new(target_label).small().color(p.text_muted));
    if let Some((raw_name, is_subset)) = subset_info {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(format!("PDF Font: {raw_name}")).small().color(p.text_ink));
            if is_subset {
                theme::status_pill(ui, "Subset", theme::STATUS_WARN);
            }
        });
        if is_subset {
            ui.label(
                RichText::new("Missing glyphs automatically substitute a matched Windows system font.")
                    .small()
                    .color(p.text_muted),
            );
        }
    }
    ui.add_space(6.0);

    let mut style = style_snapshot.clone();
    let mut changed = false;

    // Font family selector with search filter
    ui.label(RichText::new("Font Family").small().color(p.text_muted));
    egui::ComboBox::from_id_salt("text_font_family_combo")
        .selected_text(&style.font_family)
        .width(ui.available_width().max(160.0))
        .show_ui(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut state.font_filter)
                    .hint_text("Filter fonts…")
                    .desired_width(f32::INFINITY),
            );
            ui.separator();
            let filter_lower = state.font_filter.trim().to_ascii_lowercase();
            ScrollArea::vertical()
                .max_height(220.0)
                .show(ui, |ui| {
                    let source: Vec<&str> = if state.system_families.is_empty() {
                        BUILTIN_FAMILY_DEFAULTS.to_vec()
                    } else {
                        state.system_families.iter().map(String::as_str).collect()
                    };
                    for fam in source {
                        if !filter_lower.is_empty()
                            && !fam.to_ascii_lowercase().contains(&filter_lower)
                        {
                            continue;
                        }
                        let selected = style.font_family.eq_ignore_ascii_case(fam);
                        if ui.selectable_label(selected, fam).clicked() {
                            style.font_family = fam.to_string();
                            changed = true;
                            ui.close();
                        }
                    }
                });
        });

    ui.add_space(6.0);

    // Font size & Bold/Italic row
    ui.horizontal(|ui| {
        ui.label(RichText::new("Size").small().color(p.text_muted));
        if ui
            .add(
                egui::DragValue::new(&mut style.font_size_pt)
                    .speed(0.5)
                    .range(4.0..=144.0)
                    .suffix(" pt"),
            )
            .changed()
        {
            changed = true;
        }
        ui.add_space(6.0);
        if ui
            .add(theme::mode_button(p, "B", style.bold))
            .on_hover_text("Bold")
            .clicked()
        {
            style.bold = !style.bold;
            changed = true;
        }
        if ui
            .add(theme::mode_button(p, "I", style.italic))
            .on_hover_text("Italic")
            .clicked()
        {
            style.italic = !style.italic;
            changed = true;
        }
    });

    ui.add_space(6.0);

    // Alignment row
    ui.horizontal(|ui| {
        ui.label(RichText::new("Align").small().color(p.text_muted));
        for align in [TextAlign::Left, TextAlign::Center, TextAlign::Right] {
            if ui
                .add(theme::mode_button(p, align.label(), style.align == align))
                .clicked()
            {
                style.align = align;
                changed = true;
            }
        }
    });

    ui.add_space(6.0);

    // Color picker + swatches
    ui.horizontal(|ui| {
        ui.label(RichText::new("Color").small().color(p.text_muted));
        let mut srgba = Color32::from_rgba_unmultiplied(
            style.color_rgba[0],
            style.color_rgba[1],
            style.color_rgba[2],
            style.color_rgba[3],
        );
        if ui.color_edit_button_srgba(&mut srgba).changed() {
            style.color_rgba = [srgba.r(), srgba.g(), srgba.b(), srgba.a()];
            changed = true;
        }
        for &swatch in QUICK_SWATCHES {
            let col = Color32::from_rgba_unmultiplied(swatch[0], swatch[1], swatch[2], swatch[3]);
            let (rect, resp) = ui.allocate_exact_size(Vec2::splat(16.0), egui::Sense::click());
            ui.painter().rect_filled(rect, CornerRadius::same(2), col);
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(2),
                Stroke::new(
                    if style.color_rgba == swatch { 1.5 } else { 1.0 },
                    if style.color_rgba == swatch {
                        p.accent_primary
                    } else {
                        p.border_muted
                    },
                ),
                StrokeKind::Inside,
            );
            if resp.clicked() {
                style.color_rgba = swatch;
                changed = true;
            }
        }
    });

    if changed {
        if let Some(edit) = state.active_edit.as_mut() {
            edit.style = style.clone();
            edit.line_height_pt = style.font_size_pt * 1.25;
        } else if let Some((page_index, block)) = selected_block.clone() {
            action = Some(TextEditAction::ApplyStyleToBlock {
                page_index,
                block,
                style: style.clone(),
            });
        } else {
            state.default_new_style = style.clone();
        }
    }

    if let Some(ref edit) = state.active_edit {
        ui.add_space(6.0);
        if ui.add(theme::primary_button("Apply Text Changes")).clicked() {
            let finished = edit.clone();
            state.active_edit = None;
            action = Some(TextEditAction::Commit(finished));
        }
    } else if let Some((page_idx, block)) = selected_block {
        ui.add_space(6.0);
        if ui.add(theme::primary_button("Edit Text Inline")).clicked() {
            state.active_edit = Some(ActiveTextEdit::from_block(page_idx, &block));
        }
    } else {
        ui.add_space(6.0);
        ui.label(
            RichText::new("Double-click any text block to edit in place, or click a blank area in Text mode to add a new text box.")
                .small()
                .color(p.text_muted),
        );
    }

    if let Some(ref note) = state.last_fallback_note {
        ui.add_space(8.0);
        Frame::new()
            .fill(p.bg_desk)
            .stroke(Stroke::new(1.0, p.border_muted))
            .corner_radius(CornerRadius::same(theme::RADIUS_CONTROL))
            .inner_margin(Margin::same(6))
            .show(ui, |ui| {
                ui.label(RichText::new(note).small().color(p.text_muted));
            });
    }

    action
}
