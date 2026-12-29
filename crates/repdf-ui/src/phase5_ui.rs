//! Phase 5 UI panels and modals: **Annotate** tools, **True Redaction** queue,
//! **AcroForms** filler/flattener, local **Signature Vault** drawing pad, and
//! **Windows Offline OCR** triggers.

use crate::theme::{self, ThemePalette};
use eframe::egui::{
    self, Align, Align2, Color32, ColorImage, CornerRadius, Frame, Margin, Pos2, Rect, RichText,
    ScrollArea, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2,
};
use repdf_core::{
    FormFieldInfo, FormFieldKind, FormFieldUpdate, RedactionMark, SavedSignature,
    default_signature_vault_dir, delete_signature, list_signatures, rasterize_signature_strokes,
    save_signature_png,
};
use std::collections::HashMap;
use std::path::PathBuf;

/// Active drawing/markup tool inside `Annotate` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnnotTool {
    #[default]
    Highlight,
    Underline,
    Strikeout,
    StickyNote,
    Rectangle,
    Arrow,
    Ink,
}

impl AnnotTool {
    pub const ALL: [Self; 7] = [
        Self::Highlight,
        Self::Underline,
        Self::Strikeout,
        Self::StickyNote,
        Self::Rectangle,
        Self::Arrow,
        Self::Ink,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Highlight => "Highlight",
            Self::Underline => "Underline",
            Self::Strikeout => "Strikeout",
            Self::StickyNote => "Note",
            Self::Rectangle => "Rect",
            Self::Arrow => "Arrow",
            Self::Ink => "Free Draw",
        }
    }
}

/// Persistent UI state for all Phase 5 tools & modals.
pub struct Phase5UiState {
    // Annotate settings
    pub annot_tool: AnnotTool,
    pub annot_color: [u8; 3],
    pub annot_stroke_pt: f32,
    pub annot_opacity: f32,
    pub sticky_note_draft: String,

    // Redaction queue
    pub pending_redactions: Vec<RedactionMark>,
    pub redact_fill_rgb: [u8; 3],
    pub redact_label: String,
    pub redact_confirm_open: bool,

    // AcroForms modal
    pub forms_modal_open: bool,
    pub form_fields: Vec<FormFieldInfo>,
    pub form_drafts: HashMap<String, String>,
    pub forms_loading: bool,

    // Signature Vault modal
    pub sig_modal_open: bool,
    pub vault_dir: PathBuf,
    pub saved_sigs: Vec<SavedSignature>,
    pub sig_thumbs: HashMap<String, TextureHandle>,
    pub sig_strokes: Vec<Vec<(f32, f32)>>,
    pub sig_label_input: String,
    pub sig_ink_rgb: [u8; 3],
    pub sig_error: Option<String>,

    // OCR state
    pub ocr_running: bool,
}

impl Default for Phase5UiState {
    fn default() -> Self {
        let vault_dir = default_signature_vault_dir();
        let saved_sigs = list_signatures(&vault_dir);
        Self {
            annot_tool: AnnotTool::Highlight,
            annot_color: [245, 204, 66],
            annot_stroke_pt: 2.0,
            annot_opacity: 1.0,
            sticky_note_draft: "Review note".to_string(),
            pending_redactions: Vec::new(),
            redact_fill_rgb: [0, 0, 0],
            redact_label: String::new(),
            redact_confirm_open: false,
            forms_modal_open: false,
            form_fields: Vec::new(),
            form_drafts: HashMap::new(),
            forms_loading: false,
            sig_modal_open: false,
            vault_dir,
            saved_sigs,
            sig_thumbs: HashMap::new(),
            sig_strokes: Vec::new(),
            sig_label_input: "My Signature".to_string(),
            sig_ink_rgb: [24, 34, 64],
            sig_error: None,
            ocr_running: false,
        }
    }
}

impl Phase5UiState {
    pub fn refresh_signatures(&mut self) {
        self.saved_sigs = list_signatures(&self.vault_dir);
    }

    pub fn load_form_fields(&mut self, fields: Vec<FormFieldInfo>) {
        self.form_drafts.clear();
        for f in &fields {
            self.form_drafts.insert(f.name.clone(), f.value.clone());
        }
        self.form_fields = fields;
        self.forms_loading = false;
    }

