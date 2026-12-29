//! Review markup upgrades: dynamic/custom Stamps with crisp `/AP /N` streams,
//! threaded comment listing (`/IRT`), and Adobe **XFDF** XML export & import.

use crate::coords::PdfRectPt;
use crate::error::CoreError;
use lopdf::{Document, Object, ObjectId, Stream, StringFormat, dictionary};
use quick_xml::Reader;
use quick_xml::events::Event;

/// Built-in review stamp presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StampPreset {
    Approved,
    Draft,
    Confidential,
    Final,
    Reviewed,
    Void,
}

impl StampPreset {
    pub const ALL: [Self; 6] = [
        Self::Approved,
        Self::Draft,
        Self::Confidential,
        Self::Final,
        Self::Reviewed,
        Self::Void,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Approved => "APPROVED",
            Self::Draft => "DRAFT",
            Self::Confidential => "CONFIDENTIAL",
            Self::Final => "FINAL",
            Self::Reviewed => "REVIEWED",
            Self::Void => "VOID",
        }
    }

    pub fn color_rgb(self) -> [u8; 3] {
        match self {
            Self::Approved | Self::Final => [38, 128, 72],
            Self::Draft | Self::Reviewed => [42, 92, 168],
            Self::Confidential | Self::Void => [186, 46, 46],
        }
    }
}

/// Summary of one review comment/annotation (with optional `/IRT` reply parent).
#[derive(Debug, Clone, PartialEq)]
pub struct CommentSummary {
    pub page_index: usize,
    pub subtype: String,
    pub author: String,
    pub contents: String,
    pub rect_pt: PdfRectPt,
    pub is_reply: bool,
}

fn decode_str(obj: &Object) -> String {
    obj.as_str()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default()
}

fn num(o: &Object) -> f32 {
    match o {
        Object::Real(v) => *v as f32,
        Object::Integer(v) => *v as f32,
        _ => 0.0,
    }
}

fn escape_pdf_str(s: &str) -> String {
    s.chars()
        .filter_map(|c| match c {
            '\\' => Some("\\\\".to_string()),
            '(' => Some("\\(".to_string()),
            ')' => Some("\\)".to_string()),
            ch if ch.is_ascii() => Some(ch.to_string()),
            _ => Some("?".to_string()),
        })
        .collect()
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Stamps a crisp bordered custom or dynamic label onto `page_index` with an `/AP /N` stream.
pub fn add_stamp_annotation(
    bytes: &[u8],
    page_index: usize,
    rect_pt: PdfRectPt,
    label: &str,
    color_rgb: [u8; 3],
    include_date: bool,
) -> Result<Vec<u8>, CoreError> {
    let mut doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "stamp".to_string(),
        reason: e.to_string(),
    })?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let Some(&page_id) = pages.get(page_index) else {
        return Err(CoreError::DocumentSave {
            path: "stamp".into(),
            reason: format!("Page {} out of range.", page_index + 1),
        });
    };

    let n = rect_pt.normalized();
    let w = n.width().max(80.0);
    let h = n.height().max(28.0);
    let display = if include_date {
        format!("{} {}", label.trim(), chrono::Local::now().format("%Y-%m-%d"))
    } else {
        label.trim().to_string()
    };
    let r = color_rgb[0] as f32 / 255.0;
    let g = color_rgb[1] as f32 / 255.0;
    let b = color_rgb[2] as f32 / 255.0;
    let font_size = (h * 0.44).clamp(8.0, 22.0);
    let est_w = display.chars().count() as f32 * font_size * 0.54;
    let tx = ((w - est_w) * 0.5).max(6.0);
    let ty = (h - font_size * 0.72) * 0.5;
    let font_id = doc.add_object(Object::Dictionary(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica-Bold",
    }));
    let ap_content = format!(
        "q {r:.3} {g:.3} {b:.3} RG 2 w 1 1 {:.2} {:.2} re S {r:.3} {g:.3} {b:.3} rg BT /F1 {font_size:.2} Tf {tx:.2} {ty:.2} Td ({}) Tj ET Q\n",
        w - 2.0,
        h - 2.0,
        escape_pdf_str(&display)
    );
    let mut ap_stream = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), Object::Real(w as f64), Object::Real(h as f64)],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        },
        ap_content.into_bytes(),
    );
    let _ = ap_stream.compress();
    let ap_id = doc.add_object(Object::Stream(ap_stream));

    let annot_id = doc.add_object(Object::Dictionary(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Stamp",
        "Rect" => vec![
            Object::Real(n.left as f64),
            Object::Real(n.bottom as f64),
            Object::Real((n.left + w) as f64),
            Object::Real((n.bottom + h) as f64),
        ],
        "Contents" => Object::String(display.into_bytes(), StringFormat::Literal),
        "T" => Object::String(b"RE PDF".to_vec(), StringFormat::Literal),
        "C" => vec![Object::Real(r as f64), Object::Real(g as f64), Object::Real(b as f64)],
        "AP" => dictionary! { "N" => Object::Reference(ap_id) },
    }));

    let mut annots = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|pd| pd.get(b"Annots").ok())
        .and_then(|o| match o {
            Object::Array(a) => Some(a.clone()),
            Object::Reference(rid) => doc.get_object(*rid).ok().and_then(|x| x.as_array().ok()).cloned(),
            _ => None,
        })
        .unwrap_or_default();
    annots.push(Object::Reference(annot_id));
    if let Ok(pd) = doc.get_dictionary_mut(page_id) {
        pd.set("Annots", Object::Array(annots));
    }

    let mut out = Vec::with_capacity(bytes.len() + 512);
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "stamp".into(),
        reason: e.to_string(),
    })?;
    Ok(out)
}

