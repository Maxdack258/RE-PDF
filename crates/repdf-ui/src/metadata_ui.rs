//! Full **Metadata Manager** modal UI (`/Info`, custom keys, Raw XMP XML validator,
//! Privacy Risk Audit badge, One-Click Strip, and Diff Preview) for **RE PDF**.
//!
//! Binds drafts to `(doc_generation, metadata_revision)` so stale edits never
//! silently overwrite newer document state after an undo/redo or file switch.

use crate::theme::{self, ThemePalette};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Margin, RichText, ScrollArea, Stroke, Vec2,
};
use repdf_core::{
    DiffKind, MetadataDocument, PdfDate, TrappedValue, audit_privacy_risks,
    build_synced_xmp_packet, diff_metadata, validate_xml_well_formed,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MetadataTab {
    #[default]
    Info,
    Custom,
    RawXmp,
    PrivacyDiff,
}

#[derive(Debug, Clone)]
pub struct DateFieldDraft {
    pub text: String,
    pub tz_offset_minutes: i32,
}

impl Default for DateFieldDraft {
    fn default() -> Self {
        Self {
            text: String::new(),
            tz_offset_minutes: 0,
        }
    }
}

impl DateFieldDraft {
    fn from_pdf_string(raw: &str) -> Self {
        if raw.trim().is_empty() {
            return Self::default();
        }
        if let Some(parsed) = PdfDate::parse_pdf_string(raw) {
            Self {
                text: parsed.to_human_string(),
                tz_offset_minutes: parsed.tz_offset_minutes,
            }
        } else {
            Self {
                text: raw.to_string(),
                tz_offset_minutes: 0,
            }
        }
    }

    fn sync_into_pdf_string(&self, out: &mut String) {
        let trimmed = self.text.trim();
        if trimmed.is_empty() {
            out.clear();
        } else if let Some(parsed) = PdfDate::parse_human(trimmed, self.tz_offset_minutes) {
            *out = parsed.to_pdf_string();
        } else if trimmed.starts_with("D:") {
            *out = trimmed.to_string();
        }
    }
}

/// Complete session-bound state for the Metadata Manager modal.
pub struct MetadataManagerState {
    pub open: bool,
    pub tab: MetadataTab,
    pub bound_generation: u64,
    pub bound_revision: u64,
    pub loading: bool,
    pub baseline: Option<MetadataDocument>,
    pub draft: MetadataDocument,
    pub stale_warning: bool,
    pub creation_date_ui: DateFieldDraft,
    pub mod_date_ui: DateFieldDraft,
    pub new_custom_key: String,
    pub new_custom_val: String,
    pub scrub_trailer_id: bool,
}

impl Default for MetadataManagerState {
    fn default() -> Self {
        Self {
            open: false,
            tab: MetadataTab::Info,
            bound_generation: 0,
            bound_revision: 0,
            loading: false,
            baseline: None,
            draft: MetadataDocument::default(),
            stale_warning: false,
            creation_date_ui: DateFieldDraft::default(),
            mod_date_ui: DateFieldDraft::default(),
            new_custom_key: String::new(),
            new_custom_val: String::new(),
            scrub_trailer_id: true,
        }
    }
}

impl MetadataManagerState {
    pub fn reset_for_document(&mut self, generation: u64) {
        self.bound_generation = generation;
        self.bound_revision = 0;
        self.loading = false;
        self.baseline = None;
        self.draft = MetadataDocument::default();
        self.stale_warning = false;
        self.creation_date_ui = DateFieldDraft::default();
        self.mod_date_ui = DateFieldDraft::default();
        self.new_custom_key.clear();
        self.new_custom_val.clear();
    }

    pub fn is_draft_dirty(&self) -> bool {
        self.baseline
            .as_ref()
            .is_some_and(|base| !diff_metadata(base, &self.draft).is_empty()
                || base.sync_info_xmp != self.draft.sync_info_xmp
                || base.freeze_mod_date != self.draft.freeze_mod_date)
    }

    pub fn load_snapshot(
        &mut self,
        generation: u64,
        revision: u64,
        meta: MetadataDocument,
        force: bool,
    ) {
        if !force && self.bound_generation == generation && self.is_draft_dirty() {
            // Preserve user's in-progress draft and show stale-session warning banner.
            if revision != self.bound_revision {
                self.stale_warning = true;
            }
            return;
        }
        self.bound_generation = generation;
        self.bound_revision = revision;
        self.loading = false;
        self.stale_warning = false;
        self.creation_date_ui = DateFieldDraft::from_pdf_string(&meta.creation_date);
        self.mod_date_ui = DateFieldDraft::from_pdf_string(&meta.mod_date);
        self.baseline = Some(meta.clone());
        self.draft = meta;
    }
}

/// Actions emitted by the Metadata Manager modal to `RePdfApp`.
pub enum MetadataAction {
    Close,
    Reload,
    Apply(MetadataDocument),
    StripAll { scrub_trailer_id: bool },
}

/// Renders the full Metadata Manager modal when `state.open` is true.
pub fn render_metadata_modal(
    ctx: &egui::Context,
    p: ThemePalette,
    state: &mut MetadataManagerState,
    has_document: bool,
) -> Option<MetadataAction> {
    if !state.open {
        return None;
    }
    let mut action: Option<MetadataAction> = None;
    let mut open_flag = state.open;

    egui::Window::new("Document Metadata Manager")
        .open(&mut open_flag)
        .collapsible(false)
        .resizable(true)
        .default_size([680.0, 520.0])
        .min_size([540.0, 400.0])
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .frame(theme::card_frame(p, Margin::same(16)))
        .show(ctx, |ui| {
            if !has_document {
                ui.label(
                    RichText::new("Open a PDF document to inspect and modify its metadata.")
                        .color(p.text_muted),
                );
                return;
            }
            if state.loading && state.baseline.is_none() {
                ui.label(RichText::new("Reading /Info & XMP metadata…").color(p.accent_primary));
                return;
            }

            if state.stale_warning {
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(193, 95, 60, 28))
                    .stroke(Stroke::new(1.0, p.accent_primary))
                    .corner_radius(CornerRadius::same(theme::RADIUS_CONTROL))
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Document metadata changed (Undo/Redo or save). Reload to view latest.")
                                    .small()
                                    .color(p.text_ink),
                            );
                            if ui.small_button("Reload").clicked() {
                                action = Some(MetadataAction::Reload);
                            }
                        });
                    });
                ui.add_space(6.0);
            }

            // Tab Header + Privacy Audit Quick Pill
            let audit = audit_privacy_risks(&state.draft);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for (tab, label) in [
                    (MetadataTab::Info, "/Info Dictionary"),
                    (MetadataTab::Custom, "Custom Keys"),
                    (MetadataTab::RawXmp, "Raw XMP XML"),
                    (MetadataTab::PrivacyDiff, "Privacy & Diff"),
                ] {
                    if ui
                        .add(theme::mode_button(p, label, state.tab == tab))
                        .clicked()
                    {
                        state.tab = tab;
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    theme::status_pill(ui, audit.level.label(), theme::risk_color(p, audit.level));
                });
            });
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(8.0);

            let xml_validation = if state.draft.sync_info_xmp {
                Ok(())
            } else {
                validate_xml_well_formed(&state.draft.raw_xmp)
            };

            let footer_h = 44.0;
            let body_h = (ui.available_height() - footer_h).max(180.0);
            ScrollArea::vertical()
                .id_salt("metadata_modal_body")
                .max_height(body_h)
                .auto_shrink([false, false])
                .show(ui, |ui| match state.tab {
                    MetadataTab::Info => render_info_tab(ui, p, state),
                    MetadataTab::Custom => render_custom_tab(ui, p, state),
                    MetadataTab::RawXmp => render_xmp_tab(ui, p, state, &xml_validation),
                    MetadataTab::PrivacyDiff => {
                        if let Some(strip_act) = render_privacy_diff_tab(ui, p, state, &audit) {
                            action = Some(strip_act);
                        }
                    }
                });

            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);

            let diff_count = state
                .baseline
                .as_ref()
                .map(|base| diff_metadata(base, &state.draft).len())
                .unwrap_or(0);
            let flags_changed = state.baseline.as_ref().is_some_and(|b| {
                b.sync_info_xmp != state.draft.sync_info_xmp
                    || b.freeze_mod_date != state.draft.freeze_mod_date
            });
            let can_apply = (diff_count > 0 || flags_changed) && xml_validation.is_ok();

            ui.horizontal(|ui| {
                if diff_count > 0 {
                    ui.label(
                        RichText::new(format!("{diff_count} field(s) modified"))
                            .small()
                            .color(p.accent_primary),
                    );
                } else {
                    ui.label(RichText::new("No pending changes").small().color(p.text_muted));
                }

                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(can_apply, theme::primary_button("Apply Metadata"))
                        .on_hover_text("Apply changes (undoable with Ctrl+Z)")
                        .clicked()
                    {
                        let mut to_apply = state.draft.clone();
                        if to_apply.sync_info_xmp {
                            to_apply.raw_xmp = build_synced_xmp_packet(&to_apply);
                        }
                        action = Some(MetadataAction::Apply(to_apply));
                    }
                    if ui.add(theme::secondary_button(p, "Close")).clicked() {
                        action = Some(MetadataAction::Close);
                    }
                    if (diff_count > 0 || flags_changed)
                        && ui.button("Discard").clicked()
                        && let Some(base) = state.baseline.clone()
                    {
                        state.creation_date_ui = DateFieldDraft::from_pdf_string(&base.creation_date);
                        state.mod_date_ui = DateFieldDraft::from_pdf_string(&base.mod_date);
                        state.draft = base;
                        state.stale_warning = false;
                    }
                });
            });
        });

    if !open_flag {
        state.open = false;
        return Some(MetadataAction::Close);
    }
    action
}

