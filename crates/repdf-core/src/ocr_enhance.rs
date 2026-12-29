//! Enhanced OCR pre-processing pipeline (auto-rotate, deskew angle detection,
//! background flattening, despeckle, binarization) and interactive OCR Verify model.

use crate::coords::PdfRectPt;
use crate::ocr::OcrWordResult;
use image::{Rgba, RgbaImage};

/// Pre-processing cleanup toggles applied before sending a scan to `Windows.Media.Ocr`.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrPreprocessOptions {
    /// Clockwise 90-degree quadrant rotation (`0..=3`).
    pub rotate_quadrants: u8,
    /// When true, detects slight tilt (`-5°..=+5°`) via horizontal projection variance.
    pub auto_deskew: bool,
    /// Subtracts low-frequency illumination/paper tint via coarse grid mean.
    pub remove_background: bool,
    /// Runs a 3x3 luminance median filter to remove salt-and-pepper scanner dust.
    pub despeckle: bool,
    /// Optional binarization threshold (`0..=255`).
    pub binarize_threshold: Option<u8>,
}

impl Default for OcrPreprocessOptions {
    fn default() -> Self {
        Self {
            rotate_quadrants: 0,
            auto_deskew: true,
            remove_background: false,
            despeckle: false,
            binarize_threshold: None,
        }
    }
}

/// Interactive verification record shown before committing an invisible OCR text layer.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrVerifyWord {
    pub page_index: usize,
    pub text: String,
    pub bounds_pt: PdfRectPt,
    /// Estimated confidence (`0.0..=1.0`); values below `0.72` highlight as suspects.
    pub confidence: f32,
    pub accepted: bool,
}

impl OcrVerifyWord {
    pub fn from_ocr_result(page_index: usize, r: OcrWordResult) -> Self {
        let confidence = score_ocr_word_confidence(&r.text);
        Self {
            page_index,
            text: r.text,
            bounds_pt: r.bounds_pt,
            confidence,
            accepted: true,
        }
    }

    pub fn into_ocr_result(self) -> OcrWordResult {
        OcrWordResult {
            text: self.text,
            bounds_pt: self.bounds_pt,
        }
    }
}

/// Heuristic confidence estimator since WinRT `OcrWord` does not expose raw probability scores.
pub fn score_ocr_word_confidence(word: &str) -> f32 {
    let trimmed = word.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    let len = trimmed.chars().count() as f32;
    let alnum = trimmed.chars().filter(|c| c.is_ascii_alphanumeric()).count() as f32;
    let weird = trimmed
        .chars()
        .filter(|c| !c.is_ascii_alphanumeric() && !matches!(c, '.' | ',' | '-' | '\'' | ':' | ';' | '!' | '?' | '(' | ')' | '/' | '%'))
        .count() as f32;
    let mut score = (alnum / len).clamp(0.0, 1.0);
    score -= (weird / len) * 0.45;
    if trimmed.chars().any(|c| c.is_ascii_alphabetic())
        && trimmed.chars().any(|c| c.is_ascii_digit())
    {
        score -= 0.18; // Mixed glyphs (e.g., `l0` vs `10`, `O` vs `0`) warrant quick review.
    }
    score.clamp(0.15, 0.99)
}

fn luma(px: &Rgba<u8>) -> u8 {
    ((px[0] as u32 * 77 + px[1] as u32 * 150 + px[2] as u32 * 29) >> 8) as u8
}

fn rotate_90_cw(src: &RgbaImage) -> RgbaImage {
    let (w, h) = src.dimensions();
    let mut dst = RgbaImage::new(h, w);
    for y in 0..h {
        for x in 0..w {
            dst.put_pixel(h - 1 - y, x, *src.get_pixel(x, y));
        }
    }
    dst
}

fn rotate_small_angle(src: &RgbaImage, angle_deg: f32) -> RgbaImage {
    if angle_deg.abs() < 0.15 {
        return src.clone();
    }
    let (w, h) = src.dimensions();
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.5;
    let (sin_a, cos_a) = (-angle_deg).to_radians().sin_cos();
    let mut dst = RgbaImage::from_pixel(w, h, Rgba([255, 255, 255, 255]));
    for y in 0..h {
        for x in 0..w {
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let sx = dx * cos_a - dy * sin_a + cx;
            let sy = dx * sin_a + dy * cos_a + cy;
            let xi = sx.round() as i32;
            let yi = sy.round() as i32;
            if xi >= 0 && yi >= 0 && (xi as u32) < w && (yi as u32) < h {
                dst.put_pixel(x, y, *src.get_pixel(xi as u32, yi as u32));
            }
        }
    }
    dst
}

