//! Baseline PDF Accessibility Checker (PDF/UA-inspired) and basic tagging fixes:
//! `/Title`, `/Lang`, `/MarkInfo /Marked`, `/StructTreeRoot`, `Figure` `/Alt` text,
//! page `/Tabs /S`, and accessibility-extraction permission flag.

use crate::error::CoreError;
use lopdf::{Dictionary, Document, Object, ObjectId, StringFormat, dictionary};

/// Severity of an accessibility diagnostic item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum A11ySeverity {
    Pass,
    Warning,
    Error,
}

/// One diagnostic check row reported by [`inspect_accessibility`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yCheckItem {
    pub id: &'static str,
    pub label: &'static str,
    pub severity: A11ySeverity,
    pub detail: String,
}

/// Summary of one node in a document's `/StructTreeRoot` logical tag tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagNodeSummary {
    pub tag: String,
    pub alt_text: Option<String>,
    pub depth: usize,
}

/// Complete accessibility inspection snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccessibilityReport {
    pub document_title: Option<String>,
    pub language: Option<String>,
    pub is_tagged: bool,
    pub tag_nodes: Vec<TagNodeSummary>,
    pub checks: Vec<A11yCheckItem>,
}

fn decode_str(obj: &Object) -> String {
    match obj {
        Object::String(b, _) => {
            if b.starts_with(&[0xFE, 0xFF]) {
                let u16s: Vec<u16> = b[2..]
                    .chunks_exact(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                String::from_utf16_lossy(&u16s)
            } else {
                String::from_utf8_lossy(b).into_owned()
            }
        }
        Object::Name(n) => String::from_utf8_lossy(n).into_owned(),
        _ => String::new(),
    }
}

fn walk_struct_node(doc: &Document, obj: &Object, depth: usize, out: &mut Vec<TagNodeSummary>) {
    if depth > 12 || out.len() >= 120 {
        return;
    }
    let dict = match obj {
        Object::Dictionary(d) => Some(d),
        Object::Reference(id) => doc.get_dictionary(*id).ok(),
        _ => None,
    };
    let Some(d) = dict else {
        return;
    };
    if let Ok(tag) = d.get(b"S").and_then(Object::as_name) {
        let alt_text = d
            .get(b"Alt")
            .ok()
            .map(decode_str)
            .filter(|s| !s.trim().is_empty());
        out.push(TagNodeSummary {
            tag: String::from_utf8_lossy(tag).into_owned(),
            alt_text,
            depth,
        });
    }
    if let Ok(kids) = d.get(b"K") {
        match kids {
            Object::Array(arr) => {
                for k in arr {
                    walk_struct_node(doc, k, depth + 1, out);
                }
            }
            other => walk_struct_node(doc, other, depth + 1, out),
        }
    }
}

/// Audits document accessibility metadata, tag tree, alt text, tab order, and permissions.
pub fn inspect_accessibility(bytes: &[u8]) -> AccessibilityReport {
    let Ok(doc) = Document::load_mem(bytes) else {
        return AccessibilityReport {
            checks: vec![A11yCheckItem {
                id: "parse",
                label: "Readable PDF structure",
                severity: A11ySeverity::Error,
                detail: "Could not parse PDF bytes.".to_string(),
            }],
            ..AccessibilityReport::default()
        };
    };

    let info_title = doc
        .trailer
        .get(b"Info")
        .ok()
        .and_then(|o| match o {
            Object::Dictionary(d) => Some(d),
            Object::Reference(id) => doc.get_dictionary(*id).ok(),
            _ => None,
        })
        .and_then(|d| d.get(b"Title").ok())
        .map(decode_str)
        .filter(|s| !s.trim().is_empty());

    let catalog = doc.catalog().ok();
    let language = catalog
        .and_then(|c| c.get(b"Lang").ok())
        .map(decode_str)
        .filter(|s| !s.trim().is_empty());

    let is_tagged = catalog
        .and_then(|c| c.get(b"MarkInfo").ok())
        .and_then(|o| match o {
            Object::Dictionary(d) => Some(d),
            Object::Reference(id) => doc.get_dictionary(*id).ok(),
            _ => None,
        })
        .and_then(|m| m.get(b"Marked").and_then(Object::as_bool).ok())
        .unwrap_or(false);

    let mut tag_nodes = Vec::new();
    if let Some(root) = catalog.and_then(|c| c.get(b"StructTreeRoot").ok()) {
        walk_struct_node(&doc, root, 0, &mut tag_nodes);
    }

    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let pages_missing_tabs = pages
        .iter()
        .filter(|&&pid| {
            doc.get_dictionary(pid)
                .ok()
                .and_then(|d| d.get(b"Tabs").and_then(Object::as_name).ok())
                != Some(b"S")
        })
        .count();

    let figure_missing_alt = tag_nodes
        .iter()
        .filter(|n| n.tag == "Figure" && n.alt_text.is_none())
        .count();

    let a11y_extract_blocked = doc
        .trailer
        .get(b"Encrypt")
        .ok()
        .and_then(|o| match o {
            Object::Dictionary(d) => Some(d),
            Object::Reference(id) => doc.get_dictionary(*id).ok(),
            _ => None,
        })
        .and_then(|e| e.get(b"P").and_then(Object::as_i64).ok())
        .is_some_and(|p| (p as u32 & (1 << 9)) == 0);

    let checks = vec![
        A11yCheckItem {
            id: "title",
            label: "Document Title",
            severity: if info_title.is_some() { A11ySeverity::Pass } else { A11ySeverity::Error },
            detail: info_title
                .clone()
                .unwrap_or_else(|| "Missing /Info /Title (screen readers read the filename).".to_string()),
        },
        A11yCheckItem {
            id: "language",
            label: "Document Language (/Lang)",
            severity: if language.is_some() { A11ySeverity::Pass } else { A11ySeverity::Error },
            detail: language
                .clone()
                .unwrap_or_else(|| "Missing Catalog /Lang (e.g. `en-US`).".to_string()),
        },
        A11yCheckItem {
            id: "tagged",
            label: "Tagged PDF (/MarkInfo)",
            severity: if is_tagged && !tag_nodes.is_empty() {
                A11ySeverity::Pass
            } else if is_tagged {
                A11ySeverity::Warning
            } else {
                A11ySeverity::Error
            },
            detail: if is_tagged && !tag_nodes.is_empty() {
                format!("Marked true with {} tag node(s).", tag_nodes.len())
            } else if is_tagged {
                "Marked true, but /StructTreeRoot has no tag nodes yet.".to_string()
            } else {
                "Document is not marked as tagged.".to_string()
            },
        },
        A11yCheckItem {
            id: "tabs",
            label: "Page Tab Order (/Tabs /S)",
            severity: if pages_missing_tabs == 0 {
                A11ySeverity::Pass
            } else {
                A11ySeverity::Warning
            },
            detail: if pages_missing_tabs == 0 {
                format!("All {} page(s) use structure tab order.", pages.len())
            } else {
                format!("{pages_missing_tabs} of {} page(s) lack /Tabs /S.", pages.len())
            },
        },
        A11yCheckItem {
            id: "alt_text",
            label: "Figure Alt Text",
            severity: if figure_missing_alt == 0 {
                A11ySeverity::Pass
            } else {
                A11ySeverity::Warning
            },
            detail: if figure_missing_alt == 0 {
                "No tagged figures missing /Alt text.".to_string()
            } else {
                format!("{figure_missing_alt} Figure tag(s) lack /Alt description.")
            },
        },
        A11yCheckItem {
            id: "extract_perm",
            label: "Screen Reader Access",
            severity: if a11y_extract_blocked {
                A11ySeverity::Error
            } else {
                A11ySeverity::Pass
            },
            detail: if a11y_extract_blocked {
                "Encryption permissions restrict assistive extraction.".to_string()
            } else {
                "Content extraction for assistive tech is allowed.".to_string()
            },
        },
    ];

    AccessibilityReport {
        document_title: info_title,
        language,
        is_tagged,
        tag_nodes,
        checks,
    }
}

/// Applies targeted accessibility metadata/tagging fixes in place (undoable via worker reload).
pub fn apply_accessibility_fixes(
    bytes: &[u8],
    title: Option<&str>,
    language: Option<&str>,
    mark_tagged: bool,
    set_tab_order: bool,
    figure_alt: Option<&str>,
) -> Result<Vec<u8>, CoreError> {
    let mut doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "accessibility".to_string(),
        reason: e.to_string(),
    })?;

    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        let info_id = doc
            .trailer
            .get(b"Info")
            .and_then(Object::as_reference)
            .ok();
        if let Some(iid) = info_id {
            if let Ok(d) = doc.get_dictionary_mut(iid) {
                d.set("Title", Object::String(t.as_bytes().to_vec(), StringFormat::Literal));
            }
        } else {
            let iid = doc.add_object(Object::Dictionary(dictionary! {
                "Title" => Object::String(t.as_bytes().to_vec(), StringFormat::Literal),
            }));
            doc.trailer.set("Info", iid);
        }
    }

    let root_id = doc
        .trailer
        .get(b"Root")
        .and_then(Object::as_reference)
        .map_err(|_| CoreError::DocumentSave {
            path: "accessibility".into(),
            reason: "Missing PDF Catalog reference.".to_string(),
        })?;

    if let Some(lang) = language.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(cat) = doc.get_dictionary_mut(root_id)
    {
        cat.set("Lang", Object::String(lang.as_bytes().to_vec(), StringFormat::Literal));
    }

    if mark_tagged {
        let has_struct = doc
            .get_dictionary(root_id)
            .ok()
            .is_some_and(|c| c.has(b"StructTreeRoot"));
        let struct_id = if has_struct {
            doc.get_dictionary(root_id)
                .ok()
                .and_then(|c| c.get(b"StructTreeRoot").and_then(Object::as_reference).ok())
        } else {
            let doc_node_id = doc.add_object(Object::Dictionary(dictionary! {
                "Type" => "StructElem",
                "S" => "Document",
            }));
            let sroot = doc.add_object(Object::Dictionary(dictionary! {
                "Type" => "StructTreeRoot",
                "K" => Object::Array(vec![Object::Reference(doc_node_id)]),
            }));
            if let Ok(cat) = doc.get_dictionary_mut(root_id) {
                cat.set("StructTreeRoot", Object::Reference(sroot));
            }
            Some(sroot)
        };
        if let Ok(cat) = doc.get_dictionary_mut(root_id) {
            cat.set("MarkInfo", Object::Dictionary(dictionary! { "Marked" => true }));
        }
        if let Some(alt) = figure_alt.map(str::trim).filter(|s| !s.is_empty())
            && let Some(sroot_id) = struct_id
        {
            let fig_id = doc.add_object(Object::Dictionary(dictionary! {
                "Type" => "StructElem",
                "S" => "Figure",
                "Alt" => Object::String(alt.as_bytes().to_vec(), StringFormat::Literal),
            }));
            if let Ok(sr) = doc.get_dictionary_mut(sroot_id) {
                let mut kids = sr
                    .get(b"K")
                    .ok()
                    .and_then(|o| o.as_array().ok())
                    .cloned()
                    .unwrap_or_default();
                kids.push(Object::Reference(fig_id));
                sr.set("K", Object::Array(kids));
            }
        }
    }

    if set_tab_order {
        let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
        for pid in pages {
            if let Ok(pd) = doc.get_dictionary_mut(pid) {
                pd.set("Tabs", Object::Name(b"S".to_vec()));
            }
        }
    }

    let _ = Dictionary::new();
    let mut out = Vec::with_capacity(bytes.len() + 256);
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "accessibility".into(),
        reason: e.to_string(),
    })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::generate_standard_sample_pdf;

    #[test]
    fn inspects_and_fixes_accessibility_metadata_and_tags() {
        let src = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let before = inspect_accessibility(&src);
        assert!(!before.is_tagged);

        let fixed = apply_accessibility_fixes(
            &src,
            Some("Accessible Report"),
            Some("en-US"),
            true,
            true,
            Some("Cover Banner"),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let after = inspect_accessibility(&fixed);
        assert!(after.is_tagged);
        assert_eq!(after.language.as_deref(), Some("en-US"));
        assert_eq!(after.document_title.as_deref(), Some("Accessible Report"));
        assert!(after.checks.iter().all(|c| c.severity == A11ySeverity::Pass));
        assert!(after.tag_nodes.iter().any(|n| n.tag == "Figure" && n.alt_text.as_deref() == Some("Cover Banner")));
    }
}
