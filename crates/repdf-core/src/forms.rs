//! Pure-Rust AcroForm field inspection, filling, and static flattening backed by `lopdf`.

use crate::coords::PdfRectPt;
use crate::error::CoreError;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat, dictionary};
use std::collections::{BTreeMap, HashMap};

/// Kind of interactive PDF AcroForm field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormFieldKind {
    Text,
    Checkbox,
    Radio,
    ComboBox,
    ListBox,
    Button,
    Signature,
    Unknown,
}

impl FormFieldKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Checkbox => "Checkbox",
            Self::Radio => "Radio",
            Self::ComboBox => "Dropdown",
            Self::ListBox => "List",
            Self::Button => "Button",
            Self::Signature => "Signature",
            Self::Unknown => "Field",
        }
    }
}

/// Serializable representation of one interactive AcroForm field for UI editing.
#[derive(Debug, Clone, PartialEq)]
pub struct FormFieldInfo {
    /// Fully qualified field name (e.g., `"candidate.surname"`).
    pub name: String,
    pub kind: FormFieldKind,
    /// Current value string (`"Yes"`/`"Off"` for checkboxes/radios).
    pub value: String,
    /// Choice options for ComboBox / ListBox fields.
    pub options: Vec<String>,
    pub page_index: usize,
    pub rect_pt: PdfRectPt,
    pub read_only: bool,
}

/// Pending field value edit applied atomically via [`apply_form_values`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormFieldUpdate {
    pub name: String,
    pub value: String,
}

fn decode_pdf_text(obj: &Object) -> String {
    match obj {
        Object::String(bytes, _) => {
            if bytes.starts_with(&[0xFE, 0xFF]) {
                let u16s: Vec<u16> = bytes[2..]
                    .chunks_exact(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                String::from_utf16_lossy(&u16s)
            } else {
                String::from_utf8_lossy(bytes).into_owned()
            }
        }
        Object::Name(n) => String::from_utf8_lossy(n).into_owned(),
        _ => String::new(),
    }
}

fn encode_pdf_text(value: &str) -> Object {
    if value.is_ascii() {
        Object::String(value.as_bytes().to_vec(), StringFormat::Literal)
    } else {
        let mut bytes = Vec::with_capacity(2 + value.len() * 2);
        bytes.push(0xFE);
        bytes.push(0xFF);
        for cu in value.encode_utf16() {
            bytes.extend_from_slice(&cu.to_be_bytes());
        }
        Object::String(bytes, StringFormat::Hexadecimal)
    }
}

fn read_rect(dict: &Dictionary) -> PdfRectPt {
    let Ok(arr) = dict.get(b"Rect").and_then(Object::as_array) else {
        return PdfRectPt::new(0.0, 0.0, 0.0, 0.0);
    };
    if arr.len() < 4 {
        return PdfRectPt::new(0.0, 0.0, 0.0, 0.0);
    }
    let f = |o: &Object| match o {
        Object::Real(v) => *v as f32,
        Object::Integer(v) => *v as f32,
        _ => 0.0,
    };
    PdfRectPt::new(f(&arr[0]), f(&arr[1]), f(&arr[2]), f(&arr[3])).normalized()
}

fn resolve_inherited<'a>(doc: &'a Document, id: ObjectId, key: &[u8]) -> Option<&'a Object> {
    let mut cur = Some(id);
    let mut depth = 0;
    while let Some(nid) = cur {
        if depth > 16 {
            break;
        }
        let dict = doc.get_dictionary(nid).ok()?;
        if let Ok(val) = dict.get(key) {
            return Some(val);
        }
        cur = dict.get(b"Parent").and_then(Object::as_reference).ok();
        depth += 1;
    }
    None
}

fn full_field_name(doc: &Document, id: ObjectId) -> String {
    let mut parts = Vec::new();
    let mut cur = Some(id);
    let mut depth = 0;
    while let Some(nid) = cur {
        if depth > 16 {
            break;
        }
        let Ok(dict) = doc.get_dictionary(nid) else {
            break;
        };
        if let Ok(t) = dict.get(b"T") {
            let s = decode_pdf_text(t);
            if !s.is_empty() {
                parts.push(s);
            }
        }
        cur = dict.get(b"Parent").and_then(Object::as_reference).ok();
        depth += 1;
    }
    parts.reverse();
    parts.join(".")
}

