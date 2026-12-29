//! Phase 6 UI components: multi-document tab strip, find bar (`Ctrl+F`),
//! nested bookmarks panel, command palette (`Ctrl+K`), crash-recovery prompt,
//! and unsaved-changes close confirmation modal.

use crate::theme::ThemePalette;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Key, Layout, Margin, Rect, RichText,
    ScrollArea, Sense, Stroke, Vec2,
};
use repdf_core::{
    BookmarkNode, FilteredBookmark, PaletteCommand, RecoveryEntry, SearchHit, ViewLayout,
    filter_bookmarks, filter_palette_commands,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Snapshot of an inactive open tab so switching tabs preserves state and edits.
#[derive(Clone)]
pub struct TabRecord {
    pub id: u64,
    pub display_name: String,
    pub file_path: Option<PathBuf>,
    pub bytes_snapshot: Option<Arc<[u8]>>,
    pub recovery_id: String,
    pub dirty: bool,
    pub active_page: usize,
    pub zoom: f32,
    pub view_layout: ViewLayout,
    pub bookmarks: Vec<BookmarkNode>,
    pub page_labels: Vec<String>,
}

/// Previously closed tab entry available for `Reopen Closed Tab` (`Ctrl+Shift+T`).
#[derive(Clone)]
pub struct ClosedTab {
    pub display_name: String,
    pub file_path: Option<PathBuf>,
    pub bytes_snapshot: Option<Arc<[u8]>>,
}

/// Which view is currently shown inside the collapsible left rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LeftRailTab {
    #[default]
    Thumbnails,
    Bookmarks,
}

/// Pending unsaved-changes confirmation target.
#[derive(Debug, Clone)]
pub enum CloseConfirmTarget {
    CloseTab(u64),
    QuitApp,
}

/// Actions emitted from Phase 6 widgets back to `RePdfApp`.
pub enum Phase6Action {
    SwitchTab(u64),
    CloseTab(u64),
    ReopenClosedTab,
    RevealFile(PathBuf),
    RunSearch { query: String, case_sensitive: bool },
    ClearSearch,
    StepSearch(i32),
    JumpToPage(usize),
    ExecuteCommand(&'static str),
    RecoverSnapshot(RecoveryEntry),
    DiscardRecovery(RecoveryEntry),
    DismissRecoveryModal,
    ConfirmSaveThenClose(CloseConfirmTarget),
    ConfirmDiscardThenClose(CloseConfirmTarget),
    CancelCloseConfirm,
}

/// Combined UI state owned by `RePdfApp` for Phase 6 features.
pub struct Phase6UiState {
    pub tabs: Vec<TabRecord>,
    pub active_tab_id: Option<u64>,
    pub next_tab_id: u64,
    pub closed_tabs: Vec<ClosedTab>,
    pub left_rail_tab: LeftRailTab,
    pub bookmark_filter: String,
    pub view_layout: ViewLayout,
    pub read_mode: bool,
    pub find_open: bool,
    pub find_focus_needed: bool,
    pub find_query: String,
    pub find_case_sensitive: bool,
    pub last_searched_query: String,
    pub last_searched_case: bool,
    pub search_hits: Vec<SearchHit>,
    pub active_hit_index: Option<usize>,
    pub palette_open: bool,
    pub palette_focus_needed: bool,
    pub palette_query: String,
    pub palette_selected: usize,
    pub recovery_entries: Vec<RecoveryEntry>,
    pub recovery_modal_open: bool,
    pub close_confirm: Option<CloseConfirmTarget>,
    pub pending_tab_switch: Option<u64>,
    pub pending_tab_close: Option<u64>,
    pub pending_quit_after_save: bool,
    pub pending_snapshot_request_id: u64,
    pub autosave_snapshot_req_id: Option<u64>,
    pub tab_switch_snapshot_req_id: Option<u64>,
    pub last_autosave_at: std::time::Instant,
}

impl Default for Phase6UiState {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            active_tab_id: None,
            next_tab_id: 1,
            closed_tabs: Vec::new(),
            left_rail_tab: LeftRailTab::Thumbnails,
            bookmark_filter: String::new(),
            view_layout: ViewLayout::Continuous,
            read_mode: false,
            find_open: false,
            find_focus_needed: false,
            find_query: String::new(),
            find_case_sensitive: false,
            last_searched_query: String::new(),
            last_searched_case: false,
            search_hits: Vec::new(),
            active_hit_index: None,
            palette_open: false,
            palette_focus_needed: false,
            palette_query: String::new(),
            palette_selected: 0,
            recovery_entries: Vec::new(),
            recovery_modal_open: false,
            close_confirm: None,
            pending_tab_switch: None,
            pending_tab_close: None,
            pending_quit_after_save: false,
            pending_snapshot_request_id: 1,
            autosave_snapshot_req_id: None,
            tab_switch_snapshot_req_id: None,
            last_autosave_at: std::time::Instant::now(),
        }
    }
}

