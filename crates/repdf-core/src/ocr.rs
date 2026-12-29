//! Zero-bloat offline OCR powered by Windows native **`Windows.Media.Ocr`** WinRT APIs.
//!
//! Recognizes scanned page bitmaps in-memory with 0 MB of bundled third-party
//! OCR binaries and embeds an invisible searchable PDF text layer (`3 Tr`).

use crate::coords::PdfRectPt;
use crate::error::CoreError;
use crate::forms::{append_content_stream, ensure_page_font_resource};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

/// One recognized word paired with its normalized PDF page bounds.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrWordResult {
    pub text: String,
    pub bounds_pt: PdfRectPt,
}

/// Runs native offline OCR on an RGBA8 image of `(width_px × height_px)` mapped onto `page_rect_pt`.
#[cfg(target_os = "windows")]
pub fn run_windows_ocr_rgba(
    rgba: &[u8],
    width_px: u32,
    height_px: u32,
    page_rect_pt: PdfRectPt,
) -> Result<Vec<OcrWordResult>, CoreError> {
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::DataWriter;

    let expected = (width_px as usize)
        .saturating_mul(height_px as usize)
        .saturating_mul(4);
    if rgba.len() != expected || width_px == 0 || height_px == 0 {
        return Err(CoreError::DocumentSave {
            path: "ocr".into(),
            reason: "Invalid RGBA bitmap dimensions for OCR.".to_string(),
        });
    }

    // Convert RGBA8 -> BGRA8 premultiplied as expected by `SoftwareBitmap`.
    let mut bgra = Vec::with_capacity(rgba.len());
    for px in rgba.chunks_exact(4) {
        let a = px[3] as u16;
        let r = ((px[0] as u16 * a) / 255) as u8;
        let g = ((px[1] as u16 * a) / 255) as u8;
        let b = ((px[2] as u16 * a) / 255) as u8;
        bgra.extend_from_slice(&[b, g, r, px[3]]);
    }

    let writer = DataWriter::new().map_err(|e| CoreError::DocumentSave {
        path: "ocr".into(),
        reason: format!("WinRT DataWriter failed: {e}"),
    })?;
    writer.WriteBytes(&bgra).map_err(|e| CoreError::DocumentSave {
        path: "ocr".into(),
        reason: format!("WinRT buffer write failed: {e}"),
    })?;
    let buffer = writer.DetachBuffer().map_err(|e| CoreError::DocumentSave {
        path: "ocr".into(),
        reason: format!("WinRT buffer detach failed: {e}"),
    })?;

    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        width_px as i32,
        height_px as i32,
        BitmapAlphaMode::Premultiplied,
    )
    .map_err(|e| CoreError::DocumentSave {
        path: "ocr".into(),
        reason: format!("SoftwareBitmap creation failed: {e}"),
    })?;

    let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|e| {
        CoreError::DocumentSave {
            path: "ocr".into(),
            reason: format!("Windows OCR engine unavailable (check language packs): {e}"),
        }
    })?;

    let async_op = engine.RecognizeAsync(&bitmap).map_err(|e| CoreError::DocumentSave {
        path: "ocr".into(),
        reason: format!("Windows OCR launch failed: {e}"),
    })?;
    let result = async_op.join().map_err(|e| CoreError::DocumentSave {
        path: "ocr".into(),
        reason: format!("Windows OCR execution failed: {e}"),
    })?;

    let lines = result.Lines().map_err(|e| CoreError::DocumentSave {
        path: "ocr".into(),
        reason: e.to_string(),
    })?;

    let pr = page_rect_pt.normalized();
    let sx = pr.width() / width_px as f32;
    let sy = pr.height() / height_px as f32;
    let mut words_out = Vec::new();

    for line in lines {
        let Ok(words) = line.Words() else {
            continue;
        };
        for word in words {
            let Ok(text) = word.Text() else {
                continue;
            };
            let Ok(rect) = word.BoundingRect() else {
                continue;
            };
            let text_str = text.to_string();
            if text_str.trim().is_empty() {
                continue;
            }
            let left = pr.left + rect.X * sx;
            let right = left + rect.Width * sx;
            let top = pr.top - rect.Y * sy;
            let bottom = top - rect.Height * sy;
            words_out.push(OcrWordResult {
                text: text_str,
                bounds_pt: PdfRectPt::new(left, bottom, right, top).normalized(),
            });
        }
    }

    Ok(words_out)
}

