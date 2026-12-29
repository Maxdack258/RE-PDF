//! Digital signature (`/FT /Sig`) field inspection and ByteRange integrity checks.

use lopdf::{Dictionary, Document, Object};

/// Summary of one cryptographic digital signature field embedded in a PDF.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigitalSignatureInfo {
    pub field_name: String,
    pub signer: Option<String>,
    pub reason: Option<String>,
    pub location: Option<String>,
    pub signing_time: Option<String>,
    pub sub_filter: Option<String>,
    pub byte_range: Option<[i64; 4]>,
    pub byte_range_valid: bool,
    pub covers_whole_file: bool,
    pub has_contents_blob: bool,
}

fn decode_str(obj: &Object) -> String {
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

fn resolve_dict<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Dictionary> {
    match obj {
        Object::Dictionary(d) => Some(d),
        Object::Reference(id) => doc.get_dictionary(*id).ok(),
        _ => None,
    }
}

fn walk_sig_fields(
    doc: &Document,
    field_obj: &Object,
    file_len: i64,
    out: &mut Vec<DigitalSignatureInfo>,
    depth: usize,
) {
    if depth > 12 {
        return;
    }
    let Some(fd) = resolve_dict(doc, field_obj) else {
        return;
    };
    if fd.get(b"FT").and_then(|o| o.as_name()).ok() == Some(b"Sig") {
        let field_name = fd
            .get(b"T")
            .ok()
            .map(decode_str)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Signature".to_string());
        if let Some(v) = fd.get(b"V").ok().and_then(|o| resolve_dict(doc, o)) {
            let signer = v.get(b"Name").ok().map(decode_str).filter(|s| !s.is_empty());
            let reason = v.get(b"Reason").ok().map(decode_str).filter(|s| !s.is_empty());
            let location = v.get(b"Location").ok().map(decode_str).filter(|s| !s.is_empty());
            let signing_time = v.get(b"M").ok().map(decode_str).filter(|s| !s.is_empty());
            let sub_filter = v
                .get(b"SubFilter")
                .and_then(|o| o.as_name())
                .ok()
                .map(|n| String::from_utf8_lossy(n).into_owned());
            let byte_range = v.get(b"ByteRange").ok().and_then(|o| o.as_array().ok()).and_then(|a| {
                if a.len() == 4 {
                    Some([
                        a[0].as_i64().ok()?,
                        a[1].as_i64().ok()?,
                        a[2].as_i64().ok()?,
                        a[3].as_i64().ok()?,
                    ])
                } else {
                    None
                }
            });
            let (byte_range_valid, covers_whole_file) = if let Some([a, b, c, d]) = byte_range {
                let valid = a == 0 && b >= 0 && c > b && d >= 0 && (c + d) <= file_len;
                let whole = valid && (c + d) == file_len;
                (valid, whole)
            } else {
                (false, false)
            };
            let has_contents_blob = v
                .get(b"Contents")
                .ok()
                .and_then(|o| o.as_str().ok())
                .is_some_and(|s| s.iter().any(|&b| b != 0));
            out.push(DigitalSignatureInfo {
                field_name,
                signer,
                reason,
                location,
                signing_time,
                sub_filter,
                byte_range,
                byte_range_valid,
                covers_whole_file,
                has_contents_blob,
            });
        }
    }
    if let Ok(Object::Array(kids)) = fd.get(b"Kids") {
        for kid in kids {
            walk_sig_fields(doc, kid, file_len, out, depth + 1);
        }
    }
}

/// Inspects all signed `/FT /Sig` fields in a PDF and verifies their `/ByteRange` bounds.
pub fn inspect_digital_signatures(bytes: &[u8]) -> Vec<DigitalSignatureInfo> {
    let Ok(doc) = Document::load_mem(bytes) else {
        return Vec::new();
    };
    let Ok(catalog) = doc.catalog() else {
        return Vec::new();
    };
    let Some(acro) = catalog.get(b"AcroForm").ok().and_then(|o| resolve_dict(&doc, o)) else {
        return Vec::new();
    };
    let Ok(Object::Array(fields)) = acro.get(b"Fields") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for field in fields {
        walk_sig_fields(&doc, field, bytes.len() as i64, &mut out, 0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{Stream, StringFormat, dictionary};

    #[test]
    fn inspects_signed_field_metadata_and_byterange() {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let c = doc.add_object(Stream::new(dictionary! {}, b"".to_vec()));
        let page_id = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Contents" => c,
        }));
        doc.objects.insert(pages_id, Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1i64,
        }));
        let sig_val = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Sig",
            "Filter" => "Adobe.PPKLite",
            "SubFilter" => "adbe.pkcs7.detached",
            "Name" => Object::String(b"Jane Doe".to_vec(), StringFormat::Literal),
            "Reason" => Object::String(b"Approved".to_vec(), StringFormat::Literal),
            "ByteRange" => vec![0.into(), 100.into(), 120.into(), 80.into()],
            "Contents" => Object::String(vec![0x30, 0x82, 0x01, 0x00], StringFormat::Hexadecimal),
        }));
        let sig_field = doc.add_object(Object::Dictionary(dictionary! {
            "FT" => "Sig",
            "T" => Object::String(b"Sig1".to_vec(), StringFormat::Literal),
            "V" => sig_val,
        }));
        let cat_id = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "AcroForm" => dictionary! { "Fields" => vec![Object::Reference(sig_field)] },
        }));
        doc.trailer.set("Root", cat_id);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap_or_else(|e| panic!("{e}"));

        let sigs = inspect_digital_signatures(&bytes);
        assert_eq!(sigs.len(), 1);
        assert_eq!(sigs[0].field_name, "Sig1");
        assert_eq!(sigs[0].signer.as_deref(), Some("Jane Doe"));
        assert_eq!(sigs[0].reason.as_deref(), Some("Approved"));
        assert!(sigs[0].byte_range_valid);
        assert!(sigs[0].has_contents_blob);
    }
}