impl Phase6UiState {
    pub fn alloc_tab_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        id
    }

    pub fn alloc_snapshot_req(&mut self) -> u64 {
        let id = self.pending_snapshot_request_id;
        self.pending_snapshot_request_id += 1;
        id
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut TabRecord> {
        let active = self.active_tab_id?;
        self.tabs.iter_mut().find(|t| t.id == active)
    }

    pub fn active_tab(&self) -> Option<&TabRecord> {
        let active = self.active_tab_id?;
        self.tabs.iter().find(|t| t.id == active)
    }

    pub fn label_for_page(&self, page_index: usize) -> String {
        self.active_tab()
            .and_then(|t| t.page_labels.get(page_index))
            .cloned()
            .unwrap_or_else(|| (page_index + 1).to_string())
    }
}

/// Reveals `path` in Windows Explorer (Windows), Finder (macOS), or the default file manager.
pub fn reveal_in_explorer(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer.exe")
            .arg(format!("/select,{}", path.display()))
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn();
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(parent) = path.parent() {
            let _ = std::process::Command::new("xdg-open").arg(parent).spawn();
        }
    }
}

/// Renders the horizontal multi-document tab strip directly beneath the toolbar.
pub fn render_tab_strip(
    ui: &mut egui::Ui,
    state: &Phase6UiState,
    palette: &ThemePalette,
) -> Vec<Phase6Action> {
    let mut actions = Vec::new();
    if state.tabs.is_empty() {
        return actions;
    }
    Frame::new()
        .fill(palette.bg_chrome)
        .inner_margin(Margin::symmetric(8, 3))
        .stroke(Stroke::new(1.0, palette.border_muted))
        .show(ui, |ui| {
            ScrollArea::horizontal()
                .id_salt("repdf_tab_strip_scroll")
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);
                        for tab in &state.tabs {
                            let is_active = Some(tab.id) == state.active_tab_id;
                            let title = if tab.dirty {
                                format!("• {}", tab.display_name)
                            } else {
                                tab.display_name.clone()
                            };
                            let fill = if is_active {
                                palette.surface_elevated
                            } else {
                                Color32::TRANSPARENT
                            };
                            let border = if is_active {
                                Stroke::new(1.0, palette.accent_primary)
                            } else {
                                Stroke::new(1.0, palette.border_muted)
                            };
                            let text_color = if is_active {
                                palette.text_ink
                            } else {
                                palette.text_muted
                            };

                            let resp = Frame::new()
                                .fill(fill)
                                .stroke(border)
                                .corner_radius(CornerRadius::same(4))
                                .inner_margin(Margin::symmetric(8, 3))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        let label_resp = ui.add(
                                            egui::Label::new(
                                                RichText::new(title).size(11.5).color(text_color),
                                            )
                                            .sense(Sense::click()),
                                        );
                                        if label_resp.clicked() && !is_active {
                                            actions.push(Phase6Action::SwitchTab(tab.id));
                                        }
                                        let close_btn = ui.add(
                                            egui::Button::new(
                                                RichText::new("×").size(12.0).color(text_color),
                                            )
                                            .frame(false)
                                            .min_size(Vec2::new(16.0, 16.0)),
                                        );
                                        if close_btn.clicked() {
                                            actions.push(Phase6Action::CloseTab(tab.id));
                                        }
                                    });
                                })
                                .response;

                            resp.context_menu(|ui| {
                                if ui.button("Close Tab").clicked() {
                                    actions.push(Phase6Action::CloseTab(tab.id));
                                    ui.close();
                                }
                                let can_reopen = !state.closed_tabs.is_empty();
                                if ui
                                    .add_enabled(can_reopen, egui::Button::new("Reopen Closed Tab"))
                                    .clicked()
                                {
                                    actions.push(Phase6Action::ReopenClosedTab);
                                    ui.close();
                                }
                                let reveal_lbl = if cfg!(target_os = "macos") {
                                    "Reveal in Finder"
                                } else {
                                    "Reveal in File Explorer"
                                };
                                if let Some(ref p) = tab.file_path
                                    && ui.button(reveal_lbl).clicked()
                                {
                                    actions.push(Phase6Action::RevealFile(p.clone()));
                                    ui.close();
                                }
                            });
                        }
                    });
                });
        });
    actions
}