    pub fn clear_document_state(&mut self) {
        self.pending_redactions.clear();
        self.form_fields.clear();
        self.form_drafts.clear();
        self.forms_loading = false;
        self.ocr_running = false;
    }
}

/// Actions emitted by Phase 5 inspector/modal UI widgets back to `RePdfApp`.
pub enum Phase5Action {
    OpenSignatureVault,
    PlaceSignature { png_bytes: Vec<u8>, name: String },
    OpenForms,
    ApplyFormValues(Vec<FormFieldUpdate>),
    FlattenForms,
    ApplyRedactions(Vec<RedactionMark>),
    RunOcrCurrentPage,
    RunOcrAllPages,
}

const ANNOT_SWATCHES: &[[u8; 3]] = &[
    [24, 24, 28],   // Black
    [214, 48, 49],  // Red
    [230, 108, 44], // Orange
    [245, 204, 66], // Yellow
    [46, 160, 67],  // Green
    [22, 160, 150], // Teal
    [36, 108, 212], // Blue
    [130, 80, 223], // Purple
    [219, 68, 138], // Pink
    [255, 255, 255],// White
];

/// Renders the `ANNOTATE` inspector controls.
pub fn render_annotate_inspector(
    ui: &mut egui::Ui,
    p: ThemePalette,
    state: &mut Phase5UiState,
) -> Option<Phase5Action> {
    let mut action = None;
    ui.label(RichText::new("ANNOTATE").small().strong().color(p.accent_primary));
    ui.add_space(4.0);

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
        for tool in AnnotTool::ALL {
            if ui
                .add(theme::mode_button(p, tool.label(), state.annot_tool == tool))
                .clicked()
            {
                state.annot_tool = tool;
                if tool == AnnotTool::Highlight && state.annot_color == [32, 32, 35] {
                    state.annot_color = [245, 204, 66];
                }
            }
        }
    });

    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
        ui.label(RichText::new("Color").small().color(p.text_muted));
        let mut srgb = state.annot_color;
        if ui.color_edit_button_srgb(&mut srgb).changed() {
            state.annot_color = srgb;
        }
        for &sw in ANNOT_SWATCHES {
            let (r, resp) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::click());
            ui.painter()
                .rect_filled(r, CornerRadius::same(2), Color32::from_rgb(sw[0], sw[1], sw[2]));
            ui.painter().rect_stroke(
                r,
                CornerRadius::same(2),
                Stroke::new(
                    if state.annot_color == sw { 1.5 } else { 1.0 },
                    if state.annot_color == sw {
                        p.accent_primary
                    } else {
                        p.border_muted
                    },
                ),
                StrokeKind::Inside,
            );
            if resp.clicked() {
                state.annot_color = sw;
            }
        }
    });

    if matches!(state.annot_tool, AnnotTool::Rectangle | AnnotTool::Arrow | AnnotTool::Ink) {
        ui.add_space(4.0);
        ui.add(
            egui::Slider::new(&mut state.annot_stroke_pt, 0.5..=24.0)
                .text("Width")
                .suffix(" pt"),
        );
    }
    if state.annot_tool == AnnotTool::Ink {
        ui.add_space(2.0);
        ui.add(
            egui::Slider::new(&mut state.annot_opacity, 0.10..=1.0)
                .text("Opacity")
                .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
        );
    }
    if state.annot_tool == AnnotTool::StickyNote {
        ui.add_space(4.0);
        ui.label(RichText::new("Note text").small().color(p.text_muted));
        ui.add(
            egui::TextEdit::multiline(&mut state.sticky_note_draft)
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        );
    }

    ui.add_space(6.0);
    let hint = match state.annot_tool {
        AnnotTool::StickyNote => "Click anywhere on a page to drop a sticky note.",
        AnnotTool::Ink => "Click and drag freehand directly on any page.",
        AnnotTool::Arrow => "Click and drag from start point to arrowhead.",
        _ => "Click and drag across text or page region to apply markup.",
    };
    ui.label(RichText::new(hint).small().color(p.text_muted));

    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if ui.add(theme::secondary_button(p, "Signatures…")).clicked() {
            action = Some(Phase5Action::OpenSignatureVault);
        }
        if ui.add(theme::secondary_button(p, "Forms…")).clicked() {
            action = Some(Phase5Action::OpenForms);
        }
    });
    action
}

