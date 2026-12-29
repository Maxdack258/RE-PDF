//! Phase 8 UI panels and modal: Print / N-Up / Booklet export, Watermark & Background &
//! Headers/Footers, Bates Numbering, Hyperlinks editor, Document Compare (text + visual diff),
//! and Review Stamps / Comments / XFDF import-export.

use crate::theme::ThemePalette;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea,
    Stroke, Vec2,
};
use repdf_core::{
    BatesOptions, CommentSummary, CompareReport, HeaderFooterOptions, LinkInfo, LinkTarget,
    PdfRectPt, PrintLayout, PrintSettings, PrintSizing, StampPreset, WatermarkOptions,
};

/// Active tab inside the Polish & Print modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase8ModalTab {
    #[default]
    Print,
    WatermarkAndHf,
    Bates,
    Links,
    Compare,
    StampsAndXfdf,
}

impl Phase8ModalTab {
    pub const ALL: [Self; 6] = [
        Self::Print,
        Self::WatermarkAndHf,
        Self::Bates,
        Self::Links,
        Self::Compare,
        Self::StampsAndXfdf,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Print => "Print",
            Self::WatermarkAndHf => "Watermark & HF",
            Self::Bates => "Bates",
            Self::Links => "Links",
            Self::Compare => "Compare",
            Self::StampsAndXfdf => "Stamps & XFDF",
        }
    }
}

/// Actions dispatched by Phase 8 UI controls back to `RePdfApp`.
pub enum Phase8Action {
    Refresh,
    SendToPrinter(PrintSettings),
    ExportPrintPdf(PrintSettings),
    ApplyWatermark(WatermarkOptions),
    ApplyBackground {
        rgb: [u8; 3],
        page_range: String,
    },
    ApplyHeadersFooters(HeaderFooterOptions),
    ApplyBates(BatesOptions),
    AddLink {
        page_index: usize,
        rect_pt: PdfRectPt,
        target: LinkTarget,
    },
    DeleteLink((u32, u16)),
    ComparePickFile,
    AddStamp {
        page_index: usize,
        rect_pt: PdfRectPt,
        label: String,
        color_rgb: [u8; 3],
        include_date: bool,
    },
    ExportXfdfPickFile,
    ImportXfdfPickFile,
}

/// UI state owned by `RePdfApp` for Phase 8 features.
pub struct Phase8UiState {
    pub open: bool,
    pub active_tab: Phase8ModalTab,
    pub links: Vec<LinkInfo>,
    pub comments: Vec<CommentSummary>,
    pub last_compare: Option<CompareReport>,
    pub last_compare_name: Option<String>,

    // Print settings
    pub print_settings: PrintSettings,
    pub paper_preset_idx: usize,

    // Watermark / Background / Header-Footer
    pub watermark: WatermarkOptions,
    pub bg_color: [u8; 3],
    pub bg_range: String,
    pub hf: HeaderFooterOptions,

    // Bates numbering
    pub bates: BatesOptions,

    // Links form
    pub link_is_uri: bool,
    pub link_uri: String,
    pub link_target_page_1based: usize,
    pub link_rect: [f32; 4],

    // Stamps form
    pub stamp_preset: StampPreset,
    pub stamp_custom_label: String,
    pub stamp_use_custom: bool,
    pub stamp_include_date: bool,
    pub stamp_x_pt: f32,
    pub stamp_y_pt: f32,
}

impl Default for Phase8UiState {
    fn default() -> Self {
        Self {
            open: false,
            active_tab: Phase8ModalTab::Print,
            links: Vec::new(),
            comments: Vec::new(),
            last_compare: None,
            last_compare_name: None,
            print_settings: PrintSettings::default(),
            paper_preset_idx: 0,
            watermark: WatermarkOptions::default(),
            bg_color: [244, 243, 238],
            bg_range: String::new(),
            hf: HeaderFooterOptions::default(),
            bates: BatesOptions::default(),
            link_is_uri: true,
            link_uri: "https://".to_string(),
            link_target_page_1based: 1,
            link_rect: [72.0, 720.0, 220.0, 742.0],
            stamp_preset: StampPreset::Approved,
            stamp_custom_label: "DRAFT COPY".to_string(),
            stamp_use_custom: false,
            stamp_include_date: true,
            stamp_x_pt: 360.0,
            stamp_y_pt: 740.0,
        }
    }
}