/// Renders the compact `Ctrl+F` Find bar overlay aligned to the top-right of the canvas.
pub fn render_find_bar(
    ctx: &egui::Context,
    anchor_rect: Rect,
    state: &mut Phase6UiState,
    palette: &ThemePalette,
) -> Vec<Phase6Action> {
    let mut actions = Vec::new();
    if !state.find_open {
        return actions;
    }
    let width = 370.0_f32.min((anchor_rect.width() - 24.0).max(240.0));
    let pos = egui::pos2(anchor_rect.right() - width - 16.0, anchor_rect.top() + 10.0);

    egui::Area::new(egui::Id::unique("repdf_find_bar"))
        .fixed_pos(pos)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            Frame::new()
                .fill(palette.surface_elevated)
                .stroke(Stroke::new(1.0, palette.border_muted))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.set_width(width - 16.0);
                    ui.horizontal(|ui| {
                        let te = ui.add(
                            egui::TextEdit::singleline(&mut state.find_query)
                                .hint_text("Find in document…")
                                .desired_width(155.0),
                        );
                        if state.find_focus_needed {
                            te.request_focus();
                            state.find_focus_needed = false;
                        }
                        let enter_pressed = te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        if enter_pressed {
                            let step = if ui.input(|i| i.modifiers.shift) { -1 } else { 1 };
                            if state.find_query == state.last_searched_query
                                && state.find_case_sensitive == state.last_searched_case
                            {
                                actions.push(Phase6Action::StepSearch(step));
                            } else {
                                actions.push(Phase6Action::RunSearch {
                                    query: state.find_query.clone(),
                                    case_sensitive: state.find_case_sensitive,
                                });
                            }
                            te.request_focus();
                        }

                        if state.find_query != state.last_searched_query
                            || state.find_case_sensitive != state.last_searched_case
                        {
                            state.last_searched_query = state.find_query.clone();
                            state.last_searched_case = state.find_case_sensitive;
                            if state.find_query.trim().is_empty() {
                                actions.push(Phase6Action::ClearSearch);
                            } else {
                                actions.push(Phase6Action::RunSearch {
                                    query: state.find_query.clone(),
                                    case_sensitive: state.find_case_sensitive,
                                });
                            }
                        }

                        let aa_fill = if state.find_case_sensitive {
                            palette.accent_primary
                        } else {
                            Color32::TRANSPARENT
                        };
                        let aa_fg = if state.find_case_sensitive {
                            Color32::WHITE
                        } else {
                            palette.text_ink
                        };
                        if ui
                            .add(
                                egui::Button::new(RichText::new("Aa").size(11.0).color(aa_fg))
                                    .fill(aa_fill)
                                    .min_size(Vec2::new(26.0, 22.0)),
                            )
                            .on_hover_text("Match case")
                            .clicked()
                        {
                            state.find_case_sensitive = !state.find_case_sensitive;
                        }

                        let count_label = if state.find_query.trim().is_empty() {
                            String::new()
                        } else if state.search_hits.is_empty() {
                            "0/0".to_string()
                        } else {
                            format!(
                                "{}/{}",
                                state.active_hit_index.unwrap_or(0) + 1,
                                state.search_hits.len()
                            )
                        };
                        ui.label(RichText::new(count_label).size(11.0).color(palette.text_muted));

                        if ui
                            .add_enabled(
                                !state.search_hits.is_empty(),
                                egui::Button::new("▲").min_size(Vec2::new(22.0, 22.0)),
                            )
                            .on_hover_text("Previous match (Shift+F3)")
                            .clicked()
                        {
                            actions.push(Phase6Action::StepSearch(-1));
                        }
                        if ui
                            .add_enabled(
                                !state.search_hits.is_empty(),
                                egui::Button::new("▼").min_size(Vec2::new(22.0, 22.0)),
                            )
                            .on_hover_text("Next match (F3)")
                            .clicked()
                        {
                            actions.push(Phase6Action::StepSearch(1));
                        }
                        if ui
                            .add(egui::Button::new("×").min_size(Vec2::new(22.0, 22.0)))
                            .on_hover_text("Close (Esc)")
                            .clicked()
                        {
                            state.find_open = false;
                            actions.push(Phase6Action::ClearSearch);
                        }
                    });
                });
        });

    actions
}