fn render_info_tab(ui: &mut egui::Ui, p: ThemePalette, state: &mut MetadataManagerState) {
    ui.horizontal(|ui| {
        ui.checkbox(&mut state.draft.sync_info_xmp, "Sync /Info ↔ XMP stream");
        ui.add_space(14.0);
        ui.checkbox(
            &mut state.draft.freeze_mod_date,
            "Freeze / override ModDate on save",
        );
    });
    ui.add_space(8.0);

    egui::Grid::new("meta_info_grid")
        .num_columns(2)
        .spacing([12.0, 7.0])
        .show(ui, |ui| {
            let text_row = |ui: &mut egui::Ui, label: &str, val: &mut String, hint: &str| {
                ui.label(RichText::new(label).small().color(p.text_muted));
                ui.add(
                    egui::TextEdit::singleline(val)
                        .hint_text(hint)
                        .desired_width(480.0),
                );
                ui.end_row();
            };

            text_row(ui, "Title", &mut state.draft.title, "Document title");
            text_row(ui, "Author", &mut state.draft.author, "Author(s)");
            text_row(ui, "Subject", &mut state.draft.subject, "Summary or subject");
            text_row(ui, "Keywords", &mut state.draft.keywords, "Comma-separated keywords");
            text_row(ui, "Creator", &mut state.draft.creator, "Originating application");
            text_row(ui, "Producer", &mut state.draft.producer, "PDF producer software");

            // CreationDate
            ui.label(RichText::new("CreationDate").small().color(p.text_muted));
            render_date_row(
                ui,
                "meta_cdate",
                &mut state.creation_date_ui,
                &mut state.draft.creation_date,
            );
            ui.end_row();

            // ModDate
            ui.label(RichText::new("ModDate").small().color(p.text_muted));
            render_date_row(
                ui,
                "meta_mdate",
                &mut state.mod_date_ui,
                &mut state.draft.mod_date,
            );
            ui.end_row();

            // Trapped dropdown
            ui.label(RichText::new("Trapped").small().color(p.text_muted));
            egui::ComboBox::from_id_salt("meta_trapped_combo")
                .selected_text(state.draft.trapped.label())
                .show_ui(ui, |ui| {
                    for choice in [
                        TrappedValue::Unset,
                        TrappedValue::True,
                        TrappedValue::False,
                        TrappedValue::Unknown,
                    ] {
                        ui.selectable_value(&mut state.draft.trapped, choice, choice.label());
                    }
                });
            ui.end_row();

            // PDF/A identifiers
            ui.label(RichText::new("PDF/A ID").small().color(p.text_muted));
            ui.horizontal(|ui| {
                ui.label(RichText::new("Part:").small().color(p.text_muted));
                ui.add(
                    egui::TextEdit::singleline(&mut state.draft.pdfa_part)
                        .hint_text("1/2/3")
                        .desired_width(60.0),
                );
                ui.add_space(10.0);
                ui.label(RichText::new("Conformance:").small().color(p.text_muted));
                ui.add(
                    egui::TextEdit::singleline(&mut state.draft.pdfa_conformance)
                        .hint_text("A/B/U")
                        .desired_width(60.0),
                );
            });
            ui.end_row();
        });
}

