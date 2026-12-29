//! Light-Table **Page Organizer** grid, CropBox modal, Extract Range modal, and
//! drag-and-drop thumbnail reordering helpers for **RE PDF**.

use crate::theme::{self, MiniIconKind, ThemePalette};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Margin, Pos2, Rect, RichText, ScrollArea,
    Sense, Stroke, StrokeKind, TextureHandle, Vec2,
};
use repdf_core::{
    ByteBoundedLruCache, CropMarginsPt, DocumentSummary, PageMetrics, THUMBNAIL_MAX_SIDE_PX,
    compute_thumbnail_dimensions, parse_page_ranges,
};
use std::collections::BTreeSet;

/// Stateful UI selections and modal drafts for the Page Organizer & left thumbnail rail.
pub struct PagesOrganizerState {
    pub selected_pages: BTreeSet<usize>,
    pub selection_anchor: Option<usize>,
    pub grid_drag_page: Option<usize>,
    pub rail_drag_page: Option<usize>,
    /// Thumbnail rail scale (`0.5..=1.5`, default `1.0`).
    pub rail_thumb_scale: f32,
    /// Light-table card scale (`0.6..=1.6`, default `1.0`).
    pub grid_scale: f32,
    pub crop_modal_open: bool,
    pub crop_margins: CropMarginsPt,
    pub extract_modal_open: bool,
    pub extract_range_input: String,
    pub extract_error: Option<String>,
}

impl Default for PagesOrganizerState {
    fn default() -> Self {
        Self {
            selected_pages: BTreeSet::new(),
            selection_anchor: None,
            grid_drag_page: None,
            rail_drag_page: None,
            rail_thumb_scale: 1.0,
            grid_scale: 1.0,
            crop_modal_open: false,
            crop_margins: CropMarginsPt::default(),
            extract_modal_open: false,
            extract_range_input: String::new(),
            extract_error: None,
        }
    }
}

