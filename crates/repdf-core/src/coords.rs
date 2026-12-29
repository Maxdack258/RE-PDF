//! Strict coordinate conversion between `ScreenSpace` and `PdfPageSpace`,
//! plus hit-testing, marquee selection, resize math, and snap-guide solving.
//!
//! - **`PdfPageSpace`**: bottom-left origin in PDF points (`1 pt = 1/72 in`),
//!   unrotated user space relative to the page's `CropBox`.
//! - **`ScreenSpace`**: top-left origin in UI logical points within the rendered
//!   page rectangle, accounting for `/Rotate` (`0°`, `90°`, `180°`, `270°`).

/// Simple 2D point in PDF page space or screen space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point2D {
    pub x: f32,
    pub y: f32,
}

impl Point2D {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// Axis-aligned rectangle in PDF page space (`left <= right`, `bottom <= top`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PdfRectPt {
    pub left: f32,
    pub bottom: f32,
    pub right: f32,
    pub top: f32,
}

impl PdfRectPt {
    pub const fn new(left: f32, bottom: f32, right: f32, top: f32) -> Self {
        Self {
            left,
            bottom,
            right,
            top,
        }
    }

    pub fn normalized(self) -> Self {
        Self {
            left: self.left.min(self.right),
            bottom: self.bottom.min(self.top),
            right: self.left.max(self.right),
            top: self.bottom.max(self.top),
        }
    }

    pub fn width(self) -> f32 {
        (self.right - self.left).abs()
    }

    pub fn height(self) -> f32 {
        (self.top - self.bottom).abs()
    }

    pub fn center(self) -> Point2D {
        Point2D::new(
            (self.left + self.right) * 0.5,
            (self.bottom + self.top) * 0.5,
        )
    }

    pub fn contains_point(self, p: Point2D) -> bool {
        let r = self.normalized();
        p.x >= r.left && p.x <= r.right && p.y >= r.bottom && p.y <= r.top
    }

    pub fn intersects(self, other: Self) -> bool {
        let a = self.normalized();
        let b = other.normalized();
        a.left <= b.right && a.right >= b.left && a.bottom <= b.top && a.top >= b.bottom
    }

    pub fn union(self, other: Self) -> Self {
        let a = self.normalized();
        let b = other.normalized();
        Self {
            left: a.left.min(b.left),
            bottom: a.bottom.min(b.bottom),
            right: a.right.max(b.right),
            top: a.top.max(b.top),
        }
    }

    pub fn translated(self, dx: f32, dy: f32) -> Self {
        Self::new(
            self.left + dx,
            self.bottom + dy,
            self.right + dx,
            self.top + dy,
        )
    }
}

/// Axis-aligned rectangle in screen/canvas space (`min_x <= max_x`, `min_y <= max_y`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenRect {
    pub min_x: f32,
    pub min_y: f32,
    pub max_x: f32,
    pub max_y: f32,
}

impl ScreenRect {
    pub const fn new(min_x: f32, min_y: f32, max_x: f32, max_y: f32) -> Self {
        Self {
            min_x,
            min_y,
            max_x,
            max_y,
        }
    }

    pub fn width(self) -> f32 {
        (self.max_x - self.min_x).abs()
    }

    pub fn height(self) -> f32 {
        (self.max_y - self.min_y).abs()
    }

    pub fn normalized(self) -> Self {
        Self {
            min_x: self.min_x.min(self.max_x),
            min_y: self.min_y.min(self.max_y),
            max_x: self.min_x.max(self.max_x),
            max_y: self.min_y.max(self.max_y),
        }
    }

    pub fn center(self) -> Point2D {
        Point2D::new(
            (self.min_x + self.max_x) * 0.5,
            (self.min_y + self.max_y) * 0.5,
        )
    }
}

/// Bidirectional transform between unrotated PDF page points (`CropBox`-relative)
/// and rendered top-left screen coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageCoordinateTransform {
    /// Page `CropBox` (or `MediaBox` fallback) in PDF points.
    pub crop_box: PdfRectPt,
    /// Intrinsic clockwise page rotation normalized to `{0, 90, 180, 270}`.
    pub rotation_degrees: u16,
    /// Rendered rectangle on screen in UI logical points.
    pub screen_rect: ScreenRect,
}

impl PageCoordinateTransform {
    pub fn new(crop_box: PdfRectPt, rotation_degrees: u16, screen_rect: ScreenRect) -> Self {
        let norm_rot = (rotation_degrees / 90 * 90) % 360;
        Self {
            crop_box: crop_box.normalized(),
            rotation_degrees: norm_rot,
            screen_rect: screen_rect.normalized(),
        }
    }