fn render_date_row(
    ui: &mut egui::Ui,
    _id: &str,
    ui_draft: &mut DateFieldDraft,
    pdf_field: &mut String,
) {
    ui.horizontal(|ui| {
        let changed_txt = ui
            .add(
                egui::TextEdit::singleline(&mut ui_draft.text)
                    .hint_text("YYYY-MM-DD HH:MM:SS")
                    .desired_width(190.0),
            )
            .changed();
        let changed_tz = ui
            .add(
                egui::DragValue::new(&mut ui_draft.tz_offset_minutes)
                    .range(-840..=840)
                    .speed(15)
                    .custom_formatter(|mins, _| {
                        let m = mins.round() as i32;
                        if m == 0 {
                            "UTC".to_string()
                        } else {
                            let s = if m < 0 { '-' } else { '+' };
                            let a = m.abs();
                            format!("UTC{s}{:02}:{:02}", a / 60, a % 60)
                        }
                    }),
            )
            .changed();
        if ui.small_button("Now").clicked() {
            let now = PdfDate::now_local();
            ui_draft.text = now.to_human_string();
            ui_draft.tz_offset_minutes = now.tz_offset_minutes;
            *pdf_field = now.to_pdf_string();
        } else if ui.small_button("Clear").clicked() {
            ui_draft.text.clear();
            pdf_field.clear();
        } else if changed_txt || changed_tz {
            ui_draft.sync_into_pdf_string(pdf_field);
        }
    });
}

