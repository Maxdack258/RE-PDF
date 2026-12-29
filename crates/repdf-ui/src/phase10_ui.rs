//! Phase 10 UI modal: **Accessibility Checker & Basic Tagging** plus
//! **Persistent Preferences** (`%APPDATA%\RE-PDF\prefs.ini`).

use crate::theme::ThemePalette;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea,
    Stroke, Vec2,
};
use repdf_core::{A11ySeverity, AccessibilityReport, AppPreferences};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase10ModalTab {
    #[default]
    Accessibility,
    Preferences,
}

pub enum Phase10Action {
    RefreshA11y,
    ApplyA11yFixes {
        title: Option<String>,
        language: Option<String>,
        mark_tagged: bool,
        set_tab_order: bool,
        figure_alt: Option<String>,
    },
    SavePreferences(AppPreferences),
}

pub struct Phase10UiState {
    pub open: bool,
    pub active_tab: Phase10ModalTab,
    pub a11y_report: Option<AccessibilityReport>,
    pub fix_title: String,
    pub fix_lang: String,
    pub fix_mark_tagged: bool,
    pub fix_tab_order: bool,
    pub fix_figure_alt: String,
    pub prefs: AppPreferences,
}

impl Phase10UiState {
    pub fn with_preferences(prefs: AppPreferences) -> Self {
        Self {
            open: false,
            active_tab: Phase10ModalTab::Accessibility,
            a11y_report: None,
            fix_title: String::new(),
            fix_lang: "en-US".to_string(),
            fix_mark_tagged: true,
            fix_tab_order: true,
            fix_figure_alt: String::new(),
            prefs,
        }
    }
}