fn classify_field(doc: &Document, id: ObjectId) -> (FormFieldKind, bool) {
    let ft = resolve_inherited(doc, id, b"FT")
        .and_then(|o| o.as_name().ok())
        .unwrap_or(b"");
    let ff = resolve_inherited(doc, id, b"Ff")
        .and_then(|o| o.as_i64().ok())
        .unwrap_or(0) as u32;
    let read_only = (ff & 1) != 0;

    let kind = match ft {
        b"Tx" => FormFieldKind::Text,
        b"Sig" => FormFieldKind::Signature,
        b"Btn" => {
            if (ff & (1 << 16)) != 0 {
                FormFieldKind::Button
            } else if (ff & (1 << 15)) != 0 {
                FormFieldKind::Radio
            } else {
                FormFieldKind::Checkbox
            }
        }
        b"Ch" => {
            if (ff & (1 << 17)) != 0 {
                FormFieldKind::ComboBox
            } else {
                FormFieldKind::ListBox
            }
        }
        _ => FormFieldKind::Unknown,
    };
    (kind, read_only)
}

fn read_options(doc: &Document, id: ObjectId) -> Vec<String> {
    let Some(Object::Array(arr)) = resolve_inherited(doc, id, b"Opt") else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| match item {
            Object::Array(pair) if pair.len() >= 2 => Some(decode_pdf_text(&pair[1])),
            other => {
                let s = decode_pdf_text(other);
                (!s.is_empty()).then_some(s)
            }
        })
        .collect()
}

fn load_doc(bytes: &[u8]) -> Result<Document, CoreError> {
    Document::load_mem(bytes).map_err(|err| CoreError::DocumentOpen {
        name: "AcroForm".to_string(),
        reason: err.to_string(),
    })
}

fn save_doc(doc: &mut Document) -> Result<Vec<u8>, CoreError> {
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|err| CoreError::DocumentSave {
        path: "AcroForm".into(),
        reason: err.to_string(),
    })?;
    Ok(out)
}

/// Discovers all interactive AcroForm widget fields across the document.
pub fn inspect_form_fields(bytes: &[u8]) -> Result<Vec<FormFieldInfo>, CoreError> {
    let doc = load_doc(bytes)?;
    let pages: BTreeMap<u32, ObjectId> = doc.get_pages();
    let mut fields = Vec::new();

    for (page_num, page_id) in pages {
        let page_index = page_num.saturating_sub(1) as usize;
        let Ok(page_dict) = doc.get_dictionary(page_id) else {
            continue;
        };
        let Ok(annots) = page_dict.get(b"Annots").and_then(Object::as_array) else {
            continue;
        };
        for annot_obj in annots {
            let Ok(annot_id) = annot_obj.as_reference() else {
                continue;
            };
            let Ok(annot_dict) = doc.get_dictionary(annot_id) else {
                continue;
            };
            let is_widget = annot_dict
                .get(b"Subtype")
                .and_then(Object::as_name)
                .is_ok_and(|s| s == b"Widget");
            if !is_widget {
                continue;
            }
            let (kind, read_only) = classify_field(&doc, annot_id);
            let name = full_field_name(&doc, annot_id);
            if name.is_empty() && kind == FormFieldKind::Unknown {
                continue;
            }
            let raw_val = resolve_inherited(&doc, annot_id, b"V")
                .map(decode_pdf_text)
                .unwrap_or_default();
            let value = match kind {
                FormFieldKind::Checkbox | FormFieldKind::Radio => {
                    let as_state = annot_dict
                        .get(b"AS")
                        .map(decode_pdf_text)
                        .unwrap_or_else(|_| raw_val.clone());
                    if as_state.is_empty() {
                        "Off".to_string()
                    } else {
                        as_state
                    }
                }
                _ => raw_val,
            };
            let options = read_options(&doc, annot_id);
            fields.push(FormFieldInfo {
                name,
                kind,
                value,
                options,
                page_index,
                rect_pt: read_rect(annot_dict),
                read_only,
            });
        }
    }

    Ok(fields)
}

