//! Phase 9 UI modal: AcroForm Field Authoring & Safe Calculation Engine,
//! Enhanced OCR Pre-Processing & Interactive Verify Screen,
//! Create PDF (images/text) & Export (PNG/JPG/BMP/WebP/TXT/HTML/RTF/DOCX),
//! and Space Audit / Image Optimizer / PDF/A-2b validation.

use crate::theme::ThemePalette;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea,
    Stroke, Vec2,
};
use repdf_core::{
    AuthoredFieldMeta, FormFieldInfo, FormFieldKind, NewFormFieldSpec, OcrPreprocessOptions,
    OcrVerifyWord, OptimizeOptions, PdfACheckItem, PdfRectPt, SpaceAuditReport,
};

/// Active tab inside the Phase 9 Workbench modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase9ModalTab {
    #[default]
    AuthorForms,
    OcrVerify,
    CreateExport,
    AuditPdfA,
}

impl Phase9ModalTab {
    pub const ALL: [Self; 4] = [
        Self::AuthorForms,
        Self::OcrVerify,
        Self::CreateExport,
        Self::AuditPdfA,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::AuthorForms => "Author Forms",
            Self::OcrVerify => "OCR Verify",
            Self::CreateExport => "Create & Export",
            Self::AuditPdfA => "Audit & PDF/A",
        }
    }
}

/// Actions dispatched by Phase 9 UI controls back to `RePdfApp`.
pub enum Phase9Action {
    RefreshForms,
    AddFormField(NewFormFieldSpec),
    UpdateFormField {
        name: String,
        new_rect_pt: Option<PdfRectPt>,
        tooltip: Option<String>,
        calc_formula: Option<String>,
        options: Option<Vec<String>>,
        read_only: Option<bool>,
    },
    DeleteFormField(String),
    ClearForms,
    RecalculateForms,
    RunOcrPreview {
        page_range: String,
        preprocess: OcrPreprocessOptions,
    },
    CommitVerifiedOcr(Vec<OcrVerifyWord>),
    CreateFromImagesPick,
    CreateFromText {
        title: String,
        text: String,
    },
    ExportAs(String),
    RefreshAudit,
    ApplyOptimize(OptimizeOptions),
}

/// UI state owned by `RePdfApp` for Phase 9 features.
pub struct Phase9UiState {
    pub open: bool,
    pub active_tab: Phase9ModalTab,

    // Form authoring
    pub fields: Vec<FormFieldInfo>,
    pub field_meta: Vec<AuthoredFieldMeta>,
    pub new_name: String,
    pub new_kind: FormFieldKind,
    pub new_rect: [f32; 4],
    pub new_default: String,
    pub new_options_csv: String,
    pub new_read_only: bool,
    pub new_tooltip: String,
    pub new_formula: String,
    pub edit_selected_name: Option<String>,
    pub edit_rect: [f32; 4],
    pub edit_tooltip: String,
    pub edit_formula: String,
    pub edit_read_only: bool,

    // OCR enhanced + verify
    pub ocr_page_range: String,
    pub ocr_preprocess: OcrPreprocessOptions,
    pub ocr_binarize_enabled: bool,
    pub ocr_binarize_thresh: u8,
    pub ocr_running: bool,
    pub ocr_words: Vec<OcrVerifyWord>,
    pub ocr_detected_skews: Vec<(usize, f32)>,
    pub ocr_suspects_only: bool,

    // Create & Export
    pub create_title: String,
    pub create_text: String,

    // Space Audit & Optimizer & PDF/A
    pub audit_report: Option<SpaceAuditReport>,
    pub pdfa_checks: Vec<PdfACheckItem>,
    pub opt_opts: OptimizeOptions,
    pub opt_downsample_enabled: bool,
    pub opt_max_dim: u32,
    pub last_opt_summary: Option<(u64, u64)>,
}

