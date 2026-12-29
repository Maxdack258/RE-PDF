//! Main application state, integrated frameless title bar, dark-grey / light
//! theme support, high-DPI async viewer, and Phase 2 object/image editor for **RE PDF**.

use crate::metadata_ui::{MetadataAction, MetadataManagerState, render_metadata_modal};
use crate::pages_ui::{
    PagesAction, PagesOrganizerState, compute_reorder_permutation, render_pages_organizer,
};
use crate::phase5_ui::{
    AnnotTool, Phase5Action, Phase5UiState, draw_pending_redactions, render_annotate_inspector,
    render_forms_modal, render_ocr_controls, render_redact_inspector, render_signature_vault_modal,
};
use crate::phase6_ui::{
    CloseConfirmTarget, ClosedTab, LeftRailTab, Phase6Action, Phase6UiState, TabRecord,
    render_bookmarks_panel, render_close_confirm_modal, render_command_palette, render_find_bar,
    render_recovery_modal, render_tab_strip, reveal_in_explorer,
};
use crate::phase7_ui::{Phase7Action, Phase7ModalTab, Phase7UiState, render_phase7_modal};
use crate::phase8_ui::{Phase8Action, Phase8ModalTab, Phase8UiState, render_phase8_modal};
use crate::phase9_ui::{Phase9Action, Phase9ModalTab, Phase9UiState, render_phase9_modal};
use crate::phase10_ui::{Phase10Action, Phase10ModalTab, Phase10UiState, render_phase10_modal};
use crate::text_ui::{
    ActiveTextEdit, TextEditAction, TextEditorState, render_inline_text_editor,
    render_text_inspector_section,
};
use crate::theme::{self, CaptionButtonKind, MiniIconKind, ThemeMode, ThemePalette};
use eframe::egui::{
    self, Align, Align2, Color32, ColorImage, CornerRadius, CursorIcon, Frame, Key, Margin, Pos2,
    Rect, ResizeDirection, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextureHandle,
    TextureOptions, Vec2, ViewportCommand,
};
use repdf_core::{
    AffineMatrix, ByteBoundedLruCache, DEFAULT_MAX_TEXTURE_SIDE, DEFAULT_PAGE_CACHE_BYTES,
    DEFAULT_THUMB_CACHE_BYTES, DocumentCommand, DocumentSummary, DocumentWorker, HandleKind,
    HistoryStack, ImageCrop, MAX_SINGLE_PAGE_BYTES, MAX_ZOOM, MIN_ZOOM, MetadataMutation,
    NewAnnotation, PageCoordinateTransform, PageObjectKind, PageObjectSummary, PageOperation,
    PdfRectPt, PdfiumSearchConfig, Point2D, RedactionMark, RenderKind, ScreenRect, SnapGuide,
    THUMBNAIL_MAX_SIDE_PX, TextBlock, TextRun, ViewLayout, WorkerCommand, WorkerEvent,
    clear_recovery_entry, cluster_text_runs_with_paths, compute_fit_page_zoom,
    compute_fit_width_zoom, compute_page_render_dimensions, compute_snap_guides,
    compute_thumbnail_dimensions, default_recovery_dir, find_block_for_object, hit_test_topmost,
    list_recovery_entries, resize_pdf_rect, save_recovery_snapshot, select_in_marquee,
};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const APP_TITLE: &str = "RE PDF";
const LOGO_SMALL_PNG: &[u8] = include_bytes!("../../../assets/logo-64.png");
const LOGO_LARGE_PNG: &[u8] = include_bytes!("../../../assets/logo-256.png");

const PAGE_GAP: f32 = 16.0;
const DESK_PADDING: f32 = 24.0;
const THUMB_ROW_HEIGHT: f32 = 152.0;
const ZOOM_PRESETS: &[f32] = &[0.50, 0.75, 1.00, 1.25, 1.50, 2.00, 3.00];
const HANDLE_RADIUS: f32 = 4.0;
const ROTATE_HANDLE_OFFSET: f32 = 22.0;
const SNAP_THRESHOLD_PT: f32 = 5.0;
const PAGE_MARGIN_PT: f32 = 36.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppMode {
    SelectEdit,
    Text,
    Image,
    Annotate,
    Redact,
    Pages,
    Metadata,
}