/// Renders the `REDACT` inspector controls and pending marks queue.
pub fn render_redact_inspector(
    ui: &mut egui::Ui,
    p: ThemePalette,
    state: &mut Phase5UiState,
) -> Option<Phase5Action> {
    let mut action = None;
    ui.label(RichText::new("SECURITY REDACTION").small().strong().color(p.accent_primary));
    ui.add_space(4.0);
    ui.label(
        RichText::new(
            "Drag rectangles across sensitive content. Applying permanently purges underlying glyphs, paths, annotations, and image pixels from the PDF stream.",
        )
        .small()
        .color(p.text_ink),
    );
    ui.add_space(6.0);

    ui.horizontal(|ui| {
        ui.label(RichText::new("Fill").small().color(p.text_muted));
        ui.color_edit_button_srgb(&mut state.redact_fill_rgb);
        if ui.small_button("Black").clicked() {
            state.redact_fill_rgb = [0, 0, 0];
        }
        if ui.small_button("White").clicked() {
            state.redact_fill_rgb = [255, 255, 255];
        }
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Label").small().color(p.text_muted));
        ui.add(
            egui::TextEdit::singleline(&mut state.redact_label)
                .hint_text("Optional (e.g. REDACTED)")
                .desired_width(140.0),
        );
    });

    ui.add_space(8.0);
    ui.label(
        RichText::new(format!("PENDING MARKS ({})", state.pending_redactions.len()))
            .small()
            .strong()
            .color(p.text_muted),
    );

    let mut remove_idx = None;
    for (idx, m) in state.pending_redactions.iter().enumerate() {
        let r = m.rect_pt;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "P{} · {:.0}×{:.0} pt",
                    m.page_index + 1,
                    r.width(),
                    r.height()
                ))
                .small()
                .color(p.text_ink),
            );
            if ui.small_button("×").on_hover_text("Remove mark").clicked() {
                remove_idx = Some(idx);
            }
        });
    }
    if let Some(i) = remove_idx {
        state.pending_redactions.remove(i);
    }

    ui.add_space(8.0);
    let has_marks = !state.pending_redactions.is_empty();
    ui.horizontal(|ui| {
        if ui
            .add_enabled(has_marks, theme::primary_button("Apply Redactions"))
            .on_hover_text("Permanently purge marked content from the PDF stream")
            .clicked()
        {
            state.redact_confirm_open = true;
        }
        if ui.add_enabled(has_marks, theme::secondary_button(p, "Clear")).clicked() {
            state.pending_redactions.clear();
        }
    });

    if state.redact_confirm_open {
        let mut cancel = false;
        let mut confirm = false;
        egui::Window::new("Confirm Permanent Redaction")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(theme::card_frame(p, Margin::same(18)))
            .show(ui.ctx(), |ui| {
                ui.set_width(340.0);
                ui.label(
                    RichText::new(format!(
                        "Permanently purge underlying text, vectors, annotations, and image pixels under {} marked region(s)?",
                        state.pending_redactions.len()
                    ))
                    .color(p.text_ink),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Once saved and overwritten, removed content cannot be recovered.")
                        .small()
                        .color(p.accent_primary),
                );
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(theme::primary_button("Apply Permanently")).clicked() {
                            confirm = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
            });
        if confirm {
            state.redact_confirm_open = false;
            let marks = std::mem::take(&mut state.pending_redactions);
            action = Some(Phase5Action::ApplyRedactions(marks));
        } else if cancel {
            state.redact_confirm_open = false;
        }
    }

    action
}