/// Lists markup annotations and threaded replies across all pages.
pub fn list_comments(bytes: &[u8]) -> Vec<CommentSummary> {
    let Ok(doc) = Document::load_mem(bytes) else {
        return Vec::new();
    };
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let mut out = Vec::new();
    for (page_index, &pid) in pages.iter().enumerate() {
        let Ok(pd) = doc.get_dictionary(pid) else {
            continue;
        };
        let Ok(annots_obj) = pd.get(b"Annots") else {
            continue;
        };
        let annots = match annots_obj {
            Object::Array(a) => a.clone(),
            Object::Reference(rid) => doc.get_object(*rid).ok().and_then(|x| x.as_array().ok()).cloned().unwrap_or_default(),
            _ => continue,
        };
        for a_ref in annots {
            let Ok(aid) = a_ref.as_reference() else {
                continue;
            };
            let Ok(ad) = doc.get_dictionary(aid) else {
                continue;
            };
            let subtype = ad
                .get(b"Subtype")
                .and_then(|o| o.as_name())
                .ok()
                .map(|n| String::from_utf8_lossy(n).into_owned())
                .unwrap_or_default();
            if subtype == "Widget" || subtype == "Link" || subtype.is_empty() {
                continue;
            }
            let rect_pt = ad
                .get(b"Rect")
                .ok()
                .and_then(|o| o.as_array().ok())
                .filter(|r| r.len() >= 4)
                .map(|r| PdfRectPt::new(num(&r[0]), num(&r[1]), num(&r[2]), num(&r[3])).normalized())
                .unwrap_or_else(|| PdfRectPt::new(0.0, 0.0, 0.0, 0.0));
            out.push(CommentSummary {
                page_index,
                subtype,
                author: ad.get(b"T").ok().map(decode_str).unwrap_or_default(),
                contents: ad.get(b"Contents").ok().map(decode_str).unwrap_or_default(),
                rect_pt,
                is_reply: ad.has(b"IRT"),
            });
        }
    }
    out
}

/// Exports all non-widget/non-link PDF comments to standard Adobe **XFDF** XML.
pub fn export_xfdf(bytes: &[u8]) -> String {
    let comments = list_comments(bytes);
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<xfdf xmlns=\"http://ns.adobe.com/xfdf/\" xml:space=\"preserve\">\n  <annots>\n",
    );
    for c in comments {
        let tag = c.subtype.to_ascii_lowercase();
        let r = c.rect_pt;
        xml.push_str(&format!(
            "    <{tag} page=\"{}\" rect=\"{:.2},{:.2},{:.2},{:.2}\" title=\"{}\"><contents>{}</contents></{tag}>\n",
            c.page_index,
            r.left,
            r.bottom,
            r.right,
            r.top,
            escape_xml(&c.author),
            escape_xml(&c.contents),
        ));
    }
    xml.push_str("  </annots>\n</xfdf>\n");
    xml
}

