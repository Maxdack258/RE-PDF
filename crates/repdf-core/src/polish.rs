//! Document polish tools: Watermarks, Backgrounds, Headers & Footers, and Bates Numbering.
//! Uses isolated `q ... Q` envelopes backed by `lopdf` so original content streams remain intact.

use crate::error::CoreError;
use crate::forms::ensure_page_font_resource;
use crate::pages::parse_page_ranges;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

/// Watermark specification applied across a page range.
#[derive(Debug, Clone)]
pub struct WatermarkOptions {
    pub text: String,
    pub font_size_pt: f32,
    pub angle_deg: f32,
    pub opacity: f32,
    pub color_rgb: [u8; 3],
    pub behind_content: bool,
    pub page_range: String,
}

impl Default for WatermarkOptions {
    fn default() -> Self {
        Self {
            text: "CONFIDENTIAL".to_string(),
            font_size_pt: 54.0,
            angle_deg: 45.0,
            opacity: 0.25,
            color_rgb: [180, 48, 48],
            behind_content: false,
            page_range: String::new(),
        }
    }
}

/// Header and Footer template options (`{page}`, `{pages}`, `{date}` tokens supported).
#[derive(Debug, Clone)]
pub struct HeaderFooterOptions {
    pub header_left: String,
    pub header_center: String,
    pub header_right: String,
    pub footer_left: String,
    pub footer_center: String,
    pub footer_right: String,
    pub font_size_pt: f32,
    pub margin_pt: f32,
    pub color_rgb: [u8; 3],
    pub page_range: String,
}

impl Default for HeaderFooterOptions {
    fn default() -> Self {
        Self {
            header_left: String::new(),
            header_center: String::new(),
            header_right: String::new(),
            footer_left: String::new(),
            footer_center: "Page {page} of {pages}".to_string(),
            footer_right: String::new(),
            font_size_pt: 9.0,
            margin_pt: 24.0,
            color_rgb: [60, 60, 60],
            page_range: String::new(),
        }
    }
}

/// Bates numbering stamp configuration.
#[derive(Debug, Clone)]
pub struct BatesOptions {
    pub prefix: String,
    pub suffix: String,
    pub start_number: u64,
    pub digits: usize,
    pub font_size_pt: f32,
    pub bottom_right: bool,
    pub color_rgb: [u8; 3],
    pub page_range: String,
}

impl Default for BatesOptions {
    fn default() -> Self {
        Self {
            prefix: "DOC-".to_string(),
            suffix: String::new(),
            start_number: 1,
            digits: 6,
            font_size_pt: 9.0,
            bottom_right: true,
            color_rgb: [40, 40, 40],
            page_range: String::new(),
        }
    }
}

fn escape_pdf_str(s: &str) -> String {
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

fn page_box(doc: &Document, page_id: ObjectId) -> [f32; 4] {
    let mut cur = Some(page_id);
    while let Some(id) = cur {
        let Ok(d) = doc.get_dictionary(id) else {
            break;
        };
        if let Ok(Object::Array(a)) = d.get(b"CropBox").or_else(|_| d.get(b"MediaBox"))
            && a.len() >= 4
        {
            let n = |o: &Object| match o {
                Object::Real(v) => *v as f32,
                Object::Integer(v) => *v as f32,
                _ => 0.0,
            };
            return [n(&a[0]), n(&a[1]), n(&a[2]), n(&a[3])];
        }
        cur = d.get(b"Parent").ok().and_then(|o| o.as_reference().ok());
    }
    [0.0, 0.0, 595.28, 841.89]
}

fn target_pages(range_str: &str, total: usize) -> Result<Vec<usize>, CoreError> {
    if range_str.trim().is_empty() {
        Ok((0..total).collect())
    } else {
        parse_page_ranges(range_str, total).map_err(|e| CoreError::DocumentSave {
            path: "polish".into(),
            reason: e.to_string(),
        })
    }
}

fn ensure_helvetica_font(doc: &mut Document, font_id: ObjectId, page_id: ObjectId) -> &'static str {
    const FONT_KEY: &str = "REPolF1";
    ensure_page_font_resource(doc, page_id, FONT_KEY.as_bytes(), font_id);
    FONT_KEY
}

