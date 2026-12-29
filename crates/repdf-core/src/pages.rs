//! Lossless pure-Rust `lopdf` structural **Page Organizer** operations.
//!
//! Operating directly on the PDF page tree avoids PDFium's `FPDFPage_GenerateContent`
//! serializer entirely, preserving CMYK/Spot colors, fonts, XObjects, and marked
//! content streams byte-for-byte during reorder, rotate, delete, duplicate,
//! blank insert, `CropBox`, merge, and extract operations.

use crate::error::CoreError;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use std::collections::BTreeMap;

/// Margins inset from a page's `MediaBox` when adjusting `CropBox` (in PDF points).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CropMarginsPt {
    pub left: f32,
    pub bottom: f32,
    pub right: f32,
    pub top: f32,
}

/// High-level page organizer operation executed atomically on the worker.
#[derive(Debug, Clone)]
pub enum PageOperation {
    Reorder {
        new_order: Vec<usize>,
    },
    Rotate {
        page_indices: Vec<usize>,
        delta_degrees: i32,
    },
    Delete {
        page_indices: Vec<usize>,
    },
    Duplicate {
        page_indices: Vec<usize>,
        insert_after: Option<usize>,
    },
    InsertBlank {
        at_index: usize,
        width_pt: f32,
        height_pt: f32,
    },
    Crop {
        page_indices: Vec<usize>,
        margins: CropMarginsPt,
    },
    ResetCrop {
        page_indices: Vec<usize>,
    },
    MergeBytes {
        pdf_bytes: Vec<u8>,
        insert_at: usize,
    },
}

/// Parses human-friendly 1-based page ranges (e.g. `"1, 3-5, 8-end"`) into 0-based indices.
pub fn parse_page_ranges(input: &str, total_pages: usize) -> Result<Vec<usize>, CoreError> {
    if total_pages == 0 {
        return Err(CoreError::DocumentOpen {
            name: "page range".to_string(),
            reason: "Document has no pages".to_string(),
        });
    }
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(CoreError::DocumentOpen {
            name: "page range".to_string(),
            reason: "Page range cannot be empty".to_string(),
        });
    }

    let mut result = Vec::new();
    for token in trimmed.split([',', ';']) {
        let part = token.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((a_str, b_str)) = part.split_once('-') {
            let start = parse_one_based_bound(a_str.trim(), total_pages)?;
            let end = if b_str.trim().eq_ignore_ascii_case("end") {
                total_pages
            } else {
                parse_one_based_bound(b_str.trim(), total_pages)?
            };
            if start <= end {
                for p in start..=end {
                    result.push(p - 1);
                }
            } else {
                for p in (end..=start).rev() {
                    result.push(p - 1);
                }
            }
        } else {
            let p = parse_one_based_bound(part, total_pages)?;
            result.push(p - 1);
        }
    }

    if result.is_empty() {
        return Err(CoreError::DocumentOpen {
            name: "page range".to_string(),
            reason: format!("No valid page numbers found in `{input}`"),
        });
    }
    Ok(result)
}

fn parse_one_based_bound(s: &str, total_pages: usize) -> Result<usize, CoreError> {
    if s.eq_ignore_ascii_case("end") {
        return Ok(total_pages);
    }
    let n: usize = s.parse().map_err(|_| CoreError::DocumentOpen {
        name: "page range".to_string(),
        reason: format!("Invalid page number `{s}`"),
    })?;
    if n == 0 || n > total_pages {
        return Err(CoreError::DocumentOpen {
            name: "page range".to_string(),
            reason: format!("Page {n} is out of range (1..={total_pages})"),
        });
    }
    Ok(n)
}