/// Renders compact OCR action buttons inside the inspector (`Text` / `Document` sections).
pub fn render_ocr_controls(
    ui: &mut egui::Ui,
    p: ThemePalette,
    state: &Phase5UiState,
) -> Option<Phase5Action> {
    let mut action = None;
    ui.label(RichText::new("WINDOWS OFFLINE OCR").small().strong().color(p.text_muted));
    ui.add_space(3.0);
    if state.ocr_running {
        ui.label(RichText::new("Running Windows.Media.Ocr…").small().color(p.accent_primary));
    } else {
        ui.horizontal(|ui| {
            if ui
                .add(theme::secondary_button(p, "OCR Page"))
                .on_hover_text("Make scanned current page searchable via native Windows.Media.Ocr")
                .clicked()
            {
                action = Some(Phase5Action::RunOcrCurrentPage);
            }
            if ui
                .add(theme::secondary_button(p, "OCR All"))
                .on_hover_text("Run native offline OCR across all pages")
                .clicked()
            {
                action = Some(Phase5Action::RunOcrAllPages);
            }
        });
    }
    action
}

/// Renders the **AcroForms** filler & flattener modal.
pub fn render_forms_modal(
    ctx: &egui::Context,
    p: ThemePalette,
    state: &mut Phase5UiState,
) -> Option<Phase5Action> {
    if !state.forms_modal_open {
        return None;
    }
    let mut open = state.forms_modal_open;
    let mut action = None;

    egui::Window::new("Interactive Forms (AcroForm)")
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .default_size([480.0, 380.0])
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .frame(theme::card_frame(p, Margin::same(16)))
        .show(ctx, |ui| {
            if state.forms_loading {
                ui.label(RichText::new("Inspecting AcroForm fields…").color(p.accent_primary));
                return;
            }
            if state.form_fields.is_empty() {
                ui.label(
                    RichText::new("No interactive AcroForm fields were detected in this PDF.")
                        .color(p.text_muted),
                );
                return;
            }

            ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                for field in &state.form_fields {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("{} (P{})", field.name, field.page_index + 1))
                                .small()
                                .strong()
                                .color(p.text_ink),
                        );
                        theme::status_pill(ui, field.kind.label(), p.text_muted);
                    });
                    let entry = state
                        .form_drafts
                        .entry(field.name.clone())
                        .or_insert_with(|| field.value.clone());
                    ui.add_enabled_ui(!field.read_only, |ui| match field.kind {
                        FormFieldKind::Checkbox | FormFieldKind::Radio => {
                            let mut checked = !entry.is_empty() && !entry.eq_ignore_ascii_case("off");
                            let label = if checked { "Checked" } else { "Unchecked" };
                            if ui.checkbox(&mut checked, label).changed() {
                                *entry = if checked { "Yes" } else { "Off" }.to_string();
                            }
                        }
                        FormFieldKind::ComboBox | FormFieldKind::ListBox if !field.options.is_empty() => {
                            egui::ComboBox::from_id_salt(("form_opt", &field.name))
                                .selected_text(entry.as_str())
                                .show_ui(ui, |ui| {
                                    for opt in &field.options {
                                        ui.selectable_value(entry, opt.clone(), opt);
                                    }
                                });
                        }
                        _ => {
                            ui.add(
                                egui::TextEdit::singleline(entry)
                                    .desired_width(f32::INFINITY),
                            );
                        }
                    });
                    ui.add_space(6.0);
                }
            });

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui
                    .add(theme::secondary_button(p, "Flatten Form"))
                    .on_hover_text("Convert interactive fields into static page graphics & text")
                    .clicked()
                {
                    action = Some(Phase5Action::FlattenForms);
                }
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(theme::primary_button("Apply Values")).clicked() {
                        let updates: Vec<FormFieldUpdate> = state
                            .form_drafts
                            .iter()
                            .map(|(k, v)| FormFieldUpdate {
                                name: k.clone(),
                                value: v.clone(),
                            })
                            .collect();
                        action = Some(Phase5Action::ApplyFormValues(updates));
                    }
                });
            });
        });

    state.forms_modal_open = open;
    action
}