impl Default for Phase9UiState {
    fn default() -> Self {
        Self {
            open: false,
            active_tab: Phase9ModalTab::AuthorForms,
            fields: Vec::new(),
            field_meta: Vec::new(),
            new_name: "field_1".to_string(),
            new_kind: FormFieldKind::Text,
            new_rect: [72.0, 700.0, 240.0, 722.0],
            new_default: String::new(),
            new_options_csv: "Option A, Option B, Option C".to_string(),
            new_read_only: false,
            new_tooltip: String::new(),
            new_formula: String::new(),
            edit_selected_name: None,
            edit_rect: [72.0, 700.0, 240.0, 722.0],
            edit_tooltip: String::new(),
            edit_formula: String::new(),
            edit_read_only: false,
            ocr_page_range: String::new(),
            ocr_preprocess: OcrPreprocessOptions::default(),
            ocr_binarize_enabled: false,
            ocr_binarize_thresh: 150,
            ocr_running: false,
            ocr_words: Vec::new(),
            ocr_detected_skews: Vec::new(),
            ocr_suspects_only: false,
            create_title: "Notes".to_string(),
            create_text: String::new(),
            audit_report: None,
            pdfa_checks: Vec::new(),
            opt_opts: OptimizeOptions::default(),
            opt_downsample_enabled: true,
            opt_max_dim: 1600,
            last_opt_summary: None,
        }
    }
}

/// Renders the tabbed Phase 9 Workbench modal.
pub fn render_phase9_modal(
    ctx: &egui::Context,
    p: ThemePalette,
    state: &mut Phase9UiState,
    has_doc: bool,
    current_page: usize,
) -> Option<Phase9Action> {
    if !state.open {
        return None;
    }

    let mut action: Option<Phase9Action> = None;
    let mut close_req = false;

    egui::Window::new("Forms+, OCR Verify & Convert")
        .id(egui::Id::unique("repdf_phase9_modal"))
        .collapsible(false)
        .resizable(true)
        .default_size(Vec2::new(720.0, 540.0))
        .max_width(920.0)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .frame(
            Frame::new()
                .fill(p.surface_elevated)
                .stroke(Stroke::new(1.0, p.border_muted))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(16)),
        )
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Forms+, OCR Verify & Convert")
                        .size(16.0)
                        .strong()
                        .color(p.text_ink),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        close_req = true;
                    }
                    if has_doc && ui.button("Refresh").clicked() {
                        action = match state.active_tab {
                            Phase9ModalTab::AuthorForms => Some(Phase9Action::RefreshForms),
                            Phase9ModalTab::AuditPdfA => Some(Phase9Action::RefreshAudit),
                            _ => None,
                        };
                    }
                });
            });
            ui.add_space(6.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for tab in Phase9ModalTab::ALL {
                    let selected = state.active_tab == tab;
                    let fill = if selected {
                        p.accent_primary
                    } else {
                        p.bg_chrome
                    };
                    let txt = if selected { Color32::WHITE } else { p.text_ink };
                    if ui
                        .add(
                            egui::Button::new(RichText::new(tab.label()).color(txt))
                                .fill(fill)
                                .stroke(Stroke::new(
                                    1.0,
                                    if selected {
                                        p.accent_primary
                                    } else {
                                        p.border_muted
                                    },
                                )),
                        )
                        .clicked()
                    {
                        state.active_tab = tab;
                    }
                }
            });
            ui.separator();

            ScrollArea::vertical()
                .id_salt("phase9_modal_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let tab_act = match state.active_tab {
                        Phase9ModalTab::AuthorForms => {
                            if !has_doc {
                                ui.label(RichText::new("Open a PDF to author form fields.").color(p.text_muted));
                                None
                            } else {
                                render_author_forms_tab(ui, p, state, current_page)
                            }
                        }
                        Phase9ModalTab::OcrVerify => {
                            if !has_doc {
                                ui.label(RichText::new("Open a PDF to run enhanced OCR.").color(p.text_muted));
                                None
                            } else {
                                render_ocr_verify_tab(ui, p, state)
                            }
                        }
                        Phase9ModalTab::CreateExport => {
                            render_create_export_tab(ui, p, state, has_doc)
                        }
                        Phase9ModalTab::AuditPdfA => {
                            if !has_doc {
                                ui.label(RichText::new("Open a PDF to run Space Audit or PDF/A-2b checks.").color(p.text_muted));
                                None
                            } else {
                                render_audit_tab(ui, p, state)
                            }
                        }
                    };
                    if let Some(a) = tab_act {
                        action = Some(a);
                    }
                });
        });

    if close_req {
        state.open = false;
    }
    action
}