/// Renders the searchable nested Bookmarks tree inside the left rail.
pub fn render_bookmarks_panel(
    ui: &mut egui::Ui,
    state: &mut Phase6UiState,
    palette: &ThemePalette,
) -> Vec<Phase6Action> {
    let mut actions = Vec::new();
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut state.bookmark_filter)
                .hint_text("Filter bookmarks…")
                .desired_width((ui.available_width() - 48.0).max(80.0)),
        );
        if !state.bookmark_filter.is_empty() && ui.small_button("Clear").clicked() {
            state.bookmark_filter.clear();
        }
    });
    ui.add_space(4.0);

    let bookmarks = state
        .active_tab()
        .map(|t| t.bookmarks.clone())
        .unwrap_or_default();
    let page_labels = state
        .active_tab()
        .map(|t| t.page_labels.clone())
        .unwrap_or_default();

    if bookmarks.is_empty() {
        ui.label(
            RichText::new("This PDF has no embedded bookmarks.")
                .size(11.5)
                .color(palette.text_muted),
        );
        return actions;
    }

    let filtered = filter_bookmarks(&bookmarks, &state.bookmark_filter);
    if filtered.is_empty() {
        ui.label(
            RichText::new("No bookmarks match filter.")
                .size(11.5)
                .color(palette.text_muted),
        );
        return actions;
    }

    ScrollArea::vertical()
        .id_salt("repdf_bookmarks_scroll")
        .show(ui, |ui| {
            for (idx, node) in filtered.iter().enumerate() {
                render_bookmark_node(
                    ui,
                    node,
                    &page_labels,
                    idx,
                    !state.bookmark_filter.trim().is_empty(),
                    palette,
                    &mut actions,
                );
            }
        });

    actions
}

fn render_bookmark_node(
    ui: &mut egui::Ui,
    node: &FilteredBookmark,
    page_labels: &[String],
    salt: usize,
    force_open: bool,
    palette: &ThemePalette,
    actions: &mut Vec<Phase6Action>,
) {
    let badge = node
        .page_index
        .and_then(|pi| page_labels.get(pi).cloned().or_else(|| Some((pi + 1).to_string())))
        .unwrap_or_default();
    let title_color = if node.matched_self {
        palette.text_ink
    } else {
        palette.text_muted
    };

    if node.children.is_empty() {
        ui.horizontal(|ui| {
            let label = RichText::new(&node.title).size(11.5).color(title_color);
            if ui.add(egui::Label::new(label).sense(Sense::click())).clicked()
                && let Some(pi) = node.page_index
            {
                actions.push(Phase6Action::JumpToPage(pi));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !badge.is_empty() {
                    ui.label(RichText::new(badge).size(10.5).color(palette.text_muted));
                }
            });
        });
    } else {
        let mut header = egui::CollapsingHeader::new(RichText::new(&node.title).size(11.5).color(title_color))
            .id_salt(("bm", salt, &node.title))
            .default_open(false);
        if force_open {
            header = header.open(Some(true));
        }
        let resp = header.show(ui, |ui| {
            for (ci, child) in node.children.iter().enumerate() {
                render_bookmark_node(ui, child, page_labels, ci, force_open, palette, actions);
            }
        });
        if resp.header_response.clicked()
            && let Some(pi) = node.page_index
        {
            actions.push(Phase6Action::JumpToPage(pi));
        }
    }
}

