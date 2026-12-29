//! Text-run clustering engine and inline text-block layout math for **RE PDF**.
//!
//! Groups adjacent PDF text objects sharing baseline, font family/size, and
//! proximity into coherent editable lines and multi-line paragraphs/blocks so
//! users edit natural words and sentences instead of isolated glyph fragments.

use crate::coords::{PdfRectPt, Point2D};

/// Horizontal alignment applied when laying out edited or newly added text blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

impl TextAlign {
    pub fn label(self) -> &'static str {
        match self {
            Self::Left => "Left",
            Self::Center => "Center",
            Self::Right => "Right",
        }
    }
}

/// Complete visual styling for a text run or editable text block.
#[derive(Debug, Clone, PartialEq)]
pub struct TextStyle {
    /// Clean family name (subset tag like `ABCDEF+` already stripped).
    pub font_family: String,
    /// Effective display font size in PDF points (`pt`).
    pub font_size_pt: f32,
    /// RGBA fill color (`0..=255`).
    pub color_rgba: [u8; 4],
    pub bold: bool,
    pub italic: bool,
    pub align: TextAlign,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font_family: "Arial".to_string(),
            font_size_pt: 12.0,
            color_rgba: [42, 40, 37, 255],
            bold: false,
            italic: false,
            align: TextAlign::Left,
        }
    }
}

/// Raw metadata extracted for a single `PdfPageObject::Text` instance.
#[derive(Debug, Clone, PartialEq)]
pub struct TextObjectInfo {
    /// Full decoded text string of this object.
    pub text: String,
    /// Raw PDF `/BaseFont` name (may contain `ABCDEF+` subset prefix).
    pub raw_font_name: String,
    /// Cleaned display font family name.
    pub font_family: String,
    /// Whether the font carries a subset prefix or reports embedded subsetting.
    pub is_subset: bool,
    /// Whether the font program is embedded in the PDF.
    pub is_embedded: bool,
    /// Effective font size in PDF points (vertical scale factored in).
    pub font_size_pt: f32,
    /// RGBA fill color of the text object.
    pub color_rgba: [u8; 4],
    pub bold: bool,
    pub italic: bool,
    /// Baseline origin (`matrix.e`, `matrix.f`) in PDF points.
    pub baseline_origin_pt: Point2D,
}

/// Input run passed to [`cluster_text_runs`].
#[derive(Debug, Clone, PartialEq)]
pub struct TextRun {
    pub object_index: usize,
    pub bounds_pt: PdfRectPt,
    pub baseline_pt: Point2D,
    pub rotation_deg: f32,
    pub info: TextObjectInfo,
}

/// Coherent editable text line or stacked paragraph block clustered from raw PDF runs.
#[derive(Debug, Clone, PartialEq)]
pub struct TextBlock {
    /// Member `PdfPageObject` indices (original page z-order preserved on undo).
    pub member_object_indices: Vec<usize>,
    /// Union bounding rectangle covering all clustered runs.
    pub bounds_pt: PdfRectPt,
    /// First line baseline origin (`x`, `y`) in PDF points.
    pub baseline_origin_pt: Point2D,
    /// Estimated baseline-to-baseline spacing in PDF points.
    pub line_height_pt: f32,
    /// Combined editable string (lines separated with `\n`).
    pub text: String,
    /// Dominant visual style taken from the leading run.
    pub style: TextStyle,
    /// Raw PDF font name of the leading run.
    pub raw_font_name: String,
    /// True if any member run uses a subset font.
    pub has_subset_font: bool,
    /// Number of lines merged into this block.
    pub line_count: usize,
    /// Rotation angle in degrees (`0` for standard horizontal lines).
    pub rotation_deg: f32,
}

/// Internal clustered horizontal line before vertical paragraph grouping.
#[derive(Debug, Clone)]
struct ClusteredLine {
    runs: Vec<TextRun>,
    bounds_pt: PdfRectPt,
    baseline_y: f32,
    start_x: f32,
    font_size_pt: f32,
    text: String,
}