/// Imports text/stamp/highlight annotations from an Adobe **XFDF** XML string into a PDF.
pub fn import_xfdf(bytes: &[u8], xfdf_xml: &str) -> Result<(Vec<u8>, usize), CoreError> {
    let mut doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "xfdf".to_string(),
        reason: e.to_string(),
    })?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let mut reader = Reader::from_str(xfdf_xml);
    let mut buf = Vec::new();
    let mut imported = 0usize;

    let mut cur_tag = String::new();
    let mut cur_page = 0usize;
    let mut cur_rect = PdfRectPt::new(72.0, 700.0, 180.0, 720.0);
    let mut cur_author = String::new();
    let mut in_contents = false;
    let mut cur_contents = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if name == "contents" {
                    in_contents = true;
                    cur_contents.clear();
                } else if matches!(
                    name.as_str(),
                    "text" | "highlight" | "underline" | "strikeout" | "square" | "stamp"
                ) {
                    cur_tag = name;
                    cur_page = 0;
                    cur_author.clear();
                    cur_contents.clear();
                    for attr in e.attributes().flatten() {
                        let k = attr.key.as_ref();
                        let v = String::from_utf8_lossy(&attr.value);
                        if k == b"page" {
                            cur_page = v.parse::<usize>().unwrap_or(0);
                        } else if k == b"title" {
                            cur_author = v.into_owned();
                        } else if k == b"rect" {
                            let nums: Vec<f32> = v.split(',').filter_map(|p| p.trim().parse().ok()).collect();
                            if nums.len() == 4 {
                                cur_rect = PdfRectPt::new(nums[0], nums[1], nums[2], nums[3]).normalized();
                            }
                        }
                    }
                }
            }
            Ok(Event::Text(e)) if in_contents => {
                if let Ok(t) = e.decode() {
                    cur_contents.push_str(&t);
                }
            }
            Ok(Event::End(ref e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if name == "contents" {
                    in_contents = false;
                } else if !cur_tag.is_empty() && name == cur_tag {
                    if let Some(&pid) = pages.get(cur_page) {
                        let subtype = match cur_tag.as_str() {
                            "highlight" => "Highlight",
                            "underline" => "Underline",
                            "strikeout" => "StrikeOut",
                            "square" => "Square",
                            "stamp" => "Stamp",
                            _ => "Text",
                        };
                        let aid = doc.add_object(Object::Dictionary(dictionary! {
                            "Type" => "Annot",
                            "Subtype" => subtype,
                            "Rect" => vec![
                                Object::Real(cur_rect.left as f64),
                                Object::Real(cur_rect.bottom as f64),
                                Object::Real(cur_rect.right as f64),
                                Object::Real(cur_rect.top as f64),
                            ],
                            "T" => Object::String(cur_author.as_bytes().to_vec(), StringFormat::Literal),
                            "Contents" => Object::String(cur_contents.as_bytes().to_vec(), StringFormat::Literal),
                        }));
                        let mut annots = doc
                            .get_dictionary(pid)
                            .ok()
                            .and_then(|pd| pd.get(b"Annots").ok())
                            .and_then(|o| match o {
                                Object::Array(a) => Some(a.clone()),
                                Object::Reference(rid) => doc.get_object(*rid).ok().and_then(|x| x.as_array().ok()).cloned(),
                                _ => None,
                            })
                            .unwrap_or_default();
                        annots.push(Object::Reference(aid));
                        if let Ok(pd) = doc.get_dictionary_mut(pid) {
                            pd.set("Annots", Object::Array(annots));
                        }
                        imported += 1;
                    }
                    cur_tag.clear();
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => {
                return Err(CoreError::DocumentSave {
                    path: "xfdf".into(),
                    reason: format!("Invalid XFDF XML: {err}"),
                });
            }
            _ => {}
        }
        buf.clear();
    }

    let mut out = Vec::with_capacity(bytes.len() + 256);
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "xfdf".into(),
        reason: e.to_string(),
    })?;
    Ok((out, imported))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::generate_standard_sample_pdf;

    #[test]
    fn stamps_exports_xfdf_and_imports_round_trip() {
        let src = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let stamped = add_stamp_annotation(
            &src,
            0,
            PdfRectPt::new(360.0, 740.0, 520.0, 780.0),
            "APPROVED",
            StampPreset::Approved.color_rgb(),
            false,
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let comments = list_comments(&stamped);
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].subtype, "Stamp");
        assert_eq!(comments[0].contents, "APPROVED");

        let xfdf = export_xfdf(&stamped);
        assert!(xfdf.contains("<stamp"));
        assert!(xfdf.contains("APPROVED"));

        let (reimported, count) = import_xfdf(&src, &xfdf).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(count, 1);
        assert_eq!(list_comments(&reimported).len(), 1);
    }
}
