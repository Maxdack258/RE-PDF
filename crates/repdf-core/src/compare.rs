//! Pure-Rust document comparison: line-level text diff summary and pixel-level visual diff.

use image::RgbaImage;
use lopdf::Document;
use std::collections::HashSet;

/// Per-page text difference summary between document A (baseline) and B (revised).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageTextDiff {
    pub page_index: usize,
    pub added_lines: Vec<String>,
    pub removed_lines: Vec<String>,
}

/// Complete document comparison report returned to the UI.
#[derive(Debug, Clone, PartialEq)]
pub struct CompareReport {
    pub pages_a: usize,
    pub pages_b: usize,
    pub text_diffs: Vec<PageTextDiff>,
    pub visual_changed_pct: Vec<f32>,
}

impl CompareReport {
    pub fn total_added(&self) -> usize {
        self.text_diffs.iter().map(|d| d.added_lines.len()).sum()
    }

    pub fn total_removed(&self) -> usize {
        self.text_diffs.iter().map(|d| d.removed_lines.len()).sum()
    }
}

/// Computes per-page added/removed lines between two PDF byte buffers.
pub fn compare_pdf_text(bytes_a: &[u8], bytes_b: &[u8]) -> CompareReport {
    let doc_a = Document::load_mem(bytes_a).ok();
    let doc_b = Document::load_mem(bytes_b).ok();
    let pages_a = doc_a.as_ref().map(|d| d.get_pages().len()).unwrap_or(0);
    let pages_b = doc_b.as_ref().map(|d| d.get_pages().len()).unwrap_or(0);
    let max_p = pages_a.max(pages_b);
    let mut text_diffs = Vec::new();

    for idx in 0..max_p {
        let pnum = (idx + 1) as u32;
        let ta = doc_a
            .as_ref()
            .filter(|_| idx < pages_a)
            .and_then(|d| d.extract_text(&[pnum]).ok())
            .unwrap_or_default();
        let tb = doc_b
            .as_ref()
            .filter(|_| idx < pages_b)
            .and_then(|d| d.extract_text(&[pnum]).ok())
            .unwrap_or_default();
        let set_a: HashSet<String> = ta
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        let set_b: HashSet<String> = tb
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        let mut removed_lines: Vec<String> = set_a.difference(&set_b).cloned().collect();
        let mut added_lines: Vec<String> = set_b.difference(&set_a).cloned().collect();
        removed_lines.sort();
        added_lines.sort();
        if !removed_lines.is_empty() || !added_lines.is_empty() {
            text_diffs.push(PageTextDiff {
                page_index: idx,
                added_lines,
                removed_lines,
            });
        }
    }

    CompareReport {
        pages_a,
        pages_b,
        text_diffs,
        visual_changed_pct: Vec::new(),
    }
}

/// Computes percentage of pixels differing beyond `tolerance` between two RGBA frames.
pub fn compute_visual_diff_percent(a: &RgbaImage, b: &RgbaImage, tolerance: u8) -> f32 {
    let total = a.width().max(b.width()) as usize * a.height().max(b.height()) as usize;
    if total == 0 {
        return 0.0;
    }
    let w = a.width().min(b.width());
    let h = a.height().min(b.height());
    let mut diff = total.saturating_sub((w as usize) * (h as usize));
    for y in 0..h {
        for x in 0..w {
            let pa = a.get_pixel(x, y);
            let pb = b.get_pixel(x, y);
            if pa[0].abs_diff(pb[0]) > tolerance
                || pa[1].abs_diff(pb[1]) > tolerance
                || pa[2].abs_diff(pb[2]) > tolerance
            {
                diff += 1;
            }
        }
    }
    (diff as f32 / total as f32) * 100.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::generate_standard_sample_pdf;
    use crate::polish::{WatermarkOptions, apply_watermark};

    #[test]
    fn compares_text_and_visual_pixels() {
        let a = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let b = apply_watermark(&a, &WatermarkOptions::default()).unwrap_or_else(|e| panic!("{e}"));
        let rep = compare_pdf_text(&a, &b);
        assert_eq!(rep.pages_a, 3);
        assert_eq!(rep.pages_b, 3);
        assert!(rep.total_added() > 0);

        let img_a = RgbaImage::from_pixel(10, 10, image::Rgba([255, 255, 255, 255]));
        let mut img_b = img_a.clone();
        img_b.put_pixel(0, 0, image::Rgba([0, 0, 0, 255]));
        let pct = compute_visual_diff_percent(&img_a, &img_b, 8);
        assert!((pct - 1.0).abs() < 0.01);
    }
}
