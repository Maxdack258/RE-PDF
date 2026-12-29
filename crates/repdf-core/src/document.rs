//! Document metadata snapshots, page geometry metrics, object summaries, and
//! DPI-aware sizing math.

use crate::coords::{AffineMatrix, PdfRectPt};
use crate::text::TextObjectInfo;
use std::path::PathBuf;

/// Standard logical pixels per inch assumed by desktop layouts (`96 / 72` px per PDF point).
pub const LOGICAL_PX_PER_PT: f32 = 96.0 / 72.0;

/// Minimum allowed zoom factor (`10%`).
pub const MIN_ZOOM: f32 = 0.10;

/// Maximum allowed zoom factor (`600%`).
pub const MAX_ZOOM: f32 = 6.00;

/// Maximum texture edge requested from the worker (also clamped to GPU limit).
pub const DEFAULT_MAX_TEXTURE_SIDE: u32 = 4096;

/// Maximum uncompressed RGBA byte size for a single rasterized page (`36 MiB`).
pub const MAX_SINGLE_PAGE_BYTES: usize = 36 * 1024 * 1024;

/// Maximum pixel width or height for a sidebar thumbnail.
pub const THUMBNAIL_MAX_SIDE_PX: u32 = 160;

/// Whether a raster request targets the main canvas or the thumbnail rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenderKind {
    /// Main high-DPI document canvas.
    Page,
    /// Low-resolution page thumbnail for the left rail.
    Thumbnail,
}

/// High-level classification of an inspectable `PdfPageObject`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PageObjectKind {
    Text,
    Image,
    Path,
    Shading,
    XObjectForm,
    Unsupported,
}

impl PageObjectKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Image => "Image",
            Self::Path => "Path",
            Self::Shading => "Shading",
            Self::XObjectForm => "Form XObject",
            Self::Unsupported => "Object",
        }
    }
}

/// Non-destructive normalized image crop fractions (`0.0..=0.45` per edge).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageCrop {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Default for ImageCrop {
    fn default() -> Self {
        Self::NONE
    }
}

impl ImageCrop {
    pub const NONE: Self = Self {
        left: 0.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    };

    pub fn clamped(self) -> Self {
        let mut left = self.left.clamp(0.0, 0.45);
        let mut right = self.right.clamp(0.0, 0.45);
        let mut top = self.top.clamp(0.0, 0.45);
        let mut bottom = self.bottom.clamp(0.0, 0.45);
        if left + right > 0.90 {
            let scale = 0.90 / (left + right);
            left *= scale;
            right *= scale;
        }
        if top + bottom > 0.90 {
            let scale = 0.90 / (top + bottom);
            top *= scale;
            bottom *= scale;
        }
        Self {
            left,
            top,
            right,
            bottom,
        }
    }
}

/// Serializable summary of one page object for hit-testing, overlays, and the inspector.
#[derive(Debug, Clone, PartialEq)]
pub struct PageObjectSummary {
    /// Index in the page's z-order collection (`0` = backmost).
    pub index: usize,
    /// Object classification.
    pub kind: PageObjectKind,
    /// Axis-aligned bounding box in unrotated PDF page points.
    pub bounds_pt: PdfRectPt,
    /// Current 6-element PDF affine matrix.
    pub matrix: AffineMatrix,
    /// Normalized opacity (`0.0..=1.0`).
    pub opacity: f32,
    /// Short human-readable label (e.g. text snippet or image dimensions).
    pub label: String,
    /// Intrinsic pixel dimensions for `Image` objects.
    pub image_size_px: Option<(u32, u32)>,
    /// Current non-destructive crop settings for `Image` objects.
    pub image_crop: Option<ImageCrop>,
    /// Detailed font/text metadata for `Text` objects (Phase 4 clustering & inline edit).
    pub text_info: Option<TextObjectInfo>,
}