impl AppMode {
    const ALL: [Self; 7] = [
        Self::SelectEdit,
        Self::Text,
        Self::Image,
        Self::Annotate,
        Self::Redact,
        Self::Pages,
        Self::Metadata,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::SelectEdit => "Select / Edit",
            Self::Text => "Text",
            Self::Image => "Image",
            Self::Annotate => "Annotate",
            Self::Redact => "Redact",
            Self::Pages => "Pages",
            Self::Metadata => "Metadata",
        }
    }

    fn future_note(self) -> Option<(&'static str, &'static str)> {
        let _ = self;
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct PageCacheKey {
    page_index: usize,
    width_px: u32,
    height_px: u32,
}

struct CachedPageTexture {
    handle: TextureHandle,
    width_px: u32,
    height_px: u32,
}

struct PasswordPrompt {
    generation: u64,
    document_name: String,
    password_input: String,
    wrong_password: bool,
    focus_requested: bool,
}

struct ScrollTarget {
    offset: Vec2,
}

#[derive(Debug, Clone)]
enum DragAction {
    Move {
        page_index: usize,
        start_pdf: Point2D,
        initial: Vec<(usize, PdfRectPt, AffineMatrix)>,
        current_delta: Point2D,
        guides: Vec<SnapGuide>,
    },
    Handle {
        page_index: usize,
        object_index: usize,
        handle: HandleKind,
        initial_rect: PdfRectPt,
        initial_matrix: AffineMatrix,
        start_angle_rad: f32,
        current_rect: PdfRectPt,
        current_angle_delta_rad: f32,
    },
    Marquee {
        page_index: usize,
        start_pdf: Point2D,
        current_pdf: Point2D,
    },
}

#[derive(Debug, Clone)]
enum Phase5Drag {
    AnnotRect {
        page_index: usize,
        tool: AnnotTool,
        start_pdf: Point2D,
        current_pdf: Point2D,
    },
    AnnotInk {
        page_index: usize,
        points_pdf: Vec<Point2D>,
    },
    RedactRect {
        page_index: usize,
        start_pdf: Point2D,
        current_pdf: Point2D,
    },
}

/// Top-level `eframe` application state for **RE PDF**.
pub struct RePdfApp {
    theme_mode: ThemeMode,

    worker: Option<DocumentWorker>,
    pdfium_ready: Option<bool>,
    pdfium_error: Option<String>,

    doc_generation: u64,
    next_render_id: u64,
    next_graveyard_id: u64,
    document: Option<DocumentSummary>,
    history: HistoryStack<DocumentCommand>,

    is_loading: bool,
    loading_name: Option<String>,
    is_saving: bool,
    status_toast: Option<(String, f64)>,
    error_banner: Option<String>,
    password_prompt: Option<PasswordPrompt>,

    active_mode: AppMode,
    left_rail_open: bool,
    inspector_open: bool,
    inspector_pinned: bool,

    zoom: f32,
    current_page: usize,
    last_canvas_size: Vec2,
    canvas_scroll_offset: Vec2,
    pending_scroll_offset: Option<ScrollTarget>,
    pending_page_jump: Option<usize>,

    // Object inspection & active selection on the active page.
    page_objects: HashMap<usize, Vec<PageObjectSummary>>,
    inspected_pages_requested: HashSet<usize>,
    selected_page: Option<usize>,
    selected_objects: BTreeSet<usize>,
    drag_action: Option<DragAction>,
    last_page_screen_rects: HashMap<usize, ScreenRect>,

    // Inspector editable state synced from selection.
    crop_draft: ImageCrop,
    crop_draft_key: Option<(usize, usize)>,
    opacity_draft: f32,
    opacity_draft_key: Option<(usize, usize)>,

    // Phase 3 Page Organizer & Metadata Manager state.
    pages_ui: PagesOrganizerState,
    metadata_ui: MetadataManagerState,

    // Phase 4 clustered text blocks & inline text editor state.
    page_text_blocks: HashMap<usize, Vec<TextBlock>>,
    text_ui: TextEditorState,

    // Phase 5 Forms, Signature Vault, Annotations, Redaction & OCR state.
    phase5_ui: Phase5UiState,
    phase5_drag: Option<Phase5Drag>,

    // Phase 6 Tabs, Search, Bookmarks, Page Labels, Layouts, Command Palette & Recovery.
    phase6_ui: Phase6UiState,
    phase7_ui: Phase7UiState,
    phase8_ui: Phase8UiState,
    phase9_ui: Phase9UiState,
    phase10_ui: Phase10UiState,
    force_close_window: bool,
    opening_for_existing_tab: bool,
    last_canvas_viewport_rect: Rect,

    // Window transition repaint guard to prevent stale GL swap-buffer ghosting on Windows.
    prev_maximized: bool,
    prev_minimized: bool,
    prev_content_size: Vec2,
    transition_repaints: u8,

    page_cache: ByteBoundedLruCache<PageCacheKey, CachedPageTexture>,
    thumb_cache: ByteBoundedLruCache<usize, TextureHandle>,
    stale_page_textures: HashMap<usize, TextureHandle>,
    stale_thumb_textures: HashMap<usize, TextureHandle>,
    pending_ink_previews: HashMap<usize, Vec<(Vec<Point2D>, [u8; 3], f32, f32)>>,
    inflight_pages: HashSet<PageCacheKey>,
    inflight_thumbs: HashSet<usize>,
    pending_fit_width: bool,

    logo_small: Option<TextureHandle>,
    logo_large: Option<TextureHandle>,
    last_window_title: String,
}

impl RePdfApp {
    /// Creates the application, applies the default dark-grey theme, spawns the
    /// PDFium worker, and opens `initial_file` if supplied via CLI arguments.
    pub fn new(cc: &eframe::CreationContext<'_>, initial_file: Option<PathBuf>) -> Self {
        let prefs = repdf_core::load_preferences(&repdf_core::default_prefs_path());
        let theme_mode = if prefs.dark_mode {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        theme::apply_theme(&cc.egui_ctx, theme_mode);

        let ctx_for_worker = cc.egui_ctx.clone();
        let on_event = Arc::new(move || ctx_for_worker.request_repaint());
        let config = PdfiumSearchConfig::from_environment();
        let worker = match DocumentWorker::spawn(config, on_event) {
            Ok(w) => Some(w),
            Err(err) => {
                eprintln!("[RE PDF] Failed to spawn worker: {err}");
                None
            }
        };

        let logo_small = load_embedded_texture(&cc.egui_ctx, "repdf_logo_64", LOGO_SMALL_PNG);
        let logo_large = load_embedded_texture(&cc.egui_ctx, "repdf_logo_256", LOGO_LARGE_PNG);

        let mut app = Self {
            theme_mode,
            worker,
            pdfium_ready: None,
            pdfium_error: None,
            doc_generation: 0,
            next_render_id: 0,
            next_graveyard_id: 1,
            document: None,
            history: HistoryStack::new(200),
            is_loading: false,
            loading_name: None,
            is_saving: false,
            status_toast: None,
            error_banner: None,
            password_prompt: None,
            active_mode: AppMode::SelectEdit,
            left_rail_open: true,
            inspector_open: false,
            inspector_pinned: false,
            zoom: 1.0,
            current_page: 0,
            last_canvas_size: Vec2::new(960.0, 720.0),
            canvas_scroll_offset: Vec2::ZERO,
            pending_scroll_offset: None,
            pending_page_jump: None,
            page_objects: HashMap::new(),
            inspected_pages_requested: HashSet::new(),
            selected_page: None,
            selected_objects: BTreeSet::new(),
            drag_action: None,
            last_page_screen_rects: HashMap::new(),
            crop_draft: ImageCrop::NONE,
            crop_draft_key: None,
            opacity_draft: 1.0,
            opacity_draft_key: None,
            pages_ui: PagesOrganizerState::default(),
            metadata_ui: MetadataManagerState::default(),
            page_text_blocks: HashMap::new(),
            text_ui: TextEditorState::default(),
            phase5_ui: Phase5UiState::default(),
            phase5_drag: None,
            phase6_ui: Phase6UiState::default(),
            phase7_ui: Phase7UiState::default(),
            phase8_ui: Phase8UiState::default(),
            phase9_ui: Phase9UiState::default(),
            phase10_ui: Phase10UiState::with_preferences(prefs.clone()),
            force_close_window: false,
            opening_for_existing_tab: false,
            last_canvas_viewport_rect: Rect::from_min_size(Pos2::ZERO, Vec2::new(960.0, 720.0)),
            prev_maximized: false,
            prev_minimized: false,
            prev_content_size: Vec2::ZERO,
            transition_repaints: 0,
            page_cache: ByteBoundedLruCache::new(DEFAULT_PAGE_CACHE_BYTES),
            thumb_cache: ByteBoundedLruCache::new(DEFAULT_THUMB_CACHE_BYTES),
            stale_page_textures: HashMap::new(),
            stale_thumb_textures: HashMap::new(),
            pending_ink_previews: HashMap::new(),
            inflight_pages: HashSet::new(),
            inflight_thumbs: HashSet::new(),
            pending_fit_width: false,
            logo_small,
            logo_large,
            last_window_title: APP_TITLE.to_string(),
        };

        app.pages_ui.rail_thumb_scale = prefs.default_thumb_scale.clamp(0.5, 1.5);
        app.phase5_ui.annot_color = prefs.default_annot_color;
        app.phase5_ui.annot_stroke_pt = prefs.default_stroke_pt.clamp(0.5, 24.0);
        app.phase6_ui.view_layout = match prefs.default_layout.as_str() {
            "single" => ViewLayout::SinglePage,
            "twoup" => ViewLayout::TwoUp,
            _ => ViewLayout::Continuous,
        };

        let recovery = list_recovery_entries(&default_recovery_dir());
        if !recovery.is_empty() {
            app.phase6_ui.recovery_entries = recovery;
            app.phase6_ui.recovery_modal_open = true;
        }

        if let Some(path) = initial_file {
            app.open_file_path(path);
        }

        app
    }

    fn palette(&self) -> ThemePalette {
        self.theme_mode.palette()
    }

    fn track_window_transitions(&mut self, ctx: &egui::Context) {
        let (maximized, minimized, size) = ctx.input(|i| {
            let vp = i.viewport();
            (
                vp.maximized.unwrap_or(false),
                vp.minimized.unwrap_or(false),
                i.content_rect().size(),
            )
        });
        if maximized != self.prev_maximized
            || minimized != self.prev_minimized
            || (size - self.prev_content_size).length_sq() > 1.0
        {
            self.prev_maximized = maximized;
            self.prev_minimized = minimized;
            self.prev_content_size = size;
            self.transition_repaints = 4;
        }
        if self.transition_repaints > 0 {
            self.transition_repaints -= 1;
            ctx.request_repaint();
        }
    }

    fn alloc_graveyard_id(&mut self) -> u64 {
        let id = self.next_graveyard_id;
        self.next_graveyard_id = self.next_graveyard_id.wrapping_add(1);
        id
    }

    fn show_toast(&mut self, ctx: &egui::Context, message: impl Into<String>) {
        let now = ctx.input(|i| i.time);
        self.status_toast = Some((message.into(), now + 3.0));
        ctx.request_repaint_after(std::time::Duration::from_millis(3100));
    }

    fn stash_all_textures_as_stale(&mut self) {
        let best_pages: Vec<(usize, TextureHandle)> = {
            let mut by_page: HashMap<usize, (u64, TextureHandle)> = HashMap::new();
            for (k, v) in self.page_cache.iter() {
                let area = (v.width_px as u64) * (v.height_px as u64);
                let replace = by_page.get(&k.page_index).is_none_or(|(a, _)| area >= *a);
                if replace {
                    by_page.insert(k.page_index, (area, v.handle.clone()));
                }
            }
            by_page.into_iter().map(|(pi, (_, h))| (pi, h)).collect()
        };
        for (pi, h) in best_pages {
            self.stale_page_textures.insert(pi, h);
        }
        let thumbs: Vec<(usize, TextureHandle)> = self
            .thumb_cache
            .iter()
            .map(|(pi, h)| (*pi, h.clone()))
            .collect();
        for (pi, h) in thumbs {
            self.stale_thumb_textures.insert(pi, h);
        }
    }

    fn invalidate_page_renders(&mut self, page_index: usize) {
        // Keep the previous rendered bitmap visible while the worker re-rasterizes
        // so edits never flash a blank white page for a second.
        if let Some(prev) = self
            .page_cache
            .iter()
            .filter(|(k, _)| k.page_index == page_index)
            .max_by_key(|(_, tex)| (tex.width_px as u64) * (tex.height_px as u64))
            .map(|(_, tex)| tex.handle.clone())
        {
            self.stale_page_textures.insert(page_index, prev);
        }
        let stale_keys: Vec<_> = self
            .page_cache
            .iter()
            .filter(|(k, _)| k.page_index == page_index)
            .map(|(k, _)| *k)
            .collect();
        for key in stale_keys {
            self.page_cache.remove(&key);
        }
        self.inflight_pages.retain(|k| k.page_index != page_index);
        if let Some(prev_thumb) = self.thumb_cache.get(&page_index).cloned() {
            self.stale_thumb_textures.insert(page_index, prev_thumb);
        }
        self.thumb_cache.remove(&page_index);
        self.inflight_thumbs.remove(&page_index);
    }

    fn ensure_page_inspected(&mut self, page_index: usize) {
        if self.page_objects.contains_key(&page_index)
            || self.inspected_pages_requested.contains(&page_index)
        {
            return;
        }
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        self.inspected_pages_requested.insert(page_index);
        let _ = worker.send(WorkerCommand::InspectPageObjects {
            generation: self.doc_generation,
            page_index,
        });
    }

    fn drain_worker_events(&mut self, ctx: &egui::Context) {
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        let events = worker.poll_events();
        for event in events {
            match event {
                WorkerEvent::PdfiumStatus { ready, error } => {
                    self.pdfium_ready = Some(ready);
                    self.pdfium_error = error;
                }
                WorkerEvent::DocumentOpened { generation, summary } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.is_loading = false;
                    self.loading_name = None;
                    self.error_banner = None;
                    self.password_prompt = None;
                    self.page_cache.clear();
                    self.thumb_cache.clear();
                    self.stale_page_textures.clear();
                    self.stale_thumb_textures.clear();
                    self.pending_ink_previews.clear();
                    self.inflight_pages.clear();
                    self.inflight_thumbs.clear();
                    self.page_objects.clear();
                    self.page_text_blocks.clear();
                    self.text_ui.active_edit = None;
                    self.inspected_pages_requested.clear();
                    self.selected_page = None;
                    self.selected_objects.clear();
                    self.drag_action = None;
                    self.history.clear();
                    self.pages_ui.clear_selection();
                    self.metadata_ui.reset_for_document(generation);
                    self.page_text_blocks.clear();
                    self.text_ui.active_edit = None;
                    self.text_ui.last_fallback_note = None;
                    self.phase5_ui.clear_document_state();
                    self.phase5_drag = None;
                    self.current_page = 0;
                    self.canvas_scroll_offset = Vec2::ZERO;
                    self.pending_scroll_offset = Some(ScrollTarget { offset: Vec2::ZERO });
                    self.pending_fit_width = true;
                    self.phase6_ui.search_hits.clear();
                    self.phase6_ui.active_hit_index = None;
                    if !self.opening_for_existing_tab {
                        // Reuse existing tab if same path is already open; otherwise create new tab.
                        let existing_id = summary.source_path.as_ref().and_then(|sp| {
                            self.phase6_ui
                                .tabs
                                .iter()
                                .find(|t| t.file_path.as_ref() == Some(sp))
                                .map(|t| t.id)
                        });
                        if let Some(eid) = existing_id {
                            self.phase6_ui.active_tab_id = Some(eid);
                        } else {
                            let tid = self.phase6_ui.alloc_tab_id();
                            let page_labels =
                                (1..=summary.page_count()).map(|i| i.to_string()).collect();
                            self.phase6_ui.tabs.push(TabRecord {
                                id: tid,
                                display_name: summary.display_name.clone(),
                                file_path: summary.source_path.clone(),
                                bytes_snapshot: None,
                                recovery_id: format!("tab_{tid}_{}", std::process::id()),
                                dirty: false,
                                active_page: 0,
                                zoom: self.zoom,
                                view_layout: self.phase6_ui.view_layout,
                                bookmarks: Vec::new(),
                                page_labels,
                            });
                            self.phase6_ui.active_tab_id = Some(tid);
                        }
                    } else {
                        self.opening_for_existing_tab = false;
                        if let Some(tab) = self.phase6_ui.active_tab() {
                            self.current_page = tab
                                .active_page
                                .min(summary.page_count().saturating_sub(1));
                            self.zoom = tab.zoom.clamp(MIN_ZOOM, MAX_ZOOM);
                            self.phase6_ui.view_layout = tab.view_layout;
                            self.pending_fit_width = false;
                            self.pending_page_jump = Some(self.current_page);
                        }
                    }
                    self.document = Some(summary);
                    self.sync_window_title(ctx);
                    self.ensure_page_inspected(self.current_page);
                    if let Some(worker) = self.worker.as_ref() {
                        let _ = worker.send(WorkerCommand::LoadNavigation { generation });
                    }
                }
                WorkerEvent::PasswordRequired {
                    generation,
                    name,
                    wrong_password,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.is_loading = false;
                    self.loading_name = None;
                    self.password_prompt = Some(PasswordPrompt {
                        generation,
                        document_name: name,
                        password_input: String::new(),
                        wrong_password,
                        focus_requested: true,
                    });
                }
                WorkerEvent::DocumentOpenFailed {
                    generation,
                    name,
                    message,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.is_loading = false;
                    self.loading_name = None;
                    self.password_prompt = None;
                    self.error_banner = Some(format!("Failed to open `{name}`: {message}"));
                }
                WorkerEvent::PageRendered {
                    generation,
                    page_index,
                    width_px,
                    height_px,
                    kind,
                    rgba,
                    ..
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    let byte_len = rgba.len();
                    let size = [width_px as usize, height_px as usize];
                    let color_image = ColorImage::from_rgba_unmultiplied(size, &rgba);

                    match kind {
                        RenderKind::Page => {
                            let key = PageCacheKey {
                                page_index,
                                width_px,
                                height_px,
                            };
                            self.inflight_pages.remove(&key);
                            let name = format!("page_{}_{}x{}", page_index + 1, width_px, height_px);
                            let handle = ctx.load_texture(name, color_image, TextureOptions::LINEAR);
                            self.page_cache.insert(
                                key,
                                CachedPageTexture {
                                    handle,
                                    width_px,
                                    height_px,
                                },
                                byte_len,
                            );
                            // Fresh bitmap has landed: seamlessly drop stale buffer & ink overlay.
                            self.stale_page_textures.remove(&page_index);
                            self.pending_ink_previews.remove(&page_index);
                        }
                        RenderKind::Thumbnail => {
                            self.inflight_thumbs.remove(&page_index);
                            let name = format!("thumb_{}", page_index + 1);
                            let handle = ctx.load_texture(name, color_image, TextureOptions::LINEAR);
                            self.thumb_cache.insert(page_index, handle, byte_len);
                            self.stale_thumb_textures.remove(&page_index);
                        }
                    }
                }
                WorkerEvent::PageRenderFailed {
                    generation,
                    page_index,
                    kind,
                    message,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    match kind {
                        RenderKind::Page => {
                            self.inflight_pages.retain(|k| k.page_index != page_index);
                        }
                        RenderKind::Thumbnail => {
                            self.inflight_thumbs.remove(&page_index);
                        }
                    }
                    self.error_banner = Some(message);
                }
                WorkerEvent::PageObjectsInspected {
                    generation,
                    page_index,
                    crop_box,
                    rotation_degrees,
                    objects,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.inspected_pages_requested.remove(&page_index);
                    if let Some(doc) = self.document.as_mut()
                        && let Some(page) = doc.pages.get_mut(page_index)
                    {
                        page.crop_box = crop_box;
                        page.rotation_degrees = rotation_degrees;
                    }
                    let blocks = build_text_blocks_from_objects(&objects);
                    self.page_text_blocks.insert(page_index, blocks);
                    self.page_objects.insert(page_index, objects);
                }
                WorkerEvent::PageMutated {
                    generation,
                    page_index,
                    crop_box,
                    rotation_degrees,
                    objects,
                    select_object,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    if let Some(doc) = self.document.as_mut()
                        && let Some(page) = doc.pages.get_mut(page_index)
                    {
                        page.crop_box = crop_box;
                        page.rotation_degrees = rotation_degrees;
                    }
                    let obj_count = objects.len();
                    let blocks = build_text_blocks_from_objects(&objects);
                    self.page_text_blocks.insert(page_index, blocks);
                    self.page_objects.insert(page_index, objects);
                    self.invalidate_page_renders(page_index);
                    if let Some(idx) = select_object
                        && idx < obj_count
                    {
                        self.selected_page = Some(page_index);
                        self.selected_objects.clear();
                        self.selected_objects.insert(idx);
                        self.sync_inspector_visibility();
                    } else if self.selected_page == Some(page_index) {
                        self.selected_objects.retain(|&idx| idx < obj_count);
                        if self.selected_objects.is_empty() {
                            self.selected_page = None;
                        }
                        self.sync_inspector_visibility();
                    }
                    self.sync_window_title(ctx);
                }
                WorkerEvent::ImageInserted {
                    generation,
                    page_index,
                    object_index,
                    graveyard_id,
                    name,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.history.push(DocumentCommand::InsertImage {
                        page_index,
                        object_index,
                        graveyard_id,
                        name: name.clone(),
                    });
                    self.show_toast(ctx, format!("Added image `{name}`"));
                    self.sync_window_title(ctx);
                }
                WorkerEvent::ImageReplaced {
                    generation,
                    page_index,
                    object_index,
                    old_graveyard_id,
                    new_bytes,
                    new_name,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.history.push(DocumentCommand::ReplaceImage {
                        page_index,
                        object_index,
                        old_graveyard_id,
                        new_bytes,
                        new_name: new_name.clone(),
                    });
                    self.show_toast(ctx, format!("Replaced image with `{new_name}`"));
                    self.sync_window_title(ctx);
                }
                WorkerEvent::ObjectDuplicated {
                    generation,
                    page_index,
                    new_object_index,
                    graveyard_id,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.history.push(DocumentCommand::DuplicateObject {
                        page_index,
                        new_object_index,
                        graveyard_id,
                    });
                    self.show_toast(ctx, "Duplicated object");
                    self.sync_window_title(ctx);
                }
                WorkerEvent::DocumentSaved {
                    generation,
                    path,
                    display_name,
                    ..
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.is_saving = false;
                    self.history.mark_saved();
                    if let Some(doc) = self.document.as_mut() {
                        doc.source_path = Some(path.clone());
                        doc.display_name = display_name.clone();
                    }
                    if let Some(tab) = self.phase6_ui.active_tab_mut() {
                        tab.file_path = Some(path);
                        tab.display_name = display_name.clone();
                        tab.dirty = false;
                        clear_recovery_entry(&default_recovery_dir(), &tab.recovery_id);
                    }
                    self.sync_window_title(ctx);
                    self.show_toast(ctx, format!("Saved `{display_name}`"));
                    if let Some(close_id) = self.phase6_ui.pending_tab_close.take() {
                        self.finish_close_tab(close_id);
                    }
                    if self.phase6_ui.pending_quit_after_save {
                        self.phase6_ui.pending_quit_after_save = false;
                        self.force_close_window = true;
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    }
                }
                WorkerEvent::MetadataLoaded {
                    generation,
                    revision,
                    metadata,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    let meta = *metadata;
                    if let Some(doc) = self.document.as_mut() {
                        doc.title = (!meta.title.trim().is_empty()).then(|| meta.title.clone());
                        doc.author = (!meta.author.trim().is_empty()).then(|| meta.author.clone());
                    }
                    self.metadata_ui.load_snapshot(generation, revision, meta, false);
                }
                WorkerEvent::MetadataApplied {
                    generation,
                    revision,
                    label,
                    metadata,
                    old_mutation,
                    new_mutation,
                    record_history,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    let meta = *metadata;
                    if record_history {
                        self.history.push(DocumentCommand::UpdateMetadata {
                            label: label.clone(),
                            old_mutation,
                            new_mutation,
                        });
                    }
                    if let Some(doc) = self.document.as_mut() {
                        doc.title = (!meta.title.trim().is_empty()).then(|| meta.title.clone());
                        doc.author = (!meta.author.trim().is_empty()).then(|| meta.author.clone());
                    }
                    self.metadata_ui.load_snapshot(generation, revision, meta, true);
                    self.show_toast(ctx, format!("{label} applied (save to write)"));
                    self.sync_window_title(ctx);
                }
                WorkerEvent::DocumentStructureUpdated {
                    generation,
                    summary,
                    before_bytes,
                    after_bytes,
                    label,
                    record_history,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    if record_history {
                        self.history.push(DocumentCommand::ReplaceDocumentBytes {
                            label: label.clone(),
                            before_bytes,
                            after_bytes,
                        });
                    }
                    let count = summary.page_count();
                    let same_page_count = self
                        .document
                        .as_ref()
                        .is_some_and(|d| d.page_count() == count);
                    if same_page_count {
                        // Stale-while-revalidating: keep previous textures visible while
                        // the worker re-renders updated annotations/drawings/tags with zero flash.
                        self.stash_all_textures_as_stale();
                    } else {
                        self.stale_page_textures.clear();
                        self.stale_thumb_textures.clear();
                        self.pending_ink_previews.clear();
                    }
                    self.page_cache.clear();
                    self.thumb_cache.clear();
                    self.inflight_pages.clear();
                    self.inflight_thumbs.clear();
                    self.page_objects.clear();
                    self.page_text_blocks.clear();
                    self.text_ui.active_edit = None;
                    self.inspected_pages_requested.clear();
                    self.selected_page = None;
                    self.selected_objects.clear();
                    self.drag_action = None;
                    self.current_page = self.current_page.min(count.saturating_sub(1));
                    self.pages_ui.clamp_to_page_count(count);
                    self.document = Some(summary);
                    self.ensure_page_inspected(self.current_page);
                    if record_history {
                        self.show_toast(ctx, label);
                    }
                    self.sync_window_title(ctx);
                }
                WorkerEvent::PagesExtracted {
                    generation,
                    path,
                    page_count,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    let fname = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string());
                    self.show_toast(ctx, format!("Extracted {page_count} page(s) to `{fname}`"));
                }
                WorkerEvent::SystemFontsListed { families } => {
                    self.text_ui.system_families = families;
                }
                WorkerEvent::TextBlockCommitted {
                    generation,
                    label,
                    page_index,
                    graveyard_id,
                    is_new_box,
                    fallback_reason,
                    record_history,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    if record_history {
                        if is_new_box {
                            self.history.push(DocumentCommand::InsertTextBlock {
                                page_index,
                                graveyard_id,
                            });
                        } else {
                            self.history.push(DocumentCommand::ReplaceTextBlock {
                                label: label.clone(),
                                page_index,
                                graveyard_id,
                            });
                        }
                    }
                    if let Some(note) = fallback_reason {
                        self.text_ui.last_fallback_note = Some(note.clone());
                        self.show_toast(ctx, format!("{label} — font fallback applied"));
                    } else {
                        self.text_ui.last_fallback_note = None;
                        self.show_toast(ctx, format!("{label} applied"));
                    }
                    self.sync_window_title(ctx);
                }
                WorkerEvent::FormFieldsInspected { generation, fields } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.phase5_ui.load_form_fields(fields);
                }
                WorkerEvent::RedactionsApplied {
                    generation,
                    summary,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.show_toast(
                        ctx,
                        format!(
                            "Redacted: {} mark(s), {} text op(s), {} path(s), {} image(s) purged",
                            summary.marks_applied,
                            summary.text_ops_purged,
                            summary.paths_purged,
                            summary.images_scrubbed
                        ),
                    );
                }
                WorkerEvent::OcrCompleted {
                    generation,
                    pages_processed,
                    words_found,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.phase5_ui.ocr_running = false;
                    self.show_toast(
                        ctx,
                        format!("OCR complete: {words_found} word(s) across {pages_processed} page(s)"),
                    );
                }
                WorkerEvent::NavigationLoaded {
                    generation,
                    bookmarks,
                    page_labels,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    if let Some(tab) = self.phase6_ui.active_tab_mut() {
                        tab.bookmarks = bookmarks;
                        tab.page_labels = page_labels;
                    }
                }
                WorkerEvent::SearchResults {
                    generation,
                    query,
                    hits,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    if query == self.phase6_ui.find_query {
                        self.phase6_ui.active_hit_index = (!hits.is_empty()).then_some(0);
                        if let Some(first) = hits.first() {
                            self.pending_page_jump = Some(first.page_index);
                            self.current_page = first.page_index;
                        }
                        self.phase6_ui.search_hits = hits;
                    }
                }
                WorkerEvent::PageTextExtracted {
                    generation,
                    page_index,
                    text,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    if !text.is_empty() {
                        ctx.copy_text(text);
                        self.show_toast(
                            ctx,
                            format!("Copied page {} text", self.phase6_ui.label_for_page(page_index)),
                        );
                    } else {
                        self.show_toast(ctx, "No selectable text found on this page");
                    }
                }
                WorkerEvent::BytesSnapshotted {
                    generation,
                    request_id,
                    bytes,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    if self.phase6_ui.autosave_snapshot_req_id == Some(request_id) {
                        self.phase6_ui.autosave_snapshot_req_id = None;
                        if let Some(tab) = self.phase6_ui.active_tab()
                            && tab.dirty
                        {
                            let _ = save_recovery_snapshot(
                                &default_recovery_dir(),
                                &tab.recovery_id,
                                &tab.display_name,
                                tab.file_path.as_deref(),
                                &bytes,
                            );
                        }
                    }
                    if self.phase6_ui.tab_switch_snapshot_req_id == Some(request_id) {
                        self.phase6_ui.tab_switch_snapshot_req_id = None;
                        let layout = self.phase6_ui.view_layout;
                        if let Some(tab) = self.phase6_ui.active_tab_mut() {
                            tab.bytes_snapshot = Some(bytes);
                            tab.active_page = self.current_page;
                            tab.zoom = self.zoom;
                            tab.view_layout = layout;
                        }
                        if let Some(target_id) = self.phase6_ui.pending_tab_switch.take() {
                            self.activate_tab(target_id);
                        }
                    }
                }
                WorkerEvent::Phase7Inspected {
                    generation,
                    security,
                    layers,
                    attachments,
                    signatures,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.phase7_ui.security_summary = security;
                    self.phase7_ui.layers = layers;
                    self.phase7_ui.attachments = attachments;
                    self.phase7_ui.signatures = signatures;
                }
                WorkerEvent::AttachmentExtracted {
                    generation,
                    name,
                    path,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.show_toast(ctx, format!("Saved attachment `{name}` to {}", path.display()));
                }
                WorkerEvent::BatchRedactionCompleted {
                    generation,
                    summary,
                    report,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    let msg = if report.total_checked == 0 {
                        "No matching sensitive patterns found".to_string()
                    } else if report.is_clean() {
                        format!(
                            "Batch redacted {} mark(s); verified 0 leaks",
                            summary.marks_applied
                        )
                    } else {
                        format!(
                            "Redacted {} mark(s); {} term(s) still detected",
                            summary.marks_applied,
                            report.leaked_terms.len()
                        )
                    };
                    self.phase7_ui.last_verify_report = Some(report);
                    self.show_toast(ctx, msg);
                }
                WorkerEvent::Phase8Inspected {
                    generation,
                    links,
                    comments,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.phase8_ui.links = links;
                    self.phase8_ui.comments = comments;
                }
                WorkerEvent::ComparisonCompleted { generation, report } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    let summary = format!(
                        "Compare ready: +{} / −{} line(s)",
                        report.total_added(),
                        report.total_removed()
                    );
                    self.phase8_ui.last_compare = Some(report);
                    self.show_toast(ctx, summary);
                }
                WorkerEvent::XfdfExported { generation, path } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.show_toast(ctx, format!("Exported XFDF to {}", path.display()));
                }
                WorkerEvent::XfdfImported { generation, count } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.show_toast(ctx, format!("Imported {count} comment(s) from XFDF"));
                }
                WorkerEvent::PrintReadySaved {
                    generation,
                    path,
                    sent_to_printer,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    let msg = if sent_to_printer {
                        if cfg!(target_os = "macos") {
                            "Opened print-ready PDF in Preview (Cmd+P to print)".to_string()
                        } else {
                            "Sent print-ready PDF to Windows print dialog".to_string()
                        }
                    } else {
                        format!("Saved print-ready PDF to {}", path.display())
                    };
                    self.show_toast(ctx, msg);
                }
                WorkerEvent::Phase9FormsInspected {
                    generation,
                    fields,
                    meta,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.phase9_ui.fields = fields;
                    self.phase9_ui.field_meta = meta;
                }
                WorkerEvent::OcrPreviewReady {
                    generation,
                    words,
                    detected_skews,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    let cnt = words.len();
                    self.phase9_ui.ocr_running = false;
                    self.phase9_ui.ocr_words = words;
                    self.phase9_ui.ocr_detected_skews = detected_skews;
                    self.show_toast(ctx, format!("OCR preview ready: {cnt} word(s) to verify"));
                }
                WorkerEvent::ExportCompleted {
                    generation,
                    path,
                    format,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.show_toast(
                        ctx,
                        format!("Exported {} to {}", format.to_ascii_uppercase(), path.display()),
                    );
                }
                WorkerEvent::SpaceAuditReady {
                    generation,
                    audit,
                    pdfa_checks,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.phase9_ui.audit_report = Some(audit);
                    self.phase9_ui.pdfa_checks = pdfa_checks;
                }
                WorkerEvent::AdvancedOptimizeCompleted {
                    generation,
                    before_bytes,
                    after_bytes,
                } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.phase9_ui.last_opt_summary = Some((before_bytes, after_bytes));
                    self.show_toast(
                        ctx,
                        format!(
                            "Optimized: {:.1} KB → {:.1} KB",
                            before_bytes as f64 / 1024.0,
                            after_bytes as f64 / 1024.0
                        ),
                    );
                }
                WorkerEvent::AccessibilityInspected { generation, report } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.phase10_ui.a11y_report = Some(report);
                }
                WorkerEvent::OperationFailed { generation, message } => {
                    if generation != self.doc_generation {
                        continue;
                    }
                    self.is_saving = false;
                    self.phase5_ui.ocr_running = false;
                    self.phase5_ui.forms_loading = false;
                    self.phase9_ui.ocr_running = false;
                    self.error_banner = Some(message);
                }
            }
        }
    }

    fn sync_inspector_visibility(&mut self) {
        if self.inspector_pinned {
            return;
        }
        let has_sel = !self.selected_objects.is_empty();
        self.inspector_open = has_sel
            || matches!(
                self.active_mode,
                AppMode::Text | AppMode::Image | AppMode::Annotate | AppMode::Redact
            );
    }

    fn sync_window_title(&mut self, ctx: &egui::Context) {
        let is_dirty = self.history.is_dirty();
        if let Some(tab) = self.phase6_ui.active_tab_mut() {
            tab.dirty = is_dirty;
        }
        let dirty = if is_dirty { "*" } else { "" };
        let desired = match &self.document {
            Some(doc) => format!("{dirty}{} — {}", doc.display_name, APP_TITLE),
            None => APP_TITLE.to_string(),
        };
        if desired != self.last_window_title {
            self.last_window_title = desired.clone();
            ctx.send_viewport_cmd(ViewportCommand::Title(desired));
        }
    }

    fn tick_autosave_recovery(&mut self) {
        if self.phase6_ui.autosave_snapshot_req_id.is_some() {
            return;
        }
        let elapsed = self.phase6_ui.last_autosave_at.elapsed().as_secs();
        if elapsed < self.phase10_ui.prefs.recovery_interval_secs.max(10) {
            return;
        }
        let Some(tab) = self.phase6_ui.active_tab() else {
            return;
        };
        if !tab.dirty {
            return;
        }
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        let req_id = self.phase6_ui.alloc_snapshot_req();
        self.phase6_ui.autosave_snapshot_req_id = Some(req_id);
        self.phase6_ui.last_autosave_at = std::time::Instant::now();
        let _ = worker.send(WorkerCommand::SnapshotBytes {
            generation: self.doc_generation,
            request_id: req_id,
        });
    }

    fn handle_window_close_guard(&mut self, ctx: &egui::Context) {
        if self.force_close_window {
            return;
        }
        let close_req = ctx.input(|i| i.viewport().close_requested());
        if !close_req {
            return;
        }
        let any_dirty = self.history.is_dirty() || self.phase6_ui.tabs.iter().any(|t| t.dirty);
        if any_dirty {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.phase6_ui.close_confirm = Some(CloseConfirmTarget::QuitApp);
        }
    }

    fn request_switch_tab(&mut self, target_id: u64) {
        if self.phase6_ui.active_tab_id == Some(target_id) {
            return;
        }
        if self.document.is_some()
            && let Some(worker) = self.worker.as_ref()
        {
            let req_id = self.phase6_ui.alloc_snapshot_req();
            self.phase6_ui.pending_tab_switch = Some(target_id);
            self.phase6_ui.tab_switch_snapshot_req_id = Some(req_id);
            let _ = worker.send(WorkerCommand::SnapshotBytes {
                generation: self.doc_generation,
                request_id: req_id,
            });
            return;
        }
        self.activate_tab(target_id);
    }

    fn activate_tab(&mut self, target_id: u64) {
        let Some(tab) = self.phase6_ui.tabs.iter().find(|t| t.id == target_id).cloned() else {
            return;
        };
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        self.phase6_ui.active_tab_id = Some(target_id);
        self.opening_for_existing_tab = true;
        self.doc_generation = self.doc_generation.wrapping_add(1);
        self.is_loading = true;
        self.loading_name = Some(tab.display_name.clone());
        if let Some(bytes) = tab.bytes_snapshot {
            let _ = worker.send(WorkerCommand::OpenBytes {
                generation: self.doc_generation,
                name: tab.display_name,
                bytes: bytes.to_vec(),
                password: None,
            });
        } else if let Some(path) = tab.file_path {
            let _ = worker.send(WorkerCommand::OpenFile {
                generation: self.doc_generation,
                path,
                password: None,
            });
        } else {
            self.is_loading = false;
            self.opening_for_existing_tab = false;
        }
    }

    fn request_close_tab(&mut self, tab_id: u64) {
        let dirty = self
            .phase6_ui
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .is_some_and(|t| t.dirty);
        if dirty {
            self.phase6_ui.close_confirm = Some(CloseConfirmTarget::CloseTab(tab_id));
        } else {
            self.finish_close_tab(tab_id);
        }
    }

    fn finish_close_tab(&mut self, tab_id: u64) {
        let Some(pos) = self.phase6_ui.tabs.iter().position(|t| t.id == tab_id) else {
            return;
        };
        let removed = self.phase6_ui.tabs.remove(pos);
        clear_recovery_entry(&default_recovery_dir(), &removed.recovery_id);
        self.phase6_ui.closed_tabs.push(ClosedTab {
            display_name: removed.display_name,
            file_path: removed.file_path,
            bytes_snapshot: removed.bytes_snapshot,
        });
        if self.phase6_ui.closed_tabs.len() > 20 {
            self.phase6_ui.closed_tabs.remove(0);
        }
        if self.phase6_ui.active_tab_id == Some(tab_id) {
            if let Some(next_tab) = self
                .phase6_ui
                .tabs
                .get(pos.min(self.phase6_ui.tabs.len().saturating_sub(1)))
            {
                let next_id = next_tab.id;
                self.activate_tab(next_id);
            } else {
                self.phase6_ui.active_tab_id = None;
                self.document = None;
                self.history.clear();
                self.page_cache.clear();
                self.thumb_cache.clear();
                self.stale_page_textures.clear();
                self.stale_thumb_textures.clear();
                self.pending_ink_previews.clear();
                self.page_objects.clear();
                self.page_text_blocks.clear();
                self.selected_objects.clear();
                self.phase6_ui.search_hits.clear();
                self.phase6_ui.active_hit_index = None;
                self.doc_generation = self.doc_generation.wrapping_add(1);
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::CloseDocument {
                        generation: self.doc_generation,
                    });
                }
            }
        }
    }

    fn reopen_closed_tab(&mut self, ctx: &egui::Context) {
        let Some(closed) = self.phase6_ui.closed_tabs.pop() else {
            self.show_toast(ctx, "No closed tabs to reopen");
            return;
        };
        if let Some(path) = closed.file_path {
            if path.is_file() {
                self.open_file_path(path);
                return;
            }
        }
        if let Some(bytes) = closed.bytes_snapshot
            && let Some(worker) = self.worker.as_ref()
        {
            self.doc_generation = self.doc_generation.wrapping_add(1);
            self.is_loading = true;
            self.loading_name = Some(closed.display_name.clone());
            let _ = worker.send(WorkerCommand::OpenBytes {
                generation: self.doc_generation,
                name: closed.display_name,
                bytes: bytes.to_vec(),
                password: None,
            });
        }
    }

    fn step_search(&mut self, delta: i32) {
        let len = self.phase6_ui.search_hits.len();
        if len == 0 {
            return;
        }
        let cur = self.phase6_ui.active_hit_index.unwrap_or(0) as i32;
        let next = (cur + delta).rem_euclid(len as i32) as usize;
        self.phase6_ui.active_hit_index = Some(next);
        let page_idx = self.phase6_ui.search_hits[next].page_index;
        self.current_page = page_idx;
        self.pending_page_jump = Some(page_idx);
    }

    fn execute_palette_command(&mut self, cmd_id: &str, ctx: &egui::Context) {
        match cmd_id {
            "file.open" => self.open_file_dialog(),
            "file.save" => self.save_document(false),
            "file.save_as" => self.save_document(true),
            "file.save_optimize" => self.save_document_with_options(true, true),
            "file.close_tab" => {
                if let Some(id) = self.phase6_ui.active_tab_id {
                    self.request_close_tab(id);
                }
            }
            "file.reopen_tab" => self.reopen_closed_tab(ctx),
            "file.reveal" => {
                if let Some(p) = self.document.as_ref().and_then(|d| d.source_path.clone()) {
                    reveal_in_explorer(&p);
                }
            }
            "edit.undo" => self.undo(ctx),
            "edit.redo" => self.redo(ctx),
            "edit.copy_page_text" => {
                if self.document.is_some()
                    && let Some(worker) = self.worker.as_ref()
                {
                    let _ = worker.send(WorkerCommand::ExtractPageText {
                        generation: self.doc_generation,
                        page_index: self.current_page,
                    });
                }
            }
            "nav.find" => {
                self.phase6_ui.find_open = true;
                self.phase6_ui.find_focus_needed = true;
            }
            "nav.find_next" => self.step_search(1),
            "nav.find_prev" => self.step_search(-1),
            "view.continuous" => {
                self.phase6_ui.view_layout = ViewLayout::Continuous;
                self.pending_page_jump = Some(self.current_page);
            }
            "view.single" => {
                self.phase6_ui.view_layout = ViewLayout::SinglePage;
                self.pending_scroll_offset = Some(ScrollTarget { offset: Vec2::ZERO });
            }
            "view.twoup" => {
                self.phase6_ui.view_layout = ViewLayout::TwoUp;
                self.pending_page_jump = Some(self.current_page);
            }
            "view.read_mode" => {
                self.phase6_ui.read_mode = !self.phase6_ui.read_mode;
            }
            "view.fit_width" => self.apply_fit_width(),
            "view.fit_page" => self.apply_fit_page(),
            "view.zoom_100" => self.set_zoom(1.0),
            "view.toggle_theme" => {
                self.theme_mode = self.theme_mode.toggled();
                theme::apply_theme(ctx, self.theme_mode);
            }
            "view.toggle_rail" => self.left_rail_open = !self.left_rail_open,
            "view.toggle_inspector" => {
                self.inspector_open = !self.inspector_open;
                self.inspector_pinned = self.inspector_open;
            }
            "view.bookmarks" => {
                self.left_rail_open = true;
                self.phase6_ui.left_rail_tab = LeftRailTab::Bookmarks;
            }
            "view.thumbnails" => {
                self.left_rail_open = true;
                self.phase6_ui.left_rail_tab = LeftRailTab::Thumbnails;
            }
            "mode.select" => {
                self.active_mode = AppMode::SelectEdit;
                self.sync_inspector_visibility();
            }
            "mode.text" => {
                self.active_mode = AppMode::Text;
                self.ensure_system_fonts_loaded();
                self.sync_inspector_visibility();
            }
            "mode.image" => {
                self.active_mode = AppMode::Image;
                self.sync_inspector_visibility();
            }
            "mode.annotate" => {
                self.active_mode = AppMode::Annotate;
                self.sync_inspector_visibility();
            }
            "mode.redact" => {
                self.active_mode = AppMode::Redact;
                self.sync_inspector_visibility();
            }
            "mode.pages" => {
                self.active_mode = AppMode::Pages;
                self.sync_inspector_visibility();
            }
            "mode.metadata" => self.open_metadata_manager(false),
            "tools.forms" => self.handle_phase5_action(Phase5Action::OpenForms),
            "tools.signatures" => self.handle_phase5_action(Phase5Action::OpenSignatureVault),
            "tools.ocr" => {
                self.handle_phase5_action(Phase5Action::RunOcrCurrentPage);
            }
            "tools.security" => self.open_phase7_modal(Phase7ModalTab::Security),
            "tools.layers" => self.open_phase7_modal(Phase7ModalTab::Layers),
            "tools.attachments" => self.open_phase7_modal(Phase7ModalTab::Attachments),
            "tools.digisigs" => self.open_phase7_modal(Phase7ModalTab::Signatures),
            "tools.batch_redact" => self.open_phase7_modal(Phase7ModalTab::BatchRedact),
            "tools.print" => self.open_phase8_modal(Phase8ModalTab::Print),
            "tools.watermark" => self.open_phase8_modal(Phase8ModalTab::WatermarkAndHf),
            "tools.bates" => self.open_phase8_modal(Phase8ModalTab::Bates),
            "tools.links" => self.open_phase8_modal(Phase8ModalTab::Links),
            "tools.compare" => self.open_phase8_modal(Phase8ModalTab::Compare),
            "tools.stamps" => self.open_phase8_modal(Phase8ModalTab::StampsAndXfdf),
            "tools.form_author" => self.open_phase9_modal(Phase9ModalTab::AuthorForms),
            "tools.ocr_verify" => self.open_phase9_modal(Phase9ModalTab::OcrVerify),
            "tools.create_export" => self.open_phase9_modal(Phase9ModalTab::CreateExport),
            "tools.space_audit" => self.open_phase9_modal(Phase9ModalTab::AuditPdfA),
            "tools.accessibility" => self.open_phase10_modal(Phase10ModalTab::Accessibility),
            "tools.preferences" => self.open_phase10_modal(Phase10ModalTab::Preferences),
            _ => {}
        }
    }

    fn handle_phase6_action(&mut self, action: Phase6Action, ctx: &egui::Context) {
        match action {
            Phase6Action::SwitchTab(id) => self.request_switch_tab(id),
            Phase6Action::CloseTab(id) => self.request_close_tab(id),
            Phase6Action::ReopenClosedTab => self.reopen_closed_tab(ctx),
            Phase6Action::RevealFile(path) => reveal_in_explorer(&path),
            Phase6Action::RunSearch {
                query,
                case_sensitive,
            } => {
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::SearchDocument {
                        generation: self.doc_generation,
                        query,
                        case_sensitive,
                    });
                }
            }
            Phase6Action::ClearSearch => {
                self.phase6_ui.search_hits.clear();
                self.phase6_ui.active_hit_index = None;
            }
            Phase6Action::StepSearch(delta) => self.step_search(delta),
            Phase6Action::JumpToPage(pi) => {
                self.current_page = pi;
                self.pending_page_jump = Some(pi);
                if self.phase6_ui.view_layout == ViewLayout::SinglePage {
                    self.pending_scroll_offset = Some(ScrollTarget { offset: Vec2::ZERO });
                }
            }
            Phase6Action::ExecuteCommand(id) => self.execute_palette_command(id, ctx),
            Phase6Action::RecoverSnapshot(entry) => {
                if let Ok(bytes) = std::fs::read(&entry.pdf_path)
                    && let Some(worker) = self.worker.as_ref()
                {
                    clear_recovery_entry(&default_recovery_dir(), &entry.id);
                    self.phase6_ui.recovery_entries.retain(|e| e.id != entry.id);
                    if self.phase6_ui.recovery_entries.is_empty() {
                        self.phase6_ui.recovery_modal_open = false;
                    }
                    self.doc_generation = self.doc_generation.wrapping_add(1);
                    self.is_loading = true;
                    self.loading_name = Some(entry.display_name.clone());
                    let _ = worker.send(WorkerCommand::OpenBytes {
                        generation: self.doc_generation,
                        name: entry.display_name,
                        bytes,
                        password: None,
                    });
                }
            }
            Phase6Action::DiscardRecovery(entry) => {
                clear_recovery_entry(&default_recovery_dir(), &entry.id);
                self.phase6_ui.recovery_entries.retain(|e| e.id != entry.id);
                if self.phase6_ui.recovery_entries.is_empty() {
                    self.phase6_ui.recovery_modal_open = false;
                }
            }
            Phase6Action::DismissRecoveryModal => {
                self.phase6_ui.recovery_modal_open = false;
            }
            Phase6Action::ConfirmSaveThenClose(target) => {
                self.phase6_ui.close_confirm = None;
                match target {
                    CloseConfirmTarget::CloseTab(id) => {
                        self.phase6_ui.pending_tab_close = Some(id);
                    }
                    CloseConfirmTarget::QuitApp => {
                        self.phase6_ui.pending_quit_after_save = true;
                    }
                }
                self.save_document(false);
            }
            Phase6Action::ConfirmDiscardThenClose(target) => {
                self.phase6_ui.close_confirm = None;
                match target {
                    CloseConfirmTarget::CloseTab(id) => self.finish_close_tab(id),
                    CloseConfirmTarget::QuitApp => {
                        for tab in &self.phase6_ui.tabs {
                            clear_recovery_entry(&default_recovery_dir(), &tab.recovery_id);
                        }
                        self.force_close_window = true;
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    }
                }
            }
            Phase6Action::CancelCloseConfirm => {
                self.phase6_ui.close_confirm = None;
                self.phase6_ui.pending_tab_close = None;
                self.phase6_ui.pending_quit_after_save = false;
            }
        }
    }

    fn open_phase7_modal(&mut self, tab: Phase7ModalTab) {
        self.phase7_ui.open = true;
        self.phase7_ui.active_tab = tab;
        if self.document.is_some()
            && let Some(worker) = self.worker.as_ref()
        {
            let _ = worker.send(WorkerCommand::InspectPhase7 {
                generation: self.doc_generation,
            });
        }
    }

    fn handle_phase7_action(&mut self, action: Phase7Action) {
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        let generation = self.doc_generation;
        match action {
            Phase7Action::Refresh => {
                let _ = worker.send(WorkerCommand::InspectPhase7 { generation });
            }
            Phase7Action::ApplySecurity(settings) => {
                let _ = worker.send(WorkerCommand::ApplySecurity {
                    generation,
                    settings,
                });
            }
            Phase7Action::RemoveSecurity(password) => {
                let _ = worker.send(WorkerCommand::RemoveSecurity {
                    generation,
                    password,
                });
            }
            Phase7Action::SaveNow => {
                self.save_document(false);
            }
            Phase7Action::ToggleLayer { id, visible } => {
                let _ = worker.send(WorkerCommand::ToggleLayer {
                    generation,
                    layer_id: id,
                    visible,
                });
            }
            Phase7Action::AddAttachmentPickFile => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("Attach File to PDF")
                    .pick_file()
                    && let Ok(data) = std::fs::read(&path)
                {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "attachment.bin".to_string());
                    let _ = worker.send(WorkerCommand::AddAttachment {
                        generation,
                        name,
                        data,
                        description: None,
                    });
                }
            }
            Phase7Action::ExtractAttachmentPickDest(name) => {
                if let Some(target_path) = rfd::FileDialog::new()
                    .set_title("Save Embedded Attachment")
                    .set_file_name(&name)
                    .save_file()
                {
                    let _ = worker.send(WorkerCommand::ExtractAttachment {
                        generation,
                        name,
                        target_path,
                    });
                }
            }
            Phase7Action::DeleteAttachment(name) => {
                let _ = worker.send(WorkerCommand::DeleteAttachment { generation, name });
            }
            Phase7Action::RunBatchRedact {
                patterns,
                custom_words,
                fill_rgb,
            } => {
                let _ = worker.send(WorkerCommand::ScanAndRedactPatterns {
                    generation,
                    patterns,
                    custom_words,
                    fill_rgb,
                });
            }
        }
    }

    fn open_phase8_modal(&mut self, tab: Phase8ModalTab) {
        self.phase8_ui.open = true;
        self.phase8_ui.active_tab = tab;
        if self.document.is_some()
            && let Some(worker) = self.worker.as_ref()
        {
            let _ = worker.send(WorkerCommand::InspectPhase8 {
                generation: self.doc_generation,
            });
        }
    }

    fn handle_phase8_action(&mut self, action: Phase8Action) {
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        let generation = self.doc_generation;
        match action {
            Phase8Action::Refresh => {
                let _ = worker.send(WorkerCommand::InspectPhase8 { generation });
            }
            Phase8Action::SendToPrinter(settings) => {
                let _ = worker.send(WorkerCommand::PrintDocument {
                    generation,
                    settings,
                    export_only_path: None,
                });
            }
            Phase8Action::ExportPrintPdf(settings) => {
                if let Some(target) = rfd::FileDialog::new()
                    .set_title("Export Print-Ready PDF")
                    .add_filter("PDF Document", &["pdf"])
                    .set_file_name("print-ready.pdf")
                    .save_file()
                {
                    let _ = worker.send(WorkerCommand::PrintDocument {
                        generation,
                        settings,
                        export_only_path: Some(target),
                    });
                }
            }
            Phase8Action::ApplyWatermark(opts) => {
                let _ = worker.send(WorkerCommand::ApplyWatermark { generation, opts });
            }
            Phase8Action::ApplyBackground { rgb, page_range } => {
                let _ = worker.send(WorkerCommand::ApplyBackground {
                    generation,
                    rgb,
                    page_range,
                });
            }
            Phase8Action::ApplyHeadersFooters(opts) => {
                let _ = worker.send(WorkerCommand::ApplyHeadersFooters { generation, opts });
            }
            Phase8Action::ApplyBates(opts) => {
                let _ = worker.send(WorkerCommand::ApplyBates { generation, opts });
            }
            Phase8Action::AddLink {
                page_index,
                rect_pt,
                target,
            } => {
                let _ = worker.send(WorkerCommand::AddLink {
                    generation,
                    page_index,
                    rect_pt,
                    target,
                });
            }
            Phase8Action::DeleteLink(annot_id) => {
                let _ = worker.send(WorkerCommand::DeleteLink {
                    generation,
                    annot_id,
                });
            }
            Phase8Action::ComparePickFile => {
                if let Some(other_path) = rfd::FileDialog::new()
                    .set_title("Choose PDF to Compare")
                    .add_filter("PDF Document", &["pdf"])
                    .pick_file()
                {
                    self.phase8_ui.last_compare_name = other_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned());
                    let _ = worker.send(WorkerCommand::CompareWithFile {
                        generation,
                        other_path,
                    });
                }
            }
            Phase8Action::AddStamp {
                page_index,
                rect_pt,
                label,
                color_rgb,
                include_date,
            } => {
                let _ = worker.send(WorkerCommand::AddStamp {
                    generation,
                    page_index,
                    rect_pt,
                    label,
                    color_rgb,
                    include_date,
                });
            }
            Phase8Action::ExportXfdfPickFile => {
                if let Some(target_path) = rfd::FileDialog::new()
                    .set_title("Export Comments as XFDF")
                    .add_filter("XFDF XML", &["xfdf"])
                    .set_file_name("comments.xfdf")
                    .save_file()
                {
                    let _ = worker.send(WorkerCommand::ExportXfdf {
                        generation,
                        target_path,
                    });
                }
            }
            Phase8Action::ImportXfdfPickFile => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("Import Comments from XFDF")
                    .add_filter("XFDF XML", &["xfdf", "xml"])
                    .pick_file()
                    && let Ok(xml) = std::fs::read_to_string(&path)
                {
                    let _ = worker.send(WorkerCommand::ImportXfdf { generation, xml });
                }
            }
        }
    }

    fn open_phase9_modal(&mut self, tab: Phase9ModalTab) {
        self.phase9_ui.open = true;
        self.phase9_ui.active_tab = tab;
        if self.document.is_some()
            && let Some(worker) = self.worker.as_ref()
        {
            match tab {
                Phase9ModalTab::AuthorForms => {
                    let _ = worker.send(WorkerCommand::InspectPhase9 {
                        generation: self.doc_generation,
                    });
                }
                Phase9ModalTab::AuditPdfA => {
                    let _ = worker.send(WorkerCommand::RunSpaceAudit {
                        generation: self.doc_generation,
                    });
                }
                _ => {}
            }
        }
    }

    fn handle_phase9_action(&mut self, action: Phase9Action) {
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        let generation = self.doc_generation;
        match action {
            Phase9Action::RefreshForms => {
                let _ = worker.send(WorkerCommand::InspectPhase9 { generation });
            }
            Phase9Action::AddFormField(spec) => {
                let _ = worker.send(WorkerCommand::AddFormField { generation, spec });
            }
            Phase9Action::UpdateFormField {
                name,
                new_rect_pt,
                tooltip,
                calc_formula,
                options,
                read_only,
            } => {
                let _ = worker.send(WorkerCommand::UpdateFormField {
                    generation,
                    name,
                    new_rect_pt,
                    tooltip,
                    calc_formula,
                    options,
                    read_only,
                });
            }
            Phase9Action::DeleteFormField(name) => {
                let _ = worker.send(WorkerCommand::DeleteFormField { generation, name });
            }
            Phase9Action::ClearForms => {
                let _ = worker.send(WorkerCommand::ClearFormFields { generation });
            }
            Phase9Action::RecalculateForms => {
                let _ = worker.send(WorkerCommand::RecalculateFormFields { generation });
            }
            Phase9Action::RunOcrPreview {
                page_range,
                preprocess,
            } => {
                let total = self.document.as_ref().map(|d| d.page_count()).unwrap_or(0);
                let page_indices = if page_range.trim().is_empty() {
                    vec![self.current_page]
                } else {
                    repdf_core::parse_page_ranges(&page_range, total)
                        .unwrap_or_else(|_| vec![self.current_page])
                };
                let _ = worker.send(WorkerCommand::RunOcrPreview {
                    generation,
                    page_indices,
                    preprocess,
                });
            }
            Phase9Action::CommitVerifiedOcr(words) => {
                let _ = worker.send(WorkerCommand::CommitVerifiedOcr { generation, words });
                self.phase9_ui.ocr_words.clear();
            }
            Phase9Action::CreateFromImagesPick => {
                if let Some(paths) = rfd::FileDialog::new()
                    .set_title("Select Images to Combine into PDF")
                    .add_filter("Images", &["png", "jpg", "jpeg", "bmp", "webp"])
                    .pick_files()
                    && !paths.is_empty()
                {
                    let next_gen = self.doc_generation.wrapping_add(1);
                    self.doc_generation = next_gen;
                    self.is_loading = true;
                    self.loading_name = Some("Images.pdf".to_string());
                    let _ = worker.send(WorkerCommand::CreatePdfFromImages {
                        generation: next_gen,
                        paths,
                        name: "Images.pdf".to_string(),
                    });
                    self.phase9_ui.open = false;
                }
            }
            Phase9Action::CreateFromText { title, text } => {
                let next_gen = self.doc_generation.wrapping_add(1);
                self.doc_generation = next_gen;
                self.is_loading = true;
                self.loading_name = Some(format!("{}.pdf", title.trim()));
                let _ = worker.send(WorkerCommand::CreatePdfFromText {
                    generation: next_gen,
                    title,
                    text,
                });
                self.phase9_ui.open = false;
            }
            Phase9Action::ExportAs(fmt) => {
                let default_name = format!("export.{fmt}");
                if let Some(target_path) = rfd::FileDialog::new()
                    .set_title(format!("Export as {}", fmt.to_ascii_uppercase()))
                    .add_filter(&fmt.to_ascii_uppercase(), &[fmt.as_str()])
                    .set_file_name(&default_name)
                    .save_file()
                {
                    let _ = worker.send(WorkerCommand::ExportDocumentAs {
                        generation,
                        format: fmt,
                        target_path,
                        page_index: self.current_page,
                    });
                }
            }
            Phase9Action::RefreshAudit => {
                let _ = worker.send(WorkerCommand::RunSpaceAudit { generation });
            }
            Phase9Action::ApplyOptimize(opts) => {
                let _ = worker.send(WorkerCommand::ApplyAdvancedOptimize { generation, opts });
            }
        }
    }

    fn open_phase10_modal(&mut self, tab: Phase10ModalTab) {
        self.phase10_ui.open = true;
        self.phase10_ui.active_tab = tab;
        if tab == Phase10ModalTab::Accessibility
            && self.document.is_some()
            && let Some(worker) = self.worker.as_ref()
        {
            let _ = worker.send(WorkerCommand::InspectAccessibility {
                generation: self.doc_generation,
            });
        }
    }

    fn handle_phase10_action(&mut self, action: Phase10Action, ctx: &egui::Context) {
        match action {
            Phase10Action::RefreshA11y => {
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::InspectAccessibility {
                        generation: self.doc_generation,
                    });
                }
            }
            Phase10Action::ApplyA11yFixes {
                title,
                language,
                mark_tagged,
                set_tab_order,
                figure_alt,
            } => {
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::ApplyAccessibilityFixes {
                        generation: self.doc_generation,
                        title,
                        language,
                        mark_tagged,
                        set_tab_order,
                        figure_alt,
                    });
                }
            }
            Phase10Action::SavePreferences(prefs) => {
                let path = repdf_core::default_prefs_path();
                match repdf_core::save_preferences(&path, &prefs) {
                    Ok(()) => {
                        self.theme_mode = if prefs.dark_mode {
                            ThemeMode::Dark
                        } else {
                            ThemeMode::Light
                        };
                        theme::apply_theme(ctx, self.theme_mode);
                        self.pages_ui.rail_thumb_scale = prefs.default_thumb_scale.clamp(0.5, 1.5);
                        self.phase5_ui.annot_color = prefs.default_annot_color;
                        self.phase5_ui.annot_stroke_pt = prefs.default_stroke_pt.clamp(0.5, 24.0);
                        self.phase6_ui.view_layout = match prefs.default_layout.as_str() {
                            "single" => ViewLayout::SinglePage,
                            "twoup" => ViewLayout::TwoUp,
                            _ => ViewLayout::Continuous,
                        };
                        self.phase10_ui.prefs = prefs;
                        self.show_toast(ctx, "Preferences saved");
                    }
                    Err(err) => {
                        self.error_banner = Some(format!("Failed to save preferences: {err}"));
                    }
                }
            }
        }
    }

    fn open_file_dialog(&mut self) {
        let selected = rfd::FileDialog::new()
            .set_title("Open PDF Document")
            .add_filter("PDF Documents", &["pdf"])
            .pick_file();
        if let Some(path) = selected {
            self.open_file_path(path);
        }
    }

    fn open_file_path(&mut self, path: PathBuf) {
        let Some(worker) = self.worker.as_ref() else {
            self.error_banner = Some("PDF worker thread is not running.".to_string());
            return;
        };
        self.doc_generation = self.doc_generation.wrapping_add(1);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        self.is_loading = true;
        self.loading_name = Some(name);
        self.error_banner = None;
        self.password_prompt = None;

        if let Err(err) = worker.send(WorkerCommand::OpenFile {
            generation: self.doc_generation,
            path,
            password: None,
        }) {
            self.is_loading = false;
            self.error_banner = Some(err.to_string());
        }
    }

    fn save_document(&mut self, force_save_as: bool) {
        self.save_document_with_options(force_save_as, false);
    }

    fn save_document_with_options(&mut self, force_save_as: bool, optimize: bool) {
        let Some(doc) = self.document.as_ref() else {
            return;
        };
        let target_path = if force_save_as || doc.source_path.is_none() {
            rfd::FileDialog::new()
                .set_title(if optimize { "Save & Optimize PDF As" } else { "Save PDF As" })
                .add_filter("PDF Documents", &["pdf"])
                .set_file_name(&doc.display_name)
                .save_file()
        } else {
            doc.source_path.clone()
        };
        let Some(path) = target_path else {
            return;
        };
        let Some(worker) = self.worker.as_ref() else {
            self.error_banner = Some("PDF worker thread is not running.".to_string());
            return;
        };
        self.is_saving = true;
        self.error_banner = None;
        let _ = worker.send(WorkerCommand::SaveDocument {
            generation: self.doc_generation,
            target_path: path,
            is_save_as: force_save_as,
            optimize,
        });
    }

    fn handle_phase5_action(&mut self, action: Phase5Action) {
        match action {
            Phase5Action::OpenSignatureVault => {
                self.phase5_ui.refresh_signatures();
                self.phase5_ui.sig_modal_open = true;
            }
            Phase5Action::PlaceSignature { png_bytes, name } => {
                let Some(doc) = self.document.as_ref() else {
                    return;
                };
                let page_index = self.current_page;
                let Some(page) = doc.pages.get(page_index) else {
                    return;
                };
                let dims = image::load_from_memory(&png_bytes)
                    .map(|img| (img.width().max(1), img.height().max(1)))
                    .unwrap_or((160, 60));
                let w_pt = 160.0_f32.min(page.width_pt * 0.4);
                let h_pt = (w_pt * (dims.1 as f32 / dims.0 as f32)).max(24.0);
                let c = page.crop_box.center();
                let target_rect = PdfRectPt::new(c.x - w_pt * 0.5, c.y - h_pt * 0.5, c.x + w_pt * 0.5, c.y + h_pt * 0.5);
                let gid = self.alloc_graveyard_id();
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::InsertImage {
                        generation: self.doc_generation,
                        page_index,
                        image_bytes: Arc::from(png_bytes),
                        name,
                        target_rect_pt: target_rect,
                        graveyard_id: gid,
                    });
                }
            }
            Phase5Action::OpenForms => {
                self.phase5_ui.forms_modal_open = true;
                self.phase5_ui.forms_loading = true;
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::InspectFormFields {
                        generation: self.doc_generation,
                    });
                }
            }
            Phase5Action::ApplyFormValues(updates) => {
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::ApplyFormValues {
                        generation: self.doc_generation,
                        updates,
                    });
                }
            }
            Phase5Action::FlattenForms => {
                self.phase5_ui.forms_modal_open = false;
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::FlattenForms {
                        generation: self.doc_generation,
                    });
                }
            }
            Phase5Action::ApplyRedactions(marks) => {
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::ApplyRedactions {
                        generation: self.doc_generation,
                        marks,
                    });
                }
            }
            Phase5Action::RunOcrCurrentPage => {
                self.phase5_ui.ocr_running = true;
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::RunOcr {
                        generation: self.doc_generation,
                        page_indices: vec![self.current_page],
                    });
                }
            }
            Phase5Action::RunOcrAllPages => {
                if let Some(doc) = self.document.as_ref() {
                    let indices: Vec<usize> = (0..doc.page_count()).collect();
                    self.phase5_ui.ocr_running = true;
                    if let Some(worker) = self.worker.as_ref() {
                        let _ = worker.send(WorkerCommand::RunOcr {
                            generation: self.doc_generation,
                            page_indices: indices,
                        });
                    }
                }
            }
        }
    }

    fn pick_and_insert_image(&mut self, page_index: usize) {
        let selected = rfd::FileDialog::new()
            .set_title("Insert Image / Logo")
            .add_filter("Images", &["png", "jpg", "jpeg", "bmp", "webp"])
            .pick_file();
        let Some(path) = selected else {
            return;
        };
        self.insert_image_from_path(page_index, &path, None);
    }

    fn pick_and_replace_image(&mut self, page_index: usize, object_index: usize) {
        let selected = rfd::FileDialog::new()
            .set_title("Replace Image / Logo")
            .add_filter("Images", &["png", "jpg", "jpeg", "bmp", "webp"])
            .pick_file();
        let Some(path) = selected else {
            return;
        };
        let bytes = match std::fs::read(&path) {
            Ok(b) => Arc::<[u8]>::from(b),
            Err(err) => {
                self.error_banner = Some(format!("Failed to read image: {err}"));
                return;
            }
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "image".to_string());
        let old_gid = self.alloc_graveyard_id();
        if let Some(worker) = self.worker.as_ref() {
            let _ = worker.send(WorkerCommand::ReplaceImage {
                generation: self.doc_generation,
                page_index,
                object_index,
                image_bytes: bytes,
                name,
                old_graveyard_id: Some(old_gid),
            });
        }
    }

    fn insert_image_from_path(
        &mut self,
        page_index: usize,
        path: &Path,
        drop_center_pdf: Option<Point2D>,
    ) {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(err) => {
                self.error_banner = Some(format!("Failed to read `{}`: {err}", path.display()));
                return;
            }
        };
        let Ok(dims) = image::load_from_memory(&bytes).map(|img| (img.width(), img.height())) else {
            self.error_banner = Some(format!("Unsupported or invalid image: `{}`", path.display()));
            return;
        };
        let Some(doc) = self.document.as_ref() else {
            return;
        };
        let Some(page) = doc.pages.get(page_index) else {
            return;
        };

        let iw = dims.0.max(1) as f32;
        let ih = dims.1.max(1) as f32;
        let max_pt = 180.0_f32.min(page.width_pt * 0.45).max(48.0);
        let scale = (max_pt / iw.max(ih)).min(1.0);
        let (w_pt, h_pt) = (iw * scale, ih * scale);
        let center = drop_center_pdf.unwrap_or_else(|| page.crop_box.center());
        let target_rect = PdfRectPt::new(
            center.x - w_pt * 0.5,
            center.y - h_pt * 0.5,
            center.x + w_pt * 0.5,
            center.y + h_pt * 0.5,
        );

        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "image.png".to_string());
        let gid = self.alloc_graveyard_id();
        if let Some(worker) = self.worker.as_ref() {
            let _ = worker.send(WorkerCommand::InsertImage {
                generation: self.doc_generation,
                page_index,
                image_bytes: Arc::<[u8]>::from(bytes),
                name,
                target_rect_pt: target_rect,
                graveyard_id: gid,
            });
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let (dropped, pointer_pos) = ctx.input(|i| {
            (
                i.raw.dropped_files.clone(),
                i.pointer.hover_pos().or(i.pointer.latest_pos()),
            )
        });
        let Some(file) = dropped.into_iter().next() else {
            return;
        };
        let path = file.path().to_path_buf();
        let is_image = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "png" | "jpg" | "jpeg" | "bmp" | "webp"
                )
            });

        if is_image && self.document.is_some() {
            let (page_idx, drop_pdf) = self.resolve_drop_target(pointer_pos);
            self.insert_image_from_path(page_idx, &path, drop_pdf);
        } else {
            self.open_file_path(path);
        }
    }

    fn resolve_drop_target(&self, pointer_pos: Option<Pos2>) -> (usize, Option<Point2D>) {
        if let (Some(pos), Some(doc)) = (pointer_pos, self.document.as_ref()) {
            for (&page_idx, &srect) in &self.last_page_screen_rects {
                if pos.x >= srect.min_x
                    && pos.x <= srect.max_x
                    && pos.y >= srect.min_y
                    && pos.y <= srect.max_y
                    && let Some(page) = doc.pages.get(page_idx)
                {
                    let xform = PageCoordinateTransform::new(
                        page.crop_box,
                        page.rotation_degrees,
                        srect,
                    );
                    return (page_idx, Some(xform.screen_to_pdf(Point2D::new(pos.x, pos.y))));
                }
            }
        }
        (self.current_page, None)
    }

    fn undo(&mut self, ctx: &egui::Context) {
        let Some(cmd) = self.history.undo().cloned() else {
            return;
        };
        self.apply_command_direction(&cmd, false);
        self.sync_window_title(ctx);
    }

    fn redo(&mut self, ctx: &egui::Context) {
        let Some(cmd) = self.history.redo().cloned() else {
            return;
        };
        self.apply_command_direction(&cmd, true);
        self.sync_window_title(ctx);
    }

    fn apply_command_direction(&mut self, cmd: &DocumentCommand, forward: bool) {
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        let generation = self.doc_generation;
        match cmd {
            DocumentCommand::TransformObject {
                page_index,
                object_index,
                old_matrix,
                new_matrix,
                ..
            } => {
                let target_m = if forward { *new_matrix } else { *old_matrix };
                if let Some(objs) = self.page_objects.get_mut(page_index)
                    && let Some(o) = objs.get_mut(*object_index)
                {
                    o.matrix = target_m;
                }
                let _ = worker.send(WorkerCommand::ApplyObjectTransform {
                    generation,
                    page_index: *page_index,
                    object_index: *object_index,
                    matrix: target_m,
                });
            }
            DocumentCommand::TransformMultiple {
                page_index, items, ..
            } => {
                let mapped: Vec<_> = items
                    .iter()
                    .map(|&(idx, old_m, new_m)| (idx, if forward { new_m } else { old_m }))
                    .collect();
                if let Some(objs) = self.page_objects.get_mut(page_index) {
                    for &(idx, target_m) in &mapped {
                        if let Some(o) = objs.get_mut(idx) {
                            o.matrix = target_m;
                        }
                    }
                }
                let _ = worker.send(WorkerCommand::ApplyMultipleTransforms {
                    generation,
                    page_index: *page_index,
                    items: mapped,
                });
            }
            DocumentCommand::SetOpacity {
                page_index,
                object_index,
                old_opacity,
                new_opacity,
            } => {
                let _ = worker.send(WorkerCommand::SetObjectOpacity {
                    generation,
                    page_index: *page_index,
                    object_index: *object_index,
                    opacity: if forward { *new_opacity } else { *old_opacity },
                });
            }
            DocumentCommand::ReorderObject {
                page_index,
                from_index,
                to_index,
            } => {
                let _ = worker.send(WorkerCommand::ReorderObject {
                    generation,
                    page_index: *page_index,
                    from_index: if forward { *from_index } else { *to_index },
                    to_index: if forward { *to_index } else { *from_index },
                });
            }
            DocumentCommand::DeleteObject {
                page_index,
                object_index,
                graveyard_id,
            } => {
                if forward {
                    let _ = worker.send(WorkerCommand::DeleteObject {
                        generation,
                        page_index: *page_index,
                        object_index: *object_index,
                        graveyard_id: *graveyard_id,
                    });
                } else {
                    let _ = worker.send(WorkerCommand::RestoreObject {
                        generation,
                        page_index: *page_index,
                        target_index: *object_index,
                        graveyard_id: *graveyard_id,
                    });
                }
            }
            DocumentCommand::InsertImage {
                page_index,
                object_index,
                graveyard_id,
                ..
            }
            | DocumentCommand::DuplicateObject {
                page_index,
                new_object_index: object_index,
                graveyard_id,
                ..
            } => {
                if forward {
                    let _ = worker.send(WorkerCommand::RestoreObject {
                        generation,
                        page_index: *page_index,
                        target_index: *object_index,
                        graveyard_id: *graveyard_id,
                    });
                } else {
                    let _ = worker.send(WorkerCommand::DeleteObject {
                        generation,
                        page_index: *page_index,
                        object_index: *object_index,
                        graveyard_id: *graveyard_id,
                    });
                }
            }
            DocumentCommand::ReplaceImage {
                page_index,
                object_index,
                old_graveyard_id,
                new_bytes,
                new_name,
            } => {
                if forward {
                    let _ = worker.send(WorkerCommand::ReplaceImage {
                        generation,
                        page_index: *page_index,
                        object_index: *object_index,
                        image_bytes: Arc::clone(new_bytes),
                        name: new_name.clone(),
                        old_graveyard_id: None,
                    });
                } else {
                    let _ = worker.send(WorkerCommand::RestoreReplacedImage {
                        generation,
                        page_index: *page_index,
                        object_index: *object_index,
                        graveyard_id: *old_graveyard_id,
                    });
                }
            }
            DocumentCommand::AdjustImage {
                page_index,
                object_index,
                old_crop,
                new_crop,
                old_opacity,
                new_opacity,
                old_matrix,
                new_matrix,
            } => {
                let _ = worker.send(WorkerCommand::AdjustImage {
                    generation,
                    page_index: *page_index,
                    object_index: *object_index,
                    crop: if forward { *new_crop } else { *old_crop },
                    opacity: if forward { *new_opacity } else { *old_opacity },
                    matrix_override: Some(if forward { *new_matrix } else { *old_matrix }),
                });
            }
            DocumentCommand::ReplaceDocumentBytes {
                before_bytes,
                after_bytes,
                ..
            } => {
                let target = if forward { after_bytes } else { before_bytes };
                let _ = worker.send(WorkerCommand::RestoreDocumentBytes {
                    generation,
                    bytes: Arc::clone(target),
                });
            }
            DocumentCommand::UpdateMetadata {
                old_mutation,
                new_mutation,
                ..
            } => {
                let target = if forward {
                    Some(new_mutation.clone())
                } else {
                    old_mutation.clone()
                };
                let _ = worker.send(WorkerCommand::RestoreMetadataState {
                    generation,
                    mutation: target,
                });
            }
            DocumentCommand::ReplaceTextBlock {
                page_index,
                graveyard_id,
                ..
            }
            | DocumentCommand::InsertTextBlock {
                page_index,
                graveyard_id,
            } => {
                let _ = worker.send(WorkerCommand::SwapTextGroup {
                    generation,
                    page_index: *page_index,
                    graveyard_id: *graveyard_id,
                    to_new: forward,
                });
            }
        }
    }

    fn ensure_system_fonts_loaded(&mut self) {
        if self.text_ui.fonts_requested {
            return;
        }
        if let Some(worker) = self.worker.as_ref() {
            self.text_ui.fonts_requested = true;
            let _ = worker.send(WorkerCommand::ListSystemFonts);
        }
    }

    fn handle_text_edit_action(&mut self, action: TextEditAction) {
        match action {
            TextEditAction::Cancel => {
                self.sync_inspector_visibility();
            }
            TextEditAction::Commit(edit) => {
                let gid = self.alloc_graveyard_id();
                if let Some(worker) = self.worker.as_ref() {
                    if edit.is_new_box {
                        let _ = worker.send(WorkerCommand::AddTextBlock {
                            generation: self.doc_generation,
                            page_index: edit.page_index,
                            text: edit.text,
                            style: edit.style,
                            origin_pt: edit.baseline_origin_pt,
                            graveyard_id: gid,
                        });
                    } else {
                        let preserve_original_font = edit.preserves_original_font();
                        let _ = worker.send(WorkerCommand::CommitTextBlock {
                            generation: self.doc_generation,
                            label: "Edit Text".to_string(),
                            page_index: edit.page_index,
                            member_indices: edit.member_indices,
                            new_text: edit.text,
                            style: edit.style,
                            block_bounds_pt: edit.block_bounds_pt,
                            baseline_origin_pt: edit.baseline_origin_pt,
                            line_height_pt: edit.line_height_pt,
                            rotation_deg: edit.rotation_deg,
                            original_was_subset: edit.has_subset_font,
                            preserve_original_font,
                            graveyard_id: gid,
                        });
                    }
                }
            }
            TextEditAction::ApplyStyleToBlock {
                page_index,
                block,
                style,
            } => {
                let gid = self.alloc_graveyard_id();
                let preserve_original_font = style
                    .font_family
                    .eq_ignore_ascii_case(&block.style.font_family)
                    && style.bold == block.style.bold
                    && style.italic == block.style.italic;
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::CommitTextBlock {
                        generation: self.doc_generation,
                        label: "Style Text".to_string(),
                        page_index,
                        member_indices: block.member_object_indices,
                        new_text: block.text,
                        style,
                        block_bounds_pt: block.bounds_pt,
                        baseline_origin_pt: block.baseline_origin_pt,
                        line_height_pt: block.line_height_pt,
                        rotation_deg: block.rotation_deg,
                        original_was_subset: block.has_subset_font,
                        preserve_original_font,
                        graveyard_id: gid,
                    });
                }
            }
        }
    }

    fn open_metadata_manager(&mut self, force_reload: bool) {
        self.metadata_ui.open = true;
        let needs_load = force_reload
            || self.metadata_ui.baseline.is_none()
            || self.metadata_ui.bound_generation != self.doc_generation;
        if needs_load && self.document.is_some()
            && let Some(worker) = self.worker.as_ref()
        {
            self.metadata_ui.loading = true;
            let _ = worker.send(WorkerCommand::LoadMetadata {
                generation: self.doc_generation,
            });
        }
    }

    fn handle_pages_actions(&mut self, actions: Vec<PagesAction>, ctx: &egui::Context) {
        for act in actions {
            match act {
                PagesAction::JumpToPage(page_idx) => {
                    self.current_page = page_idx;
                    self.pending_page_jump = Some(page_idx);
                    self.ensure_page_inspected(page_idx);
                }
                PagesAction::OpenPageInEditor(page_idx) => {
                    self.current_page = page_idx;
                    self.pending_page_jump = Some(page_idx);
                    self.active_mode = AppMode::SelectEdit;
                    self.ensure_page_inspected(page_idx);
                    self.sync_inspector_visibility();
                }
                PagesAction::Reorder { new_order } => {
                    self.dispatch_page_op("Reorder Pages", PageOperation::Reorder { new_order });
                }
                PagesAction::Rotate {
                    indices,
                    delta_degrees,
                } => {
                    let label = if delta_degrees > 0 {
                        "Rotate Page CW"
                    } else {
                        "Rotate Page CCW"
                    };
                    self.dispatch_page_op(
                        label,
                        PageOperation::Rotate {
                            page_indices: indices,
                            delta_degrees,
                        },
                    );
                }
                PagesAction::Delete { indices } => {
                    self.pages_ui.selected_pages.clear();
                    self.dispatch_page_op("Delete Page(s)", PageOperation::Delete { page_indices: indices });
                }
                PagesAction::Duplicate { indices } => {
                    let insert_after = indices.iter().copied().max();
                    self.dispatch_page_op(
                        "Duplicate Page(s)",
                        PageOperation::Duplicate {
                            page_indices: indices,
                            insert_after,
                        },
                    );
                }
                PagesAction::InsertBlank {
                    at_index,
                    width_pt,
                    height_pt,
                    label,
                } => {
                    self.dispatch_page_op(
                        &label,
                        PageOperation::InsertBlank {
                            at_index,
                            width_pt,
                            height_pt,
                        },
                    );
                }
                PagesAction::MergePdf { insert_at } => {
                    let picked = rfd::FileDialog::new()
                        .set_title("Merge PDF Document")
                        .add_filter("PDF Documents", &["pdf"])
                        .pick_file();
                    if let Some(path) = picked {
                        match std::fs::read(&path) {
                            Ok(pdf_bytes) => {
                                self.dispatch_page_op(
                                    "Merge PDF",
                                    PageOperation::MergeBytes {
                                        pdf_bytes,
                                        insert_at,
                                    },
                                );
                            }
                            Err(err) => {
                                self.error_banner =
                                    Some(format!("Failed to read `{}`: {err}", path.display()));
                            }
                        }
                    }
                }
                PagesAction::ApplyCrop { indices, margins } => {
                    self.dispatch_page_op(
                        "Crop Pages",
                        PageOperation::Crop {
                            page_indices: indices,
                            margins,
                        },
                    );
                }
                PagesAction::ResetCrop { indices } => {
                    self.dispatch_page_op(
                        "Reset CropBox",
                        PageOperation::ResetCrop {
                            page_indices: indices,
                        },
                    );
                }
                PagesAction::ExtractToFile { indices } => {
                    let default_name = self
                        .document
                        .as_ref()
                        .map(|d| {
                            let stem = d.display_name.strip_suffix(".pdf").unwrap_or(&d.display_name);
                            format!("{stem}_extracted.pdf")
                        })
                        .unwrap_or_else(|| "extracted.pdf".to_string());
                    let picked = rfd::FileDialog::new()
                        .set_title("Extract Pages As")
                        .add_filter("PDF Documents", &["pdf"])
                        .set_file_name(&default_name)
                        .save_file();
                    if let Some(target_path) = picked
                        && let Some(worker) = self.worker.as_ref()
                    {
                        let _ = worker.send(WorkerCommand::ExtractPagesToFile {
                            generation: self.doc_generation,
                            page_indices: indices,
                            target_path,
                        });
                    }
                }
            }
        }
        let _ = ctx;
    }

    fn dispatch_page_op(&mut self, label: &str, op: PageOperation) {
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        let _ = worker.send(WorkerCommand::ApplyPageOp {
            generation: self.doc_generation,
            label: label.to_string(),
            op,
        });
    }

    fn interact_phase5_overlay(
        &mut self,
        ui: &mut egui::Ui,
        p: ThemePalette,
        doc: &DocumentSummary,
        visible_page_rects: &HashMap<usize, ScreenRect>,
        pointer_pos: Option<Pos2>,
        pressed: bool,
        released: bool,
    ) {
        let color_rgb = self.phase5_ui.annot_color;
        let stroke_pt = self.phase5_ui.annot_stroke_pt;
        let ink_opacity = self.phase5_ui.annot_opacity.clamp(0.10, 1.0);
        let preview_col = Color32::from_rgba_unmultiplied(
            color_rgb[0],
            color_rgb[1],
            color_rgb[2],
            if self.phase5_ui.annot_tool == AnnotTool::Ink {
                (ink_opacity * 255.0).round() as u8
            } else {
                255
            },
        );

        if let Some(mut drag) = self.phase5_drag.take() {
            let drag_page = match &drag {
                Phase5Drag::AnnotRect { page_index, .. }
                | Phase5Drag::AnnotInk { page_index, .. }
                | Phase5Drag::RedactRect { page_index, .. } => *page_index,
            };
            if let (Some(pos), Some(&srect), Some(page)) = (
                pointer_pos,
                visible_page_rects.get(&drag_page),
                doc.pages.get(drag_page),
            ) {
                let xform = PageCoordinateTransform::new(page.crop_box, page.rotation_degrees, srect);
                let ptr_pdf = xform.screen_to_pdf(Point2D::new(pos.x, pos.y));
                match &mut drag {
                    Phase5Drag::AnnotRect { current_pdf, .. }
                    | Phase5Drag::RedactRect { current_pdf, .. } => *current_pdf = ptr_pdf,
                    Phase5Drag::AnnotInk { points_pdf, .. } => {
                        let append = points_pdf
                            .last()
                            .is_none_or(|prev| (prev.x - ptr_pdf.x).hypot(prev.y - ptr_pdf.y) >= 0.6);
                        if append {
                            points_pdf.push(ptr_pdf);
                        }
                    }
                }

                // Live vector preview while dragging
                let painter = ui.painter();
                match &drag {
                    Phase5Drag::AnnotRect {
                        tool,
                        start_pdf,
                        current_pdf,
                        ..
                    } => {
                        if *tool == AnnotTool::Arrow {
                            let a = xform.pdf_to_screen(*start_pdf);
                            let b = xform.pdf_to_screen(*current_pdf);
                            painter.line_segment(
                                [Pos2::new(a.x, a.y), Pos2::new(b.x, b.y)],
                                Stroke::new((stroke_pt * xform.scale()).max(1.5), preview_col),
                            );
                        } else {
                            let pdf_r = PdfRectPt::new(
                                start_pdf.x,
                                start_pdf.y,
                                current_pdf.x,
                                current_pdf.y,
                            )
                            .normalized();
                            let sr = xform.pdf_rect_to_screen(pdf_r);
                            let er = Rect::from_min_max(
                                Pos2::new(sr.min_x, sr.min_y),
                                Pos2::new(sr.max_x, sr.max_y),
                            );
                            if *tool == AnnotTool::Highlight {
                                painter.rect_filled(
                                    er,
                                    CornerRadius::ZERO,
                                    Color32::from_rgba_unmultiplied(
                                        color_rgb[0],
                                        color_rgb[1],
                                        color_rgb[2],
                                        96,
                                    ),
                                );
                                painter.rect_stroke(
                                    er,
                                    CornerRadius::ZERO,
                                    Stroke::new(1.5, preview_col),
                                    StrokeKind::Inside,
                                );
                            } else if *tool == AnnotTool::Underline {
                                let y = er.bottom() + 1.6 * xform.scale();
                                painter.line_segment(
                                    [Pos2::new(er.left(), y), Pos2::new(er.right(), y)],
                                    Stroke::new((1.3 * xform.scale()).max(1.5), preview_col),
                                );
                            } else {
                                painter.rect_stroke(
                                    er,
                                    CornerRadius::ZERO,
                                    Stroke::new(1.5, preview_col),
                                    StrokeKind::Inside,
                                );
                            }
                        }
                    }
                    Phase5Drag::AnnotInk { points_pdf, .. } => {
                        let sw = (stroke_pt * xform.scale()).max(1.2);
                        for pair in points_pdf.windows(2) {
                            let a = xform.pdf_to_screen(pair[0]);
                            let b = xform.pdf_to_screen(pair[1]);
                            let pa = Pos2::new(a.x, a.y);
                            let pb = Pos2::new(b.x, b.y);
                            painter.line_segment([pa, pb], Stroke::new(sw, preview_col));
                            painter.circle_filled(pb, sw * 0.5, preview_col);
                        }
                        if points_pdf.len() == 1 {
                            let a = xform.pdf_to_screen(points_pdf[0]);
                            painter.circle_filled(Pos2::new(a.x, a.y), sw * 0.5, preview_col);
                        }
                    }
                    Phase5Drag::RedactRect {
                        start_pdf,
                        current_pdf,
                        ..
                    } => {
                        let pdf_r = PdfRectPt::new(
                            start_pdf.x,
                            start_pdf.y,
                            current_pdf.x,
                            current_pdf.y,
                        )
                        .normalized();
                        let sr = xform.pdf_rect_to_screen(pdf_r);
                        let er = Rect::from_min_max(
                            Pos2::new(sr.min_x, sr.min_y),
                            Pos2::new(sr.max_x, sr.max_y),
                        );
                        painter.rect_filled(
                            er,
                            CornerRadius::ZERO,
                            Color32::from_rgba_unmultiplied(193, 95, 60, 72),
                        );
                        painter.rect_stroke(
                            er,
                            CornerRadius::ZERO,
                            Stroke::new(1.5, p.accent_primary),
                            StrokeKind::Inside,
                        );
                    }
                }
            }

            if released {
                self.commit_phase5_drag(drag);
            } else {
                self.phase5_drag = Some(drag);
            }
            return;
        }

        // Subtle live brush preview ring when hovering a page in Free Draw mode.
        if self.active_mode == AppMode::Annotate
            && self.phase5_ui.annot_tool == AnnotTool::Ink
            && let Some(pos) = pointer_pos
        {
            for (&page_idx, &srect) in visible_page_rects {
                if pos.x >= srect.min_x && pos.x <= srect.max_x && pos.y >= srect.min_y && pos.y <= srect.max_y
                    && let Some(page) = doc.pages.get(page_idx)
                {
                    let xform = PageCoordinateTransform::new(page.crop_box, page.rotation_degrees, srect);
                    let radius = (stroke_pt * xform.scale() * 0.5).max(2.5);
                    ui.painter().circle_filled(pos, radius, preview_col);
                    ui.painter().circle_stroke(pos, radius, Stroke::new(1.0, p.text_ink));
                    break;
                }
            }
        }

        if pressed && let Some(pos) = pointer_pos {
            for (&page_idx, &srect) in visible_page_rects {
                if pos.x < srect.min_x
                    || pos.x > srect.max_x
                    || pos.y < srect.min_y
                    || pos.y > srect.max_y
                {
                    continue;
                }
                let Some(page) = doc.pages.get(page_idx) else {
                    continue;
                };
                let xform = PageCoordinateTransform::new(page.crop_box, page.rotation_degrees, srect);
                let ptr_pdf = xform.screen_to_pdf(Point2D::new(pos.x, pos.y));
                if self.active_mode == AppMode::Redact {
                    self.phase5_drag = Some(Phase5Drag::RedactRect {
                        page_index: page_idx,
                        start_pdf: ptr_pdf,
                        current_pdf: ptr_pdf,
                    });
                } else {
                    let tool = self.phase5_ui.annot_tool;
                    if tool == AnnotTool::StickyNote {
                        let contents = self.phase5_ui.sticky_note_draft.clone();
                        if let Some(worker) = self.worker.as_ref() {
                            let _ = worker.send(WorkerCommand::AddAnnotation {
                                generation: self.doc_generation,
                                label: "Sticky Note".to_string(),
                                annotation: NewAnnotation::StickyNote {
                                    page_index: page_idx,
                                    origin_pt: ptr_pdf,
                                    contents,
                                    color_rgb,
                                },
                            });
                        }
                    } else if tool == AnnotTool::Ink {
                        self.phase5_drag = Some(Phase5Drag::AnnotInk {
                            page_index: page_idx,
                            points_pdf: vec![ptr_pdf],
                        });
                    } else {
                        self.phase5_drag = Some(Phase5Drag::AnnotRect {
                            page_index: page_idx,
                            tool,
                            start_pdf: ptr_pdf,
                            current_pdf: ptr_pdf,
                        });
                    }
                }
                break;
            }
        }
    }

    fn commit_phase5_drag(&mut self, drag: Phase5Drag) {
        let color_rgb = self.phase5_ui.annot_color;
        let stroke_width_pt = self.phase5_ui.annot_stroke_pt;
        match drag {
            Phase5Drag::RedactRect {
                page_index,
                start_pdf,
                current_pdf,
            } => {
                let rect = PdfRectPt::new(start_pdf.x, start_pdf.y, current_pdf.x, current_pdf.y)
                    .normalized();
                if rect.width() < 3.0 || rect.height() < 3.0 {
                    return;
                }
                let label = (!self.phase5_ui.redact_label.trim().is_empty())
                    .then(|| self.phase5_ui.redact_label.trim().to_string());
                self.phase5_ui.pending_redactions.push(RedactionMark {
                    page_index,
                    rect_pt: rect,
                    fill_rgb: self.phase5_ui.redact_fill_rgb,
                    label,
                });
            }
            Phase5Drag::AnnotInk {
                page_index,
                points_pdf,
            } => {
                if points_pdf.is_empty() {
                    return;
                }
                let op = self.phase5_ui.annot_opacity.clamp(0.10, 1.0);
                // Keep drawing visible immediately until the fresh PDFium raster lands.
                self.pending_ink_previews
                    .entry(page_index)
                    .or_default()
                    .push((points_pdf.clone(), color_rgb, stroke_width_pt, op));
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::AddAnnotation {
                        generation: self.doc_generation,
                        label: "Free Draw".to_string(),
                        annotation: NewAnnotation::Ink {
                            page_index,
                            strokes_pt: vec![points_pdf],
                            color_rgb,
                            stroke_width_pt,
                            opacity: op,
                        },
                    });
                }
            }
            Phase5Drag::AnnotRect {
                page_index,
                tool,
                start_pdf,
                current_pdf,
            } => {
                let raw_rect =
                    PdfRectPt::new(start_pdf.x, start_pdf.y, current_pdf.x, current_pdf.y)
                        .normalized();
                if raw_rect.width() < 3.0 && raw_rect.height() < 3.0 {
                    return;
                }
                // Text-snapping for Highlight / Underline / Strikeout when intersecting text runs.
                let snapped_rect = if matches!(
                    tool,
                    AnnotTool::Highlight | AnnotTool::Underline | AnnotTool::Strikeout
                ) && let Some(objs) = self.page_objects.get(&page_index)
                {
                    let mut union: Option<PdfRectPt> = None;
                    for o in objs {
                        if o.kind == PageObjectKind::Text && o.bounds_pt.intersects(raw_rect) {
                            let clipped = PdfRectPt::new(
                                raw_rect.left.max(o.bounds_pt.left),
                                o.bounds_pt.bottom,
                                raw_rect.right.min(o.bounds_pt.right),
                                o.bounds_pt.top,
                            )
                            .normalized();
                            union = Some(match union {
                                Some(u) => u.union(clipped),
                                None => clipped,
                            });
                        }
                    }
                    union.unwrap_or(raw_rect)
                } else {
                    raw_rect
                };

                let (label, annotation) = match tool {
                    AnnotTool::Highlight => (
                        "Highlight",
                        NewAnnotation::Highlight {
                            page_index,
                            rect_pt: snapped_rect,
                            color_rgb,
                        },
                    ),
                    AnnotTool::Underline => (
                        "Underline",
                        NewAnnotation::Underline {
                            page_index,
                            rect_pt: snapped_rect,
                            color_rgb,
                        },
                    ),
                    AnnotTool::Strikeout => (
                        "Strikeout",
                        NewAnnotation::Strikeout {
                            page_index,
                            rect_pt: snapped_rect,
                            color_rgb,
                        },
                    ),
                    AnnotTool::Rectangle => (
                        "Rectangle",
                        NewAnnotation::Rectangle {
                            page_index,
                            rect_pt: raw_rect,
                            color_rgb,
                            stroke_width_pt,
                        },
                    ),
                    AnnotTool::Arrow => (
                        "Arrow",
                        NewAnnotation::Arrow {
                            page_index,
                            start_pt: start_pdf,
                            end_pt: current_pdf,
                            color_rgb,
                            stroke_width_pt,
                        },
                    ),
                    _ => return,
                };
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::AddAnnotation {
                        generation: self.doc_generation,
                        label: label.to_string(),
                        annotation,
                    });
                }
            }
        }
    }

    fn handle_metadata_action(&mut self, action: MetadataAction) {
        match action {
            MetadataAction::Close => {
                self.metadata_ui.open = false;
                if self.active_mode == AppMode::Metadata {
                    self.active_mode = AppMode::SelectEdit;
                }
            }
            MetadataAction::Reload => {
                self.open_metadata_manager(true);
            }
            MetadataAction::Apply(meta) => {
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::ApplyMetadata {
                        generation: self.doc_generation,
                        label: "Update Metadata".to_string(),
                        mutation: MetadataMutation::Update(Box::new(meta)),
                    });
                }
            }
            MetadataAction::StripAll { scrub_trailer_id } => {
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::ApplyMetadata {
                        generation: self.doc_generation,
                        label: "Strip All Metadata".to_string(),
                        mutation: MetadataMutation::StripAll { scrub_trailer_id },
                    });
                }
            }
        }
    }

    fn delete_selected_objects(&mut self, ctx: &egui::Context) {
        let Some(page_index) = self.selected_page else {
            return;
        };
        if self.selected_objects.is_empty() || self.worker.is_none() {
            return;
        }
        let indices: Vec<usize> = self.selected_objects.iter().copied().rev().collect();
        for obj_idx in indices {
            let gid = self.alloc_graveyard_id();
            self.history.push(DocumentCommand::DeleteObject {
                page_index,
                object_index: obj_idx,
                graveyard_id: gid,
            });
            if let Some(worker) = self.worker.as_ref() {
                let _ = worker.send(WorkerCommand::DeleteObject {
                    generation: self.doc_generation,
                    page_index,
                    object_index: obj_idx,
                    graveyard_id: gid,
                });
            }
        }
        self.selected_objects.clear();
        self.selected_page = None;
        self.sync_inspector_visibility();
        self.sync_window_title(ctx);
    }

    fn nudge_selected(&mut self, ctx: &egui::Context, dx: f32, dy: f32) {
        let Some(page_index) = self.selected_page else {
            return;
        };
        if self.selected_objects.is_empty() {
            return;
        }
        let mut items = Vec::new();
        let mut worker_items = Vec::new();
        if let Some(objects) = self.page_objects.get_mut(&page_index) {
            for &idx in &self.selected_objects {
                if let Some(obj) = objects.get_mut(idx) {
                    let old_m = obj.matrix;
                    let new_m = old_m.translated(dx, dy);
                    obj.matrix = new_m;
                    obj.bounds_pt = obj.bounds_pt.translated(dx, dy);
                    items.push((idx, old_m, new_m));
                    worker_items.push((idx, new_m));
                }
            }
        }
        if items.is_empty() {
            return;
        }
        let cmd = if items.len() == 1 {
            let (idx, old_m, new_m) = items[0];
            DocumentCommand::TransformObject {
                label: "Nudge".to_string(),
                page_index,
                object_index: idx,
                old_matrix: old_m,
                new_matrix: new_m,
            }
        } else {
            DocumentCommand::TransformMultiple {
                label: "Nudge".to_string(),
                page_index,
                items,
            }
        };
        self.history.push(cmd);
        if let Some(worker) = self.worker.as_ref() {
            let _ = worker.send(WorkerCommand::ApplyMultipleTransforms {
                generation: self.doc_generation,
                page_index,
                items: worker_items,
            });
        }
        self.sync_window_title(ctx);
    }

    fn handle_keyboard_shortcuts(&mut self, ctx: &egui::Context) {
        if self.password_prompt.is_some() || ctx.egui_wants_keyboard_input() {
            return;
        }
        let (
            open_p,
            save_p,
            save_as_p,
            undo_p,
            redo_p,
            zoom_in,
            zoom_out,
            fit_w,
            actual,
            del_p,
            esc_p,
            find_p,
            find_next_p,
            find_prev_p,
            palette_p,
            copy_p,
            close_tab_p,
            reopen_tab_p,
            read_mode_p,
            page_up_p,
            page_down_p,
            shift,
            arrows,
        ) = ctx.input(|i| {
            let ctrl = i.modifiers.ctrl || i.modifiers.command;
            let shift = i.modifiers.shift;
            let arrows = (
                i.key_pressed(Key::ArrowLeft),
                i.key_pressed(Key::ArrowRight),
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowDown),
            );
            (
                ctrl && i.key_pressed(Key::O),
                ctrl && !shift && i.key_pressed(Key::S),
                ctrl && shift && i.key_pressed(Key::S),
                ctrl && !shift && i.key_pressed(Key::Z),
                (ctrl && i.key_pressed(Key::Y)) || (ctrl && shift && i.key_pressed(Key::Z)),
                ctrl && (i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals)),
                ctrl && i.key_pressed(Key::Minus),
                ctrl && i.key_pressed(Key::Num0),
                ctrl && i.key_pressed(Key::Num1),
                i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace),
                i.key_pressed(Key::Escape),
                ctrl && i.key_pressed(Key::F),
                !shift && i.key_pressed(Key::F3),
                shift && i.key_pressed(Key::F3),
                ctrl && i.key_pressed(Key::K),
                ctrl && !shift && i.key_pressed(Key::C),
                ctrl && !shift && i.key_pressed(Key::W),
                ctrl && shift && i.key_pressed(Key::T),
                i.key_pressed(Key::F11),
                i.key_pressed(Key::PageUp),
                i.key_pressed(Key::PageDown),
                shift,
                arrows,
            )
        });

        if palette_p {
            self.phase6_ui.palette_open = !self.phase6_ui.palette_open;
            self.phase6_ui.palette_focus_needed = self.phase6_ui.palette_open;
            self.phase6_ui.palette_query.clear();
            self.phase6_ui.palette_selected = 0;
        }
        if find_p && self.document.is_some() {
            self.phase6_ui.find_open = true;
            self.phase6_ui.find_focus_needed = true;
        }
        if find_next_p {
            self.step_search(1);
        }
        if find_prev_p {
            self.step_search(-1);
        }
        if copy_p && self.document.is_some() && self.text_ui.active_edit.is_none()
            && let Some(worker) = self.worker.as_ref()
        {
            let _ = worker.send(WorkerCommand::ExtractPageText {
                generation: self.doc_generation,
                page_index: self.current_page,
            });
        }
        if close_tab_p
            && let Some(id) = self.phase6_ui.active_tab_id
        {
            self.request_close_tab(id);
        }
        if reopen_tab_p {
            self.reopen_closed_tab(ctx);
        }
        if read_mode_p {
            self.phase6_ui.read_mode = !self.phase6_ui.read_mode;
        }
        if let Some(doc) = self.document.as_ref()
            && self.phase6_ui.view_layout != ViewLayout::Continuous
        {
            let step = if self.phase6_ui.view_layout == ViewLayout::TwoUp { 2 } else { 1 };
            let max_p = doc.page_count().saturating_sub(1);
            if page_down_p {
                self.current_page = (self.current_page + step).min(max_p);
                self.pending_scroll_offset = Some(ScrollTarget { offset: Vec2::ZERO });
            } else if page_up_p {
                self.current_page = self.current_page.saturating_sub(step);
                self.pending_scroll_offset = Some(ScrollTarget { offset: Vec2::ZERO });
            }
        }

        let prefs_p = ctx.input(|i| {
            let ctrl = i.modifiers.ctrl || i.modifiers.command;
            ctrl && i.key_pressed(Key::Comma)
        });
        if prefs_p {
            self.open_phase10_modal(Phase10ModalTab::Preferences);
        }
        if open_p {
            self.open_file_dialog();
        }
        let print_p = ctx.input(|i| {
            let ctrl = i.modifiers.ctrl || i.modifiers.command;
            ctrl && !i.modifiers.shift && i.key_pressed(Key::P)
        });
        if print_p && self.document.is_some() {
            self.open_phase8_modal(Phase8ModalTab::Print);
        }
        if save_p && self.document.is_some() {
            self.save_document(false);
        }
        if save_as_p && self.document.is_some() {
            self.save_document(true);
        }
        if undo_p {
            self.undo(ctx);
        }
        if redo_p {
            self.redo(ctx);
        }
        if esc_p {
            if self.phase6_ui.find_open {
                self.phase6_ui.find_open = false;
                self.phase6_ui.search_hits.clear();
                self.phase6_ui.active_hit_index = None;
            } else if self.phase6_ui.read_mode {
                self.phase6_ui.read_mode = false;
            } else if self.text_ui.active_edit.take().is_none() {
                self.selected_objects.clear();
                self.selected_page = None;
                self.drag_action = None;
            }
            self.sync_inspector_visibility();
        }
        if del_p && !self.selected_objects.is_empty() {
            self.delete_selected_objects(ctx);
        }
        if !self.selected_objects.is_empty() {
            let step = if shift { 10.0 } else { 1.0 };
            if arrows.0 {
                self.nudge_selected(ctx, -step, 0.0);
            } else if arrows.1 {
                self.nudge_selected(ctx, step, 0.0);
            } else if arrows.2 {
                self.nudge_selected(ctx, 0.0, step);
            } else if arrows.3 {
                self.nudge_selected(ctx, 0.0, -step);
            }
        }
        if self.document.is_some() {
            if zoom_in {
                self.set_zoom((self.zoom * 1.25).clamp(MIN_ZOOM, MAX_ZOOM));
            } else if zoom_out {
                self.set_zoom((self.zoom / 1.25).clamp(MIN_ZOOM, MAX_ZOOM));
            } else if fit_w {
                self.apply_fit_width();
            } else if actual {
                self.set_zoom(1.0);
            }
        }
    }

    fn set_zoom(&mut self, target_zoom: f32) {
        let clamped = target_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        if (clamped - self.zoom).abs() < 0.001 {
            return;
        }
        let ratio = clamped / self.zoom;
        self.zoom = clamped;
        let new_offset = Vec2::new(
            (self.canvas_scroll_offset.x * ratio).max(0.0),
            (self.canvas_scroll_offset.y * ratio).max(0.0),
        );
        self.pending_scroll_offset = Some(ScrollTarget { offset: new_offset });
    }

    fn apply_fit_width(&mut self) {
        let Some(doc) = self.document.as_ref() else {
            return;
        };
        let Some(page) = doc.pages.get(self.current_page).or_else(|| doc.pages.first()) else {
            return;
        };
        let zoom = compute_fit_width_zoom(page.width_pt, self.last_canvas_size.x, DESK_PADDING * 2.0);
        self.set_zoom(zoom);
    }

    fn apply_fit_page(&mut self) {
        let Some(doc) = self.document.as_ref() else {
            return;
        };
        let Some(page) = doc.pages.get(self.current_page).or_else(|| doc.pages.first()) else {
            return;
        };
        let zoom = compute_fit_page_zoom(
            *page,
            self.last_canvas_size.x,
            self.last_canvas_size.y,
            DESK_PADDING * 2.0,
        );
        self.set_zoom(zoom);
    }

    fn request_page_render(&mut self, page_index: usize, width_px: u32, height_px: u32) {
        let key = PageCacheKey {
            page_index,
            width_px,
            height_px,
        };
        if self.page_cache.contains_key(&key) || self.inflight_pages.contains(&key) {
            return;
        }
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        self.next_render_id = self.next_render_id.wrapping_add(1);
        self.inflight_pages.insert(key);
        let _ = worker.send(WorkerCommand::RenderPage {
            generation: self.doc_generation,
            page_index,
            width_px,
            height_px,
            kind: RenderKind::Page,
            render_id: self.next_render_id,
        });
    }

    fn request_thumbnail_render(&mut self, page_index: usize, width_px: u32, height_px: u32) {
        if self.thumb_cache.contains_key(&page_index) || self.inflight_thumbs.contains(&page_index) {
            return;
        }
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        self.next_render_id = self.next_render_id.wrapping_add(1);
        self.inflight_thumbs.insert(page_index);
        let _ = worker.send(WorkerCommand::RenderPage {
            generation: self.doc_generation,
            page_index,
            width_px,
            height_px,
            kind: RenderKind::Thumbnail,
            render_id: self.next_render_id,
        });
    }

    fn best_fallback_page_texture(&self, page_index: usize) -> Option<&TextureHandle> {
        self.page_cache
            .iter()
            .filter(|(k, _)| k.page_index == page_index)
            .max_by_key(|(_, tex)| (tex.width_px as u64) * (tex.height_px as u64))
            .map(|(_, tex)| &tex.handle)
            .or_else(|| self.stale_page_textures.get(&page_index))
    }

    fn render_integrated_titlebar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let p = self.palette();
        let is_maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let dirty_mark = if self.history.is_dirty() { "• " } else { "" };
        let title_text = match &self.document {
            Some(doc) => format!("{dirty_mark}{} — {APP_TITLE}", doc.display_name),
            None => APP_TITLE.to_string(),
        };

        let frame = Frame::new()
            .fill(p.bg_chrome)
            .inner_margin(Margin {
                left: 10,
                right: 0,
                top: 0,
                bottom: 0,
            });

        egui::Panel::top("custom_titlebar")
            .exact_size(28.0)
            .frame(frame)
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;

                    let right_controls_width = 34.0 + 38.0 * 3.0;
                    let drag_width = (ui.available_width() - right_controls_width).max(60.0);
                    let (drag_rect, drag_resp) =
                        ui.allocate_exact_size(Vec2::new(drag_width, 28.0), Sense::click_and_drag());

                    let mut x = drag_rect.left() + 2.0;
                    if let Some(logo) = &self.logo_small {
                        let logo_rect = Rect::from_center_size(
                            Pos2::new(x + 9.0, drag_rect.center().y),
                            Vec2::splat(17.0),
                        );
                        ui.painter().image(
                            logo.id(),
                            logo_rect,
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            Color32::WHITE,
                        );
                        x += 24.0;
                    }
                    ui.painter().text(
                        Pos2::new(x, drag_rect.center().y),
                        Align2::LEFT_CENTER,
                        &title_text,
                        egui::FontId::proportional(12.0),
                        if self.history.is_dirty() {
                            p.accent_primary
                        } else {
                            p.text_ink
                        },
                    );

                    if drag_resp.drag_started_by(egui::PointerButton::Primary) {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                    if drag_resp.double_clicked() {
                        self.transition_repaints = 4;
                        ctx.send_viewport_cmd(ViewportCommand::Maximized(!is_maximized));
                        ctx.request_repaint();
                    }

                    // Theme toggle (Dark Grey default <-> Warm Editorial Light)
                    if theme::theme_toggle_button(ui, self.theme_mode, p).clicked() {
                        self.theme_mode = self.theme_mode.toggled();
                        theme::apply_theme(&ctx, self.theme_mode);
                        self.transition_repaints = 2;
                        ctx.request_repaint();
                    }

                    if !cfg!(target_os = "macos") {
                        if theme::window_caption_button(ui, p, CaptionButtonKind::Minimize, "Minimize")
                            .clicked()
                        {
                            self.transition_repaints = 4;
                            ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                        }
                        let max_kind = if is_maximized {
                            CaptionButtonKind::Restore
                        } else {
                            CaptionButtonKind::Maximize
                        };
                        let max_tip = if is_maximized { "Restore" } else { "Maximize" };
                        if theme::window_caption_button(ui, p, max_kind, max_tip).clicked() {
                            self.transition_repaints = 4;
                            ctx.send_viewport_cmd(ViewportCommand::Maximized(!is_maximized));
                            ctx.request_repaint();
                        }
                        if theme::window_caption_button(ui, p, CaptionButtonKind::Close, "Close")
                            .clicked()
                        {
                            ctx.send_viewport_cmd(ViewportCommand::Close);
                        }
                    }
                });
            });
    }

    fn handle_frameless_resize_edges(&self, ctx: &egui::Context) {
        if cfg!(target_os = "macos") {
            return;
        }
        let is_maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        if is_maximized {
            return;
        }
        let p = self.palette();
        let rect = ctx.content_rect();
        ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("frameless_border"),
        ))
        .rect_stroke(
            rect,
            CornerRadius::ZERO,
            Stroke::new(1.0, p.border_muted),
            StrokeKind::Inside,
        );

        let edge = 4.0;
        let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else {
            return;
        };
        let near_l = pos.x <= rect.left() + edge;
        let near_r = pos.x >= rect.right() - edge;
        let near_t = pos.y <= rect.top() + edge;
        let near_b = pos.y >= rect.bottom() - edge;

        let dir = match (near_l, near_r, near_t, near_b) {
            (true, _, true, _) => Some((ResizeDirection::NorthWest, CursorIcon::ResizeNorthWest)),
            (_, true, true, _) => Some((ResizeDirection::NorthEast, CursorIcon::ResizeNorthEast)),
            (true, _, _, true) => Some((ResizeDirection::SouthWest, CursorIcon::ResizeSouthWest)),
            (_, true, _, true) => Some((ResizeDirection::SouthEast, CursorIcon::ResizeSouthEast)),
            (true, _, _, _) => Some((ResizeDirection::West, CursorIcon::ResizeHorizontal)),
            (_, true, _, _) => Some((ResizeDirection::East, CursorIcon::ResizeHorizontal)),
            (_, _, true, _) => Some((ResizeDirection::North, CursorIcon::ResizeVertical)),
            (_, _, _, true) => Some((ResizeDirection::South, CursorIcon::ResizeVertical)),
            _ => None,
        };

        if let Some((resize_dir, cursor)) = dir {
            ctx.set_cursor_icon(cursor);
            if ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary)) {
                ctx.send_viewport_cmd(ViewportCommand::BeginResize(resize_dir));
            }
        }
    }

    fn render_top_ribbon(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        let frame = theme::chrome_panel_frame(p, Margin::symmetric(10, 4));
        let has_doc = self.document.is_some();

        egui::Panel::top("top_ribbon")
            .frame(frame)
            .show_separator_line(true)
            .show(ui, |ui| {
                // Row 1: Primary navigation modes & file commit actions.
                // Kept concise so Save / Save As / Optimize never collide with modes even at 840px width.
                let compact_modes = ui.available_width() < 980.0;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;

                    if theme::panel_toggle_button(
                        ui,
                        p,
                        true,
                        self.left_rail_open,
                        "Toggle page thumbnail rail",
                    )
                    .clicked()
                    {
                        self.left_rail_open = !self.left_rail_open;
                    }

                    if ui
                        .add(theme::primary_button("Open"))
                        .on_hover_text("Open PDF document (Ctrl+O)")
                        .clicked()
                    {
                        self.open_file_dialog();
                    }

                    theme::ribbon_divider(ui, p);

                    for mode in AppMode::ALL {
                        let active = if mode == AppMode::Metadata {
                            self.metadata_ui.open
                        } else {
                            self.active_mode == mode
                        };
                        let label = if compact_modes && mode == AppMode::SelectEdit {
                            "Select"
                        } else {
                            mode.label()
                        };
                        if ui.add(theme::mode_button(p, label, active)).clicked() {
                            if mode == AppMode::Metadata {
                                if self.metadata_ui.open {
                                    self.metadata_ui.open = false;
                                } else {
                                    self.open_metadata_manager(false);
                                }
                            } else {
                                self.active_mode = mode;
                                if mode == AppMode::Text {
                                    self.ensure_system_fonts_loaded();
                                }
                                self.sync_inspector_visibility();
                            }
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if theme::panel_toggle_button(
                            ui,
                            p,
                            false,
                            self.inspector_open,
                            "Toggle property inspector",
                        )
                        .clicked()
                        {
                            self.inspector_open = !self.inspector_open;
                            self.inspector_pinned = self.inspector_open;
                        }

                        if ui
                            .add_enabled(
                                has_doc && !self.is_saving,
                                theme::secondary_button(p, "Optimize"),
                            )
                            .on_hover_text("Save & Optimize (prune unused objects, renumber, compress streams)")
                            .clicked()
                        {
                            self.save_document_with_options(true, true);
                        }

                        if ui
                            .add_enabled(
                                has_doc && !self.is_saving,
                                theme::secondary_button(p, "Save As"),
                            )
                            .on_hover_text("Save copy to a new PDF (Ctrl+Shift+S)")
                            .clicked()
                        {
                            self.save_document(true);
                        }

                        let can_save = has_doc && !self.is_saving;
                        let save_label = if self.is_saving { "Saving…" } else { "Save" };
                        let save_btn = if self.history.is_dirty() {
                            theme::primary_button(save_label)
                        } else {
                            theme::secondary_button(p, save_label)
                        };
                        if ui
                            .add_enabled(can_save, save_btn)
                            .on_hover_text("Atomic Two-Stage Save (Ctrl+S)")
                            .clicked()
                        {
                            self.save_document(false);
                        }
                    });
                });

                ui.add_space(2.0);
                let line_rect = ui.available_rect_before_wrap();
                ui.painter().hline(
                    line_rect.x_range(),
                    line_rect.top(),
                    Stroke::new(1.0, p.border_muted.gamma_multiply(0.35)),
                );
                ui.add_space(3.0);

                // Row 2: History, zoom, view layout, navigation & Phase 7/8 toolbars.
                // Uses horizontal_wrapped so controls gracefully wrap instead of overlapping at narrow widths.
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(4.0, 3.0);

                    if self.active_mode == AppMode::Image && has_doc {
                        if ui
                            .add(theme::secondary_button(p, "Insert Image"))
                            .on_hover_text("Place a PNG, JPG, BMP, or WebP onto the current page")
                            .clicked()
                        {
                            self.pick_and_insert_image(self.current_page);
                        }
                        theme::ribbon_divider(ui, p);
                    }

                    let undo_tip = self
                        .history
                        .undo_label()
                        .map(|l| format!("Undo {l} (Ctrl+Z)"))
                        .unwrap_or_else(|| "Nothing to undo".to_string());
                    if ui
                        .add_enabled(self.history.can_undo(), theme::secondary_button(p, "Undo"))
                        .on_hover_text(&undo_tip)
                        .on_disabled_hover_text(&undo_tip)
                        .clicked()
                    {
                        let ctx = ui.ctx().clone();
                        self.undo(&ctx);
                    }

                    let redo_tip = self
                        .history
                        .redo_label()
                        .map(|l| format!("Redo {l} (Ctrl+Y)"))
                        .unwrap_or_else(|| "Nothing to redo".to_string());
                    if ui
                        .add_enabled(self.history.can_redo(), theme::secondary_button(p, "Redo"))
                        .on_hover_text(&redo_tip)
                        .on_disabled_hover_text(&redo_tip)
                        .clicked()
                    {
                        let ctx = ui.ctx().clone();
                        self.redo(&ctx);
                    }

                    theme::ribbon_divider(ui, p);

                    if ui
                        .add_enabled(has_doc, egui::Button::new("−"))
                        .on_hover_text("Zoom out (Ctrl+-)")
                        .clicked()
                    {
                        self.set_zoom(self.zoom / 1.25);
                    }

                    let zoom_text = format!("{:.0}%", self.zoom * 100.0);
                    ui.add_enabled_ui(has_doc, |ui| {
                        ui.menu_button(zoom_text, |ui| {
                            for preset in ZOOM_PRESETS {
                                let label = format!("{:.0}%", preset * 100.0);
                                let selected = (self.zoom - preset).abs() < 0.01;
                                if ui.selectable_label(selected, label).clicked() {
                                    self.set_zoom(*preset);
                                    ui.close();
                                }
                            }
                            ui.separator();
                            if ui.button("Fit Width (Ctrl+0)").clicked() {
                                self.apply_fit_width();
                                ui.close();
                            }
                            if ui.button("Fit Page").clicked() {
                                self.apply_fit_page();
                                ui.close();
                            }
                        });
                    });

                    if ui
                        .add_enabled(has_doc, egui::Button::new("+"))
                        .on_hover_text("Zoom in (Ctrl++)")
                        .clicked()
                    {
                        self.set_zoom(self.zoom * 1.25);
                    }

                    if ui
                        .add_enabled(has_doc, egui::Button::new("Fit W"))
                        .on_hover_text("Fit page width (Ctrl+0)")
                        .clicked()
                    {
                        self.apply_fit_width();
                    }

                    if ui
                        .add_enabled(has_doc, egui::Button::new("Fit P"))
                        .on_hover_text("Fit entire page")
                        .clicked()
                    {
                        self.apply_fit_page();
                    }

                    theme::ribbon_divider(ui, p);

                    ui.add_enabled_ui(has_doc, |ui| {
                        ui.menu_button(self.phase6_ui.view_layout.label(), |ui| {
                            for layout in ViewLayout::ALL {
                                let sel = self.phase6_ui.view_layout == layout;
                                if ui.selectable_label(sel, layout.label()).clicked() {
                                    self.phase6_ui.view_layout = layout;
                                    self.pending_page_jump = Some(self.current_page);
                                    ui.close();
                                }
                            }
                            ui.separator();
                            if ui.button("Read Mode (F11)").clicked() {
                                self.phase6_ui.read_mode = !self.phase6_ui.read_mode;
                                ui.close();
                            }
                        });
                    });

                    if ui
                        .add_enabled(has_doc, egui::Button::new("Find"))
                        .on_hover_text("Find in document (Ctrl+F)")
                        .clicked()
                    {
                        self.phase6_ui.find_open = true;
                        self.phase6_ui.find_focus_needed = true;
                    }

                    if ui
                        .add(egui::Button::new("Cmd"))
                        .on_hover_text("Command Palette (Ctrl+K)")
                        .clicked()
                    {
                        self.phase6_ui.palette_open = true;
                        self.phase6_ui.palette_focus_needed = true;
                        self.phase6_ui.palette_query.clear();
                        self.phase6_ui.palette_selected = 0;
                    }

                    theme::ribbon_divider(ui, p);

                    if ui
                        .add_enabled(
                            has_doc,
                            theme::mode_button(
                                p,
                                "Draw",
                                self.active_mode == AppMode::Annotate
                                    && self.phase5_ui.annot_tool == AnnotTool::Ink,
                            ),
                        )
                        .on_hover_text("Freehand draw anywhere on the page with any color, width & opacity")
                        .clicked()
                    {
                        self.active_mode = AppMode::Annotate;
                        self.phase5_ui.annot_tool = AnnotTool::Ink;
                        self.inspector_open = true;
                        self.inspector_pinned = true;
                    }

                    if ui
                        .add_enabled(has_doc, egui::Button::new("Lock / Protect"))
                        .on_hover_text("Password-protect PDF (AES-256), permissions, layers, attachments, signatures & batch redact")
                        .clicked()
                    {
                        self.open_phase7_modal(Phase7ModalTab::Security);
                    }

                    if ui
                        .add_enabled(has_doc, egui::Button::new("Polish"))
                        .on_hover_text("Watermark, Background, Headers/Footers, Bates, Links, Compare & Stamps/XFDF")
                        .clicked()
                    {
                        self.open_phase8_modal(Phase8ModalTab::WatermarkAndHf);
                    }

                    if ui
                        .add_enabled(has_doc, egui::Button::new("Print"))
                        .on_hover_text("Print / Export Print-Ready PDF (1-Up, 2-Up, 4-Up, Booklet) (Ctrl+P)")
                        .clicked()
                    {
                        self.open_phase8_modal(Phase8ModalTab::Print);
                    }

                    if ui
                        .add(egui::Button::new("Tools+"))
                        .on_hover_text("Form Authoring, OCR Verify, Create/Export PDF & Space Audit / PDF/A-2b")
                        .clicked()
                    {
                        self.open_phase9_modal(if has_doc {
                            Phase9ModalTab::AuthorForms
                        } else {
                            Phase9ModalTab::CreateExport
                        });
                    }

                    if ui
                        .add(egui::Button::new("A11y"))
                        .on_hover_text("Accessibility Checker, Tagging & Preferences (Ctrl+,)")
                        .clicked()
                    {
                        self.open_phase10_modal(if has_doc {
                            Phase10ModalTab::Accessibility
                        } else {
                            Phase10ModalTab::Preferences
                        });
                    }
                });
            });
    }

    fn render_status_bar(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        let now = ui.ctx().input(|i| i.time);
        if let Some((_, expires)) = &self.status_toast
            && now >= *expires
        {
            self.status_toast = None;
        }

        let frame = theme::chrome_panel_frame(p, Margin::symmetric(12, 4));
        egui::Panel::bottom("status_bar")
            .frame(frame)
            .show_separator_line(true)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if let Some(doc) = &self.document {
                        ui.label(RichText::new(&doc.display_name).small().color(p.text_ink));
                        theme::ribbon_divider(ui, p);
                        let pg_label = self.phase6_ui.label_for_page(self.current_page);
                        let pg_text = if pg_label != (self.current_page + 1).to_string() {
                            format!(
                                "Page {pg_label} ({} / {})",
                                self.current_page + 1,
                                doc.page_count()
                            )
                        } else {
                            format!(
                                "Page {} / {}",
                                self.current_page + 1,
                                doc.page_count()
                            )
                        };
                        ui.label(RichText::new(pg_text).small().color(p.text_ink));
                        if !self.selected_objects.is_empty() {
                            theme::ribbon_divider(ui, p);
                            ui.label(
                                RichText::new(format!("{} selected", self.selected_objects.len()))
                                    .small()
                                    .color(p.accent_primary),
                            );
                        }
                        if let Some((msg, _)) = &self.status_toast {
                            theme::ribbon_divider(ui, p);
                            ui.label(RichText::new(msg).small().color(p.accent_primary));
                        }
                    } else if self.is_loading {
                        let name = self.loading_name.as_deref().unwrap_or("PDF");
                        ui.label(
                            RichText::new(format!("Opening {name}..."))
                                .small()
                                .color(p.accent_primary),
                        );
                    } else {
                        ui.label(RichText::new("No document open").small().color(p.text_muted));
                    }

                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        let cache_mb = (self.page_cache.total_bytes()
                            + self.thumb_cache.total_bytes()) as f64
                            / (1024.0 * 1024.0);
                        let budget_mb = (self.page_cache.max_bytes()
                            + self.thumb_cache.max_bytes()) as f64
                            / (1024.0 * 1024.0);
                        ui.label(
                            RichText::new(format!("Cache: {cache_mb:.1} / {budget_mb:.0} MB"))
                                .small()
                                .color(p.text_muted),
                        );

                        let pending_jobs = self.inflight_pages.len() + self.inflight_thumbs.len();
                        if pending_jobs > 0 {
                            theme::ribbon_divider(ui, p);
                            ui.label(
                                RichText::new(format!("Rendering ({pending_jobs})..."))
                                    .small()
                                    .color(p.accent_primary),
                            );
                        }

                        if self.pdfium_ready == Some(false) {
                            theme::ribbon_divider(ui, p);
                            ui.label(
                                RichText::new("PDFium missing")
                                    .small()
                                    .color(p.accent_primary),
                            );
                        }
                    });
                });
            });
    }

    fn render_left_rail(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        let mut is_open = self.left_rail_open;
        let frame = theme::chrome_panel_frame(p, Margin::symmetric(8, 8));

        egui::Panel::left("thumbnail_rail")
            .frame(frame)
            .default_size(182.0)
            .size_range(136.0..=280.0)
            .show_separator_line(true)
            .show_collapsible(ui, &mut is_open, |ui| {
                ui.horizontal(|ui| {
                    let count_text = match &self.document {
                        Some(doc) => format!("Pages ({})", doc.page_count()),
                        None => "Pages".to_string(),
                    };
                    let p_active = self.phase6_ui.left_rail_tab == LeftRailTab::Thumbnails;
                    if ui
                        .selectable_label(p_active, RichText::new(count_text).small().strong())
                        .clicked()
                    {
                        self.phase6_ui.left_rail_tab = LeftRailTab::Thumbnails;
                    }
                    let b_active = self.phase6_ui.left_rail_tab == LeftRailTab::Bookmarks;
                    if ui
                        .selectable_label(b_active, RichText::new("Outline").small().strong())
                        .clicked()
                    {
                        self.phase6_ui.left_rail_tab = LeftRailTab::Bookmarks;
                    }
                });
                ui.add_space(4.0);
                if self.phase6_ui.left_rail_tab == LeftRailTab::Bookmarks {
                    let actions = render_bookmarks_panel(ui, &mut self.phase6_ui, &p);
                    let ctx = ui.ctx().clone();
                    for act in actions {
                        self.handle_phase6_action(act, &ctx);
                    }
                    return;
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new("THUMBNAIL SIZE").small().color(p.text_muted));
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{:.0}%", self.pages_ui.rail_thumb_scale * 100.0))
                                .small()
                                .color(p.text_muted),
                        );
                    });
                });
                ui.add_space(2.0);
                {
                    let prev_sw = ui.spacing().slider_width;
                    ui.spacing_mut().slider_width = (ui.available_width() - 4.0).max(60.0);
                    ui.add(
                        egui::Slider::new(&mut self.pages_ui.rail_thumb_scale, 0.5..=1.5)
                            .show_value(false),
                    )
                    .on_hover_text("Thumbnail size (50%–150%)");
                    ui.spacing_mut().slider_width = prev_sw;
                }
                ui.add_space(4.0);

                let Some(doc) = self.document.clone() else {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new("Pages appear\nwhen a PDF opens")
                                .small()
                                .color(p.text_muted),
                        );
                    });
                    return;
                };

                let page_count = doc.page_count();
                let row_h = (THUMB_ROW_HEIGHT * self.pages_ui.rail_thumb_scale).max(76.0);
                let ctx = ui.ctx().clone();
                let (pointer_pos, pointer_released) =
                    ctx.input(|i| (i.pointer.hover_pos(), i.pointer.primary_released()));

                let mut jump_target = None;
                let mut thumb_requests = Vec::new();
                let mut rail_actions: Vec<PagesAction> = Vec::new();
                let mut rail_drop_slot: Option<(usize, f32, f32, f32)> = None;

                ScrollArea::vertical()
                    .id_salt("thumb_scroll")
                    .auto_shrink([false, false])
                    .show_rows(ui, row_h, page_count, |ui, row_range| {
                        for page_idx in row_range {
                            let page = doc.pages[page_idx];
                            let dims = compute_thumbnail_dimensions(page, THUMBNAIL_MAX_SIDE_PX);
                            let is_current = page_idx == self.current_page;
                            let is_dragged = self.pages_ui.rail_drag_page == Some(page_idx);

                            let avail_w = ui.available_width().max(80.0);
                            let (card_rect, response) = ui.allocate_exact_size(
                                Vec2::new(avail_w, row_h - 8.0),
                                Sense::click_and_drag(),
                            );
                            if response.drag_started() {
                                self.pages_ui.rail_drag_page = Some(page_idx);
                            }
                            let mut row_clicked = response.clicked();

                            if self.pages_ui.rail_drag_page.is_some()
                                && let Some(pos) = pointer_pos
                                && card_rect.expand2(Vec2::new(4.0, 4.0)).contains(pos)
                            {
                                let before = pos.y < card_rect.center().y;
                                let slot = if before { page_idx } else { page_idx + 1 };
                                let bar_y = if before {
                                    card_rect.top() - 2.0
                                } else {
                                    card_rect.bottom() + 2.0
                                };
                                rail_drop_slot =
                                    Some((slot, card_rect.left() + 8.0, card_rect.right() - 8.0, bar_y));
                            }

                            let border_color = if is_current {
                                p.accent_primary
                            } else if response.hovered() {
                                p.accent_primary.gamma_multiply(0.65)
                            } else {
                                p.border_muted
                            };
                            let border_width = if is_current { 2.0 } else { 1.0 };

                            let img_box = Rect::from_min_max(
                                card_rect.min + Vec2::new(8.0, 6.0),
                                card_rect.max - Vec2::new(8.0, 22.0),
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
                                Vec2::new(draw_w.max(12.0), draw_h.max(12.0)),
                            );

                            let alpha = if is_dragged { 120 } else { 255 };
                            let painter = ui.painter();
                            painter.rect_filled(
                                page_rect,
                                CornerRadius::same(1),
                                Color32::from_rgba_unmultiplied(255, 255, 255, alpha),
                            );

                            if let Some(tex) = self
                                .thumb_cache
                                .get(&page_idx)
                                .or_else(|| self.stale_thumb_textures.get(&page_idx))
                            {
                                painter.image(
                                    tex.id(),
                                    page_rect,
                                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                    Color32::from_rgba_unmultiplied(255, 255, 255, alpha),
                                );
                                if !self.thumb_cache.contains_key(&page_idx) {
                                    thumb_requests.push((page_idx, dims.width_px, dims.height_px));
                                }
                            } else {
                                thumb_requests.push((page_idx, dims.width_px, dims.height_px));
                            }

                            painter.rect_stroke(
                                page_rect,
                                CornerRadius::same(1),
                                Stroke::new(border_width, border_color),
                                StrokeKind::Outside,
                            );

                            let badge_color = if is_current {
                                p.accent_primary
                            } else {
                                p.text_muted
                            };
                            let pg_label = self.phase6_ui.label_for_page(page_idx);
                            let badge = if page.rotation_degrees != 0 {
                                format!("{pg_label} ({}°)", page.rotation_degrees)
                            } else {
                                pg_label
                            };
                            painter.text(
                                Pos2::new(card_rect.center().x, card_rect.bottom() - 9.0),
                                Align2::CENTER_CENTER,
                                badge,
                                egui::FontId::proportional(11.0),
                                badge_color,
                            );

                            let is_hovered = response.hovered()
                                || pointer_pos.is_some_and(|pt| card_rect.contains(pt));
                            if is_hovered && self.pages_ui.rail_drag_page.is_none() {
                                let btn = 18.0;
                                let top_y = card_rect.top() + 3.0;
                                let del_r = Rect::from_min_size(
                                    Pos2::new(card_rect.right() - btn - 4.0, top_y),
                                    Vec2::splat(btn),
                                );
                                let cw_r = Rect::from_min_size(
                                    Pos2::new(del_r.left() - btn - 2.0, top_y),
                                    Vec2::splat(btn),
                                );
                                let ccw_r = Rect::from_min_size(
                                    Pos2::new(cw_r.left() - btn - 2.0, top_y),
                                    Vec2::splat(btn),
                                );
                                if theme::mini_icon_button(ui, ccw_r, p, MiniIconKind::RotateCcw, "Rotate 90° CCW").clicked() {
                                    row_clicked = false;
                                    rail_actions.push(PagesAction::Rotate {
                                        indices: vec![page_idx],
                                        delta_degrees: -90,
                                    });
                                }
                                if theme::mini_icon_button(ui, cw_r, p, MiniIconKind::RotateCw, "Rotate 90° CW").clicked() {
                                    row_clicked = false;
                                    rail_actions.push(PagesAction::Rotate {
                                        indices: vec![page_idx],
                                        delta_degrees: 90,
                                    });
                                }
                                if page_count > 1
                                    && theme::mini_icon_button(ui, del_r, p, MiniIconKind::Delete, "Delete page").clicked()
                                {
                                    row_clicked = false;
                                    rail_actions.push(PagesAction::Delete {
                                        indices: vec![page_idx],
                                    });
                                }
                            }
                            if row_clicked {
                                jump_target = Some(page_idx);
                            }

                            ui.add_space(4.0);
                        }
                    });

                if let Some((slot, x0, x1, bar_y)) = rail_drop_slot {
                    ui.painter().line_segment(
                        [Pos2::new(x0, bar_y), Pos2::new(x1, bar_y)],
                        Stroke::new(3.0, p.accent_primary),
                    );
                    if pointer_released
                        && let Some(from_idx) = self.pages_ui.rail_drag_page.take()
                        && let Some(new_order) = compute_reorder_permutation(page_count, from_idx, slot)
                    {
                        rail_actions.push(PagesAction::Reorder { new_order });
                    }
                } else if pointer_released {
                    self.pages_ui.rail_drag_page = None;
                }

                for (page_idx, w, h) in thumb_requests {
                    self.request_thumbnail_render(page_idx, w, h);
                }
                if let Some(page_idx) = jump_target {
                    self.current_page = page_idx;
                    self.pending_page_jump = Some(page_idx);
                    self.ensure_page_inspected(page_idx);
                }
                if !rail_actions.is_empty() {
                    self.handle_pages_actions(rail_actions, &ctx);
                }
            });

        self.left_rail_open = is_open;
    }

    fn render_right_inspector(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        let mut is_open = self.inspector_open;
        let frame = theme::chrome_panel_frame(p, Margin::symmetric(12, 10));

        egui::Panel::right("right_inspector")
            .frame(frame)
            .default_size(258.0)
            .size_range(216.0..=340.0)
            .show_separator_line(true)
            .show_collapsible(ui, &mut is_open, |ui| {
                ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    let selected_text_block = if let (Some(page_idx), Some(&obj_idx)) =
                        (self.selected_page, self.selected_objects.iter().next())
                        && let Some(blocks) = self.page_text_blocks.get(&page_idx)
                    {
                        find_block_for_object(blocks, obj_idx)
                            .cloned()
                            .map(|b| (page_idx, b))
                    } else {
                        None
                    };

                    if self.active_mode == AppMode::Text
                        || self.text_ui.active_edit.is_some()
                        || selected_text_block.is_some()
                    {
                        self.ensure_system_fonts_loaded();
                        if let Some(text_act) =
                            render_text_inspector_section(ui, p, &mut self.text_ui, selected_text_block)
                        {
                            self.handle_text_edit_action(text_act);
                        }
                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(8.0);
                    }

                    if self.active_mode == AppMode::Annotate && self.document.is_some() {
                        if let Some(p5_act) = render_annotate_inspector(ui, p, &mut self.phase5_ui) {
                            self.handle_phase5_action(p5_act);
                        }
                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(8.0);
                    } else if self.active_mode == AppMode::Redact && self.document.is_some() {
                        if let Some(p5_act) = render_redact_inspector(ui, p, &mut self.phase5_ui) {
                            self.handle_phase5_action(p5_act);
                        }
                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(8.0);
                    }

                    if let (Some(page_idx), Some(&obj_idx)) =
                        (self.selected_page, self.selected_objects.iter().next())
                        && let Some(obj) = self
                            .page_objects
                            .get(&page_idx)
                            .and_then(|v| v.get(obj_idx))
                            .cloned()
                    {
                        let obj_count = self
                            .page_objects
                            .get(&page_idx)
                            .map(Vec::len)
                            .unwrap_or(0);
                        self.render_object_inspector(ui, p, page_idx, obj, obj_count);
                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(8.0);
                    } else if let Some((heading, description)) = self.active_mode.future_note() {
                        ui.label(
                            RichText::new(heading.to_uppercase())
                                .small()
                                .strong()
                                .color(p.text_muted),
                        );
                        ui.add_space(4.0);
                        ui.label(RichText::new(description).small().color(p.text_ink));
                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(8.0);
                    } else if self.active_mode == AppMode::Image && self.document.is_some() {
                        ui.label(
                            RichText::new("IMAGE & LOGO")
                                .small()
                                .strong()
                                .color(p.text_muted),
                        );
                        ui.add_space(6.0);
                        if ui.add(theme::primary_button("Insert Image / Logo…")).clicked() {
                            self.pick_and_insert_image(self.current_page);
                        }
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Or drag PNG, JPG, BMP, or WebP directly onto any page.")
                                .small()
                                .color(p.text_muted),
                        );
                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(8.0);
                    }

                    if let Some(doc) = &self.document {
                        ui.label(RichText::new("DOCUMENT").small().strong().color(p.text_muted));
                        ui.add_space(4.0);
                        ui.label(RichText::new(&doc.display_name).strong().color(p.text_ink));
                        if let Some(title) = &doc.title {
                            ui.label(
                                RichText::new(format!("Title: {title}"))
                                    .small()
                                    .color(p.text_ink),
                            );
                        }
                        if let Some(author) = &doc.author {
                            ui.label(
                                RichText::new(format!("Author: {author}"))
                                    .small()
                                    .color(p.text_ink),
                            );
                        }
                        ui.label(
                            RichText::new(format!("Pages: {}", doc.page_count()))
                                .small()
                                .color(p.text_ink),
                        );
                        if let Some(page) = doc.pages.get(self.current_page) {
                            ui.label(
                                RichText::new(format!(
                                    "Page size: {:.1} × {:.1} pt (rot {}°)",
                                    page.width_pt, page.height_pt, page.rotation_degrees
                                ))
                                .small()
                                .color(p.text_ink),
                            );
                        }
                        if let Some(path) = &doc.source_path {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(path.display().to_string())
                                    .small()
                                    .color(p.text_muted),
                            );
                        }
                        ui.add_space(10.0);
                        ui.horizontal_wrapped(|ui| {
                            if ui.add(theme::secondary_button(p, "Organize Pages")).clicked() {
                                self.active_mode = AppMode::Pages;
                                self.sync_inspector_visibility();
                            }
                            if ui.add(theme::secondary_button(p, "Metadata…")).clicked() {
                                self.open_metadata_manager(false);
                            }
                            if ui.add(theme::secondary_button(p, "Forms…")).clicked() {
                                self.handle_phase5_action(Phase5Action::OpenForms);
                            }
                            if ui.add(theme::secondary_button(p, "Sign…")).clicked() {
                                self.handle_phase5_action(Phase5Action::OpenSignatureVault);
                            }
                        });
                        ui.add_space(8.0);
                        if let Some(ocr_act) = render_ocr_controls(ui, p, &self.phase5_ui) {
                            self.handle_phase5_action(ocr_act);
                        }
                    } else {
                        ui.label(
                            RichText::new("Open a PDF to inspect objects and document properties.")
                                .small()
                                .color(p.text_muted),
                        );
                    }
                });
            });

        if !is_open && self.inspector_open {
            self.inspector_pinned = false;
        }
        self.inspector_open = is_open;
    }

    fn render_object_inspector(
        &mut self,
        ui: &mut egui::Ui,
        p: ThemePalette,
        page_index: usize,
        obj: PageObjectSummary,
        obj_count: usize,
    ) {
        let multi_count = self.selected_objects.len();
        let header = if multi_count > 1 {
            format!("{multi_count} OBJECTS SELECTED")
        } else {
            obj.kind.label().to_uppercase()
        };
        ui.label(RichText::new(header).small().strong().color(p.accent_primary));
        ui.label(RichText::new(&obj.label).small().color(p.text_ink));
        ui.add_space(8.0);

        let mut x = obj.bounds_pt.left;
        let mut y = obj.bounds_pt.bottom;
        let mut w = obj.bounds_pt.width().max(1.0);
        let mut h = obj.bounds_pt.height().max(1.0);

        let mut transform_changed = false;
        egui::Grid::new("obj_geom_grid")
            .num_columns(2)
            .spacing([8.0, 4.0])
            .show(ui, |ui| {
                ui.label(RichText::new("X (pt)").small().color(p.text_muted));
                transform_changed |= ui.add(egui::DragValue::new(&mut x).speed(0.5)).changed();
                ui.end_row();
                ui.label(RichText::new("Y (pt)").small().color(p.text_muted));
                transform_changed |= ui.add(egui::DragValue::new(&mut y).speed(0.5)).changed();
                ui.end_row();
                ui.label(RichText::new("Width").small().color(p.text_muted));
                transform_changed |= ui
                    .add(egui::DragValue::new(&mut w).speed(0.5).range(2.0..=5000.0))
                    .changed();
                ui.end_row();
                ui.label(RichText::new("Height").small().color(p.text_muted));
                transform_changed |= ui
                    .add(egui::DragValue::new(&mut h).speed(0.5).range(2.0..=5000.0))
                    .changed();
                ui.end_row();
            });

        if transform_changed && multi_count == 1 {
            let new_matrix =
                matrix_for_rect_change(obj.bounds_pt, PdfRectPt::new(x, y, x + w, y + h), obj.matrix);
            if let Some(objs) = self.page_objects.get_mut(&page_index)
                && let Some(o) = objs.get_mut(obj.index)
            {
                o.matrix = new_matrix;
                o.bounds_pt = PdfRectPt::new(x, y, x + w, y + h);
            }
            self.history.push(DocumentCommand::TransformObject {
                label: "Edit Bounds".to_string(),
                page_index,
                object_index: obj.index,
                old_matrix: obj.matrix,
                new_matrix,
            });
            if let Some(worker) = self.worker.as_ref() {
                let _ = worker.send(WorkerCommand::ApplyObjectTransform {
                    generation: self.doc_generation,
                    page_index,
                    object_index: obj.index,
                    matrix: new_matrix,
                });
            }
            let ctx = ui.ctx().clone();
            self.sync_window_title(&ctx);
        }

        ui.add_space(6.0);
        let deg = obj.matrix.rotation_degrees();
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("Rotation: {deg:.1}°"))
                    .small()
                    .color(p.text_muted),
            );
            if ui.small_button("−90°").clicked() {
                self.rotate_object_by(ui.ctx(), page_index, &obj, -90.0);
            }
            if ui.small_button("+90°").clicked() {
                self.rotate_object_by(ui.ctx(), page_index, &obj, 90.0);
            }
        });

        ui.add_space(6.0);
        let key = (page_index, obj.index);
        if self.opacity_draft_key != Some(key) {
            self.opacity_draft_key = Some(key);
            self.opacity_draft = obj.opacity.clamp(0.0, 1.0);
        }
        let prev_opacity = obj.opacity;
        ui.label(
            RichText::new(format!("Opacity: {:.0}%", self.opacity_draft * 100.0))
                .small()
                .color(p.text_muted),
        );
        let op_resp = ui.add(egui::Slider::new(&mut self.opacity_draft, 0.0..=1.0).show_value(false));
        if op_resp.drag_stopped() || (op_resp.changed() && !op_resp.dragged()) {
            let new_op = self.opacity_draft;
            if obj.kind == PageObjectKind::Image {
                let crop = obj.image_crop.unwrap_or(ImageCrop::NONE);
                self.history.push(DocumentCommand::AdjustImage {
                    page_index,
                    object_index: obj.index,
                    old_crop: crop,
                    new_crop: crop,
                    old_opacity: prev_opacity,
                    new_opacity: new_op,
                    old_matrix: obj.matrix,
                    new_matrix: obj.matrix,
                });
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::AdjustImage {
                        generation: self.doc_generation,
                        page_index,
                        object_index: obj.index,
                        crop,
                        opacity: new_op,
                        matrix_override: None,
                    });
                }
            } else {
                self.history.push(DocumentCommand::SetOpacity {
                    page_index,
                    object_index: obj.index,
                    old_opacity: prev_opacity,
                    new_opacity: new_op,
                });
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::SetObjectOpacity {
                        generation: self.doc_generation,
                        page_index,
                        object_index: obj.index,
                        opacity: new_op,
                    });
                }
            }
            let ctx = ui.ctx().clone();
            self.sync_window_title(&ctx);
        }

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let can_back = obj.index > 0;
            let can_fwd = obj.index + 1 < obj_count;
            if ui
                .add_enabled(can_fwd, theme::secondary_button(p, "Bring Forward"))
                .clicked()
                && let Some(worker) = self.worker.as_ref()
            {
                let to = obj.index + 1;
                self.history.push(DocumentCommand::ReorderObject {
                    page_index,
                    from_index: obj.index,
                    to_index: to,
                });
                let _ = worker.send(WorkerCommand::ReorderObject {
                    generation: self.doc_generation,
                    page_index,
                    from_index: obj.index,
                    to_index: to,
                });
                let ctx = ui.ctx().clone();
                self.sync_window_title(&ctx);
            }
            if ui
                .add_enabled(can_back, theme::secondary_button(p, "Send Backward"))
                .clicked()
                && let Some(worker) = self.worker.as_ref()
            {
                let to = obj.index - 1;
                self.history.push(DocumentCommand::ReorderObject {
                    page_index,
                    from_index: obj.index,
                    to_index: to,
                });
                let _ = worker.send(WorkerCommand::ReorderObject {
                    generation: self.doc_generation,
                    page_index,
                    from_index: obj.index,
                    to_index: to,
                });
                let ctx = ui.ctx().clone();
                self.sync_window_title(&ctx);
            }
        });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if obj.kind == PageObjectKind::Image
                && ui.add(theme::secondary_button(p, "Duplicate")).clicked()
                && self.worker.is_some()
            {
                let gid = self.alloc_graveyard_id();
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::DuplicateObject {
                        generation: self.doc_generation,
                        page_index,
                        object_index: obj.index,
                        offset_pt: (16.0, -16.0),
                        graveyard_id: gid,
                    });
                }
            }
            if ui.add(theme::secondary_button(p, "Delete")).clicked() {
                let ctx = ui.ctx().clone();
                self.delete_selected_objects(&ctx);
            }
        });

        if obj.kind == PageObjectKind::Text {
            ui.add_space(6.0);
            if ui
                .add(theme::secondary_button(p, "Edit Text Inline"))
                .on_hover_text("Or double-click the text block on the page")
                .clicked()
                && let Some(blocks) = self.page_text_blocks.get(&page_index)
                && let Some(block) = find_block_for_object(blocks, obj.index).cloned()
            {
                self.ensure_system_fonts_loaded();
                self.text_ui.active_edit = Some(ActiveTextEdit::from_block(page_index, &block));
            }
        }

        if obj.kind == PageObjectKind::Image {
            ui.add_space(8.0);
            ui.separator();
            ui.add_space(6.0);
            ui.label(RichText::new("IMAGE & LOGO").small().strong().color(p.text_muted));
            ui.add_space(4.0);
            if ui
                .add(theme::primary_button("Replace Image…"))
                .on_hover_text("Replace pixels in place, preserving position and bounds")
                .clicked()
            {
                self.pick_and_replace_image(page_index, obj.index);
            }

            if self.crop_draft_key != Some(key) {
                self.crop_draft_key = Some(key);
                self.crop_draft = obj.image_crop.unwrap_or(ImageCrop::NONE);
            }
            let prev_crop = obj.image_crop.unwrap_or(ImageCrop::NONE);
            ui.add_space(6.0);
            ui.label(
                RichText::new("Non-destructive Crop")
                    .small()
                    .color(p.text_muted),
            );
            let mut commit_crop = false;
            for (label, field) in [
                ("Left", &mut self.crop_draft.left),
                ("Top", &mut self.crop_draft.top),
                ("Right", &mut self.crop_draft.right),
                ("Bottom", &mut self.crop_draft.bottom),
            ] {
                let resp = ui.add(
                    egui::Slider::new(field, 0.0..=0.45)
                        .text(label)
                        .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                );
                if resp.drag_stopped() || (resp.changed() && !resp.dragged()) {
                    commit_crop = true;
                }
            }
            if ui.small_button("Reset Crop").clicked() {
                self.crop_draft = ImageCrop::NONE;
                commit_crop = true;
            }
            if commit_crop {
                let new_crop = self.crop_draft.clamped();
                self.crop_draft = new_crop;
                self.history.push(DocumentCommand::AdjustImage {
                    page_index,
                    object_index: obj.index,
                    old_crop: prev_crop,
                    new_crop,
                    old_opacity: prev_opacity,
                    new_opacity: obj.opacity,
                    old_matrix: obj.matrix,
                    new_matrix: obj.matrix,
                });
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::AdjustImage {
                        generation: self.doc_generation,
                        page_index,
                        object_index: obj.index,
                        crop: new_crop,
                        opacity: obj.opacity,
                        matrix_override: None,
                    });
                }
                let ctx = ui.ctx().clone();
                self.sync_window_title(&ctx);
            }
        }
    }

    fn rotate_object_by(
        &mut self,
        ctx: &egui::Context,
        page_index: usize,
        obj: &PageObjectSummary,
        delta_deg: f32,
    ) {
        let new_m = obj
            .matrix
            .rotated_around(obj.bounds_pt.center(), delta_deg.to_radians());
        if let Some(objs) = self.page_objects.get_mut(&page_index)
            && let Some(o) = objs.get_mut(obj.index)
        {
            o.matrix = new_m;
        }
        self.history.push(DocumentCommand::TransformObject {
            label: "Rotate".to_string(),
            page_index,
            object_index: obj.index,
            old_matrix: obj.matrix,
            new_matrix: new_m,
        });
        if let Some(worker) = self.worker.as_ref() {
            let _ = worker.send(WorkerCommand::ApplyObjectTransform {
                generation: self.doc_generation,
                page_index,
                object_index: obj.index,
                matrix: new_m,
            });
        }
        self.sync_window_title(ctx);
    }

    fn render_central_canvas(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        let frame = Frame::new().fill(p.bg_desk).inner_margin(Margin::ZERO);
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            if let Some(err_msg) = self.error_banner.clone() {
                Frame::new()
                    .fill(p.surface_elevated)
                    .stroke(Stroke::new(1.0, p.accent_primary))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(err_msg).color(p.text_ink));
                            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("Dismiss").clicked() {
                                    self.error_banner = None;
                                }
                            });
                        });
                    });
            }

            if let Some(doc) = self.document.clone() {
                if self.active_mode == AppMode::Pages {
                    let mut thumb_requests = Vec::new();
                    let actions = render_pages_organizer(
                        ui,
                        p,
                        &doc,
                        self.current_page,
                        &mut self.pages_ui,
                        &mut self.thumb_cache,
                        &mut thumb_requests,
                    );
                    for (page_idx, w, h) in thumb_requests {
                        self.request_thumbnail_render(page_idx, w, h);
                    }
                    if !actions.is_empty() {
                        let ctx = ui.ctx().clone();
                        self.handle_pages_actions(actions, &ctx);
                    }
                } else {
                    self.render_document_viewport(ui, p, &doc);
                }
            } else {
                self.render_empty_state(ui, p);
            }
        });
    }

    fn render_empty_state(&mut self, ui: &mut egui::Ui, p: ThemePalette) {
        let available = ui.available_rect_before_wrap();
        ui.scope_builder(egui::UiBuilder::new().max_rect(available), |ui| {
            ui.centered_and_justified(|ui| {
                theme::card_frame(p, Margin::symmetric(40, 34)).show(ui, |ui| {
                    ui.set_max_width(420.0);
                    ui.vertical_centered(|ui| {
                        if let Some(logo) = &self.logo_large {
                            ui.image((logo.id(), Vec2::splat(76.0)));
                            ui.add_space(12.0);
                        }
                        ui.label(RichText::new("RE PDF").heading().strong().color(p.text_ink));
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Lightweight, edit-first PDF workspace for Windows & macOS")
                                .color(p.text_muted),
                        );
                        ui.add_space(18.0);

                        if self.is_loading {
                            let label = self.loading_name.as_deref().unwrap_or("document");
                            ui.label(
                                RichText::new(format!("Opening {label}..."))
                                    .color(p.accent_primary),
                            );
                        } else if ui
                            .add_sized([156.0, 34.0], theme::primary_button("Open PDF..."))
                            .clicked()
                        {
                            self.open_file_dialog();
                        }

                        ui.add_space(10.0);
                        ui.label(
                            RichText::new("or drag and drop a PDF file anywhere onto this window")
                                .small()
                                .color(p.text_muted),
                        );
                        ui.label(
                            RichText::new("Ctrl+O Open  ·  Ctrl+Wheel Zoom  ·  Space+Drag Pan")
                                .small()
                                .color(p.text_muted),
                        );

                        if let Some(err) = &self.pdfium_error {
                            ui.add_space(16.0);
                            Frame::new()
                                .fill(p.bg_desk)
                                .stroke(Stroke::new(1.0, p.accent_primary))
                                .corner_radius(CornerRadius::same(theme::RADIUS_CONTROL))
                                .inner_margin(Margin::same(10))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new("PDFium binary not found")
                                            .small()
                                            .strong()
                                            .color(p.accent_primary),
                                    );
                                    ui.label(RichText::new(err).small().color(p.text_ink));
                                });
                        }
                    });
                });
            });
        });
    }

    fn render_document_viewport(
        &mut self,
        ui: &mut egui::Ui,
        p: ThemePalette,
        doc: &DocumentSummary,
    ) {
        let viewport_rect = ui.available_rect_before_wrap();
        self.last_canvas_size = viewport_rect.size();
        self.last_canvas_viewport_rect = viewport_rect;

        if self.pending_fit_width
            && viewport_rect.width() > 100.0
            && let Some(first_page) = doc.pages.first()
        {
            self.zoom =
                compute_fit_width_zoom(first_page.width_pt, viewport_rect.width(), DESK_PADDING * 2.0);
            self.pending_fit_width = false;
        }

        let ppp = ui.ctx().pixels_per_point();
        let max_gpu_side = ui
            .ctx()
            .input(|i| i.max_texture_side)
            .min(DEFAULT_MAX_TEXTURE_SIDE as usize) as u32;

        let mut page_layouts: Vec<(usize, f32, f32, f32, f32)> = Vec::new();
        let mut max_row_w = 0.0_f32;
        let mut y_cursor = DESK_PADDING;
        match self.phase6_ui.view_layout {
            ViewLayout::Continuous => {
                for (idx, page) in doc.pages.iter().enumerate() {
                    let (pw, ph) = page.logical_size(self.zoom);
                    page_layouts.push((idx, 0.0, y_cursor, pw, ph));
                    max_row_w = max_row_w.max(pw);
                    y_cursor += ph + PAGE_GAP;
                }
            }
            ViewLayout::SinglePage => {
                let idx = self.current_page.min(doc.pages.len().saturating_sub(1));
                let (pw, ph) = doc.pages[idx].logical_size(self.zoom);
                page_layouts.push((idx, 0.0, y_cursor, pw, ph));
                max_row_w = pw;
                y_cursor += ph + PAGE_GAP;
            }
            ViewLayout::TwoUp => {
                let mut idx = 0;
                while idx < doc.pages.len() {
                    let (lw, lh) = doc.pages[idx].logical_size(self.zoom);
                    if idx + 1 < doc.pages.len() {
                        let (rw, rh) = doc.pages[idx + 1].logical_size(self.zoom);
                        let row_w = lw + PAGE_GAP + rw;
                        let row_h = lh.max(rh);
                        page_layouts.push((idx, -row_w * 0.5, y_cursor + (row_h - lh) * 0.5, lw, lh));
                        page_layouts.push((
                            idx + 1,
                            -row_w * 0.5 + lw + PAGE_GAP,
                            y_cursor + (row_h - rh) * 0.5,
                            rw,
                            rh,
                        ));
                        max_row_w = max_row_w.max(row_w);
                        y_cursor += row_h + PAGE_GAP;
                        idx += 2;
                    } else {
                        page_layouts.push((idx, -lw * 0.5, y_cursor, lw, lh));
                        max_row_w = max_row_w.max(lw);
                        y_cursor += lh + PAGE_GAP;
                        idx += 1;
                    }
                }
            }
        }
        let total_content_h = (y_cursor - PAGE_GAP + DESK_PADDING).max(viewport_rect.height());
        let total_content_w = (max_row_w + DESK_PADDING * 2.0).max(viewport_rect.width());

        if let Some(target_idx) = self.pending_page_jump.take() {
            if self.phase6_ui.view_layout == ViewLayout::SinglePage {
                self.current_page = target_idx.min(doc.pages.len().saturating_sub(1));
                self.pending_scroll_offset = Some(ScrollTarget { offset: Vec2::ZERO });
            } else if let Some((_, _, page_y, _, _)) =
                page_layouts.iter().find(|(pi, _, _, _, _)| *pi == target_idx)
            {
                let target_y = (*page_y - DESK_PADDING * 0.5).max(0.0);
                self.pending_scroll_offset = Some(ScrollTarget {
                    offset: Vec2::new(self.canvas_scroll_offset.x, target_y),
                });
            }
        }

        let pointer_in_canvas = ui
            .ctx()
            .input(|i| i.pointer.hover_pos().is_some_and(|pt| viewport_rect.contains(pt)));
        let space_held = self.password_prompt.is_none()
            && !ui.ctx().egui_wants_keyboard_input()
            && ui.input(|i| i.key_down(Key::Space));
        let (middle_down, primary_down, pointer_delta, zoom_delta, hover_pos) = ui.input(|i| {
            (
                i.pointer.button_down(egui::PointerButton::Middle),
                i.pointer.button_down(egui::PointerButton::Primary),
                i.pointer.delta(),
                i.zoom_delta(),
                i.pointer.hover_pos(),
            )
        });

        let panning = pointer_in_canvas && (middle_down || (space_held && primary_down));
        if space_held && pointer_in_canvas {
            ui.ctx().set_cursor_icon(if primary_down {
                CursorIcon::Grabbing
            } else {
                CursorIcon::Grab
            });
        } else if panning {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }

        if panning && pointer_delta != Vec2::ZERO {
            let max_scroll_x = (total_content_w - viewport_rect.width()).max(0.0);
            let max_scroll_y = (total_content_h - viewport_rect.height()).max(0.0);
            let next = Vec2::new(
                (self.canvas_scroll_offset.x - pointer_delta.x).clamp(0.0, max_scroll_x),
                (self.canvas_scroll_offset.y - pointer_delta.y).clamp(0.0, max_scroll_y),
            );
            self.pending_scroll_offset = Some(ScrollTarget { offset: next });
        }

        if pointer_in_canvas && (zoom_delta - 1.0).abs() > 0.001 {
            let old_zoom = self.zoom;
            let new_zoom = (old_zoom * zoom_delta).clamp(MIN_ZOOM, MAX_ZOOM);
            if (new_zoom - old_zoom).abs() > 0.0005 {
                let ratio = new_zoom / old_zoom;
                let anchor_local = hover_pos
                    .map(|pt| pt - viewport_rect.min)
                    .unwrap_or(viewport_rect.size() * 0.5);
                let content_point = self.canvas_scroll_offset + anchor_local;
                let new_offset = Vec2::new(
                    (content_point.x * ratio - anchor_local.x).max(0.0),
                    (content_point.y * ratio - anchor_local.y).max(0.0),
                );
                self.zoom = new_zoom;
                self.pending_scroll_offset = Some(ScrollTarget { offset: new_offset });
            }
        }

        let mut scroll_area = ScrollArea::both()
            .id_salt("pdf_canvas_scroll")
            .auto_shrink([false, false]);
        if let Some(target) = self.pending_scroll_offset.take() {
            scroll_area = scroll_area
                .horizontal_scroll_offset(target.offset.x)
                .vertical_scroll_offset(target.offset.y);
        }

        let mut render_requests = Vec::new();
        let mut inspect_requests = Vec::new();
        let mut visible_page_rects = HashMap::new();
        let interactive_mode = matches!(
            self.active_mode,
            AppMode::SelectEdit | AppMode::Image | AppMode::Text | AppMode::Annotate | AppMode::Redact
        ) && !space_held
            && !middle_down;

        let scroll_out = scroll_area.show_viewport(ui, |ui, visible_rect| {
            let (canvas_rect, _) = ui.allocate_exact_size(
                Vec2::new(total_content_w, total_content_h),
                Sense::hover(),
            );

            let lookahead_y = visible_rect.height().max(240.0) * 0.5;
            let cull_top = visible_rect.top() - lookahead_y;
            let cull_bottom = visible_rect.bottom() + lookahead_y;

            let viewport_center_y = visible_rect.center().y;
            let mut closest_page = self.current_page.min(doc.pages.len().saturating_sub(1));
            let mut closest_dist = f32::INFINITY;

            let mut fallback_draws = Vec::new();
            let mut exact_hits = Vec::new();

            for &(page_idx, rel_x, y_off, pw, ph) in &page_layouts {
                let page_center_y = y_off + ph * 0.5;
                let dist = (page_center_y - viewport_center_y).abs();
                if dist < closest_dist {
                    closest_dist = dist;
                    closest_page = page_idx;
                }

                let page_bottom = y_off + ph;
                if page_bottom < cull_top || y_off > cull_bottom {
                    continue;
                }

                let page_left = if self.phase6_ui.view_layout == ViewLayout::TwoUp {
                    canvas_rect.left() + total_content_w * 0.5 + rel_x
                } else {
                    canvas_rect.left() + ((total_content_w - pw) * 0.5).max(0.0)
                };
                let page_rect = Rect::from_min_size(
                    Pos2::new(page_left, canvas_rect.top() + y_off),
                    Vec2::new(pw, ph),
                );
                let srect = ScreenRect::new(
                    page_rect.left(),
                    page_rect.top(),
                    page_rect.right(),
                    page_rect.bottom(),
                );
                visible_page_rects.insert(page_idx, srect);
                inspect_requests.push(page_idx);

                let shadow = theme::page_shadow(p).as_shape(page_rect, CornerRadius::same(1));
                ui.painter().add(shadow);
                ui.painter()
                    .rect_filled(page_rect, CornerRadius::same(1), p.surface_paper);

                let dims = compute_page_render_dimensions(
                    doc.pages[page_idx],
                    self.zoom,
                    ppp,
                    max_gpu_side,
                    MAX_SINGLE_PAGE_BYTES,
                );
                let key = PageCacheKey {
                    page_index: page_idx,
                    width_px: dims.width_px,
                    height_px: dims.height_px,
                };

                if self.page_cache.contains_key(&key) {
                    exact_hits.push((key, page_rect));
                } else {
                    if let Some(fb) = self.best_fallback_page_texture(page_idx) {
                        fallback_draws.push((fb.id(), page_rect));
                    }
                    render_requests.push((page_idx, dims.width_px, dims.height_px));
                }

                ui.painter().rect_stroke(
                    page_rect,
                    CornerRadius::same(1),
                    Stroke::new(1.0, p.border_muted),
                    StrokeKind::Outside,
                );
            }

            self.current_page = closest_page;

            let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
            for (tex_id, rect) in fallback_draws {
                ui.painter().image(tex_id, rect, uv, Color32::WHITE);
            }
            for (key, rect) in exact_hits {
                if let Some(entry) = self.page_cache.get(&key) {
                    ui.painter().image(entry.handle.id(), rect, uv, Color32::WHITE);
                }
            }

            // Paint just-committed ink strokes seamlessly until PDFium returns the fresh page bitmap.
            for (&pi, strokes) in &self.pending_ink_previews {
                let (Some(&sr), Some(page_m)) = (visible_page_rects.get(&pi), doc.pages.get(pi)) else {
                    continue;
                };
                let xform = PageCoordinateTransform::new(page_m.crop_box, page_m.rotation_degrees, sr);
                for (pts, rgb, width_pt, op) in strokes {
                    let col = Color32::from_rgba_unmultiplied(
                        rgb[0],
                        rgb[1],
                        rgb[2],
                        (op * 255.0).round() as u8,
                    );
                    let sw = (*width_pt * xform.scale()).max(1.2);
                    for pair in pts.windows(2) {
                        let a = xform.pdf_to_screen(pair[0]);
                        let b = xform.pdf_to_screen(pair[1]);
                        ui.painter().line_segment(
                            [Pos2::new(a.x, a.y), Pos2::new(b.x, b.y)],
                            Stroke::new(sw, col),
                        );
                        ui.painter().circle_filled(Pos2::new(b.x, b.y), sw * 0.5, col);
                    }
                    if pts.len() == 1 {
                        let a = xform.pdf_to_screen(pts[0]);
                        ui.painter().circle_filled(Pos2::new(a.x, a.y), sw * 0.5, col);
                    }
                }
            }

            // Paint translucent search match highlights across visible pages.
            if !self.phase6_ui.search_hits.is_empty() {
                let active_hi = self.phase6_ui.active_hit_index;
                for (hi, hit) in self.phase6_ui.search_hits.iter().enumerate() {
                    let Some(&sr) = visible_page_rects.get(&hit.page_index) else {
                        continue;
                    };
                    let Some(page_m) = doc.pages.get(hit.page_index) else {
                        continue;
                    };
                    let xform = PageCoordinateTransform::new(page_m.crop_box, page_m.rotation_degrees, sr);
                    let is_active = active_hi == Some(hi);
                    let fill = if is_active {
                        Color32::from_rgba_unmultiplied(193, 95, 60, 105)
                    } else {
                        Color32::from_rgba_unmultiplied(255, 213, 79, 95)
                    };
                    for r_pt in &hit.rects_pt {
                        let s = xform.pdf_rect_to_screen(*r_pt);
                        let rr = Rect::from_min_max(Pos2::new(s.min_x, s.min_y), Pos2::new(s.max_x, s.max_y));
                        ui.painter().rect_filled(rr, CornerRadius::same(2), fill);
                        if is_active {
                            ui.painter().rect_stroke(
                                rr,
                                CornerRadius::same(2),
                                Stroke::new(1.5, p.accent_primary),
                                StrokeKind::Outside,
                            );
                        }
                    }
                }
            }

            if interactive_mode && !self.phase6_ui.read_mode {
                self.interact_and_paint_overlays(ui, p, doc, &visible_page_rects);
            }
        });

        self.canvas_scroll_offset = scroll_out.state.clamped_offset();
        self.last_page_screen_rects = visible_page_rects;

        for page_idx in inspect_requests {
            self.ensure_page_inspected(page_idx);
        }
        for (page_idx, w, h) in render_requests {
            self.request_page_render(page_idx, w, h);
        }
    }

    fn interact_and_paint_overlays(
        &mut self,
        ui: &mut egui::Ui,
        p: ThemePalette,
        doc: &DocumentSummary,
        visible_page_rects: &HashMap<usize, ScreenRect>,
    ) {
        let ctx = ui.ctx().clone();
        let (pointer_pos, pressed, double_clicked, released, shift_held) = ctx.input(|i| {
            (
                i.pointer.hover_pos().or(i.pointer.latest_pos()),
                i.pointer.button_pressed(egui::PointerButton::Primary),
                i.pointer.button_double_clicked(egui::PointerButton::Primary),
                i.pointer.button_released(egui::PointerButton::Primary),
                i.modifiers.shift,
            )
        });

        // Always paint pending redaction marks across visible pages.
        draw_pending_redactions(
            ui.painter(),
            p,
            &self.phase5_ui.pending_redactions,
            visible_page_rects,
            doc,
        );

        // Handle Annotate & Redact drawing interactions before object selection.
        if matches!(self.active_mode, AppMode::Annotate | AppMode::Redact) {
            self.interact_phase5_overlay(ui, p, doc, visible_page_rects, pointer_pos, pressed, released);
            return;
        }

        // If an inline text editor is active, render it on top and suspend object dragging.
        if let Some(active_page) = self.text_ui.active_edit.as_ref().map(|e| e.page_index) {
            if let (Some(&srect), Some(page)) =
                (visible_page_rects.get(&active_page), doc.pages.get(active_page))
            {
                let xform = PageCoordinateTransform::new(page.crop_box, page.rotation_degrees, srect);
                if let Some(text_act) =
                    render_inline_text_editor(ui, p, &mut self.text_ui, active_page, &xform)
                {
                    self.handle_text_edit_action(text_act);
                }
            }
            return;
        }

        // In Text mode, hovering any clustered paragraph block previews its editable outline.
        if self.active_mode == AppMode::Text
            && let Some(pos) = pointer_pos
        {
            for (&page_idx, &srect) in visible_page_rects {
                if pos.x < srect.min_x
                    || pos.x > srect.max_x
                    || pos.y < srect.min_y
                    || pos.y > srect.max_y
                {
                    continue;
                }
                if let (Some(page), Some(blocks)) =
                    (doc.pages.get(page_idx), self.page_text_blocks.get(&page_idx))
                {
                    let xform =
                        PageCoordinateTransform::new(page.crop_box, page.rotation_degrees, srect);
                    let ptr_pdf = xform.screen_to_pdf(Point2D::new(pos.x, pos.y));
                    if let Some(block) = blocks.iter().find(|b| b.bounds_pt.contains_point(ptr_pdf)) {
                        let sr = xform.pdf_rect_to_screen(block.bounds_pt);
                        ui.painter().rect_stroke(
                            Rect::from_min_max(
                                Pos2::new(sr.min_x - 2.0, sr.min_y - 2.0),
                                Pos2::new(sr.max_x + 2.0, sr.max_y + 2.0),
                            ),
                            CornerRadius::same(2),
                            Stroke::new(1.25, p.accent_primary.gamma_multiply(0.8)),
                            StrokeKind::Outside,
                        );
                    }
                }
                break;
            }
        }

        // Double-clicking any existing text block opens the inline editor directly in place.
        if double_clicked && let Some(pos) = pointer_pos {
            for (&page_idx, &srect) in visible_page_rects {
                if pos.x < srect.min_x
                    || pos.x > srect.max_x
                    || pos.y < srect.min_y
                    || pos.y > srect.max_y
                {
                    continue;
                }
                let Some(page) = doc.pages.get(page_idx) else {
                    continue;
                };
                let xform =
                    PageCoordinateTransform::new(page.crop_box, page.rotation_degrees, srect);
                let ptr_pdf = xform.screen_to_pdf(Point2D::new(pos.x, pos.y));
                let hit_block = self.page_text_blocks.get(&page_idx).and_then(|blocks| {
                    blocks
                        .iter()
                        .find(|b| b.bounds_pt.contains_point(ptr_pdf))
                        .cloned()
                });
                if let Some(block) = hit_block {
                    self.ensure_system_fonts_loaded();
                    self.selected_page = Some(page_idx);
                    self.selected_objects = block.member_object_indices.iter().copied().collect();
                    self.text_ui.active_edit = Some(ActiveTextEdit::from_block(page_idx, &block));
                    self.drag_action = None;
                    self.inspector_open = true;
                    return;
                }
                break;
            }
        }

        // Clicking empty space in Text mode drops a new floating text box right at the cursor.
        if pressed && self.active_mode == AppMode::Text && let Some(pos) = pointer_pos {
            for (&page_idx, &srect) in visible_page_rects {
                if pos.x < srect.min_x
                    || pos.x > srect.max_x
                    || pos.y < srect.min_y
                    || pos.y > srect.max_y
                {
                    continue;
                }
                let Some(page) = doc.pages.get(page_idx) else {
                    continue;
                };
                let xform =
                    PageCoordinateTransform::new(page.crop_box, page.rotation_degrees, srect);
                let ptr_pdf = xform.screen_to_pdf(Point2D::new(pos.x, pos.y));
                let hit_block = self.page_text_blocks.get(&page_idx).and_then(|blocks| {
                    blocks
                        .iter()
                        .find(|b| b.bounds_pt.contains_point(ptr_pdf))
                        .cloned()
                });
                self.ensure_system_fonts_loaded();
                if let Some(block) = hit_block {
                    self.selected_page = Some(page_idx);
                    self.selected_objects = block.member_object_indices.iter().copied().collect();
                    self.text_ui.active_edit = Some(ActiveTextEdit::from_block(page_idx, &block));
                } else {
                    self.text_ui.active_edit = Some(ActiveTextEdit::new_box(
                        page_idx,
                        ptr_pdf,
                        self.text_ui.default_new_style.clone(),
                    ));
                }
                self.inspector_open = true;
                return;
            }
        }

        if let Some(mut drag) = self.drag_action.take() {
            let drag_page = match &drag {
                DragAction::Move { page_index, .. }
                | DragAction::Handle { page_index, .. }
                | DragAction::Marquee { page_index, .. } => *page_index,
            };
            if let (Some(pos), Some(&srect), Some(page)) = (
                pointer_pos,
                visible_page_rects.get(&drag_page),
                doc.pages.get(drag_page),
            ) {
                let xform = PageCoordinateTransform::new(page.crop_box, page.rotation_degrees, srect);
                let ptr_pdf = xform.screen_to_pdf(Point2D::new(pos.x, pos.y));

                match &mut drag {
                    DragAction::Move {
                        start_pdf,
                        initial,
                        current_delta,
                        guides,
                        ..
                    } => {
                        let raw_dx = ptr_pdf.x - start_pdf.x;
                        let raw_dy = ptr_pdf.y - start_pdf.y;
                        if let Some((_, first_rect, _)) = initial.first() {
                            let moved = first_rect.translated(raw_dx, raw_dy);
                            let selected_set: HashSet<usize> =
                                initial.iter().map(|(i, _, _)| *i).collect();
                            let others: Vec<PdfRectPt> = self
                                .page_objects
                                .get(&drag_page)
                                .map(|objs| {
                                    objs.iter()
                                        .filter(|o| !selected_set.contains(&o.index))
                                        .map(|o| o.bounds_pt)
                                        .collect()
                                })
                                .unwrap_or_default();
                            let snap = compute_snap_guides(
                                moved,
                                page.crop_box,
                                PAGE_MARGIN_PT,
                                &others,
                                SNAP_THRESHOLD_PT,
                            );
                            *current_delta = Point2D::new(raw_dx + snap.dx, raw_dy + snap.dy);
                            *guides = snap.guides;
                        } else {
                            *current_delta = Point2D::new(raw_dx, raw_dy);
                            guides.clear();
                        }
                    }
                    DragAction::Handle {
                        handle,
                        initial_rect,
                        start_angle_rad,
                        current_rect,
                        current_angle_delta_rad,
                        ..
                    } => {
                        if *handle == HandleKind::Rotate {
                            let c = initial_rect.center();
                            let ang = (ptr_pdf.y - c.y).atan2(ptr_pdf.x - c.x);
                            *current_angle_delta_rad = ang - *start_angle_rad;
                        } else {
                            *current_rect =
                                resize_pdf_rect(*initial_rect, *handle, ptr_pdf, shift_held, 6.0);
                        }
                    }
                    DragAction::Marquee { current_pdf, .. } => {
                        *current_pdf = ptr_pdf;
                    }
                }
            }

            if released {
                self.commit_drag_action(drag, &ctx);
            } else {
                self.drag_action = Some(drag);
            }
        } else if pressed && let Some(pos) = pointer_pos {
            let mut started_drag = false;

            if let (Some(sel_page), Some(&sel_obj_idx)) =
                (self.selected_page, self.selected_objects.iter().next())
                && self.selected_objects.len() == 1
                && let (Some(&srect), Some(page), Some(obj)) = (
                    visible_page_rects.get(&sel_page),
                    doc.pages.get(sel_page),
                    self.page_objects.get(&sel_page).and_then(|v| v.get(sel_obj_idx)),
                )
            {
                let xform = PageCoordinateTransform::new(page.crop_box, page.rotation_degrees, srect);
                let obj_srect = xform.pdf_rect_to_screen(obj.bounds_pt);
                if let Some(handle) = hit_test_handles(obj_srect, pos) {
                    let ptr_pdf = xform.screen_to_pdf(Point2D::new(pos.x, pos.y));
                    let c = obj.bounds_pt.center();
                    let start_angle_rad = (ptr_pdf.y - c.y).atan2(ptr_pdf.x - c.x);
                    self.drag_action = Some(DragAction::Handle {
                        page_index: sel_page,
                        object_index: sel_obj_idx,
                        handle,
                        initial_rect: obj.bounds_pt,
                        initial_matrix: obj.matrix,
                        start_angle_rad,
                        current_rect: obj.bounds_pt,
                        current_angle_delta_rad: 0.0,
                    });
                    started_drag = true;
                }
            }

            if !started_drag {
                for (&page_idx, &srect) in visible_page_rects {
                    if pos.x < srect.min_x
                        || pos.x > srect.max_x
                        || pos.y < srect.min_y
                        || pos.y > srect.max_y
                    {
                        continue;
                    }
                    let Some(page) = doc.pages.get(page_idx) else {
                        continue;
                    };
                    let xform =
                        PageCoordinateTransform::new(page.crop_box, page.rotation_degrees, srect);
                    let ptr_pdf = xform.screen_to_pdf(Point2D::new(pos.x, pos.y));
                    let objs = self.page_objects.get(&page_idx).cloned().unwrap_or_default();
                    let tol_pt = 4.0 / xform.scale();
                    let page_area = (page.crop_box.width() * page.crop_box.height()).max(1.0);
                    let alt_held = ctx.input(|i| i.modifiers.alt);

                    if let Some(hit_idx) = hit_test_selectable_object(&objs, ptr_pdf, tol_pt, page_area, alt_held) {
                        if shift_held && self.selected_page == Some(page_idx) {
                            if !self.selected_objects.insert(hit_idx) {
                                self.selected_objects.remove(&hit_idx);
                            }
                        } else if self.selected_page != Some(page_idx)
                            || !self.selected_objects.contains(&hit_idx)
                        {
                            self.selected_page = Some(page_idx);
                            self.selected_objects.clear();
                            self.selected_objects.insert(hit_idx);
                        }
                        self.sync_inspector_visibility();

                        let initial: Vec<_> = self
                            .selected_objects
                            .iter()
                            .filter_map(|&idx| objs.get(idx).map(|o| (idx, o.bounds_pt, o.matrix)))
                            .collect();
                        if !initial.is_empty() {
                            self.drag_action = Some(DragAction::Move {
                                page_index: page_idx,
                                start_pdf: ptr_pdf,
                                initial,
                                current_delta: Point2D::new(0.0, 0.0),
                                guides: Vec::new(),
                            });
                        }
                    } else {
                        if !shift_held {
                            self.selected_page = None;
                            self.selected_objects.clear();
                            self.sync_inspector_visibility();
                        }
                        self.drag_action = Some(DragAction::Marquee {
                            page_index: page_idx,
                            start_pdf: ptr_pdf,
                            current_pdf: ptr_pdf,
                        });
                    }
                    break;
                }
            }
        }

        let painter = ui.painter();
        if let Some(sel_page) = self.selected_page
            && let (Some(&srect), Some(page), Some(objs)) = (
                visible_page_rects.get(&sel_page),
                doc.pages.get(sel_page),
                self.page_objects.get(&sel_page),
            )
        {
            let xform = PageCoordinateTransform::new(page.crop_box, page.rotation_degrees, srect);

            if let Some(pos) = pointer_pos
                && self.drag_action.is_none()
            {
                let ptr_pdf = xform.screen_to_pdf(Point2D::new(pos.x, pos.y));
                let page_area = (page.crop_box.width() * page.crop_box.height()).max(1.0);
                let alt_held = ctx.input(|i| i.modifiers.alt);
                if let Some(hover_idx) = hit_test_selectable_object(objs, ptr_pdf, 2.0 / xform.scale(), page_area, alt_held)
                    && !self.selected_objects.contains(&hover_idx)
                    && let Some(hover_obj) = objs.get(hover_idx)
                {
                    let hs = xform.pdf_rect_to_screen(hover_obj.bounds_pt);
                    painter.rect_stroke(
                        Rect::from_min_max(Pos2::new(hs.min_x, hs.min_y), Pos2::new(hs.max_x, hs.max_y)),
                        CornerRadius::ZERO,
                        Stroke::new(1.0, p.accent_primary.gamma_multiply(0.55)),
                        StrokeKind::Outside,
                    );
                }
            }

            let single_selected = self.selected_objects.len() == 1;
            for &idx in &self.selected_objects {
                let Some(obj) = objs.get(idx) else {
                    continue;
                };
                let preview_rect = match &self.drag_action {
                    Some(DragAction::Move {
                        page_index,
                        current_delta,
                        ..
                    }) if *page_index == sel_page => {
                        obj.bounds_pt.translated(current_delta.x, current_delta.y)
                    }
                    Some(DragAction::Handle {
                        page_index,
                        object_index,
                        current_rect,
                        ..
                    }) if *page_index == sel_page && *object_index == idx => *current_rect,
                    _ => obj.bounds_pt,
                };
                let sr = xform.pdf_rect_to_screen(preview_rect);
                let egui_rect = Rect::from_min_max(
                    Pos2::new(sr.min_x, sr.min_y),
                    Pos2::new(sr.max_x, sr.max_y),
                );
                // Live visual "pre-look" preview while dragging/moving/resizing an object.
                if let Some(DragAction::Move {
                    page_index,
                    current_delta,
                    ..
                }) = &self.drag_action
                    && *page_index == sel_page
                    && (current_delta.x.abs() > 0.1 || current_delta.y.abs() > 0.1)
                {
                    let orig_sr = xform.pdf_rect_to_screen(obj.bounds_pt);
                    let orig_er = Rect::from_min_max(
                        Pos2::new(orig_sr.min_x, orig_sr.min_y),
                        Pos2::new(orig_sr.max_x, orig_sr.max_y),
                    );
                    painter.rect_stroke(
                        orig_er,
                        CornerRadius::ZERO,
                        Stroke::new(1.0, p.border_muted.gamma_multiply(0.75)),
                        StrokeKind::Outside,
                    );
                    if obj.kind == PageObjectKind::Text
                        && let Some(ti) = obj.text_info.as_ref()
                    {
                        painter.rect_filled(
                            egui_rect,
                            CornerRadius::same(1),
                            Color32::from_rgba_unmultiplied(255, 255, 255, 225),
                        );
                        let fsize = (ti.font_size_pt * xform.scale()).clamp(6.0, 96.0);
                        let tcol = Color32::from_rgba_unmultiplied(
                            ti.color_rgba[0],
                            ti.color_rgba[1],
                            ti.color_rgba[2],
                            ti.color_rgba[3].max(160),
                        );
                        painter.text(
                            Pos2::new(egui_rect.left() + 1.0, egui_rect.center().y),
                            Align2::LEFT_CENTER,
                            &ti.text,
                            egui::FontId::proportional(fsize),
                            tcol,
                        );
                    } else {
                        painter.rect_filled(
                            egui_rect,
                            CornerRadius::same(1),
                            Color32::from_rgba_unmultiplied(193, 95, 60, 42),
                        );
                    }
                    let pill = format!("Δ {:+.1}, {:+.1} pt", current_delta.x, current_delta.y);
                    painter.text(
                        Pos2::new(egui_rect.left(), egui_rect.top() - 8.0),
                        Align2::LEFT_BOTTOM,
                        pill,
                        egui::FontId::proportional(11.0),
                        p.accent_primary,
                    );
                } else if let Some(DragAction::Handle {
                    page_index,
                    object_index,
                    handle,
                    current_angle_delta_rad,
                    ..
                }) = &self.drag_action
                    && *page_index == sel_page
                    && *object_index == idx
                {
                    let info = if *handle == HandleKind::Rotate {
                        format!("{:+.1}°", current_angle_delta_rad.to_degrees())
                    } else {
                        format!("{:.1} × {:.1} pt", preview_rect.width(), preview_rect.height())
                    };
                    painter.text(
                        Pos2::new(egui_rect.left(), egui_rect.top() - 8.0),
                        Align2::LEFT_BOTTOM,
                        info,
                        egui::FontId::proportional(11.0),
                        p.accent_primary,
                    );
                }
                painter.rect_stroke(
                    egui_rect,
                    CornerRadius::ZERO,
                    Stroke::new(1.5, p.accent_primary),
                    StrokeKind::Outside,
                );

                if single_selected {
                    for (_kind, pos) in handle_positions(sr) {
                        let hr = Rect::from_center_size(pos, Vec2::splat(HANDLE_RADIUS * 2.0));
                        painter.rect_filled(hr, CornerRadius::same(1), p.surface_paper);
                        painter.rect_stroke(
                            hr,
                            CornerRadius::same(1),
                            Stroke::new(1.5, p.accent_primary),
                            StrokeKind::Inside,
                        );
                    }
                    let top_mid = Pos2::new(egui_rect.center().x, egui_rect.top());
                    let rot_pos = Pos2::new(top_mid.x, top_mid.y - ROTATE_HANDLE_OFFSET);
                    painter.line_segment([top_mid, rot_pos], Stroke::new(1.25, p.accent_primary));
                    painter.circle(
                        rot_pos,
                        HANDLE_RADIUS + 0.5,
                        p.surface_paper,
                        Stroke::new(1.5, p.accent_primary),
                    );
                }
            }
        }

        match &self.drag_action {
            Some(DragAction::Move {
                page_index, guides, ..
            }) => {
                if let (Some(&srect), Some(page)) =
                    (visible_page_rects.get(page_index), doc.pages.get(*page_index))
                {
                    let xform =
                        PageCoordinateTransform::new(page.crop_box, page.rotation_degrees, srect);
                    for g in guides {
                        match *g {
                            SnapGuide::Vertical { x, y_start, y_end } => {
                                let a = xform.pdf_to_screen(Point2D::new(x, y_start));
                                let b = xform.pdf_to_screen(Point2D::new(x, y_end));
                                painter.line_segment(
                                    [Pos2::new(a.x, a.y), Pos2::new(b.x, b.y)],
                                    Stroke::new(1.0, p.accent_primary),
                                );
                            }
                            SnapGuide::Horizontal { y, x_start, x_end } => {
                                let a = xform.pdf_to_screen(Point2D::new(x_start, y));
                                let b = xform.pdf_to_screen(Point2D::new(x_end, y));
                                painter.line_segment(
                                    [Pos2::new(a.x, a.y), Pos2::new(b.x, b.y)],
                                    Stroke::new(1.0, p.accent_primary),
                                );
                            }
                        }
                    }
                }
            }
            Some(DragAction::Marquee {
                page_index,
                start_pdf,
                current_pdf,
            }) => {
                if let (Some(&srect), Some(page)) =
                    (visible_page_rects.get(page_index), doc.pages.get(*page_index))
                {
                    let xform =
                        PageCoordinateTransform::new(page.crop_box, page.rotation_degrees, srect);
                    let m_pdf =
                        PdfRectPt::new(start_pdf.x, start_pdf.y, current_pdf.x, current_pdf.y)
                            .normalized();
                    let ms = xform.pdf_rect_to_screen(m_pdf);
                    let mr = Rect::from_min_max(
                        Pos2::new(ms.min_x, ms.min_y),
                        Pos2::new(ms.max_x, ms.max_y),
                    );
                    painter.rect_filled(
                        mr,
                        CornerRadius::ZERO,
                        Color32::from_rgba_unmultiplied(193, 95, 60, 28),
                    );
                    painter.rect_stroke(
                        mr,
                        CornerRadius::ZERO,
                        Stroke::new(1.0, p.accent_primary),
                        StrokeKind::Inside,
                    );
                }
            }
            _ => {}
        }
    }

    fn commit_drag_action(&mut self, drag: DragAction, ctx: &egui::Context) {
        match drag {
            DragAction::Move {
                page_index,
                initial,
                current_delta,
                ..
            } => {
                if current_delta.x.abs() < 0.25 && current_delta.y.abs() < 0.25 {
                    return;
                }
                let mut hist_items = Vec::new();
                let mut worker_items = Vec::new();
                for (idx, old_rect, old_m) in initial {
                    let new_m = old_m.translated(current_delta.x, current_delta.y);
                    if let Some(objs) = self.page_objects.get_mut(&page_index)
                        && let Some(o) = objs.get_mut(idx)
                    {
                        o.matrix = new_m;
                        o.bounds_pt = old_rect.translated(current_delta.x, current_delta.y);
                    }
                    hist_items.push((idx, old_m, new_m));
                    worker_items.push((idx, new_m));
                }
                if hist_items.len() == 1 {
                    let (idx, old_m, new_m) = hist_items[0];
                    self.history.push(DocumentCommand::TransformObject {
                        label: "Move".to_string(),
                        page_index,
                        object_index: idx,
                        old_matrix: old_m,
                        new_matrix: new_m,
                    });
                } else {
                    self.history.push(DocumentCommand::TransformMultiple {
                        label: "Move Objects".to_string(),
                        page_index,
                        items: hist_items,
                    });
                }
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::ApplyMultipleTransforms {
                        generation: self.doc_generation,
                        page_index,
                        items: worker_items,
                    });
                }
                self.sync_window_title(ctx);
            }
            DragAction::Handle {
                page_index,
                object_index,
                handle,
                initial_rect,
                initial_matrix,
                current_rect,
                current_angle_delta_rad,
                ..
            } => {
                let (label, new_m) = if handle == HandleKind::Rotate {
                    if current_angle_delta_rad.abs() < 0.005 {
                        return;
                    }
                    (
                        "Rotate",
                        initial_matrix.rotated_around(initial_rect.center(), current_angle_delta_rad),
                    )
                } else {
                    if (current_rect.width() - initial_rect.width()).abs() < 0.25
                        && (current_rect.height() - initial_rect.height()).abs() < 0.25
                        && (current_rect.left - initial_rect.left).abs() < 0.25
                        && (current_rect.bottom - initial_rect.bottom).abs() < 0.25
                    {
                        return;
                    }
                    (
                        "Resize",
                        matrix_for_rect_change(initial_rect, current_rect, initial_matrix),
                    )
                };
                if let Some(objs) = self.page_objects.get_mut(&page_index)
                    && let Some(o) = objs.get_mut(object_index)
                {
                    o.matrix = new_m;
                    if handle != HandleKind::Rotate {
                        o.bounds_pt = current_rect;
                    }
                }
                self.history.push(DocumentCommand::TransformObject {
                    label: label.to_string(),
                    page_index,
                    object_index,
                    old_matrix: initial_matrix,
                    new_matrix: new_m,
                });
                if let Some(worker) = self.worker.as_ref() {
                    let _ = worker.send(WorkerCommand::ApplyObjectTransform {
                        generation: self.doc_generation,
                        page_index,
                        object_index,
                        matrix: new_m,
                    });
                }
                self.sync_window_title(ctx);
            }
            DragAction::Marquee {
                page_index,
                start_pdf,
                current_pdf,
            } => {
                let marquee = PdfRectPt::new(start_pdf.x, start_pdf.y, current_pdf.x, current_pdf.y)
                    .normalized();
                if marquee.width() < 2.0 && marquee.height() < 2.0 {
                    return;
                }
                if let Some(objs) = self.page_objects.get(&page_index) {
                    let rects: Vec<PdfRectPt> = objs.iter().map(|o| o.bounds_pt).collect();
                    let hits = select_in_marquee(&rects, marquee);
                    if !hits.is_empty() {
                        self.selected_page = Some(page_index);
                        self.selected_objects = hits.into_iter().collect();
                        self.sync_inspector_visibility();
                    }
                }
            }
        }
    }

    fn render_drag_overlay(&self, ctx: &egui::Context) {
        let hovered = ctx.input(|i| i.raw.hovered_files.clone());
        if hovered.is_empty() {
            return;
        }
        let p = self.palette();
        let is_image = hovered.first().is_some_and(|f| {
            f.path
                .as_ref()
                .and_then(|path| path.extension())
                .and_then(|e| e.to_str())
                .is_some_and(|ext| {
                    matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "png" | "jpg" | "jpeg" | "bmp" | "webp"
                    )
                })
        });
        let label = if is_image && self.document.is_some() {
            "Drop image onto page to place"
        } else {
            "Drop PDF to open"
        };
        let rect = ctx.content_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("pdf_drop_overlay"),
        ));
        painter.rect_filled(
            rect,
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(p.bg_desk.r(), p.bg_desk.g(), p.bg_desk.b(), 215),
        );
        let inset = rect.shrink(28.0);
        painter.rect_stroke(
            inset,
            CornerRadius::same(8),
            Stroke::new(2.0, p.accent_primary),
            StrokeKind::Inside,
        );
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(20.0),
            p.accent_primary,
        );
    }

    fn render_password_modal(&mut self, ctx: &egui::Context) {
        let Some(mut prompt) = self.password_prompt.take() else {
            return;
        };
        let p = self.palette();
        let mut submit = false;
        let mut cancel = false;

        egui::Window::new("Password Required")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(theme::card_frame(p, Margin::same(20)))
            .show(ctx, |ui| {
                ui.set_width(340.0);
                ui.label(
                    RichText::new(format!("`{}` is encrypted.", prompt.document_name))
                        .color(p.text_ink),
                );
                if prompt.wrong_password {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Incorrect password. Please try again.")
                            .small()
                            .color(p.accent_primary),
                    );
                }
                ui.add_space(10.0);
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut prompt.password_input)
                        .password(true)
                        .hint_text("Enter document password")
                        .desired_width(f32::INFINITY),
                );
                if prompt.focus_requested {
                    resp.request_focus();
                    prompt.focus_requested = false;
                }
                if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    submit = true;
                }
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(theme::primary_button("Unlock")).clicked() {
                            submit = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
            });

        if submit {
            let password = std::mem::take(&mut prompt.password_input);
            if let Some(worker) = self.worker.as_ref() {
                let _ = worker.send(WorkerCommand::UnlockPending {
                    generation: prompt.generation,
                    password,
                });
                self.is_loading = true;
                self.loading_name = Some(prompt.document_name);
            }
        } else if cancel {
            if let Some(worker) = self.worker.as_ref() {
                let _ = worker.send(WorkerCommand::CancelPending {
                    generation: prompt.generation,
                });
            }
        } else {
            self.password_prompt = Some(prompt);
        }
    }
}