fn render_custom_tab(ui: &mut egui::Ui, p: ThemePalette, state: &mut MetadataManagerState) {
    ui.label(
        RichText::new("Add, rename, edit, or delete arbitrary /Info dictionary key-value pairs.")
            .small()
            .color(p.text_muted),
    );
    ui.add_space(8.0);

    let mut remove_idx = None;
    for (idx, (key, val)) in state.draft.custom_keys.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(key).desired_width(180.0));
            ui.add(egui::TextEdit::singleline(val).desired_width(360.0));
            if ui.small_button("×").on_hover_text("Remove key").clicked() {
                remove_idx = Some(idx);
            }
        });
    }
    if let Some(idx) = remove_idx {
        state.draft.custom_keys.remove(idx);
    }

    if state.draft.custom_keys.is_empty() {
        ui.label(RichText::new("No custom /Info keys defined.").small().color(p.text_muted));
    }

    ui.add_space(10.0);
    ui.separator();
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut state.new_custom_key)
                .hint_text("Key (e.g. Department)")
                .desired_width(180.0),
        );
        ui.add(
            egui::TextEdit::singleline(&mut state.new_custom_val)
                .hint_text("Value")
                .desired_width(290.0),
        );
        let can_add = !state.new_custom_key.trim().is_empty();
        if ui.add_enabled(can_add, theme::primary_button("Add Key")).clicked() {
            state.draft.custom_keys.push((
                state.new_custom_key.trim().to_string(),
                state.new_custom_val.clone(),
            ));
            state.new_custom_key.clear();
            state.new_custom_val.clear();
        }
    });
}