fn render_author_forms_tab(
    ui: &mut egui::Ui,
    p: ThemePalette,
    state: &mut Phase9UiState,
    current_page: usize,
) -> Option<Phase9Action> {
    let mut action = None;
    ui.label(RichText::new("Add Field on Current Page").strong().color(p.text_ink));
    ui.horizontal(|ui| {
        ui.label("Name:");
        ui.add(egui::TextEdit::singleline(&mut state.new_name).desired_width(140.0));
        ui.label("Type:");
        egui::ComboBox::from_id_salt("p9_new_kind")
            .selected_text(state.new_kind.label())
            .show_ui(ui, |ui| {
                for k in [
                    FormFieldKind::Text,
                    FormFieldKind::Checkbox,
                    FormFieldKind::Radio,
                    FormFieldKind::ComboBox,
                    FormFieldKind::ListBox,
                    FormFieldKind::Button,
                    FormFieldKind::Signature,
                ] {
                    let lbl = k.label();
                    ui.selectable_value(&mut state.new_kind, k, lbl);
                }
            });
        ui.checkbox(&mut state.new_read_only, "Read-only");
    });
    ui.horizontal(|ui| {
        ui.label("Rect (pt) L/B/R/T:");
        for v in &mut state.new_rect {
            ui.add(egui::DragValue::new(v).speed(1.0).range(0.0..=2000.0));
        }
    });
    ui.horizontal(|ui| {
        ui.label("Default:");
        ui.add(egui::TextEdit::singleline(&mut state.new_default).desired_width(140.0));
        ui.label("Tooltip:");
        ui.add(egui::TextEdit::singleline(&mut state.new_tooltip).desired_width(180.0));
    });
    if matches!(state.new_kind, FormFieldKind::ComboBox | FormFieldKind::ListBox) {
        ui.horizontal(|ui| {
            ui.label("Options (CSV):");
            ui.add(egui::TextEdit::singleline(&mut state.new_options_csv).desired_width(340.0));
        });
    }
    ui.horizontal(|ui| {
        ui.label("Calc formula:");
        ui.add(
            egui::TextEdit::singleline(&mut state.new_formula)
                .hint_text("e.g. SUM(price_a, price_b) * 1.1")
                .desired_width(280.0),
        );
        if ui
            .add(
                egui::Button::new(RichText::new("Add Field").color(Color32::WHITE))
                    .fill(p.accent_primary),
            )
            .clicked()
        {
            let options = state
                .new_options_csv
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            action = Some(Phase9Action::AddFormField(NewFormFieldSpec {
                name: state.new_name.clone(),
                kind: state.new_kind.clone(),
                page_index: current_page,
                rect_pt: PdfRectPt::new(
                    state.new_rect[0],
                    state.new_rect[1],
                    state.new_rect[2],
                    state.new_rect[3],
                )
                .normalized(),
                default_value: state.new_default.clone(),
                options,
                read_only: state.new_read_only,
                tooltip: state.new_tooltip.clone(),
                calc_formula: state.new_formula.clone(),
            }));
        }
    });

    ui.separator();
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Existing Fields ({})", state.fields.len()))
                .strong()
                .color(p.text_ink),
        );
        if ui.button("Recalculate Formulas").clicked() {
            action = Some(Phase9Action::RecalculateForms);
        }
        if ui.button("Clear Form Values").clicked() {
            action = Some(Phase9Action::ClearForms);
        }
    });

    for f in &state.fields {
        let meta = state.field_meta.iter().find(|m| m.name == f.name);
        Frame::new()
            .fill(p.bg_chrome)
            .stroke(Stroke::new(1.0, p.border_muted))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(Margin::same(6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "P{} [{}] {} = `{}`",
                            f.page_index + 1,
                            f.kind.label(),
                            f.name,
                            f.value
                        ))
                        .color(p.text_ink),
                    );
                    if let Some(m) = meta
                        && !m.calc_formula.is_empty()
                    {
                        ui.label(
                            RichText::new(format!("fx: {}", m.calc_formula))
                                .small()
                                .color(p.accent_primary),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Delete").clicked() {
                            action = Some(Phase9Action::DeleteFormField(f.name.clone()));
                        }
                        if ui.small_button("Edit").clicked() {
                            state.edit_selected_name = Some(f.name.clone());
                            state.edit_rect = [
                                f.rect_pt.left,
                                f.rect_pt.bottom,
                                f.rect_pt.right,
                                f.rect_pt.top,
                            ];
                            state.edit_tooltip = meta.map(|m| m.tooltip.clone()).unwrap_or_default();
                            state.edit_formula =
                                meta.map(|m| m.calc_formula.clone()).unwrap_or_default();
                            state.edit_read_only = f.read_only;
                        }
                    });
                });
            });
        ui.add_space(3.0);
    }

    if let Some(ref target_name) = state.edit_selected_name.clone() {
        ui.separator();
        ui.label(
            RichText::new(format!("Editing `{target_name}`"))
                .strong()
                .color(p.accent_primary),
        );
        ui.horizontal(|ui| {
            ui.label("Rect L/B/R/T:");
            for v in &mut state.edit_rect {
                ui.add(egui::DragValue::new(v).speed(1.0).range(0.0..=2000.0));
            }
            ui.checkbox(&mut state.edit_read_only, "Read-only");
        });
        ui.horizontal(|ui| {
            ui.label("Tooltip:");
            ui.add(egui::TextEdit::singleline(&mut state.edit_tooltip).desired_width(180.0));
            ui.label("Formula:");
            ui.add(egui::TextEdit::singleline(&mut state.edit_formula).desired_width(180.0));
        });
        ui.horizontal(|ui| {
            if ui.button("Apply Field Changes").clicked() {
                action = Some(Phase9Action::UpdateFormField {
                    name: target_name.clone(),
                    new_rect_pt: Some(
                        PdfRectPt::new(
                            state.edit_rect[0],
                            state.edit_rect[1],
                            state.edit_rect[2],
                            state.edit_rect[3],
                        )
                        .normalized(),
                    ),
                    tooltip: Some(state.edit_tooltip.clone()),
                    calc_formula: Some(state.edit_formula.clone()),
                    options: None,
                    read_only: Some(state.edit_read_only),
                });
                state.edit_selected_name = None;
            }
            if ui.button("Cancel").clicked() {
                state.edit_selected_name = None;
            }
        });
    }
    action
}

