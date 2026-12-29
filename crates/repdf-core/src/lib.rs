//! Core domain library for **RE PDF**.
//!
//! Strictly decoupled from the GUI layer (`repdf-ui`). All PDFium calls must
//! remain isolated on a single dedicated worker thread because PDFium itself is
//! not safe for concurrent multi-threaded mutation.

pub mod accessibility;
pub mod annotations;
pub mod attachments;
pub mod audit;
pub mod batch_redact;
pub mod cache;
pub mod compare;
pub mod convert;
pub mod coords;
pub mod digisig;
pub mod document;
pub mod error;
pub mod fixtures;
pub mod fonts;
pub mod form_author;
pub mod forms;
pub mod history;
pub mod layers;
pub mod links;
pub mod metadata;
pub mod navigation;
pub mod ocr;
pub mod ocr_enhance;
pub mod pages;
pub mod pdfium_loader;
pub mod polish;
pub mod prefs;
pub mod printing;
pub mod redaction;
pub mod save;
pub mod security;
pub mod signatures;
pub mod stream_patch;
pub mod text;
pub mod worker;
pub mod xfdf;

pub use accessibility::{
    A11yCheckItem, A11ySeverity, AccessibilityReport, TagNodeSummary, apply_accessibility_fixes,
    inspect_accessibility,
};
pub use annotations::{NewAnnotation, add_annotation_to_bytes};
pub use attachments::{
    AttachmentInfo, add_attachment, delete_attachment, extract_attachment, list_attachments,
};
pub use audit::{
    OptimizeOptions, PdfACheckItem, SpaceAuditCategory, SpaceAuditReport, audit_pdf_space,
    optimize_pdf_advanced, validate_pdfa_2b,
};
pub use batch_redact::{
    RedactPatternKind, RedactionVerificationReport, find_sensitive_terms, verify_terms_absent,
};
pub use cache::{ByteBoundedLruCache, DEFAULT_PAGE_CACHE_BYTES, DEFAULT_THUMB_CACHE_BYTES};
pub use compare::{
    CompareReport, PageTextDiff, compare_pdf_text, compute_visual_diff_percent,
};
pub use convert::{
    create_pdf_from_images, create_pdf_from_text, export_docx, export_html, export_pages_text,
    export_plain_text, export_rgba_image, export_rtf,
};
pub use coords::{
    AffineMatrix, HandleKind, PageCoordinateTransform, PdfRectPt, Point2D, ScreenRect, SnapGuide,
    SnapResult, compute_snap_guides, hit_test_topmost, resize_pdf_rect, select_in_marquee,
};
pub use digisig::{DigitalSignatureInfo, inspect_digital_signatures};
pub use document::{
    DEFAULT_MAX_TEXTURE_SIDE, DocumentSummary, ImageCrop, LOGICAL_PX_PER_PT,
    MAX_SINGLE_PAGE_BYTES, MAX_ZOOM, MIN_ZOOM, PageMetrics, PageObjectKind, PageObjectSummary,
    RenderDimensions, RenderKind, THUMBNAIL_MAX_SIDE_PX, compute_fit_page_zoom,
    compute_fit_width_zoom, compute_page_render_dimensions, compute_thumbnail_dimensions,
};
pub use error::CoreError;
pub use fonts::{
    ParsedPdfFontName, ResolvedFont, Std14Fallback, SystemFontCatalog,
    check_font_bytes_glyph_coverage, missing_glyphs_in_font_bytes, normalize_known_font_family,
    parse_subset_font_name, parse_subset_font_name_with_family,
};
pub use forms::{
    FormFieldInfo, FormFieldKind, FormFieldUpdate, apply_form_values, flatten_acroforms,
    inspect_form_fields,
};
pub use form_author::{
    AuthoredFieldMeta, NewFormFieldSpec, add_form_field, clear_form_values, delete_form_field,
    eval_calc_formula, inspect_authored_field_meta, recalculate_form_fields, update_form_field,
};
pub use history::{Command, DocumentCommand, HistoryStack};
pub use layers::{LayerInfo, inspect_layers, set_layer_visibility};
pub use links::{LinkInfo, LinkTarget, add_link, delete_link, list_links};
pub use metadata::{
    DiffKind, MetadataDiffEntry, MetadataDocument, MetadataMutation, PdfDate, PrivacyAuditReport,
    PrivacyRiskLevel, STANDARD_INFO_KEYS, TrappedValue, apply_metadata_to_doc, audit_privacy_risks,
    build_synced_xmp_packet, diff_metadata, read_metadata_from_bytes, read_metadata_from_doc,
    validate_xml_well_formed,
};
pub use navigation::{
    BookmarkNode, FilteredBookmark, PALETTE_COMMANDS, PaletteCommand, RecoveryEntry, SearchHit,
    ViewLayout, clear_recovery_entry, default_recovery_dir, extract_bookmarks,
    filter_bookmarks, filter_palette_commands, list_recovery_entries, make_search_snippet,
    resolve_page_labels, save_recovery_snapshot,
};
pub use ocr::{OcrWordResult, embed_invisible_ocr_layer, run_windows_ocr_rgba};
pub use ocr_enhance::{
    OcrPreprocessOptions, OcrVerifyWord, estimate_skew_angle_deg, preprocess_rgba_for_ocr,
    score_ocr_word_confidence,
};
pub use pages::{
    CropMarginsPt, PageOperation, apply_page_operation, delete_pages, duplicate_pages,
    extract_pages, insert_blank_page, merge_pdfs, parse_page_ranges, reorder_pages,
    reset_page_crop_box, rotate_pages, set_page_crop_margins,
};
pub use pdfium_loader::{
    PDFIUM_DLL_ENV_VAR, PdfiumSearchConfig, candidate_pdfium_paths, load_pdfium,
    load_pdfium_from_path, locate_pdfium_library,
};
pub use polish::{
    BatesOptions, HeaderFooterOptions, WatermarkOptions, apply_background_color,
    apply_bates_numbering, apply_headers_footers, apply_watermark,
};
pub use prefs::{AppPreferences, app_data_dir, default_prefs_path, load_preferences, save_preferences};
pub use printing::{
    PrintLayout, PrintSettings, PrintSizing, build_print_ready_pdf, compute_booklet_sheets,
    open_windows_print_dialog,
};
pub use redaction::{
    RedactionMark, RedactionSummary, apply_redactions, verify_redacted_text_absent,
};
pub use save::{Stage2SaveOptions, atomic_temp_path, commit_stage2_atomic};
pub use security::{
    EncryptionMode, SecuritySettings, SecuritySummary, apply_security_settings, inspect_security,
    remove_security,
};
pub use signatures::{
    SavedSignature, default_signature_vault_dir, delete_signature, list_signatures,
    rasterize_signature_strokes, save_signature_png,
};
pub use stream_patch::{
    OriginalObjMeta, PagePatchOp, PageStreamPatch, PatchedTextPayload, StreamPatchOutcome,
    apply_stream_patches, check_page_font_missing_chars,
};
pub use text::{
    TextAlign, TextBlock, TextObjectInfo, TextRun, TextStyle, cluster_text_runs,
    cluster_text_runs_with_paths, compute_aligned_line_x, estimate_text_width_pt,
    find_block_for_object,
};
pub use worker::{DocumentWorker, WorkerCommand, WorkerEvent};
pub use xfdf::{
    CommentSummary, StampPreset, add_stamp_annotation, export_xfdf, import_xfdf, list_comments,
};
