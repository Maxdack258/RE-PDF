//! Dedicated background PDFium document, inspection, mutation, save, and raster worker.
//!
//! All PDFium calls live exclusively on this single worker thread, keeping the
//! UI completely non-blocking and respecting PDFium's single-threaded usage model.
//!
//! **Live-page strategy:** Mutated pages are cached in `live_pages` with
//! `PdfPageContentRegenerationStrategy::Manual`. PDFium's `FPDFPage_GenerateContent`
//! is deferred strictly until save time and run only on pages actually modified,
//! avoiding upstream PDFium stream-splicing/CMYK corruption bugs during editing
//! and guaranteeing pixel-exact Undo/Redo.

use crate::accessibility::{AccessibilityReport, apply_accessibility_fixes, inspect_accessibility};
use crate::annotations::{NewAnnotation, add_annotation_to_bytes};
use crate::attachments::{
    AttachmentInfo, add_attachment, delete_attachment, extract_attachment, list_attachments,
};
use crate::audit::{
    OptimizeOptions, PdfACheckItem, SpaceAuditReport, audit_pdf_space, optimize_pdf_advanced,
    validate_pdfa_2b,
};
use crate::batch_redact::{
    RedactPatternKind, RedactionVerificationReport, find_sensitive_terms, verify_terms_absent,
};
use crate::compare::{CompareReport, compare_pdf_text, compute_visual_diff_percent};
use crate::convert::{
    create_pdf_from_images, create_pdf_from_text, export_docx, export_html, export_plain_text,
    export_rgba_image, export_rtf,
};
use crate::coords::{AffineMatrix, PdfRectPt, Point2D};
use crate::digisig::{DigitalSignatureInfo, inspect_digital_signatures};
use crate::document::{
    DocumentSummary, ImageCrop, PageMetrics, PageObjectKind, PageObjectSummary, RenderKind,
};
use crate::error::CoreError;
use crate::fonts::{
    ResolvedFont, Std14Fallback, SystemFontCatalog, check_font_bytes_glyph_coverage,
    parse_subset_font_name_with_family,
};
use crate::form_author::{
    AuthoredFieldMeta, NewFormFieldSpec, add_form_field, clear_form_values, delete_form_field,
    inspect_authored_field_meta, recalculate_form_fields, update_form_field,
};
use crate::forms::{
    FormFieldInfo, FormFieldUpdate, apply_form_values, flatten_acroforms, inspect_form_fields,
};
use crate::layers::{LayerInfo, inspect_layers, set_layer_visibility};
use crate::links::{LinkInfo, LinkTarget, add_link, delete_link, list_links};
use crate::metadata::{MetadataDocument, MetadataMutation, read_metadata_from_bytes};
use crate::navigation::{
    BookmarkNode, SearchHit, extract_bookmarks, make_search_snippet, resolve_page_labels,
};
use crate::ocr::{OcrWordResult, embed_invisible_ocr_layer, run_windows_ocr_rgba};
use crate::ocr_enhance::{OcrPreprocessOptions, OcrVerifyWord, preprocess_rgba_for_ocr};
use crate::pages::{PageOperation, apply_page_operation, extract_pages};
use crate::pdfium_loader::{PdfiumSearchConfig, load_pdfium};
use crate::polish::{
    BatesOptions, HeaderFooterOptions, WatermarkOptions, apply_background_color,
    apply_bates_numbering, apply_headers_footers, apply_watermark,
};
use crate::printing::{PrintSettings, build_print_ready_pdf, open_windows_print_dialog};
use crate::redaction::{RedactionMark, RedactionSummary, apply_redactions};
use crate::save::{Stage2SaveOptions, commit_stage2_atomic};
use crate::security::{
    SecuritySettings, SecuritySummary, apply_security_settings, inspect_security, remove_security,
};
use crate::stream_patch::{
    OriginalObjMeta, PagePatchOp, PageStreamPatch, PatchedTextPayload, apply_stream_patches,
    check_page_font_missing_chars,
};
use crate::text::{TextObjectInfo, TextStyle, compute_aligned_line_x, estimate_text_width_pt};
use crate::xfdf::{CommentSummary, add_stamp_annotation, export_xfdf, import_xfdf, list_comments};
use image::{DynamicImage, RgbaImage};
use pdfium_render::prelude::{
    PdfBitmapFormat, PdfColor, PdfDocument, PdfDocumentMetadataTagType, PdfDocumentVersion,
    PdfFontBuiltin, PdfFontToken, PdfFontWeight, PdfMatrix, PdfPage,
    PdfPageContentRegenerationStrategy, PdfPageImageObject, PdfPageObject, PdfPageObjectCommon,
    PdfPageObjectType, PdfPageObjectsCommon, PdfPageRenderRotation, PdfPageTextObject, PdfPoints,
    PdfRenderConfig, PdfSearchDirection, PdfSearchOptions, Pdfium, PdfiumError,
    PdfiumInternalError,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};

/// Commands sent from the UI thread to the background PDFium worker.
#[derive(Debug)]
pub enum WorkerCommand {
    OpenFile {
        generation: u64,
        path: PathBuf,
        password: Option<String>,
    },
    OpenBytes {
        generation: u64,
        name: String,
        bytes: Vec<u8>,
        password: Option<String>,
    },
    UnlockPending {
        generation: u64,
        password: String,
    },
    CancelPending {
        generation: u64,
    },
    CloseDocument {
        generation: u64,
    },
    RenderPage {
        generation: u64,
        page_index: usize,
        width_px: u32,
        height_px: u32,
        kind: RenderKind,
        render_id: u64,
    },
    InspectPageObjects {
        generation: u64,
        page_index: usize,
    },
    ApplyObjectTransform {
        generation: u64,
        page_index: usize,
        object_index: usize,
        matrix: AffineMatrix,
    },
    ApplyMultipleTransforms {
        generation: u64,
        page_index: usize,
        items: Vec<(usize, AffineMatrix)>,
    },
    SetObjectOpacity {
        generation: u64,
        page_index: usize,
        object_index: usize,
        opacity: f32,
    },
    ReorderObject {
        generation: u64,
        page_index: usize,
        from_index: usize,
        to_index: usize,
    },
    DeleteObject {
        generation: u64,
        page_index: usize,
        object_index: usize,
        graveyard_id: u64,
    },
    RestoreObject {
        generation: u64,
        page_index: usize,
        target_index: usize,
        graveyard_id: u64,
    },
    InsertImage {
        generation: u64,
        page_index: usize,
        image_bytes: Arc<[u8]>,
        name: String,
        target_rect_pt: PdfRectPt,
        graveyard_id: u64,
    },
    ReplaceImage {
        generation: u64,
        page_index: usize,
        object_index: usize,
        image_bytes: Arc<[u8]>,
        name: String,
        old_graveyard_id: Option<u64>,
    },
    RestoreReplacedImage {
        generation: u64,
        page_index: usize,
        object_index: usize,
        graveyard_id: u64,
    },
    AdjustImage {
        generation: u64,
        page_index: usize,
        object_index: usize,
        crop: ImageCrop,
        opacity: f32,
        matrix_override: Option<AffineMatrix>,
    },
    DuplicateObject {
        generation: u64,
        page_index: usize,
        object_index: usize,
        offset_pt: (f32, f32),
        graveyard_id: u64,
    },
    SaveDocument {
        generation: u64,
        target_path: PathBuf,
        is_save_as: bool,
        optimize: bool,
    },
    LoadMetadata {
        generation: u64,
    },
    ApplyMetadata {
        generation: u64,
        label: String,
        mutation: MetadataMutation,
    },
    RestoreMetadataState {
        generation: u64,
        mutation: Option<MetadataMutation>,
    },
    ApplyPageOp {
        generation: u64,
        label: String,
        op: PageOperation,
    },
    RestoreDocumentBytes {
        generation: u64,
        bytes: Arc<[u8]>,
    },
    ExtractPagesToFile {
        generation: u64,
        page_indices: Vec<usize>,
        target_path: PathBuf,
    },
    ListSystemFonts,
    CommitTextBlock {
        generation: u64,
        label: String,
        page_index: usize,
        member_indices: Vec<usize>,
        new_text: String,
        style: TextStyle,
        block_bounds_pt: PdfRectPt,
        baseline_origin_pt: Point2D,
        line_height_pt: f32,
        rotation_deg: f32,
        original_was_subset: bool,
        preserve_original_font: bool,
        graveyard_id: u64,
    },
    AddTextBlock {
        generation: u64,
        page_index: usize,
        text: String,
        style: TextStyle,
        origin_pt: Point2D,
        graveyard_id: u64,
    },
    SwapTextGroup {
        generation: u64,
        page_index: usize,
        graveyard_id: u64,
        to_new: bool,
    },
    InspectFormFields {
        generation: u64,
    },
    ApplyFormValues {
        generation: u64,
        updates: Vec<FormFieldUpdate>,
    },
    FlattenForms {
        generation: u64,
    },
    AddAnnotation {
        generation: u64,
        label: String,
        annotation: NewAnnotation,
    },
    ApplyRedactions {
        generation: u64,
        marks: Vec<RedactionMark>,
    },
    RunOcr {
        generation: u64,
        page_indices: Vec<usize>,
    },
    LoadNavigation {
        generation: u64,
    },
    SearchDocument {
        generation: u64,
        query: String,
        case_sensitive: bool,
    },
    ExtractPageText {
        generation: u64,
        page_index: usize,
    },
    SnapshotBytes {
        generation: u64,
        request_id: u64,
    },
    InspectPhase7 {
        generation: u64,
    },
    ToggleLayer {
        generation: u64,
        layer_id: (u32, u16),
        visible: bool,
    },
    AddAttachment {
        generation: u64,
        name: String,
        data: Vec<u8>,
        description: Option<String>,
    },
    DeleteAttachment {
        generation: u64,
        name: String,
    },
    ExtractAttachment {
        generation: u64,
        name: String,
        target_path: PathBuf,
    },
    ApplySecurity {
        generation: u64,
        settings: SecuritySettings,
    },
    RemoveSecurity {
        generation: u64,
        password: String,
    },
    ScanAndRedactPatterns {
        generation: u64,
        patterns: Vec<RedactPatternKind>,
        custom_words: Vec<String>,
        fill_rgb: [u8; 3],
    },
    InspectPhase8 {
        generation: u64,
    },
    ApplyWatermark {
        generation: u64,
        opts: WatermarkOptions,
    },
    ApplyBackground {
        generation: u64,
        rgb: [u8; 3],
        page_range: String,
    },
    ApplyHeadersFooters {
        generation: u64,
        opts: HeaderFooterOptions,
    },
    ApplyBates {
        generation: u64,
        opts: BatesOptions,
    },
    AddLink {
        generation: u64,
        page_index: usize,
        rect_pt: PdfRectPt,
        target: LinkTarget,
    },
    DeleteLink {
        generation: u64,
        annot_id: (u32, u16),
    },
    AddStamp {
        generation: u64,
        page_index: usize,
        rect_pt: PdfRectPt,
        label: String,
        color_rgb: [u8; 3],
        include_date: bool,
    },
    ExportXfdf {
        generation: u64,
        target_path: PathBuf,
    },
    ImportXfdf {
        generation: u64,
        xml: String,
    },
    CompareWithFile {
        generation: u64,
        other_path: PathBuf,
    },
    PrintDocument {
        generation: u64,
        settings: PrintSettings,
        export_only_path: Option<PathBuf>,
    },
    InspectPhase9 {
        generation: u64,
    },
    AddFormField {
        generation: u64,
        spec: NewFormFieldSpec,
    },
    UpdateFormField {
        generation: u64,
        name: String,
        new_rect_pt: Option<PdfRectPt>,
        tooltip: Option<String>,
        calc_formula: Option<String>,
        options: Option<Vec<String>>,
        read_only: Option<bool>,
    },
    DeleteFormField {
        generation: u64,
        name: String,
    },
    ClearFormFields {
        generation: u64,
    },
    RecalculateFormFields {
        generation: u64,
    },
    RunOcrPreview {
        generation: u64,
        page_indices: Vec<usize>,
        preprocess: OcrPreprocessOptions,
    },
    CommitVerifiedOcr {
        generation: u64,
        words: Vec<OcrVerifyWord>,
    },
    CreatePdfFromImages {
        generation: u64,
        paths: Vec<PathBuf>,
        name: String,
    },
    CreatePdfFromText {
        generation: u64,
        title: String,
        text: String,
    },
    ExportDocumentAs {
        generation: u64,
        format: String,
        target_path: PathBuf,
        page_index: usize,
    },
    RunSpaceAudit {
        generation: u64,
    },
    ApplyAdvancedOptimize {
        generation: u64,
        opts: OptimizeOptions,
    },
    InspectAccessibility {
        generation: u64,
    },
    ApplyAccessibilityFixes {
        generation: u64,
        title: Option<String>,
        language: Option<String>,
        mark_tagged: bool,
        set_tab_order: bool,
        figure_alt: Option<String>,
    },
    Shutdown,
}

/// Events emitted by the background PDFium worker back to the UI thread.
#[derive(Debug)]
pub enum WorkerEvent {
    PdfiumStatus {
        ready: bool,
        error: Option<String>,
    },
    DocumentOpened {
        generation: u64,
        summary: DocumentSummary,
    },
    PasswordRequired {
        generation: u64,
        name: String,
        wrong_password: bool,
    },
    DocumentOpenFailed {
        generation: u64,
        name: String,
        message: String,
    },
    PageRendered {
        generation: u64,
        page_index: usize,
        width_px: u32,
        height_px: u32,
        kind: RenderKind,
        render_id: u64,
        rgba: Vec<u8>,
    },
    PageRenderFailed {
        generation: u64,
        page_index: usize,
        kind: RenderKind,
        message: String,
    },
    PageObjectsInspected {
        generation: u64,
        page_index: usize,
        crop_box: PdfRectPt,
        rotation_degrees: u16,
        objects: Vec<PageObjectSummary>,
    },
    PageMutated {
        generation: u64,
        page_index: usize,
        crop_box: PdfRectPt,
        rotation_degrees: u16,
        objects: Vec<PageObjectSummary>,
        select_object: Option<usize>,
    },
    ImageInserted {
        generation: u64,
        page_index: usize,
        object_index: usize,
        graveyard_id: u64,
        name: String,
    },
    ImageReplaced {
        generation: u64,
        page_index: usize,
        object_index: usize,
        old_graveyard_id: u64,
        new_bytes: Arc<[u8]>,
        new_name: String,
    },
    ObjectDuplicated {
        generation: u64,
        page_index: usize,
        new_object_index: usize,
        graveyard_id: u64,
    },
    DocumentSaved {
        generation: u64,
        path: PathBuf,
        display_name: String,
        reloaded_after_overwrite: bool,
    },
    MetadataLoaded {
        generation: u64,
        revision: u64,
        metadata: Box<MetadataDocument>,
    },
    MetadataApplied {
        generation: u64,
        revision: u64,
        label: String,
        metadata: Box<MetadataDocument>,
        old_mutation: Option<MetadataMutation>,
        new_mutation: MetadataMutation,
        record_history: bool,
    },
    DocumentStructureUpdated {
        generation: u64,
        summary: DocumentSummary,
        before_bytes: Arc<[u8]>,
        after_bytes: Arc<[u8]>,
        label: String,
        record_history: bool,
    },
    PagesExtracted {
        generation: u64,
        path: PathBuf,
        page_count: usize,
    },
    SystemFontsListed {
        families: Vec<String>,
    },
    TextBlockCommitted {
        generation: u64,
        label: String,
        page_index: usize,
        graveyard_id: u64,
        is_new_box: bool,
        fallback_reason: Option<String>,
        record_history: bool,
    },
    FormFieldsInspected {
        generation: u64,
        fields: Vec<FormFieldInfo>,
    },
    RedactionsApplied {
        generation: u64,
        summary: RedactionSummary,
    },
    OcrCompleted {
        generation: u64,
        pages_processed: usize,
        words_found: usize,
    },
    NavigationLoaded {
        generation: u64,
        bookmarks: Vec<BookmarkNode>,
        page_labels: Vec<String>,
    },
    SearchResults {
        generation: u64,
        query: String,
        hits: Vec<SearchHit>,
    },
    PageTextExtracted {
        generation: u64,
        page_index: usize,
        text: String,
    },
    BytesSnapshotted {
        generation: u64,
        request_id: u64,
        bytes: Arc<[u8]>,
    },
    Phase7Inspected {
        generation: u64,
        security: SecuritySummary,
        layers: Vec<LayerInfo>,
        attachments: Vec<AttachmentInfo>,
        signatures: Vec<DigitalSignatureInfo>,
    },
    AttachmentExtracted {
        generation: u64,
        name: String,
        path: PathBuf,
    },
    BatchRedactionCompleted {
        generation: u64,
        summary: RedactionSummary,
        report: RedactionVerificationReport,
    },
    Phase8Inspected {
        generation: u64,
        links: Vec<LinkInfo>,
        comments: Vec<CommentSummary>,
    },
    ComparisonCompleted {
        generation: u64,
        report: CompareReport,
    },
    XfdfExported {
        generation: u64,
        path: PathBuf,
    },
    XfdfImported {
        generation: u64,
        count: usize,
    },
    PrintReadySaved {
        generation: u64,
        path: PathBuf,
        sent_to_printer: bool,
    },
    Phase9FormsInspected {
        generation: u64,
        fields: Vec<FormFieldInfo>,
        meta: Vec<AuthoredFieldMeta>,
    },
    OcrPreviewReady {
        generation: u64,
        words: Vec<OcrVerifyWord>,
        detected_skews: Vec<(usize, f32)>,
    },
    ExportCompleted {
        generation: u64,
        path: PathBuf,
        format: String,
    },
    SpaceAuditReady {
        generation: u64,
        audit: SpaceAuditReport,
        pdfa_checks: Vec<PdfACheckItem>,
    },
    AdvancedOptimizeCompleted {
        generation: u64,
        before_bytes: u64,
        after_bytes: u64,
    },
    AccessibilityInspected {
        generation: u64,
        report: AccessibilityReport,
    },
    OperationFailed {
        generation: u64,
        message: String,
    },
}

/// Handle owning the background PDFium worker thread and communication channels.
pub struct DocumentWorker {
    cmd_tx: Sender<WorkerCommand>,
    evt_rx: Receiver<WorkerEvent>,
    join_handle: Option<JoinHandle<()>>,
}

impl DocumentWorker {
    pub fn spawn(
        config: PdfiumSearchConfig,
        on_event: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, CoreError> {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (evt_tx, evt_rx) = mpsc::channel();

        let join_handle = thread::Builder::new()
            .name("repdf-pdfium-worker".to_string())
            .spawn(move || {
                worker_entry(cmd_rx, evt_tx, on_event, config);
            })
            .map_err(|source| CoreError::Io {
                path: PathBuf::from("repdf-pdfium-worker"),
                source,
            })?;

        Ok(Self {
            cmd_tx,
            evt_rx,
            join_handle: Some(join_handle),
        })
    }

    pub fn send(&self, cmd: WorkerCommand) -> Result<(), CoreError> {
        self.cmd_tx
            .send(cmd)
            .map_err(|_| CoreError::WorkerDisconnected)
    }

    pub fn poll_events(&self) -> Vec<WorkerEvent> {
        let mut events = Vec::new();
        while let Ok(evt) = self.evt_rx.try_recv() {
            events.push(evt);
        }
        events
    }
}

impl Drop for DocumentWorker {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(WorkerCommand::Shutdown);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Clone)]
struct ImageSourceState {
    original: Arc<RgbaImage>,
    crop: ImageCrop,
    opacity: f32,
}

struct DetachedImageSnapshot {
    source: ImageSourceState,
    matrix: AffineMatrix,
}

#[derive(Clone)]
enum TrackedObjectMeta {
    Original(OriginalObjMeta),
    Added {
        is_image: bool,
        replaced_orig_uids: Vec<u64>,
        text_payload: Option<PatchedTextPayload>,
    },
}

enum DetachedEntry<'a> {
    Object {
        object: PdfPageObject<'a>,
        image_source: Option<ImageSourceState>,
        uid: Option<u64>,
    },
    ReplacedImage(DetachedImageSnapshot),
    /// Lossless bidirectional swap storing detached original/replacement text runs.
    TextGroup {
        /// Detached inactive objects paired with their exact z-order indices.
        inactive: Vec<(usize, PdfPageObject<'a>)>,
        /// Stable `uid`s matching `inactive` element-for-element for lossless stream patching.
        inactive_uids: Vec<u64>,
        /// Currently attached live z-order indices on `page_index`.
        active_indices: Vec<usize>,
        /// True when the edited/new text objects are currently attached to the page.
        active_is_new: bool,
    },
}

enum PendingSource {
    File {
        generation: u64,
        path: PathBuf,
    },
    Bytes {
        generation: u64,
        name: String,
        bytes: Vec<u8>,
    },
}

impl PendingSource {
    fn generation(&self) -> u64 {
        match self {
            Self::File { generation, .. } | Self::Bytes { generation, .. } => *generation,
        }
    }
}

enum BytesProbe {
    Ok,
    PasswordRequired,
    Error(String),
}

struct RenderTask {
    generation: u64,
    page_index: usize,
    width_px: u32,
    height_px: u32,
    kind: RenderKind,
    render_id: u64,
}

struct SessionState<'a> {
    pdfium: &'a Pdfium,
    tx: &'a Sender<WorkerEvent>,
    on_event: &'a Arc<dyn Fn() + Send + Sync>,
    active_doc: Option<(u64, PdfDocument<'a>)>,
    /// Live edited pages kept open with `Manual` regeneration to prevent PDFium's
    /// `FPDFPage_GenerateContent` from corrupting CMYK/marked-content streams mid-edit.
    live_pages: HashMap<usize, PdfPage<'a>>,
    dirty_pages: HashSet<usize>,
    active_path: Option<PathBuf>,
    active_password: Option<String>,
    /// Optional raw bytes retained when opening from memory or after lossless `lopdf`
    /// page-tree operations so untouched CMYK streams never pass through PDFium save.
    source_bytes: Option<Vec<u8>>,
    pending_metadata: Option<MetadataMutation>,
    original_metadata: Option<MetadataDocument>,
    metadata_revision: u64,
    pending_locked: Option<PendingSource>,
    render_queue: VecDeque<RenderTask>,
    graveyard: HashMap<u64, DetachedEntry<'a>>,
    image_sources: HashMap<(usize, usize), ImageSourceState>,
    object_opacities: HashMap<(usize, usize), f32>,
    /// Stable object UIDs mapped by `(page_index, live_obj_index)` for lossless `lopdf` patching.
    live_obj_uids: HashMap<(usize, usize), u64>,
    /// Origin metadata keyed by stable object UID (original snapshot or added payload).
    obj_meta: HashMap<u64, TrackedObjectMeta>,
    /// Original UIDs tracked for each page once loaded into `live_pages`.
    page_orig_uids: HashMap<usize, Vec<u64>>,
    next_obj_uid: u64,
    font_catalog: Option<SystemFontCatalog>,
    /// Loaded `PdfFontToken` cache keyed by `(family_lower, bold, italic, needs_cid)` so editing
    /// multiple blocks reuses one embedded font program per document and encoding mode.
    loaded_font_tokens: HashMap<(String, bool, bool, bool), PdfFontToken>,
    latest_generation: u64,
}