impl PagesOrganizerState {
    pub fn clamp_to_page_count(&mut self, page_count: usize) {
        self.selected_pages.retain(|&idx| idx < page_count);
        if self.selection_anchor.is_some_and(|a| a >= page_count) {
            self.selection_anchor = None;
        }
        if self.grid_drag_page.is_some_and(|d| d >= page_count) {
            self.grid_drag_page = None;
        }
        if self.rail_drag_page.is_some_and(|d| d >= page_count) {
            self.rail_drag_page = None;
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected_pages.clear();
        self.selection_anchor = None;
        self.grid_drag_page = None;
        self.rail_drag_page = None;
    }

    pub fn handle_card_click(&mut self, page_idx: usize, shift: bool, ctrl: bool) {
        if shift && let Some(anchor) = self.selection_anchor {
            let (lo, hi) = if anchor <= page_idx {
                (anchor, page_idx)
            } else {
                (page_idx, anchor)
            };
            if !ctrl {
                self.selected_pages.clear();
            }
            for i in lo..=hi {
                self.selected_pages.insert(i);
            }
        } else if ctrl {
            if !self.selected_pages.insert(page_idx) {
                self.selected_pages.remove(&page_idx);
            }
            self.selection_anchor = Some(page_idx);
        } else {
            self.selected_pages.clear();
            self.selected_pages.insert(page_idx);
            self.selection_anchor = Some(page_idx);
        }
    }

    pub fn active_targets(&self, fallback_page: usize, page_count: usize) -> Vec<usize> {
        if !self.selected_pages.is_empty() {
            self.selected_pages
                .iter()
                .copied()
                .filter(|&i| i < page_count)
                .collect()
        } else if fallback_page < page_count {
            vec![fallback_page]
        } else {
            Vec::new()
        }
    }
}

/// High-level action emitted by Page Organizer UI widgets back to `RePdfApp`.
#[derive(Debug, Clone)]
pub enum PagesAction {
    JumpToPage(usize),
    OpenPageInEditor(usize),
    Reorder {
        new_order: Vec<usize>,
    },
    Rotate {
        indices: Vec<usize>,
        delta_degrees: i32,
    },
    Delete {
        indices: Vec<usize>,
    },
    Duplicate {
        indices: Vec<usize>,
    },
    InsertBlank {
        at_index: usize,
        width_pt: f32,
        height_pt: f32,
        label: String,
    },
    MergePdf {
        insert_at: usize,
    },
    ApplyCrop {
        indices: Vec<usize>,
        margins: CropMarginsPt,
    },
    ResetCrop {
        indices: Vec<usize>,
    },
    ExtractToFile {
        indices: Vec<usize>,
    },
}

/// Builds a permutation moving `from_idx` to land at `insert_slot` (`0..=len`).
pub fn compute_reorder_permutation(
    page_count: usize,
    from_idx: usize,
    insert_slot: usize,
) -> Option<Vec<usize>> {
    if from_idx >= page_count || page_count < 2 {
        return None;
    }
    let clamped_slot = insert_slot.min(page_count);
    let mut order: Vec<usize> = (0..page_count).collect();
    let item = order.remove(from_idx);
    let adjusted = if clamped_slot > from_idx {
        clamped_slot - 1
    } else {
        clamped_slot
    };
    if adjusted == from_idx {
        return None;
    }
    order.insert(adjusted.min(order.len()), item);
    Some(order)
}

/// Formats selected 0-based indices into a compact 1-based range string (`"1, 3-5"`).
pub fn format_page_selection_ranges(indices: &[usize]) -> String {
    if indices.is_empty() {
        return String::new();
    }
    let mut sorted = indices.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut parts = Vec::new();
    let mut start = sorted[0];
    let mut end = sorted[0];
    for &n in &sorted[1..] {
        if n == end + 1 {
            end = n;
        } else {
            if start == end {
                parts.push(format!("{}", start + 1));
            } else {
                parts.push(format!("{}-{}", start + 1, end + 1));
            }
            start = n;
            end = n;
        }
    }
    if start == end {
        parts.push(format!("{}", start + 1));
    } else {
        parts.push(format!("{}-{}", start + 1, end + 1));
    }
    parts.join(", ")
}

/// Renders the Light-Table Page Organizer Grid inside the central canvas area.
pub fn render_pages_organizer(
    ui: &mut egui::Ui,
    p: ThemePalette,
    doc: &DocumentSummary,
    current_page: usize,
    state: &mut PagesOrganizerState,
    thumb_cache: &mut ByteBoundedLruCache<usize, TextureHandle>,
    thumb_requests: &mut Vec<(usize, u32, u32)>,
) -> Vec<PagesAction> {
    let mut actions = Vec::new();
    let page_count = doc.page_count();
    state.clamp_to_page_count(page_count);
    let targets = state.active_targets(current_page, page_count);
    let can_delete = !targets.is_empty() && targets.len() < page_count;

    // Top Organizer Action Bar
    Frame::new()
        .fill(p.bg_chrome)
        .stroke(Stroke::new(1.0, p.border_muted))
        .inner_margin(Margin::symmetric(14, 8))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                ui.label(
                    RichText::new(format!("PAGE ORGANIZER  ({page_count})"))
                        .small()
                        .strong()
                        .color(p.accent_primary),
                );
                theme::ribbon_divider(ui, p);

                if ui
                    .add_enabled(!targets.is_empty(), theme::secondary_button(p, "Rotate CCW"))
                    .on_hover_text("Rotate selected page(s) 90° counter-clockwise")
                    .clicked()
                {
                    actions.push(PagesAction::Rotate {
                        indices: targets.clone(),
                        delta_degrees: -90,
                    });
                }
                if ui
                    .add_enabled(!targets.is_empty(), theme::secondary_button(p, "Rotate CW"))
                    .on_hover_text("Rotate selected page(s) 90° clockwise")
                    .clicked()
                {
                    actions.push(PagesAction::Rotate {
                        indices: targets.clone(),
                        delta_degrees: 90,
                    });
                }
                if ui
                    .add_enabled(!targets.is_empty(), theme::secondary_button(p, "Duplicate"))
                    .clicked()
                {
                    actions.push(PagesAction::Duplicate {
                        indices: targets.clone(),
                    });
                }
                if ui
                    .add_enabled(can_delete, theme::secondary_button(p, "Delete"))
                    .on_hover_text("Delete selected page(s) (keeps at least 1 page)")
                    .clicked()
                {
                    actions.push(PagesAction::Delete {
                        indices: targets.clone(),
                    });
                }

                let insert_at = targets.last().map(|i| i + 1).unwrap_or(page_count);
                ui.menu_button("Insert Blank", |ui| {
                    let active_page: Option<PageMetrics> = doc.pages.get(current_page).copied();
                    if let Some(ap) = active_page
                        && ui
                            .button(format!("Match Active ({:.0} × {:.0} pt)", ap.width_pt, ap.height_pt))
                            .clicked()
                    {
                        actions.push(PagesAction::InsertBlank {
                            at_index: insert_at,
                            width_pt: ap.width_pt,
                            height_pt: ap.height_pt,
                            label: "Insert Blank Page".to_string(),
                        });
                        ui.close();
                    }
                    if ui.button("A4 Portrait (595 × 842 pt)").clicked() {
                        actions.push(PagesAction::InsertBlank {
                            at_index: insert_at,
                            width_pt: 595.28,
                            height_pt: 841.89,
                            label: "Insert Blank A4".to_string(),
                        });
                        ui.close();
                    }
                    if ui.button("A4 Landscape (842 × 595 pt)").clicked() {
                        actions.push(PagesAction::InsertBlank {
                            at_index: insert_at,
                            width_pt: 841.89,
                            height_pt: 595.28,
                            label: "Insert Blank A4 Landscape".to_string(),
                        });
                        ui.close();
                    }
                    if ui.button("US Letter (612 × 792 pt)").clicked() {
                        actions.push(PagesAction::InsertBlank {
                            at_index: insert_at,
                            width_pt: 612.0,
                            height_pt: 792.0,
                            label: "Insert Blank Letter".to_string(),
                        });
                        ui.close();
                    }
                });

                if ui
                    .add_enabled(!targets.is_empty(), theme::secondary_button(p, "CropBox…"))
                    .clicked()
                {
                    state.crop_modal_open = true;
                }

                theme::ribbon_divider(ui, p);

                if ui
                    .add(theme::secondary_button(p, "Merge PDF…"))
                    .on_hover_text("Insert pages from another PDF after selection")
                    .clicked()
                {
                    actions.push(PagesAction::MergePdf { insert_at });
                }
                if ui
                    .add(theme::primary_button("Extract…"))
                    .on_hover_text("Extract a page range or selection to a new PDF")
                    .clicked()
                {
                    state.extract_range_input = format_page_selection_ranges(&targets);
                    state.extract_error = None;
                    state.extract_modal_open = true;
                }

                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    ui.add(
                        egui::Slider::new(&mut state.grid_scale, 0.6..=1.6)
                            .show_value(false)
                            .trailing_fill(true),
                    );
                    ui.label(
                        RichText::new(format!("{:.0}%", state.grid_scale * 100.0))
                            .small()
                            .color(p.text_muted),
                    );
                    if ui.small_button("All").on_hover_text("Select all pages").clicked() {
                        state.selected_pages = (0..page_count).collect();
                        state.selection_anchor = Some(0);
                    }
                    if !state.selected_pages.is_empty() {
                        ui.label(
                            RichText::new(format!("{} selected", state.selected_pages.len()))
                                .small()
                                .color(p.accent_primary),
                        );
                    }
                });
            });
        });

    let ctx = ui.ctx().clone();
    let (pointer_pos, pointer_released, shift, ctrl) = ctx.input(|i| {
        (
            i.pointer.hover_pos(),
            i.pointer.primary_released(),
            i.modifiers.shift,
            i.modifiers.ctrl || i.modifiers.command,
        )
    });

    // Responsive card grid
    let card_w = (168.0 * state.grid_scale).round();
    let card_h = (224.0 * state.grid_scale).round();
    let gap = 18.0;
    let pad = 24.0;

    let mut drop_slot: Option<(usize, Rect)> = None;
    let mut card_rects: Vec<(usize, Rect)> = Vec::with_capacity(page_count);

    ScrollArea::vertical()
        .id_salt("pages_organizer_grid_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let avail_w = (ui.available_width() - pad * 2.0).max(card_w);
            let cols = ((avail_w + gap) / (card_w + gap)).floor().max(1.0) as usize;
            let row_count = page_count.div_ceil(cols);
            let total_w = cols as f32 * card_w + cols.saturating_sub(1) as f32 * gap;
            let left_margin = ((ui.available_width() - total_w) * 0.5).max(pad);
            let total_h = pad * 2.0 + row_count as f32 * card_h + row_count.saturating_sub(1) as f32 * gap;

            let (grid_rect, bg_resp) = ui.allocate_exact_size(
                Vec2::new(ui.available_width().max(total_w + pad * 2.0), total_h.max(240.0)),
                Sense::click(),
            );
            if bg_resp.clicked() && !shift && !ctrl {
                state.clear_selection();
            }

            let mut hovered_card_slot: Option<(usize, f32, f32, f32)> = None;

            for page_idx in 0..page_count {
                let col = page_idx % cols;
                let row = page_idx / cols;
                let x = grid_rect.left() + left_margin + col as f32 * (card_w + gap);
                let y = grid_rect.top() + pad + row as f32 * (card_h + gap);
                let card_rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(card_w, card_h));
                card_rects.push((page_idx, card_rect));

                if !ui.is_rect_visible(card_rect.expand(40.0)) {
                    continue;
                }

                let page = doc.pages[page_idx];
                let is_selected = state.selected_pages.contains(&page_idx);
                let is_current = page_idx == current_page;
                let is_being_dragged = state.grid_drag_page == Some(page_idx);

                let card_id = ui.make_persistent_id(("org_card", page_idx));
                let card_resp = ui.interact(card_rect, card_id, Sense::click_and_drag());

                if card_resp.drag_started() {
                    state.grid_drag_page = Some(page_idx);
                    if !is_selected {
                        state.handle_card_click(page_idx, false, false);
                    }
                }
                let mut card_clicked = card_resp.clicked();
                let mut card_double_clicked = card_resp.double_clicked();

                // Track drop target during drag
                if state.grid_drag_page.is_some()
                    && let Some(pos) = pointer_pos
                    && card_rect.expand2(Vec2::new(gap * 0.5, gap * 0.5)).contains(pos)
                {
                    let before = pos.x < card_rect.center().x;
                    let slot = if before { page_idx } else { page_idx + 1 };
                    let bar_x = if before {
                        card_rect.left() - gap * 0.5
                    } else {
                        card_rect.right() + gap * 0.5
                    };
                    hovered_card_slot = Some((slot, bar_x, card_rect.top() + 8.0, card_rect.bottom() - 8.0));
                }

                let bg_fill = if is_selected {
                    Color32::from_rgba_unmultiplied(193, 95, 60, 28)
                } else if card_resp.hovered() {
                    p.surface_elevated
                } else {
                    p.bg_chrome
                };
                let border_color = if is_selected {
                    p.accent_primary
                } else if is_current {
                    p.accent_primary.gamma_multiply(0.6)
                } else {
                    p.border_muted
                };
                let painter = ui.painter();
                painter.rect_filled(card_rect, CornerRadius::same(theme::RADIUS_PANEL), bg_fill);
                painter.rect_stroke(
                    card_rect,
                    CornerRadius::same(theme::RADIUS_PANEL),
                    Stroke::new(if is_selected { 2.0 } else { 1.0 }, border_color),
                    StrokeKind::Inside,
                );

                // Thumbnail paper preview box
                let img_box = Rect::from_min_max(
                    card_rect.min + Vec2::new(10.0, 10.0),
                    card_rect.max - Vec2::new(10.0, 40.0),
                );
                let aspect = page.aspect_ratio();
                let mut draw_w = img_box.height() * aspect;
                let mut draw_h = img_box.height();
                if draw_w > img_box.width() {
                    draw_w = img_box.width();
                    draw_h = draw_w / aspect;
                }
                let page_rect = Rect::from_center_size(
                    img_box.center(),
                    Vec2::new(draw_w.max(16.0), draw_h.max(16.0)),
                );
                let alpha = if is_being_dragged { 120 } else { 255 };
                painter.add(theme::page_shadow(p).as_shape(page_rect, CornerRadius::same(1)));
                painter.rect_filled(
                    page_rect,
                    CornerRadius::same(1),
                    Color32::from_rgba_unmultiplied(255, 255, 255, alpha),
                );

                if let Some(tex) = thumb_cache.get(&page_idx) {
                    painter.image(
                        tex.id(),
                        page_rect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::from_rgba_unmultiplied(255, 255, 255, alpha),
                    );
                } else {
                    let dims = compute_thumbnail_dimensions(page, THUMBNAIL_MAX_SIDE_PX);
                    thumb_requests.push((page_idx, dims.width_px, dims.height_px));
                }
                painter.rect_stroke(
                    page_rect,
                    CornerRadius::same(1),
                    Stroke::new(1.0, p.border_muted),
                    StrokeKind::Outside,
                );

                // Page label & dimensions
                let badge_color = if is_selected || is_current {
                    p.accent_primary
                } else {
                    p.text_ink
                };
                painter.text(
                    Pos2::new(card_rect.center().x, card_rect.bottom() - 23.0),
                    Align2::CENTER_CENTER,
                    format!("Page {}", page_idx + 1),
                    egui::FontId::proportional(12.0),
                    badge_color,
                );
                let rot_note = if page.rotation_degrees != 0 {
                    format!(" · {}°", page.rotation_degrees)
                } else {
                    String::new()
                };
                painter.text(
                    Pos2::new(card_rect.center().x, card_rect.bottom() - 10.0),
                    Align2::CENTER_CENTER,
                    format!("{:.0}×{:.0} pt{rot_note}", page.width_pt, page.height_pt),
                    egui::FontId::proportional(10.0),
                    p.text_muted,
                );

                // Quick hover action buttons on card top-right
                let hovered_card = card_resp.hovered()
                    || pointer_pos.is_some_and(|pt| card_rect.contains(pt));
                if hovered_card && state.grid_drag_page.is_none() {
                    let btn = 20.0;
                    let top_y = card_rect.top() + 5.0;
                    let del_r = Rect::from_min_size(
                        Pos2::new(card_rect.right() - btn - 5.0, top_y),
                        Vec2::splat(btn),
                    );
                    let cw_r = Rect::from_min_size(
                        Pos2::new(del_r.left() - btn - 3.0, top_y),
                        Vec2::splat(btn),
                    );
                    let ccw_r = Rect::from_min_size(
                        Pos2::new(cw_r.left() - btn - 3.0, top_y),
                        Vec2::splat(btn),
                    );
                    if theme::mini_icon_button(ui, ccw_r, p, MiniIconKind::RotateCcw, "Rotate 90° CCW").clicked() {
                        card_clicked = false;
                        card_double_clicked = false;
                        actions.push(PagesAction::Rotate {
                            indices: vec![page_idx],
                            delta_degrees: -90,
                        });
                    }
                    if theme::mini_icon_button(ui, cw_r, p, MiniIconKind::RotateCw, "Rotate 90° CW").clicked() {
                        card_clicked = false;
                        card_double_clicked = false;
                        actions.push(PagesAction::Rotate {
                            indices: vec![page_idx],
                            delta_degrees: 90,
                        });
                    }
                    if page_count > 1
                        && theme::mini_icon_button(ui, del_r, p, MiniIconKind::Delete, "Delete page").clicked()
                    {
                        card_clicked = false;
                        card_double_clicked = false;
                        actions.push(PagesAction::Delete {
                            indices: vec![page_idx],
                        });
                    }
                }
                if card_clicked {
                    state.handle_card_click(page_idx, shift, ctrl);
                    actions.push(PagesAction::JumpToPage(page_idx));
                }
                if card_double_clicked {
                    actions.push(PagesAction::OpenPageInEditor(page_idx));
                }
            }

            if let Some((slot, bar_x, y0, y1)) = hovered_card_slot {
                ui.painter().line_segment(
                    [Pos2::new(bar_x, y0), Pos2::new(bar_x, y1)],
                    Stroke::new(3.0, p.accent_primary),
                );
                drop_slot = Some((slot, Rect::from_min_max(Pos2::new(bar_x - 2.0, y0), Pos2::new(bar_x + 2.0, y1))));
            }
        });

    if pointer_released
        && let Some(from_idx) = state.grid_drag_page.take()
        && let Some((slot, _)) = drop_slot
        && let Some(new_order) = compute_reorder_permutation(page_count, from_idx, slot)
    {
        actions.push(PagesAction::Reorder { new_order });
    }

    // CropBox Modal
    if state.crop_modal_open {
        let mut close_crop = false;
        let mut apply_crop = false;
        let mut reset_crop = false;
        egui::Window::new("Adjust CropBox Margins")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(theme::card_frame(p, Margin::same(18)))
            .show(&ctx, |ui| {
                ui.set_width(320.0);
                ui.label(
                    RichText::new(format!(
                        "Inset CropBox from MediaBox on {} page(s) (in PDF points; 72 pt = 1 in):",
                        targets.len()
                    ))
                    .small()
                    .color(p.text_muted),
                );
                ui.add_space(10.0);
                egui::Grid::new("cropbox_grid")
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Left (pt):");
                        ui.add(egui::DragValue::new(&mut state.crop_margins.left).speed(1.0).range(0.0..=300.0));
                        ui.end_row();
                        ui.label("Bottom (pt):");
                        ui.add(egui::DragValue::new(&mut state.crop_margins.bottom).speed(1.0).range(0.0..=300.0));
                        ui.end_row();
                        ui.label("Right (pt):");
                        ui.add(egui::DragValue::new(&mut state.crop_margins.right).speed(1.0).range(0.0..=300.0));
                        ui.end_row();
                        ui.label("Top (pt):");
                        ui.add(egui::DragValue::new(&mut state.crop_margins.top).speed(1.0).range(0.0..=300.0));
                        ui.end_row();
                    });
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if ui.add(theme::secondary_button(p, "Reset CropBox")).clicked() {
                        reset_crop = true;
                        close_crop = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(theme::primary_button("Apply CropBox")).clicked() {
                            apply_crop = true;
                            close_crop = true;
                        }
                        if ui.button("Cancel").clicked() {
                            close_crop = true;
                        }
                    });
                });
            });
        if apply_crop && !targets.is_empty() {
            actions.push(PagesAction::ApplyCrop {
                indices: targets.clone(),
                margins: state.crop_margins,
            });
        }
        if reset_crop && !targets.is_empty() {
            actions.push(PagesAction::ResetCrop {
                indices: targets.clone(),
            });
        }
        if close_crop {
            state.crop_modal_open = false;
        }
    }

    // Extract Pages Range Modal
    if state.extract_modal_open {
        let mut close_extract = false;
        let mut do_extract: Option<Vec<usize>> = None;
        egui::Window::new("Extract Pages to New PDF")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(theme::card_frame(p, Margin::same(18)))
            .show(&ctx, |ui| {
                ui.set_width(360.0);
                ui.label(
                    RichText::new("Enter 1-based page numbers or ranges (e.g. `1, 3-5, 8-end`):")
                        .small()
                        .color(p.text_muted),
                );
                ui.add_space(6.0);
                ui.add(
                    egui::TextEdit::singleline(&mut state.extract_range_input)
                        .hint_text("1, 3-5, 8-end")
                        .desired_width(f32::INFINITY),
                );
                let parsed = parse_page_ranges(&state.extract_range_input, page_count);
                ui.add_space(6.0);
                match &parsed {
                    Ok(indices) => {
                        let preview = format_page_selection_ranges(indices);
                        ui.label(
                            RichText::new(format!("Will extract {} page(s): {preview}", indices.len()))
                                .small()
                                .color(theme::STATUS_OK),
                        );
                    }
                    Err(err) => {
                        ui.label(RichText::new(err.to_string()).small().color(p.accent_primary));
                    }
                }
                if let Some(ref e) = state.extract_error {
                    ui.label(RichText::new(e).small().color(p.accent_primary));
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        let valid = parsed.is_ok();
                        if ui
                            .add_enabled(valid, theme::primary_button("Extract PDF…"))
                            .clicked()
                            && let Ok(indices) = parsed
                        {
                            do_extract = Some(indices);
                            close_extract = true;
                        }
                        if ui.button("Cancel").clicked() {
                            close_extract = true;
                        }
                    });
                });
            });
        if let Some(indices) = do_extract {
            actions.push(PagesAction::ExtractToFile { indices });
        }
        if close_extract {
            state.extract_modal_open = false;
        }
    }

    actions
}