/// Groups raw [`TextRun`] items into coherent horizontal lines and tightly-wrapped
/// body paragraphs, refusing to merge across separating vector `Path` borders.
///
/// Runs that are rotated beyond ±5° remain individual editable blocks so rotated
/// labels or vertical axis ticks are never garbled into horizontal lines.
pub fn cluster_text_runs(runs: &[TextRun]) -> Vec<TextBlock> {
    cluster_text_runs_with_paths(runs, &[])
}

/// Border-aware variant of [`cluster_text_runs`] that uses page vector path bounds
/// (`PageObjectKind::Path`) to prevent merging text across table dividers, form
/// cell borders, or rounded header boxes.
pub fn cluster_text_runs_with_paths(runs: &[TextRun], path_bounds: &[PdfRectPt]) -> Vec<TextBlock> {
    if runs.is_empty() {
        return Vec::new();
    }

    let mut horizontal: Vec<TextRun> = Vec::new();
    let mut rotated_blocks: Vec<TextBlock> = Vec::new();

    for run in runs {
        if run.info.text.is_empty() {
            continue;
        }
        let norm_rot = run.rotation_deg.rem_euclid(360.0);
        let is_upright = norm_rot < 5.0 || norm_rot > 355.0;
        if is_upright {
            horizontal.push(run.clone());
        } else {
            rotated_blocks.push(block_from_single_run(run));
        }
    }

    // Sort top-to-bottom (PDF y descending), then left-to-right (x ascending).
    horizontal.sort_by(|a, b| {
        b.baseline_pt
            .y
            .partial_cmp(&a.baseline_pt.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                a.bounds_pt
                    .left
                    .partial_cmp(&b.bounds_pt.left)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    // Pass 1: merge runs sharing baseline, font family/size, and tight horizontal proximity
    // unless a vertical vector stroke/box edge separates them.
    let mut lines: Vec<ClusteredLine> = Vec::new();
    for run in horizontal {
        let size = run.info.font_size_pt.max(1.0);
        let y_tol = (size * 0.30).clamp(1.2, 6.0);

        let target_line = lines.iter_mut().find(|line| {
            let same_baseline = (line.baseline_y - run.baseline_pt.y).abs() <= y_tol;
            if !same_baseline {
                return false;
            }
            let Some(lead) = line.runs.first() else {
                return false;
            };
            let compatible_style = fonts_compatible(&lead.info, &run.info)
                && (lead.info.font_size_pt - run.info.font_size_pt).abs() <= (size * 0.12).max(0.5)
                && colors_close(lead.info.color_rgba, run.info.color_rgba);
            if !compatible_style {
                return false;
            }
            let (left_b, right_b) = if line.bounds_pt.right <= run.bounds_pt.left {
                (line.bounds_pt, run.bounds_pt)
            } else {
                (run.bounds_pt, line.bounds_pt)
            };
            let gap = right_b.left - left_b.right;
            if gap > (size * 1.35).max(9.0) {
                return false;
            }
            // Refuse to bridge across a vertical form/table divider line or box wall.
            if has_vertical_separator_between(left_b, right_b, path_bounds) {
                return false;
            }
            true
        });

        if let Some(line) = target_line {
            line.runs.push(run);
            recompute_line_geometry(line);
        } else {
            let bounds = run.bounds_pt;
            let baseline_y = run.baseline_pt.y;
            let start_x = run.bounds_pt.left;
            let font_size_pt = size;
            let text = run.info.text.clone();
            lines.push(ClusteredLine {
                runs: vec![run],
                bounds_pt: bounds,
                baseline_y,
                start_x,
                font_size_pt,
                text,
            });
        }
    }

    // Re-sort lines cleanly top-to-bottom.
    lines.sort_by(|a, b| {
        b.baseline_y
            .partial_cmp(&a.baseline_y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                a.start_x
                    .partial_cmp(&b.start_x)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    // Pass 2: group stacked lines into a paragraph ONLY when there is no separating
    // horizontal vector border/box edge between them, font sizes match tightly,
    // line spacing is true wrapped-prose leading (0.95..=1.55 × font_size), AND
    // the boxes actually live inside the same enclosing frame (identical border set).
    let mut line_groups: Vec<Vec<ClusteredLine>> = Vec::new();
    for line in lines {
        let cur_containers = enclosing_container_indices(line.bounds_pt, path_bounds);
        let mut matched: Option<usize> = None;
        for (gi, group) in line_groups.iter().enumerate() {
            let Some(prev) = group.last() else {
                continue;
            };
            let (Some(prev_lead), Some(cur_lead)) = (prev.runs.first(), line.runs.first()) else {
                continue;
            };
            if !fonts_compatible(&prev_lead.info, &cur_lead.info)
                || !colors_close(prev_lead.info.color_rgba, cur_lead.info.color_rgba)
            {
                continue;
            }
            let size = prev.font_size_pt.max(cur_lead.info.font_size_pt).max(1.0);
            if (prev.font_size_pt - line.font_size_pt).abs() > (size * 0.08).max(0.5) {
                continue;
            }
            let dy = prev.baseline_y - line.baseline_y; // positive going downward in PDF coords
            if dy < size * 0.95 || dy > size * 1.55 {
                continue;
            }
            // Refuse to merge across any horizontal line / rounded box boundary.
            if has_horizontal_separator_between(prev.bounds_pt, line.bounds_pt, path_bounds) {
                continue;
            }
            // Refuse to merge a line outside a bordered box with one inside that box.
            let prev_containers = enclosing_container_indices(prev.bounds_pt, path_bounds);
            if prev_containers != cur_containers {
                continue;
            }
            let left_aligned = (prev.bounds_pt.left - line.bounds_pt.left).abs() <= size * 1.25;
            let overlaps_x = prev.bounds_pt.right >= line.bounds_pt.left
                && line.bounds_pt.right >= prev.bounds_pt.left;
            if left_aligned && overlaps_x {
                matched = Some(gi);
                break;
            }
        }
        if let Some(gi) = matched {
            line_groups[gi].push(line);
        } else {
            line_groups.push(vec![line]);
        }
    }

    let mut blocks: Vec<TextBlock> = line_groups
        .into_iter()
        .filter_map(build_block_from_lines)
        .collect();
    blocks.extend(rotated_blocks);
    blocks
}

/// Returns indices of small/medium vector boxes that tightly enclose `rect`.
/// Two lines belonging to different enclosing boxes (e.g. a title above a box vs.
/// a date inside a rounded border box) must NEVER merge into one edit block.
fn enclosing_container_indices(rect: PdfRectPt, path_bounds: &[PdfRectPt]) -> Vec<usize> {
    let c = rect.center();
    let mut ids = Vec::new();
    for (idx, pb) in path_bounds.iter().enumerate() {
        let p = pb.normalized();
        let w = p.width();
        let h = p.height();
        // Skip thin rule lines and full-page background frames.
        if w < 12.0 || h < 8.0 || h > 500.0 {
            continue;
        }
        if c.x >= p.left - 1.0 && c.x <= p.right + 1.0 && c.y >= p.bottom - 1.0 && c.y <= p.top + 1.0
        {
            ids.push(idx);
        }
    }
    ids
}

/// True if any vertical stroke or box edge falls horizontally between `left_r` and `right_r`.
fn has_vertical_separator_between(
    left_r: PdfRectPt,
    right_r: PdfRectPt,
    path_bounds: &[PdfRectPt],
) -> bool {
    let gap_l = left_r.right - 0.5;
    let gap_r = right_r.left + 0.5;
    if gap_r <= gap_l {
        return false;
    }
    let y_mid = (left_r.center().y + right_r.center().y) * 0.5;
    for pb in path_bounds {
        let p = pb.normalized();
        let spans_y = p.bottom <= y_mid + 2.0 && p.top >= y_mid - 2.0;
        if !spans_y {
            continue;
        }
        // Thin vertical line OR left/right edge of a bordered form cell.
        let left_edge_in_gap = p.left >= gap_l && p.left <= gap_r && p.height() >= 8.0;
        let right_edge_in_gap = p.right >= gap_l && p.right <= gap_r && p.height() >= 8.0;
        if left_edge_in_gap || right_edge_in_gap {
            return true;
        }
    }
    false
}

/// True if any horizontal stroke or box edge falls vertically between `upper_r` and `lower_r`.
fn has_horizontal_separator_between(
    upper_r: PdfRectPt,
    lower_r: PdfRectPt,
    path_bounds: &[PdfRectPt],
) -> bool {
    let gap_b = lower_r.top - 1.0;
    let gap_t = upper_r.bottom + 1.0;
    let x_lo = upper_r.left.max(lower_r.left);
    let x_hi = upper_r.right.min(lower_r.right);
    if x_hi <= x_lo {
        return false;
    }
    let x_mid = (x_lo + x_hi) * 0.5;
    for pb in path_bounds {
        let p = pb.normalized();
        if p.left > x_mid + 2.0 || p.right < x_mid - 2.0 || p.width() < 12.0 {
            continue;
        }
        // Either a thin horizontal rule OR top/bottom border of a box between the two lines.
        let top_between = p.top >= gap_b.min(gap_t) - 1.0 && p.top <= gap_t.max(gap_b) + 1.0;
        let bot_between = p.bottom >= gap_b.min(gap_t) - 1.0 && p.bottom <= gap_t.max(gap_b) + 1.0;
        if (top_between || bot_between) && p.bottom < upper_r.center().y && p.top > lower_r.center().y
        {
            return true;
        }
    }
    false
}

/// Finds the clustered [`TextBlock`] containing `object_index`.
pub fn find_block_for_object(blocks: &[TextBlock], object_index: usize) -> Option<&TextBlock> {
    blocks
        .iter()
        .find(|b| b.member_object_indices.contains(&object_index))
}

/// Computes the horizontal x-origin for a line inside `block_left..=block_right`.
pub fn compute_aligned_line_x(
    block_left: f32,
    block_width: f32,
    line_width: f32,
    align: TextAlign,
) -> f32 {
    match align {
        TextAlign::Left => block_left,
        TextAlign::Center => block_left + (block_width - line_width) * 0.5,
        TextAlign::Right => block_left + (block_width - line_width),
    }
}

/// Fast approximate text line width in PDF points when no font glyph metrics are loaded.
pub fn estimate_text_width_pt(text: &str, font_size_pt: f32, bold: bool) -> f32 {
    let factor = if bold { 0.56 } else { 0.52 };
    let units: f32 = text
        .chars()
        .map(|c| match c {
            'i' | 'l' | 'I' | '!' | '.' | ',' | ':' | ';' | '\'' | '|' => 0.45,
            ' ' => 0.52,
            'W' | 'M' | 'm' | 'w' | '@' | '%' => 1.45,
            c if c.is_ascii_uppercase() => 1.2,
            _ => 1.0,
        })
        .sum();
    units * font_size_pt * factor
}

fn fonts_compatible(a: &TextObjectInfo, b: &TextObjectInfo) -> bool {
    a.font_family.eq_ignore_ascii_case(&b.font_family)
        && a.bold == b.bold
        && a.italic == b.italic
}

fn colors_close(a: [u8; 4], b: [u8; 4]) -> bool {
    a[0].abs_diff(b[0]) <= 12
        && a[1].abs_diff(b[1]) <= 12
        && a[2].abs_diff(b[2]) <= 12
        && a[3].abs_diff(b[3]) <= 16
}

fn recompute_line_geometry(line: &mut ClusteredLine) {
    line.runs.sort_by(|a, b| {
        a.bounds_pt
            .left
            .partial_cmp(&b.bounds_pt.left)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut combined = String::new();
    let mut union = line.runs[0].bounds_pt;
    let mut prev_right = line.runs[0].bounds_pt.right;

    for (idx, run) in line.runs.iter().enumerate() {
        if idx > 0 {
            let gap = run.bounds_pt.left - prev_right;
            let space_threshold = run.info.font_size_pt.max(1.0) * 0.18;
            let needs_space = gap > space_threshold
                && !combined.ends_with(' ')
                && !run.info.text.starts_with(' ');
            if needs_space {
                combined.push(' ');
            }
        }
        combined.push_str(&run.info.text);
        prev_right = prev_right.max(run.bounds_pt.right);
        union = union.union(run.bounds_pt);
    }

    line.text = combined;
    line.bounds_pt = union;
    line.start_x = union.left;
}

fn block_from_single_run(run: &TextRun) -> TextBlock {
    let size = run.info.font_size_pt.max(1.0);
    TextBlock {
        member_object_indices: vec![run.object_index],
        bounds_pt: run.bounds_pt,
        baseline_origin_pt: run.baseline_pt,
        line_height_pt: size * 1.25,
        text: run.info.text.clone(),
        style: TextStyle {
            font_family: run.info.font_family.clone(),
            font_size_pt: size,
            color_rgba: run.info.color_rgba,
            bold: run.info.bold,
            italic: run.info.italic,
            align: TextAlign::Left,
        },
        raw_font_name: run.info.raw_font_name.clone(),
        has_subset_font: run.info.is_subset,
        line_count: 1,
        rotation_deg: run.rotation_deg,
    }
}

fn build_block_from_lines(lines: Vec<ClusteredLine>) -> Option<TextBlock> {
    let first_line = lines.first()?;
    let lead = first_line.runs.first()?;
    let mut bounds = first_line.bounds_pt;
    let mut member_indices = Vec::new();
    let mut text_lines = Vec::with_capacity(lines.len());
    let mut has_subset = false;

    for line in &lines {
        bounds = bounds.union(line.bounds_pt);
        text_lines.push(line.text.trim_end().to_string());
        for run in &line.runs {
            member_indices.push(run.object_index);
            has_subset |= run.info.is_subset;
        }
    }
    member_indices.sort_unstable();
    member_indices.dedup();

    let font_size = lead.info.font_size_pt.max(1.0);
    let line_height_pt = if lines.len() >= 2 {
        let mut diffs = Vec::new();
        for pair in lines.windows(2) {
            let d = (pair[0].baseline_y - pair[1].baseline_y).abs();
            if d > font_size * 0.5 {
                diffs.push(d);
            }
        }
        if diffs.is_empty() {
            font_size * 1.25
        } else {
            diffs.iter().sum::<f32>() / diffs.len() as f32
        }
    } else {
        font_size * 1.25
    };

    Some(TextBlock {
        member_object_indices: member_indices,
        bounds_pt: bounds,
        baseline_origin_pt: Point2D::new(bounds.left, first_line.baseline_y),
        line_height_pt,
        text: text_lines.join("\n"),
        style: TextStyle {
            font_family: lead.info.font_family.clone(),
            font_size_pt: font_size,
            color_rgba: lead.info.color_rgba,
            bold: lead.info.bold,
            italic: lead.info.italic,
            align: TextAlign::Left,
        },
        raw_font_name: lead.info.raw_font_name.clone(),
        has_subset_font: has_subset,
        line_count: lines.len(),
        rotation_deg: 0.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_run(idx: usize, text: &str, x0: f32, y: f32, w: f32, size: f32) -> TextRun {
        TextRun {
            object_index: idx,
            bounds_pt: PdfRectPt::new(x0, y - 2.0, x0 + w, y + size),
            baseline_pt: Point2D::new(x0, y),
            rotation_deg: 0.0,
            info: TextObjectInfo {
                text: text.to_string(),
                raw_font_name: "ABCDEF+Helvetica".to_string(),
                font_family: "Helvetica".to_string(),
                is_subset: true,
                is_embedded: true,
                font_size_pt: size,
                color_rgba: [0, 0, 0, 255],
                bold: false,
                italic: false,
                baseline_origin_pt: Point2D::new(x0, y),
            },
        }
    }

    #[test]
    fn clusters_adjacent_glyph_runs_into_lines_and_paragraphs() {
        let runs = vec![
            mk_run(0, "Hello", 72.0, 700.0, 28.0, 12.0),
            mk_run(1, "world", 104.0, 700.2, 30.0, 12.0),
            mk_run(2, "Second", 72.0, 684.0, 38.0, 12.0),
            mk_run(3, "line.", 114.0, 684.0, 24.0, 12.0),
            // Separate column far right must stay independent
            mk_run(4, "Sidebar", 380.0, 700.0, 40.0, 12.0),
        ];

        let blocks = cluster_text_runs(&runs);
        assert_eq!(blocks.len(), 2);

        let main = blocks
            .iter()
            .find(|b| b.member_object_indices.contains(&0))
            .unwrap_or_else(|| panic!("main block missing"));
        assert_eq!(main.text, "Hello world\nSecond line.");
        assert_eq!(main.member_object_indices, vec![0, 1, 2, 3]);
        assert_eq!(main.line_count, 2);
        assert!(main.has_subset_font);
        assert!((main.line_height_pt - 16.0).abs() < 0.5);

        let side = blocks
            .iter()
            .find(|b| b.member_object_indices.contains(&4))
            .unwrap_or_else(|| panic!("sidebar block missing"));
        assert_eq!(side.text, "Sidebar");
    }

    #[test]
    fn keeps_rotated_text_separate_and_computes_alignment() {
        let mut rotated = mk_run(9, "Axis", 20.0, 400.0, 25.0, 10.0);
        rotated.rotation_deg = 90.0;
        let blocks = cluster_text_runs(&[mk_run(0, "Body", 72.0, 400.0, 28.0, 10.0), rotated]);
        assert_eq!(blocks.len(), 2);

        assert_eq!(compute_aligned_line_x(100.0, 200.0, 80.0, TextAlign::Left), 100.0);
        assert_eq!(compute_aligned_line_x(100.0, 200.0, 80.0, TextAlign::Center), 160.0);
        assert_eq!(compute_aligned_line_x(100.0, 200.0, 80.0, TextAlign::Right), 220.0);
    }

    #[test]
    fn never_merges_text_across_form_borders_or_box_edges() {
        // Reproduces Pearson exam header: title outside box vs. date inside rounded border box,
        // and "Candidate surname" | "Other names" separated by a vertical divider.
        let runs = vec![
            mk_run(0, "Pearson Edexcel International Advanced Level", 72.0, 680.0, 300.0, 18.0),
            mk_run(1, "Friday 8 May 2026", 72.0, 650.0, 150.0, 18.0),
            mk_run(2, "Candidate surname", 75.0, 740.0, 60.0, 8.0),
            mk_run(3, "Other names", 240.0, 740.0, 45.0, 8.0),
        ];
        let paths = vec![
            // Rounded date box surrounding only "Friday 8 May 2026"
            PdfRectPt::new(68.0, 644.0, 480.0, 672.0),
            // Left form box ("Candidate surname") and right form box ("Other names")
            PdfRectPt::new(68.0, 720.0, 232.0, 752.0),
            PdfRectPt::new(232.0, 720.0, 480.0, 752.0),
        ];

        let blocks = cluster_text_runs_with_paths(&runs, &paths);
        assert_eq!(blocks.len(), 4, "all four bordered fields must remain independent");
        assert!(blocks.iter().any(|b| b.text == "Friday 8 May 2026"));
        assert!(blocks.iter().any(|b| b.text == "Candidate surname"));
        assert!(blocks.iter().any(|b| b.text == "Other names"));
    }
}