fn render_ocr_verify_tab(
    ui: &mut egui::Ui,
    p: ThemePalette,
    state: &mut Phase9UiState,
) -> Option<Phase9Action> {
    let mut action = None;
    ui.label(
        RichText::new(
            "Pre-process scans (rotate, auto-deskew, background cleanup, despeckle, binarize), run offline Windows OCR, review low-confidence suspects, then commit the invisible searchable text layer.",
        )
        .small()
        .color(p.text_muted),
    );
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        ui.label("Page range (blank = current):");
        ui.add(
            egui::TextEdit::singleline(&mut state.ocr_page_range)
                .hint_text("e.g. 1-3, 5")
                .desired_width(120.0),
        );
        ui.label("Rotate CW:");
        egui::ComboBox::from_id_salt("p9_ocr_rot")
            .selected_text(format!("{}°", (state.ocr_preprocess.rotate_quadrants % 4) as u32 * 90))
            .show_ui(ui, |ui| {
                for q in 0..4u8 {
                    ui.selectable_value(
                        &mut state.ocr_preprocess.rotate_quadrants,
                        q,
                        format!("{}°", q as u32 * 90),
                    );
                }
            });
        ui.checkbox(&mut state.ocr_preprocess.auto_deskew, "Auto-deskew");
        ui.checkbox(&mut state.ocr_preprocess.remove_background, "Remove BG");
        ui.checkbox(&mut state.ocr_preprocess.despeckle, "Despeckle");
        ui.checkbox(&mut state.ocr_binarize_enabled, "Binarize");
        if state.ocr_binarize_enabled {
            ui.add(egui::DragValue::new(&mut state.ocr_binarize_thresh).range(30..=230));
        }
    });
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let label = if state.ocr_running {
            "Scanning…"
        } else {
            "Run Pre-process & OCR Preview"
        };
        if ui
            .add_enabled(
                !state.ocr_running,
                egui::Button::new(RichText::new(label).color(Color32::WHITE))
                    .fill(p.accent_primary),
            )
            .clicked()
        {
            let mut pp = state.ocr_preprocess.clone();
            pp.binarize_threshold = state.ocr_binarize_enabled.then_some(state.ocr_binarize_thresh);
            state.ocr_running = true;
            action = Some(Phase9Action::RunOcrPreview {
                page_range: state.ocr_page_range.clone(),
                preprocess: pp,
            });
        }
        if !state.ocr_words.is_empty() {
            if ui.button("Commit Verified Layer").clicked() {
                action = Some(Phase9Action::CommitVerifiedOcr(state.ocr_words.clone()));
            }
            ui.checkbox(&mut state.ocr_suspects_only, "Show suspects only (<72%)");
        }
    });
    if !state.ocr_detected_skews.is_empty() {
        let info: Vec<String> = state
            .ocr_detected_skews
            .iter()
            .map(|(pg, deg)| format!("P{}: {deg:.1}°", pg + 1))
            .collect();
        ui.label(
            RichText::new(format!("Detected skew — {}", info.join(", ")))
                .small()
                .color(p.text_muted),
        );
    }

    if !state.ocr_words.is_empty() {
        ui.separator();
        let suspects = state.ocr_words.iter().filter(|w| w.confidence < 0.72).count();
        ui.label(
            RichText::new(format!(
                "{} word(s) recognized ({suspects} suspect(s) highlighted in amber/red)",
                state.ocr_words.len()
            ))
            .strong()
            .color(p.text_ink),
        );
        for (idx, word) in state.ocr_words.iter_mut().enumerate() {
            if state.ocr_suspects_only && word.confidence >= 0.72 {
                continue;
            }
            let conf_col = if word.confidence < 0.60 {
                Color32::from_rgb(208, 72, 72)
            } else if word.confidence < 0.72 {
                Color32::from_rgb(212, 148, 42)
            } else {
                Color32::from_rgb(66, 168, 108)
            };
            ui.horizontal(|ui| {
                ui.checkbox(&mut word.accepted, "");
                ui.label(RichText::new(format!("P{}", word.page_index + 1)).small().color(p.text_muted));
                ui.label(
                    RichText::new(format!("{:.0}%", word.confidence * 100.0))
                        .small()
                        .strong()
                        .color(conf_col),
                );
                ui.push_id(idx, |ui| {
                    ui.add(egui::TextEdit::singleline(&mut word.text).desired_width(220.0));
                });
            });
        }
    }
    action
}