    /// Returns `(normalized_u, normalized_v)` in `[0, 1]` before rotation, where
    /// `u = 0` is `crop_box.left`, `v = 0` is `crop_box.top` (screen top at 0°).
    pub fn pdf_to_screen(&self, p: Point2D) -> Point2D {
        let cw = self.crop_box.width().max(1e-3);
        let ch = self.crop_box.height().max(1e-3);

        // Unrotated fraction from bottom-left origin of CropBox.
        let fx = (p.x - self.crop_box.left) / cw;
        let fy = (p.y - self.crop_box.bottom) / ch;

        // Clockwise /Rotate maps unrotated (fx, fy) to top-left screen fractions (sx, sy).
        let (sx, sy) = match self.rotation_degrees {
            90 => (fy, fx),
            180 => (1.0 - fx, fy),
            270 => (1.0 - fy, 1.0 - fx),
            _ => (fx, 1.0 - fy),
        };

        Point2D::new(
            self.screen_rect.min_x + sx * self.screen_rect.width(),
            self.screen_rect.min_y + sy * self.screen_rect.height(),
        )
    }

    /// Converts a screen-space point back into unrotated PDF page points.
    pub fn screen_to_pdf(&self, s: Point2D) -> Point2D {
        let sw = self.screen_rect.width().max(1e-3);
        let sh = self.screen_rect.height().max(1e-3);
        let sx = (s.x - self.screen_rect.min_x) / sw;
        let sy = (s.y - self.screen_rect.min_y) / sh;

        let (fx, fy) = match self.rotation_degrees {
            90 => (sy, sx),
            180 => (1.0 - sx, sy),
            270 => (1.0 - sy, 1.0 - sx),
            _ => (sx, 1.0 - sy),
        };

        Point2D::new(
            self.crop_box.left + fx * self.crop_box.width(),
            self.crop_box.bottom + fy * self.crop_box.height(),
        )
    }

    /// Maps an axis-aligned PDF bounding box into its enclosing screen rectangle.
    pub fn pdf_rect_to_screen(&self, rect: PdfRectPt) -> ScreenRect {
        let r = rect.normalized();
        let corners = [
            self.pdf_to_screen(Point2D::new(r.left, r.bottom)),
            self.pdf_to_screen(Point2D::new(r.right, r.bottom)),
            self.pdf_to_screen(Point2D::new(r.right, r.top)),
            self.pdf_to_screen(Point2D::new(r.left, r.top)),
        ];
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for c in corners {
            min_x = min_x.min(c.x);
            min_y = min_y.min(c.y);
            max_x = max_x.max(c.x);
            max_y = max_y.max(c.y);
        }
        ScreenRect::new(min_x, min_y, max_x, max_y)
    }

    /// Maps a screen-space rectangle (e.g., marquee or dropped image) into PDF points.
    pub fn screen_rect_to_pdf(&self, rect: ScreenRect) -> PdfRectPt {
        let r = rect.normalized();
        let corners = [
            self.screen_to_pdf(Point2D::new(r.min_x, r.min_y)),
            self.screen_to_pdf(Point2D::new(r.max_x, r.min_y)),
            self.screen_to_pdf(Point2D::new(r.max_x, r.max_y)),
            self.screen_to_pdf(Point2D::new(r.min_x, r.max_y)),
        ];
        let mut left = f32::INFINITY;
        let mut bottom = f32::INFINITY;
        let mut right = f32::NEG_INFINITY;
        let mut top = f32::NEG_INFINITY;
        for c in corners {
            left = left.min(c.x);
            bottom = bottom.min(c.y);
            right = right.max(c.x);
            top = top.max(c.y);
        }
        PdfRectPt::new(left, bottom, right, top)
    }

    /// Converts a screen-space drag delta `(dx, dy)` into PDF-space `(dpx, dpy)`.
    pub fn screen_delta_to_pdf(&self, dx: f32, dy: f32) -> Point2D {
        let a = self.screen_to_pdf(Point2D::new(self.screen_rect.min_x, self.screen_rect.min_y));
        let b = self.screen_to_pdf(Point2D::new(
            self.screen_rect.min_x + dx,
            self.screen_rect.min_y + dy,
        ));
        Point2D::new(b.x - a.x, b.y - a.y)
    }