#[cfg(not(target_os = "windows"))]
pub fn run_windows_ocr_rgba(
    _rgba: &[u8],
    _width_px: u32,
    _height_px: u32,
    _page_rect_pt: PdfRectPt,
) -> Result<Vec<OcrWordResult>, CoreError> {
    Err(CoreError::DocumentSave {
        path: "ocr".into(),
        reason: "Offline Windows.Media.Ocr is only available on Windows.".to_string(),
    })
}

/// Embeds recognized OCR words as an **invisible searchable text layer** (`3 Tr`)
/// directly beneath/over the scanned image page without changing visual pixels.
pub fn embed_invisible_ocr_layer(
    pdf_bytes: &[u8],
    page_index: usize,
    words: &[OcrWordResult],
) -> Result<Vec<u8>, CoreError> {
    if words.is_empty() {
        return Ok(pdf_bytes.to_vec());
    }
    let mut doc = Document::load_mem(pdf_bytes).map_err(|err| CoreError::DocumentOpen {
        name: "ocr embed".to_string(),
        reason: err.to_string(),
    })?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let Some(&page_id) = pages.get(page_index) else {
        return Err(CoreError::DocumentSave {
            path: "ocr embed".into(),
            reason: format!("Page index {page_index} out of range"),
        });
    };

    let font_id = doc.add_object(Object::Dictionary(lopdf::dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    }));
    ensure_page_font_resource(&mut doc, page_id, b"F_OCR", font_id);

    let mut ops = String::from("q\nBT\n3 Tr\n");
    for w in words {
        let r = w.bounds_pt.normalized();
        let font_h = r.height().clamp(5.0, 72.0);
        let safe: String = w
            .text
            .chars()
            .map(|c| if c.is_ascii() { c } else { '?' })
            .filter(|c| *c != '\r' && *c != '\n')
            .flat_map(|c| match c {
                '\\' => vec!['\\', '\\'],
                '(' => vec!['\\', '('],
                ')' => vec!['\\', ')'],
                other => vec![other],
            })
            .collect();
        if safe.is_empty() {
            continue;
        }
        // Horizontal scale fits the invisible word tightly across the OCR bounding box.
        let est_w = (safe.len() as f32 * font_h * 0.52).max(1.0);
        let tz = ((r.width() / est_w) * 100.0).clamp(20.0, 400.0);
        ops.push_str(&format!(
            "/F_OCR {font_h:.2} Tf {tz:.1} Tz 1 0 0 1 {:.2} {:.2} Tm ({safe}) Tj\n",
            r.left,
            r.bottom + font_h * 0.12
        ));
    }
    ops.push_str("ET\nQ\n");

    let stream_id = doc.add_object(Stream::new(Dictionary::new(), ops.into_bytes()));
    append_content_stream(&mut doc, page_id, stream_id);

    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|err| CoreError::DocumentSave {
        path: "ocr embed".into(),
        reason: err.to_string(),
    })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::generate_standard_sample_pdf;

    #[test]
    fn embeds_invisible_ocr_text_layer_searchable_by_lopdf() {
        let raw = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let words = vec![
            OcrWordResult {
                text: "OCRTOKEN".to_string(),
                bounds_pt: PdfRectPt::new(72.0, 400.0, 160.0, 418.0),
            },
            OcrWordResult {
                text: "FOUND".to_string(),
                bounds_pt: PdfRectPt::new(168.0, 400.0, 220.0, 418.0),
            },
        ];
        let out = embed_invisible_ocr_layer(&raw, 0, &words).unwrap_or_else(|e| panic!("{e}"));
        let doc = Document::load_mem(&out).unwrap_or_else(|e| panic!("{e}"));
        let text = doc.extract_text(&[1]).unwrap_or_default();
        assert!(text.contains("OCRTOKEN"), "invisible OCR word missing: `{text}`");
        assert!(text.contains("FOUND"), "invisible OCR word missing: `{text}`");

        let p0 = *doc.get_pages().get(&1).unwrap_or(&(0, 0));
        let stream = String::from_utf8_lossy(&doc.get_page_content(p0)).into_owned();
        assert!(stream.contains("3 Tr"), "OCR layer must use invisible text render mode 3 Tr");
    }
}