const PAPER_PRESETS: &[(&str, f32, f32)] = &[
    ("A4 (210 × 297 mm)", 595.28, 841.89),
    ("Letter (8.5 × 11 in)", 612.0, 792.0),
    ("Legal (8.5 × 14 in)", 612.0, 1008.0),
    ("A3 (297 × 420 mm)", 841.89, 1190.55),
];

/// Renders the tabbed Phase 8 Polish & Print modal.
pub fn render_phase8_modal(
    ctx: &egui::Context,
    p: ThemePalette,
    state: &mut Phase8UiState,
    has_doc: bool,
    current_page: usize,
    page_count: usize,
) -> Option<Phase8Action> {
    if !state.open {
        return None;
    }

    let mut action: Option<Phase8Action> = None;
    let mut close_req = false;

    egui::Window::new("Polish, Print & Review")
        .id(egui::Id::unique("repdf_phase8_modal"))
        .collapsible(false)
        .resizable(true)
        .default_size(Vec2::new(660.0, 500.0))
        .max_width(860.0)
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
                    RichText::new("Polish, Print & Review")
                        .size(16.0)
                        .strong()
                        .color(p.text_ink),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        close_req = true;
                    }
                    if ui
                        .add_enabled(has_doc, egui::Button::new("Refresh"))
                        .clicked()
                    {
                        action = Some(Phase8Action::Refresh);
                    }
                });
            });
            ui.add_space(6.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for tab in Phase8ModalTab::ALL {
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

            if !has_doc {
                ui.add_space(16.0);
                ui.label(RichText::new("Open a PDF document to use these tools.").color(p.text_muted));
                return;
            }

            ScrollArea::vertical()
                .id_salt("phase8_modal_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let tab_action = match state.active_tab {
                        Phase8ModalTab::Print => render_print_tab(ui, p, state),
                        Phase8ModalTab::WatermarkAndHf => render_watermark_hf_tab(ui, p, state),
                        Phase8ModalTab::Bates => render_bates_tab(ui, p, state),
                        Phase8ModalTab::Links => {
                            render_links_tab(ui, p, state, current_page, page_count)
                        }
                        Phase8ModalTab::Compare => render_compare_tab(ui, p, state),
                        Phase8ModalTab::StampsAndXfdf => {
                            render_stamps_xfdf_tab(ui, p, state, current_page)
                        }
                    };
                    if let Some(a) = tab_action {
                        action = Some(a);
                    }
                });
        });

    if close_req {
        state.open = false;
    }
    action
}