    /// Average scale factor from PDF points to screen UI points.
    pub fn scale(&self) -> f32 {
        let cw = self.crop_box.width().max(1e-3);
        let sw = if self.rotation_degrees == 90 || self.rotation_degrees == 270 {
            self.screen_rect.height()
        } else {
            self.screen_rect.width()
        };
        (sw / cw).max(1e-4)
    }
}

/// 6-element PDF affine transform matrix `[a, b, c, d, e, f]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AffineMatrix {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

impl AffineMatrix {
    pub const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    pub const fn new(a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) -> Self {
        Self { a, b, c, d, e, f }
    }

    /// Transforms a 2D point using PDF row-vector convention (`[x y 1] * M`).
    pub fn transform_point(self, p: Point2D) -> Point2D {
        Point2D::new(
            p.x * self.a + p.y * self.c + self.e,
            p.x * self.b + p.y * self.d + self.f,
        )
    }

    /// Multiplies `self` by `next` in PDF row-vector convention (`p * self * next`).
    pub fn then(self, next: Self) -> Self {
        Self {
            a: self.a * next.a + self.b * next.c,
            b: self.a * next.b + self.b * next.d,
            c: self.c * next.a + self.d * next.c,
            d: self.c * next.b + self.d * next.d,
            e: self.e * next.a + self.f * next.c + next.e,
            f: self.e * next.b + self.f * next.d + next.f,
        }
    }

    pub fn translated(self, dx: f32, dy: f32) -> Self {
        self.then(Self::new(1.0, 0.0, 0.0, 1.0, dx, dy))
    }

    /// Scales around an anchor point in PDF page space.
    pub fn scaled_around(self, anchor: Point2D, sx: f32, sy: f32) -> Self {
        self.translated(-anchor.x, -anchor.y)
            .then(Self::new(sx, 0.0, 0.0, sy, 0.0, 0.0))
            .translated(anchor.x, anchor.y)
    }

    /// Rotates counter-clockwise by `radians` around `anchor` in PDF page space.
    pub fn rotated_around(self, anchor: Point2D, radians: f32) -> Self {
        let (sin, cos) = radians.sin_cos();
        self.translated(-anchor.x, -anchor.y)
            .then(Self::new(cos, sin, -sin, cos, 0.0, 0.0))
            .translated(anchor.x, anchor.y)
    }

    /// Returns the approximate rotation angle of the matrix's X basis vector in degrees.
    pub fn rotation_degrees(self) -> f32 {
        self.b.atan2(self.a).to_degrees()
    }

    pub fn apply(self, p: Point2D) -> Point2D {
        Point2D::new(
            self.a * p.x + self.c * p.y + self.e,
            self.b * p.x + self.d * p.y + self.f,
        )
    }
}

/// Which resize/rotation handle is being dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleKind {
    TopLeft,
    TopCenter,
    TopRight,
    MiddleRight,
    BottomRight,
    BottomCenter,
    BottomLeft,
    MiddleLeft,
    Rotate,
}

/// Computes a resized PDF bounding box from `initial` when dragging `handle` to
/// `pointer_pdf`. When `lock_aspect` is `true`, preserves the initial aspect ratio.
pub fn resize_pdf_rect(
    initial: PdfRectPt,
    handle: HandleKind,
    pointer_pdf: Point2D,
    lock_aspect: bool,
    min_size_pt: f32,
) -> PdfRectPt {
    let min_s = min_size_pt.max(2.0);
    let r = initial.normalized();
    let init_w = r.width().max(min_s);
    let init_h = r.height().max(min_s);
    let aspect = init_w / init_h;

    let mut left = r.left;
    let mut right = r.right;
    let mut bottom = r.bottom;
    let mut top = r.top;

    match handle {
        HandleKind::TopLeft => {
            left = pointer_pdf.x.min(right - min_s);
            top = pointer_pdf.y.max(bottom + min_s);
        }
        HandleKind::TopCenter => {
            top = pointer_pdf.y.max(bottom + min_s);
        }
        HandleKind::TopRight => {
            right = pointer_pdf.x.max(left + min_s);
            top = pointer_pdf.y.max(bottom + min_s);
        }
        HandleKind::MiddleRight => {
            right = pointer_pdf.x.max(left + min_s);
        }
        HandleKind::BottomRight => {
            right = pointer_pdf.x.max(left + min_s);
            bottom = pointer_pdf.y.min(top - min_s);
        }
        HandleKind::BottomCenter => {
            bottom = pointer_pdf.y.min(top - min_s);
        }
        HandleKind::BottomLeft => {
            left = pointer_pdf.x.min(right - min_s);
            bottom = pointer_pdf.y.min(top - min_s);
        }
        HandleKind::MiddleLeft => {
            left = pointer_pdf.x.min(right - min_s);
        }
        HandleKind::Rotate => return r,
    }

    if lock_aspect {
        let is_corner = matches!(
            handle,
            HandleKind::TopLeft
                | HandleKind::TopRight
                | HandleKind::BottomRight
                | HandleKind::BottomLeft
        );
        if is_corner {
            let new_w = (right - left).max(min_s);
            let new_h = (top - bottom).max(min_s);
            let (locked_w, locked_h) = if new_w / aspect >= new_h {
                (new_w, (new_w / aspect).max(min_s))
            } else {
                ((new_h * aspect).max(min_s), new_h)
            };
            match handle {
                HandleKind::TopLeft => {
                    left = right - locked_w;
                    top = bottom + locked_h;
                }
                HandleKind::TopRight => {
                    right = left + locked_w;
                    top = bottom + locked_h;
                }
                HandleKind::BottomRight => {
                    right = left + locked_w;
                    bottom = top - locked_h;
                }
                HandleKind::BottomLeft => {
                    left = right - locked_w;
                    bottom = top - locked_h;
                }
                _ => {}
            }
        }
    }

    PdfRectPt::new(left, bottom, right, top)
}