impl eframe::App for RePdfApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // Matching clear color eliminates black/stale ghost flashes on Windows maximize/minimize.
        theme::to_clear_color(self.palette().bg_desk)
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.track_window_transitions(&ctx);
        self.drain_worker_events(&ctx);
        self.tick_autosave_recovery();
        self.handle_window_close_guard(&ctx);
        self.handle_dropped_files(&ctx);
        self.handle_keyboard_shortcuts(&ctx);

        self.render_integrated_titlebar(ui);
        if !self.phase6_ui.read_mode {
            self.render_top_ribbon(ui);
            let pal_tab = self.palette();
            let mut tab_actions = Vec::new();
            if !self.phase6_ui.tabs.is_empty() {
                egui::Panel::top("doc_tab_strip")
                    .frame(Frame::new().fill(pal_tab.bg_chrome))
                    .show_separator_line(false)
                    .show(ui, |ui| {
                        tab_actions = render_tab_strip(ui, &self.phase6_ui, &pal_tab);
                    });
            }
            for act in tab_actions {
                self.handle_phase6_action(act, &ctx);
            }
            self.render_status_bar(ui);
            self.render_left_rail(ui);
            self.render_right_inspector(ui);
        }
        self.render_central_canvas(ui);

        if self.phase6_ui.read_mode {
            egui::Area::new(egui::Id::unique("repdf_exit_read_mode"))
                .anchor(Align2::RIGHT_TOP, Vec2::new(-14.0, 42.0))
                .order(egui::Order::Foreground)
                .show(&ctx, |ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("Exit Read (F11)").color(Color32::WHITE))
                                .fill(self.palette().accent_primary),
                        )
                        .clicked()
                    {
                        self.phase6_ui.read_mode = false;
                    }
                });
        }

        let pal = self.palette();
        let find_actions = render_find_bar(
            &ctx,
            self.last_canvas_viewport_rect,
            &mut self.phase6_ui,
            &pal,
        );
        for act in find_actions {
            self.handle_phase6_action(act, &ctx);
        }
        let palette_actions = render_command_palette(&ctx, &mut self.phase6_ui, &pal);
        for act in palette_actions {
            self.handle_phase6_action(act, &ctx);
        }
        let rec_actions = render_recovery_modal(&ctx, &self.phase6_ui, &pal);
        for act in rec_actions {
            self.handle_phase6_action(act, &ctx);
        }
        let close_actions = render_close_confirm_modal(&ctx, &self.phase6_ui, &pal);
        for act in close_actions {
            self.handle_phase6_action(act, &ctx);
        }

        self.render_drag_overlay(&ctx);
        self.render_password_modal(&ctx);
        if let Some(meta_act) =
            render_metadata_modal(&ctx, self.palette(), &mut self.metadata_ui, self.document.is_some())
        {
            self.handle_metadata_action(meta_act);
        }
        if let Some(p5_act) = render_forms_modal(&ctx, pal, &mut self.phase5_ui) {
            self.handle_phase5_action(p5_act);
        }
        if let Some(p5_act) = render_signature_vault_modal(&ctx, pal, &mut self.phase5_ui) {
            self.handle_phase5_action(p5_act);
        }
        if let Some(p7_act) =
            render_phase7_modal(&ctx, pal, &mut self.phase7_ui, self.document.is_some())
        {
            self.handle_phase7_action(p7_act);
        }
        let page_count = self.document.as_ref().map(|d| d.page_count()).unwrap_or(0);
        if let Some(p8_act) = render_phase8_modal(
            &ctx,
            pal,
            &mut self.phase8_ui,
            self.document.is_some(),
            self.current_page,
            page_count,
        ) {
            self.handle_phase8_action(p8_act);
        }
        if let Some(p9_act) = render_phase9_modal(
            &ctx,
            pal,
            &mut self.phase9_ui,
            self.document.is_some(),
            self.current_page,
        ) {
            self.handle_phase9_action(p9_act);
        }
        if let Some(p10_act) = render_phase10_modal(
            &ctx,
            pal,
            &mut self.phase10_ui,
            self.document.is_some(),
        ) {
            self.handle_phase10_action(p10_act, &ctx);
        }
        self.handle_frameless_resize_edges(&ctx);
    }
}