fn render_print_tab(
    ui: &mut egui::Ui,
    p: ThemePalette,
    state: &mut Phase8UiState,
) -> Option<Phase8Action> {
    let mut action = None;
    ui.label(
        RichText::new(
            "Build a crisp vector print-ready PDF using Form XObjects (1-Up, 2-Up, 4-Up, or saddle-stitch Booklet) and either export it or send it to your Windows default PDF printer.",
        )
        .small()
        .color(p.text_muted),
    );
    ui.add_space(8.0);

    ui.horizontal(|ui| {
        ui.label("Page range (blank = all):");
        ui.add(
            egui::TextEdit::singleline(&mut state.print_settings.page_range)
                .hint_text("e.g. 1, 3-5, 8-end")
                .desired_width(200.0),
        );
    });
    ui.add_space(6.0);

    ui.horizontal(|ui| {
        ui.label("Sheet layout:");
        for layout in PrintLayout::ALL {
            ui.selectable_value(&mut state.print_settings.layout, layout, layout.label());
        }
    });
    ui.add_space(6.0);

    ui.horizontal(|ui| {
        ui.label("Paper size:");
        let cur_label = PAPER_PRESETS
            .get(state.paper_preset_idx)
            .map(|x| x.0)
            .unwrap_or("A4");
        egui::ComboBox::from_id_salt("phase8_paper_preset")
            .selected_text(cur_label)
            .show_ui(ui, |ui| {
                for (i, (label, w, h)) in PAPER_PRESETS.iter().enumerate() {
                    if ui.selectable_value(&mut state.paper_preset_idx, i, *label).clicked() {
                        state.print_settings.sheet_width_pt = *w;
                        state.print_settings.sheet_height_pt = *h;
                    }
                }
            });
        ui.checkbox(&mut state.print_settings.landscape, "Landscape");
    });
    ui.add_space(6.0);

    ui.horizontal(|ui| {
        ui.label("Sizing:");
        ui.selectable_value(&mut state.print_settings.sizing, PrintSizing::Fit, "Fit");
        ui.selectable_value(
            &mut state.print_settings.sizing,
            PrintSizing::Actual,
            "Actual (100%)",
        );
        ui.selectable_value(
            &mut state.print_settings.sizing,
            PrintSizing::CustomScale,
            "Custom %",
        );
        if state.print_settings.sizing == PrintSizing::CustomScale {
            ui.add(
                egui::DragValue::new(&mut state.print_settings.custom_scale_pct)
                    .range(10.0..=400.0)
                    .suffix("%"),
            );
        }
    });
    ui.add_space(6.0);
    ui.checkbox(
        &mut state.print_settings.include_annotations,
        "Include annotations when unmodified",
    );

    ui.add_space(12.0);
    ui.horizontal(|ui| {
        let print_label = if cfg!(target_os = "macos") {
            "Print via Preview…"
        } else {
            "Print via Windows…"
        };
        if ui
            .add(
                egui::Button::new(RichText::new(print_label).color(Color32::WHITE))
                    .fill(p.accent_primary),
            )
            .clicked()
        {
            action = Some(Phase8Action::SendToPrinter(state.print_settings.clone()));
        }
        if ui.button("Export Print-Ready PDF…").clicked() {
            action = Some(Phase8Action::ExportPrintPdf(state.print_settings.clone()));
        }
    });
    ui.add_space(6.0);
    let note_text = if cfg!(target_os = "macos") {
        "Note: Printing opens the generated print-ready PDF in Preview.app (press Cmd+P to choose a printer). For custom printer trays or poster tiling, export the PDF directly."
    } else {
        "Note: Printing invokes Windows' default PDF print verb safely (no external binaries). For custom printer trays or poster tiling, export the print-ready PDF first."
    };
    ui.label(RichText::new(note_text).small().color(p.text_muted));
    action
}

fn render_watermark_hf_tab(
    ui: &mut egui::Ui,
    p: ThemePalette,
    state: &mut Phase8UiState,
) -> Option<Phase8Action> {
    let mut action = None;

    ui.label(RichText::new("Watermark").strong().color(p.text_ink));
    ui.horizontal(|ui| {
        ui.label("Text:");
        ui.add(egui::TextEdit::singleline(&mut state.watermark.text).desired_width(220.0));
        ui.label("Range:");
        ui.add(
            egui::TextEdit::singleline(&mut state.watermark.page_range)
                .hint_text("all")
                .desired_width(90.0),
        );
    });
    ui.horizontal(|ui| {
        ui.label("Size:");
        ui.add(
            egui::DragValue::new(&mut state.watermark.font_size_pt)
                .range(10.0..=160.0)
                .suffix(" pt"),
        );
        ui.label("Angle:");
        ui.add(
            egui::DragValue::new(&mut state.watermark.angle_deg)
                .range(-90.0..=90.0)
                .suffix("°"),
        );
        ui.label("Opacity:");
        ui.add(egui::Slider::new(&mut state.watermark.opacity, 0.05..=1.0));
        ui.color_edit_button_srgb(&mut state.watermark.color_rgb);
    });
    ui.horizontal(|ui| {
        ui.checkbox(&mut state.watermark.behind_content, "Place behind page content");
        if ui
            .add(
                egui::Button::new(RichText::new("Apply Watermark").color(Color32::WHITE))
                    .fill(p.accent_primary),
            )
            .clicked()
        {
            action = Some(Phase8Action::ApplyWatermark(state.watermark.clone()));
        }
    });

    ui.separator();
    ui.label(RichText::new("Background Color").strong().color(p.text_ink));
    ui.horizontal(|ui| {
        ui.label("Fill:");
        ui.color_edit_button_srgb(&mut state.bg_color);
        ui.label("Range:");
        ui.add(
            egui::TextEdit::singleline(&mut state.bg_range)
                .hint_text("all")
                .desired_width(110.0),
        );
        if ui.button("Apply Background").clicked() {
            action = Some(Phase8Action::ApplyBackground {
                rgb: state.bg_color,
                page_range: state.bg_range.clone(),
            });
        }
    });

    ui.separator();
    ui.label(RichText::new("Headers & Footers").strong().color(p.text_ink));
    ui.label(
        RichText::new("Supported tokens: {page}, {pages}, {date}")
            .small()
            .color(p.text_muted),
    );
    ui.horizontal(|ui| {
        ui.label("Header:");
        ui.add(
            egui::TextEdit::singleline(&mut state.hf.header_left)
                .hint_text("Left")
                .desired_width(140.0),
        );
        ui.add(
            egui::TextEdit::singleline(&mut state.hf.header_center)
                .hint_text("Center")
                .desired_width(140.0),
        );
        ui.add(
            egui::TextEdit::singleline(&mut state.hf.header_right)
                .hint_text("Right")
                .desired_width(140.0),
        );
    });
    ui.horizontal(|ui| {
        ui.label("Footer:");
        ui.add(
            egui::TextEdit::singleline(&mut state.hf.footer_left)
                .hint_text("Left")
                .desired_width(140.0),
        );
        ui.add(
            egui::TextEdit::singleline(&mut state.hf.footer_center)
                .hint_text("Center")
                .desired_width(140.0),
        );
        ui.add(
            egui::TextEdit::singleline(&mut state.hf.footer_right)
                .hint_text("Right")
                .desired_width(140.0),
        );
    });
    ui.horizontal(|ui| {
        ui.label("Font size:");
        ui.add(
            egui::DragValue::new(&mut state.hf.font_size_pt)
                .range(5.0..=28.0)
                .suffix(" pt"),
        );
        ui.label("Margin:");
        ui.add(
            egui::DragValue::new(&mut state.hf.margin_pt)
                .range(6.0..=96.0)
                .suffix(" pt"),
        );
        ui.color_edit_button_srgb(&mut state.hf.color_rgb);
        ui.label("Range:");
        ui.add(
            egui::TextEdit::singleline(&mut state.hf.page_range)
                .hint_text("all")
                .desired_width(80.0),
        );
    });
    ui.add_space(4.0);
    if ui.button("Apply Headers & Footers").clicked() {
        action = Some(Phase8Action::ApplyHeadersFooters(state.hf.clone()));
    }
    action
}