/// Renders the local **Signature Vault** modal (`%APPDATA%\RE-PDF\signatures`).
pub fn render_signature_vault_modal(
    ctx: &egui::Context,
    p: ThemePalette,
    state: &mut Phase5UiState,
) -> Option<Phase5Action> {
    if !state.sig_modal_open {
        return None;
    }
    let mut open = state.sig_modal_open;
    let mut close_after_place = false;
    let mut action = None;

    egui::Window::new("Signature Vault")
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .default_size([520.0, 440.0])
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .frame(theme::card_frame(p, Margin::same(16)))
        .show(ctx, |ui| {
            ui.label(
                RichText::new("DRAW SIGNATURE (transparent PNG saved locally)")
                    .small()
                    .strong()
                    .color(p.text_muted),
            );
            ui.add_space(4.0);

            let pad_size = Vec2::new(ui.available_width().max(260.0), 120.0);
            let (pad_rect, pad_resp) = ui.allocate_exact_size(pad_size, Sense::drag());
            ui.painter().rect_filled(pad_rect, CornerRadius::same(4), theme::SURFACE_CANVAS);
            ui.painter().rect_stroke(
                pad_rect,
                CornerRadius::same(4),
                Stroke::new(1.0, p.border_muted),
                StrokeKind::Inside,
            );

            if pad_resp.drag_started() {
                state.sig_strokes.push(Vec::new());
            }
            if pad_resp.dragged()
                && let Some(pos) = pad_resp.interact_pointer_pos()
                && pad_rect.contains(pos)
                && let Some(stroke) = state.sig_strokes.last_mut()
            {
                let nx = ((pos.x - pad_rect.left()) / pad_rect.width()).clamp(0.0, 1.0);
                let ny = ((pos.y - pad_rect.top()) / pad_rect.height()).clamp(0.0, 1.0);
                stroke.push((nx, ny));
            }
            let ink_col = Color32::from_rgb(
                state.sig_ink_rgb[0],
                state.sig_ink_rgb[1],
                state.sig_ink_rgb[2],
            );
            for stroke in &state.sig_strokes {
                for pair in stroke.windows(2) {
                    let a = Pos2::new(
                        pad_rect.left() + pair[0].0 * pad_rect.width(),
                        pad_rect.top() + pair[0].1 * pad_rect.height(),
                    );
                    let b = Pos2::new(
                        pad_rect.left() + pair[1].0 * pad_rect.width(),
                        pad_rect.top() + pair[1].1 * pad_rect.height(),
                    );
                    ui.painter().line_segment([a, b], Stroke::new(2.2, ink_col));
                }
            }

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut state.sig_label_input)
                        .hint_text("Signature name")
                        .desired_width(160.0),
                );
                ui.color_edit_button_srgb(&mut state.sig_ink_rgb);
                if ui.small_button("Clear").clicked() {
                    state.sig_strokes.clear();
                    state.sig_error = None;
                }
                if ui.add(theme::primary_button("Save")).clicked() {
                    let rgba = [
                        state.sig_ink_rgb[0],
                        state.sig_ink_rgb[1],
                        state.sig_ink_rgb[2],
                        255,
                    ];
                    match rasterize_signature_strokes(&state.sig_strokes, 480, 160, rgba, 2.5)
                        .and_then(|png| save_signature_png(&state.vault_dir, &state.sig_label_input, &png))
                    {
                        Ok(_) => {
                            state.sig_strokes.clear();
                            state.sig_error = None;
                            state.refresh_signatures();
                        }
                        Err(err) => state.sig_error = Some(err.to_string()),
                    }
                }
                if ui.add(theme::secondary_button(p, "Import PNG…")).clicked()
                    && let Some(path) = rfd::FileDialog::new()
                        .set_title("Import Transparent Signature PNG")
                        .add_filter("PNG Images", &["png"])
                        .pick_file()
                {
                    match std::fs::read(&path).and_then(|b| {
                        let name = path
                            .file_stem()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "Imported".to_string());
                        save_signature_png(&state.vault_dir, &name, &b)
                            .map_err(|e| std::io::Error::other(e.to_string()))
                    }) {
                        Ok(_) => {
                            state.sig_error = None;
                            state.refresh_signatures();
                        }
                        Err(err) => state.sig_error = Some(err.to_string()),
                    }
                }
            });

            if let Some(ref err) = state.sig_error {
                ui.label(RichText::new(err).small().color(p.accent_primary));
            }

            ui.add_space(10.0);
            ui.separator();
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!("SAVED SIGNATURES ({})", state.saved_sigs.len()))
                    .small()
                    .strong()
                    .color(p.text_muted),
            );
            ui.add_space(4.0);

            let mut delete_target = None;
            ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                for sig in &state.saved_sigs {
                    let tex_opt = state.sig_thumbs.entry(sig.id.clone()).or_insert_with(|| {
                        let bytes = std::fs::read(&sig.path).unwrap_or_default();
                        let ci = image::load_from_memory(&bytes)
                            .map(|img| {
                                let rgba = img.to_rgba8();
                                ColorImage::from_rgba_unmultiplied(
                                    [rgba.width() as usize, rgba.height() as usize],
                                    rgba.as_raw(),
                                )
                            })
                            .unwrap_or_else(|_| ColorImage::new([4, 4], vec![Color32::TRANSPARENT; 16]));
                        ctx.load_texture(format!("sig_{}", sig.id), ci, TextureOptions::LINEAR)
                    });
                    Frame::new()
                        .fill(p.bg_chrome)
                        .stroke(Stroke::new(1.0, p.border_muted))
                        .corner_radius(CornerRadius::same(theme::RADIUS_CONTROL))
                        .inner_margin(Margin::symmetric(8, 5))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let (thumb_r, _) =
                                    ui.allocate_exact_size(Vec2::new(110.0, 34.0), Sense::hover());
                                ui.painter().rect_filled(thumb_r, CornerRadius::same(2), theme::SURFACE_CANVAS);
                                ui.painter().image(
                                    tex_opt.id(),
                                    thumb_r.shrink(2.0),
                                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                    Color32::WHITE,
                                );
                                ui.label(RichText::new(&sig.label).small().color(p.text_ink));
                                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                    if ui.small_button("×").on_hover_text("Delete signature").clicked() {
                                        delete_target = Some(sig.clone());
                                    }
                                    if ui.add(theme::primary_button("Place")).clicked()
                                        && let Ok(bytes) = std::fs::read(&sig.path)
                                    {
                                        action = Some(Phase5Action::PlaceSignature {
                                            png_bytes: bytes,
                                            name: format!("{}.png", sig.label),
                                        });
                                        close_after_place = true;
                                    }
                                });
                            });
                        });
                }
                if state.saved_sigs.is_empty() {
                    ui.label(
                        RichText::new(format!("No signatures saved yet in {}", state.vault_dir.display()))
                            .small()
                            .color(p.text_muted),
                    );
                }
            });

            if let Some(sig) = delete_target {
                let _ = delete_signature(&sig);
                state.sig_thumbs.remove(&sig.id);
                state.refresh_signatures();
            }
        });

    state.sig_modal_open = open && !close_after_place;
    action
}