/// Applies a [`PageOperation`] cleanly to raw PDF bytes and returns the updated PDF bytes.
pub fn apply_page_operation(bytes: &[u8], op: &PageOperation) -> Result<Vec<u8>, CoreError> {
    match op {
        PageOperation::Reorder { new_order } => reorder_pages(bytes, new_order),
        PageOperation::Rotate {
            page_indices,
            delta_degrees,
        } => rotate_pages(bytes, page_indices, *delta_degrees),
        PageOperation::Delete { page_indices } => delete_pages(bytes, page_indices),
        PageOperation::Duplicate {
            page_indices,
            insert_after,
        } => duplicate_pages(bytes, page_indices, *insert_after),
        PageOperation::InsertBlank {
            at_index,
            width_pt,
            height_pt,
        } => insert_blank_page(bytes, *at_index, *width_pt, *height_pt),
        PageOperation::Crop {
            page_indices,
            margins,
        } => set_page_crop_margins(bytes, page_indices, *margins),
        PageOperation::ResetCrop { page_indices } => reset_page_crop_box(bytes, page_indices),
        PageOperation::MergeBytes {
            pdf_bytes,
            insert_at,
        } => merge_pdfs(bytes, pdf_bytes, *insert_at),
    }
}

fn load_doc(bytes: &[u8]) -> Result<Document, CoreError> {
    Document::load_mem(bytes).map_err(|err| CoreError::DocumentOpen {
        name: "PDF".to_string(),
        reason: format!("lopdf parse failed: {err}"),
    })
}

fn save_doc(doc: &mut Document) -> Result<Vec<u8>, CoreError> {
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|err| CoreError::DocumentSave {
        path: "memory".into(),
        reason: format!("lopdf save failed: {err}"),
    })?;
    Ok(out)
}

fn ordered_page_ids(doc: &Document) -> Vec<ObjectId> {
    doc.get_pages().into_values().collect()
}

fn pages_root_id(doc: &Document) -> Result<ObjectId, CoreError> {
    let catalog_id = doc
        .trailer
        .get(b"Root")
        .and_then(Object::as_reference)
        .map_err(|e| CoreError::DocumentOpen {
            name: "Catalog".to_string(),
            reason: e.to_string(),
        })?;
    doc.get_dictionary(catalog_id)
        .and_then(|c| c.get(b"Pages").and_then(Object::as_reference))
        .map_err(|e| CoreError::DocumentOpen {
            name: "Pages root".to_string(),
            reason: e.to_string(),
        })
}

/// Copies inherited attributes (`MediaBox`, `CropBox`, `Resources`, `Rotate`) onto
/// individual leaf pages so flattening the page tree never loses inherited values.
fn materialize_inherited_page_attrs(doc: &mut Document, page_ids: &[ObjectId]) {
    let inheritable = [b"MediaBox".as_slice(), b"CropBox", b"Resources", b"Rotate"];
    for &page_id in page_ids {
        let mut collected: Vec<(Vec<u8>, Object)> = Vec::new();
        let mut cursor = Some(page_id);
        while let Some(node_id) = cursor {
            let Ok(dict) = doc.get_dictionary(node_id) else {
                break;
            };
            if node_id != page_id {
                for key in inheritable {
                    let already_has = doc
                        .get_dictionary(page_id)
                        .is_ok_and(|p| p.get(key).is_ok())
                        || collected.iter().any(|(k, _)| k.as_slice() == key);
                    if !already_has
                        && let Ok(val) = dict.get(key)
                    {
                        collected.push((key.to_vec(), val.clone()));
                    }
                }
            }
            cursor = dict.get(b"Parent").and_then(Object::as_reference).ok();
        }
        if let Ok(page_dict) = doc.get_dictionary_mut(page_id) {
            for (k, v) in collected {
                page_dict.set(k, v);
            }
        }
    }
}

