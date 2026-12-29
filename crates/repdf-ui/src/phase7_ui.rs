//! Phase 7 UI panels and modals: Security (AES-256 / AES-128 / RC4-128 password & permissions),
//! Optional Content Layers (`OCG`), Embedded Attachments, Digital Signature inspection, and
//! Batch / Pattern Redaction with post-redaction verification report.

use crate::theme::ThemePalette;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea,
    Stroke, Vec2,
};
use repdf_core::{
    AttachmentInfo, DigitalSignatureInfo, EncryptionMode, LayerInfo, RedactPatternKind,
    RedactionVerificationReport, SecuritySettings, SecuritySummary,
};

/// Active tab inside the Security & Document Data modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase7ModalTab {
    #[default]
    Security,
    Layers,
    Attachments,
    Signatures,
    BatchRedact,
}

impl Phase7ModalTab {
    pub const ALL: [Self; 5] = [
        Self::Security,
        Self::Layers,
        Self::Attachments,
        Self::Signatures,
        Self::BatchRedact,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Security => "Security",
            Self::Layers => "Layers",
            Self::Attachments => "Attachments",
            Self::Signatures => "Signatures",
            Self::BatchRedact => "Batch Redact",
        }
    }
}

/// Actions dispatched by Phase 7 widgets back to `RePdfApp`.
pub enum Phase7Action {
    Refresh,
    ApplySecurity(SecuritySettings),
    RemoveSecurity(String),
    SaveNow,
    ToggleLayer { id: (u32, u16), visible: bool },
    AddAttachmentPickFile,
    ExtractAttachmentPickDest(String),
    DeleteAttachment(String),
    RunBatchRedact {
        patterns: Vec<RedactPatternKind>,
        custom_words: Vec<String>,
        fill_rgb: [u8; 3],
    },
}

/// UI state owned by `RePdfApp` for Phase 7 features.
pub struct Phase7UiState {
    pub open: bool,
    pub active_tab: Phase7ModalTab,
    pub security_summary: SecuritySummary,
    pub layers: Vec<LayerInfo>,
    pub attachments: Vec<AttachmentInfo>,
    pub signatures: Vec<DigitalSignatureInfo>,
    pub sec_user_pw: String,
    pub sec_owner_pw: String,
    pub sec_show_passwords: bool,
    pub sec_mode: EncryptionMode,
    pub sec_can_print: bool,
    pub sec_can_modify: bool,
    pub sec_can_copy: bool,
    pub sec_can_annotate: bool,
    pub sec_can_fill_forms: bool,
    pub sec_can_assemble: bool,
    pub remove_pw_input: String,
    pub pattern_email: bool,
    pub pattern_phone: bool,
    pub pattern_ssn: bool,
    pub pattern_card: bool,
    pub pattern_url: bool,
    pub pattern_ip: bool,
    pub custom_words_input: String,
    pub last_verify_report: Option<RedactionVerificationReport>,
}

impl Default for Phase7UiState {
    fn default() -> Self {
        Self {
            open: false,
            active_tab: Phase7ModalTab::Security,
            security_summary: SecuritySummary::default(),
            layers: Vec::new(),
            attachments: Vec::new(),
            signatures: Vec::new(),
            sec_user_pw: String::new(),
            sec_owner_pw: String::new(),
            sec_show_passwords: false,
            sec_mode: EncryptionMode::Aes256,
            sec_can_print: true,
            sec_can_modify: true,
            sec_can_copy: true,
            sec_can_annotate: true,
            sec_can_fill_forms: true,
            sec_can_assemble: true,
            remove_pw_input: String::new(),
            pattern_email: true,
            pattern_phone: false,
            pattern_ssn: true,
            pattern_card: false,
            pattern_url: false,
            pattern_ip: false,
            custom_words_input: String::new(),
            last_verify_report: None,
        }
    }
}

