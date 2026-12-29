//! Embedded PDF file attachments (`/Catalog /Names /EmbeddedFiles`) management.

use crate::error::CoreError;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat, dictionary};

/// Summary entry for one embedded file inside a PDF.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentInfo {
    pub name: String,
    pub description: Option<String>,
    pub size_bytes: usize,
}

fn decode_pdf_str(obj: &Object) -> String {
    let Ok(bytes) = obj.as_str() else {
        return String::new();
    };
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn collect_name_tree_entries(
    doc: &Document,
    node_obj: &Object,
    out: &mut Vec<(String, ObjectId)>,
    depth: usize,
) {
    if depth > 16 {
        return;
    }
    let dict = match node_obj {
        Object::Dictionary(d) => Some(d),
        Object::Reference(id) => doc.get_dictionary(*id).ok(),
        _ => None,
    };
    let Some(d) = dict else {
        return;
    };
    if let Ok(Object::Array(names)) = d.get(b"Names") {
        let mut i = 0;
        while i + 1 < names.len() {
            let label = decode_pdf_str(&names[i]);
            if let Ok(fs_id) = names[i + 1].as_reference() {
                out.push((label, fs_id));
            }
            i += 2;
        }
    }
    if let Ok(Object::Array(kids)) = d.get(b"Kids") {
        for kid in kids {
            collect_name_tree_entries(doc, kid, out, depth + 1);
        }
    }
}

fn list_raw_attachments(doc: &Document) -> Vec<(String, ObjectId)> {
    let Ok(catalog) = doc.catalog() else {
        return Vec::new();
    };
    let names_dict = match catalog.get(b"Names") {
        Ok(Object::Dictionary(d)) => Some(d),
        Ok(Object::Reference(id)) => doc.get_dictionary(*id).ok(),
        _ => None,
    };
    let Some(nd) = names_dict else {
        return Vec::new();
    };
    let Ok(ef_obj) = nd.get(b"EmbeddedFiles") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    collect_name_tree_entries(doc, ef_obj, &mut out, 0);
    out
}

fn stream_for_filespec<'a>(doc: &'a Document, fs_id: ObjectId) -> Option<&'a Stream> {
    let fs = doc.get_dictionary(fs_id).ok()?;
    let ef = match fs.get(b"EF").ok()? {
        Object::Dictionary(d) => d,
        Object::Reference(rid) => doc.get_dictionary(*rid).ok()?,
        _ => return None,
    };
    let stream_obj = ef.get(b"UF").or_else(|_| ef.get(b"F")).ok()?;
    let sid = stream_obj.as_reference().ok()?;
    doc.get_object(sid).ok().and_then(|o| match o {
        Object::Stream(s) => Some(s),
        _ => None,
    })
}

/// Lists all files embedded in `/Catalog /Names /EmbeddedFiles`.
pub fn list_attachments(bytes: &[u8]) -> Vec<AttachmentInfo> {
    let Ok(doc) = Document::load_mem(bytes) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, fs_id) in list_raw_attachments(&doc) {
        let Ok(fs) = doc.get_dictionary(fs_id) else {
            continue;
        };
        let name = fs
            .get(b"UF")
            .or_else(|_| fs.get(b"F"))
            .ok()
            .map(decode_pdf_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(key);
        let description = fs
            .get(b"Desc")
            .ok()
            .map(decode_pdf_str)
            .filter(|s| !s.is_empty());
        let size_bytes = stream_for_filespec(&doc, fs_id)
            .and_then(|s| s.decompressed_content().ok().map(|b| b.len()))
            .unwrap_or(0);
        out.push(AttachmentInfo {
            name,
            description,
            size_bytes,
        });
    }
    out
}

/// Extracts raw decompressed bytes for the embedded file named `target_name`.
pub fn extract_attachment(bytes: &[u8], target_name: &str) -> Result<Vec<u8>, CoreError> {
    let doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "attachments".to_string(),
        reason: e.to_string(),
    })?;
    for (key, fs_id) in list_raw_attachments(&doc) {
        let fs_name = doc
            .get_dictionary(fs_id)
            .ok()
            .and_then(|fs| fs.get(b"UF").or_else(|_| fs.get(b"F")).ok())
            .map(decode_pdf_str)
            .unwrap_or_else(|| key.clone());
        if fs_name == target_name || key == target_name {
            let stream = stream_for_filespec(&doc, fs_id).ok_or_else(|| CoreError::DocumentSave {
                path: target_name.into(),
                reason: "Embedded file stream missing.".to_string(),
            })?;
            return stream
                .decompressed_content()
                .map_err(|e| CoreError::DocumentSave {
                    path: target_name.into(),
                    reason: format!("Failed to decompress attachment: {e}"),
                });
        }
    }
    Err(CoreError::DocumentSave {
        path: target_name.into(),
        reason: format!("Attachment `{target_name}` not found."),
    })
}