/// Replaces `/Pages` with a clean flat `/Kids` list preserving page order.
fn set_flat_page_tree(doc: &mut Document, new_page_ids: &[ObjectId]) -> Result<(), CoreError> {
    let root_id = pages_root_id(doc)?;
    for &pid in new_page_ids {
        if let Ok(page_dict) = doc.get_dictionary_mut(pid) {
            page_dict.set("Parent", Object::Reference(root_id));
        }
    }
    let kids: Vec<Object> = new_page_ids.iter().copied().map(Object::Reference).collect();
    let root_dict = doc
        .get_dictionary_mut(root_id)
        .map_err(|e| CoreError::DocumentSave {
            path: "Pages".into(),
            reason: e.to_string(),
        })?;
    root_dict.set("Type", Object::Name(b"Pages".to_vec()));
    root_dict.set("Kids", Object::Array(kids));
    root_dict.set("Count", Object::Integer(new_page_ids.len() as i64));
    // Clear inherited boxes/rotate/resources from root only if already materialized onto leaves.
    Ok(())
}

/// Reorders document pages to match `new_order` (a permutation or subset of 0-based indices).
pub fn reorder_pages(bytes: &[u8], new_order: &[usize]) -> Result<Vec<u8>, CoreError> {
    let mut doc = load_doc(bytes)?;
    let pages = ordered_page_ids(&doc);
    if new_order.len() != pages.len() || new_order.is_empty() {
        return Err(CoreError::DocumentSave {
            path: "reorder".into(),
            reason: format!(
                "Expected {} page indices, got {}",
                pages.len(),
                new_order.len()
            ),
        });
    }
    materialize_inherited_page_attrs(&mut doc, &pages);
    let mut reordered = Vec::with_capacity(new_order.len());
    for &idx in new_order {
        let Some(&pid) = pages.get(idx) else {
            return Err(CoreError::DocumentSave {
                path: "reorder".into(),
                reason: format!("Page index {idx} out of range"),
            });
        };
        reordered.push(pid);
    }
    set_flat_page_tree(&mut doc, &reordered)?;
    save_doc(&mut doc)
}

/// Rotates the given 0-based `page_indices` by `delta_degrees` (normalized to multiples of 90°).
pub fn rotate_pages(
    bytes: &[u8],
    page_indices: &[usize],
    delta_degrees: i32,
) -> Result<Vec<u8>, CoreError> {
    let mut doc = load_doc(bytes)?;
    let pages = ordered_page_ids(&doc);
    materialize_inherited_page_attrs(&mut doc, &pages);
    for &idx in page_indices {
        let Some(&pid) = pages.get(idx) else {
            continue;
        };
        let current_rot = doc
            .get_dictionary(pid)
            .ok()
            .and_then(|d| d.get(b"Rotate").ok())
            .and_then(|o| o.as_i64().ok())
            .unwrap_or(0) as i32;
        let next_rot = (current_rot + delta_degrees).rem_euclid(360) / 90 * 90;
        if let Ok(dict) = doc.get_dictionary_mut(pid) {
            dict.set("Rotate", Object::Integer(next_rot as i64));
        }
    }
    save_doc(&mut doc)
}

/// Deletes the given 0-based `page_indices` (must keep at least 1 page).
pub fn delete_pages(bytes: &[u8], page_indices: &[usize]) -> Result<Vec<u8>, CoreError> {
    let mut doc = load_doc(bytes)?;
    let pages = ordered_page_ids(&doc);
    let remaining: Vec<ObjectId> = pages
        .iter()
        .enumerate()
        .filter(|(i, _)| !page_indices.contains(i))
        .map(|(_, &pid)| pid)
        .collect();
    if remaining.is_empty() {
        return Err(CoreError::DocumentSave {
            path: "delete".into(),
            reason: "Cannot delete the last remaining page of a PDF.".to_string(),
        });
    }
    materialize_inherited_page_attrs(&mut doc, &pages);
    set_flat_page_tree(&mut doc, &remaining)?;
    save_doc(&mut doc)
}