/// Converts a normalized PDF rect into screen space for live overlay drawing.
pub fn draw_pending_redactions(
    painter: &egui::Painter,
    p: ThemePalette,
    marks: &[RedactionMark],
    visible_page_rects: &HashMap<usize, repdf_core::ScreenRect>,
    doc: &repdf_core::DocumentSummary,
) {
    for m in marks {
        let (Some(&srect), Some(page)) = (visible_page_rects.get(&m.page_index), doc.pages.get(m.page_index)) else {
            continue;
        };
        let xform = repdf_core::PageCoordinateTransform::new(page.crop_box, page.rotation_degrees, srect);
        let sr = xform.pdf_rect_to_screen(m.rect_pt);
        let r = Rect::from_min_max(Pos2::new(sr.min_x, sr.min_y), Pos2::new(sr.max_x, sr.max_y));
        painter.rect_filled(
            r,
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(193, 95, 60, 72),
        );
        painter.rect_stroke(
            r,
            CornerRadius::ZERO,
            Stroke::new(1.5, p.accent_primary),
            StrokeKind::Inside,
        );
        painter.line_segment([r.left_top(), r.right_bottom()], Stroke::new(1.0, p.accent_primary));
        painter.line_segment([r.right_top(), r.left_bottom()], Stroke::new(1.0, p.accent_primary));
    }
}
