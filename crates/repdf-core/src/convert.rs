//! Create PDF (from images or plain text) and Export workflows
//! (PNG/JPEG/BMP/WebP image export, reading-order `.txt`, semantic `.html`,
//! `.rtf`, and minimal uncompressed OOXML `.docx` archive with zero extra crates).

use crate::error::CoreError;
use image::{ImageFormat, RgbaImage};
use lopdf::{Document, Object, Stream, StringFormat, dictionary};
use std::path::{Path, PathBuf};

fn escape_pdf_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            c if c.is_ascii() => out.push(c),
            _ => out.push('?'),
        }
    }
    out
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Builds a multi-page PDF with one page per input image (PNG, JPG, BMP, WebP).
pub fn create_pdf_from_images(image_paths: &[PathBuf]) -> Result<Vec<u8>, CoreError> {
    if image_paths.is_empty() {
        return Err(CoreError::DocumentSave {
            path: "create_pdf".into(),
            reason: "No image files were provided.".to_string(),
        });
    }
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut page_ids = Vec::with_capacity(image_paths.len());

    for path in image_paths {
        let raw = std::fs::read(path).map_err(|source| CoreError::Io {
            path: path.clone(),
            source,
        })?;
        let img = image::load_from_memory(&raw).map_err(|e| CoreError::DocumentSave {
            path: path.clone(),
            reason: format!("Failed to decode image: {e}"),
        })?;
        let rgb = img.to_rgb8();
        let (w, h) = rgb.dimensions();
        if w == 0 || h == 0 {
            continue;
        }
        // Fit nicely inside A4 bounds when oversized while keeping natural 96 dpi aspect.
        let mut pw = w as f32 * 0.75;
        let mut ph = h as f32 * 0.75;
        let max_w = 595.28_f32;
        let max_h = 841.89_f32;
        if pw > max_w || ph > max_h {
            let s = (max_w / pw).min(max_h / ph);
            pw *= s;
            ph *= s;
        }

        let is_jpeg = image::guess_format(&raw).ok() == Some(ImageFormat::Jpeg);
        let img_stream = if is_jpeg {
            Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => w as i64,
                    "Height" => h as i64,
                    "ColorSpace" => "DeviceRGB",
                    "BitsPerComponent" => 8i64,
                    "Filter" => "DCTDecode",
                },
                raw,
            )
        } else {
            let mut s = Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => w as i64,
                    "Height" => h as i64,
                    "ColorSpace" => "DeviceRGB",
                    "BitsPerComponent" => 8i64,
                },
                rgb.into_raw(),
            );
            let _ = s.compress();
            s
        };
        let img_id = doc.add_object(Object::Stream(img_stream));
        let draw = format!("q {pw:.2} 0 0 {ph:.2} 0 0 cm /Im0 Do Q\n");
        let cid = doc.add_object(Stream::new(dictionary! {}, draw.into_bytes()));
        let pid = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), Object::Real(pw as f64), Object::Real(ph as f64)],
            "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => img_id } },
            "Contents" => cid,
        }));
        page_ids.push(Object::Reference(pid));
    }

    let count = page_ids.len() as i64;
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => Object::Array(page_ids),
            "Count" => count,
        }),
    );
    let cat = doc.add_object(Object::Dictionary(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    }));
    doc.trailer.set("Root", cat);

    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "create_pdf".into(),
        reason: e.to_string(),
    })?;
    Ok(out)
}