/// Duplicates the specified pages, inserting clones right after `insert_after` (or after the last selected).
pub fn duplicate_pages(
    bytes: &[u8],
    page_indices: &[usize],
    insert_after: Option<usize>,
) -> Result<Vec<u8>, CoreError> {
    let mut doc = load_doc(bytes)?;
    let mut pages = ordered_page_ids(&doc);
    materialize_inherited_page_attrs(&mut doc, &pages);

    let mut clones = Vec::new();
    for &idx in page_indices {
        if let Some(&pid) = pages.get(idx)
            && let Ok(dict) = doc.get_dictionary(pid).cloned()
        {
            clones.push(doc.add_object(Object::Dictionary(dict)));
        }
    }
    if clones.is_empty() {
        return Ok(bytes.to_vec());
    }
    let anchor = insert_after
        .or_else(|| page_indices.iter().copied().max())
        .unwrap_or(pages.len().saturating_sub(1));
    let insert_pos = (anchor + 1).min(pages.len());
    pages.splice(insert_pos..insert_pos, clones);
    set_flat_page_tree(&mut doc, &pages)?;
    save_doc(&mut doc)
}

/// Inserts a blank page of `(width_pt × height_pt)` at 0-based `at_index`.
pub fn insert_blank_page(
    bytes: &[u8],
    at_index: usize,
    width_pt: f32,
    height_pt: f32,
) -> Result<Vec<u8>, CoreError> {
    let mut doc = load_doc(bytes)?;
    let mut pages = ordered_page_ids(&doc);
    materialize_inherited_page_attrs(&mut doc, &pages);
    let root_id = pages_root_id(&doc)?;

    let content_id = doc.add_object(Stream::new(Dictionary::new(), Vec::new()));
    let blank_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => root_id,
        "MediaBox" => vec![0.into(), 0.into(), width_pt.max(18.0).into(), height_pt.max(18.0).into()],
        "Resources" => Dictionary::new(),
        "Contents" => content_id,
    });
    let pos = at_index.min(pages.len());
    pages.insert(pos, blank_id);
    set_flat_page_tree(&mut doc, &pages)?;
    save_doc(&mut doc)
}

fn read_rect_array(dict: &Dictionary, key: &[u8]) -> Option<[f32; 4]> {
    let arr = dict.get(key).ok()?.as_array().ok()?;
    if arr.len() < 4 {
        return None;
    }
    let f = |o: &Object| match o {
        Object::Real(v) => *v as f32,
        Object::Integer(v) => *v as f32,
        _ => 0.0,
    };
    Some([f(&arr[0]), f(&arr[1]), f(&arr[2]), f(&arr[3])])
}

/// Sets `/CropBox` on selected pages by insetting `margins` from `/MediaBox`.
pub fn set_page_crop_margins(
    bytes: &[u8],
    page_indices: &[usize],
    margins: CropMarginsPt,
) -> Result<Vec<u8>, CoreError> {
    let mut doc = load_doc(bytes)?;
    let pages = ordered_page_ids(&doc);
    materialize_inherited_page_attrs(&mut doc, &pages);

    for &idx in page_indices {
        let Some(&pid) = pages.get(idx) else {
            continue;
        };
        let Some(media) = doc
            .get_dictionary(pid)
            .ok()
            .and_then(|d| read_rect_array(d, b"MediaBox"))
        else {
            continue;
        };
        let (x0, y0, x1, y1) = (
            media[0].min(media[2]),
            media[1].min(media[3]),
            media[0].max(media[2]),
            media[1].max(media[3]),
        );
        let max_x = ((x1 - x0) * 0.45).max(0.0);
        let max_y = ((y1 - y0) * 0.45).max(0.0);
        let left = x0 + margins.left.clamp(0.0, max_x);
        let right = x1 - margins.right.clamp(0.0, max_x);
        let bottom = y0 + margins.bottom.clamp(0.0, max_y);
        let top = y1 - margins.top.clamp(0.0, max_y);

        if let Ok(dict) = doc.get_dictionary_mut(pid) {
            dict.set(
                "CropBox",
                Object::Array(vec![
                    Object::Real(left.into()),
                    Object::Real(bottom.into()),
                    Object::Real(right.max(left + 10.0).into()),
                    Object::Real(top.max(bottom + 10.0).into()),
                ]),
            );
        }
    }
    save_doc(&mut doc)
}