impl<'a> SessionState<'a> {
    fn new(
        pdfium: &'a Pdfium,
        tx: &'a Sender<WorkerEvent>,
        on_event: &'a Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            pdfium,
            tx,
            on_event,
            active_doc: None,
            live_pages: HashMap::new(),
            dirty_pages: HashSet::new(),
            active_path: None,
            active_password: None,
            source_bytes: None,
            pending_metadata: None,
            original_metadata: None,
            metadata_revision: 0,
            pending_locked: None,
            render_queue: VecDeque::new(),
            graveyard: HashMap::new(),
            image_sources: HashMap::new(),
            object_opacities: HashMap::new(),
            live_obj_uids: HashMap::new(),
            obj_meta: HashMap::new(),
            page_orig_uids: HashMap::new(),
            next_obj_uid: 1,
            font_catalog: None,
            loaded_font_tokens: HashMap::new(),
            latest_generation: 0,
        }
    }

    fn emit(&self, event: WorkerEvent) {
        emit(self.tx, self.on_event, event);
    }

    fn clear_document_state(&mut self) {
        // Drop detached objects and live pages strictly before dropping PdfDocument.
        self.graveyard.clear();
        self.live_pages.clear();
        self.dirty_pages.clear();
        self.image_sources.clear();
        self.object_opacities.clear();
        self.live_obj_uids.clear();
        self.obj_meta.clear();
        self.page_orig_uids.clear();
        self.loaded_font_tokens.clear();
        self.render_queue.clear();
        self.active_doc = None;
        self.active_path = None;
        self.active_password = None;
        self.source_bytes = None;
        self.pending_metadata = None;
        self.original_metadata = None;
        self.metadata_revision = 0;
    }

    fn clear_page_edit_caches(&mut self) {
        self.graveyard.clear();
        self.live_pages.clear();
        self.dirty_pages.clear();
        self.image_sources.clear();
        self.object_opacities.clear();
        self.live_obj_uids.clear();
        self.obj_meta.clear();
        self.page_orig_uids.clear();
        self.loaded_font_tokens.clear();
        self.render_queue.clear();
    }

    fn ensure_font_catalog(&mut self) -> &mut SystemFontCatalog {
        self.font_catalog
            .get_or_insert_with(SystemFontCatalog::discover_system_fonts)
    }

    fn resolve_pdfium_font_token(
        &mut self,
        generation: u64,
        style: &TextStyle,
        text: &str,
        original_was_subset: bool,
    ) -> Result<(PdfFontToken, Option<String>), String> {
        let resolved = self.ensure_font_catalog().resolve_font_for_text(
            &style.font_family,
            style.bold,
            style.italic,
            text,
            original_was_subset,
        );
        let reason = resolved.fallback_reason().map(ToOwned::to_owned);
        let needs_cid = text.chars().any(|c| (c as u32) > 255);
        let cache_key = match &resolved {
            ResolvedFont::SystemTrueType { family, .. } => {
                (family.to_ascii_lowercase(), style.bold, style.italic, needs_cid)
            }
            ResolvedFont::BuiltInStd14 { variant, .. } => (
                format!("std14:{}", variant.display_name()),
                style.bold,
                style.italic,
                false,
            ),
        };
        if let Some(&token) = self.loaded_font_tokens.get(&cache_key) {
            return Ok((token, reason));
        }

        let Some((doc_gen, doc)) = self.active_doc.as_mut() else {
            return Err("No document open".to_string());
        };
        if *doc_gen != generation {
            return Err("Stale document generation".to_string());
        }

        let token = match resolved {
            ResolvedFont::SystemTrueType { bytes, .. } => {
                // Use CID TrueType mode for consistent space advance widths and Unicode
                // coverage in PDFium's live renderer (`is_cid = false` drops spaces on Segoe UI).
                let _ = needs_cid;
                doc.fonts_mut()
                    .load_true_type_from_bytes(&bytes, true)
                    .or_else(|_| doc.fonts_mut().load_true_type_from_bytes(&bytes, false))
                    .map_err(|e| format!("Failed to load system font: {e}"))?
            }
            ResolvedFont::BuiltInStd14 { variant, .. } => {
                doc.fonts_mut().new_built_in(map_std14_builtin(variant))
            }
        };

        self.loaded_font_tokens.insert(cache_key, token);
        Ok((token, reason))
    }

    fn alloc_obj_uid(&mut self) -> u64 {
        let id = self.next_obj_uid;
        self.next_obj_uid = self.next_obj_uid.wrapping_add(1).max(1);
        id
    }

    fn snapshot_original_page_objects(&mut self, page_index: usize) {
        if self.page_orig_uids.contains_key(&page_index) {
            return;
        }
        let Some(page) = self.live_pages.get(&page_index) else {
            return;
        };
        let (_, _, summaries) = self.inspect_page_snapshot(page, page_index);
        let mut orig_uids = Vec::with_capacity(summaries.len());
        for s in summaries {
            let uid = self.alloc_obj_uid();
            let ti = s.text_info.as_ref();
            let meta = OriginalObjMeta {
                orig_index: s.index,
                kind: s.kind,
                matrix: s.matrix,
                bounds_pt: s.bounds_pt,
                text: ti.map(|t| t.text.clone()),
                raw_font_name: ti.map(|t| t.raw_font_name.clone()),
                font_size_pt: ti.map(|t| t.font_size_pt).unwrap_or(12.0),
                color_rgba: ti.map(|t| t.color_rgba).unwrap_or([0, 0, 0, 255]),
                bold: ti.is_some_and(|t| t.bold),
                italic: ti.is_some_and(|t| t.italic),
                baseline_pt: ti
                    .map(|t| t.baseline_origin_pt)
                    .unwrap_or_else(|| Point2D::new(s.matrix.e, s.matrix.f)),
                opacity: s.opacity,
            };
            self.obj_meta.insert(uid, TrackedObjectMeta::Original(meta));
            self.live_obj_uids.insert((page_index, s.index), uid);
            orig_uids.push(uid);
        }
        self.page_orig_uids.insert(page_index, orig_uids);
    }

    fn matrices_close(a: AffineMatrix, b: AffineMatrix) -> bool {
        (a.a - b.a).abs() < 0.05
            && (a.b - b.b).abs() < 0.05
            && (a.c - b.c).abs() < 0.05
            && (a.d - b.d).abs() < 0.05
            && (a.e - b.e).abs() < 0.1
            && (a.f - b.f).abs() < 0.1
    }

    fn colors_close(a: [u8; 4], b: [u8; 4]) -> bool {
        a[0].abs_diff(b[0]) <= 3
            && a[1].abs_diff(b[1]) <= 3
            && a[2].abs_diff(b[2]) <= 3
            && a[3].abs_diff(b[3]) <= 3
    }

    fn extract_live_image_rgba(
        &self,
        page_index: usize,
        object_index: usize,
    ) -> Option<(Arc<RgbaImage>, f32)> {
        if let Some(src) = self.image_sources.get(&(page_index, object_index)) {
            let processed = build_cropped_opacity_image(&src.original, src.crop, 1.0);
            return Some((Arc::new(processed.to_rgba8()), src.opacity));
        }
        let (_, doc) = self.active_doc.as_ref()?;
        let page = self.live_pages.get(&page_index)?;
        let obj = page.objects().get(object_index).ok()?;
        let img = obj.as_image_object()?;
        let (w, h) = match (img.width(), img.height()) {
            (Ok(w), Ok(h)) if w > 0 && h > 0 => (w.min(4096), h.min(4096)),
            _ => (256, 256),
        };
        let dyn_img = img.get_processed_image_with_size(doc, w, h).ok()?;
        let opacity = self
            .object_opacities
            .get(&(page_index, object_index))
            .copied()
            .unwrap_or(1.0);
        Some((Arc::new(dyn_img.to_rgba8()), opacity))
    }

    /// Builds surgical `lopdf` patches for all dirty pages. Returns `None` if any
    /// dirty page contains edits to unsupported object kinds (e.g. raw vector paths).
    fn build_stream_patches(&self) -> Option<Vec<PageStreamPatch>> {
        let mut dirty_list: Vec<usize> = self.dirty_pages.iter().copied().collect();
        dirty_list.sort_unstable();
        let mut patches = Vec::with_capacity(dirty_list.len());

        for page_index in dirty_list {
            let orig_uids = self.page_orig_uids.get(&page_index)?;
            let page = self.live_pages.get(&page_index)?;
            let live_len = page.objects().len();

            // Map uid -> live index for quick lookup.
            let mut uid_to_live: HashMap<u64, usize> = HashMap::with_capacity(live_len);
            for i in 0..live_len {
                if let Some(&uid) = self.live_obj_uids.get(&(page_index, i)) {
                    uid_to_live.insert(uid, i);
                } else {
                    return None;
                }
            }

            let mut ops: Vec<PagePatchOp> = Vec::new();
            let mut claimed_orig_uids: HashSet<u64> = HashSet::new();

            // First emit edits / overlays for active `Added` objects in current z-order.
            for live_idx in 0..live_len {
                let uid = *self.live_obj_uids.get(&(page_index, live_idx))?;
                let Some(TrackedObjectMeta::Added {
                    is_image,
                    replaced_orig_uids,
                    text_payload,
                }) = self.obj_meta.get(&uid)
                else {
                    continue;
                };
                let obj = page.objects().get(live_idx).ok()?;
                let cur_matrix = obj
                    .matrix()
                    .map(|m| AffineMatrix::new(m.a(), m.b(), m.c(), m.d(), m.e(), m.f()))
                    .unwrap_or(AffineMatrix::IDENTITY);
                let cur_opacity = self
                    .object_opacities
                    .get(&(page_index, live_idx))
                    .copied()
                    .unwrap_or(1.0);

                if *is_image {
                    let (rgba, img_op) = self.extract_live_image_rgba(page_index, live_idx)?;
                    ops.push(PagePatchOp::AppendImage {
                        matrix: cur_matrix,
                        rgba,
                        opacity: img_op.min(cur_opacity),
                    });
                } else if let Some(payload) = text_payload {
                    let cur_baseline = if Self::matrices_close(cur_matrix, payload.orig_matrix_at_commit)
                    {
                        payload.baseline_pt
                    } else {
                        Point2D::new(cur_matrix.e, cur_matrix.f)
                    };
                    if replaced_orig_uids.is_empty() {
                        ops.push(PagePatchOp::AppendText {
                            text: payload.text.clone(),
                            style: payload.style.clone(),
                            matrix: cur_matrix,
                            baseline_pt: cur_baseline,
                            bounds_pt: payload.bounds_pt,
                            line_height_pt: payload.line_height_pt,
                            rotation_deg: payload.rotation_deg,
                            aspect_x: payload.aspect_x,
                            opacity: cur_opacity,
                        });
                    } else if replaced_orig_uids.len() == 1 {
                        let orig_uid = replaced_orig_uids[0];
                        let Some(TrackedObjectMeta::Original(orig)) = self.obj_meta.get(&orig_uid)
                        else {
                            return None;
                        };
                        claimed_orig_uids.insert(orig_uid);
                        let style_unchanged = payload.preserve_original_font
                            && Self::matrices_close(cur_matrix, payload.orig_matrix_at_commit)
                            && (payload.style.font_size_pt - orig.font_size_pt).abs() < 0.2
                            && Self::colors_close(payload.style.color_rgba, orig.color_rgba)
                            && payload.style.bold == orig.bold
                            && payload.style.italic == orig.italic
                            && cur_opacity >= 0.999;
                        ops.push(PagePatchOp::ReplaceText {
                            orig: orig.clone(),
                            new_text: payload.text.clone(),
                            style: payload.style.clone(),
                            baseline_pt: cur_baseline,
                            matrix: cur_matrix,
                            rotation_deg: payload.rotation_deg,
                            aspect_x: payload.aspect_x,
                            opacity: cur_opacity,
                            preserve_original_font: payload.preserve_original_font,
                            use_in_place_style: style_unchanged,
                        });
                    } else {
                        // Multi-line clustered replacement: if line count matches originals and
                        // user kept exact font/style/position, patch 1-to-1 in place!
                        let new_lines: Vec<&str> = payload
                            .text
                            .split('\n')
                            .map(|l| l.trim_end_matches('\r'))
                            .collect();
                        let style_unchanged = payload.preserve_original_font
                            && Self::matrices_close(cur_matrix, payload.orig_matrix_at_commit)
                            && cur_opacity >= 0.999;
                        let mut orig_metas = Vec::with_capacity(replaced_orig_uids.len());
                        for &ou in replaced_orig_uids {
                            let Some(TrackedObjectMeta::Original(om)) = self.obj_meta.get(&ou) else {
                                return None;
                            };
                            claimed_orig_uids.insert(ou);
                            orig_metas.push(om.clone());
                        }
                        if style_unchanged && new_lines.len() == orig_metas.len() {
                            for (om, nl) in orig_metas.into_iter().zip(new_lines) {
                                let same_line_style =
                                    (payload.style.font_size_pt - om.font_size_pt).abs() < 0.2
                                        && Self::colors_close(payload.style.color_rgba, om.color_rgba)
                                        && payload.style.bold == om.bold
                                        && payload.style.italic == om.italic;
                                ops.push(PagePatchOp::ReplaceText {
                                    baseline_pt: om.baseline_pt,
                                    matrix: om.matrix,
                                    orig: om,
                                    new_text: nl.to_string(),
                                    style: payload.style.clone(),
                                    rotation_deg: payload.rotation_deg,
                                    aspect_x: payload.aspect_x,
                                    opacity: cur_opacity,
                                    preserve_original_font: true,
                                    use_in_place_style: same_line_style,
                                });
                            }
                        } else {
                            for om in orig_metas {
                                ops.push(PagePatchOp::DeleteOriginalText { orig: om });
                            }
                            ops.push(PagePatchOp::AppendText {
                                text: payload.text.clone(),
                                style: payload.style.clone(),
                                matrix: cur_matrix,
                                baseline_pt: cur_baseline,
                                bounds_pt: payload.bounds_pt,
                                line_height_pt: payload.line_height_pt,
                                rotation_deg: payload.rotation_deg,
                                aspect_x: payload.aspect_x,
                                opacity: cur_opacity,
                            });
                        }
                    }
                }
            }

            // Now inspect all original objects for deletions, transforms, opacity, or image replaces.
            for &orig_uid in orig_uids {
                if claimed_orig_uids.contains(&orig_uid) {
                    continue;
                }
                let Some(TrackedObjectMeta::Original(orig)) = self.obj_meta.get(&orig_uid) else {
                    continue;
                };
                match uid_to_live.get(&orig_uid).copied() {
                    None => match orig.kind {
                        PageObjectKind::Text => {
                            ops.push(PagePatchOp::DeleteOriginalText { orig: orig.clone() });
                        }
                        PageObjectKind::Image => {
                            ops.push(PagePatchOp::DeleteOriginalImage { orig: orig.clone() });
                        }
                        PageObjectKind::XObjectForm => {
                            ops.push(PagePatchOp::DeleteOriginalForm { orig: orig.clone() });
                        }
                        _ => return None,
                    },
                    Some(live_idx) => {
                        let obj = page.objects().get(live_idx).ok()?;
                        let cur_matrix = obj
                            .matrix()
                            .map(|m| AffineMatrix::new(m.a(), m.b(), m.c(), m.d(), m.e(), m.f()))
                            .unwrap_or(AffineMatrix::IDENTITY);
                        let matrix_changed = !Self::matrices_close(cur_matrix, orig.matrix);
                        let opacity_override =
                            self.object_opacities.get(&(page_index, live_idx)).copied();
                        let opacity_changed = opacity_override
                            .is_some_and(|op| (op - orig.opacity).abs() > 0.01);
                        let image_replaced =
                            orig.kind == PageObjectKind::Image
                                && self.image_sources.contains_key(&(page_index, live_idx));

                        if !matrix_changed && !opacity_changed && !image_replaced {
                            continue;
                        }
                        match orig.kind {
                            PageObjectKind::Image => {
                                let (rgba, img_op) =
                                    self.extract_live_image_rgba(page_index, live_idx)?;
                                ops.push(PagePatchOp::DeleteOriginalImage { orig: orig.clone() });
                                ops.push(PagePatchOp::AppendImage {
                                    matrix: cur_matrix,
                                    rgba,
                                    opacity: opacity_override.unwrap_or(img_op),
                                });
                            }
                            PageObjectKind::Text => {
                                let text = orig.text.clone()?;
                                let family = parse_subset_font_name_with_family(
                                    orig.raw_font_name.as_deref().unwrap_or("Arial"),
                                    None,
                                )
                                .family;
                                let sy = (cur_matrix.c * cur_matrix.c + cur_matrix.d * cur_matrix.d)
                                    .sqrt()
                                    .max(0.01);
                                let sx = (cur_matrix.a * cur_matrix.a + cur_matrix.b * cur_matrix.b)
                                    .sqrt();
                                let aspect_x = (sx / sy).clamp(0.5, 2.0);
                                let style = TextStyle {
                                    font_family: family,
                                    font_size_pt: orig.font_size_pt,
                                    color_rgba: orig.color_rgba,
                                    bold: orig.bold,
                                    italic: orig.italic,
                                    align: crate::text::TextAlign::Left,
                                };
                                ops.push(PagePatchOp::ReplaceText {
                                    orig: orig.clone(),
                                    new_text: text,
                                    style,
                                    baseline_pt: Point2D::new(cur_matrix.e, cur_matrix.f),
                                    matrix: cur_matrix,
                                    rotation_deg: cur_matrix.rotation_degrees(),
                                    aspect_x,
                                    opacity: opacity_override.unwrap_or(orig.opacity),
                                    preserve_original_font: true,
                                    use_in_place_style: false,
                                });
                            }
                            PageObjectKind::XObjectForm => {
                                let delta_matrix = invert_affine(orig.matrix)
                                    .map(|inv| cur_matrix.then(inv))
                                    .unwrap_or_else(|| {
                                        AffineMatrix::new(
                                            1.0,
                                            0.0,
                                            0.0,
                                            1.0,
                                            cur_matrix.e - orig.matrix.e,
                                            cur_matrix.f - orig.matrix.f,
                                        )
                                    });
                                ops.push(PagePatchOp::TransformOriginalForm {
                                    orig: orig.clone(),
                                    delta_matrix,
                                });
                            }
                            _ => return None,
                        }
                    }
                }
            }

            if !ops.is_empty() {
                patches.push(PageStreamPatch { page_index, ops });
            }
        }

        Some(patches)
    }

    /// Captures the most faithful byte representation of the active document.
    ///
    /// - Clean documents return raw source bytes verbatim.
    /// - Dirty pages edited via text/image/object commands are patched surgically
    ///   with `lopdf` (`stream_patch`), never invoking PDFium's `FPDFPage_GenerateContent`
    ///   so CMYK colors, `/OC BMC`, `W n` clips, `Tr`, and `TJ` kerning stay intact across
    ///   Chrome, Edge, Acrobat, Preview, and PDFium.
    /// - Falls back to PDFium regeneration only for encrypted PDFs or unsupported edits.
    fn snapshot_document_bytes(&mut self, generation: u64) -> Result<Vec<u8>, String> {
        let Some((doc_gen, _)) = self.active_doc.as_ref() else {
            return Err("No document open".to_string());
        };
        if *doc_gen != generation {
            return Err("Stale document generation".to_string());
        }

        let raw_source = if let Some(ref bytes) = self.source_bytes {
            Some(bytes.clone())
        } else if let Some(ref path) = self.active_path {
            std::fs::read(path).ok()
        } else {
            None
        };

        if self.dirty_pages.is_empty()
            && let Some(bytes) = raw_source
        {
            return Ok(bytes);
        }

        if self.active_password.is_none()
            && let Some(ref raw_bytes) = raw_source
            && let Some(patches) = self.build_stream_patches()
            && let Ok(outcome) = apply_stream_patches(raw_bytes, &patches)
        {
            return Ok(outcome.bytes);
        }

        let dirty_list: Vec<usize> = self.dirty_pages.iter().copied().collect();
        for page_index in dirty_list {
            if let Some(page) = self.live_pages.get_mut(&page_index)
                && let Err(err) = page.regenerate_content()
            {
                return Err(format!(
                    "Failed to commit edits on page {}: {err}",
                    page_index + 1
                ));
            }
        }

        let Some((_, doc)) = self.active_doc.as_ref() else {
            return Err("No document open".to_string());
        };
        doc.save_to_bytes()
            .map_err(|err| format!("Stage 1 PDFium save failed: {err}"))
    }

    fn read_effective_metadata(&mut self, generation: u64) -> Result<MetadataDocument, String> {
        if self.original_metadata.is_none() {
            let bytes = self.snapshot_document_bytes(generation)?;
            let parsed = read_metadata_from_bytes(&bytes).map_err(|e| e.to_string())?;
            self.original_metadata = Some(parsed);
        }
        match &self.pending_metadata {
            Some(MetadataMutation::Update(meta)) => Ok((**meta).clone()),
            Some(MetadataMutation::StripAll { scrub_trailer_id }) => {
                let mut blank = MetadataDocument::default();
                blank.has_trailer_id = !*scrub_trailer_id
                    && self
                        .original_metadata
                        .as_ref()
                        .is_some_and(|m| m.has_trailer_id);
                Ok(blank)
            }
            None => Ok(self.original_metadata.clone().unwrap_or_default()),
        }
    }

    fn reload_document_from_bytes(
        &mut self,
        generation: u64,
        bytes: Vec<u8>,
    ) -> Result<DocumentSummary, String> {
        let display_name = self
            .active_path
            .as_ref()
            .map(|p| display_name_for_path(p))
            .unwrap_or_else(|| "document.pdf".to_string());
        let saved_path = self.active_path.clone();
        let saved_password = self.active_password.clone();

        let new_doc = self
            .pdfium
            .load_pdf_from_byte_vec(bytes.clone(), saved_password.as_deref())
            .map_err(|e| format!("Failed to reload updated PDF: {e}"))?;

        self.clear_page_edit_caches();
        let summary = build_document_summary(&new_doc, display_name, saved_path);
        self.active_doc = Some((generation, new_doc));
        self.source_bytes = Some(bytes);
        Ok(summary)
    }

    fn ensure_live_page_mut(
        &mut self,
        generation: u64,
        page_index: usize,
    ) -> Result<&mut PdfPage<'a>, String> {
        if !self.live_pages.contains_key(&page_index) {
            let Some((doc_gen, doc)) = self.active_doc.as_mut() else {
                return Err("No document open".to_string());
            };
            if *doc_gen != generation {
                return Err("Stale document generation".to_string());
            }
            let page_idx =
                i32::try_from(page_index).map_err(|_| "Page index exceeds PDFium limit".to_string())?;
            let mut page = doc
                .pages_mut()
                .get(page_idx)
                .map_err(|e| format!("Could not load page {}: {e}", page_index + 1))?;
            page.set_content_regeneration_strategy(PdfPageContentRegenerationStrategy::Manual);
            self.live_pages.insert(page_index, page);
            self.snapshot_original_page_objects(page_index);
        }
        self.live_pages
            .get_mut(&page_index)
            .ok_or_else(|| "Failed to access cached live page".to_string())
    }

    fn open_file(&mut self, generation: u64, path: PathBuf, password: Option<String>) {
        let name = display_name_for_path(&path);
        match self.pdfium.load_pdf_from_file(&path, password.as_deref()) {
            Ok(doc) => {
                self.clear_document_state();
                let summary = build_document_summary(&doc, name, Some(path.clone()));
                self.active_path = Some(path);
                self.active_password = password;
                self.active_doc = Some((generation, doc));
                self.emit(WorkerEvent::DocumentOpened {
                    generation,
                    summary,
                });
            }
            Err(err) if is_password_error(&err) => {
                let wrong_password = password.is_some();
                self.pending_locked = Some(PendingSource::File { generation, path });
                self.emit(WorkerEvent::PasswordRequired {
                    generation,
                    name,
                    wrong_password,
                });
            }
            Err(err) => {
                self.emit(WorkerEvent::DocumentOpenFailed {
                    generation,
                    name,
                    message: format!("Could not open PDF: {err}"),
                });
            }
        }
    }

    fn open_bytes(
        &mut self,
        generation: u64,
        name: String,
        bytes: Vec<u8>,
        password: Option<String>,
    ) {
        let probe = match self
            .pdfium
            .load_pdf_from_byte_slice(&bytes, password.as_deref())
        {
            Ok(_doc) => BytesProbe::Ok,
            Err(err) if is_password_error(&err) => BytesProbe::PasswordRequired,
            Err(err) => BytesProbe::Error(format!("Could not open PDF bytes: {err}")),
        };

        match probe {
            BytesProbe::Ok => match self
                .pdfium
                .load_pdf_from_byte_vec(bytes.clone(), password.as_deref())
            {
                Ok(doc) => {
                    self.clear_document_state();
                    let summary = build_document_summary(&doc, name, None);
                    self.active_password = password;
                    self.active_doc = Some((generation, doc));
                    self.source_bytes = Some(bytes);
                    self.emit(WorkerEvent::DocumentOpened {
                        generation,
                        summary,
                    });
                }
                Err(err) => {
                    self.emit(WorkerEvent::DocumentOpenFailed {
                        generation,
                        name,
                        message: format!("Could not open PDF bytes: {err}"),
                    });
                }
            },
            BytesProbe::PasswordRequired => {
                let wrong_password = password.is_some();
                self.pending_locked = Some(PendingSource::Bytes {
                    generation,
                    name: name.clone(),
                    bytes,
                });
                self.emit(WorkerEvent::PasswordRequired {
                    generation,
                    name,
                    wrong_password,
                });
            }
            BytesProbe::Error(message) => {
                self.emit(WorkerEvent::DocumentOpenFailed {
                    generation,
                    name,
                    message,
                });
            }
        }
    }

    fn inspect_page_snapshot(
        &self,
        page: &PdfPage<'a>,
        page_index: usize,
    ) -> (PdfRectPt, u16, Vec<PageObjectSummary>) {
        let (crop_box, rot) = read_page_crop_and_rotation(page);
        let mut objects = Vec::new();
        for (obj_idx, obj) in page.objects().iter().enumerate() {
            let kind = map_object_kind(obj.object_type());
            let bounds_pt = obj
                .bounds()
                .map(|q| {
                    let r = q.to_rect();
                    PdfRectPt::new(r.left().value, r.bottom().value, r.right().value, r.top().value)
                        .normalized()
                })
                .unwrap_or(PdfRectPt::new(0.0, 0.0, 0.0, 0.0));
            let matrix = obj
                .matrix()
                .map(|m| AffineMatrix::new(m.a(), m.b(), m.c(), m.d(), m.e(), m.f()))
                .unwrap_or(AffineMatrix::IDENTITY);

            let image_size_px = obj.as_image_object().and_then(|img| {
                match (img.width(), img.height()) {
                    (Ok(w), Ok(h)) if w > 0 && h > 0 => Some((w as u32, h as u32)),
                    _ => None,
                }
            });
            let cached_img = self.image_sources.get(&(page_index, obj_idx));
            let image_crop = if kind == PageObjectKind::Image {
                Some(cached_img.map(|s| s.crop).unwrap_or(ImageCrop::NONE))
            } else {
                None
            };

            let opacity = if let Some(src) = cached_img {
                src.opacity
            } else if let Some(&op) = self.object_opacities.get(&(page_index, obj_idx)) {
                op
            } else {
                obj.fill_color()
                    .map(|c| c.alpha() as f32 / 255.0)
                    .unwrap_or(1.0)
            };

            let text_info = if kind == PageObjectKind::Text {
                obj.as_text_object().map(|t| {
                    let full_text = t.text();
                    let font = t.font();
                    let font_base_name = font.name();
                    let font_family_hint = font.family();
                    let raw_name = if font_base_name.trim().is_empty() {
                        font_family_hint.clone()
                    } else {
                        font_base_name
                    };
                    let parsed = parse_subset_font_name_with_family(
                        &raw_name,
                        (!font_family_hint.trim().is_empty()).then_some(font_family_hint.as_str()),
                    );
                    let is_embedded = font.is_embedded().unwrap_or(false);
                    let bold = parsed.bold
                        || font.weight().is_ok_and(|w| {
                            matches!(
                                w,
                                PdfFontWeight::Weight600
                                    | PdfFontWeight::Weight700Bold
                                    | PdfFontWeight::Weight800
                                    | PdfFontWeight::Weight900
                            )
                        });
                    let italic = parsed.italic
                        || font.is_italic()
                        || font.italic_angle().is_ok_and(|a| a != 0);
                    let color_rgba = obj
                        .fill_color()
                        .map(|c| [c.red(), c.green(), c.blue(), c.alpha()])
                        .unwrap_or([0, 0, 0, 255]);
                    TextObjectInfo {
                        text: full_text,
                        raw_font_name: parsed.raw_name,
                        font_family: parsed.family,
                        is_subset: parsed.subset_tag.is_some(),
                        is_embedded,
                        font_size_pt: t.scaled_font_size().value.max(1.0),
                        color_rgba,
                        bold,
                        italic,
                        baseline_origin_pt: Point2D::new(matrix.e, matrix.f),
                    }
                })
            } else {
                None
            };

            let label = match kind {
                PageObjectKind::Text => text_info
                    .as_ref()
                    .map(|ti| {
                        let s = ti.text.replace('\n', " ");
                        let trimmed = s.trim();
                        if trimmed.chars().count() > 36 {
                            let mut short: String = trimmed.chars().take(35).collect();
                            short.push('…');
                            short
                        } else if trimmed.is_empty() {
                            "Text".to_string()
                        } else {
                            trimmed.to_string()
                        }
                    })
                    .unwrap_or_else(|| "Text".to_string()),
                PageObjectKind::Image => match image_size_px {
                    Some((w, h)) => format!("Image ({w}×{h} px)"),
                    None => "Image".to_string(),
                },
                other => other.label().to_string(),
            };

            objects.push(PageObjectSummary {
                index: obj_idx,
                kind,
                bounds_pt,
                matrix,
                opacity,
                label,
                image_size_px,
                image_crop,
                text_info,
            });
        }

        (crop_box, rot, objects)
    }

    fn emit_page_mutated(&self, generation: u64, page_index: usize, select_object: Option<usize>) {
        if let Some(page) = self.live_pages.get(&page_index) {
            let (crop_box, rotation_degrees, objects) = self.inspect_page_snapshot(page, page_index);
            self.emit(WorkerEvent::PageMutated {
                generation,
                page_index,
                crop_box,
                rotation_degrees,
                objects,
                select_object,
            });
            return;
        }
        let Some((doc_gen, doc)) = self.active_doc.as_ref() else {
            return;
        };
        if *doc_gen != generation {
            return;
        }
        if let Ok(page_idx) = i32::try_from(page_index)
            && let Ok(page) = doc.pages().get(page_idx)
        {
            let (crop_box, rotation_degrees, objects) = self.inspect_page_snapshot(&page, page_index);
            self.emit(WorkerEvent::PageMutated {
                generation,
                page_index,
                crop_box,
                rotation_degrees,
                objects,
                select_object,
            });
        }
    }

    fn ensure_image_source(
        &mut self,
        generation: u64,
        page_index: usize,
        object_index: usize,
    ) -> Result<ImageSourceState, String> {
        if let Some(existing) = self.image_sources.get(&(page_index, object_index)) {
            return Ok(existing.clone());
        }
        let _ = self.ensure_live_page_mut(generation, page_index)?;
        let Some((_, doc)) = self.active_doc.as_ref() else {
            return Err("No active document".to_string());
        };
        let Some(page) = self.live_pages.get(&page_index) else {
            return Err("Page not loaded".to_string());
        };
        let obj = page
            .objects()
            .get(object_index)
            .map_err(|e| format!("Object {object_index} not found: {e}"))?;
        let img = obj
            .as_image_object()
            .ok_or_else(|| "Selected object is not an image".to_string())?;
        let (w, h) = match (img.width(), img.height()) {
            (Ok(w), Ok(h)) if w > 0 && h > 0 => (w.min(4096), h.min(4096)),
            _ => (256, 256),
        };
        let dyn_img = img
            .get_processed_image_with_size(doc, w, h)
            .map_err(|e| format!("Failed to extract image pixels: {e}"))?;
        let source = ImageSourceState {
            original: Arc::new(dyn_img.to_rgba8()),
            crop: ImageCrop::NONE,
            opacity: 1.0,
        };
        self.image_sources
            .insert((page_index, object_index), source.clone());
        Ok(source)
    }

    fn shift_index_maps_on_remove(&mut self, page_index: usize, removed_index: usize) {
        let entries: Vec<_> = self.image_sources.drain().collect();
        for ((p, i), v) in entries {
            if p != page_index || i < removed_index {
                self.image_sources.insert((p, i), v);
            } else if i > removed_index {
                self.image_sources.insert((p, i - 1), v);
            }
        }
        let op_entries: Vec<_> = self.object_opacities.drain().collect();
        for ((p, i), v) in op_entries {
            if p != page_index || i < removed_index {
                self.object_opacities.insert((p, i), v);
            } else if i > removed_index {
                self.object_opacities.insert((p, i - 1), v);
            }
        }
        let uid_entries: Vec<_> = self.live_obj_uids.drain().collect();
        for ((p, i), v) in uid_entries {
            if p != page_index || i < removed_index {
                self.live_obj_uids.insert((p, i), v);
            } else if i > removed_index {
                self.live_obj_uids.insert((p, i - 1), v);
            }
        }
    }

    fn shift_index_maps_on_insert(&mut self, page_index: usize, inserted_index: usize) {
        let entries: Vec<_> = self.image_sources.drain().collect();
        for ((p, i), v) in entries {
            if p == page_index && i >= inserted_index {
                self.image_sources.insert((p, i + 1), v);
            } else {
                self.image_sources.insert((p, i), v);
            }
        }
        let op_entries: Vec<_> = self.object_opacities.drain().collect();
        for ((p, i), v) in op_entries {
            if p == page_index && i >= inserted_index {
                self.object_opacities.insert((p, i + 1), v);
            } else {
                self.object_opacities.insert((p, i), v);
            }
        }
        let uid_entries: Vec<_> = self.live_obj_uids.drain().collect();
        for ((p, i), v) in uid_entries {
            if p == page_index && i >= inserted_index {
                self.live_obj_uids.insert((p, i + 1), v);
            } else {
                self.live_obj_uids.insert((p, i), v);
            }
        }
    }

    fn handle_command(&mut self, cmd: WorkerCommand) -> bool {
        match cmd {
            WorkerCommand::Shutdown => return false,
            WorkerCommand::CloseDocument { generation } => {
                if generation >= self.latest_generation {
                    self.latest_generation = generation;
                    self.pending_locked = None;
                    self.clear_document_state();
                }
            }
            WorkerCommand::CancelPending { generation } => {
                if self
                    .pending_locked
                    .as_ref()
                    .is_some_and(|pending| pending.generation() == generation)
                {
                    self.pending_locked = None;
                }
            }
            WorkerCommand::OpenFile {
                generation,
                path,
                password,
            } => {
                self.latest_generation = self.latest_generation.max(generation);
                self.pending_locked = None;
                self.open_file(generation, path, password);
            }
            WorkerCommand::OpenBytes {
                generation,
                name,
                bytes,
                password,
            } => {
                self.latest_generation = self.latest_generation.max(generation);
                self.pending_locked = None;
                self.open_bytes(generation, name, bytes, password);
            }
            WorkerCommand::UnlockPending {
                generation,
                password,
            } => {
                let Some(pending) = self.pending_locked.take() else {
                    return true;
                };
                if pending.generation() != generation {
                    self.pending_locked = Some(pending);
                    return true;
                }
                self.render_queue.clear();
                match pending {
                    PendingSource::File { path, .. } => {
                        self.open_file(generation, path, Some(password));
                    }
                    PendingSource::Bytes { name, bytes, .. } => {
                        self.open_bytes(generation, name, bytes, Some(password));
                    }
                }
            }
            WorkerCommand::RenderPage {
                generation,
                page_index,
                width_px,
                height_px,
                kind,
                render_id,
            } => {
                if generation != self.latest_generation {
                    return true;
                }
                self.render_queue.retain(|existing| {
                    !(existing.generation == generation
                        && existing.page_index == page_index
                        && existing.kind == kind)
                });
                let task = RenderTask {
                    generation,
                    page_index,
                    width_px,
                    height_px,
                    kind,
                    render_id,
                };
                if kind == RenderKind::Page {
                    let insert_pos = self
                        .render_queue
                        .iter()
                        .position(|queued| queued.kind == RenderKind::Thumbnail)
                        .unwrap_or(self.render_queue.len());
                    self.render_queue.insert(insert_pos, task);
                } else {
                    self.render_queue.push_back(task);
                }
            }
            WorkerCommand::InspectPageObjects {
                generation,
                page_index,
            } => {
                if let Some(page) = self.live_pages.get(&page_index) {
                    let (crop_box, rotation_degrees, objects) =
                        self.inspect_page_snapshot(page, page_index);
                    self.emit(WorkerEvent::PageObjectsInspected {
                        generation,
                        page_index,
                        crop_box,
                        rotation_degrees,
                        objects,
                    });
                    return true;
                }
                let Some((doc_gen, doc)) = self.active_doc.as_ref() else {
                    return true;
                };
                if *doc_gen != generation {
                    return true;
                }
                match i32::try_from(page_index)
                    .map_err(|_| "Invalid page index".to_string())
                    .and_then(|idx| {
                        doc.pages()
                            .get(idx)
                            .map_err(|e| format!("Could not load page {}: {e}", page_index + 1))
                    }) {
                    Ok(page) => {
                        let (crop_box, rotation_degrees, objects) =
                            self.inspect_page_snapshot(&page, page_index);
                        self.emit(WorkerEvent::PageObjectsInspected {
                            generation,
                            page_index,
                            crop_box,
                            rotation_degrees,
                            objects,
                        });
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::ApplyObjectTransform {
                generation,
                page_index,
                object_index,
                matrix,
            } => {
                let res = self
                    .ensure_live_page_mut(generation, page_index)
                    .and_then(|page| {
                        let mut obj = page
                            .objects_mut()
                            .get(object_index)
                            .map_err(|e| format!("Object {object_index} not found: {e}"))?;
                        obj.reset_matrix(to_pdf_matrix(matrix))
                            .map_err(|e| format!("Transform failed: {e}"))
                    });
                match res {
                    Ok(()) => {
                        self.dirty_pages.insert(page_index);
                        self.emit_page_mutated(generation, page_index, Some(object_index));
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::ApplyMultipleTransforms {
                generation,
                page_index,
                items,
            } => {
                let res = self
                    .ensure_live_page_mut(generation, page_index)
                    .and_then(|page| {
                        for &(object_index, matrix) in &items {
                            let mut obj = page
                                .objects_mut()
                                .get(object_index)
                                .map_err(|e| format!("Object {object_index} not found: {e}"))?;
                            obj.reset_matrix(to_pdf_matrix(matrix))
                                .map_err(|e| format!("Transform failed: {e}"))?;
                        }
                        Ok(())
                    });
                match res {
                    Ok(()) => {
                        self.dirty_pages.insert(page_index);
                        self.emit_page_mutated(generation, page_index, None);
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::SetObjectOpacity {
                generation,
                page_index,
                object_index,
                opacity,
            } => {
                let clamped = opacity.clamp(0.0, 1.0);
                let alpha = (clamped * 255.0).round() as u8;
                let res = self
                    .ensure_live_page_mut(generation, page_index)
                    .and_then(|page| {
                        let mut obj = page
                            .objects_mut()
                            .get(object_index)
                            .map_err(|e| format!("Object {object_index} not found: {e}"))?;
                        if let Ok(fill) = obj.fill_color() {
                            let _ = obj.set_fill_color(fill.with_alpha(alpha));
                        }
                        if let Ok(stroke) = obj.stroke_color() {
                            let _ = obj.set_stroke_color(stroke.with_alpha(alpha));
                        }
                        Ok(())
                    });
                match res {
                    Ok(()) => {
                        self.dirty_pages.insert(page_index);
                        self.object_opacities
                            .insert((page_index, object_index), clamped);
                        self.emit_page_mutated(generation, page_index, Some(object_index));
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::ReorderObject {
                generation,
                page_index,
                from_index,
                to_index,
            } => {
                if from_index == to_index {
                    return true;
                }
                let res = self
                    .ensure_live_page_mut(generation, page_index)
                    .and_then(|page| {
                        let len = page.objects().len();
                        if from_index >= len || to_index >= len {
                            return Err("Object index out of bounds for reorder".to_string());
                        }
                        let obj = page
                            .objects_mut()
                            .remove_object_at_index(from_index)
                            .map_err(|e| format!("Remove for reorder failed: {e}"))?;
                        page.objects_mut()
                            .insert_object_at_index(to_index, obj)
                            .map_err(|e| format!("Insert for reorder failed: {e}"))?;
                        Ok(())
                    });
                match res {
                    Ok(()) => {
                        self.dirty_pages.insert(page_index);
                        let saved_img = self.image_sources.remove(&(page_index, from_index));
                        let saved_op = self.object_opacities.remove(&(page_index, from_index));
                        let saved_uid = self.live_obj_uids.remove(&(page_index, from_index));
                        self.shift_index_maps_on_remove(page_index, from_index);
                        self.shift_index_maps_on_insert(page_index, to_index);
                        if let Some(img) = saved_img {
                            self.image_sources.insert((page_index, to_index), img);
                        }
                        if let Some(op) = saved_op {
                            self.object_opacities.insert((page_index, to_index), op);
                        }
                        if let Some(uid) = saved_uid {
                            self.live_obj_uids.insert((page_index, to_index), uid);
                        }
                        self.emit_page_mutated(generation, page_index, Some(to_index));
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::DeleteObject {
                generation,
                page_index,
                object_index,
                graveyard_id,
            } => {
                let res = self
                    .ensure_live_page_mut(generation, page_index)
                    .and_then(|page| {
                        page.objects_mut()
                            .remove_object_at_index(object_index)
                            .map_err(|e| format!("Failed to delete object: {e}"))
                    });
                match res {
                    Ok(object) => {
                        self.dirty_pages.insert(page_index);
                        let image_source = self.image_sources.remove(&(page_index, object_index));
                        self.object_opacities.remove(&(page_index, object_index));
                        let uid = self.live_obj_uids.remove(&(page_index, object_index));
                        self.shift_index_maps_on_remove(page_index, object_index);
                        self.graveyard.insert(
                            graveyard_id,
                            DetachedEntry::Object {
                                object,
                                image_source,
                                uid,
                            },
                        );
                        self.emit_page_mutated(generation, page_index, None);
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::RestoreObject {
                generation,
                page_index,
                target_index,
                graveyard_id,
            } => {
                let Some(entry) = self.graveyard.remove(&graveyard_id) else {
                    self.emit(WorkerEvent::OperationFailed {
                        generation,
                        message: "Cannot undo/redo this object change after overwriting the file."
                            .to_string(),
                    });
                    return true;
                };
                let DetachedEntry::Object {
                    object,
                    image_source,
                    uid,
                } = entry
                else {
                    self.graveyard.insert(graveyard_id, entry);
                    return true;
                };

                let res = self
                    .ensure_live_page_mut(generation, page_index)
                    .and_then(|page| {
                        let clamped_idx = target_index.min(page.objects().len());
                        page.objects_mut()
                            .insert_object_at_index(clamped_idx, object)
                            .map_err(|e| format!("Failed to restore object: {e}"))?;
                        Ok(clamped_idx)
                    });
                match res {
                    Ok(idx) => {
                        self.dirty_pages.insert(page_index);
                        self.shift_index_maps_on_insert(page_index, idx);
                        if let Some(src) = image_source {
                            self.image_sources.insert((page_index, idx), src);
                        }
                        if let Some(uid) = uid {
                            self.live_obj_uids.insert((page_index, idx), uid);
                        }
                        self.emit_page_mutated(generation, page_index, Some(idx));
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::InsertImage {
                generation,
                page_index,
                image_bytes,
                name,
                target_rect_pt,
                graveyard_id,
            } => {
                let decoded = match image::load_from_memory(&image_bytes) {
                    Ok(img) => img,
                    Err(err) => {
                        self.emit(WorkerEvent::OperationFailed {
                            generation,
                            message: format!("Could not decode image `{name}`: {err}"),
                        });
                        return true;
                    }
                };
                let orig_rgba = Arc::new(decoded.to_rgba8());
                if let Err(message) = self.ensure_live_page_mut(generation, page_index) {
                    self.emit(WorkerEvent::OperationFailed { generation, message });
                    return true;
                }
                let result = (|| -> Result<usize, String> {
                    let Some((_, doc)) = self.active_doc.as_ref() else {
                        return Err("No active document".to_string());
                    };
                    let rect = target_rect_pt.normalized();
                    let w = rect.width().max(16.0);
                    let h = rect.height().max(16.0);
                    let mut obj = PdfPageImageObject::new(doc, &decoded)
                        .map_err(|e| format!("Failed to create PDF image object: {e}"))?;
                    obj.reset_matrix(PdfMatrix::new(w, 0.0, 0.0, h, rect.left, rect.bottom))
                        .map_err(|e| format!("Failed to position image: {e}"))?;
                    let page = self
                        .live_pages
                        .get_mut(&page_index)
                        .ok_or_else(|| "Live page unavailable".to_string())?;
                    let new_idx = page.objects().len();
                    page.objects_mut()
                        .add_image_object(obj)
                        .map_err(|e| format!("Failed to attach image to page: {e}"))?;
                    Ok(new_idx)
                })();
                match result {
                    Ok(new_idx) => {
                        self.dirty_pages.insert(page_index);
                        let uid = self.alloc_obj_uid();
                        self.obj_meta.insert(
                            uid,
                            TrackedObjectMeta::Added {
                                is_image: true,
                                replaced_orig_uids: Vec::new(),
                                text_payload: None,
                            },
                        );
                        self.live_obj_uids.insert((page_index, new_idx), uid);
                        self.image_sources.insert(
                            (page_index, new_idx),
                            ImageSourceState {
                                original: orig_rgba,
                                crop: ImageCrop::NONE,
                                opacity: 1.0,
                            },
                        );
                        self.emit(WorkerEvent::ImageInserted {
                            generation,
                            page_index,
                            object_index: new_idx,
                            graveyard_id,
                            name,
                        });
                        self.emit_page_mutated(generation, page_index, Some(new_idx));
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::ReplaceImage {
                generation,
                page_index,
                object_index,
                image_bytes,
                name,
                old_graveyard_id,
            } => {
                let decoded = match image::load_from_memory(&image_bytes) {
                    Ok(img) => img,
                    Err(err) => {
                        self.emit(WorkerEvent::OperationFailed {
                            generation,
                            message: format!("Could not decode replacement image `{name}`: {err}"),
                        });
                        return true;
                    }
                };
                if let Some(gid) = old_graveyard_id
                    && let Ok(prev_source) =
                        self.ensure_image_source(generation, page_index, object_index)
                    && let Some(page) = self.live_pages.get(&page_index)
                    && let Ok(obj) = page.objects().get(object_index)
                    && let Ok(m) = obj.matrix()
                {
                    self.graveyard.insert(
                        gid,
                        DetachedEntry::ReplacedImage(DetachedImageSnapshot {
                            source: prev_source,
                            matrix: AffineMatrix::new(m.a(), m.b(), m.c(), m.d(), m.e(), m.f()),
                        }),
                    );
                }

                let orig_rgba = Arc::new(decoded.to_rgba8());
                let res = self
                    .ensure_live_page_mut(generation, page_index)
                    .and_then(|page| {
                        let mut obj = page
                            .objects_mut()
                            .get(object_index)
                            .map_err(|e| format!("Object {object_index} not found: {e}"))?;
                        let img = obj
                            .as_image_object_mut()
                            .ok_or_else(|| "Selected object is not an image".to_string())?;
                        img.set_image(&decoded)
                            .map_err(|e| format!("Failed to replace image pixels: {e}"))
                    });
                match res {
                    Ok(()) => {
                        self.dirty_pages.insert(page_index);
                        self.image_sources.insert(
                            (page_index, object_index),
                            ImageSourceState {
                                original: orig_rgba,
                                crop: ImageCrop::NONE,
                                opacity: 1.0,
                            },
                        );
                        if let Some(gid) = old_graveyard_id {
                            self.emit(WorkerEvent::ImageReplaced {
                                generation,
                                page_index,
                                object_index,
                                old_graveyard_id: gid,
                                new_bytes: image_bytes,
                                new_name: name,
                            });
                        }
                        self.emit_page_mutated(generation, page_index, Some(object_index));
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::RestoreReplacedImage {
                generation,
                page_index,
                object_index,
                graveyard_id,
            } => {
                let Some(entry) = self.graveyard.remove(&graveyard_id) else {
                    self.emit(WorkerEvent::OperationFailed {
                        generation,
                        message: "Previous image snapshot is no longer available.".to_string(),
                    });
                    return true;
                };
                let DetachedEntry::ReplacedImage(snap) = entry else {
                    self.graveyard.insert(graveyard_id, entry);
                    return true;
                };
                let processed = build_cropped_opacity_image(
                    &snap.source.original,
                    snap.source.crop,
                    snap.source.opacity,
                );
                let res = self
                    .ensure_live_page_mut(generation, page_index)
                    .and_then(|page| {
                        let mut obj = page
                            .objects_mut()
                            .get(object_index)
                            .map_err(|e| format!("Object {object_index} not found: {e}"))?;
                        let img = obj
                            .as_image_object_mut()
                            .ok_or_else(|| "Selected object is not an image".to_string())?;
                        img.set_image(&processed)
                            .map_err(|e| format!("Restore image failed: {e}"))?;
                        obj.reset_matrix(to_pdf_matrix(snap.matrix))
                            .map_err(|e| format!("Restore image matrix failed: {e}"))
                    });
                match res {
                    Ok(()) => {
                        self.dirty_pages.insert(page_index);
                        self.image_sources
                            .insert((page_index, object_index), snap.source.clone());
                        self.graveyard
                            .insert(graveyard_id, DetachedEntry::ReplacedImage(snap));
                        self.emit_page_mutated(generation, page_index, Some(object_index));
                    }
                    Err(message) => {
                        self.graveyard
                            .insert(graveyard_id, DetachedEntry::ReplacedImage(snap));
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::AdjustImage {
                generation,
                page_index,
                object_index,
                crop,
                opacity,
                matrix_override,
            } => {
                let source = match self.ensure_image_source(generation, page_index, object_index) {
                    Ok(src) => src,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                let clamped_crop = crop.clamped();
                let clamped_opacity = opacity.clamp(0.0, 1.0);
                let processed =
                    build_cropped_opacity_image(&source.original, clamped_crop, clamped_opacity);

                let res = self
                    .ensure_live_page_mut(generation, page_index)
                    .and_then(|page| {
                        let mut obj = page
                            .objects_mut()
                            .get(object_index)
                            .map_err(|e| format!("Object {object_index} not found: {e}"))?;
                        let img = obj
                            .as_image_object_mut()
                            .ok_or_else(|| "Selected object is not an image".to_string())?;
                        img.set_image(&processed)
                            .map_err(|e| format!("Failed to update cropped image: {e}"))?;
                        if let Some(m) = matrix_override {
                            obj.reset_matrix(to_pdf_matrix(m))
                                .map_err(|e| format!("Failed to update image transform: {e}"))?;
                        }
                        Ok(())
                    });
                match res {
                    Ok(()) => {
                        self.dirty_pages.insert(page_index);
                        self.image_sources.insert(
                            (page_index, object_index),
                            ImageSourceState {
                                original: source.original,
                                crop: clamped_crop,
                                opacity: clamped_opacity,
                            },
                        );
                        self.emit_page_mutated(generation, page_index, Some(object_index));
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::DuplicateObject {
                generation,
                page_index,
                object_index,
                offset_pt,
                graveyard_id,
            } => {
                if let Err(message) = self.ensure_live_page_mut(generation, page_index) {
                    self.emit(WorkerEvent::OperationFailed { generation, message });
                    return true;
                }
                let (kind, matrix) = match self.live_pages.get(&page_index).ok_or_else(|| {
                    "Live page unavailable".to_string()
                }).and_then(|page| {
                    let obj = page
                        .objects()
                        .get(object_index)
                        .map_err(|e| format!("Object not found: {e}"))?;
                    let m = obj
                        .matrix()
                        .map(|mm| AffineMatrix::new(mm.a(), mm.b(), mm.c(), mm.d(), mm.e(), mm.f()))
                        .unwrap_or(AffineMatrix::IDENTITY);
                    Ok((map_object_kind(obj.object_type()), m))
                }) {
                    Ok(v) => v,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };

                if kind != PageObjectKind::Image {
                    self.emit(WorkerEvent::OperationFailed {
                        generation,
                        message: "Duplicate currently supports Image & Logo objects.".to_string(),
                    });
                    return true;
                }

                let src = match self.ensure_image_source(generation, page_index, object_index) {
                    Ok(s) => s,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                let processed = build_cropped_opacity_image(&src.original, src.crop, src.opacity);
                let new_matrix = matrix.translated(offset_pt.0, offset_pt.1);

                let result = (|| -> Result<usize, String> {
                    let Some((_, doc)) = self.active_doc.as_ref() else {
                        return Err("No active document".to_string());
                    };
                    let mut dup = PdfPageImageObject::new(doc, &processed)
                        .map_err(|e| format!("Failed to duplicate image: {e}"))?;
                    dup.reset_matrix(to_pdf_matrix(new_matrix))
                        .map_err(|e| format!("Failed to offset duplicate: {e}"))?;
                    let page = self
                        .live_pages
                        .get_mut(&page_index)
                        .ok_or_else(|| "Live page unavailable".to_string())?;
                    let new_idx = page.objects().len();
                    page.objects_mut()
                        .add_image_object(dup)
                        .map_err(|e| format!("Failed to attach duplicate: {e}"))?;
                    Ok(new_idx)
                })();
                match result {
                    Ok(new_idx) => {
                        self.dirty_pages.insert(page_index);
                        let uid = self.alloc_obj_uid();
                        self.obj_meta.insert(
                            uid,
                            TrackedObjectMeta::Added {
                                is_image: true,
                                replaced_orig_uids: Vec::new(),
                                text_payload: None,
                            },
                        );
                        self.live_obj_uids.insert((page_index, new_idx), uid);
                        self.image_sources.insert((page_index, new_idx), src);
                        self.emit(WorkerEvent::ObjectDuplicated {
                            generation,
                            page_index,
                            new_object_index: new_idx,
                            graveyard_id,
                        });
                        self.emit_page_mutated(generation, page_index, Some(new_idx));
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::SaveDocument {
                generation,
                target_path,
                is_save_as,
                optimize,
            } => {
                let stage1_bytes = match self.snapshot_document_bytes(generation) {
                    Ok(bytes) => bytes,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };

                let same_file = self
                    .active_path
                    .as_ref()
                    .is_some_and(|p| paths_refer_to_same_file(p, &target_path));
                let saved_password = self.active_password.clone();
                let options = Stage2SaveOptions {
                    compress: false,
                    optimize,
                    metadata_mutation: self.pending_metadata.clone(),
                };

                let mut closed_for_overwrite = false;
                let save_res = commit_stage2_atomic(&stage1_bytes, &target_path, &options, || {
                    if same_file {
                        self.clear_page_edit_caches();
                        self.active_doc = None;
                        closed_for_overwrite = true;
                    }
                });

                match save_res {
                    Ok(()) => {
                        self.dirty_pages.clear();
                        self.source_bytes = None;
                        if closed_for_overwrite {
                            match self
                                .pdfium
                                .load_pdf_from_file(&target_path, saved_password.as_deref())
                            {
                                Ok(reopened) => {
                                    self.active_doc = Some((generation, reopened));
                                    self.active_path = Some(target_path.clone());
                                    self.active_password = saved_password;
                                }
                                Err(err) => {
                                    self.emit(WorkerEvent::OperationFailed {
                                        generation,
                                        message: format!(
                                            "Saved cleanly, but failed to reopen `{}`: {err}",
                                            target_path.display()
                                        ),
                                    });
                                    return true;
                                }
                            }
                        } else if is_save_as {
                            self.active_path = Some(target_path.clone());
                        }
                        self.emit(WorkerEvent::DocumentSaved {
                            generation,
                            display_name: display_name_for_path(&target_path),
                            path: target_path,
                            reloaded_after_overwrite: closed_for_overwrite,
                        });
                    }
                    Err(err) => {
                        if closed_for_overwrite
                            && let Some(prev_path) = self.active_path.clone()
                            && let Ok(reopened) = self
                                .pdfium
                                .load_pdf_from_file(&prev_path, saved_password.as_deref())
                        {
                            self.active_doc = Some((generation, reopened));
                        }
                        self.emit(WorkerEvent::OperationFailed {
                            generation,
                            message: err.to_string(),
                        });
                    }
                }
            }
            WorkerCommand::LoadMetadata { generation } => {
                match self.read_effective_metadata(generation) {
                    Ok(meta) => {
                        self.emit(WorkerEvent::MetadataLoaded {
                            generation,
                            revision: self.metadata_revision,
                            metadata: Box::new(meta),
                        });
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::ApplyMetadata {
                generation,
                label,
                mutation,
            } => {
                if self.original_metadata.is_none()
                    && let Ok(bytes) = self.snapshot_document_bytes(generation)
                    && let Ok(parsed) = read_metadata_from_bytes(&bytes)
                {
                    self.original_metadata = Some(parsed);
                }
                if let MetadataMutation::Update(ref meta) = mutation
                    && !meta.sync_info_xmp
                    && !meta.raw_xmp.trim().is_empty()
                    && let Err(reason) = crate::metadata::validate_xml_well_formed(&meta.raw_xmp)
                {
                    self.emit(WorkerEvent::OperationFailed {
                        generation,
                        message: format!("Cannot apply invalid XMP XML: {reason}"),
                    });
                    return true;
                }
                let old_mutation = self.pending_metadata.replace(mutation.clone());
                self.metadata_revision = self.metadata_revision.wrapping_add(1);
                match self.read_effective_metadata(generation) {
                    Ok(meta) => {
                        self.emit(WorkerEvent::MetadataApplied {
                            generation,
                            revision: self.metadata_revision,
                            label,
                            metadata: Box::new(meta),
                            old_mutation,
                            new_mutation: mutation,
                            record_history: true,
                        });
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::RestoreMetadataState {
                generation,
                mutation,
            } => {
                // If undoing back to `None`, restore `original_metadata` explicitly so even
                // after an atomic save overwrite the user can still undo metadata edits.
                self.pending_metadata = match mutation {
                    Some(m) => Some(m),
                    None => self
                        .original_metadata
                        .clone()
                        .map(|orig| MetadataMutation::Update(Box::new(orig))),
                };
                self.metadata_revision = self.metadata_revision.wrapping_add(1);
                if let Ok(meta) = self.read_effective_metadata(generation) {
                    self.emit(WorkerEvent::MetadataLoaded {
                        generation,
                        revision: self.metadata_revision,
                        metadata: Box::new(meta),
                    });
                }
            }
            WorkerCommand::ApplyPageOp {
                generation,
                label,
                op,
            } => {
                let before_vec = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                let after_vec = match apply_page_operation(&before_vec, &op) {
                    Ok(b) => b,
                    Err(err) => {
                        self.emit(WorkerEvent::OperationFailed {
                            generation,
                            message: err.to_string(),
                        });
                        return true;
                    }
                };
                match self.reload_document_from_bytes(generation, after_vec.clone()) {
                    Ok(summary) => {
                        self.emit(WorkerEvent::DocumentStructureUpdated {
                            generation,
                            summary,
                            before_bytes: Arc::from(before_vec),
                            after_bytes: Arc::from(after_vec),
                            label,
                            record_history: true,
                        });
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::RestoreDocumentBytes { generation, bytes } => {
                let vec = bytes.to_vec();
                match self.reload_document_from_bytes(generation, vec) {
                    Ok(summary) => {
                        self.emit(WorkerEvent::DocumentStructureUpdated {
                            generation,
                            summary,
                            before_bytes: Arc::clone(&bytes),
                            after_bytes: bytes,
                            label: "Restore Pages".to_string(),
                            record_history: false,
                        });
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::ExtractPagesToFile {
                generation,
                page_indices,
                target_path,
            } => {
                let count = page_indices.len();
                let source_bytes = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                let extracted = match extract_pages(&source_bytes, &page_indices) {
                    Ok(b) => b,
                    Err(err) => {
                        self.emit(WorkerEvent::OperationFailed {
                            generation,
                            message: err.to_string(),
                        });
                        return true;
                    }
                };
                match commit_stage2_atomic(
                    &extracted,
                    &target_path,
                    &Stage2SaveOptions::default(),
                    || {},
                ) {
                    Ok(()) => {
                        self.emit(WorkerEvent::PagesExtracted {
                            generation,
                            path: target_path,
                            page_count: count,
                        });
                    }
                    Err(err) => {
                        self.emit(WorkerEvent::OperationFailed {
                            generation,
                            message: err.to_string(),
                        });
                    }
                }
            }
            WorkerCommand::ListSystemFonts => {
                let families = self.ensure_font_catalog().family_names().to_vec();
                self.emit(WorkerEvent::SystemFontsListed { families });
            }
            WorkerCommand::CommitTextBlock {
                generation,
                label,
                page_index,
                mut member_indices,
                new_text,
                style,
                block_bounds_pt,
                baseline_origin_pt,
                line_height_pt,
                rotation_deg,
                original_was_subset,
                preserve_original_font,
                graveyard_id,
            } => {
                member_indices.sort_unstable();
                member_indices.dedup();

                if let Err(message) = self.ensure_live_page_mut(generation, page_index) {
                    self.emit(WorkerEvent::OperationFailed { generation, message });
                    return true;
                }

                // Step 1: When the user kept the original font family/bold/italic, try reusing
                // the EXACT embedded/document `PdfFont` handle from the lead object first!
                // We verify glyph coverage and read back the attached text so zero characters
                // are ever silently dropped on subset fonts.
                let mut tried_original_result: Option<(
                    Vec<(usize, PdfPageObject<'a>)>,
                    Vec<usize>,
                    Option<usize>,
                )> = None;
                let mut original_aspect_x = 1.0_f32;
                let mut fallback_note_override: Option<String> = None;

                let built_candidates = if let Some(page) = self.live_pages.get(&page_index)
                    && let Some(&lead_idx) = member_indices.first()
                    && let Ok(lead_obj) = page.objects().get(lead_idx)
                {
                    if let Ok(m) = lead_obj.matrix() {
                        let sx = (m.a() * m.a() + m.b() * m.b()).sqrt();
                        let sy = (m.c() * m.c() + m.d() * m.d()).sqrt();
                        if sy > 0.01 && (sx / sy - 1.0).abs() > 0.04 && (sx / sy).is_finite() {
                            original_aspect_x = (sx / sy).clamp(0.5, 2.0);
                        }
                    }

                    if preserve_original_font
                        && let Some(lead_text) = lead_obj.as_text_object()
                    {
                        let orig_font = lead_text.font();
                        let orig_font_name = orig_font.name();
                        let mut can_try_orig = if let Ok(data) = orig_font.data() {
                            match check_font_bytes_glyph_coverage(&data, 0, &new_text) {
                                Some(missing) => {
                                    if !missing.is_empty() {
                                        let sample: String = missing.iter().take(4).collect();
                                        fallback_note_override = Some(format!(
                                            "Original PDF font is missing glyph(s) `{sample}`; matched a full Windows font."
                                        ));
                                    }
                                    missing.is_empty()
                                }
                                // Non-TTF/OTF embedded stream (e.g. Type1/CFF) — inspect PDF
                                // `/Widths` + `/FontDescriptor /CharSet` before allowing reuse!
                                None => true,
                            }
                        } else {
                            !original_was_subset
                        };
                        if can_try_orig
                            && self.active_password.is_none()
                            && let Some(raw_bytes) = self
                                .source_bytes
                                .clone()
                                .or_else(|| self.active_path.as_ref().and_then(|p| std::fs::read(p).ok()))
                            && let Some(missing) = check_page_font_missing_chars(
                                &raw_bytes,
                                page_index,
                                &orig_font_name,
                                &new_text,
                            )
                            && !missing.is_empty()
                        {
                            let sample: String = missing.iter().take(4).collect();
                            fallback_note_override = Some(format!(
                                "Original PDF font is missing glyph(s) `{sample}`; matched a full Windows font."
                            ));
                            can_try_orig = false;
                        }

                        if can_try_orig
                            && let Some((_, doc)) = self.active_doc.as_ref()
                        {
                            build_text_line_objects_with_scale(
                                doc,
                                &orig_font,
                                &new_text,
                                &style,
                                block_bounds_pt,
                                baseline_origin_pt,
                                line_height_pt,
                                rotation_deg,
                                original_aspect_x,
                            )
                            .ok()
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some(mut candidate_lines) = built_candidates
                    && let Some(page_mut) = self.live_pages.get_mut(&page_index)
                {
                    // Attach temporarily to verify PDFium encoded every single character
                    // cleanly using the original font before committing!
                    let expected_lines: Vec<&str> = new_text
                        .split('\n')
                        .map(|l| l.trim_end_matches('\r'))
                        .filter(|l| !l.is_empty())
                        .collect();
                    let mut verified = expected_lines.len() == candidate_lines.len()
                        || (expected_lines.is_empty() && candidate_lines.len() == 1);
                    let mut temp_indices = Vec::with_capacity(candidate_lines.len());
                    for line_obj in candidate_lines.drain(..) {
                        let idx = page_mut.objects().len();
                        if page_mut
                            .objects_mut()
                            .insert_object_at_index(idx, PdfPageObject::Text(line_obj))
                            .is_ok()
                        {
                            temp_indices.push(idx);
                        } else {
                            verified = false;
                            break;
                        }
                    }
                    if verified && !expected_lines.is_empty() {
                        for (&tidx, &expected) in temp_indices.iter().zip(&expected_lines) {
                            let got = page_mut
                                .objects()
                                .get(tidx)
                                .ok()
                                .and_then(|o| o.as_text_object().map(|t| t.text()))
                                .unwrap_or_default();
                            if got.trim() != expected.trim() {
                                verified = false;
                                break;
                            }
                        }
                    }

                    if verified {
                        // Detach verified temp lines, remove original block, then re-insert
                        // cleanly at the original z-order anchor!
                        let mut verified_objs = Vec::with_capacity(temp_indices.len());
                        for &tidx in temp_indices.iter().rev() {
                            if let Ok(obj) = page_mut.objects_mut().remove_object_at_index(tidx) {
                                verified_objs.push(obj);
                            }
                        }
                        verified_objs.reverse();

                        let mut detached_rev = Vec::new();
                        let insert_base = member_indices
                            .first()
                            .copied()
                            .unwrap_or_else(|| page_mut.objects().len());
                        for &idx in member_indices.iter().rev() {
                            if idx < page_mut.objects().len()
                                && let Ok(obj) = page_mut.objects_mut().remove_object_at_index(idx)
                            {
                                detached_rev.push((idx, obj));
                            }
                        }
                        detached_rev.reverse();

                        let clamped_base = insert_base.min(page_mut.objects().len());
                        let mut active_indices = Vec::with_capacity(verified_objs.len());
                        for (offset, obj) in verified_objs.into_iter().enumerate() {
                            let target_idx = (clamped_base + offset).min(page_mut.objects().len());
                            if page_mut
                                .objects_mut()
                                .insert_object_at_index(target_idx, obj)
                                .is_ok()
                            {
                                active_indices.push(target_idx);
                            }
                        }
                        let select = active_indices.first().copied();
                        tried_original_result = Some((detached_rev, active_indices, select));
                    } else {
                        // Cleanly discard temp objects and fall back to matched Windows font.
                        for &tidx in temp_indices.iter().rev() {
                            let _ = page_mut.objects_mut().remove_object_at_index(tidx);
                        }
                    }
                }

                let (res, fallback_reason) = if let Some(ok_tuple) = tried_original_result {
                    (Ok(ok_tuple), None)
                } else {
                    let (font_token, resolved_reason) = match self.resolve_pdfium_font_token(
                        generation,
                        &style,
                        &new_text,
                        original_was_subset,
                    ) {
                        Ok(res) => res,
                        Err(message) => {
                            self.emit(WorkerEvent::OperationFailed { generation, message });
                            return true;
                        }
                    };
                    let built = (|| -> Result<(Vec<(usize, PdfPageObject<'a>)>, Vec<usize>, Option<usize>), String> {
                        let Some((_, doc)) = self.active_doc.as_ref() else {
                            return Err("No document open".to_string());
                        };
                        let new_lines = build_text_line_objects_with_scale(
                            doc,
                            font_token,
                            &new_text,
                            &style,
                            block_bounds_pt,
                            baseline_origin_pt,
                            line_height_pt,
                            rotation_deg,
                            original_aspect_x,
                        )?;
                        let page = self
                            .live_pages
                            .get_mut(&page_index)
                            .ok_or_else(|| "Live page unavailable".to_string())?;

                        // Remove original clustered runs in descending order so indices stay valid.
                        let mut detached_rev = Vec::new();
                        let insert_base = member_indices
                            .first()
                            .copied()
                            .unwrap_or_else(|| page.objects().len());
                        for &idx in member_indices.iter().rev() {
                            if idx < page.objects().len()
                                && let Ok(obj) = page.objects_mut().remove_object_at_index(idx)
                            {
                                detached_rev.push((idx, obj));
                            }
                        }
                        detached_rev.reverse();

                        // Insert replacement lines cleanly at the original block's z-order anchor.
                        let clamped_base = insert_base.min(page.objects().len());
                        let mut active_indices = Vec::with_capacity(new_lines.len());
                        for (offset, line_obj) in new_lines.into_iter().enumerate() {
                            let target_idx = (clamped_base + offset).min(page.objects().len());
                            page.objects_mut()
                                .insert_object_at_index(target_idx, PdfPageObject::Text(line_obj))
                                .map_err(|e| format!("Failed to insert edited text line: {e}"))?;
                            active_indices.push(target_idx);
                        }
                        let select = active_indices.first().copied();
                        Ok((detached_rev, active_indices, select))
                    })();
                    (built, fallback_note_override.or(resolved_reason))
                };

                match res {
                    Ok((orig_entries, active_indices, select)) => {
                        self.dirty_pages.insert(page_index);
                        // Detach original UIDs in descending order matching `orig_entries`.
                        // Unwrap previously-`Added` objects back to their true `Original(_)` UIDs
                        // so double-editing a text block NEVER breaks lossless `lopdf` patching!
                        let mut detached_uids_rev = Vec::with_capacity(orig_entries.len());
                        let mut replaced_orig_uids = Vec::with_capacity(orig_entries.len());
                        for &(idx, _) in orig_entries.iter().rev() {
                            let uid = self.live_obj_uids.remove(&(page_index, idx));
                            self.image_sources.remove(&(page_index, idx));
                            self.object_opacities.remove(&(page_index, idx));
                            self.shift_index_maps_on_remove(page_index, idx);
                            if let Some(u) = uid {
                                detached_uids_rev.push(u);
                                match self.obj_meta.get(&u) {
                                    Some(TrackedObjectMeta::Original(_)) => {
                                        if !replaced_orig_uids.contains(&u) {
                                            replaced_orig_uids.push(u);
                                        }
                                    }
                                    Some(TrackedObjectMeta::Added {
                                        replaced_orig_uids: prev,
                                        ..
                                    }) => {
                                        for &pu in prev {
                                            if !replaced_orig_uids.contains(&pu) {
                                                replaced_orig_uids.push(pu);
                                            }
                                        }
                                    }
                                    None => {}
                                }
                            } else {
                                detached_uids_rev.push(0);
                            }
                        }
                        detached_uids_rev.reverse();
                        replaced_orig_uids.reverse();
                        let lead_matrix = active_indices
                            .first()
                            .and_then(|&li| self.live_pages.get(&page_index)?.objects().get(li).ok())
                            .and_then(|o| o.matrix().ok())
                            .map(|m| AffineMatrix::new(m.a(), m.b(), m.c(), m.d(), m.e(), m.f()))
                            .unwrap_or(AffineMatrix::IDENTITY);
                        for (offset, &tidx) in active_indices.iter().enumerate() {
                            self.shift_index_maps_on_insert(page_index, tidx);
                            let uid = self.alloc_obj_uid();
                            let meta = if offset == 0 {
                                TrackedObjectMeta::Added {
                                    is_image: false,
                                    replaced_orig_uids: replaced_orig_uids.clone(),
                                    text_payload: Some(PatchedTextPayload {
                                        text: new_text.clone(),
                                        style: style.clone(),
                                        baseline_pt: baseline_origin_pt,
                                        bounds_pt: block_bounds_pt,
                                        line_height_pt,
                                        rotation_deg,
                                        aspect_x: original_aspect_x,
                                        preserve_original_font,
                                        orig_matrix_at_commit: lead_matrix,
                                    }),
                                }
                            } else {
                                TrackedObjectMeta::Added {
                                    is_image: false,
                                    replaced_orig_uids: Vec::new(),
                                    text_payload: None,
                                }
                            };
                            self.obj_meta.insert(uid, meta);
                            self.live_obj_uids.insert((page_index, tidx), uid);
                        }
                        self.graveyard.insert(
                            graveyard_id,
                            DetachedEntry::TextGroup {
                                inactive: orig_entries,
                                inactive_uids: detached_uids_rev,
                                active_indices,
                                active_is_new: true,
                            },
                        );
                        self.emit(WorkerEvent::TextBlockCommitted {
                            generation,
                            label,
                            page_index,
                            graveyard_id,
                            is_new_box: false,
                            fallback_reason,
                            record_history: true,
                        });
                        self.emit_page_mutated(generation, page_index, select);
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::AddTextBlock {
                generation,
                page_index,
                text,
                style,
                origin_pt,
                graveyard_id,
            } => {
                let (font_token, fallback_reason) =
                    match self.resolve_pdfium_font_token(generation, &style, &text, false) {
                        Ok(res) => res,
                        Err(message) => {
                            self.emit(WorkerEvent::OperationFailed { generation, message });
                            return true;
                        }
                    };
                if let Err(message) = self.ensure_live_page_mut(generation, page_index) {
                    self.emit(WorkerEvent::OperationFailed { generation, message });
                    return true;
                }
                let size = style.font_size_pt.max(4.0);
                let line_height = size * 1.25;
                let max_line_w = text
                    .lines()
                    .map(|l| estimate_text_width_pt(l, size, style.bold))
                    .fold(40.0_f32, f32::max);
                let bounds = PdfRectPt::new(
                    origin_pt.x,
                    origin_pt.y - size * 0.25,
                    origin_pt.x + max_line_w,
                    origin_pt.y + size,
                );

                let res = (|| -> Result<(Vec<usize>, Option<usize>), String> {
                    let Some((_, doc)) = self.active_doc.as_ref() else {
                        return Err("No document open".to_string());
                    };
                    let new_lines = build_text_line_objects(
                        doc,
                        font_token,
                        &text,
                        &style,
                        bounds,
                        origin_pt,
                        line_height,
                        0.0,
                    )?;
                    let page = self
                        .live_pages
                        .get_mut(&page_index)
                        .ok_or_else(|| "Live page unavailable".to_string())?;
                    let mut active_indices = Vec::with_capacity(new_lines.len());
                    for line_obj in new_lines {
                        let idx = page.objects().len();
                        page.objects_mut()
                            .insert_object_at_index(idx, PdfPageObject::Text(line_obj))
                            .map_err(|e| format!("Failed to add text box: {e}"))?;
                        active_indices.push(idx);
                    }
                    let select = active_indices.first().copied();
                    Ok((active_indices, select))
                })();

                match res {
                    Ok((active_indices, select)) => {
                        self.dirty_pages.insert(page_index);
                        let lead_matrix = active_indices
                            .first()
                            .and_then(|&li| self.live_pages.get(&page_index)?.objects().get(li).ok())
                            .and_then(|o| o.matrix().ok())
                            .map(|m| AffineMatrix::new(m.a(), m.b(), m.c(), m.d(), m.e(), m.f()))
                            .unwrap_or(AffineMatrix::IDENTITY);
                        for (offset, &tidx) in active_indices.iter().enumerate() {
                            self.shift_index_maps_on_insert(page_index, tidx);
                            let uid = self.alloc_obj_uid();
                            let meta = if offset == 0 {
                                TrackedObjectMeta::Added {
                                    is_image: false,
                                    replaced_orig_uids: Vec::new(),
                                    text_payload: Some(PatchedTextPayload {
                                        text: text.clone(),
                                        style: style.clone(),
                                        baseline_pt: origin_pt,
                                        bounds_pt: bounds,
                                        line_height_pt: line_height,
                                        rotation_deg: 0.0,
                                        aspect_x: 1.0,
                                        preserve_original_font: false,
                                        orig_matrix_at_commit: lead_matrix,
                                    }),
                                }
                            } else {
                                TrackedObjectMeta::Added {
                                    is_image: false,
                                    replaced_orig_uids: Vec::new(),
                                    text_payload: None,
                                }
                            };
                            self.obj_meta.insert(uid, meta);
                            self.live_obj_uids.insert((page_index, tidx), uid);
                        }
                        self.graveyard.insert(
                            graveyard_id,
                            DetachedEntry::TextGroup {
                                inactive: Vec::new(),
                                inactive_uids: Vec::new(),
                                active_indices,
                                active_is_new: true,
                            },
                        );
                        self.emit(WorkerEvent::TextBlockCommitted {
                            generation,
                            label: "Add Text".to_string(),
                            page_index,
                            graveyard_id,
                            is_new_box: true,
                            fallback_reason,
                            record_history: true,
                        });
                        self.emit_page_mutated(generation, page_index, select);
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::SwapTextGroup {
                generation,
                page_index,
                graveyard_id,
                to_new,
            } => {
                let Some(entry) = self.graveyard.remove(&graveyard_id) else {
                    self.emit(WorkerEvent::OperationFailed {
                        generation,
                        message: "Cannot undo/redo this text change after reloading or overwriting the document."
                            .to_string(),
                    });
                    return true;
                };
                let DetachedEntry::TextGroup {
                    inactive,
                    inactive_uids,
                    active_indices,
                    active_is_new,
                } = entry
                else {
                    self.graveyard.insert(graveyard_id, entry);
                    return true;
                };
                if active_is_new == to_new {
                    self.graveyard.insert(
                        graveyard_id,
                        DetachedEntry::TextGroup {
                            inactive,
                            inactive_uids,
                            active_indices,
                            active_is_new,
                        },
                    );
                    return true;
                }

                let mut sorted_active_for_uids = active_indices.clone();
                sorted_active_for_uids.sort_unstable();
                let mut detached_order_indices: Vec<usize> = Vec::new();
                let mut restored_order_pairs: Vec<(usize, u64)> = inactive
                    .iter()
                    .enumerate()
                    .map(|(i, (idx, _))| (*idx, inactive_uids.get(i).copied().unwrap_or(0)))
                    .collect();
                restored_order_pairs.sort_by_key(|(idx, _)| *idx);

                let res = self
                    .ensure_live_page_mut(generation, page_index)
                    .and_then(|page| {
                        // Detach current active indices (descending).
                        let mut newly_detached_rev = Vec::new();
                        for &idx in sorted_active_for_uids.iter().rev() {
                            if idx < page.objects().len()
                                && let Ok(obj) = page.objects_mut().remove_object_at_index(idx)
                            {
                                detached_order_indices.push(idx);
                                newly_detached_rev.push((idx, obj));
                            }
                        }
                        newly_detached_rev.reverse();

                        // Re-attach previously inactive objects (ascending).
                        let mut sorted_in = inactive;
                        sorted_in.sort_by_key(|(idx, _)| *idx);
                        let mut new_active = Vec::with_capacity(sorted_in.len());
                        for (idx, obj) in sorted_in {
                            let clamped = idx.min(page.objects().len());
                            page.objects_mut()
                                .insert_object_at_index(clamped, obj)
                                .map_err(|e| format!("Failed to restore text object: {e}"))?;
                            new_active.push(clamped);
                        }
                        Ok((newly_detached_rev, new_active))
                    });

                match res {
                    Ok((newly_detached, new_active)) => {
                        self.dirty_pages.insert(page_index);
                        let mut newly_detached_uids_rev = Vec::with_capacity(detached_order_indices.len());
                        for idx in detached_order_indices {
                            let uid = self.live_obj_uids.remove(&(page_index, idx));
                            self.image_sources.remove(&(page_index, idx));
                            self.object_opacities.remove(&(page_index, idx));
                            self.shift_index_maps_on_remove(page_index, idx);
                            newly_detached_uids_rev.push(uid.unwrap_or(0));
                        }
                        newly_detached_uids_rev.reverse();
                        for (&clamped, (_, restored_uid)) in new_active.iter().zip(restored_order_pairs.into_iter()) {
                            self.shift_index_maps_on_insert(page_index, clamped);
                            if restored_uid != 0 {
                                self.live_obj_uids.insert((page_index, clamped), restored_uid);
                            }
                        }
                        let select = new_active.first().copied();
                        self.graveyard.insert(
                            graveyard_id,
                            DetachedEntry::TextGroup {
                                inactive: newly_detached,
                                inactive_uids: newly_detached_uids_rev,
                                active_indices: new_active,
                                active_is_new: to_new,
                            },
                        );
                        self.emit_page_mutated(generation, page_index, select);
                    }
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                    }
                }
            }
            WorkerCommand::InspectFormFields { generation } => {
                match self
                    .snapshot_document_bytes(generation)
                    .and_then(|bytes| inspect_form_fields(&bytes).map_err(|e| e.to_string()))
                {
                    Ok(fields) => self.emit(WorkerEvent::FormFieldsInspected { generation, fields }),
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::ApplyFormValues {
                generation,
                updates,
            } => {
                let before = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                match apply_form_values(&before, &updates)
                    .map_err(|e| e.to_string())
                    .and_then(|after| {
                        self.reload_document_from_bytes(generation, after.clone())
                            .map(|summary| (summary, after))
                    }) {
                    Ok((summary, after)) => {
                        self.emit(WorkerEvent::DocumentStructureUpdated {
                            generation,
                            summary,
                            before_bytes: Arc::from(before),
                            after_bytes: Arc::from(after),
                            label: "Fill Form".to_string(),
                            record_history: true,
                        });
                    }
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::FlattenForms { generation } => {
                let before = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                match flatten_acroforms(&before)
                    .map_err(|e| e.to_string())
                    .and_then(|after| {
                        self.reload_document_from_bytes(generation, after.clone())
                            .map(|summary| (summary, after))
                    }) {
                    Ok((summary, after)) => {
                        self.emit(WorkerEvent::DocumentStructureUpdated {
                            generation,
                            summary,
                            before_bytes: Arc::from(before),
                            after_bytes: Arc::from(after),
                            label: "Flatten Form".to_string(),
                            record_history: true,
                        });
                    }
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::AddAnnotation {
                generation,
                label,
                annotation,
            } => {
                let before = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                match add_annotation_to_bytes(&before, &annotation)
                    .map_err(|e| e.to_string())
                    .and_then(|after| {
                        self.reload_document_from_bytes(generation, after.clone())
                            .map(|summary| (summary, after))
                    }) {
                    Ok((summary, after)) => {
                        self.emit(WorkerEvent::DocumentStructureUpdated {
                            generation,
                            summary,
                            before_bytes: Arc::from(before),
                            after_bytes: Arc::from(after),
                            label,
                            record_history: true,
                        });
                    }
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::ApplyRedactions { generation, marks } => {
                let before = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                match apply_redactions(&before, &marks)
                    .map_err(|e| e.to_string())
                    .and_then(|(after, red_summary)| {
                        self.reload_document_from_bytes(generation, after.clone())
                            .map(|summary| (summary, after, red_summary))
                    }) {
                    Ok((summary, after, red_summary)) => {
                        self.emit(WorkerEvent::RedactionsApplied {
                            generation,
                            summary: red_summary,
                        });
                        self.emit(WorkerEvent::DocumentStructureUpdated {
                            generation,
                            summary,
                            before_bytes: Arc::from(before),
                            after_bytes: Arc::from(after),
                            label: "Apply Redactions".to_string(),
                            record_history: true,
                        });
                    }
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::RunOcr {
                generation,
                page_indices,
            } => {
                let before = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                let mut current_bytes = before.clone();
                let mut words_found = 0usize;
                let mut pages_done = 0usize;

                for page_index in page_indices {
                    let render_info = {
                        let Some((doc_gen, doc)) = self.active_doc.as_ref() else {
                            self.emit(WorkerEvent::OperationFailed {
                                generation,
                                message: "No document open".to_string(),
                            });
                            return true;
                        };
                        if *doc_gen != generation {
                            return true;
                        }
                        let Ok(pidx) = i32::try_from(page_index) else {
                            continue;
                        };
                        let Ok(page) = doc.pages().get(pidx) else {
                            continue;
                        };
                        let (crop, _) = read_page_crop_and_rotation(&page);
                        let aspect = crop.width().max(1.0) / crop.height().max(1.0);
                        let (rw, rh) = if aspect >= 1.0 {
                            (1800_u32, (1800.0 / aspect).round().max(64.0) as u32)
                        } else {
                            ((1800.0 * aspect).round().max(64.0) as u32, 1800_u32)
                        };
                        let task = RenderTask {
                            generation,
                            page_index,
                            width_px: rw,
                            height_px: rh,
                            kind: RenderKind::Page,
                            render_id: 0,
                        };
                        render_page_handle(&page, &task).map(|rgba| (rgba, rw, rh, crop))
                    };

                    let (rgba, rw, rh, crop) = match render_info {
                        Ok(v) => v,
                        Err(message) => {
                            self.emit(WorkerEvent::OperationFailed { generation, message });
                            return true;
                        }
                    };
                    let words = match run_windows_ocr_rgba(&rgba, rw, rh, crop) {
                        Ok(w) => w,
                        Err(err) => {
                            self.emit(WorkerEvent::OperationFailed {
                                generation,
                                message: err.to_string(),
                            });
                            return true;
                        }
                    };
                    words_found += words.len();
                    current_bytes = match embed_invisible_ocr_layer(&current_bytes, page_index, &words) {
                        Ok(b) => b,
                        Err(err) => {
                            self.emit(WorkerEvent::OperationFailed {
                                generation,
                                message: err.to_string(),
                            });
                            return true;
                        }
                    };
                    pages_done += 1;
                }

                match self.reload_document_from_bytes(generation, current_bytes.clone()) {
                    Ok(summary) => {
                        self.emit(WorkerEvent::OcrCompleted {
                            generation,
                            pages_processed: pages_done,
                            words_found,
                        });
                        self.emit(WorkerEvent::DocumentStructureUpdated {
                            generation,
                            summary,
                            before_bytes: Arc::from(before),
                            after_bytes: Arc::from(current_bytes),
                            label: format!("OCR ({words_found} words)"),
                            record_history: true,
                        });
                    }
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::LoadNavigation { generation } => {
                let raw_bytes = if self.active_password.is_none() {
                    self.source_bytes.clone().or_else(|| {
                        self.active_path
                            .as_ref()
                            .and_then(|p| std::fs::read(p).ok())
                    })
                } else {
                    self.snapshot_document_bytes(generation).ok()
                };
                let page_count = self
                    .active_doc
                    .as_ref()
                    .map(|(_, doc)| usize::try_from(doc.pages().len()).unwrap_or(0))
                    .unwrap_or(0);
                let (bookmarks, page_labels) = if let Some(bytes) = raw_bytes {
                    (
                        extract_bookmarks(&bytes),
                        resolve_page_labels(&bytes, page_count),
                    )
                } else {
                    (
                        Vec::new(),
                        (1..=page_count).map(|i| i.to_string()).collect(),
                    )
                };
                self.emit(WorkerEvent::NavigationLoaded {
                    generation,
                    bookmarks,
                    page_labels,
                });
            }
            WorkerCommand::SearchDocument {
                generation,
                query,
                case_sensitive,
            } => {
                let trimmed = query.trim().to_string();
                if trimmed.is_empty() {
                    self.emit(WorkerEvent::SearchResults {
                        generation,
                        query,
                        hits: Vec::new(),
                    });
                    return true;
                }
                let Some((doc_gen, doc)) = self.active_doc.as_ref() else {
                    return true;
                };
                if *doc_gen != generation {
                    return true;
                }
                let page_count = usize::try_from(doc.pages().len()).unwrap_or(0);
                let opts = PdfSearchOptions::new().match_case(case_sensitive);
                let mut hits = Vec::new();
                const MAX_HITS: usize = 500;

                for page_index in 0..page_count {
                    if hits.len() >= MAX_HITS {
                        break;
                    }
                    let page_text_res = if let Some(live_page) = self.live_pages.get(&page_index) {
                        live_page.text().ok().map(|pt| {
                            let full = pt.all();
                            let matches = collect_pdf_search_matches(&pt, &trimmed, &opts, MAX_HITS - hits.len());
                            (full, matches)
                        })
                    } else if let Ok(pidx) = i32::try_from(page_index)
                        && let Ok(page) = doc.pages().get(pidx)
                    {
                        page.text().ok().map(|pt| {
                            let full = pt.all();
                            let matches = collect_pdf_search_matches(&pt, &trimmed, &opts, MAX_HITS - hits.len());
                            (full, matches)
                        })
                    } else {
                        None
                    };
                    if let Some((full_text, matches)) = page_text_res {
                        for (match_text, rects_pt) in matches {
                            let needle = if case_sensitive {
                                match_text.clone()
                            } else {
                                match_text.to_ascii_lowercase()
                            };
                            let hay = if case_sensitive {
                                full_text.clone()
                            } else {
                                full_text.to_ascii_lowercase()
                            };
                            let snippet = hay
                                .find(&needle)
                                .map(|b| make_search_snippet(&full_text, b, b + needle.len()))
                                .unwrap_or_else(|| match_text.clone());
                            hits.push(SearchHit {
                                page_index,
                                match_text,
                                snippet,
                                rects_pt,
                            });
                        }
                    }
                }
                self.emit(WorkerEvent::SearchResults {
                    generation,
                    query,
                    hits,
                });
            }
            WorkerCommand::ExtractPageText {
                generation,
                page_index,
            } => {
                let text = if let Some(live_page) = self.live_pages.get(&page_index) {
                    live_page.text().map(|t| t.all()).unwrap_or_default()
                } else if let Some((doc_gen, doc)) = self.active_doc.as_ref()
                    && *doc_gen == generation
                    && let Ok(pidx) = i32::try_from(page_index)
                    && let Ok(page) = doc.pages().get(pidx)
                {
                    page.text().map(|t| t.all()).unwrap_or_default()
                } else {
                    String::new()
                };
                self.emit(WorkerEvent::PageTextExtracted {
                    generation,
                    page_index,
                    text,
                });
            }
            WorkerCommand::SnapshotBytes {
                generation,
                request_id,
            } => match self.snapshot_document_bytes(generation) {
                Ok(bytes) => {
                    self.emit(WorkerEvent::BytesSnapshotted {
                        generation,
                        request_id,
                        bytes: Arc::from(bytes),
                    });
                }
                Err(message) => {
                    self.emit(WorkerEvent::OperationFailed { generation, message });
                }
            },
            WorkerCommand::InspectPhase7 { generation } => {
                let raw_bytes = if self.active_password.is_none() {
                    self.source_bytes.clone().or_else(|| {
                        self.active_path
                            .as_ref()
                            .and_then(|p| std::fs::read(p).ok())
                    })
                } else {
                    self.snapshot_document_bytes(generation).ok()
                };
                if let Some(bytes) = raw_bytes {
                    self.emit(WorkerEvent::Phase7Inspected {
                        generation,
                        security: inspect_security(&bytes),
                        layers: inspect_layers(&bytes),
                        attachments: list_attachments(&bytes),
                        signatures: inspect_digital_signatures(&bytes),
                    });
                } else {
                    self.emit(WorkerEvent::OperationFailed {
                        generation,
                        message: "Could not read document bytes for security inspection.".to_string(),
                    });
                }
            }
            WorkerCommand::ToggleLayer {
                generation,
                layer_id,
                visible,
            } => {
                let before = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                match set_layer_visibility(&before, layer_id, visible)
                    .map_err(|e| e.to_string())
                    .and_then(|after| {
                        self.reload_document_from_bytes(generation, after.clone())
                            .map(|summary| (summary, after))
                    }) {
                    Ok((summary, after)) => {
                        self.emit(WorkerEvent::DocumentStructureUpdated {
                            generation,
                            summary,
                            before_bytes: Arc::from(before),
                            after_bytes: Arc::from(after.clone()),
                            label: "Toggle Layer".to_string(),
                            record_history: true,
                        });
                        self.emit(WorkerEvent::Phase7Inspected {
                            generation,
                            security: inspect_security(&after),
                            layers: inspect_layers(&after),
                            attachments: list_attachments(&after),
                            signatures: inspect_digital_signatures(&after),
                        });
                    }
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::AddAttachment {
                generation,
                name,
                data,
                description,
            } => {
                let before = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                match add_attachment(&before, &name, &data, description.as_deref())
                    .map_err(|e| e.to_string())
                    .and_then(|after| {
                        self.reload_document_from_bytes(generation, after.clone())
                            .map(|summary| (summary, after))
                    }) {
                    Ok((summary, after)) => {
                        self.emit(WorkerEvent::DocumentStructureUpdated {
                            generation,
                            summary,
                            before_bytes: Arc::from(before),
                            after_bytes: Arc::from(after.clone()),
                            label: format!("Attach `{name}`"),
                            record_history: true,
                        });
                        self.emit(WorkerEvent::Phase7Inspected {
                            generation,
                            security: inspect_security(&after),
                            layers: inspect_layers(&after),
                            attachments: list_attachments(&after),
                            signatures: inspect_digital_signatures(&after),
                        });
                    }
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::DeleteAttachment { generation, name } => {
                let before = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                match delete_attachment(&before, &name)
                    .map_err(|e| e.to_string())
                    .and_then(|after| {
                        self.reload_document_from_bytes(generation, after.clone())
                            .map(|summary| (summary, after))
                    }) {
                    Ok((summary, after)) => {
                        self.emit(WorkerEvent::DocumentStructureUpdated {
                            generation,
                            summary,
                            before_bytes: Arc::from(before),
                            after_bytes: Arc::from(after.clone()),
                            label: format!("Remove attachment `{name}`"),
                            record_history: true,
                        });
                        self.emit(WorkerEvent::Phase7Inspected {
                            generation,
                            security: inspect_security(&after),
                            layers: inspect_layers(&after),
                            attachments: list_attachments(&after),
                            signatures: inspect_digital_signatures(&after),
                        });
                    }
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::ExtractAttachment {
                generation,
                name,
                target_path,
            } => {
                let res = self
                    .snapshot_document_bytes(generation)
                    .and_then(|b| extract_attachment(&b, &name).map_err(|e| e.to_string()))
                    .and_then(|data| std::fs::write(&target_path, data).map_err(|e| e.to_string()));
                match res {
                    Ok(()) => self.emit(WorkerEvent::AttachmentExtracted {
                        generation,
                        name,
                        path: target_path,
                    }),
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::ApplySecurity {
                generation,
                settings,
            } => {
                let before = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                let cur_pw = self.active_password.clone();
                let new_pw = if !settings.owner_password.is_empty() {
                    Some(settings.owner_password.clone())
                } else {
                    Some(settings.user_password.clone())
                };
                match apply_security_settings(&before, cur_pw.as_deref(), &settings)
                    .map_err(|e| e.to_string())
                {
                    Ok(after) => {
                        self.active_password = new_pw;
                        match self.reload_document_from_bytes(generation, after.clone()) {
                            Ok(summary) => {
                                self.emit(WorkerEvent::DocumentStructureUpdated {
                                    generation,
                                    summary,
                                    before_bytes: Arc::from(before),
                                    after_bytes: Arc::from(after.clone()),
                                    label: "Protect PDF".to_string(),
                                    record_history: true,
                                });
                                self.emit(WorkerEvent::Phase7Inspected {
                                    generation,
                                    security: inspect_security(&after),
                                    layers: inspect_layers(&after),
                                    attachments: list_attachments(&after),
                                    signatures: inspect_digital_signatures(&after),
                                });
                            }
                            Err(message) => {
                                self.emit(WorkerEvent::OperationFailed { generation, message });
                            }
                        }
                    }
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::RemoveSecurity {
                generation,
                password,
            } => {
                let before = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                match remove_security(&before, &password).map_err(|e| e.to_string()) {
                    Ok(after) => {
                        self.active_password = None;
                        match self.reload_document_from_bytes(generation, after.clone()) {
                            Ok(summary) => {
                                self.emit(WorkerEvent::DocumentStructureUpdated {
                                    generation,
                                    summary,
                                    before_bytes: Arc::from(before),
                                    after_bytes: Arc::from(after.clone()),
                                    label: "Remove Security".to_string(),
                                    record_history: true,
                                });
                                self.emit(WorkerEvent::Phase7Inspected {
                                    generation,
                                    security: inspect_security(&after),
                                    layers: inspect_layers(&after),
                                    attachments: list_attachments(&after),
                                    signatures: inspect_digital_signatures(&after),
                                });
                            }
                            Err(message) => {
                                self.emit(WorkerEvent::OperationFailed { generation, message });
                            }
                        }
                    }
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::ScanAndRedactPatterns {
                generation,
                patterns,
                custom_words,
                fill_rgb,
            } => {
                let before = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                let (marks, matched_terms) = {
                    let Some((doc_gen, doc)) = self.active_doc.as_ref() else {
                        return true;
                    };
                    if *doc_gen != generation {
                        return true;
                    }
                    let page_count = usize::try_from(doc.pages().len()).unwrap_or(0);
                    let opts = PdfSearchOptions::new().match_case(false);
                    let mut marks = Vec::new();
                    let mut terms: Vec<String> = Vec::new();
                    for page_index in 0..page_count {
                        let Ok(pidx) = i32::try_from(page_index) else {
                            continue;
                        };
                        let Ok(page) = doc.pages().get(pidx) else {
                            continue;
                        };
                        let Ok(pt) = page.text() else {
                            continue;
                        };
                        let full = pt.all();
                        let found = find_sensitive_terms(&full, &patterns, &custom_words);
                        for (term, _) in found {
                            if !terms.contains(&term) {
                                terms.push(term.clone());
                            }
                            for (_, rects) in collect_pdf_search_matches(&pt, &term, &opts, 200) {
                                for r in rects {
                                    marks.push(RedactionMark {
                                        page_index,
                                        rect_pt: r,
                                        fill_rgb,
                                        label: Some("REDACTED".to_string()),
                                    });
                                }
                            }
                        }
                    }
                    (marks, terms)
                };
                if marks.is_empty() {
                    self.emit(WorkerEvent::BatchRedactionCompleted {
                        generation,
                        summary: RedactionSummary::default(),
                        report: RedactionVerificationReport {
                            total_checked: 0,
                            leaked_terms: Vec::new(),
                        },
                    });
                    return true;
                }
                match apply_redactions(&before, &marks)
                    .map_err(|e| e.to_string())
                    .and_then(|(after, summary)| {
                        let report = verify_terms_absent(&after, &matched_terms);
                        self.reload_document_from_bytes(generation, after.clone())
                            .map(|doc_sum| (doc_sum, after, summary, report))
                    }) {
                    Ok((doc_sum, after, summary, report)) => {
                        self.emit(WorkerEvent::BatchRedactionCompleted {
                            generation,
                            summary,
                            report,
                        });
                        self.emit(WorkerEvent::DocumentStructureUpdated {
                            generation,
                            summary: doc_sum,
                            before_bytes: Arc::from(before),
                            after_bytes: Arc::from(after),
                            label: "Batch Redact".to_string(),
                            record_history: true,
                        });
                    }
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::InspectPhase8 { generation } => {
                if let Ok(bytes) = self.snapshot_document_bytes(generation) {
                    self.emit(WorkerEvent::Phase8Inspected {
                        generation,
                        links: list_links(&bytes),
                        comments: list_comments(&bytes),
                    });
                }
            }
            WorkerCommand::ApplyWatermark { generation, opts } => {
                self.run_phase8_mutation(generation, "Apply Watermark", |b| {
                    apply_watermark(b, &opts).map_err(|e| e.to_string())
                });
            }
            WorkerCommand::ApplyBackground {
                generation,
                rgb,
                page_range,
            } => {
                self.run_phase8_mutation(generation, "Apply Background", |b| {
                    apply_background_color(b, rgb, &page_range).map_err(|e| e.to_string())
                });
            }
            WorkerCommand::ApplyHeadersFooters { generation, opts } => {
                self.run_phase8_mutation(generation, "Apply Headers / Footers", |b| {
                    apply_headers_footers(b, &opts).map_err(|e| e.to_string())
                });
            }
            WorkerCommand::ApplyBates { generation, opts } => {
                self.run_phase8_mutation(generation, "Apply Bates Numbering", |b| {
                    apply_bates_numbering(b, &opts).map_err(|e| e.to_string())
                });
            }
            WorkerCommand::AddLink {
                generation,
                page_index,
                rect_pt,
                target,
            } => {
                self.run_phase8_mutation(generation, "Add Link", |b| {
                    add_link(b, page_index, rect_pt, &target).map_err(|e| e.to_string())
                });
            }
            WorkerCommand::DeleteLink {
                generation,
                annot_id,
            } => {
                self.run_phase8_mutation(generation, "Delete Link", |b| {
                    delete_link(b, annot_id).map_err(|e| e.to_string())
                });
            }
            WorkerCommand::AddStamp {
                generation,
                page_index,
                rect_pt,
                label,
                color_rgb,
                include_date,
            } => {
                self.run_phase8_mutation(generation, "Add Stamp", |b| {
                    add_stamp_annotation(b, page_index, rect_pt, &label, color_rgb, include_date)
                        .map_err(|e| e.to_string())
                });
            }
            WorkerCommand::ExportXfdf {
                generation,
                target_path,
            } => {
                let res = self
                    .snapshot_document_bytes(generation)
                    .map(|b| export_xfdf(&b))
                    .and_then(|xml| std::fs::write(&target_path, xml).map_err(|e| e.to_string()));
                match res {
                    Ok(()) => self.emit(WorkerEvent::XfdfExported {
                        generation,
                        path: target_path,
                    }),
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::ImportXfdf { generation, xml } => {
                let before = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                match import_xfdf(&before, &xml)
                    .map_err(|e| e.to_string())
                    .and_then(|(after, count)| {
                        self.reload_document_from_bytes(generation, after.clone())
                            .map(|summary| (summary, after, count))
                    }) {
                    Ok((summary, after, count)) => {
                        self.emit(WorkerEvent::DocumentStructureUpdated {
                            generation,
                            summary,
                            before_bytes: Arc::from(before),
                            after_bytes: Arc::from(after.clone()),
                            label: format!("Import {count} XFDF Comment(s)"),
                            record_history: true,
                        });
                        self.emit(WorkerEvent::XfdfImported { generation, count });
                        self.emit(WorkerEvent::Phase8Inspected {
                            generation,
                            links: list_links(&after),
                            comments: list_comments(&after),
                        });
                    }
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::CompareWithFile {
                generation,
                other_path,
            } => {
                let before = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                let other_bytes = match std::fs::read(&other_path) {
                    Ok(b) => b,
                    Err(e) => {
                        self.emit(WorkerEvent::OperationFailed {
                            generation,
                            message: format!("Failed to read comparison PDF: {e}"),
                        });
                        return true;
                    }
                };
                let mut report = compare_pdf_text(&before, &other_bytes);
                let overlap = report.pages_a.min(report.pages_b).min(12);
                if overlap > 0
                    && let Some((doc_gen, active_doc)) = self.active_doc.as_ref()
                    && *doc_gen == generation
                    && let Ok(other_doc) = self.pdfium.load_pdf_from_byte_slice(&other_bytes, None)
                {
                    let mut visual = Vec::with_capacity(overlap);
                    for idx in 0..overlap {
                        let Ok(pidx) = i32::try_from(idx) else {
                            break;
                        };
                        let (Ok(pa), Ok(pb)) = (active_doc.pages().get(pidx), other_doc.pages().get(pidx)) else {
                            break;
                        };
                        let task = RenderTask {
                            generation,
                            page_index: idx,
                            width_px: 200,
                            height_px: 260,
                            kind: RenderKind::Thumbnail,
                            render_id: 0,
                        };
                        if let (Ok(ra), Ok(rb)) = (render_page_handle(&pa, &task), render_page_handle(&pb, &task))
                            && let (Some(ia), Some(ib)) = (
                                RgbaImage::from_raw(200, 260, ra),
                                RgbaImage::from_raw(200, 260, rb),
                            )
                        {
                            visual.push(compute_visual_diff_percent(&ia, &ib, 12));
                        }
                    }
                    report.visual_changed_pct = visual;
                }
                self.emit(WorkerEvent::ComparisonCompleted { generation, report });
            }
            WorkerCommand::PrintDocument {
                generation,
                settings,
                export_only_path,
            } => {
                let bytes = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                match build_print_ready_pdf(&bytes, &settings).map_err(|e| e.to_string()) {
                    Ok(out_bytes) => {
                        let (target, send_to_printer) = match export_only_path {
                            Some(p) => (p, false),
                            None => (
                                std::env::temp_dir().join(format!("repdf_print_{generation}.pdf")),
                                true,
                            ),
                        };
                        let tmp = target.with_extension("repdf.tmp");
                        let write_res = std::fs::write(&tmp, &out_bytes)
                            .and_then(|()| std::fs::rename(&tmp, &target))
                            .map_err(|e| format!("Failed to write print PDF: {e}"));
                        match write_res {
                            Ok(()) => {
                                if send_to_printer
                                    && let Err(err) = open_windows_print_dialog(&target)
                                {
                                    self.emit(WorkerEvent::OperationFailed {
                                        generation,
                                        message: format!("Failed to open Windows print dialog: {err}"),
                                    });
                                    return true;
                                }
                                self.emit(WorkerEvent::PrintReadySaved {
                                    generation,
                                    path: target,
                                    sent_to_printer: send_to_printer,
                                });
                            }
                            Err(message) => {
                                let _ = std::fs::remove_file(&tmp);
                                self.emit(WorkerEvent::OperationFailed { generation, message });
                            }
                        }
                    }
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::InspectPhase9 { generation } => {
                if let Ok(bytes) = self.snapshot_document_bytes(generation) {
                    let fields = inspect_form_fields(&bytes).unwrap_or_default();
                    let meta = inspect_authored_field_meta(&bytes);
                    self.emit(WorkerEvent::Phase9FormsInspected {
                        generation,
                        fields,
                        meta,
                    });
                }
            }
            WorkerCommand::AddFormField { generation, spec } => {
                self.run_phase9_form_mutation(generation, &format!("Add Field `{}`", spec.name), |b| {
                    add_form_field(b, &spec).map_err(|e| e.to_string())
                });
            }
            WorkerCommand::UpdateFormField {
                generation,
                name,
                new_rect_pt,
                tooltip,
                calc_formula,
                options,
                read_only,
            } => {
                self.run_phase9_form_mutation(generation, &format!("Edit Field `{name}`"), |b| {
                    update_form_field(
                        b,
                        &name,
                        new_rect_pt,
                        tooltip.as_deref(),
                        calc_formula.as_deref(),
                        options.as_deref(),
                        read_only,
                    )
                    .map_err(|e| e.to_string())
                });
            }
            WorkerCommand::DeleteFormField { generation, name } => {
                self.run_phase9_form_mutation(generation, &format!("Delete Field `{name}`"), |b| {
                    delete_form_field(b, &name).map_err(|e| e.to_string())
                });
            }
            WorkerCommand::ClearFormFields { generation } => {
                self.run_phase9_form_mutation(generation, "Clear Form", |b| {
                    clear_form_values(b).map_err(|e| e.to_string())
                });
            }
            WorkerCommand::RecalculateFormFields { generation } => {
                self.run_phase9_form_mutation(generation, "Recalculate Form", |b| {
                    recalculate_form_fields(b)
                        .map(|(out, _)| out)
                        .map_err(|e| e.to_string())
                });
            }
            WorkerCommand::RunOcrPreview {
                generation,
                page_indices,
                preprocess,
            } => {
                let mut words_out = Vec::new();
                let mut skews = Vec::new();
                let res: Result<(), String> = (|| {
                    let Some((doc_gen, doc)) = self.active_doc.as_ref() else {
                        return Err("No active document.".to_string());
                    };
                    if *doc_gen != generation {
                        return Ok(());
                    }
                    for page_index in page_indices {
                        let Ok(pidx) = i32::try_from(page_index) else {
                            continue;
                        };
                        let Ok(page) = doc.pages().get(pidx) else {
                            continue;
                        };
                        let (crop_box, _) = read_page_crop_and_rotation(&page);
                        let w_px = (crop_box.width() * 2.0).clamp(400.0, 1800.0) as u32;
                        let h_px = (crop_box.height() * 2.0).clamp(400.0, 2400.0) as u32;
                        let task = RenderTask {
                            generation,
                            page_index,
                            width_px: w_px,
                            height_px: h_px,
                            kind: RenderKind::Page,
                            render_id: 0,
                        };
                        let raw_rgba = render_page_handle(&page, &task)?;
                        let Some(img) = RgbaImage::from_raw(w_px, h_px, raw_rgba) else {
                            continue;
                        };
                        let (clean, skew) = preprocess_rgba_for_ocr(&img, &preprocess);
                        skews.push((page_index, skew));
                        let (cw, ch) = clean.dimensions();
                        let found = run_windows_ocr_rgba(clean.as_raw(), cw, ch, crop_box)
                            .map_err(|e| e.to_string())?;
                        for w in found {
                            words_out.push(OcrVerifyWord::from_ocr_result(page_index, w));
                        }
                    }
                    Ok(())
                })();
                match res {
                    Ok(()) => self.emit(WorkerEvent::OcrPreviewReady {
                        generation,
                        words: words_out,
                        detected_skews: skews,
                    }),
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::CommitVerifiedOcr { generation, words } => {
                let mut by_page: HashMap<usize, Vec<OcrWordResult>> = HashMap::new();
                for w in words {
                    if w.accepted && !w.text.trim().is_empty() {
                        by_page
                            .entry(w.page_index)
                            .or_default()
                            .push(w.into_ocr_result());
                    }
                }
                let before = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                let mut current = before.clone();
                let mut total_words = 0usize;
                let pages_processed = by_page.len();
                for (page_index, page_words) in by_page {
                    total_words += page_words.len();
                    match embed_invisible_ocr_layer(&current, page_index, &page_words) {
                        Ok(next) => current = next,
                        Err(e) => {
                            self.emit(WorkerEvent::OperationFailed {
                                generation,
                                message: e.to_string(),
                            });
                            return true;
                        }
                    }
                }
                match self.reload_document_from_bytes(generation, current.clone()) {
                    Ok(summary) => {
                        self.emit(WorkerEvent::DocumentStructureUpdated {
                            generation,
                            summary,
                            before_bytes: Arc::from(before),
                            after_bytes: Arc::from(current),
                            label: "Commit Verified OCR Layer".to_string(),
                            record_history: true,
                        });
                        self.emit(WorkerEvent::OcrCompleted {
                            generation,
                            pages_processed,
                            words_found: total_words,
                        });
                    }
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::CreatePdfFromImages {
                generation,
                paths,
                name,
            } => match create_pdf_from_images(&paths) {
                Ok(bytes) => {
                    self.latest_generation = self.latest_generation.max(generation);
                    self.pending_locked = None;
                    self.open_bytes(generation, name, bytes, None);
                }
                Err(e) => self.emit(WorkerEvent::OperationFailed {
                    generation,
                    message: e.to_string(),
                }),
            },
            WorkerCommand::CreatePdfFromText {
                generation,
                title,
                text,
            } => match create_pdf_from_text(&title, &text) {
                Ok(bytes) => {
                    self.latest_generation = self.latest_generation.max(generation);
                    self.pending_locked = None;
                    let name = if title.trim().is_empty() {
                        "Untitled.pdf".to_string()
                    } else {
                        format!("{}.pdf", title.trim())
                    };
                    self.open_bytes(generation, name, bytes, None);
                }
                Err(e) => self.emit(WorkerEvent::OperationFailed {
                    generation,
                    message: e.to_string(),
                }),
            },
            WorkerCommand::ExportDocumentAs {
                generation,
                format,
                target_path,
                page_index,
            } => {
                let res: Result<(), String> = match format.as_str() {
                    "png" | "jpg" | "bmp" | "webp" => (|| {
                        let Some((doc_gen, doc)) = self.active_doc.as_ref() else {
                            return Err("No active document.".to_string());
                        };
                        if *doc_gen != generation {
                            return Ok(());
                        }
                        let pidx = i32::try_from(page_index)
                            .map_err(|_| "Invalid page index".to_string())?;
                        let page = doc
                            .pages()
                            .get(pidx)
                            .map_err(|e| format!("Page error: {e}"))?;
                        let (cb, _) = read_page_crop_and_rotation(&page);
                        let w_px = (cb.width() * 2.0).clamp(400.0, 2400.0) as u32;
                        let h_px = (cb.height() * 2.0).clamp(400.0, 3200.0) as u32;
                        let task = RenderTask {
                            generation,
                            page_index,
                            width_px: w_px,
                            height_px: h_px,
                            kind: RenderKind::Page,
                            render_id: 0,
                        };
                        let raw = render_page_handle(&page, &task)?;
                        let img = RgbaImage::from_raw(w_px, h_px, raw)
                            .ok_or_else(|| "Bitmap dimension mismatch".to_string())?;
                        export_rgba_image(&img, &target_path).map_err(|e| e.to_string())
                    })(),
                    "txt" => self
                        .snapshot_document_bytes(generation)
                        .and_then(|b| export_plain_text(&b).map_err(|e| e.to_string()))
                        .and_then(|s| std::fs::write(&target_path, s).map_err(|e| e.to_string())),
                    "html" => {
                        let title = self
                            .active_path
                            .as_ref()
                            .and_then(|p| p.file_stem())
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "RE PDF Export".to_string());
                        self.snapshot_document_bytes(generation)
                            .and_then(|b| export_html(&b, &title).map_err(|e| e.to_string()))
                            .and_then(|s| std::fs::write(&target_path, s).map_err(|e| e.to_string()))
                    }
                    "rtf" => self
                        .snapshot_document_bytes(generation)
                        .and_then(|b| export_rtf(&b).map_err(|e| e.to_string()))
                        .and_then(|d| std::fs::write(&target_path, d).map_err(|e| e.to_string())),
                    "docx" => self
                        .snapshot_document_bytes(generation)
                        .and_then(|b| export_docx(&b).map_err(|e| e.to_string()))
                        .and_then(|d| std::fs::write(&target_path, d).map_err(|e| e.to_string())),
                    other => Err(format!("Unsupported export format `{other}`")),
                };
                match res {
                    Ok(()) => self.emit(WorkerEvent::ExportCompleted {
                        generation,
                        path: target_path,
                        format,
                    }),
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::RunSpaceAudit { generation } => {
                let res = self.snapshot_document_bytes(generation).and_then(|b| {
                    let audit = audit_pdf_space(&b).map_err(|e| e.to_string())?;
                    let checks = validate_pdfa_2b(&b);
                    Ok((audit, checks))
                });
                match res {
                    Ok((audit, pdfa_checks)) => self.emit(WorkerEvent::SpaceAuditReady {
                        generation,
                        audit,
                        pdfa_checks,
                    }),
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::ApplyAdvancedOptimize { generation, opts } => {
                let before = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                match optimize_pdf_advanced(&before, &opts)
                    .map_err(|e| e.to_string())
                    .and_then(|(after, orig_len, new_len)| {
                        self.reload_document_from_bytes(generation, after.clone())
                            .map(|summary| (summary, after, orig_len, new_len))
                    }) {
                    Ok((summary, after, orig_len, new_len)) => {
                        let audit = audit_pdf_space(&after).ok();
                        let pdfa_checks = validate_pdfa_2b(&after);
                        self.emit(WorkerEvent::DocumentStructureUpdated {
                            generation,
                            summary,
                            before_bytes: Arc::from(before),
                            after_bytes: Arc::from(after),
                            label: "Optimize PDF".to_string(),
                            record_history: true,
                        });
                        self.emit(WorkerEvent::AdvancedOptimizeCompleted {
                            generation,
                            before_bytes: orig_len,
                            after_bytes: new_len,
                        });
                        if let Some(a) = audit {
                            self.emit(WorkerEvent::SpaceAuditReady {
                                generation,
                                audit: a,
                                pdfa_checks,
                            });
                        }
                    }
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
            WorkerCommand::InspectAccessibility { generation } => {
                if let Ok(bytes) = self.snapshot_document_bytes(generation) {
                    self.emit(WorkerEvent::AccessibilityInspected {
                        generation,
                        report: inspect_accessibility(&bytes),
                    });
                }
            }
            WorkerCommand::ApplyAccessibilityFixes {
                generation,
                title,
                language,
                mark_tagged,
                set_tab_order,
                figure_alt,
            } => {
                let before = match self.snapshot_document_bytes(generation) {
                    Ok(b) => b,
                    Err(message) => {
                        self.emit(WorkerEvent::OperationFailed { generation, message });
                        return true;
                    }
                };
                match apply_accessibility_fixes(
                    &before,
                    title.as_deref(),
                    language.as_deref(),
                    mark_tagged,
                    set_tab_order,
                    figure_alt.as_deref(),
                )
                .map_err(|e| e.to_string())
                .and_then(|after| {
                    self.reload_document_from_bytes(generation, after.clone())
                        .map(|summary| (summary, after))
                }) {
                    Ok((summary, after)) => {
                        let report = inspect_accessibility(&after);
                        self.emit(WorkerEvent::DocumentStructureUpdated {
                            generation,
                            summary,
                            before_bytes: Arc::from(before),
                            after_bytes: Arc::from(after),
                            label: "Fix Accessibility Tags".to_string(),
                            record_history: true,
                        });
                        self.emit(WorkerEvent::AccessibilityInspected { generation, report });
                    }
                    Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
                }
            }
        }
        true
    }

    fn run_phase9_form_mutation<F>(&mut self, generation: u64, label: &str, f: F)
    where
        F: FnOnce(&[u8]) -> Result<Vec<u8>, String>,
    {
        let before = match self.snapshot_document_bytes(generation) {
            Ok(b) => b,
            Err(message) => {
                self.emit(WorkerEvent::OperationFailed { generation, message });
                return;
            }
        };
        match f(&before).and_then(|after| {
            self.reload_document_from_bytes(generation, after.clone())
                .map(|summary| (summary, after))
        }) {
            Ok((summary, after)) => {
                let fields = inspect_form_fields(&after).unwrap_or_default();
                let meta = inspect_authored_field_meta(&after);
                self.emit(WorkerEvent::DocumentStructureUpdated {
                    generation,
                    summary,
                    before_bytes: Arc::from(before),
                    after_bytes: Arc::from(after),
                    label: label.to_string(),
                    record_history: true,
                });
                self.emit(WorkerEvent::Phase9FormsInspected {
                    generation,
                    fields,
                    meta,
                });
            }
            Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
        }
    }

    fn run_phase8_mutation<F>(&mut self, generation: u64, label: &str, f: F)
    where
        F: FnOnce(&[u8]) -> Result<Vec<u8>, String>,
    {
        let before = match self.snapshot_document_bytes(generation) {
            Ok(b) => b,
            Err(message) => {
                self.emit(WorkerEvent::OperationFailed { generation, message });
                return;
            }
        };
        match f(&before).and_then(|after| {
            self.reload_document_from_bytes(generation, after.clone())
                .map(|summary| (summary, after))
        }) {
            Ok((summary, after)) => {
                self.emit(WorkerEvent::DocumentStructureUpdated {
                    generation,
                    summary,
                    before_bytes: Arc::from(before),
                    after_bytes: Arc::from(after.clone()),
                    label: label.to_string(),
                    record_history: true,
                });
                self.emit(WorkerEvent::Phase8Inspected {
                    generation,
                    links: list_links(&after),
                    comments: list_comments(&after),
                });
            }
            Err(message) => self.emit(WorkerEvent::OperationFailed { generation, message }),
        }
    }

    fn run_next_render(&mut self) {
        let Some(task) = self.render_queue.pop_front() else {
            return;
        };
        if let Some(page) = self.live_pages.get(&task.page_index) {
            match render_page_handle(page, &task) {
                Ok(rgba) => self.emit(WorkerEvent::PageRendered {
                    generation: task.generation,
                    page_index: task.page_index,
                    width_px: task.width_px,
                    height_px: task.height_px,
                    kind: task.kind,
                    render_id: task.render_id,
                    rgba,
                }),
                Err(message) => self.emit(WorkerEvent::PageRenderFailed {
                    generation: task.generation,
                    page_index: task.page_index,
                    kind: task.kind,
                    message,
                }),
            }
            return;
        }
        let Some((doc_gen, doc)) = self.active_doc.as_ref() else {
            return;
        };
        if *doc_gen != task.generation {
            return;
        }
        let page_idx = match i32::try_from(task.page_index) {
            Ok(i) => i,
            Err(_) => return,
        };
        match doc.pages().get(page_idx) {
            Ok(page) => match render_page_handle(&page, &task) {
                Ok(rgba) => self.emit(WorkerEvent::PageRendered {
                    generation: task.generation,
                    page_index: task.page_index,
                    width_px: task.width_px,
                    height_px: task.height_px,
                    kind: task.kind,
                    render_id: task.render_id,
                    rgba,
                }),
                Err(message) => self.emit(WorkerEvent::PageRenderFailed {
                    generation: task.generation,
                    page_index: task.page_index,
                    kind: task.kind,
                    message,
                }),
            },
            Err(err) => self.emit(WorkerEvent::PageRenderFailed {
                generation: task.generation,
                page_index: task.page_index,
                kind: task.kind,
                message: format!("Could not load page {}: {err}", task.page_index + 1),
            }),
        }
    }
}

fn map_std14_builtin(v: Std14Fallback) -> PdfFontBuiltin {
    match v {
        Std14Fallback::Helvetica => PdfFontBuiltin::Helvetica,
        Std14Fallback::HelveticaBold => PdfFontBuiltin::HelveticaBold,
        Std14Fallback::HelveticaOblique => PdfFontBuiltin::HelveticaOblique,
        Std14Fallback::HelveticaBoldOblique => PdfFontBuiltin::HelveticaBoldOblique,
        Std14Fallback::TimesRoman => PdfFontBuiltin::TimesRoman,
        Std14Fallback::TimesBold => PdfFontBuiltin::TimesBold,
        Std14Fallback::TimesItalic => PdfFontBuiltin::TimesItalic,
        Std14Fallback::TimesBoldItalic => PdfFontBuiltin::TimesBoldItalic,
        Std14Fallback::Courier => PdfFontBuiltin::Courier,
        Std14Fallback::CourierBold => PdfFontBuiltin::CourierBold,
        Std14Fallback::CourierOblique => PdfFontBuiltin::CourierOblique,
        Std14Fallback::CourierBoldOblique => PdfFontBuiltin::CourierBoldOblique,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_text_line_objects<'a>(
    doc: &PdfDocument<'a>,
    font_token: PdfFontToken,
    text: &str,
    style: &TextStyle,
    block_bounds_pt: PdfRectPt,
    baseline_origin_pt: Point2D,
    line_height_pt: f32,
    rotation_deg: f32,
) -> Result<Vec<PdfPageTextObject<'a>>, String> {
    build_text_line_objects_with_scale(
        doc,
        font_token,
        text,
        style,
        block_bounds_pt,
        baseline_origin_pt,
        line_height_pt,
        rotation_deg,
        1.0,
    )
}

#[allow(clippy::too_many_arguments)]
fn invert_affine(m: AffineMatrix) -> Option<AffineMatrix> {
    let det = m.a * m.d - m.b * m.c;
    if det.abs() < 1e-6 || !det.is_finite() {
        return None;
    }
    let inv = 1.0 / det;
    Some(AffineMatrix::new(
        m.d * inv,
        -m.b * inv,
        -m.c * inv,
        m.a * inv,
        (m.c * m.f - m.d * m.e) * inv,
        (m.b * m.e - m.a * m.f) * inv,
    ))
}

fn collect_pdf_search_matches(
    page_text: &pdfium_render::prelude::PdfPageText<'_>,
    query: &str,
    opts: &PdfSearchOptions,
    limit: usize,
) -> Vec<(String, Vec<PdfRectPt>)> {
    let Ok(search) = page_text.search(query, opts) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for segs in search.iter(PdfSearchDirection::SearchForward) {
        if out.len() >= limit {
            break;
        }
        let mut rects = Vec::new();
        let mut text = String::new();
        for seg in segs.iter() {
            text.push_str(&seg.text());
            let b = seg.bounds();
            rects.push(PdfRectPt::new(
                b.left().value,
                b.bottom().value,
                b.right().value,
                b.top().value,
            ));
        }
        if !rects.is_empty() {
            out.push((text, rects));
        }
    }
    out
}

fn build_text_line_objects_with_scale<'a>(
    doc: &PdfDocument<'a>,
    font_token: impl pdfium_render::prelude::ToPdfFontToken + Copy,
    text: &str,
    style: &TextStyle,
    block_bounds_pt: PdfRectPt,
    baseline_origin_pt: Point2D,
    line_height_pt: f32,
    rotation_deg: f32,
    aspect_x: f32,
) -> Result<Vec<PdfPageTextObject<'a>>, String> {
    let font_size = style.font_size_pt.max(1.0);
    let safe_line_h = if line_height_pt.is_finite() && line_height_pt > font_size * 0.5 {
        line_height_pt
    } else {
        font_size * 1.25
    };
    let [r, g, b, a] = style.color_rgba;
    let color = PdfColor::new(r, g, b, a);
    let block_w = block_bounds_pt.width().max(1.0);
    let rot_rad = rotation_deg.to_radians();
    let (sin_r, cos_r) = rot_rad.sin_cos();
    let sx = aspect_x.clamp(0.5, 2.0);

    let mut result = Vec::new();
    for (idx, raw_line) in text.split('\n').enumerate() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let mut obj = PdfPageTextObject::new(doc, line, font_token, PdfPoints::new(font_size))
            .map_err(|e| format!("Failed to create text object: {e}"))?;
        obj.set_fill_color(color)
            .map_err(|e| format!("Failed to apply text color: {e}"))?;

        let est_w = estimate_text_width_pt(line, font_size, style.bold) * sx;
        let x = compute_aligned_line_x(block_bounds_pt.left, block_w, est_w, style.align);
        let y = baseline_origin_pt.y - (idx as f32) * safe_line_h;
        let matrix = if rotation_deg.abs() > 0.25 {
            PdfMatrix::new(cos_r * sx, sin_r * sx, -sin_r, cos_r, baseline_origin_pt.x, baseline_origin_pt.y)
        } else {
            PdfMatrix::new(sx, 0.0, 0.0, 1.0, x, y)
        };
        obj.reset_matrix(matrix)
            .map_err(|e| format!("Failed to position text line: {e}"))?;
        result.push(obj);
    }

    if result.is_empty() {
        // Keep at least one minimal space object if the user cleared the text completely
        // so PDFium never sees an empty text string.
        let mut space = PdfPageTextObject::new(doc, " ", font_token, PdfPoints::new(font_size))
            .map_err(|e| format!("Failed to create empty text placeholder: {e}"))?;
        space
            .reset_matrix(PdfMatrix::new(
                sx,
                0.0,
                0.0,
                1.0,
                baseline_origin_pt.x,
                baseline_origin_pt.y,
            ))
            .map_err(|e| format!("Failed to position placeholder: {e}"))?;
        result.push(space);
    }
    Ok(result)
}

fn to_pdf_matrix(m: AffineMatrix) -> PdfMatrix {
    PdfMatrix::new(m.a, m.b, m.c, m.d, m.e, m.f)
}

fn map_object_kind(t: PdfPageObjectType) -> PageObjectKind {
    match t {
        PdfPageObjectType::Text => PageObjectKind::Text,
        PdfPageObjectType::Image => PageObjectKind::Image,
        PdfPageObjectType::Path => PageObjectKind::Path,
        PdfPageObjectType::Shading => PageObjectKind::Shading,
        PdfPageObjectType::XObjectForm => PageObjectKind::XObjectForm,
        PdfPageObjectType::Unsupported => PageObjectKind::Unsupported,
    }
}

fn read_page_crop_and_rotation(page: &PdfPage<'_>) -> (PdfRectPt, u16) {
    let bounds = page
        .boundaries()
        .crop()
        .or_else(|_| page.boundaries().media())
        .map(|b| {
            let r = b.bounds;
            PdfRectPt::new(r.left().value, r.bottom().value, r.right().value, r.top().value)
                .normalized()
        })
        .unwrap_or_else(|_| {
            PdfRectPt::new(0.0, 0.0, page.width().value.max(1.0), page.height().value.max(1.0))
        });
    let rotation_degrees = page.rotation().map(rotation_to_degrees).unwrap_or(0);
    (bounds, rotation_degrees)
}

fn build_cropped_opacity_image(
    original: &RgbaImage,
    crop: ImageCrop,
    opacity: f32,
) -> DynamicImage {
    let c = crop.clamped();
    let ow = original.width().max(1);
    let oh = original.height().max(1);

    let x0 = ((c.left * ow as f32).round() as u32).min(ow.saturating_sub(1));
    let y0 = ((c.top * oh as f32).round() as u32).min(oh.saturating_sub(1));
    let x1 = (((1.0 - c.right) * ow as f32).round() as u32).clamp(x0 + 1, ow);
    let y1 = (((1.0 - c.bottom) * oh as f32).round() as u32).clamp(y0 + 1, oh);
    let cw = x1 - x0;
    let ch = y1 - y0;

    let op = opacity.clamp(0.0, 1.0);
    let mut out = RgbaImage::new(cw, ch);
    for y in 0..ch {
        for x in 0..cw {
            let mut px = *original.get_pixel(x0 + x, y0 + y);
            px[3] = ((px[3] as f32) * op).round().clamp(0.0, 255.0) as u8;
            out.put_pixel(x, y, px);
        }
    }
    DynamicImage::ImageRgba8(out)
}

fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn emit(
    tx: &Sender<WorkerEvent>,
    on_event: &Arc<dyn Fn() + Send + Sync>,
    event: WorkerEvent,
) {
    if tx.send(event).is_ok() {
        on_event();
    }
}

fn display_name_for_path(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn is_password_error(err: &PdfiumError) -> bool {
    matches!(
        err,
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError)
    )
}

fn worker_entry(
    rx: Receiver<WorkerCommand>,
    tx: Sender<WorkerEvent>,
    on_event: Arc<dyn Fn() + Send + Sync>,
    config: PdfiumSearchConfig,
) {
    let pdfium = match load_pdfium(&config) {
        Ok(pdfium) => {
            emit(
                &tx,
                &on_event,
                WorkerEvent::PdfiumStatus {
                    ready: true,
                    error: None,
                },
            );
            Some(pdfium)
        }
        Err(err) => {
            emit(
                &tx,
                &on_event,
                WorkerEvent::PdfiumStatus {
                    ready: false,
                    error: Some(err.to_string()),
                },
            );
            None
        }
    };

    if let Some(ref pdfium) = pdfium {
        run_session_with_initial(pdfium, &rx, &tx, &on_event, None);
        return;
    }

    while let Ok(cmd) = rx.recv() {
        match cmd {
            WorkerCommand::Shutdown => return,
            WorkerCommand::OpenFile {
                generation,
                path,
                password,
            } => {
                let name = display_name_for_path(&path);
                match load_pdfium(&config) {
                    Ok(pdfium) => {
                        emit(
                            &tx,
                            &on_event,
                            WorkerEvent::PdfiumStatus {
                                ready: true,
                                error: None,
                            },
                        );
                        run_session_with_initial(
                            &pdfium,
                            &rx,
                            &tx,
                            &on_event,
                            Some(WorkerCommand::OpenFile {
                                generation,
                                path,
                                password,
                            }),
                        );
                        return;
                    }
                    Err(err) => {
                        emit(
                            &tx,
                            &on_event,
                            WorkerEvent::DocumentOpenFailed {
                                generation,
                                name,
                                message: err.to_string(),
                            },
                        );
                    }
                }
            }
            WorkerCommand::OpenBytes {
                generation,
                name,
                bytes,
                password,
            } => match load_pdfium(&config) {
                Ok(pdfium) => {
                    emit(
                        &tx,
                        &on_event,
                        WorkerEvent::PdfiumStatus {
                            ready: true,
                            error: None,
                        },
                    );
                    run_session_with_initial(
                        &pdfium,
                        &rx,
                        &tx,
                        &on_event,
                        Some(WorkerCommand::OpenBytes {
                            generation,
                            name,
                            bytes,
                            password,
                        }),
                    );
                    return;
                }
                Err(err) => {
                    emit(
                        &tx,
                        &on_event,
                        WorkerEvent::DocumentOpenFailed {
                            generation,
                            name,
                            message: err.to_string(),
                        },
                    );
                }
            },
            _ => {}
        }
    }
}

fn run_session_with_initial(
    pdfium: &Pdfium,
    rx: &Receiver<WorkerCommand>,
    tx: &Sender<WorkerEvent>,
    on_event: &Arc<dyn Fn() + Send + Sync>,
    initial_cmd: Option<WorkerCommand>,
) {
    let mut state = SessionState::new(pdfium, tx, on_event);

    if let Some(cmd) = initial_cmd
        && !state.handle_command(cmd)
    {
        return;
    }

    loop {
        loop {
            match rx.try_recv() {
                Ok(cmd) => {
                    if !state.handle_command(cmd) {
                        return;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }

        if !state.render_queue.is_empty() {
            state.run_next_render();
            continue;
        }

        match rx.recv() {
            Ok(cmd) => {
                if !state.handle_command(cmd) {
                    return;
                }
            }
            Err(_) => return,
        }
    }
}

fn build_document_summary(
    doc: &PdfDocument<'_>,
    display_name: String,
    source_path: Option<PathBuf>,
) -> DocumentSummary {
    let page_count = doc.pages().len();
    let mut pages = Vec::with_capacity(page_count as usize);

    for idx in 0..page_count {
        let (width_pt, height_pt, crop_box, rotation_degrees) = if page_count <= 200
            && let Ok(page) = doc.pages().get(idx)
        {
            let (cb, rot) = read_page_crop_and_rotation(&page);
            let (dw, dh) = if rot == 90 || rot == 270 {
                (cb.height().max(1.0), cb.width().max(1.0))
            } else {
                (cb.width().max(1.0), cb.height().max(1.0))
            };
            (dw, dh, cb, rot)
        } else {
            let (w, h) = match doc.pages().page_size(idx) {
                Ok(rect) => (rect.width().value.max(1.0), rect.height().value.max(1.0)),
                Err(_) => (595.0, 842.0),
            };
            (w, h, PdfRectPt::new(0.0, 0.0, w, h), 0)
        };
        pages.push(PageMetrics {
            width_pt,
            height_pt,
            crop_box,
            rotation_degrees,
        });
    }

    let metadata = doc.metadata();
    let title = metadata
        .get(PdfDocumentMetadataTagType::Title)
        .map(|tag| tag.value().to_string())
        .filter(|s| !s.trim().is_empty());
    let author = metadata
        .get(PdfDocumentMetadataTagType::Author)
        .map(|tag| tag.value().to_string())
        .filter(|s| !s.trim().is_empty());

    let pdf_version = match doc.version() {
        PdfDocumentVersion::Unset => None,
        PdfDocumentVersion::Pdf1_0 => Some("1.0".to_string()),
        PdfDocumentVersion::Pdf1_1 => Some("1.1".to_string()),
        PdfDocumentVersion::Pdf1_2 => Some("1.2".to_string()),
        PdfDocumentVersion::Pdf1_3 => Some("1.3".to_string()),
        PdfDocumentVersion::Pdf1_4 => Some("1.4".to_string()),
        PdfDocumentVersion::Pdf1_5 => Some("1.5".to_string()),
        PdfDocumentVersion::Pdf1_6 => Some("1.6".to_string()),
        PdfDocumentVersion::Pdf1_7 => Some("1.7".to_string()),
        PdfDocumentVersion::Pdf2_0 => Some("2.0".to_string()),
        PdfDocumentVersion::Other(v) => Some(format!("{}.{}", v / 10, v % 10)),
    };

    DocumentSummary {
        display_name,
        source_path,
        title,
        author,
        pdf_version,
        pages,
    }
}

fn rotation_to_degrees(rotation: PdfPageRenderRotation) -> u16 {
    match rotation {
        PdfPageRenderRotation::None => 0,
        PdfPageRenderRotation::Degrees90 => 90,
        PdfPageRenderRotation::Degrees180 => 180,
        PdfPageRenderRotation::Degrees270 => 270,
    }
}

fn render_page_handle(page: &PdfPage<'_>, task: &RenderTask) -> Result<Vec<u8>, String> {
    let width = i32::try_from(task.width_px.max(1)).map_err(|_| "Width too large".to_string())?;
    let height =
        i32::try_from(task.height_px.max(1)).map_err(|_| "Height too large".to_string())?;

    let mut config = PdfRenderConfig::new()
        .set_target_size(width, height)
        .set_format(PdfBitmapFormat::BGRA)
        .set_reverse_byte_order(true);

    if task.kind == RenderKind::Thumbnail {
        config = config
            .use_print_quality(false)
            .set_image_smoothing(false)
            .render_annotations(false)
            .render_form_data(false);
    }

    let bitmap = page
        .render_with_config(&config)
        .map_err(|err| format!("PDFium render error on page {}: {err}", task.page_index + 1))?;

    let rgba = bitmap.as_rgba_bytes();
    let actual_w = bitmap.width().max(1) as u32;
    let actual_h = bitmap.height().max(1) as u32;
    let expected_len = (actual_w as usize)
        .saturating_mul(actual_h as usize)
        .saturating_mul(4);
    if rgba.len() != expected_len {
        return Err(format!(
            "Unexpected bitmap byte length: got {}, expected {expected_len}",
            rgba.len()
        ));
    }

    if actual_w != task.width_px || actual_h != task.height_px {
        let Some(src_img) = RgbaImage::from_raw(actual_w, actual_h, rgba) else {
            return Err("Failed to wrap rendered bitmap".to_string());
        };
        let resized = image::imageops::resize(
            &src_img,
            task.width_px,
            task.height_px,
            image::imageops::FilterType::Triangle,
        );
        return Ok(resized.into_raw());
    }

    let _ = PdfPoints::ZERO;
    Ok(rgba)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::generate_standard_sample_pdf;
    use crate::pdfium_loader::locate_pdfium_library;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    fn test_pdfium_config() -> Option<PdfiumSearchConfig> {
        let mut config = PdfiumSearchConfig::from_environment();
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        if let Some(root) = manifest_dir.parent().and_then(Path::parent) {
            config = config.with_dev_path(root.join("vendor").join("pdfium"));
        }
        locate_pdfium_library(&config).ok()?;
        Some(config)
    }

    fn wait_for_event<F>(worker: &DocumentWorker, timeout: Duration, mut pred: F) -> WorkerEvent
    where
        F: FnMut(&WorkerEvent) -> bool,
    {
        let deadline = Instant::now() + timeout;
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            for event in worker.poll_events() {
                if pred(&event) {
                    return event;
                }
                seen.push(format!("{event:?}").chars().take(180).collect::<String>());
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for worker event; seen={seen:?}");
    }

    fn pixel_diff(a: &[u8], b: &[u8]) -> usize {
        a.chunks_exact(4)
            .zip(b.chunks_exact(4))
            .filter(|(p1, p2)| {
                p1[0].abs_diff(p2[0]) > 2
                    || p1[1].abs_diff(p2[1]) > 2
                    || p1[2].abs_diff(p2[2]) > 2
            })
            .count()
    }

    /// Runs all live PDFium worker integration suites on a single persistent worker
    /// thread so PDFium is initialized once per test process (matching production).
    #[test]
    fn worker_end_to_end_suites() {
        let Some(config) = test_pdfium_config() else {
            return;
        };
        let worker =
            DocumentWorker::spawn(config, Arc::new(|| {})).unwrap_or_else(|e| panic!("{e}"));
        let _ = wait_for_event(&worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::PdfiumStatus { ready: true, .. })
        });

        assert_thumbnail_scaling(&worker, 1);
        assert_cmyk_undo_pixel_exact(&worker, 2);
        assert_image_edit_and_atomic_save(&worker, 3);
        assert_phase3_pages_and_metadata(&worker, 4);
        assert_phase4_text_editing_and_undo(&worker, 5);
    }

    fn assert_thumbnail_scaling(worker: &DocumentWorker, generation: u64) {
        let pdf_bytes = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        assert!(worker
            .send(WorkerCommand::OpenBytes {
                generation,
                name: "sample.pdf".to_string(),
                bytes: pdf_bytes,
                password: None,
            })
            .is_ok());
        let _ = wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::DocumentOpened { generation: g, .. } if *g == generation)
        });

        assert!(worker
            .send(WorkerCommand::RenderPage {
                generation,
                page_index: 0,
                width_px: 113,
                height_px: 160,
                kind: RenderKind::Thumbnail,
                render_id: 10,
            })
            .is_ok());

        let evt = wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(
                evt,
                WorkerEvent::PageRendered {
                    generation: g,
                    kind: RenderKind::Thumbnail,
                    ..
                } if *g == generation
            )
        });
        if let WorkerEvent::PageRendered {
            width_px,
            height_px,
            rgba,
            ..
        } = evt
        {
            assert_eq!((width_px, height_px), (113, 160));
            let mut right_side_ink = false;
            let mut bottom_half_ink = false;
            for y in 0..height_px {
                for x in 0..width_px {
                    let idx = ((y * width_px + x) * 4) as usize;
                    if rgba[idx] < 235 || rgba[idx + 1] < 235 || rgba[idx + 2] < 235 {
                        if x > width_px * 3 / 4 {
                            right_side_ink = true;
                        }
                        if y > height_px * 3 / 4 {
                            bottom_half_ink = true;
                        }
                    }
                }
            }
            assert!(
                right_side_ink && bottom_half_ink,
                "thumbnail appears unscaled/cropped (right={right_side_ink}, bottom={bottom_half_ink})"
            );
        }
    }

    fn assert_cmyk_undo_pixel_exact(worker: &DocumentWorker, generation: u64) {
        use lopdf::dictionary;
        let mut doc = lopdf::Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let s1 = doc.add_object(lopdf::Stream::new(
            dictionary! {},
            b"/OC BMC q 0 0 0 0.2 k 50 600 180 80 re f Q EMC\n".to_vec(),
        ));
        let s2 = doc.add_object(lopdf::Stream::new(
            dictionary! {},
            b"q 0 0 0 1 k BT /F1 18 Tf 60 630 Td (CMYK Label) Tj ET Q\n".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => resources_id,
            "Contents" => vec![s1.into(), s2.into()],
        });
        doc.objects.insert(
            pages_id,
            lopdf::Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        let mut pdf_bytes = Vec::new();
        assert!(doc.save_to(&mut pdf_bytes).is_ok());

        assert!(worker
            .send(WorkerCommand::OpenBytes {
                generation,
                name: "cmyk.pdf".to_string(),
                bytes: pdf_bytes,
                password: None,
            })
            .is_ok());
        let _ = wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::DocumentOpened { generation: g, .. } if *g == generation)
        });

        assert!(worker
            .send(WorkerCommand::RenderPage {
                generation,
                page_index: 0,
                width_px: 200,
                height_px: 283,
                kind: RenderKind::Page,
                render_id: 21,
            })
            .is_ok());
        let base_rgba = match wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::PageRendered { render_id: 21, .. })
        }) {
            WorkerEvent::PageRendered { rgba, .. } => rgba,
            other => panic!("unexpected: {other:?}"),
        };

        assert!(worker
            .send(WorkerCommand::InspectPageObjects {
                generation,
                page_index: 0,
            })
            .is_ok());
        let old_m = match wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::PageObjectsInspected { generation: g, .. } if *g == generation)
        }) {
            WorkerEvent::PageObjectsInspected { objects, .. } => objects[0].matrix,
            other => panic!("unexpected: {other:?}"),
        };

        let moved_m = old_m.translated(60.0, -40.0);
        assert!(worker
            .send(WorkerCommand::ApplyObjectTransform {
                generation,
                page_index: 0,
                object_index: 0,
                matrix: moved_m,
            })
            .is_ok());
        let _ = wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::PageMutated { generation: g, .. } if *g == generation)
        });
        assert!(worker
            .send(WorkerCommand::ApplyObjectTransform {
                generation,
                page_index: 0,
                object_index: 0,
                matrix: old_m,
            })
            .is_ok());
        let _ = wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::PageMutated { generation: g, .. } if *g == generation)
        });

        assert!(worker
            .send(WorkerCommand::RenderPage {
                generation,
                page_index: 0,
                width_px: 200,
                height_px: 283,
                kind: RenderKind::Page,
                render_id: 22,
            })
            .is_ok());
        let undone_rgba = match wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::PageRendered { render_id: 22, .. })
        }) {
            WorkerEvent::PageRendered { rgba, .. } => rgba,
            other => panic!("unexpected: {other:?}"),
        };

        assert_eq!(pixel_diff(&base_rgba, &undone_rgba), 0, "undo must be pixel-exact");
    }

    fn assert_image_edit_and_atomic_save(worker: &DocumentWorker, generation: u64) {
        let pdf_bytes = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "repdf_p2_worker_{}_{nanos}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let pdf_path = dir.join("editable.pdf");
        assert!(std::fs::write(&pdf_path, &pdf_bytes).is_ok());

        assert!(worker
            .send(WorkerCommand::OpenFile {
                generation,
                path: pdf_path.clone(),
                password: None,
            })
            .is_ok());
        let _ = wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::DocumentOpened { generation: g, .. } if *g == generation)
        });

        assert!(worker
            .send(WorkerCommand::InspectPageObjects {
                generation,
                page_index: 0,
            })
            .is_ok());
        let initial_count = match wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::PageObjectsInspected { generation: g, .. } if *g == generation)
        }) {
            WorkerEvent::PageObjectsInspected { objects, .. } => {
                assert!(!objects.is_empty());
                objects.len()
            }
            other => panic!("unexpected event: {other:?}"),
        };

        let mut png_bytes = Vec::new();
        let img = RgbaImage::from_pixel(4, 4, image::Rgba([193, 95, 60, 200]));
        assert!(DynamicImage::ImageRgba8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut png_bytes),
                image::ImageFormat::Png
            )
            .is_ok());

        assert!(worker
            .send(WorkerCommand::InsertImage {
                generation,
                page_index: 0,
                image_bytes: Arc::from(png_bytes),
                name: "logo.png".to_string(),
                target_rect_pt: PdfRectPt::new(100.0, 200.0, 180.0, 280.0),
                graveyard_id: 99,
            })
            .is_ok());
        let inserted_idx = match wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::ImageInserted { generation: g, .. } if *g == generation)
        }) {
            WorkerEvent::ImageInserted { object_index, .. } => object_index,
            other => panic!("unexpected event: {other:?}"),
        };
        assert_eq!(inserted_idx, initial_count);

        assert!(worker
            .send(WorkerCommand::DeleteObject {
                generation,
                page_index: 0,
                object_index: inserted_idx,
                graveyard_id: 100,
            })
            .is_ok());
        let _ = wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::PageMutated { generation: g, .. } if *g == generation)
        });
        assert!(worker
            .send(WorkerCommand::RestoreObject {
                generation,
                page_index: 0,
                target_index: inserted_idx,
                graveyard_id: 100,
            })
            .is_ok());
        match wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::PageMutated { generation: g, .. } if *g == generation)
        }) {
            WorkerEvent::PageMutated { objects, .. } => {
                assert_eq!(objects.len(), initial_count + 1);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        assert!(worker
            .send(WorkerCommand::SaveDocument {
                generation,
                target_path: pdf_path.clone(),
                is_save_as: false,
                optimize: false,
            })
            .is_ok());
        let saved = wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::DocumentSaved { generation: g, .. } if *g == generation)
        });
        assert!(matches!(
            saved,
            WorkerEvent::DocumentSaved {
                reloaded_after_overwrite: true,
                ..
            }
        ));

        let reloaded = lopdf::Document::load(&pdf_path);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(reloaded.is_ok());
    }

    fn assert_phase3_pages_and_metadata(worker: &DocumentWorker, generation: u64) {
        use crate::metadata::{PrivacyRiskLevel, audit_privacy_risks, read_metadata_from_doc};

        let pdf_bytes = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "repdf_p3_worker_{}_{nanos}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let pdf_path = dir.join("p3.pdf");
        let extracted_path = dir.join("p3_extracted.pdf");
        assert!(std::fs::write(&pdf_path, &pdf_bytes).is_ok());

        assert!(worker
            .send(WorkerCommand::OpenFile {
                generation,
                path: pdf_path.clone(),
                password: None,
            })
            .is_ok());
        let _ = wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::DocumentOpened { generation: g, .. } if *g == generation)
        });

        assert!(worker
            .send(WorkerCommand::ApplyPageOp {
                generation,
                label: "Rotate Page".to_string(),
                op: PageOperation::Rotate {
                    page_indices: vec![0],
                    delta_degrees: 90,
                },
            })
            .is_ok());
        let (before_bytes, rotated_summary) = match wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::DocumentStructureUpdated { generation: g, .. } if *g == generation)
        }) {
            WorkerEvent::DocumentStructureUpdated {
                summary,
                before_bytes,
                ..
            } => (before_bytes, summary),
            other => panic!("unexpected: {other:?}"),
        };
        assert_eq!(rotated_summary.pages[0].rotation_degrees, 90);
        assert!(rotated_summary.pages[0].width_pt > rotated_summary.pages[0].height_pt);

        assert!(worker
            .send(WorkerCommand::RestoreDocumentBytes {
                generation,
                bytes: before_bytes,
            })
            .is_ok());
        let restored = match wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::DocumentStructureUpdated { generation: g, .. } if *g == generation)
        }) {
            WorkerEvent::DocumentStructureUpdated { summary, .. } => summary,
            other => panic!("unexpected: {other:?}"),
        };
        assert_eq!(restored.pages[0].rotation_degrees, 0);

        assert!(worker
            .send(WorkerCommand::ExtractPagesToFile {
                generation,
                page_indices: vec![0, 2],
                target_path: extracted_path.clone(),
            })
            .is_ok());
        let _ = wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(
                evt,
                WorkerEvent::PagesExtracted {
                    generation: g,
                    page_count: 2,
                    ..
                } if *g == generation
            )
        });
        assert_eq!(
            lopdf::Document::load(&extracted_path)
                .unwrap_or_else(|e| panic!("{e}"))
                .get_pages()
                .len(),
            2
        );

        assert!(worker
            .send(WorkerCommand::LoadMetadata { generation })
            .is_ok());
        let mut meta = match wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::MetadataLoaded { generation: g, .. } if *g == generation)
        }) {
            WorkerEvent::MetadataLoaded { metadata, .. } => *metadata,
            other => panic!("unexpected: {other:?}"),
        };
        meta.title = "Phase 3 Worker Title".to_string();
        meta.custom_keys.push(("Project".to_string(), "RE-PDF".to_string()));
        meta.sync_info_xmp = true;

        assert!(worker
            .send(WorkerCommand::ApplyMetadata {
                generation,
                label: "Update Metadata".to_string(),
                mutation: MetadataMutation::Update(Box::new(meta)),
            })
            .is_ok());
        let _ = wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::MetadataApplied { generation: g, .. } if *g == generation)
        });
        assert!(worker
            .send(WorkerCommand::SaveDocument {
                generation,
                target_path: pdf_path.clone(),
                is_save_as: false,
                optimize: false,
            })
            .is_ok());
        let _ = wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::DocumentSaved { generation: g, .. } if *g == generation)
        });

        let saved_doc = lopdf::Document::load(&pdf_path).unwrap_or_else(|e| panic!("{e}"));
        let read_back = read_metadata_from_doc(&saved_doc);
        assert_eq!(read_back.title, "Phase 3 Worker Title");
        assert!(read_back.has_xmp_stream);

        assert!(worker
            .send(WorkerCommand::ApplyMetadata {
                generation,
                label: "Strip All Metadata".to_string(),
                mutation: MetadataMutation::StripAll {
                    scrub_trailer_id: true,
                },
            })
            .is_ok());
        let _ = wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::MetadataApplied { generation: g, .. } if *g == generation)
        });
        assert!(worker
            .send(WorkerCommand::SaveDocument {
                generation,
                target_path: pdf_path.clone(),
                is_save_as: false,
                optimize: false,
            })
            .is_ok());
        let _ = wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::DocumentSaved { generation: g, .. } if *g == generation)
        });

        let stripped = lopdf::Document::load(&pdf_path).unwrap_or_else(|e| panic!("{e}"));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(stripped.trailer.get(b"Info").is_err());
        assert!(stripped.trailer.get(b"ID").is_err());
        assert_eq!(
            audit_privacy_risks(&read_metadata_from_doc(&stripped)).level,
            PrivacyRiskLevel::Clean
        );
    }

    fn assert_phase4_text_editing_and_undo(worker: &DocumentWorker, generation: u64) {
        let pdf_bytes = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        assert!(worker
            .send(WorkerCommand::OpenBytes {
                generation,
                name: "text_edit.pdf".to_string(),
                bytes: pdf_bytes,
                password: None,
            })
            .is_ok());
        let _ = wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::DocumentOpened { generation: g, .. } if *g == generation)
        });

        // Request baseline render and object inspection.
        assert!(worker
            .send(WorkerCommand::RenderPage {
                generation,
                page_index: 0,
                width_px: 240,
                height_px: 340,
                kind: RenderKind::Page,
                render_id: 40,
            })
            .is_ok());
        let base_rgba = match wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::PageRendered { render_id: 40, .. })
        }) {
            WorkerEvent::PageRendered { rgba, .. } => rgba,
            other => panic!("unexpected: {other:?}"),
        };

        assert!(worker
            .send(WorkerCommand::InspectPageObjects {
                generation,
                page_index: 0,
            })
            .is_ok());
        let objs = match wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::PageObjectsInspected { generation: g, .. } if *g == generation)
        }) {
            WorkerEvent::PageObjectsInspected { objects, .. } => objects,
            other => panic!("unexpected: {other:?}"),
        };
        let orig_count = objs.len();
        let text_obj = objs
            .iter()
            .find(|o| o.kind == PageObjectKind::Text)
            .unwrap_or_else(|| panic!("expected at least one text object in sample PDF"));
        let ti = text_obj
            .text_info
            .as_ref()
            .unwrap_or_else(|| panic!("expected text_info metadata"));
        let orig_text = ti.text.clone();
        assert!(!orig_text.trim().is_empty());

        // Replace text with edited content in accent terracotta color, simulating subset fallback.
        let new_style = TextStyle {
            font_family: "Helvetica".to_string(),
            font_size_pt: 18.0,
            color_rgba: [193, 95, 60, 255],
            bold: true,
            italic: false,
            align: crate::text::TextAlign::Left,
        };
        assert!(worker
            .send(WorkerCommand::CommitTextBlock {
                generation,
                label: "Edit Text".to_string(),
                page_index: 0,
                member_indices: vec![text_obj.index],
                new_text: "Edited RE PDF Line 1\nSecond Edited Line".to_string(),
                style: new_style.clone(),
                block_bounds_pt: text_obj.bounds_pt,
                baseline_origin_pt: ti.baseline_origin_pt,
                line_height_pt: 22.0,
                rotation_deg: 0.0,
                original_was_subset: true,
                preserve_original_font: false,
                graveyard_id: 500,
            })
            .is_ok());
        let mut got_commit = false;
        let mut edited_objs = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && (!got_commit || edited_objs.is_none()) {
            for evt in worker.poll_events() {
                match evt {
                    WorkerEvent::TextBlockCommitted {
                        generation: g,
                        graveyard_id: 500,
                        ..
                    } if g == generation => got_commit = true,
                    WorkerEvent::PageMutated {
                        generation: g,
                        objects,
                        ..
                    } if g == generation => edited_objs = Some(objects),
                    other => panic!("unexpected event during text commit: {other:?}"),
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(got_commit, "expected TextBlockCommitted");
        let edited_objs = edited_objs.unwrap_or_else(|| panic!("expected PageMutated"));
        assert_eq!(edited_objs.len(), orig_count + 1, "1 text object replaced by 2 lines");
        assert!(
            edited_objs.iter().all(|o| {
                o.text_info
                    .as_ref()
                    .is_none_or(|info| info.text != orig_text)
            }),
            "original text must be completely removed (no ghosting)"
        );

        // Undo text edit -> pixel-exact restoration of original page!
        assert!(worker
            .send(WorkerCommand::SwapTextGroup {
                generation,
                page_index: 0,
                graveyard_id: 500,
                to_new: false,
            })
            .is_ok());
        let _ = wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::PageMutated { generation: g, .. } if *g == generation)
        });
        assert!(worker
            .send(WorkerCommand::RenderPage {
                generation,
                page_index: 0,
                width_px: 240,
                height_px: 340,
                kind: RenderKind::Page,
                render_id: 41,
            })
            .is_ok());
        let undone_rgba = match wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::PageRendered { render_id: 41, .. })
        }) {
            WorkerEvent::PageRendered { rgba, .. } => rgba,
            other => panic!("unexpected: {other:?}"),
        };
        assert_eq!(
            pixel_diff(&base_rgba, &undone_rgba),
            0,
            "undoing a text block edit must restore exact original pixels"
        );

        // Add a brand-new text box, then verify page object count increased cleanly.
        assert!(worker
            .send(WorkerCommand::AddTextBlock {
                generation,
                page_index: 0,
                text: "New Floating Note".to_string(),
                style: new_style,
                origin_pt: Point2D::new(72.0, 420.0),
                graveyard_id: 501,
            })
            .is_ok());
        let mut got_add = false;
        let mut added_objs = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && (!got_add || added_objs.is_none()) {
            for evt in worker.poll_events() {
                match evt {
                    WorkerEvent::TextBlockCommitted {
                        generation: g,
                        is_new_box: true,
                        ..
                    } if g == generation => got_add = true,
                    WorkerEvent::PageMutated {
                        generation: g,
                        objects,
                        ..
                    } if g == generation => added_objs = Some(objects),
                    other => panic!("unexpected event during add text: {other:?}"),
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(got_add, "expected AddTextBlock commit event");
        let added_objs = added_objs.unwrap_or_else(|| panic!("expected PageMutated after add"));
        assert_eq!(added_objs.len(), orig_count + 1);

        // Verify preserving original font family (`Times-Roman`) keeps exact font on text edit.
        use lopdf::dictionary;
        let mut serif_doc = lopdf::Document::with_version("1.5");
        let spages = serif_doc.new_object_id();
        let sfont = serif_doc.add_object(lopdf::dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Times-Roman",
        });
        let sres = serif_doc.add_object(lopdf::dictionary! {
            "Font" => lopdf::dictionary! { "F1" => sfont },
        });
        let sc = serif_doc.add_object(lopdf::Stream::new(
            lopdf::dictionary! {},
            b"BT /F1 18 Tf 72 700 Td (Friday 8 May 2026) Tj ET\n".to_vec(),
        ));
        let spage = serif_doc.add_object(lopdf::dictionary! {
            "Type" => "Page",
            "Parent" => spages,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => sres,
            "Contents" => sc,
        });
        serif_doc.objects.insert(
            spages,
            lopdf::Object::Dictionary(lopdf::dictionary! {
                "Type" => "Pages",
                "Kids" => vec![spage.into()],
                "Count" => 1,
            }),
        );
        let scat = serif_doc.add_object(lopdf::dictionary! {
            "Type" => "Catalog",
            "Pages" => spages,
        });
        serif_doc.trailer.set("Root", scat);
        let mut serif_bytes = Vec::new();
        assert!(serif_doc.save_to(&mut serif_bytes).is_ok());

        let gen2 = generation + 1;
        assert!(worker
            .send(WorkerCommand::OpenBytes {
                generation: gen2,
                name: "serif.pdf".to_string(),
                bytes: serif_bytes,
                password: None,
            })
            .is_ok());
        let _ = wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::DocumentOpened { generation: g, .. } if *g == gen2)
        });
        assert!(worker
            .send(WorkerCommand::InspectPageObjects {
                generation: gen2,
                page_index: 0,
            })
            .is_ok());
        let sobj = match wait_for_event(worker, Duration::from_secs(5), |evt| {
            matches!(evt, WorkerEvent::PageObjectsInspected { generation: g, .. } if *g == gen2)
        }) {
            WorkerEvent::PageObjectsInspected { objects, .. } => objects[0].clone(),
            other => panic!("unexpected: {other:?}"),
        };
        let sti = sobj
            .text_info
            .clone()
            .unwrap_or_else(|| panic!("missing serif text_info"));
        let keep_style = TextStyle {
            font_family: sti.font_family.clone(),
            font_size_pt: sti.font_size_pt,
            color_rgba: sti.color_rgba,
            bold: sti.bold,
            italic: sti.italic,
            align: crate::text::TextAlign::Left,
        };
        assert!(worker
            .send(WorkerCommand::CommitTextBlock {
                generation: gen2,
                label: "Edit Serif".to_string(),
                page_index: 0,
                member_indices: vec![sobj.index],
                new_text: "Friday 18 May 2026".to_string(),
                style: keep_style,
                block_bounds_pt: sobj.bounds_pt,
                baseline_origin_pt: sti.baseline_origin_pt,
                line_height_pt: sti.font_size_pt * 1.25,
                rotation_deg: 0.0,
                original_was_subset: sti.is_subset,
                preserve_original_font: true,
                graveyard_id: 502,
            })
            .is_ok());
        let mut got_serif_commit = false;
        let mut serif_after = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && (!got_serif_commit || serif_after.is_none()) {
            for evt in worker.poll_events() {
                match evt {
                    WorkerEvent::TextBlockCommitted {
                        generation: g,
                        graveyard_id: 502,
                        fallback_reason,
                        ..
                    } if g == gen2 => {
                        assert!(
                            fallback_reason.is_none(),
                            "original font should be reused without fallback: {fallback_reason:?}"
                        );
                        got_serif_commit = true;
                    }
                    WorkerEvent::PageMutated {
                        generation: g,
                        objects,
                        ..
                    } if g == gen2 => serif_after = Some(objects),
                    other => panic!("unexpected serif event: {other:?}"),
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(got_serif_commit);
        let after_objs = serif_after.unwrap_or_else(|| panic!("missing serif PageMutated"));
        let after_ti = after_objs[0]
            .text_info
            .as_ref()
            .unwrap_or_else(|| panic!("missing after text_info"));
        assert_eq!(after_ti.text, "Friday 18 May 2026");
        assert_eq!(
            after_ti.raw_font_name, sti.raw_font_name,
            "original PDF font must stay identical after in-place edit"
        );
    }
}