pub fn render_phase10_modal(
    ctx: &egui::Context,
    p: ThemePalette,
    state: &mut Phase10UiState,
    has_doc: bool,
) -> Option<Phase10Action> {
    if !state.open {
        return None;
    }

    let mut action = None;
    let mut close_req = false;

    egui::Window::new("Accessibility & Preferences")
        .id(egui::Id::unique("repdf_phase10_modal"))
        .collapsible(false)
        .resizable(true)
        .default_size(Vec2::new(620.0, 480.0))
        .max_width(820.0)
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
                for (tab, label) in [
                    (Phase10ModalTab::Accessibility, "Accessibility"),
                    (Phase10ModalTab::Preferences, "Preferences"),
                ] {
                    let sel = state.active_tab == tab;
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(label).color(if sel { Color32::WHITE } else { p.text_ink }),
                            )
                            .fill(if sel { p.accent_primary } else { p.bg_chrome }),
                        )
                        .clicked()
                    {
                        state.active_tab = tab;
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        close_req = true;
                    }
                    if has_doc && state.active_tab == Phase10ModalTab::Accessibility && ui.button("Re-check").clicked() {
                        action = Some(Phase10Action::RefreshA11y);
                    }
                });
            });
            ui.separator();

            ScrollArea::vertical()
                .id_salt("phase10_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| match state.active_tab {
                    Phase10ModalTab::Accessibility => {
                        if !has_doc {
                            ui.label(RichText::new("Open a PDF to run Accessibility checks.").color(p.text_muted));
                            return;
                        }
                        if let Some(ref rep) = state.a11y_report {
                            ui.label(RichText::new("Checks").strong().color(p.text_ink));
                            for chk in &rep.checks {
                                let (mark, col) = match chk.severity {
                                    A11ySeverity::Pass => ("✓", Color32::from_rgb(66, 168, 108)),
                                    A11ySeverity::Warning => ("!", Color32::from_rgb(212, 148, 42)),
                                    A11ySeverity::Error => ("✕", Color32::from_rgb(208, 72, 72)),
                                };
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(mark).strong().color(col));
                                    ui.label(RichText::new(chk.label).strong().color(p.text_ink));
                                    ui.label(RichText::new(&chk.detail).small().color(p.text_muted));
                                });
                            }
                            if !rep.tag_nodes.is_empty() {
                                ui.add_space(6.0);
                                ui.label(RichText::new(format!("Tag Tree ({} nodes)", rep.tag_nodes.len())).strong().color(p.text_ink));
                                for node in rep.tag_nodes.iter().take(24) {
                                    let indent = "  ".repeat(node.depth.min(6));
                                    let alt = node
                                        .alt_text
                                        .as_deref()
                                        .map(|a| format!(" — Alt: \"{a}\""))
                                        .unwrap_or_default();
                                    ui.label(
                                        RichText::new(format!("{indent}<{}>{alt}", node.tag))
                                            .small()
                                            .color(p.text_muted),
                                    );
                                }
                            }
                        } else {
                            ui.label(RichText::new("Click Re-check to inspect accessibility.").color(p.text_muted));
                        }

                        ui.separator();
                        ui.label(RichText::new("Quick Fixes (undoable)").strong().color(p.text_ink));
                        egui::Grid::new("a11y_fix_grid").num_columns(2).show(ui, |ui| {
                            ui.label("Document Title:");
                            ui.add(egui::TextEdit::singleline(&mut state.fix_title).hint_text("Keep existing").desired_width(240.0));
                            ui.end_row();
                            ui.label("Language (/Lang):");
                            ui.add(egui::TextEdit::singleline(&mut state.fix_lang).hint_text("e.g. en-US").desired_width(120.0));
                            ui.end_row();
                            ui.label("Add Figure Alt text:");
                            ui.add(egui::TextEdit::singleline(&mut state.fix_figure_alt).hint_text("Optional description").desired_width(240.0));
                            ui.end_row();
                        });
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut state.fix_mark_tagged, "Mark as Tagged (/StructTreeRoot)");
                            ui.checkbox(&mut state.fix_tab_order, "Set /Tabs /S on all pages");
                        });
                        ui.add_space(6.0);
                        if ui
                            .add(
                                egui::Button::new(RichText::new("Apply Accessibility Fixes").color(Color32::WHITE))
                                    .fill(p.accent_primary),
                            )
                            .clicked()
                        {
                            action = Some(Phase10Action::ApplyA11yFixes {
                                title: (!state.fix_title.trim().is_empty()).then(|| state.fix_title.clone()),
                                language: (!state.fix_lang.trim().is_empty()).then(|| state.fix_lang.clone()),
                                mark_tagged: state.fix_mark_tagged,
                                set_tab_order: state.fix_tab_order,
                                figure_alt: (!state.fix_figure_alt.trim().is_empty()).then(|| state.fix_figure_alt.clone()),
                            });
                        }
                    }
                    Phase10ModalTab::Preferences => {
                        let prefs_hint = if cfg!(target_os = "macos") {
                            "Saved automatically to ~/Library/Application Support/RE-PDF/prefs.ini"
                        } else if cfg!(target_os = "windows") {
                            "Saved automatically to %APPDATA%\\RE-PDF\\prefs.ini"
                        } else {
                            "Saved automatically to ~/.config/re-pdf/prefs.ini"
                        };
                        ui.label(
                            RichText::new(prefs_hint)
                                .small()
                                .color(p.text_muted),
                        );
                        ui.add_space(6.0);
                        ui.checkbox(&mut state.prefs.dark_mode, "Default to dark-grey theme");
                        ui.horizontal(|ui| {
                            ui.label("Default view layout:");
                            for (id, label) in [
                                ("continuous", "Continuous"),
                                ("single", "Single"),
                                ("twoup", "Two-Up"),
                            ] {
                                if ui.selectable_label(state.prefs.default_layout == id, label).clicked() {
                                    state.prefs.default_layout = id.to_string();
                                }
                            }
                        });
                        ui.add(
                            egui::Slider::new(&mut state.prefs.default_thumb_scale, 0.5..=1.5)
                                .text("Default thumbnail zoom"),
                        );
                        ui.add(
                            egui::Slider::new(&mut state.prefs.recovery_interval_secs, 10..=300)
                                .text("Crash-recovery interval")
                                .suffix(" s"),
                        );
                        ui.horizontal(|ui| {
                            ui.label("Default Draw/Annot color:");
                            ui.color_edit_button_srgb(&mut state.prefs.default_annot_color);
                            ui.label("Width:");
                            ui.add(
                                egui::DragValue::new(&mut state.prefs.default_stroke_pt)
                                    .range(0.5..=24.0)
                                    .suffix(" pt"),
                            );
                        });
                        ui.horizontal(|ui| {
                            ui.label("Default text font:");
                            ui.add(egui::TextEdit::singleline(&mut state.prefs.default_font_family).desired_width(180.0));
                        });
                        ui.separator();
                        ui.label(RichText::new("Shortcut Labels (Reference)").small().strong().color(p.text_muted));
                        egui::Grid::new("pref_keys_grid").num_columns(2).show(ui, |ui| {
                            ui.label("Save:");
                            ui.add(egui::TextEdit::singleline(&mut state.prefs.shortcut_save).desired_width(120.0));
                            ui.end_row();
                            ui.label("Open:");
                            ui.add(egui::TextEdit::singleline(&mut state.prefs.shortcut_open).desired_width(120.0));
                            ui.end_row();
                            ui.label("Find:");
                            ui.add(egui::TextEdit::singleline(&mut state.prefs.shortcut_find).desired_width(120.0));
                            ui.end_row();
                        });
                        ui.add_space(10.0);
                        if ui
                            .add(
                                egui::Button::new(RichText::new("Save & Apply Preferences").color(Color32::WHITE))
                                    .fill(p.accent_primary),
                            )
                            .clicked()
                        {
                            action = Some(Phase10Action::SavePreferences(state.prefs.clone()));
                        }
                    }
                });
        });

    if close_req {
        state.open = false;
    }
    action
}