/// Displayed page size and rotation metadata for one page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageMetrics {
    /// Page width in PDF points (`1 pt = 1/72 in`), accounting for intrinsic `/Rotate`.
    pub width_pt: f32,
    /// Page height in PDF points (`1 pt = 1/72 in`), accounting for intrinsic `/Rotate`.
    pub height_pt: f32,
    /// Unrotated `CropBox` (or `MediaBox` fallback) in PDF points.
    pub crop_box: PdfRectPt,
    /// Intrinsic clockwise page rotation in degrees (`0`, `90`, `180`, `270`).
    pub rotation_degrees: u16,
}

impl PageMetrics {
    /// Logical UI size (`egui` points) at `zoom = 1.0`.
    pub fn logical_size(&self, zoom: f32) -> (f32, f32) {
        let scale = LOGICAL_PX_PER_PT * zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        (
            (self.width_pt * scale).max(1.0),
            (self.height_pt * scale).max(1.0),
        )
    }

    /// Aspect ratio (`width / height`), safely guarded against degenerate sizes.
    pub fn aspect_ratio(&self) -> f32 {
        if self.height_pt <= f32::EPSILON {
            1.0
        } else {
            (self.width_pt / self.height_pt).max(0.05)
        }
    }
}

/// Lightweight summary sent from the worker when a document opens.
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentSummary {
    /// Display filename or title label.
    pub display_name: String,
    /// Disk path when opened from a file (absent for in-memory byte opens).
    pub source_path: Option<PathBuf>,
    /// Optional document `/Title` metadata entry.
    pub title: Option<String>,
    /// Optional document `/Author` metadata entry.
    pub author: Option<String>,
    /// PDF version string reported by PDFium (e.g., `"1.5"`).
    pub pdf_version: Option<String>,
    /// Per-page dimensions and rotation in display order.
    pub pages: Vec<PageMetrics>,
}

impl DocumentSummary {
    /// Total number of pages in the document.
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }
}

/// Pixel dimensions computed for a rasterization request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RenderDimensions {
    /// Target bitmap width in physical pixels.
    pub width_px: u32,
    /// Target bitmap height in physical pixels.
    pub height_px: u32,
}

impl RenderDimensions {
    /// Uncompressed RGBA8 byte size required for this bitmap.
    pub fn rgba_bytes(self) -> usize {
        (self.width_px as usize)
            .saturating_mul(self.height_px as usize)
            .saturating_mul(4)
    }
}

/// Computes exact DPI-scaled raster dimensions for a page, clamped to GPU and
/// per-page byte limits while preserving aspect ratio.
pub fn compute_page_render_dimensions(
    page: PageMetrics,
    zoom: f32,
    pixels_per_point: f32,
    max_texture_side: u32,
    max_bytes: usize,
) -> RenderDimensions {
    let safe_ppp = if pixels_per_point.is_finite() && pixels_per_point > 0.0 {
        pixels_per_point
    } else {
        1.0
    };
    let scale = LOGICAL_PX_PER_PT * zoom.clamp(MIN_ZOOM, MAX_ZOOM) * safe_ppp;
    let mut width = (page.width_pt.max(1.0) * scale).max(1.0);
    let mut height = (page.height_pt.max(1.0) * scale).max(1.0);

    let side_cap = max_texture_side.clamp(64, DEFAULT_MAX_TEXTURE_SIDE) as f32;
    let largest_side = width.max(height);
    if largest_side > side_cap {
        let ratio = side_cap / largest_side;
        width *= ratio;
        height *= ratio;
    }

    let max_pixels = (max_bytes / 4).max(64 * 64) as f32;
    let pixels = width * height;
    if pixels > max_pixels {
        let ratio = (max_pixels / pixels).sqrt();
        width *= ratio;
        height *= ratio;
    }

    RenderDimensions {
        width_px: width.round().max(1.0) as u32,
        height_px: height.round().max(1.0) as u32,
    }
}