/// Estimates document skew between `-5°` and `+5°` using row-projection variance on a downsampled grid.
pub fn estimate_skew_angle_deg(img: &RgbaImage) -> f32 {
    let (w, h) = img.dimensions();
    if w < 16 || h < 16 {
        return 0.0;
    }
    let step_x = (w / 160).max(1);
    let step_y = (h / 160).max(1);
    let gw = (w / step_x) as usize;
    let gh = (h / step_y) as usize;
    let mut dark = vec![false; gw * gh];
    for gy in 0..gh {
        for gx in 0..gw {
            let px = img.get_pixel(gx as u32 * step_x, gy as u32 * step_y);
            dark[gy * gw + gx] = luma(px) < 170;
        }
    }

    let cx = gw as f32 * 0.5;
    let cy = gh as f32 * 0.5;
    let mut best_deg = 0.0_f32;
    let mut best_var = -1.0_f64;

    let mut deg = -5.0_f32;
    while deg <= 5.01 {
        let (s, c) = deg.to_radians().sin_cos();
        let mut hist = vec![0u32; gh];
        for gy in 0..gh {
            let dy = gy as f32 - cy;
            for gx in 0..gw {
                if !dark[gy * gw + gx] {
                    continue;
                }
                let dx = gx as f32 - cx;
                let ry = (dx * s + dy * c + cy).round() as i32;
                if ry >= 0 && (ry as usize) < gh {
                    hist[ry as usize] += 1;
                }
            }
        }
        let mean = hist.iter().map(|&v| v as f64).sum::<f64>() / gh as f64;
        let var = hist
            .iter()
            .map(|&v| {
                let d = v as f64 - mean;
                d * d
            })
            .sum::<f64>()
            / gh as f64;
        if var > best_var {
            best_var = var;
            best_deg = deg;
        }
        deg += 0.5;
    }
    best_deg
}

/// Applies selected OCR cleanup steps (rotate, deskew, background removal, despeckle, binarize).
pub fn preprocess_rgba_for_ocr(src: &RgbaImage, opts: &OcrPreprocessOptions) -> (RgbaImage, f32) {
    let mut img = src.clone();
    for _ in 0..(opts.rotate_quadrants % 4) {
        img = rotate_90_cw(&img);
    }
    let detected_skew = if opts.auto_deskew {
        let angle = estimate_skew_angle_deg(&img);
        img = rotate_small_angle(&img, -angle);
        angle
    } else {
        0.0
    };

    let (w, h) = img.dimensions();
    if opts.remove_background && w >= 8 && h >= 8 {
        let block = 24u32;
        let bw = w.div_ceil(block);
        let bh = h.div_ceil(block);
        let mut means = vec![245u8; (bw * bh) as usize];
        for by in 0..bh {
            for bx in 0..bw {
                let x0 = bx * block;
                let y0 = by * block;
                let x1 = (x0 + block).min(w);
                let y1 = (y0 + block).min(h);
                let mut sum = 0u64;
                let mut cnt = 0u64;
                for y in y0..y1 {
                    for x in x0..x1 {
                        sum += luma(img.get_pixel(x, y)) as u64;
                        cnt += 1;
                    }
                }
                if cnt > 0 {
                    means[(by * bw + bx) as usize] = (sum / cnt).max(60) as u8;
                }
            }
        }
        for y in 0..h {
            for x in 0..w {
                let bg = means[((y / block) * bw + (x / block)) as usize] as f32;
                let v = luma(img.get_pixel(x, y)) as f32;
                let norm = ((v / bg) * 245.0).clamp(0.0, 255.0) as u8;
                img.put_pixel(x, y, Rgba([norm, norm, norm, 255]));
            }
        }
    }

    if opts.despeckle && w >= 3 && h >= 3 {
        let snap = img.clone();
        let mut win = [0u8; 9];
        for y in 1..(h - 1) {
            for x in 1..(w - 1) {
                let mut k = 0;
                for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        win[k] = luma(snap.get_pixel((x as i32 + dx) as u32, (y as i32 + dy) as u32));
                        k += 1;
                    }
                }
                win.sort_unstable();
                let m = win[4];
                img.put_pixel(x, y, Rgba([m, m, m, 255]));
            }
        }
    }

    if let Some(thresh) = opts.binarize_threshold {
        for px in img.pixels_mut() {
            let v = if luma(px) < thresh { 0 } else { 255 };
            *px = Rgba([v, v, v, 255]);
        }
    }

    (img, detected_skew)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preprocess_rotates_despeckles_and_binarizes_cleanly() {
        let mut img = RgbaImage::from_pixel(40, 20, Rgba([240, 240, 240, 255]));
        for x in 8..32 {
            img.put_pixel(x, 10, Rgba([20, 20, 20, 255]));
        }
        img.put_pixel(5, 5, Rgba([0, 0, 0, 255])); // single dust speck
        let opts = OcrPreprocessOptions {
            rotate_quadrants: 1,
            auto_deskew: false,
            remove_background: true,
            despeckle: true,
            binarize_threshold: Some(128),
        };
        let (out, skew) = preprocess_rgba_for_ocr(&img, &opts);
        assert_eq!(out.dimensions(), (20, 40));
        assert_eq!(skew, 0.0);
        // Dust speck removed by 3x3 median despeckle.
        let p = out.get_pixel(14, 5);
        assert_eq!(p[0], 255);
    }

    #[test]
    fn scores_ocr_word_confidence_and_flags_suspects() {
        assert!(score_ocr_word_confidence("Invoice") > 0.9);
        assert!(score_ocr_word_confidence("l0~#") < 0.72);
    }
}