fn render_bates_tab(
    ui: &mut egui::Ui,
    p: ThemePalette,
    state: &mut Phase8UiState,
) -> Option<Phase8Action> {
    let mut action = None;
    ui.label(
        RichText::new("Stamp sequential Bates identifiers across pages (undoable via Ctrl+Z).")
            .small()
            .color(p.text_muted),
    );
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.label("Prefix:");
        ui.add(egui::TextEdit::singleline(&mut state.bates.prefix).desired_width(120.0));
        ui.label("Suffix:");
        ui.add(egui::TextEdit::singleline(&mut state.bates.suffix).desired_width(100.0));
    });
    ui.horizontal(|ui| {
        ui.label("Start #:");
        ui.add(egui::DragValue::new(&mut state.bates.start_number).range(0..=999_999));
        ui.label("Digits:");
        ui.add(egui::DragValue::new(&mut state.bates.digits).range(1..=12));
        ui.label("Font size:");
        ui.add(
            egui::DragValue::new(&mut state.bates.font_size_pt)
                .range(6.0..=24.0)
                .suffix(" pt"),
        );
        ui.color_edit_button_srgb(&mut state.bates.color_rgb);
    });
    ui.horizontal(|ui| {
        ui.checkbox(&mut state.bates.bottom_right, "Bottom-right (else bottom-left)");
        ui.label("Range:");
        ui.add(
            egui::TextEdit::singleline(&mut state.bates.page_range)
                .hint_text("all")
                .desired_width(100.0),
        );
    });
    let width = state.bates.digits.clamp(1, 12);
    let preview = format!(
        "{}{:0width$}{}",
        state.bates.prefix, state.bates.start_number, state.bates.suffix
    );
    ui.add_space(6.0);
    ui.label(RichText::new(format!("First stamp preview: {preview}")).strong().color(p.text_ink));
    ui.add_space(8.0);
    if ui
        .add(
            egui::Button::new(RichText::new("Apply Bates Numbering").color(Color32::WHITE))
                .fill(p.accent_primary),
        )
        .clicked()
    {
        action = Some(Phase8Action::ApplyBates(state.bates.clone()));
    }
    action
}