fn render_create_export_tab(
    ui: &mut egui::Ui,
    p: ThemePalette,
    state: &mut Phase9UiState,
    has_doc: bool,
) -> Option<Phase9Action> {
    let mut action = None;
    ui.label(RichText::new("Create New PDF").strong().color(p.text_ink));
    ui.horizontal(|ui| {
        if ui
            .add(
                egui::Button::new(RichText::new("From Images (PNG/JPG/BMP/WebP)…").color(Color32::WHITE))
                    .fill(p.accent_primary),
            )
            .clicked()
        {
            action = Some(Phase9Action::CreateFromImagesPick);
        }
    });
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label("Title:");
        ui.add(egui::TextEdit::singleline(&mut state.create_title).desired_width(220.0));
        ui.label(RichText::new("(Focus box below & press Ctrl+V to paste)").small().color(p.text_muted));
    });
    ui.add(
        egui::TextEdit::multiline(&mut state.create_text)
            .desired_rows(4)
            .desired_width(f32::INFINITY)
            .hint_text("Type or paste plain text to generate a paginated A4 PDF…"),
    );
    if ui.button("Create PDF from Text").clicked() {
        action = Some(Phase9Action::CreateFromText {
            title: state.create_title.clone(),
            text: state.create_text.clone(),
        });
    }

    ui.separator();
    ui.label(RichText::new("Export Active PDF").strong().color(p.text_ink));
    if !has_doc {
        ui.label(RichText::new("Open a document to export.").color(p.text_muted));
        return action;
    }
    ui.label(
        RichText::new("Current page image exports:")
            .small()
            .color(p.text_muted),
    );
    ui.horizontal_wrapped(|ui| {
        for (fmt, label) in [("png", "PNG"), ("jpg", "JPEG"), ("bmp", "BMP"), ("webp", "WebP")] {
            if ui.button(label).clicked() {
                action = Some(Phase9Action::ExportAs(fmt.to_string()));
            }
        }
    });
    ui.add_space(4.0);
    ui.label(
        RichText::new("Document text / office exports:")
            .small()
            .color(p.text_muted),
    );
    ui.horizontal_wrapped(|ui| {
        for (fmt, label) in [
            ("txt", "Plain Text (.txt)"),
            ("html", "HTML (.html)"),
            ("rtf", "Rich Text (.rtf)"),
            ("docx", "Word (.docx)"),
        ] {
            if ui.button(label).clicked() {
                action = Some(Phase9Action::ExportAs(fmt.to_string()));
            }
        }
    });
    action
}