/// Applies field value updates and sets `/NeedAppearances true` so viewers render them.
pub fn apply_form_values(bytes: &[u8], updates: &[FormFieldUpdate]) -> Result<Vec<u8>, CoreError> {
    if updates.is_empty() {
        return Ok(bytes.to_vec());
    }
    let mut doc = load_doc(bytes)?;
    let update_map: HashMap<&str, &str> = updates
        .iter()
        .map(|u| (u.name.as_str(), u.value.as_str()))
        .collect();

    let page_ids: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let mut target_dicts: Vec<(ObjectId, FormFieldKind, String)> = Vec::new();
    for page_id in page_ids {
        let Ok(page_dict) = doc.get_dictionary(page_id) else {
            continue;
        };
        let Ok(annots) = page_dict.get(b"Annots").and_then(Object::as_array) else {
            continue;
        };
        for annot_obj in annots {
            let Ok(annot_id) = annot_obj.as_reference() else {
                continue;
            };
            let name = full_field_name(&doc, annot_id);
            if let Some(&new_val) = update_map.get(name.as_str()) {
                let (kind, read_only) = classify_field(&doc, annot_id);
                if !read_only {
                    target_dicts.push((annot_id, kind, new_val.to_string()));
                }
            }
        }
    }

    for (annot_id, kind, new_val) in target_dicts {
        // Update both widget dict and merged parent field if distinct.
        let parent_ref = doc
            .get_dictionary(annot_id)
            .ok()
            .and_then(|d| d.get(b"Parent").and_then(Object::as_reference).ok());
        match kind {
            FormFieldKind::Checkbox | FormFieldKind::Radio => {
                let state_name = if new_val.eq_ignore_ascii_case("off")
                    || new_val.eq_ignore_ascii_case("false")
                    || new_val.is_empty()
                {
                    b"Off".to_vec()
                } else {
                    new_val.as_bytes().to_vec()
                };
                if let Ok(d) = doc.get_dictionary_mut(annot_id) {
                    d.set("V", Object::Name(state_name.clone()));
                    d.set("AS", Object::Name(state_name.clone()));
                }
                if let Some(pid) = parent_ref
                    && let Ok(pd) = doc.get_dictionary_mut(pid)
                {
                    pd.set("V", Object::Name(state_name));
                }
            }
            _ => {
                let encoded = encode_pdf_text(&new_val);
                if let Ok(d) = doc.get_dictionary_mut(annot_id) {
                    d.set("V", encoded.clone());
                }
                if let Some(pid) = parent_ref
                    && let Ok(pd) = doc.get_dictionary_mut(pid)
                {
                    pd.set("V", encoded);
                }
            }
        }
    }

    if let Ok(catalog_id) = doc.trailer.get(b"Root").and_then(Object::as_reference) {
        let acro_ref = doc
            .get_dictionary(catalog_id)
            .ok()
            .and_then(|c| c.get(b"AcroForm").and_then(Object::as_reference).ok());
        if let Some(aid) = acro_ref {
            if let Ok(acro) = doc.get_dictionary_mut(aid) {
                acro.set("NeedAppearances", Object::Boolean(true));
            }
        } else if let Ok(cat) = doc.get_dictionary_mut(catalog_id)
            && let Ok(Object::Dictionary(acro)) = cat.get_mut(b"AcroForm")
        {
            acro.set("NeedAppearances", Object::Boolean(true));
        }
    }

    save_doc(&mut doc)
}