/// Renders the `Ctrl+K` Command Palette modal.
pub fn render_command_palette(
    ctx: &egui::Context,
    state: &mut Phase6UiState,
    palette: &ThemePalette,
) -> Vec<Phase6Action> {
    let mut actions = Vec::new();
    if !state.palette_open {
        return actions;
    }

    let matches: Vec<&'static PaletteCommand> = filter_palette_commands(&state.palette_query);
    if matches.is_empty() {
        state.palette_selected = 0;
    } else if state.palette_selected >= matches.len() {
        state.palette_selected = matches.len() - 1;
    }

    if ctx.input(|i| i.key_pressed(Key::Escape)) {
        state.palette_open = false;
        return actions;
    }
    if ctx.input(|i| i.key_pressed(Key::ArrowDown)) && !matches.is_empty() {
        state.palette_selected = (state.palette_selected + 1) % matches.len();
    }
    if ctx.input(|i| i.key_pressed(Key::ArrowUp)) && !matches.is_empty() {
        state.palette_selected =
            (state.palette_selected + matches.len() - 1) % matches.len();
    }
    if ctx.input(|i| i.key_pressed(Key::Enter))
        && let Some(cmd) = matches.get(state.palette_selected)
    {
        actions.push(Phase6Action::ExecuteCommand(cmd.id));
        state.palette_open = false;
        return actions;
    }

    egui::Window::new("Command Palette")
        .id(egui::Id::unique("repdf_command_palette"))
        .title_bar(false)
        .resizable(false)
        .collapsible(false)
        .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 96.0))
        .fixed_size(Vec2::new(480.0, 360.0))
        .frame(
            Frame::new()
                .fill(palette.surface_elevated)
                .stroke(Stroke::new(1.0, palette.accent_primary))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(12)),
        )
        .show(ctx, |ui| {
            ui.label(
                RichText::new("COMMAND PALETTE  (Ctrl+K)")
                    .size(10.5)
                    .strong()
                    .color(palette.text_muted),
            );
            ui.add_space(4.0);
            let te = ui.add(
                egui::TextEdit::singleline(&mut state.palette_query)
                    .hint_text("Type a tool or command…")
                    .desired_width(f32::INFINITY),
            );
            if state.palette_focus_needed {
                te.request_focus();
                state.palette_focus_needed = false;
            }
            ui.add_space(6.0);
            ScrollArea::vertical()
                .id_salt("repdf_palette_scroll")
                .max_height(280.0)
                .show(ui, |ui| {
                    for (idx, cmd) in matches.iter().enumerate() {
                        let selected = idx == state.palette_selected;
                        let fill = if selected {
                            palette.accent_primary.gamma_multiply(0.18)
                        } else {
                            Color32::TRANSPARENT
                        };
                        let resp = Frame::new()
                            .fill(fill)
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(Margin::symmetric(8, 5))
                            .stroke(if selected {
                                Stroke::new(1.0, palette.accent_primary)
                            } else {
                                Stroke::NONE
                            })
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(cmd.label).size(12.0).color(palette.text_ink),
                                    );
                                    ui.label(
                                        RichText::new(cmd.category)
                                            .size(10.5)
                                            .color(palette.text_muted),
                                    );
                                    ui.with_layout(
                                        Layout::right_to_left(Align::Center),
                                        |ui| {
                                            if !cmd.shortcut.is_empty() {
                                                ui.label(
                                                    RichText::new(cmd.shortcut)
                                                        .size(10.5)
                                                        .color(palette.text_muted),
                                                );
                                            }
                                        },
                                    );
                                });
                            })
                            .response
                            .interact(Sense::click());
                        if resp.hovered() {
                            state.palette_selected = idx;
                        }
                        if resp.clicked() {
                            actions.push(Phase6Action::ExecuteCommand(cmd.id));
                            state.palette_open = false;
                        }
                    }
                    if matches.is_empty() {
                        ui.label(
                            RichText::new("No matching commands.")
                                .size(12.0)
                                .color(palette.text_muted),
                        );
                    }
                });
        });

    actions
}