fn add_helvetica_font(doc: &mut Document) -> ObjectId {
    doc.add_object(Object::Dictionary(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    }))
}

fn add_ext_gstate_alpha(doc: &mut Document, page_id: ObjectId, alpha: f32) -> String {
    let gs_id = doc.add_object(Object::Dictionary(dictionary! {
        "Type" => "ExtGState",
        "ca" => Object::Real(alpha.clamp(0.0, 1.0) as f64),
        "CA" => Object::Real(alpha.clamp(0.0, 1.0) as f64),
    }));
    let mut res = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|d| d.get(b"Resources").ok())
        .and_then(|o| match o {
            Object::Dictionary(rd) => Some(rd.clone()),
            Object::Reference(rid) => doc.get_dictionary(*rid).cloned().ok(),
            _ => None,
        })
        .unwrap_or_else(Dictionary::new);
    let mut gs_dict = res
        .get(b"ExtGState")
        .ok()
        .and_then(|o| match o {
            Object::Dictionary(gd) => Some(gd.clone()),
            Object::Reference(rid) => doc.get_dictionary(*rid).cloned().ok(),
            _ => None,
        })
        .unwrap_or_else(Dictionary::new);
    let mut n = 1usize;
    let key = loop {
        let cand = format!("REPolGS{n}");
        if !gs_dict.has(cand.as_bytes()) {
            break cand;
        }
        n += 1;
    };
    gs_dict.set(key.clone(), Object::Reference(gs_id));
    res.set("ExtGState", Object::Dictionary(gs_dict));
    if let Ok(pd) = doc.get_dictionary_mut(page_id) {
        pd.set("Resources", Object::Dictionary(res));
    }
    key
}

fn wrap_and_inject(doc: &mut Document, page_id: ObjectId, inject: &str, behind: bool) {
    let orig = doc.get_page_content(page_id);
    let mut combined = Vec::with_capacity(orig.len() + inject.len() + 16);
    if behind {
        combined.extend_from_slice(inject.as_bytes());
        combined.extend_from_slice(b"\nq\n");
        combined.extend_from_slice(&orig);
        combined.extend_from_slice(b"\nQ\n");
    } else {
        combined.extend_from_slice(b"q\n");
        combined.extend_from_slice(&orig);
        combined.extend_from_slice(b"\nQ\n");
        combined.extend_from_slice(inject.as_bytes());
    }
    let mut stream = Stream::new(dictionary! {}, combined);
    let _ = stream.compress();
    let sid = doc.add_object(Object::Stream(stream));
    if let Ok(pd) = doc.get_dictionary_mut(page_id) {
        pd.set("Contents", Object::Reference(sid));
    }
}

