//! Local **Signature Vault** stored inside `%APPDATA%\RE-PDF\signatures`.
//!
//! Stores user-drawn freehand signatures and imported transparent PNGs locally on
//! disk so signing any PDF stays offline, instant, and zero-bloat.

use crate::error::CoreError;
use image::{DynamicImage, Rgba, RgbaImage};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Metadata entry describing one saved signature image in the local vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedSignature {
    pub id: String,
    pub label: String,
    pub path: PathBuf,
}

/// Returns `%APPDATA%\RE-PDF\signatures` on Windows (or a local fallback directory).
pub fn default_signature_vault_dir() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(appdata).join("RE-PDF").join("signatures");
    }
    std::env::temp_dir().join("RE-PDF").join("signatures")
}

/// Lists all saved `.png` signatures inside `vault_dir`, newest first.
pub fn list_signatures(vault_dir: &Path) -> Vec<SavedSignature> {
    let Ok(entries) = fs::read_dir(vault_dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("png"))
        {
            continue;
        }
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Signature".to_string());
        let label = stem
            .split_once('_')
            .map(|(_, rest)| rest.replace('-', " "))
            .unwrap_or_else(|| stem.clone());
        items.push(SavedSignature {
            id: stem,
            label,
            path,
        });
    }
    items.sort_by(|a, b| b.id.cmp(&a.id));
    items
}

/// Saves raw PNG bytes into `vault_dir` under a sanitized filename.
pub fn save_signature_png(
    vault_dir: &Path,
    label: &str,
    png_bytes: &[u8],
) -> Result<SavedSignature, CoreError> {
    fs::create_dir_all(vault_dir).map_err(|source| CoreError::Io {
        path: vault_dir.to_path_buf(),
        source,
    })?;
    let slug: String = label
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    let clean_label = if slug.is_empty() { "signature" } else { slug };
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let stem = format!("{ts}_{clean_label}");
    let path = vault_dir.join(format!("{stem}.png"));

    // Validate image bytes decode cleanly as a PNG/image before storing.
    let decoded = image::load_from_memory(png_bytes).map_err(|err| CoreError::DocumentSave {
        path: path.clone(),
        reason: format!("Invalid signature image: {err}"),
    })?;
    let mut normalized_png = Vec::new();
    decoded
        .write_to(&mut Cursor::new(&mut normalized_png), image::ImageFormat::Png)
        .map_err(|err| CoreError::DocumentSave {
            path: path.clone(),
            reason: format!("Failed to encode signature PNG: {err}"),
        })?;

    fs::write(&path, normalized_png).map_err(|source| CoreError::Io {
        path: path.clone(),
        source,
    })?;
    Ok(SavedSignature {
        id: stem,
        label: clean_label.replace('-', " "),
        path,
    })
}

/// Deletes a saved signature file from disk.
pub fn delete_signature(sig: &SavedSignature) -> Result<(), CoreError> {
    if sig.path.exists() {
        fs::remove_file(&sig.path).map_err(|source| CoreError::Io {
            path: sig.path.clone(),
            source,
        })?;
    }
    Ok(())
}

/// Rasterizes normalized `[0.0..=1.0]` freehand signature strokes into a crisp
/// transparent RGBA PNG cropped tightly around the ink.
pub fn rasterize_signature_strokes(
    strokes: &[Vec<(f32, f32)>],
    canvas_w: u32,
    canvas_h: u32,
    stroke_rgba: [u8; 4],
    stroke_radius_px: f32,
) -> Result<Vec<u8>, CoreError> {
    let w = canvas_w.max(64);
    let h = canvas_h.max(32);
    let mut img = RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 0]));
    let r = stroke_radius_px.clamp(1.0, 8.0);
    let r_ceil = r.ceil() as i32;

    let mut plot_disc = |cx: f32, cy: f32| {
        let min_x = (cx.floor() as i32 - r_ceil).max(0);
        let max_x = (cx.ceil() as i32 + r_ceil).min(w as i32 - 1);
        let min_y = (cy.floor() as i32 - r_ceil).max(0);
        let max_y = (cy.ceil() as i32 + r_ceil).min(h as i32 - 1);
        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let dx = px as f32 + 0.5 - cx;
                let dy = py as f32 + 0.5 - cy;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist <= r + 0.7 {
                    let coverage = (r + 0.7 - dist).clamp(0.0, 1.0);
                    let a = ((stroke_rgba[3] as f32) * coverage).round() as u8;
                    let dst = img.get_pixel_mut(px as u32, py as u32);
                    if a > dst[3] {
                        *dst = Rgba([stroke_rgba[0], stroke_rgba[1], stroke_rgba[2], a]);
                    }
                }
            }
        }
    };

    for stroke in strokes {
        if stroke.len() == 1 {
            plot_disc(stroke[0].0 * w as f32, stroke[0].1 * h as f32);
            continue;
        }
        for pair in stroke.windows(2) {
            let x0 = pair[0].0 * w as f32;
            let y0 = pair[0].1 * h as f32;
            let x1 = pair[1].0 * w as f32;
            let y1 = pair[1].1 * h as f32;
            let steps = ((x1 - x0).hypot(y1 - y0) * 1.5).ceil().max(1.0) as usize;
            for s in 0..=steps {
                let t = s as f32 / steps as f32;
                plot_disc(x0 + (x1 - x0) * t, y0 + (y1 - y0) * t);
            }
        }
    }

    // Tight crop with 6 px transparent padding so placed signatures align cleanly.
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (w, h, 0u32, 0u32);
    for (x, y, px) in img.enumerate_pixels() {
        if px[3] > 0 {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    let cropped = if max_x >= min_x && max_y >= min_y {
        let pad = 6;
        let cx0 = min_x.saturating_sub(pad);
        let cy0 = min_y.saturating_sub(pad);
        let cx1 = (max_x + pad + 1).min(w);
        let cy1 = (max_y + pad + 1).min(h);
        image::imageops::crop_imm(&img, cx0, cy0, cx1 - cx0, cy1 - cy0).to_image()
    } else {
        return Err(CoreError::DocumentSave {
            path: "signature".into(),
            reason: "Draw a signature before saving.".to_string(),
        });
    };

    let mut out = Vec::new();
    DynamicImage::ImageRgba8(cropped)
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .map_err(|err| CoreError::DocumentSave {
            path: "signature".into(),
            reason: err.to_string(),
        })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterizes_saves_lists_and_deletes_signature_png() {
        let dir = std::env::temp_dir().join(format!("repdf_sig_vault_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let strokes = vec![vec![(0.1, 0.7), (0.3, 0.3), (0.6, 0.6), (0.9, 0.4)]];
        let png = rasterize_signature_strokes(&strokes, 320, 120, [20, 20, 22, 255], 2.5)
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(png.starts_with(b"\x89PNG"));

        let saved = save_signature_png(&dir, "My Sig", &png).unwrap_or_else(|e| panic!("{e}"));
        let list = list_signatures(&dir);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, saved.id);

        assert!(delete_signature(&saved).is_ok());
        assert!(list_signatures(&dir).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