fn render_links_tab(
    ui: &mut egui::Ui,
    p: ThemePalette,
    state: &mut Phase8UiState,
    current_page: usize,
    page_count: usize,
) -> Option<Phase8Action> {
    let mut action = None;
    ui.label(RichText::new("Add Link on Current Page").strong().color(p.text_ink));
    ui.horizontal(|ui| {
        ui.selectable_value(&mut state.link_is_uri, true, "External URL");
        ui.selectable_value(&mut state.link_is_uri, false, "Internal Page");
        if state.link_is_uri {
            ui.add(
                egui::TextEdit::singleline(&mut state.link_uri)
                    .hint_text("https://example.org")
                    .desired_width(280.0),
            );
        } else {
            ui.label("Go to page:");
            let max_p = page_count.max(1);
            ui.add(egui::DragValue::new(&mut state.link_target_page_1based).range(1..=max_p));
        }
    });
    ui.horizontal(|ui| {
        ui.label("Rect (pt) L/B/R/T:");
        for v in &mut state.link_rect {
            ui.add(egui::DragValue::new(v).speed(1.0).range(0.0..=2000.0));
        }
        if ui
            .add(
                egui::Button::new(RichText::new("Add Link").color(Color32::WHITE))
                    .fill(p.accent_primary),
            )
            .clicked()
        {
            let target = if state.link_is_uri {
                LinkTarget::Uri(state.link_uri.trim().to_string())
            } else {
                LinkTarget::Page(
                    state
                        .link_target_page_1based
                        .saturating_sub(1)
                        .min(page_count.saturating_sub(1)),
                )
            };
            action = Some(Phase8Action::AddLink {
                page_index: current_page,
                rect_pt: PdfRectPt::new(
                    state.link_rect[0],
                    state.link_rect[1],
                    state.link_rect[2],
                    state.link_rect[3],
                )
                .normalized(),
                target,
            });
        }
    });

    ui.separator();
    ui.label(
        RichText::new(format!("Existing Links ({})", state.links.len()))
            .strong()
            .color(p.text_ink),
    );
    if state.links.is_empty() {
        ui.label(RichText::new("No URI or GoTo links found.").color(p.text_muted));
    } else {
        for link in &state.links {
            Frame::new()
                .fill(p.bg_chrome)
                .stroke(Stroke::new(1.0, p.border_muted))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(Margin::same(6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let desc = match &link.target {
                            LinkTarget::Uri(u) => format!("P{} → {u}", link.page_index + 1),
                            LinkTarget::Page(pi) => {
                                format!("P{} → Page {}", link.page_index + 1, pi + 1)
                            }
                        };
                        ui.label(RichText::new(desc).color(p.text_ink));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("Delete").clicked() {
                                action = Some(Phase8Action::DeleteLink((link.id_num, link.gen_num)));
                            }
                        });
                    });
                });
            ui.add_space(3.0);
        }
    }
    action
}

fn render_compare_tab(
    ui: &mut egui::Ui,
    p: ThemePalette,
    state: &mut Phase8UiState,
) -> Option<Phase8Action> {
    let mut action = None;
    ui.label(
        RichText::new(
            "Compare the active PDF against another file (line-level text diff + low-res pixel visual diff on the first 12 overlapping pages).",
        )
        .small()
        .color(p.text_muted),
    );
    ui.add_space(8.0);
    if ui
        .add(
            egui::Button::new(RichText::new("Choose PDF to Compare…").color(Color32::WHITE))
                .fill(p.accent_primary),
        )
        .clicked()
    {
        action = Some(Phase8Action::ComparePickFile);
    }

    if let Some(ref rep) = state.last_compare {
        ui.add_space(10.0);
        let name = state
            .last_compare_name
            .as_deref()
            .unwrap_or("Other PDF");
        ui.label(
            RichText::new(format!(
                "Compared with `{name}` — Pages: {} vs {} | +{} added line(s), −{} removed line(s)",
                rep.pages_a,
                rep.pages_b,
                rep.total_added(),
                rep.total_removed()
            ))
            .strong()
            .color(p.text_ink),
        );
        if !rep.visual_changed_pct.is_empty() {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for (i, pct) in rep.visual_changed_pct.iter().enumerate() {
                    let col = if *pct > 0.05 {
                        p.accent_primary
                    } else {
                        p.text_muted
                    };
                    ui.label(RichText::new(format!("P{}: {pct:.1}%", i + 1)).small().color(col));
                }
            });
        }
        ui.add_space(6.0);
        if rep.text_diffs.is_empty() {
            ui.label(RichText::new("No text differences detected.").color(p.text_muted));
        } else {
            for diff in &rep.text_diffs {
                Frame::new()
                    .fill(p.bg_chrome)
                    .stroke(Stroke::new(1.0, p.border_muted))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(Margin::same(6))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!("Page {}", diff.page_index + 1))
                                .strong()
                                .color(p.text_ink),
                        );
                        for l in &diff.removed_lines {
                            ui.label(RichText::new(format!("− {l}")).small().color(Color32::from_rgb(205, 84, 84)));
                        }
                        for l in &diff.added_lines {
                            ui.label(RichText::new(format!("+ {l}")).small().color(Color32::from_rgb(66, 168, 108)));
                        }
                    });
                ui.add_space(4.0);
            }
        }
    }
    action
}