fn matrix_for_rect_change(
    old_rect: PdfRectPt,
    new_rect: PdfRectPt,
    old_matrix: AffineMatrix,
) -> AffineMatrix {
    let old_w = old_rect.width().max(1e-3);
    let old_h = old_rect.height().max(1e-3);
    let sx = new_rect.width().max(1.0) / old_w;
    let sy = new_rect.height().max(1.0) / old_h;
    old_matrix
        .translated(-old_rect.left, -old_rect.bottom)
        .then(AffineMatrix::new(sx, 0.0, 0.0, sy, 0.0, 0.0))
        .translated(new_rect.left, new_rect.bottom)
}

fn handle_positions(sr: ScreenRect) -> [(HandleKind, Pos2); 8] {
    let cx = (sr.min_x + sr.max_x) * 0.5;
    let cy = (sr.min_y + sr.max_y) * 0.5;
    [
        (HandleKind::TopLeft, Pos2::new(sr.min_x, sr.min_y)),
        (HandleKind::TopCenter, Pos2::new(cx, sr.min_y)),
        (HandleKind::TopRight, Pos2::new(sr.max_x, sr.min_y)),
        (HandleKind::MiddleRight, Pos2::new(sr.max_x, cy)),
        (HandleKind::BottomRight, Pos2::new(sr.max_x, sr.max_y)),
        (HandleKind::BottomCenter, Pos2::new(cx, sr.max_y)),
        (HandleKind::BottomLeft, Pos2::new(sr.min_x, sr.max_y)),
        (HandleKind::MiddleLeft, Pos2::new(sr.min_x, cy)),
    ]
}