/// Removes explicit `/CropBox` so pages display their full `/MediaBox`.
pub fn reset_page_crop_box(bytes: &[u8], page_indices: &[usize]) -> Result<Vec<u8>, CoreError> {
    let mut doc = load_doc(bytes)?;
    let pages = ordered_page_ids(&doc);
    materialize_inherited_page_attrs(&mut doc, &pages);
    for &idx in page_indices {
        if let Some(&pid) = pages.get(idx)
            && let Ok(dict) = doc.get_dictionary_mut(pid)
        {
            dict.remove(b"CropBox");
        }
    }
    save_doc(&mut doc)
}

/// Merges all pages from `append_bytes` into `base_bytes` starting at `insert_at`.
pub fn merge_pdfs(
    base_bytes: &[u8],
    append_bytes: &[u8],
    insert_at: usize,
) -> Result<Vec<u8>, CoreError> {
    let mut base = load_doc(base_bytes)?;
    let mut other = load_doc(append_bytes)?;

    let mut base_pages = ordered_page_ids(&base);
    materialize_inherited_page_attrs(&mut base, &base_pages);

    let other_pages = ordered_page_ids(&other);
    materialize_inherited_page_attrs(&mut other, &other_pages);
    if other_pages.is_empty() {
        return Ok(base_bytes.to_vec());
    }

    // Renumber incoming objects cleanly above `base.max_id` so zero IDs collide.
    let offset = base.max_id;
    let mut id_map: BTreeMap<ObjectId, ObjectId> = BTreeMap::new();
    let other_ids: Vec<ObjectId> = other.objects.keys().copied().collect();
    for old_id in other_ids {
        id_map.insert(old_id, (old_id.0 + offset, old_id.1));
    }

    let mut remapped_other_pages = Vec::with_capacity(other_pages.len());
    for old_pid in other_pages {
        if let Some(&new_pid) = id_map.get(&old_pid) {
            remapped_other_pages.push(new_pid);
        }
    }

    for (old_id, mut obj) in other.objects {
        remap_references(&mut obj, &id_map);
        let new_id = id_map[&old_id];
        if new_id.0 > base.max_id {
            base.max_id = new_id.0;
        }
        base.objects.insert(new_id, obj);
    }

    let pos = insert_at.min(base_pages.len());
    base_pages.splice(pos..pos, remapped_other_pages);
    set_flat_page_tree(&mut base, &base_pages)?;
    save_doc(&mut base)
}

/// Extracts the specified 0-based `page_indices` (in the given order) into a new PDF.
pub fn extract_pages(bytes: &[u8], page_indices: &[usize]) -> Result<Vec<u8>, CoreError> {
    if page_indices.is_empty() {
        return Err(CoreError::DocumentSave {
            path: "extract".into(),
            reason: "Select at least one page to extract.".to_string(),
        });
    }
    let mut doc = load_doc(bytes)?;
    let pages = ordered_page_ids(&doc);
    materialize_inherited_page_attrs(&mut doc, &pages);

    let mut selected = Vec::with_capacity(page_indices.len());
    for &idx in page_indices {
        let Some(&pid) = pages.get(idx) else {
            return Err(CoreError::DocumentSave {
                path: "extract".into(),
                reason: format!("Page index {idx} out of range"),
            });
        };
        selected.push(pid);
    }
    set_flat_page_tree(&mut doc, &selected)?;
    doc.prune_objects();
    save_doc(&mut doc)
}