/// Alignment guide line emitted by the smart snap solver (in PDF page points).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SnapGuide {
    /// Vertical guide at constant `x` spanning `[y_start, y_end]`.
    Vertical { x: f32, y_start: f32, y_end: f32 },
    /// Horizontal guide at constant `y` spanning `[x_start, x_end]`.
    Horizontal { y: f32, x_start: f32, x_end: f32 },
}

/// Result of snapping a dragged bounding box to page margins, page center, and sibling objects.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapResult {
    pub dx: f32,
    pub dy: f32,
    pub guides: Vec<SnapGuide>,
}

/// Computes smart alignment snapping for `moving_rect` against page bounds, margins
/// (`margin_pt`), page center, and other object bounding boxes.
pub fn compute_snap_guides(
    moving_rect: PdfRectPt,
    page_bounds: PdfRectPt,
    margin_pt: f32,
    other_objects: &[PdfRectPt],
    threshold_pt: f32,
) -> SnapResult {
    let m = moving_rect.normalized();
    let p = page_bounds.normalized();
    let m_cx = (m.left + m.right) * 0.5;
    let m_cy = (m.bottom + m.top) * 0.5;

    let mut x_targets = vec![
        (p.left + margin_pt, p.bottom, p.top),
        (p.right - margin_pt, p.bottom, p.top),
        ((p.left + p.right) * 0.5, p.bottom, p.top),
    ];
    let mut y_targets = vec![
        (p.bottom + margin_pt, p.left, p.right),
        (p.top - margin_pt, p.left, p.right),
        ((p.bottom + p.top) * 0.5, p.left, p.right),
    ];

    for other in other_objects {
        let o = other.normalized();
        let o_cx = (o.left + o.right) * 0.5;
        let o_cy = (o.bottom + o.top) * 0.5;
        let span_y_lo = o.bottom.min(m.bottom);
        let span_y_hi = o.top.max(m.top);
        x_targets.push((o.left, span_y_lo, span_y_hi));
        x_targets.push((o_cx, span_y_lo, span_y_hi));
        x_targets.push((o.right, span_y_lo, span_y_hi));

        let span_x_lo = o.left.min(m.left);
        let span_x_hi = o.right.max(m.right);
        y_targets.push((o.bottom, span_x_lo, span_x_hi));
        y_targets.push((o_cy, span_x_lo, span_x_hi));
        y_targets.push((o.top, span_x_lo, span_x_hi));
    }

    let mut best_x: Option<(f32, f32, f32, f32)> = None;
    for candidate_x in [m.left, m_cx, m.right] {
        for &(tx, y0, y1) in &x_targets {
            let delta = tx - candidate_x;
            if delta.abs() <= threshold_pt
                && best_x.is_none_or(|(bd, _, _, _)| delta.abs() < bd.abs())
            {
                best_x = Some((delta, tx, y0, y1));
            }
        }
    }

    let mut best_y: Option<(f32, f32, f32, f32)> = None;
    for candidate_y in [m.bottom, m_cy, m.top] {
        for &(ty, x0, x1) in &y_targets {
            let delta = ty - candidate_y;
            if delta.abs() <= threshold_pt
                && best_y.is_none_or(|(bd, _, _, _)| delta.abs() < bd.abs())
            {
                best_y = Some((delta, ty, x0, x1));
            }
        }
    }

    let mut guides = Vec::new();
    let dx = match best_x {
        Some((d, x, y_start, y_end)) => {
            guides.push(SnapGuide::Vertical { x, y_start, y_end });
            d
        }
        None => 0.0,
    };
    let dy = match best_y {
        Some((d, y, x_start, x_end)) => {
            guides.push(SnapGuide::Horizontal { y, x_start, x_end });
            d
        }
        None => 0.0,
    };

    SnapResult { dx, dy, guides }
}

