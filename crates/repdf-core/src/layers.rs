//! Optional Content Groups (OCG / Layers) inspection and live visibility toggling.

use crate::error::CoreError;
use lopdf::{Dictionary, Document, Object, ObjectId};
use std::collections::HashSet;

/// One PDF Optional Content Group (`/OCG` layer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerInfo {
    pub id_num: u32,
    pub gen_num: u16,
    pub name: String,
    pub visible: bool,
    pub locked: bool,
}

fn decode_name(obj: &Object) -> String {
    let Ok(bytes) = obj.as_str() else {
        return "Layer".to_string();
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

fn collect_refs(doc: &Document, dict: &Dictionary, key: &[u8]) -> HashSet<ObjectId> {
    let mut set = HashSet::new();
    let Ok(obj) = dict.get(key) else {
        return set;
    };
    let arr = match obj {
        Object::Array(a) => Some(a),
        Object::Reference(rid) => doc.get_object(*rid).ok().and_then(|o| o.as_array().ok()),
        _ => None,
    };
    if let Some(items) = arr {
        for item in items {
            if let Ok(id) = item.as_reference() {
                set.insert(id);
            }
        }
    }
    set
}

/// Lists all Optional Content Groups (`/OCProperties /OCGs`) and their default visibility.
pub fn inspect_layers(bytes: &[u8]) -> Vec<LayerInfo> {
    let Ok(doc) = Document::load_mem(bytes) else {
        return Vec::new();
    };
    let Ok(catalog) = doc.catalog() else {
        return Vec::new();
    };
    let Some(oc_props) = catalog.get(b"OCProperties").ok().and_then(|o| resolve_dict(&doc, o)) else {
        return Vec::new();
    };
    let ocgs_arr = match oc_props.get(b"OCGs") {
        Ok(Object::Array(a)) => a.clone(),
        Ok(Object::Reference(rid)) => doc
            .get_object(*rid)
            .ok()
            .and_then(|o| o.as_array().ok())
            .cloned()
            .unwrap_or_default(),
        _ => return Vec::new(),
    };
    let d_dict = oc_props.get(b"D").ok().and_then(|o| resolve_dict(&doc, o));
    let base_off = d_dict
        .and_then(|d| d.get(b"BaseState").ok())
        .and_then(|o| o.as_name().ok())
        .is_some_and(|n| n == b"OFF");
    let on_set = d_dict
        .map(|d| collect_refs(&doc, d, b"ON"))
        .unwrap_or_default();
    let off_set = d_dict
        .map(|d| collect_refs(&doc, d, b"OFF"))
        .unwrap_or_default();
    let locked_set = d_dict
        .map(|d| collect_refs(&doc, d, b"Locked"))
        .unwrap_or_default();

    let mut out = Vec::new();
    for item in ocgs_arr {
        let Ok(id) = item.as_reference() else {
            continue;
        };
        let Ok(dict) = doc.get_dictionary(id) else {
            continue;
        };
        let name = dict.get(b"Name").ok().map(decode_name).unwrap_or_else(|| "Layer".to_string());
        let visible = if on_set.contains(&id) {
            true
        } else if off_set.contains(&id) {
            false
        } else {
            !base_off
        };
        out.push(LayerInfo {
            id_num: id.0,
            gen_num: id.1,
            name,
            visible,
            locked: locked_set.contains(&id),
        });
    }
    out
}

/// Toggles an Optional Content Group's visibility in `/Catalog /OCProperties /D` (`/ON`/`/OFF`).
pub fn set_layer_visibility(
    bytes: &[u8],
    layer_id: (u32, u16),
    visible: bool,
) -> Result<Vec<u8>, CoreError> {
    let mut doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "layers".to_string(),
        reason: e.to_string(),
    })?;
    let cat_id = doc.catalog().map_err(|e| CoreError::DocumentSave {
        path: "layers".into(),
        reason: e.to_string(),
    })?;
    let _ = cat_id;
    let oc_props_id_or_inline = doc
        .trailer
        .get(b"Root")
        .ok()
        .and_then(|o| o.as_reference().ok())
        .and_then(|root| doc.get_dictionary(root).ok())
        .and_then(|cat| cat.get(b"OCProperties").ok().cloned());
    let Some(oc_obj) = oc_props_id_or_inline else {
        return Err(CoreError::DocumentSave {
            path: "layers".into(),
            reason: "Document has no Optional Content layers.".to_string(),
        });
    };

    let target_ref: ObjectId = layer_id;
    let mut oc_dict = match oc_obj {
        Object::Dictionary(ref d) => d.clone(),
        Object::Reference(rid) => doc.get_dictionary(rid).cloned().unwrap_or_default(),
        _ => Dictionary::new(),
    };
    let mut d_dict = match oc_dict.get(b"D") {
        Ok(Object::Dictionary(d)) => d.clone(),
        Ok(Object::Reference(rid)) => doc.get_dictionary(*rid).cloned().unwrap_or_default(),
        _ => Dictionary::new(),
    };

    let mut on_set = collect_refs(&doc, &d_dict, b"ON");
    let mut off_set = collect_refs(&doc, &d_dict, b"OFF");
    if visible {
        on_set.insert(target_ref);
        off_set.remove(&target_ref);
    } else {
        off_set.insert(target_ref);
        on_set.remove(&target_ref);
    }

    let mut on_vec: Vec<ObjectId> = on_set.into_iter().collect();
    on_vec.sort();
    let mut off_vec: Vec<ObjectId> = off_set.into_iter().collect();
    off_vec.sort();
    d_dict.set(
        "ON",
        Object::Array(on_vec.into_iter().map(Object::Reference).collect()),
    );
    d_dict.set(
        "OFF",
        Object::Array(off_vec.into_iter().map(Object::Reference).collect()),
    );
    oc_dict.set("D", Object::Dictionary(d_dict));

    match oc_obj {
        Object::Reference(rid) => {
            doc.objects.insert(rid, Object::Dictionary(oc_dict));
        }
        _ => {
            if let Ok(root_id) = doc.trailer.get(b"Root").and_then(|o| o.as_reference())
                && let Ok(cat) = doc.get_dictionary_mut(root_id)
            {
                cat.set("OCProperties", Object::Dictionary(oc_dict));
            }
        }
    }

    let mut out = Vec::with_capacity(bytes.len());
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "layers".into(),
        reason: e.to_string(),
    })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{Stream, StringFormat, dictionary};

    #[test]
    fn inspects_and_toggles_ocg_layer_visibility() {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let ocg_id = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "OCG",
            "Name" => Object::String(b"Watermark".to_vec(), StringFormat::Literal),
        }));
        let c = doc.add_object(Stream::new(dictionary! {}, b"".to_vec()));
        let page_id = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Contents" => c,
        }));
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1i64,
            }),
        );
        let oc_props = dictionary! {
            "OCGs" => vec![Object::Reference(ocg_id)],
            "D" => dictionary! { "ON" => vec![Object::Reference(ocg_id)] },
        };
        let cat_id = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "OCProperties" => oc_props,
        }));
        doc.trailer.set("Root", cat_id);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap_or_else(|e| panic!("{e}"));

        let layers = inspect_layers(&bytes);
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0].name, "Watermark");
        assert!(layers[0].visible);

        let toggled = set_layer_visibility(&bytes, (ocg_id.0, ocg_id.1), false)
            .unwrap_or_else(|e| panic!("{e}"));
        let after = inspect_layers(&toggled);
        assert!(!after[0].visible);
    }
}