fn remap_references(obj: &mut Object, id_map: &BTreeMap<ObjectId, ObjectId>) {
    match obj {
        Object::Reference(id) => {
            if let Some(&new_id) = id_map.get(id) {
                *id = new_id;
            }
        }
        Object::Array(arr) => {
            for item in arr {
                remap_references(item, id_map);
            }
        }
        Object::Dictionary(dict) => {
            for (_, v) in dict.iter_mut() {
                remap_references(v, id_map);
            }
        }
        Object::Stream(stream) => {
            for (_, v) in stream.dict.iter_mut() {
                remap_references(v, id_map);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{SampleFixtureOptions, generate_sample_pdf, generate_standard_sample_pdf};

    #[test]
    fn page_range_parser_handles_singles_ranges_and_end() {
        assert_eq!(
            parse_page_ranges("1, 3-5, 8-end", 10).unwrap_or_default(),
            vec![0, 2, 3, 4, 7, 8, 9]
        );
        assert_eq!(parse_page_ranges("3-1", 5).unwrap_or_default(), vec![2, 1, 0]);
        assert!(parse_page_ranges("0", 5).is_err());
        assert!(parse_page_ranges("6", 5).is_err());
        assert!(parse_page_ranges("", 5).is_err());
    }

    #[test]
    fn reorder_rotate_duplicate_blank_crop_and_delete_round_trip() {
        let raw = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));

        // Reorder [2, 0, 1]
        let reordered = reorder_pages(&raw, &[2, 0, 1]).unwrap_or_else(|e| panic!("{e}"));
        let d = load_doc(&reordered).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(d.get_pages().len(), 3);

        // Rotate page 0 by 90 CW
        let rotated = rotate_pages(&reordered, &[0], 90).unwrap_or_else(|e| panic!("{e}"));
        let d = load_doc(&rotated).unwrap_or_else(|e| panic!("{e}"));
        let p0 = *d.get_pages().get(&1).unwrap_or(&(0, 0));
        let rot_val = d
            .get_dictionary(p0)
            .and_then(|dict| dict.get(b"Rotate"))
            .and_then(Object::as_i64)
            .unwrap_or(-1);
        assert_eq!(rot_val, 90);

        // Duplicate page 1 -> 4 pages
        let duped = duplicate_pages(&rotated, &[1], Some(1)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(load_doc(&duped).unwrap_or_else(|e| panic!("{e}")).get_pages().len(), 4);

        // Insert blank Letter page at index 2 -> 5 pages
        let blanked = insert_blank_page(&duped, 2, 612.0, 792.0).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            load_doc(&blanked).unwrap_or_else(|e| panic!("{e}")).get_pages().len(),
            5
        );

        // Set CropBox margins on page 0
        let cropped = set_page_crop_margins(
            &blanked,
            &[0],
            CropMarginsPt {
                left: 20.0,
                bottom: 20.0,
                right: 20.0,
                top: 20.0,
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let d = load_doc(&cropped).unwrap_or_else(|e| panic!("{e}"));
        let p0 = *d.get_pages().get(&1).unwrap_or(&(0, 0));
        assert!(d.get_dictionary(p0).and_then(|pd| pd.get(b"CropBox")).is_ok());

        // Delete pages [1, 4] -> 3 pages
        let deleted = delete_pages(&cropped, &[1, 4]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            load_doc(&deleted).unwrap_or_else(|e| panic!("{e}")).get_pages().len(),
            3
        );
        // Refuse deleting all remaining pages
        assert!(delete_pages(&deleted, &[0, 1, 2]).is_err());
    }

    #[test]
    fn merge_and_extract_round_trip_cleanly() {
        let doc_a = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}")); // 3 pages
        let doc_b = generate_sample_pdf(&SampleFixtureOptions {
            page_count: 2,
            title: "Second PDF".to_string(),
            ..SampleFixtureOptions::default()
        })
        .unwrap_or_else(|e| panic!("{e}"));

        let merged = merge_pdfs(&doc_a, &doc_b, 3).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            load_doc(&merged).unwrap_or_else(|e| panic!("{e}")).get_pages().len(),
            5
        );

        let extracted = extract_pages(&merged, &[0, 4]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            load_doc(&extracted).unwrap_or_else(|e| panic!("{e}")).get_pages().len(),
            2
        );
    }
}