/// Applies a diagonal/rotated text watermark across selected pages.
pub fn apply_watermark(bytes: &[u8], opts: &WatermarkOptions) -> Result<Vec<u8>, CoreError> {
    if opts.text.trim().is_empty() {
        return Ok(bytes.to_vec());
    }
    let mut doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "watermark".to_string(),
        reason: e.to_string(),
    })?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let targets = target_pages(&opts.page_range, pages.len())?;
    let rad = opts.angle_deg.to_radians();
    let (s, c) = rad.sin_cos();
    let r = opts.color_rgb[0] as f32 / 255.0;
    let g = opts.color_rgb[1] as f32 / 255.0;
    let b = opts.color_rgb[2] as f32 / 255.0;
    let esc = escape_pdf_str(&opts.text);

    let font_id = add_helvetica_font(&mut doc);
    for idx in targets {
        let Some(&pid) = pages.get(idx) else {
            continue;
        };
        let mb = page_box(&doc, pid);
        let cx = (mb[0] + mb[2]) * 0.5;
        let cy = (mb[1] + mb[3]) * 0.5;
        let est_w = opts.text.chars().count() as f32 * opts.font_size_pt * 0.52;
        let tx = cx - (est_w * 0.5) * c;
        let ty = cy - (est_w * 0.5) * s;
        let font_name = ensure_helvetica_font(&mut doc, font_id, pid);
        let gs_name = add_ext_gstate_alpha(&mut doc, pid, opts.opacity);
        let snippet = format!(
            "q /{gs_name} gs {r:.3} {g:.3} {b:.3} rg BT /{font_name} {:.2} Tf 0 Tr {c:.5} {s:.5} {:.5} {c:.5} {tx:.2} {ty:.2} Tm ({esc}) Tj ET Q\n",
            opts.font_size_pt, -s
        );
        wrap_and_inject(&mut doc, pid, &snippet, opts.behind_content);
    }

    let mut out = Vec::with_capacity(bytes.len() + 512);
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "watermark".into(),
        reason: e.to_string(),
    })?;
    Ok(out)
}

/// Applies a solid background fill color behind page content.
pub fn apply_background_color(
    bytes: &[u8],
    rgb: [u8; 3],
    page_range: &str,
) -> Result<Vec<u8>, CoreError> {
    let mut doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "background".to_string(),
        reason: e.to_string(),
    })?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let targets = target_pages(page_range, pages.len())?;
    let r = rgb[0] as f32 / 255.0;
    let g = rgb[1] as f32 / 255.0;
    let b = rgb[2] as f32 / 255.0;
    for idx in targets {
        let Some(&pid) = pages.get(idx) else {
            continue;
        };
        let mb = page_box(&doc, pid);
        let snippet = format!(
            "q {r:.3} {g:.3} {b:.3} rg {:.2} {:.2} {:.2} {:.2} re f Q\n",
            mb[0],
            mb[1],
            (mb[2] - mb[0]).abs(),
            (mb[3] - mb[1]).abs()
        );
        wrap_and_inject(&mut doc, pid, &snippet, true);
    }
    let mut out = Vec::with_capacity(bytes.len() + 256);
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "background".into(),
        reason: e.to_string(),
    })?;
    Ok(out)
}

fn expand_tokens(template: &str, page_num: usize, total_pages: usize) -> String {
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    template
        .replace("{page}", &page_num.to_string())
        .replace("{pages}", &total_pages.to_string())
        .replace("{date}", &date)
}

/// Applies header and footer text slots (`{page}`, `{pages}`, `{date}`) across pages.
pub fn apply_headers_footers(
    bytes: &[u8],
    opts: &HeaderFooterOptions,
) -> Result<Vec<u8>, CoreError> {
    let mut doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "headers_footers".to_string(),
        reason: e.to_string(),
    })?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let total = pages.len();
    let targets = target_pages(&opts.page_range, total)?;
    let r = opts.color_rgb[0] as f32 / 255.0;
    let g = opts.color_rgb[1] as f32 / 255.0;
    let b = opts.color_rgb[2] as f32 / 255.0;
    let fs = opts.font_size_pt.max(5.0);

    let font_id = add_helvetica_font(&mut doc);
    for idx in targets {
        let Some(&pid) = pages.get(idx) else {
            continue;
        };
        let mb = page_box(&doc, pid);
        let left = mb[0] + opts.margin_pt;
        let right = mb[2] - opts.margin_pt;
        let cx = (mb[0] + mb[2]) * 0.5;
        let top_y = mb[3] - opts.margin_pt;
        let bot_y = mb[1] + opts.margin_pt;
        let font_name = ensure_helvetica_font(&mut doc, font_id, pid);

        let mut snippet = format!("q {r:.3} {g:.3} {b:.3} rg BT /{font_name} {fs:.2} Tf 0 Tr\n");
        let slots = [
            (&opts.header_left, left, top_y, 0.0_f32),
            (&opts.header_center, cx, top_y, 0.5),
            (&opts.header_right, right, top_y, 1.0),
            (&opts.footer_left, left, bot_y, 0.0),
            (&opts.footer_center, cx, bot_y, 0.5),
            (&opts.footer_right, right, bot_y, 1.0),
        ];
        for (tpl, anchor_x, y, align_factor) in slots {
            if tpl.trim().is_empty() {
                continue;
            }
            let text = expand_tokens(tpl, idx + 1, total);
            let est_w = text.chars().count() as f32 * fs * 0.5;
            let x = anchor_x - est_w * align_factor;
            snippet.push_str(&format!(
                "1 0 0 1 {x:.2} {y:.2} Tm ({}) Tj\n",
                escape_pdf_str(&text)
            ));
        }
        snippet.push_str("ET Q\n");
        wrap_and_inject(&mut doc, pid, &snippet, false);
    }

    let mut out = Vec::with_capacity(bytes.len() + 512);
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "headers_footers".into(),
        reason: e.to_string(),
    })?;
    Ok(out)
}