/// Renders the crash-recovery dialog when leftover snapshots exist on startup.
pub fn render_recovery_modal(
    ctx: &egui::Context,
    state: &Phase6UiState,
    palette: &ThemePalette,
) -> Vec<Phase6Action> {
    let mut actions = Vec::new();
    if !state.recovery_modal_open || state.recovery_entries.is_empty() {
        return actions;
    }

    egui::Window::new("Recover Unsaved Documents")
        .id(egui::Id::unique("repdf_recovery_modal"))
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .max_width(440.0)
        .frame(
            Frame::new()
                .fill(palette.surface_elevated)
                .stroke(Stroke::new(1.0, palette.accent_primary))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(16)),
        )
        .show(ctx, |ui| {
            ui.label(
                RichText::new("Unsaved recovery snapshots were found from an earlier session:")
                    .color(palette.text_ink),
            );
            ui.add_space(8.0);
            for entry in &state.recovery_entries {
                Frame::new()
                    .fill(palette.bg_chrome)
                    .stroke(Stroke::new(1.0, palette.border_muted))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(&entry.display_name)
                                        .strong()
                                        .color(palette.text_ink),
                                );
                                if let Some(ref p) = entry.original_path {
                                    ui.label(
                                        RichText::new(p.display().to_string())
                                            .size(10.5)
                                            .color(palette.text_muted),
                                    );
                                }
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.button("Discard").clicked() {
                                    actions.push(Phase6Action::DiscardRecovery(entry.clone()));
                                }
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Recover").color(Color32::WHITE),
                                        )
                                        .fill(palette.accent_primary),
                                    )
                                    .clicked()
                                {
                                    actions.push(Phase6Action::RecoverSnapshot(entry.clone()));
                                }
                            });
                        });
                    });
                ui.add_space(4.0);
            }
            ui.add_space(6.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Later").clicked() {
                    actions.push(Phase6Action::DismissRecoveryModal);
                }
            });
        });

    actions
}

/// Renders the Save / Don't Save / Cancel prompt before discarding dirty edits.
pub fn render_close_confirm_modal(
    ctx: &egui::Context,
    state: &Phase6UiState,
    palette: &ThemePalette,
) -> Vec<Phase6Action> {
    let mut actions = Vec::new();
    let Some(target) = state.close_confirm.clone() else {
        return actions;
    };
    let doc_name = match &target {
        CloseConfirmTarget::CloseTab(id) => state
            .tabs
            .iter()
            .find(|t| t.id == *id)
            .map(|t| t.display_name.clone())
            .unwrap_or_else(|| "this document".to_string()),
        CloseConfirmTarget::QuitApp => "one or more open documents".to_string(),
    };

    egui::Window::new("Unsaved Changes")
        .id(egui::Id::unique("repdf_close_confirm_modal"))
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .max_width(380.0)
        .frame(
            Frame::new()
                .fill(palette.surface_elevated)
                .stroke(Stroke::new(1.0, palette.border_muted))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(16)),
        )
        .show(ctx, |ui| {
            ui.label(
                RichText::new(format!(
                    "Save changes to {doc_name} before closing?"
                ))
                .color(palette.text_ink),
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("Save").color(Color32::WHITE))
                            .fill(palette.accent_primary),
                    )
                    .clicked()
                {
                    actions.push(Phase6Action::ConfirmSaveThenClose(target.clone()));
                }
                if ui.button("Don't Save").clicked() {
                    actions.push(Phase6Action::ConfirmDiscardThenClose(target.clone()));
                }
                if ui.button("Cancel").clicked() {
                    actions.push(Phase6Action::CancelCloseConfirm);
                }
            });
        });

    actions
}