impl Phase7UiState {
    pub fn selected_patterns(&self) -> Vec<RedactPatternKind> {
        let mut out = Vec::new();
        if self.pattern_email {
            out.push(RedactPatternKind::Email);
        }
        if self.pattern_phone {
            out.push(RedactPatternKind::Phone);
        }
        if self.pattern_ssn {
            out.push(RedactPatternKind::Ssn);
        }
        if self.pattern_card {
            out.push(RedactPatternKind::CreditCard);
        }
        if self.pattern_url {
            out.push(RedactPatternKind::Url);
        }
        if self.pattern_ip {
            out.push(RedactPatternKind::Ipv4);
        }
        out
    }

    pub fn custom_words(&self) -> Vec<String> {
        self.custom_words_input
            .split([',', '\n', ';'])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }
}

/// Renders the tabbed Phase 7 Security / Layers / Attachments / Signatures / Batch Redact modal.
pub fn render_phase7_modal(
    ctx: &egui::Context,
    p: ThemePalette,
    state: &mut Phase7UiState,
    has_doc: bool,
) -> Option<Phase7Action> {
    if !state.open {
        return None;
    }
    let mut action = None;
    let mut close_req = false;

    egui::Window::new("Protect, Layers & Attachments")
        .id(egui::Id::unique("repdf_phase7_modal"))
        .collapsible(false)
        .resizable(true)
        .default_size(Vec2::new(560.0, 440.0))
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .frame(
            Frame::new()
                .fill(p.surface_elevated)
                .stroke(Stroke::new(1.0, p.border_muted))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(14)),
        )
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                for tab in Phase7ModalTab::ALL {
                    let active = state.active_tab == tab;
                    if ui
                        .selectable_label(active, RichText::new(tab.label()).strong())
                        .clicked()
                    {
                        state.active_tab = tab;
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("Close").clicked() {
                        close_req = true;
                    }
                    if has_doc && ui.small_button("Refresh").clicked() {
                        action = Some(Phase7Action::Refresh);
                    }
                });
            });
            ui.separator();

            if !has_doc {
                ui.label(RichText::new("Open a PDF to inspect security, layers, attachments, or signatures.").color(p.text_muted));
                return;
            }

            ScrollArea::vertical()
                .id_salt("repdf_phase7_scroll")
                .show(ui, |ui| match state.active_tab {
                    Phase7ModalTab::Security => {
                        let s = &state.security_summary;
                        ui.label(
                            RichText::new(format!(
                                "Status: {}",
                                if s.is_encrypted {
                                    format!("Encrypted ({})", s.cipher_label)
                                } else {
                                    "Unencrypted".to_string()
                                }
                            ))
                            .strong()
                            .color(if s.is_encrypted {
                                p.accent_primary
                            } else {
                                p.text_ink
                            }),
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.label("Cipher:");
                            for mode in EncryptionMode::ALL {
                                ui.radio_value(&mut state.sec_mode, mode, mode.label());
                            }
                        });
                        ui.add_space(4.0);
                        egui::Grid::new("sec_pw_grid").num_columns(2).show(ui, |ui| {
                            ui.label("User password (to open):");
                            ui.add(
                                egui::TextEdit::singleline(&mut state.sec_user_pw)
                                    .password(!state.sec_show_passwords)
                                    .desired_width(220.0),
                            );
                            ui.end_row();
                            ui.label("Owner password (permissions):");
                            ui.add(
                                egui::TextEdit::singleline(&mut state.sec_owner_pw)
                                    .password(!state.sec_show_passwords)
                                    .desired_width(220.0),
                            );
                            ui.end_row();
                        });
                        ui.checkbox(&mut state.sec_show_passwords, "Show passwords");
                        ui.add_space(6.0);
                        ui.label(RichText::new("Permissions").small().strong().color(p.text_muted));
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(&mut state.sec_can_print, "Print");
                            ui.checkbox(&mut state.sec_can_modify, "Modify");
                            ui.checkbox(&mut state.sec_can_copy, "Copy text");
                            ui.checkbox(&mut state.sec_can_annotate, "Annotate");
                            ui.checkbox(&mut state.sec_can_fill_forms, "Fill forms");
                            ui.checkbox(&mut state.sec_can_assemble, "Assemble pages");
                        });
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Apply Password & Encrypt").color(Color32::WHITE),
                                    )
                                    .fill(p.accent_primary),
                                )
                                .clicked()
                            {
                                action = Some(Phase7Action::ApplySecurity(SecuritySettings {
                                    user_password: state.sec_user_pw.clone(),
                                    owner_password: state.sec_owner_pw.clone(),
                                    mode: state.sec_mode,
                                    can_print: state.sec_can_print,
                                    can_modify: state.sec_can_modify,
                                    can_copy: state.sec_can_copy,
                                    can_annotate: state.sec_can_annotate,
                                    can_fill_forms: state.sec_can_fill_forms,
                                    can_assemble: state.sec_can_assemble,
                                }));
                            }
                            if s.is_encrypted && ui.button("Save Locked PDF (Ctrl+S)").clicked() {
                                action = Some(Phase7Action::SaveNow);
                            }
                        });
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Tip: Apply password protection as your final edit, then click Save or Save As to write the encrypted PDF to disk.")
                                .small()
                                .color(p.text_muted),
                        );

                        if s.is_encrypted {
                            ui.add_space(12.0);
                            ui.separator();
                            ui.label(RichText::new("Remove Security").strong());
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut state.remove_pw_input)
                                        .password(true)
                                        .hint_text("Owner or user password")
                                        .desired_width(200.0),
                                );
                                if ui.button("Remove Encryption").clicked() {
                                    action = Some(Phase7Action::RemoveSecurity(
                                        state.remove_pw_input.clone(),
                                    ));
                                }
                            });
                        }
                    }
                    Phase7ModalTab::Layers => {
                        if state.layers.is_empty() {
                            ui.label(
                                RichText::new("This document has no Optional Content layers (OCGs).")
                                    .color(p.text_muted),
                            );
                        } else {
                            for layer in state.layers.clone() {
                                let mut vis = layer.visible;
                                ui.horizontal(|ui| {
                                    let resp = ui.add_enabled(
                                        !layer.locked,
                                        egui::Checkbox::new(&mut vis, &layer.name),
                                    );
                                    if resp.changed() {
                                        action = Some(Phase7Action::ToggleLayer {
                                            id: (layer.id_num, layer.gen_num),
                                            visible: vis,
                                        });
                                    }
                                    if layer.locked {
                                        ui.label(
                                            RichText::new("(locked)").small().color(p.text_muted),
                                        );
                                    }
                                });
                            }
                        }
                    }
                    Phase7ModalTab::Attachments => {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Attach File…").color(Color32::WHITE),
                                )
                                .fill(p.accent_primary),
                            )
                            .clicked()
                        {
                            action = Some(Phase7Action::AddAttachmentPickFile);
                        }
                        ui.add_space(8.0);
                        if state.attachments.is_empty() {
                            ui.label(
                                RichText::new("No embedded files in this PDF.").color(p.text_muted),
                            );
                        } else {
                            for att in state.attachments.clone() {
                                Frame::new()
                                    .fill(p.bg_chrome)
                                    .stroke(Stroke::new(1.0, p.border_muted))
                                    .corner_radius(CornerRadius::same(4))
                                    .inner_margin(Margin::same(8))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.vertical(|ui| {
                                                ui.label(
                                                    RichText::new(&att.name).strong().color(p.text_ink),
                                                );
                                                ui.label(
                                                    RichText::new(format!("{} bytes", att.size_bytes))
                                                        .small()
                                                        .color(p.text_muted),
                                                );
                                            });
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    if ui.small_button("Delete").clicked() {
                                                        action = Some(
                                                            Phase7Action::DeleteAttachment(att.name.clone()),
                                                        );
                                                    }
                                                    if ui.small_button("Save As…").clicked() {
                                                        action = Some(
                                                            Phase7Action::ExtractAttachmentPickDest(
                                                                att.name.clone(),
                                                            ),
                                                        );
                                                    }
                                                },
                                            );
                                        });
                                    });
                                ui.add_space(4.0);
                            }
                        }
                    }
                    Phase7ModalTab::Signatures => {
                        if state.signatures.is_empty() {
                            ui.label(
                                RichText::new("No digital signature fields (`/FT /Sig`) found.")
                                    .color(p.text_muted),
                            );
                        } else {
                            for sig in &state.signatures {
                                Frame::new()
                                    .fill(p.bg_chrome)
                                    .stroke(Stroke::new(1.0, p.border_muted))
                                    .corner_radius(CornerRadius::same(4))
                                    .inner_margin(Margin::same(8))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(format!("Field: {}", sig.field_name))
                                                .strong()
                                                .color(p.text_ink),
                                        );
                                        if let Some(ref s) = sig.signer {
                                            ui.label(format!("Signer: {s}"));
                                        }
                                        if let Some(ref r) = sig.reason {
                                            ui.label(format!("Reason: {r}"));
                                        }
                                        if let Some(ref m) = sig.signing_time {
                                            ui.label(format!("Date: {m}"));
                                        }
                                        let status = if sig.byte_range_valid && sig.has_contents_blob {
                                            if sig.covers_whole_file {
                                                "ByteRange valid (covers full file)"
                                            } else {
                                                "ByteRange valid (incremental updates follow)"
                                            }
                                        } else {
                                            "Unsigned or invalid ByteRange"
                                        };
                                        ui.label(
                                            RichText::new(status)
                                                .small()
                                                .color(p.accent_primary),
                                        );
                                    });
                                ui.add_space(4.0);
                            }
                        }
                    }
                    Phase7ModalTab::BatchRedact => {
                        ui.label(
                            RichText::new(
                                "Scan all pages for sensitive patterns/words and permanently purge matching glyphs from PDF content streams.",
                            )
                            .small()
                            .color(p.text_muted),
                        );
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(&mut state.pattern_email, "Emails");
                            ui.checkbox(&mut state.pattern_phone, "Phones");
                            ui.checkbox(&mut state.pattern_ssn, "SSNs");
                            ui.checkbox(&mut state.pattern_card, "Card #s");
                            ui.checkbox(&mut state.pattern_url, "URLs");
                            ui.checkbox(&mut state.pattern_ip, "IPv4");
                        });
                        ui.add_space(6.0);
                        ui.label("Custom words / phrases (comma or newline separated):");
                        ui.add(
                            egui::TextEdit::multiline(&mut state.custom_words_input)
                                .desired_rows(3)
                                .desired_width(f32::INFINITY),
                        );
                        ui.add_space(8.0);
                        let pats = state.selected_patterns();
                        let words = state.custom_words();
                        let can_run = !pats.is_empty() || !words.is_empty();
                        if ui
                            .add_enabled(
                                can_run,
                                egui::Button::new(
                                    RichText::new("Scan, Redact & Verify All Pages")
                                        .color(Color32::WHITE),
                                )
                                .fill(p.accent_primary),
                            )
                            .clicked()
                        {
                            action = Some(Phase7Action::RunBatchRedact {
                                patterns: pats,
                                custom_words: words,
                                fill_rgb: [0, 0, 0],
                            });
                        }
                        if let Some(ref rep) = state.last_verify_report {
                            ui.add_space(8.0);
                            let msg = if rep.total_checked == 0 {
                                "No matching sensitive terms found.".to_string()
                            } else if rep.is_clean() {
                                format!(
                                    "Verified clean: 0 leaks across {} term(s).",
                                    rep.total_checked
                                )
                            } else {
                                format!(
                                    "Warning: {} term(s) still detected: {}",
                                    rep.leaked_terms.len(),
                                    rep.leaked_terms.join(", ")
                                )
                            };
                            ui.label(RichText::new(msg).strong().color(p.accent_primary));
                        }
                    }
                });
        });

    if close_req {
        state.open = false;
    }
    action
}