/// Stamps sequential Bates numbers across selected pages.
pub fn apply_bates_numbering(bytes: &[u8], opts: &BatesOptions) -> Result<Vec<u8>, CoreError> {
    let mut doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "bates".to_string(),
        reason: e.to_string(),
    })?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let targets = target_pages(&opts.page_range, pages.len())?;
    let r = opts.color_rgb[0] as f32 / 255.0;
    let g = opts.color_rgb[1] as f32 / 255.0;
    let b = opts.color_rgb[2] as f32 / 255.0;
    let fs = opts.font_size_pt.max(6.0);
    let width = opts.digits.clamp(1, 12);

    let font_id = add_helvetica_font(&mut doc);
    for (seq, idx) in targets.into_iter().enumerate() {
        let Some(&pid) = pages.get(idx) else {
            continue;
        };
        let mb = page_box(&doc, pid);
        let label = format!(
            "{}{:0width$}{}",
            opts.prefix,
            opts.start_number + seq as u64,
            opts.suffix
        );
        let est_w = label.chars().count() as f32 * fs * 0.54;
        let x = if opts.bottom_right {
            mb[2] - 24.0 - est_w
        } else {
            mb[0] + 24.0
        };
        let y = mb[1] + 18.0;
        let font_name = ensure_helvetica_font(&mut doc, font_id, pid);
        let snippet = format!(
            "q {r:.3} {g:.3} {b:.3} rg BT /{font_name} {fs:.2} Tf 0 Tr 1 0 0 1 {x:.2} {y:.2} Tm ({}) Tj ET Q\n",
            escape_pdf_str(&label)
        );
        wrap_and_inject(&mut doc, pid, &snippet, false);
    }

    let mut out = Vec::with_capacity(bytes.len() + 512);
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "bates".into(),
        reason: e.to_string(),
    })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::generate_standard_sample_pdf;

    #[test]
    fn applies_watermark_background_headers_and_bates() {
        let src = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let w = apply_watermark(&src, &WatermarkOptions::default()).unwrap_or_else(|e| panic!("{e}"));
        let bg = apply_background_color(&w, [250, 248, 240], "").unwrap_or_else(|e| panic!("{e}"));
        let hf = apply_headers_footers(&bg, &HeaderFooterOptions::default()).unwrap_or_else(|e| panic!("{e}"));
        let bates = apply_bates_numbering(&hf, &BatesOptions::default()).unwrap_or_else(|e| panic!("{e}"));

        let doc = Document::load_mem(&bates).unwrap_or_else(|e| panic!("{e}"));
        let txt = doc.extract_text(&[1, 2]).unwrap_or_default();
        assert!(txt.contains("CONFIDENTIAL"));
        assert!(txt.contains("Page 1 of 3"));
        assert!(txt.contains("DOC-000001"));
        assert!(txt.contains("DOC-000002"));
    }
}