/// Embeds a new file into `/Catalog /Names /EmbeddedFiles` with Flate compression.
pub fn add_attachment(
    bytes: &[u8],
    name: &str,
    data: &[u8],
    description: Option<&str>,
) -> Result<Vec<u8>, CoreError> {
    let mut doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "attachments".to_string(),
        reason: e.to_string(),
    })?;
    let mut ef_stream = Stream::new(
        dictionary! {
            "Type" => "EmbeddedFile",
            "Params" => dictionary! { "Size" => data.len() as i64 },
        },
        data.to_vec(),
    );
    let _ = ef_stream.compress();
    let ef_id = doc.add_object(Object::Stream(ef_stream));

    let mut fs_dict = dictionary! {
        "Type" => "Filespec",
        "F" => Object::String(name.as_bytes().to_vec(), StringFormat::Literal),
        "UF" => Object::String(name.as_bytes().to_vec(), StringFormat::Literal),
        "EF" => dictionary! {
            "F" => Object::Reference(ef_id),
            "UF" => Object::Reference(ef_id),
        },
    };
    if let Some(desc) = description.filter(|s| !s.trim().is_empty()) {
        fs_dict.set(
            "Desc",
            Object::String(desc.as_bytes().to_vec(), StringFormat::Literal),
        );
    }
    let fs_id = doc.add_object(Object::Dictionary(fs_dict));

    let mut existing = list_raw_attachments(&doc);
    existing.retain(|(k, _)| k != name);
    existing.push((name.to_string(), fs_id));
    existing.sort_by(|a, b| a.0.cmp(&b.0));

    let mut names_arr = Vec::with_capacity(existing.len() * 2);
    for (k, id) in existing {
        names_arr.push(Object::String(k.into_bytes(), StringFormat::Literal));
        names_arr.push(Object::Reference(id));
    }
    let ef_tree_id = doc.add_object(Object::Dictionary(dictionary! {
        "Names" => Object::Array(names_arr),
    }));

    let root_id = doc
        .trailer
        .get(b"Root")
        .and_then(|o| o.as_reference())
        .map_err(|e| CoreError::DocumentSave {
            path: "attachments".into(),
            reason: e.to_string(),
        })?;
    let mut names_dict = doc
        .get_dictionary(root_id)
        .ok()
        .and_then(|cat| cat.get(b"Names").ok())
        .and_then(|o| match o {
            Object::Dictionary(d) => Some(d.clone()),
            Object::Reference(rid) => doc.get_dictionary(*rid).cloned().ok(),
            _ => None,
        })
        .unwrap_or_else(Dictionary::new);
    names_dict.set("EmbeddedFiles", Object::Reference(ef_tree_id));
    if let Ok(cat) = doc.get_dictionary_mut(root_id) {
        cat.set("Names", Object::Dictionary(names_dict));
    }

    let mut out = Vec::with_capacity(bytes.len() + data.len() + 256);
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "attachments".into(),
        reason: e.to_string(),
    })?;
    Ok(out)
}

/// Removes an embedded file by name from `/Catalog /Names /EmbeddedFiles`.
pub fn delete_attachment(bytes: &[u8], target_name: &str) -> Result<Vec<u8>, CoreError> {
    let mut doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "attachments".to_string(),
        reason: e.to_string(),
    })?;
    let mut existing = list_raw_attachments(&doc);
    let before_len = existing.len();
    existing.retain(|(key, fs_id)| {
        let fs_name = doc
            .get_dictionary(*fs_id)
            .ok()
            .and_then(|fs| fs.get(b"UF").or_else(|_| fs.get(b"F")).ok())
            .map(decode_pdf_str)
            .unwrap_or_else(|| key.clone());
        fs_name != target_name && key != target_name
    });
    if existing.len() == before_len {
        return Err(CoreError::DocumentSave {
            path: target_name.into(),
            reason: format!("Attachment `{target_name}` not found."),
        });
    }

    let mut names_arr = Vec::with_capacity(existing.len() * 2);
    for (k, id) in existing {
        names_arr.push(Object::String(k.into_bytes(), StringFormat::Literal));
        names_arr.push(Object::Reference(id));
    }
    let root_id = doc
        .trailer
        .get(b"Root")
        .and_then(|o| o.as_reference())
        .map_err(|e| CoreError::DocumentSave {
            path: "attachments".into(),
            reason: e.to_string(),
        })?;
    let mut names_dict = doc
        .get_dictionary(root_id)
        .ok()
        .and_then(|cat| cat.get(b"Names").ok())
        .and_then(|o| match o {
            Object::Dictionary(d) => Some(d.clone()),
            Object::Reference(rid) => doc.get_dictionary(*rid).cloned().ok(),
            _ => None,
        })
        .unwrap_or_else(Dictionary::new);
    if names_arr.is_empty() {
        names_dict.remove(b"EmbeddedFiles");
    } else {
        let ef_tree_id = doc.add_object(Object::Dictionary(dictionary! {
            "Names" => Object::Array(names_arr),
        }));
        names_dict.set("EmbeddedFiles", Object::Reference(ef_tree_id));
    }
    if let Ok(cat) = doc.get_dictionary_mut(root_id) {
        cat.set("Names", Object::Dictionary(names_dict));
    }

    let mut out = Vec::with_capacity(bytes.len());
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "attachments".into(),
        reason: e.to_string(),
    })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::generate_standard_sample_pdf;

    #[test]
    fn embeds_lists_extracts_and_deletes_attachment() {
        let src = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        assert!(list_attachments(&src).is_empty());

        let with_att = add_attachment(&src, "notes.txt", b"hello attachment", Some("Demo notes"))
            .unwrap_or_else(|e| panic!("{e}"));
        let list = list_attachments(&with_att);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "notes.txt");
        assert_eq!(list[0].description.as_deref(), Some("Demo notes"));
        assert_eq!(list[0].size_bytes, 16);

        let extracted = extract_attachment(&with_att, "notes.txt").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(extracted, b"hello attachment");

        let removed = delete_attachment(&with_att, "notes.txt").unwrap_or_else(|e| panic!("{e}"));
        assert!(list_attachments(&removed).is_empty());
    }
}