fn escape_pdf_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        let safe = if ch.is_ascii() { ch } else { '?' };
        match safe {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\r' | '\n' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

/// Permanently flattens all AcroForm widgets into static page graphics/text and
/// removes `/AcroForm` from the catalog.
pub fn flatten_acroforms(bytes: &[u8]) -> Result<Vec<u8>, CoreError> {
    let mut doc = load_doc(bytes)?;
    let font_id = doc.add_object(Object::Dictionary(lopdf::dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    }));

    let page_ids: Vec<ObjectId> = doc.get_pages().into_values().collect();
    for page_id in page_ids {
        let (overlay_ops, kept_annots) = {
            let Ok(page_dict) = doc.get_dictionary(page_id) else {
                continue;
            };
            let Ok(annots) = page_dict.get(b"Annots").and_then(Object::as_array) else {
                continue;
            };
            let mut ops = String::new();
            let mut kept = Vec::new();
            for annot_obj in annots {
                let Ok(annot_id) = annot_obj.as_reference() else {
                    kept.push(annot_obj.clone());
                    continue;
                };
                let Ok(annot_dict) = doc.get_dictionary(annot_id) else {
                    continue;
                };
                let is_widget = annot_dict
                    .get(b"Subtype")
                    .and_then(Object::as_name)
                    .is_ok_and(|s| s == b"Widget");
                if !is_widget {
                    kept.push(annot_obj.clone());
                    continue;
                }
                let (kind, _) = classify_field(&doc, annot_id);
                let rect = read_rect(annot_dict);
                let val = resolve_inherited(&doc, annot_id, b"V")
                    .map(decode_pdf_text)
                    .unwrap_or_default();
                match kind {
                    FormFieldKind::Checkbox | FormFieldKind::Radio => {
                        let as_s = annot_dict
                            .get(b"AS")
                            .map(decode_pdf_text)
                            .unwrap_or(val);
                        if !as_s.is_empty() && !as_s.eq_ignore_ascii_case("off") {
                            let pad = (rect.width().min(rect.height()) * 0.2).max(1.5);
                            ops.push_str(&format!(
                                "q 1.4 w 0.16 0.15 0.14 RG {:.2} {:.2} m {:.2} {:.2} l S {:.2} {:.2} m {:.2} {:.2} l S Q\n",
                                rect.left + pad,
                                rect.bottom + pad,
                                rect.right - pad,
                                rect.top - pad,
                                rect.left + pad,
                                rect.top - pad,
                                rect.right - pad,
                                rect.bottom + pad
                            ));
                        }
                    }
                    FormFieldKind::Text | FormFieldKind::ComboBox | FormFieldKind::ListBox => {
                        if !val.trim().is_empty() {
                            let size = (rect.height() * 0.62).clamp(6.0, 14.0);
                            let baseline_y = rect.bottom + (rect.height() - size) * 0.5 + 1.5;
                            ops.push_str(&format!(
                                "q 0.16 0.15 0.14 rg BT /F_REFORM {size:.2} Tf {:.2} {:.2} Td ({}) Tj ET Q\n",
                                rect.left + 3.0,
                                baseline_y,
                                escape_pdf_literal(&val)
                            ));
                        }
                    }
                    _ => {}
                }
            }
            (ops, kept)
        };

        if !overlay_ops.is_empty() {
            // Attach Helvetica fallback font into page /Resources /Font.
            ensure_page_font_resource(&mut doc, page_id, b"F_REFORM", font_id);
            let stream_id = doc.add_object(Stream::new(Dictionary::new(), overlay_ops.into_bytes()));
            append_content_stream(&mut doc, page_id, stream_id);
        }

        if let Ok(page_dict) = doc.get_dictionary_mut(page_id) {
            if kept_annots.is_empty() {
                page_dict.remove(b"Annots");
            } else {
                page_dict.set("Annots", Object::Array(kept_annots));
            }
        }
    }

    if let Ok(catalog_id) = doc.trailer.get(b"Root").and_then(Object::as_reference)
        && let Ok(cat) = doc.get_dictionary_mut(catalog_id)
    {
        cat.remove(b"AcroForm");
    }

    doc.prune_objects();
    save_doc(&mut doc)
}

pub(crate) fn ensure_page_font_resource(
    doc: &mut Document,
    page_id: ObjectId,
    font_key: &[u8],
    font_id: ObjectId,
) {
    let existing_res_ref = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|p| p.get(b"Resources").and_then(Object::as_reference).ok());

    if let Some(res_id) = existing_res_ref {
        let existing_font_ref = doc
            .get_dictionary(res_id)
            .ok()
            .and_then(|r| r.get(b"Font").and_then(Object::as_reference).ok());
        if let Some(fdict_id) = existing_font_ref {
            if let Ok(fd) = doc.get_dictionary_mut(fdict_id) {
                fd.set(font_key.to_vec(), Object::Reference(font_id));
            }
        } else if let Ok(res_dict) = doc.get_dictionary_mut(res_id) {
            match res_dict.get_mut(b"Font") {
                Ok(Object::Dictionary(fd)) => {
                    fd.set(font_key.to_vec(), Object::Reference(font_id));
                }
                _ => {
                    let mut fd = Dictionary::new();
                    fd.set(font_key.to_vec(), Object::Reference(font_id));
                    res_dict.set("Font", Object::Dictionary(fd));
                }
            }
        }
    } else if let Ok(page_dict) = doc.get_dictionary_mut(page_id) {
        match page_dict.get_mut(b"Resources") {
            Ok(Object::Dictionary(res_dict)) => match res_dict.get_mut(b"Font") {
                Ok(Object::Dictionary(fd)) => {
                    fd.set(font_key.to_vec(), Object::Reference(font_id));
                }
                _ => {
                    let mut fd = Dictionary::new();
                    fd.set(font_key.to_vec(), Object::Reference(font_id));
                    res_dict.set("Font", Object::Dictionary(fd));
                }
            },
            _ => {
                let mut fd = Dictionary::new();
                fd.set(font_key.to_vec(), Object::Reference(font_id));
                let mut res_dict = Dictionary::new();
                res_dict.set("Font", Object::Dictionary(fd));
                page_dict.set("Resources", Object::Dictionary(res_dict));
            }
        }
    }
}