fn hit_test_handles(sr: ScreenRect, pos: Pos2) -> Option<HandleKind> {
    let hit_r = HANDLE_RADIUS + 4.0;
    for (kind, hp) in handle_positions(sr) {
        if pos.distance(hp) <= hit_r {
            return Some(kind);
        }
    }
    let rot_pos = Pos2::new((sr.min_x + sr.max_x) * 0.5, sr.min_y - ROTATE_HANDLE_OFFSET);
    if pos.distance(rot_pos) <= hit_r + 1.0 {
        return Some(HandleKind::Rotate);
    }
    None
}

fn build_text_blocks_from_objects(objects: &[PageObjectSummary]) -> Vec<TextBlock> {
    let runs: Vec<TextRun> = objects
        .iter()
        .filter_map(|o| {
            let info = o.text_info.as_ref()?.clone();
            Some(TextRun {
                object_index: o.index,
                bounds_pt: o.bounds_pt,
                baseline_pt: info.baseline_origin_pt,
                rotation_deg: o.matrix.rotation_degrees(),
                info,
            })
        })
        .collect();
    let path_bounds: Vec<PdfRectPt> = objects
        .iter()
        .filter(|o| o.kind == PageObjectKind::Path)
        .map(|o| o.bounds_pt)
        .collect();
    cluster_text_runs_with_paths(&runs, &path_bounds)
}

