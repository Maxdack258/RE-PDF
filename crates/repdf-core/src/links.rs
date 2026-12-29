//! PDF Link annotation (`/Subtype /Link`) inspection, creation (internal page or URI),
//! and deletion backed by `lopdf`.

use crate::coords::PdfRectPt;
use crate::error::CoreError;
use lopdf::{Document, Object, ObjectId, StringFormat, dictionary};
use std::collections::HashMap;

/// Target action of a PDF hyperlink annotation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    Uri(String),
    Page(usize),
}

/// Summary of one existing `/Subtype /Link` annotation.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkInfo {
    pub id_num: u32,
    pub gen_num: u16,
    pub page_index: usize,
    pub rect_pt: PdfRectPt,
    pub target: LinkTarget,
}

fn num(o: &Object) -> f32 {
    match o {
        Object::Real(v) => *v as f32,
        Object::Integer(v) => *v as f32,
        _ => 0.0,
    }
}

/// Lists all URI and internal-page GoTo link annotations across the document.
pub fn list_links(bytes: &[u8]) -> Vec<LinkInfo> {
    let Ok(doc) = Document::load_mem(bytes) else {
        return Vec::new();
    };
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let page_map: HashMap<ObjectId, usize> =
        pages.iter().enumerate().map(|(i, &id)| (id, i)).collect();
    let mut out = Vec::new();

    for (page_index, &page_id) in pages.iter().enumerate() {
        let Ok(pd) = doc.get_dictionary(page_id) else {
            continue;
        };
        let Ok(annots_obj) = pd.get(b"Annots") else {
            continue;
        };
        let annots = match annots_obj {
            Object::Array(a) => a.clone(),
            Object::Reference(rid) => doc
                .get_object(*rid)
                .ok()
                .and_then(|o| o.as_array().ok())
                .cloned()
                .unwrap_or_default(),
            _ => continue,
        };
        for a_ref in annots {
            let Ok(aid) = a_ref.as_reference() else {
                continue;
            };
            let Ok(ad) = doc.get_dictionary(aid) else {
                continue;
            };
            if ad.get(b"Subtype").and_then(|o| o.as_name()).ok() != Some(b"Link") {
                continue;
            }
            let rect_pt = ad
                .get(b"Rect")
                .ok()
                .and_then(|o| o.as_array().ok())
                .filter(|r| r.len() >= 4)
                .map(|r| PdfRectPt::new(num(&r[0]), num(&r[1]), num(&r[2]), num(&r[3])).normalized())
                .unwrap_or_else(|| PdfRectPt::new(0.0, 0.0, 0.0, 0.0));
            let target = ad
                .get(b"A")
                .ok()
                .and_then(|o| match o {
                    Object::Dictionary(d) => Some(d),
                    Object::Reference(rid) => doc.get_dictionary(*rid).ok(),
                    _ => None,
                })
                .and_then(|act| match act.get(b"S").and_then(|o| o.as_name()).ok() {
                    Some(b"URI") => act
                        .get(b"URI")
                        .ok()
                        .and_then(|u| u.as_str().ok())
                        .map(|b| LinkTarget::Uri(String::from_utf8_lossy(b).into_owned())),
                    Some(b"GoTo") => act
                        .get(b"D")
                        .ok()
                        .and_then(|d| d.as_array().ok())
                        .and_then(|arr| arr.first())
                        .and_then(|p| p.as_reference().ok())
                        .and_then(|pid| page_map.get(&pid).copied())
                        .map(LinkTarget::Page),
                    _ => None,
                });
            if let Some(target) = target {
                out.push(LinkInfo {
                    id_num: aid.0,
                    gen_num: aid.1,
                    page_index,
                    rect_pt,
                    target,
                });
            }
        }
    }
    out
}

/// Adds a new URI or internal page-jump link annotation onto `page_index`.
pub fn add_link(
    bytes: &[u8],
    page_index: usize,
    rect_pt: PdfRectPt,
    target: &LinkTarget,
) -> Result<Vec<u8>, CoreError> {
    let mut doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "links".to_string(),
        reason: e.to_string(),
    })?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let Some(&page_id) = pages.get(page_index) else {
        return Err(CoreError::DocumentSave {
            path: "links".into(),
            reason: format!("Page {} out of range.", page_index + 1),
        });
    };
    let action_dict = match target {
        LinkTarget::Uri(uri) => dictionary! {
            "S" => "URI",
            "URI" => Object::String(uri.as_bytes().to_vec(), StringFormat::Literal),
        },
        LinkTarget::Page(dest_idx) => {
            let Some(&dest_id) = pages.get(*dest_idx) else {
                return Err(CoreError::DocumentSave {
                    path: "links".into(),
                    reason: format!("Target page {} out of range.", dest_idx + 1),
                });
            };
            dictionary! {
                "S" => "GoTo",
                "D" => vec![Object::Reference(dest_id), Object::Name(b"Fit".to_vec())],
            }
        }
    };
    let r = rect_pt.normalized();
    let annot_id = doc.add_object(Object::Dictionary(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
        "Rect" => vec![
            Object::Real(r.left as f64),
            Object::Real(r.bottom as f64),
            Object::Real(r.right as f64),
            Object::Real(r.top as f64),
        ],
        "Border" => vec![0.into(), 0.into(), 1.into()],
        "C" => vec![Object::Real(0.757), Object::Real(0.373), Object::Real(0.235)],
        "A" => Object::Dictionary(action_dict),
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

    let mut out = Vec::with_capacity(bytes.len() + 256);
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "links".into(),
        reason: e.to_string(),
    })?;
    Ok(out)
}

/// Removes a link annotation by its indirect object ID.
pub fn delete_link(bytes: &[u8], annot_id: (u32, u16)) -> Result<Vec<u8>, CoreError> {
    let mut doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "links".to_string(),
        reason: e.to_string(),
    })?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let target: ObjectId = annot_id;
    for page_id in pages {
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
        let before = annots.len();
        annots.retain(|o| o.as_reference().ok() != Some(target));
        if annots.len() != before
            && let Ok(pd) = doc.get_dictionary_mut(page_id)
        {
            pd.set("Annots", Object::Array(annots));
        }
    }
    let mut out = Vec::with_capacity(bytes.len());
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "links".into(),
        reason: e.to_string(),
    })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::generate_standard_sample_pdf;

    #[test]
    fn adds_lists_and_deletes_uri_and_internal_links() {
        let src = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let with_uri = add_link(
            &src,
            0,
            PdfRectPt::new(72.0, 680.0, 220.0, 700.0),
            &LinkTarget::Uri("https://example.org".to_string()),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let with_both = add_link(
            &with_uri,
            0,
            PdfRectPt::new(72.0, 640.0, 180.0, 660.0),
            &LinkTarget::Page(2),
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let links = list_links(&with_both);
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].target, LinkTarget::Uri("https://example.org".to_string()));
        assert_eq!(links[1].target, LinkTarget::Page(2));

        let removed = delete_link(&with_both, (links[0].id_num, links[0].gen_num))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(list_links(&removed).len(), 1);
    }
}