/// Builds a multi-page A4 PDF from plain text (including clipboard paste).
pub fn create_pdf_from_text(title: &str, text: &str) -> Result<Vec<u8>, CoreError> {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(Object::Dictionary(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    }));

    let max_chars = 88usize;
    let lines_per_page = 48usize;
    let mut wrapped: Vec<String> = Vec::new();
    for raw_line in text.lines() {
        let trimmed = raw_line.trim_end();
        if trimmed.is_empty() {
            wrapped.push(String::new());
            continue;
        }
        let mut cur = String::new();
        for word in trimmed.split_whitespace() {
            if cur.is_empty() {
                cur.push_str(word);
            } else if cur.len() + 1 + word.len() <= max_chars {
                cur.push(' ');
                cur.push_str(word);
            } else {
                wrapped.push(std::mem::take(&mut cur));
                cur.push_str(word);
            }
        }
        if !cur.is_empty() {
            wrapped.push(cur);
        }
    }
    if wrapped.is_empty() {
        wrapped.push(String::new());
    }

    let mut page_ids = Vec::new();
    for chunk in wrapped.chunks(lines_per_page) {
        let mut stream_ops = String::from("BT /F1 11 Tf 14.5 TL 54 788 Td\n");
        for line in chunk {
            stream_ops.push_str(&format!("({}) Tj T*\n", escape_pdf_literal(line)));
        }
        stream_ops.push_str("ET\n");
        let mut cstream = Stream::new(dictionary! {}, stream_ops.into_bytes());
        let _ = cstream.compress();
        let cid = doc.add_object(Object::Stream(cstream));
        let pid = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), Object::Real(595.28), Object::Real(841.89)],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => cid,
        }));
        page_ids.push(Object::Reference(pid));
    }

    let count = page_ids.len() as i64;
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => Object::Array(page_ids),
            "Count" => count,
        }),
    );
    if !title.trim().is_empty() {
        let info = doc.add_object(Object::Dictionary(dictionary! {
            "Title" => Object::String(title.trim().as_bytes().to_vec(), StringFormat::Literal),
        }));
        doc.trailer.set("Info", info);
    }
    let cat = doc.add_object(Object::Dictionary(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    }));
    doc.trailer.set("Root", cat);

    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "create_text_pdf".into(),
        reason: e.to_string(),
    })?;
    Ok(out)
}

/// Extracts per-page text strings in page order using `lopdf`.
pub fn export_pages_text(bytes: &[u8]) -> Result<Vec<String>, CoreError> {
    let doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "export".to_string(),
        reason: e.to_string(),
    })?;
    let count = doc.get_pages().len();
    let mut out = Vec::with_capacity(count);
    for i in 1..=count {
        out.push(doc.extract_text(&[i as u32]).unwrap_or_default());
    }
    Ok(out)
}

/// Exports reading-order plain text separated by form-feed page markers.
pub fn export_plain_text(bytes: &[u8]) -> Result<String, CoreError> {
    let pages = export_pages_text(bytes)?;
    Ok(pages.join("\n\n--- Page Break ---\n\n"))
}

/// Exports document text to a clean semantic HTML file.
pub fn export_html(bytes: &[u8], title: &str) -> Result<String, CoreError> {
    let pages = export_pages_text(bytes)?;
    let mut html = format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>{}</title></head><body>\n",
        escape_xml(title)
    );
    for (idx, txt) in pages.iter().enumerate() {
        html.push_str(&format!("<section data-page=\"{}\"><h2>Page {}</h2>\n", idx + 1, idx + 1));
        for line in txt.lines() {
            let t = line.trim();
            if !t.is_empty() {
                html.push_str(&format!("<p>{}</p>\n", escape_xml(t)));
            }
        }
        html.push_str("</section>\n");
    }
    html.push_str("</body></html>\n");
    Ok(html)
}

/// Exports document text to a lightweight RTF document.
pub fn export_rtf(bytes: &[u8]) -> Result<Vec<u8>, CoreError> {
    let pages = export_pages_text(bytes)?;
    let mut rtf = String::from("{\\rtf1\\ansi\\deff0{\\fonttbl{\\f0 Arial;}}\\f0\\fs22\n");
    for (idx, txt) in pages.iter().enumerate() {
        if idx > 0 {
            rtf.push_str("\\page\n");
        }
        for line in txt.lines() {
            for ch in line.chars() {
                match ch {
                    '\\' => rtf.push_str("\\\\"),
                    '{' => rtf.push_str("\\{"),
                    '}' => rtf.push_str("\\}"),
                    c if c.is_ascii() => rtf.push(c),
                    c => rtf.push_str(&format!("\\u{}?", c as i32)),
                }
            }
            rtf.push_str("\\par\n");
        }
    }
    rtf.push('}');
    Ok(rtf.into_bytes())
}