fn hit_test_selectable_object(
    objs: &[PageObjectSummary],
    point: Point2D,
    tol_pt: f32,
    page_area: f32,
    allow_full_page_form: bool,
) -> Option<usize> {
    // Pass 1: prefer foreground Text & Image objects so clicking near borders/crop marks
    // never accidentally drags a full-page Form XObject (e.g. `/Fm0`).
    let fg: Vec<(usize, PdfRectPt)> = objs
        .iter()
        .enumerate()
        .filter(|(_, o)| matches!(o.kind, PageObjectKind::Text | PageObjectKind::Image))
        .map(|(i, o)| (i, o.bounds_pt))
        .collect();
    let fg_rects: Vec<PdfRectPt> = fg.iter().map(|(_, r)| *r).collect();
    if let Some(local) = hit_test_topmost(&fg_rects, point, tol_pt) {
        return Some(fg[local].0);
    }

    // Pass 2: smaller Path / Form / Shading objects; skip full-page overlays unless Alt is held.
    let bg: Vec<(usize, PdfRectPt)> = objs
        .iter()
        .enumerate()
        .filter(|(_, o)| {
            if matches!(o.kind, PageObjectKind::Text | PageObjectKind::Image) {
                return false;
            }
            if !allow_full_page_form && o.kind == PageObjectKind::XObjectForm {
                let area = o.bounds_pt.width() * o.bounds_pt.height();
                if area >= page_area * 0.70 {
                    return false;
                }
            }
            true
        })
        .map(|(i, o)| (i, o.bounds_pt))
        .collect();
    let bg_rects: Vec<PdfRectPt> = bg.iter().map(|(_, r)| *r).collect();
    hit_test_topmost(&bg_rects, point, tol_pt).map(|local| bg[local].0)
}

fn load_embedded_texture(
    ctx: &egui::Context,
    name: &str,
    png_bytes: &[u8],
) -> Option<TextureHandle> {
    let img = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png).ok()?;
    let rgba = img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    let color_image = ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
    Some(ctx.load_texture(name, color_image, TextureOptions::LINEAR))
}