fn render_xmp_tab(
    ui: &mut egui::Ui,
    p: ThemePalette,
    state: &mut MetadataManagerState,
    validation: &Result<(), String>,
) {
    ui.horizontal(|ui| {
        if state.draft.sync_info_xmp {
            theme::status_pill(ui, "Auto-Synced from /Info", theme::STATUS_OK);
            if ui.small_button("Switch to Manual XML").clicked() {
                state.draft.raw_xmp = build_synced_xmp_packet(&state.draft);
                state.draft.sync_info_xmp = false;
            }
        } else {
            match validation {
                Ok(()) => theme::status_pill(ui, "Valid XML", theme::STATUS_OK),
                Err(err) => {
                    theme::status_pill(ui, "XML Error", p.accent_primary);
                    ui.label(RichText::new(err).small().color(p.accent_primary));
                }
            }
        }
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            if ui.small_button("Regenerate from /Info").clicked() {
                state.draft.raw_xmp = build_synced_xmp_packet(&state.draft);
            }
        });
    });
    ui.add_space(6.0);

    let mut preview_buf;
    let edit_target = if state.draft.sync_info_xmp {
        preview_buf = build_synced_xmp_packet(&state.draft);
        &mut preview_buf
    } else {
        &mut state.draft.raw_xmp
    };
    ui.add_enabled_ui(!state.draft.sync_info_xmp, |ui| {
        ui.add(
            egui::TextEdit::multiline(edit_target)
                .font(egui::TextStyle::Monospace)
                .desired_rows(17)
                .desired_width(f32::INFINITY),
        );
    });
}

fn render_privacy_diff_tab(
    ui: &mut egui::Ui,
    p: ThemePalette,
    state: &mut MetadataManagerState,
    audit: &repdf_core::PrivacyAuditReport,
) -> Option<MetadataAction> {
    let mut action = None;

    // Privacy Audit Card
    Frame::new()
        .fill(p.bg_chrome)
        .stroke(Stroke::new(1.0, p.border_muted))
        .corner_radius(CornerRadius::same(theme::RADIUS_PANEL))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("PRIVACY RISK AUDIT").small().strong().color(p.text_muted));
                theme::status_pill(ui, audit.level.label(), theme::risk_color(p, audit.level));
            });
            ui.add_space(6.0);
            if audit.findings.is_empty() {
                ui.label(
                    RichText::new("No identifying /Info, XMP, /PieceInfo, or trailer /ID fields detected.")
                        .small()
                        .color(theme::STATUS_OK),
                );
            } else {
                for finding in &audit.findings {
                    ui.label(RichText::new(format!("• {finding}")).small().color(p.text_ink));
                }
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui
                    .add(theme::primary_button("Strip All Metadata"))
                    .on_hover_text("Removes /Info, Catalog /Metadata, /PieceInfo, and optional trailer /ID (undoable)")
                    .clicked()
                {
                    action = Some(MetadataAction::StripAll {
                        scrub_trailer_id: state.scrub_trailer_id,
                    });
                }
                ui.add_space(8.0);
                ui.checkbox(&mut state.scrub_trailer_id, "Scrub trailer /ID hashes");
            });
        });

    ui.add_space(12.0);
    ui.label(RichText::new("PENDING DIFF PREVIEW").small().strong().color(p.text_muted));
    ui.add_space(4.0);

    let diffs = state
        .baseline
        .as_ref()
        .map(|base| diff_metadata(base, &state.draft))
        .unwrap_or_default();

    if diffs.is_empty() {
        ui.label(
            RichText::new("No edits pending compared to the current document state.")
                .small()
                .color(p.text_muted),
        );
    } else {
        for d in diffs {
            ui.horizontal(|ui| {
                let (tag, col) = match d.kind {
                    DiffKind::Added => ("+ ADDED", theme::STATUS_OK),
                    DiffKind::Modified => ("~ EDIT", theme::STATUS_WARN),
                    DiffKind::Deleted => ("− DEL", p.accent_primary),
                };
                theme::status_pill(ui, tag, col);
                ui.label(RichText::new(&d.field).small().strong().color(p.text_ink));
                let summary = match d.kind {
                    DiffKind::Added => format!("→ \"{}\"", d.after),
                    DiffKind::Deleted => format!("\"{}\" → (removed)", d.before),
                    DiffKind::Modified => format!("\"{}\" → \"{}\"", d.before, d.after),
                };
                ui.label(RichText::new(summary).small().color(p.text_muted));
            });
        }
    }

    action
}