/// Computes thumbnail raster dimensions fitting inside `max_side_px`.
pub fn compute_thumbnail_dimensions(page: PageMetrics, max_side_px: u32) -> RenderDimensions {
    let safe_max = max_side_px.clamp(32, 512) as f32;
    let w = page.width_pt.max(1.0);
    let h = page.height_pt.max(1.0);
    let scale = safe_max / w.max(h);
    RenderDimensions {
        width_px: (w * scale).round().max(1.0) as u32,
        height_px: (h * scale).round().max(1.0) as u32,
    }
}

/// Computes the zoom factor that fits `page_width_pt` cleanly inside `viewport_width`.
pub fn compute_fit_width_zoom(page_width_pt: f32, viewport_width: f32, padding: f32) -> f32 {
    let available = (viewport_width - padding).max(64.0);
    let base_w = (page_width_pt * LOGICAL_PX_PER_PT).max(1.0);
    (available / base_w).clamp(MIN_ZOOM, MAX_ZOOM)
}

/// Computes the zoom factor that fits the full page inside `(viewport_width, viewport_height)`.
pub fn compute_fit_page_zoom(
    page: PageMetrics,
    viewport_width: f32,
    viewport_height: f32,
    padding: f32,
) -> f32 {
    let avail_w = (viewport_width - padding).max(64.0);
    let avail_h = (viewport_height - padding).max(64.0);
    let base_w = (page.width_pt * LOGICAL_PX_PER_PT).max(1.0);
    let base_h = (page.height_pt * LOGICAL_PX_PER_PT).max(1.0);
    (avail_w / base_w)
        .min(avail_h / base_h)
        .clamp(MIN_ZOOM, MAX_ZOOM)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A4: PageMetrics = PageMetrics {
        width_pt: 595.0,
        height_pt: 842.0,
        crop_box: PdfRectPt::new(0.0, 0.0, 595.0, 842.0),
        rotation_degrees: 0,
    };

    #[test]
    fn a4_at_300_percent_1x_dpi_renders_full_resolution() {
        let dims = compute_page_render_dimensions(
            A4,
            3.0,
            1.0,
            DEFAULT_MAX_TEXTURE_SIDE,
            MAX_SINGLE_PAGE_BYTES,
        );
        assert_eq!(dims.width_px, 2380);
        assert_eq!(dims.height_px, 3368);
        assert!(dims.rgba_bytes() <= MAX_SINGLE_PAGE_BYTES);
    }

    #[test]
    fn hidpi_extreme_zoom_respects_side_and_byte_caps() {
        let dims = compute_page_render_dimensions(A4, 6.0, 2.0, 4096, MAX_SINGLE_PAGE_BYTES);
        assert!(dims.width_px <= 4096);
        assert!(dims.height_px <= 4096);
        assert!(dims.rgba_bytes() <= MAX_SINGLE_PAGE_BYTES);

        let aspect_diff =
            ((dims.width_px as f32 / dims.height_px as f32) - A4.aspect_ratio()).abs();
        assert!(aspect_diff < 0.02, "aspect ratio drifted: {aspect_diff}");
    }

    #[test]
    fn thumbnail_fits_within_max_side_and_keeps_aspect() {
        let dims = compute_thumbnail_dimensions(A4, THUMBNAIL_MAX_SIDE_PX);
        assert_eq!(dims.height_px, THUMBNAIL_MAX_SIDE_PX);
        assert_eq!(dims.width_px, 113);
    }

    #[test]
    fn fit_width_and_fit_page_zoom_are_clamped_and_accurate() {
        let fit_w = compute_fit_width_zoom(595.0, 841.3333, 48.0);
        assert!((fit_w - 1.0).abs() < 0.01, "expected ~1.0, got {fit_w}");

        let fit_p = compute_fit_page_zoom(A4, 1200.0, 609.3333, 48.0);
        assert!((fit_p - 0.5).abs() < 0.01, "expected ~0.5, got {fit_p}");

        assert_eq!(compute_fit_width_zoom(595.0, 1.0, 48.0), MIN_ZOOM);
    }
}