/// Hit-tests objects from topmost (last index) to bottommost, returning the index.
pub fn hit_test_topmost(objects: &[PdfRectPt], point: Point2D, tolerance_pt: f32) -> Option<usize> {
    let tol = tolerance_pt.max(0.0);
    for (idx, rect) in objects.iter().enumerate().rev() {
        let r = rect.normalized();
        let expanded = PdfRectPt::new(r.left - tol, r.bottom - tol, r.right + tol, r.top + tol);
        if expanded.contains_point(point) {
            return Some(idx);
        }
    }
    None
}

/// Returns all object indices intersecting the marquee rectangle.
pub fn select_in_marquee(objects: &[PdfRectPt], marquee: PdfRectPt) -> Vec<usize> {
    let m = marquee.normalized();
    objects
        .iter()
        .enumerate()
        .filter(|(_, r)| r.intersects(m))
        .map(|(idx, _)| idx)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_pdf_round_trip_all_rotations_and_cropbox_offsets() {
        let crop = PdfRectPt::new(18.0, 24.0, 613.0, 866.0);
        let screen = ScreenRect::new(100.0, 50.0, 695.0, 892.0);
        let samples = [
            Point2D::new(18.0, 24.0),
            Point2D::new(613.0, 866.0),
            Point2D::new(200.0, 540.0),
            Point2D::new(480.5, 190.25),
        ];

        for rot in [0_u16, 90, 180, 270] {
            let xform = PageCoordinateTransform::new(crop, rot, screen);
            for pt in samples {
                let sc = xform.pdf_to_screen(pt);
                let back = xform.screen_to_pdf(sc);
                assert!(
                    (back.x - pt.x).abs() < 0.01 && (back.y - pt.y).abs() < 0.01,
                    "rotation {rot}: {pt:?} -> {sc:?} -> {back:?}"
                );
            }
        }
    }

    #[test]
    fn snap_guides_align_to_margin_and_neighbor() {
        let page = PdfRectPt::new(0.0, 0.0, 595.0, 842.0);
        let moving = PdfRectPt::new(38.0, 400.0, 138.0, 460.0);
        let neighbor = PdfRectPt::new(200.0, 402.0, 300.0, 462.0);

        let snap = compute_snap_guides(moving, page, 36.0, &[neighbor], 5.0);
        assert!((snap.dx - (-2.0)).abs() < 0.001, "expected snap left to 36pt margin");
        assert!((snap.dy - 2.0).abs() < 0.001, "expected snap bottom to 402pt neighbor");
        assert_eq!(snap.guides.len(), 2);
    }

    #[test]
    fn hit_test_prefers_topmost_object() {
        let bottom = PdfRectPt::new(10.0, 10.0, 100.0, 100.0);
        let top = PdfRectPt::new(40.0, 40.0, 90.0, 90.0);
        assert_eq!(
            hit_test_topmost(&[bottom, top], Point2D::new(50.0, 50.0), 0.0),
            Some(1)
        );
        assert_eq!(
            hit_test_topmost(&[bottom, top], Point2D::new(20.0, 20.0), 0.0),
            Some(0)
        );
        assert_eq!(
            hit_test_topmost(&[bottom, top], Point2D::new(150.0, 150.0), 0.0),
            None
        );
    }

    #[test]
    fn corner_resize_with_aspect_lock_preserves_ratio() {
        let init = PdfRectPt::new(100.0, 100.0, 300.0, 200.0); // 2:1
        let resized = resize_pdf_rect(
            init,
            HandleKind::TopRight,
            Point2D::new(400.0, 220.0),
            true,
            10.0,
        );
        let ratio = resized.width() / resized.height();
        assert!((ratio - 2.0).abs() < 0.01, "expected ratio 2.0, got {ratio}");
    }
}