fn render_stamps_xfdf_tab(
    ui: &mut egui::Ui,
    p: ThemePalette,
    state: &mut Phase8UiState,
    current_page: usize,
) -> Option<Phase8Action> {
    let mut action = None;
    ui.label(RichText::new("Add Review Stamp on Current Page").strong().color(p.text_ink));
    ui.horizontal_wrapped(|ui| {
        for preset in StampPreset::ALL {
            let selected = !state.stamp_use_custom && state.stamp_preset == preset;
            if ui.selectable_label(selected, preset.label()).clicked() {
                state.stamp_use_custom = false;
                state.stamp_preset = preset;
            }
        }
        ui.checkbox(&mut state.stamp_use_custom, "Custom");
    });
    if state.stamp_use_custom {
        ui.horizontal(|ui| {
            ui.label("Label:");
            ui.add(egui::TextEdit::singleline(&mut state.stamp_custom_label).desired_width(220.0));
        });
    }
    ui.horizontal(|ui| {
        ui.checkbox(&mut state.stamp_include_date, "Append today's date");
        ui.label("X:");
        ui.add(egui::DragValue::new(&mut state.stamp_x_pt).range(0.0..=1500.0));
        ui.label("Y:");
        ui.add(egui::DragValue::new(&mut state.stamp_y_pt).range(0.0..=1500.0));
        if ui
            .add(
                egui::Button::new(RichText::new("Place Stamp").color(Color32::WHITE))
                    .fill(p.accent_primary),
            )
            .clicked()
        {
            let label = if state.stamp_use_custom {
                state.stamp_custom_label.clone()
            } else {
                state.stamp_preset.label().to_string()
            };
            action = Some(Phase8Action::AddStamp {
                page_index: current_page,
                rect_pt: PdfRectPt::new(
                    state.stamp_x_pt,
                    state.stamp_y_pt,
                    state.stamp_x_pt + 160.0,
                    state.stamp_y_pt + 40.0,
                ),
                label,
                color_rgb: state.stamp_preset.color_rgb(),
                include_date: state.stamp_include_date,
            });
        }
    });

    ui.separator();
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Comments & XFDF ({})", state.comments.len()))
                .strong()
                .color(p.text_ink),
        );
        if ui.button("Export XFDF…").clicked() {
            action = Some(Phase8Action::ExportXfdfPickFile);
        }
        if ui.button("Import XFDF…").clicked() {
            action = Some(Phase8Action::ImportXfdfPickFile);
        }
    });
    if state.comments.is_empty() {
        ui.label(RichText::new("No markup comments or stamps yet.").color(p.text_muted));
    } else {
        for c in &state.comments {
            let indent = if c.is_reply { 16.0 } else { 0.0 };
            ui.horizontal(|ui| {
                ui.add_space(indent);
                Frame::new()
                    .fill(p.bg_chrome)
                    .stroke(Stroke::new(1.0, p.border_muted))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(Margin::same(6))
                    .show(ui, |ui| {
                        let prefix = if c.is_reply { "↳ Reply · " } else { "" };
                        ui.label(
                            RichText::new(format!(
                                "{prefix}P{} [{}] {}",
                                c.page_index + 1,
                                c.subtype,
                                if c.author.is_empty() { "Author" } else { &c.author }
                            ))
                            .small()
                            .strong()
                            .color(p.text_ink),
                        );
                        if !c.contents.is_empty() {
                            ui.label(RichText::new(&c.contents).small().color(p.text_muted));
                        }
                    });
            });
            ui.add_space(3.0);
        }
    }
    action
}