/// Saves a rasterized RGBA page image to PNG, JPEG, BMP, or WebP based on file extension.
pub fn export_rgba_image(img: &RgbaImage, path: &Path) -> Result<(), CoreError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let res = match ext.as_str() {
        "jpg" | "jpeg" => image::DynamicImage::ImageRgba8(img.clone())
            .to_rgb8()
            .save_with_format(path, ImageFormat::Jpeg),
        "bmp" => img.save_with_format(path, ImageFormat::Bmp),
        "webp" => img.save_with_format(path, ImageFormat::WebP),
        _ => img.save_with_format(path, ImageFormat::Png),
    };
    res.map_err(|e| CoreError::DocumentSave {
        path: path.to_path_buf(),
        reason: format!("Image export failed: {e}"),
    })
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn build_stored_zip(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let offset = buf.len() as u32;
        let sum = crc32(data);
        let len = data.len() as u32;
        let nb = name.as_bytes();
        let nlen = nb.len() as u16;

        // Local file header
        buf.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        buf.extend_from_slice(&20u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // store (no compression)
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&sum.to_le_bytes());
        buf.extend_from_slice(&len.to_le_bytes());
        buf.extend_from_slice(&len.to_le_bytes());
        buf.extend_from_slice(&nlen.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(nb);
        buf.extend_from_slice(data);

        // Central directory header
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&sum.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&nlen.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(nb);
    }
    let cd_offset = buf.len() as u32;
    let cd_size = central.len() as u32;
    let count = entries.len() as u16;
    buf.extend_from_slice(&central);

    // End of central directory
    buf.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&count.to_le_bytes());
    buf.extend_from_slice(&count.to_le_bytes());
    buf.extend_from_slice(&cd_size.to_le_bytes());
    buf.extend_from_slice(&cd_offset.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf
}

/// Exports document text as a minimal valid OOXML `.docx` ZIP package with zero extra crates.
pub fn export_docx(bytes: &[u8]) -> Result<Vec<u8>, CoreError> {
    let pages = export_pages_text(bytes)?;
    let mut doc_xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>",
    );
    for (idx, txt) in pages.iter().enumerate() {
        if idx > 0 {
            doc_xml.push_str("<w:p><w:r><w:br w:type=\"page\"/></w:r></w:p>");
        }
        for line in txt.lines() {
            doc_xml.push_str("<w:p><w:r><w:t xml:space=\"preserve\">");
            doc_xml.push_str(&escape_xml(line));
            doc_xml.push_str("</w:t></w:r></w:p>");
        }
    }
    doc_xml.push_str("<w:sectPr/></w:body></w:document>");

    let content_types = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/></Types>";
    let rels = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/></Relationships>";

    Ok(build_stored_zip(&[
        ("[Content_Types].xml", content_types.as_bytes().to_vec()),
        ("_rels/.rels", rels.as_bytes().to_vec()),
        ("word/document.xml", doc_xml.into_bytes()),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_pdf_from_text_and_exports_txt_html_rtf_and_docx() {
        let pdf = create_pdf_from_text("Sample", "Hello Phase 9 Conversion\nLine Two Here")
            .unwrap_or_else(|e| panic!("{e}"));
        let txt = export_plain_text(&pdf).unwrap_or_else(|e| panic!("{e}"));
        assert!(txt.contains("Hello Phase 9 Conversion"));

        let html = export_html(&pdf, "Sample").unwrap_or_else(|e| panic!("{e}"));
        assert!(html.contains("<p>Hello Phase 9 Conversion</p>"));

        let rtf = String::from_utf8_lossy(&export_rtf(&pdf).unwrap_or_else(|e| panic!("{e}"))).into_owned();
        assert!(rtf.starts_with("{\\rtf1"));

        let docx = export_docx(&pdf).unwrap_or_else(|e| panic!("{e}"));
        assert!(docx.starts_with(b"PK\x03\x04"));
        assert!(String::from_utf8_lossy(&docx).contains("word/document.xml"));
    }

    #[test]
    fn creates_pdf_from_png_image() {
        let dir = std::env::temp_dir().join(format!("repdf_img2pdf_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let img_path = dir.join("tiny.png");
        let img = RgbaImage::from_pixel(32, 16, image::Rgba([193, 95, 60, 255]));
        export_rgba_image(&img, &img_path).unwrap_or_else(|e| panic!("{e}"));

        let pdf = create_pdf_from_images(&[img_path]).unwrap_or_else(|e| panic!("{e}"));
        let doc = Document::load_mem(&pdf).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc.get_pages().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