pub(crate) fn append_content_stream(doc: &mut Document, page_id: ObjectId, stream_id: ObjectId) {
    let Ok(page_dict) = doc.get_dictionary_mut(page_id) else {
        return;
    };
    match page_dict.get(b"Contents").ok().cloned() {
        Some(Object::Reference(existing_id)) => {
            page_dict.set(
                "Contents",
                Object::Array(vec![
                    Object::Reference(existing_id),
                    Object::Reference(stream_id),
                ]),
            );
        }
        Some(Object::Array(mut arr)) => {
            arr.push(Object::Reference(stream_id));
            page_dict.set("Contents", Object::Array(arr));
        }
        _ => {
            page_dict.set("Contents", Object::Reference(stream_id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    fn build_form_sample_pdf() -> Vec<u8> {
        let mut doc = Document::with_version("1.6");
        let pages_id = doc.new_object_id();
        let page_id = doc.new_object_id();
        let text_w = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Tx",
            "T" => Object::String(b"FullName".to_vec(), StringFormat::Literal),
            "V" => Object::String(b"".to_vec(), StringFormat::Literal),
            "Rect" => vec![72.into(), 700.into(), 280.into(), 722.into()],
            "P" => page_id,
        }));
        let check_w = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Btn",
            "T" => Object::String(b"Agreed".to_vec(), StringFormat::Literal),
            "V" => Object::Name(b"Off".to_vec()),
            "AS" => Object::Name(b"Off".to_vec()),
            "Rect" => vec![72.into(), 660.into(), 90.into(), 678.into()],
            "P" => page_id,
        }));
        let acro_id = doc.add_object(Object::Dictionary(dictionary! {
            "Fields" => vec![text_w.into(), check_w.into()],
        }));
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                "Annots" => vec![text_w.into(), check_w.into()],
            }),
        );
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "AcroForm" => acro_id,
        }));
        doc.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        assert!(doc.save_to(&mut bytes).is_ok());
        bytes
    }

    #[test]
    fn fills_and_flattens_acroform_fields_cleanly() {
        let raw = build_form_sample_pdf();
        let fields = inspect_form_fields(&raw).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(fields.len(), 2);

        let filled = apply_form_values(
            &raw,
            &[
                FormFieldUpdate {
                    name: "FullName".to_string(),
                    value: "Ada Lovelace".to_string(),
                },
                FormFieldUpdate {
                    name: "Agreed".to_string(),
                    value: "Yes".to_string(),
                },
            ],
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let read_back = inspect_form_fields(&filled).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(read_back[0].value, "Ada Lovelace");
        assert_eq!(read_back[1].value, "Yes");

        let flattened = flatten_acroforms(&filled).unwrap_or_else(|e| panic!("{e}"));
        assert!(inspect_form_fields(&flattened).unwrap_or_default().is_empty());
        let doc = Document::load_mem(&flattened).unwrap_or_else(|e| panic!("{e}"));
        let root_id = doc.trailer.get(b"Root").and_then(Object::as_reference).unwrap_or((0, 0));
        assert!(doc.get_dictionary(root_id).unwrap_or_else(|e| panic!("{e}")).get(b"AcroForm").is_err());
        let extracted = doc.extract_text(&[1]).unwrap_or_default();
        assert!(extracted.contains("Ada Lovelace"), "flattened text missing: `{extracted}`");
    }
}