fn render_audit_tab(
    ui: &mut egui::Ui,
    p: ThemePalette,
    state: &mut Phase9UiState,
) -> Option<Phase9Action> {
    let mut action = None;
    if let Some(ref rep) = state.audit_report {
        ui.label(
            RichText::new(format!(
                "Space Audit — {:.1} KB across {} object(s), {} page(s)",
                rep.total_bytes as f64 / 1024.0,
                rep.object_count,
                rep.page_count
            ))
            .strong()
            .color(p.text_ink),
        );
        ui.add_space(4.0);
        let max_b = rep.buckets.iter().map(|b| b.2).max().unwrap_or(1).max(1);
        for (cat, cnt, bytes) in &rep.buckets {
            let frac = (*bytes as f32 / max_b as f32).clamp(0.02, 1.0);
            ui.horizontal(|ui| {
                ui.label(format!("{:<18}", cat.label()));
                ui.add(
                    egui::ProgressBar::new(frac)
                        .desired_width(220.0)
                        .text(format!("{:.1} KB ({cnt})", *bytes as f64 / 1024.0)),
                );
            });
        }
    } else {
        ui.label(RichText::new("Click Refresh to compute Space Audit.").color(p.text_muted));
    }

    ui.separator();
    ui.label(RichText::new("Advanced PDF Optimizer").strong().color(p.text_ink));
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(&mut state.opt_opts.prune_unused, "Prune unused");
        ui.checkbox(&mut state.opt_opts.renumber, "Renumber");
        ui.checkbox(&mut state.opt_opts.compress_streams, "Compress streams");
        ui.checkbox(&mut state.opt_opts.discard_piece_info, "Discard /PieceInfo");
        ui.checkbox(&mut state.opt_opts.discard_metadata, "Discard Metadata");
    });
    ui.horizontal(|ui| {
        ui.checkbox(&mut state.opt_downsample_enabled, "Downsample JPEGs >");
        ui.add(egui::DragValue::new(&mut state.opt_max_dim).range(400..=4000).suffix(" px"));
        ui.label("Quality:");
        ui.add(egui::DragValue::new(&mut state.opt_opts.jpeg_quality).range(30..=95));
        if ui
            .add(
                egui::Button::new(RichText::new("Optimize Now").color(Color32::WHITE))
                    .fill(p.accent_primary),
            )
            .clicked()
        {
            let mut opts = state.opt_opts.clone();
            opts.max_image_dim_px = state.opt_downsample_enabled.then_some(state.opt_max_dim);
            action = Some(Phase9Action::ApplyOptimize(opts));
        }
    });
    if let Some((before, after)) = state.last_opt_summary {
        let saved_pct = if before > 0 {
            ((before as f64 - after as f64) / before as f64) * 100.0
        } else {
            0.0
        };
        ui.label(
            RichText::new(format!(
                "Last optimize: {:.1} KB → {:.1} KB ({saved_pct:+.1}%)",
                before as f64 / 1024.0,
                after as f64 / 1024.0
            ))
            .small()
            .color(p.accent_primary),
        );
    }

    ui.separator();
    ui.label(RichText::new("PDF/A-2b Baseline Checks").strong().color(p.text_ink));
    for chk in &state.pdfa_checks {
        let col = if chk.passed {
            Color32::from_rgb(66, 168, 108)
        } else {
            Color32::from_rgb(212, 148, 42)
        };
        let mark = if chk.passed { "✓" } else { "!" };
        ui.horizontal(|ui| {
            ui.label(RichText::new(mark).strong().color(col));
            ui.label(RichText::new(chk.label).strong().color(p.text_ink));
            ui.label(RichText::new(&chk.detail).small().color(p.text_muted));
        });
    }
    action
}
