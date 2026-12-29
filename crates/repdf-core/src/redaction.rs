//! **True Stream-Level Security Redaction** backed by `lopdf`.
//!
//! Unlike overlay-only "black box" tools, [`apply_redactions`] parses each
//! target page's PDF content stream(s), permanently removes intersecting text
//! glyphs, vector paths, and annotation entries, blacks out intersecting pixels
//! inside raster image XObjects, burns the visible redaction fill rectangle,
//! and prunes orphaned sensitive objects from the file.

use crate::coords::{AffineMatrix, PdfRectPt, Point2D};
use crate::error::CoreError;
use crate::forms::{append_content_stream, ensure_page_font_resource};
use image::{DynamicImage, Rgba};
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use std::collections::HashMap;

/// Pending redaction mark requested by the user.
#[derive(Debug, Clone, PartialEq)]
pub struct RedactionMark {
    pub page_index: usize,
    pub rect_pt: PdfRectPt,
    /// Permanent fill color burned after purging underlying content (default black).
    pub fill_rgb: [u8; 3],
    /// Optional overlay stamp label (e.g. `"REDACTED"`).
    pub label: Option<String>,
}

impl RedactionMark {
    pub fn black(page_index: usize, rect_pt: PdfRectPt) -> Self {
        Self {
            page_index,
            rect_pt: rect_pt.normalized(),
            fill_rgb: [0, 0, 0],
            label: None,
        }
    }
}

/// Summary of purged content reported back to the user.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RedactionSummary {
    pub marks_applied: usize,
    pub text_ops_purged: usize,
    pub paths_purged: usize,
    pub images_scrubbed: usize,
    pub annots_removed: usize,
}

#[derive(Clone, Copy)]
struct GraphicsState {
    ctm: AffineMatrix,
    font_size: f32,
    char_space: f32,
    word_space: f32,
}

impl Default for GraphicsState {
    fn default() -> Self {
        Self {
            ctm: AffineMatrix::IDENTITY,
            font_size: 12.0,
            char_space: 0.0,
            word_space: 0.0,
        }
    }
}

/// Applies all [`RedactionMark`]s permanently to raw PDF bytes.
pub fn apply_redactions(
    bytes: &[u8],
    marks: &[RedactionMark],
) -> Result<(Vec<u8>, RedactionSummary), CoreError> {
    if marks.is_empty() {
        return Ok((bytes.to_vec(), RedactionSummary::default()));
    }

    let mut doc = Document::load_mem(bytes).map_err(|err| CoreError::DocumentOpen {
        name: "redaction".to_string(),
        reason: err.to_string(),
    })?;

    let mut by_page: HashMap<usize, Vec<&RedactionMark>> = HashMap::new();
    for m in marks {
        by_page.entry(m.page_index).or_default().push(m);
    }

    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let mut summary = RedactionSummary {
        marks_applied: marks.len(),
        ..RedactionSummary::default()
    };

    let label_font_id = if marks
        .iter()
        .any(|m| m.label.as_deref().is_some_and(|s| !s.trim().is_empty()))
    {
        Some(doc.add_object(Object::Dictionary(lopdf::dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica-Bold",
        })))
    } else {
        None
    };

    for (page_index, page_marks) in by_page {
        let Some(&page_id) = pages.get(page_index) else {
            continue;
        };
        let mark_rects: Vec<PdfRectPt> = page_marks.iter().map(|m| m.rect_pt.normalized()).collect();

        // Collect XObject image map for this page before rewriting content stream.
        let xobject_refs = read_page_xobjects(&doc, page_id);

        // Decode combined page content stream and rewrite every operator safely.
        let raw_content = doc.get_page_content(page_id);
        let decoded = Content::decode(&raw_content).map_err(|err| CoreError::DocumentSave {
            path: "redaction".into(),
            reason: format!("Failed to decode page {} stream: {err}", page_index + 1),
        })?;

        let mut out_ops: Vec<Operation> = Vec::with_capacity(decoded.operations.len());
        let mut gs_stack: Vec<GraphicsState> = Vec::new();
        let mut gs = GraphicsState::default();
        let mut tm = AffineMatrix::IDENTITY;
        let mut tlm = AffineMatrix::IDENTITY;
        let mut leading = 14.0_f32;
        let mut pending_path: Vec<Operation> = Vec::new();
        let mut path_bbox: Option<PdfRectPt> = None;
        let mut images_to_scrub: Vec<(Vec<u8>, PdfRectPt, PdfRectPt, [u8; 3])> = Vec::new();

        for op in decoded.operations {
            let name = op.operator.as_str();
            match name {
                "q" => {
                    flush_pending_path(&mut out_ops, &mut pending_path, &mut path_bbox, &mark_rects, &mut summary);
                    gs_stack.push(gs);
                    out_ops.push(op);
                }
                "Q" => {
                    flush_pending_path(&mut out_ops, &mut pending_path, &mut path_bbox, &mark_rects, &mut summary);
                    if let Some(prev) = gs_stack.pop() {
                        gs = prev;
                    }
                    out_ops.push(op);
                }
                "cm" if op.operands.len() >= 6 => {
                    let m = AffineMatrix::new(
                        num(&op.operands[0]),
                        num(&op.operands[1]),
                        num(&op.operands[2]),
                        num(&op.operands[3]),
                        num(&op.operands[4]),
                        num(&op.operands[5]),
                    );
                    gs.ctm = m.then(gs.ctm);
                    out_ops.push(op);
                }
                "BT" => {
                    tm = AffineMatrix::IDENTITY;
                    tlm = AffineMatrix::IDENTITY;
                    out_ops.push(op);
                }
                "Tf" if op.operands.len() >= 2 => {
                    gs.font_size = num(&op.operands[1]).abs().max(1.0);
                    out_ops.push(op);
                }
                "Tc" if !op.operands.is_empty() => {
                    gs.char_space = num(&op.operands[0]);
                    out_ops.push(op);
                }
                "Tw" if !op.operands.is_empty() => {
                    gs.word_space = num(&op.operands[0]);
                    out_ops.push(op);
                }
                "TL" if !op.operands.is_empty() => {
                    leading = num(&op.operands[0]);
                    out_ops.push(op);
                }
                "Tm" if op.operands.len() >= 6 => {
                    tm = AffineMatrix::new(
                        num(&op.operands[0]),
                        num(&op.operands[1]),
                        num(&op.operands[2]),
                        num(&op.operands[3]),
                        num(&op.operands[4]),
                        num(&op.operands[5]),
                    );
                    tlm = tm;
                    out_ops.push(op);
                }
                "Td" if op.operands.len() >= 2 => {
                    let tx = num(&op.operands[0]);
                    let ty = num(&op.operands[1]);
                    tlm = AffineMatrix::new(1.0, 0.0, 0.0, 1.0, tx, ty).then(tlm);
                    tm = tlm;
                    out_ops.push(op);
                }
                "TD" if op.operands.len() >= 2 => {
                    let tx = num(&op.operands[0]);
                    let ty = num(&op.operands[1]);
                    leading = -ty;
                    tlm = AffineMatrix::new(1.0, 0.0, 0.0, 1.0, tx, ty).then(tlm);
                    tm = tlm;
                    out_ops.push(op);
                }
                "T*" => {
                    tlm = AffineMatrix::new(1.0, 0.0, 0.0, 1.0, 0.0, -leading).then(tlm);
                    tm = tlm;
                    out_ops.push(op);
                }
                "Tj" | "'" | "\"" => {
                    if name == "'" {
                        tlm = AffineMatrix::new(1.0, 0.0, 0.0, 1.0, 0.0, -leading).then(tlm);
                        tm = tlm;
                    } else if name == "\"" && op.operands.len() >= 3 {
                        gs.word_space = num(&op.operands[0]);
                        gs.char_space = num(&op.operands[1]);
                        tlm = AffineMatrix::new(1.0, 0.0, 0.0, 1.0, 0.0, -leading).then(tlm);
                        tm = tlm;
                    }
                    let text_op_idx = if name == "\"" { 2 } else { 0 };
                    let Some(Object::String(raw_bytes, fmt)) = op.operands.get(text_op_idx) else {
                        out_ops.push(op);
                        continue;
                    };
                    let combined_m = tm.then(gs.ctm);
                    let (kept_bytes, adv_x, purged_any) =
                        filter_text_bytes(raw_bytes, combined_m, gs.font_size, gs.char_space, gs.word_space, &mark_rects);
                    if purged_any {
                        summary.text_ops_purged += 1;
                        if kept_bytes.is_empty() {
                            // Keep text matrix moving accurately even when every glyph was purged.
                            tm = AffineMatrix::new(1.0, 0.0, 0.0, 1.0, adv_x, 0.0).then(tm);
                            out_ops.push(Operation::new(
                                "Td",
                                vec![Object::Real(adv_x.into()), Object::Real(0.0)],
                            ));
                        } else {
                            // Replace with clean TJ segments removing redacted glyphs while preserving coordinates!
                            let tj_items = build_redacted_tj_items(
                                raw_bytes,
                                combined_m,
                                gs.font_size,
                                gs.char_space,
                                gs.word_space,
                                &mark_rects,
                                *fmt,
                            );
                            tm = AffineMatrix::new(1.0, 0.0, 0.0, 1.0, adv_x, 0.0).then(tm);
                            out_ops.push(Operation::new("TJ", vec![Object::Array(tj_items)]));
                        }
                    } else {
                        tm = AffineMatrix::new(1.0, 0.0, 0.0, 1.0, adv_x, 0.0).then(tm);
                        out_ops.push(op);
                    }
                }
                "TJ" if !op.operands.is_empty() => {
                    let Some(Object::Array(items)) = op.operands.first() else {
                        out_ops.push(op);
                        continue;
                    };
                    let mut new_items = Vec::with_capacity(items.len());
                    let mut purged_any = false;
                    let mut cursor_x = 0.0_f32;
                    for item in items {
                        match item {
                            Object::String(bytes, fmt) => {
                                let local_tm =
                                    AffineMatrix::new(1.0, 0.0, 0.0, 1.0, cursor_x, 0.0).then(tm);
                                let combined_m = local_tm.then(gs.ctm);
                                let (_, adv, hit) = filter_text_bytes(
                                    bytes,
                                    combined_m,
                                    gs.font_size,
                                    gs.char_space,
                                    gs.word_space,
                                    &mark_rects,
                                );
                                if hit {
                                    purged_any = true;
                                    new_items.extend(build_redacted_tj_items(
                                        bytes,
                                        combined_m,
                                        gs.font_size,
                                        gs.char_space,
                                        gs.word_space,
                                        &mark_rects,
                                        *fmt,
                                    ));
                                } else {
                                    new_items.push(item.clone());
                                }
                                cursor_x += adv;
                            }
                            Object::Integer(n) => {
                                let shift = -(*n as f32 / 1000.0) * gs.font_size;
                                cursor_x += shift;
                                new_items.push(item.clone());
                            }
                            Object::Real(n) => {
                                let shift = -(*n as f32 / 1000.0) * gs.font_size;
                                cursor_x += shift;
                                new_items.push(item.clone());
                            }
                            other => new_items.push(other.clone()),
                        }
                    }
                    tm = AffineMatrix::new(1.0, 0.0, 0.0, 1.0, cursor_x, 0.0).then(tm);
                    if purged_any {
                        summary.text_ops_purged += 1;
                        let has_text = new_items.iter().any(|it| matches!(it, Object::String(b, _) if !b.is_empty()));
                        if has_text {
                            out_ops.push(Operation::new("TJ", vec![Object::Array(new_items)]));
                        }
                    } else {
                        out_ops.push(op);
                    }
                }
                "m" | "l" if op.operands.len() >= 2 => {
                    let pt = gs.ctm.transform_point(Point2D::new(num(&op.operands[0]), num(&op.operands[1])));
                    extend_bbox(&mut path_bbox, pt);
                    pending_path.push(op);
                }
                "c" if op.operands.len() >= 6 => {
                    for pair in [(0, 1), (2, 3), (4, 5)] {
                        let pt = gs.ctm.transform_point(Point2D::new(num(&op.operands[pair.0]), num(&op.operands[pair.1])));
                        extend_bbox(&mut path_bbox, pt);
                    }
                    pending_path.push(op);
                }
                "v" | "y" if op.operands.len() >= 4 => {
                    for pair in [(0, 1), (2, 3)] {
                        let pt = gs.ctm.transform_point(Point2D::new(num(&op.operands[pair.0]), num(&op.operands[pair.1])));
                        extend_bbox(&mut path_bbox, pt);
                    }
                    pending_path.push(op);
                }
                "re" if op.operands.len() >= 4 => {
                    let x = num(&op.operands[0]);
                    let y = num(&op.operands[1]);
                    let w = num(&op.operands[2]);
                    let h = num(&op.operands[3]);
                    for corner in [
                        Point2D::new(x, y),
                        Point2D::new(x + w, y),
                        Point2D::new(x, y + h),
                        Point2D::new(x + w, y + h),
                    ] {
                        extend_bbox(&mut path_bbox, gs.ctm.transform_point(corner));
                    }
                    pending_path.push(op);
                }
                "h" => {
                    pending_path.push(op);
                }
                "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n" => {
                    if name == "n" {
                        out_ops.append(&mut pending_path);
                        out_ops.push(op);
                        path_bbox = None;
                    } else {
                        let hit = path_bbox.is_some_and(|b| mark_rects.iter().any(|m| b.intersects(*m)));
                        if hit {
                            summary.paths_purged += 1;
                            pending_path.clear();
                            path_bbox = None;
                            // Emit 'n' to safely end any clipping path without painting sensitive geometry.
                            out_ops.push(Operation::new("n", vec![]));
                        } else {
                            out_ops.append(&mut pending_path);
                            out_ops.push(op);
                            path_bbox = None;
                        }
                    }
                }
                "Do" if !op.operands.is_empty() => {
                    if let Ok(xname) = op.operands[0].as_name() {
                        let img_rect = unit_square_bbox(gs.ctm);
                        let hitting: Vec<&&RedactionMark> = page_marks
                            .iter()
                            .filter(|m| img_rect.intersects(m.rect_pt))
                            .collect();
                        if !hitting.is_empty() && xobject_refs.contains_key(xname) {
                            let full_cover = hitting.iter().any(|m| rect_covers(m.rect_pt, img_rect));
                            if full_cover {
                                summary.images_scrubbed += 1;
                                continue;
                            }
                            for m in hitting {
                                images_to_scrub.push((xname.to_vec(), img_rect, m.rect_pt, m.fill_rgb));
                            }
                        }
                    }
                    out_ops.push(op);
                }
                _ => {
                    out_ops.push(op);
                }
            }
        }
        flush_pending_path(&mut out_ops, &mut pending_path, &mut path_bbox, &mark_rects, &mut summary);

        // Permanently scrub pixel rectangles inside any intersecting raster Image XObjects.
        for (xname, img_rect, mark_rect, fill_rgb) in images_to_scrub {
            if let Some(&orig_id) = xobject_refs.get(&xname)
                && scrub_image_xobject_pixels(&mut doc, orig_id, img_rect, mark_rect, fill_rgb)
            {
                summary.images_scrubbed += 1;
            }
        }

        // Write rewritten content stream back to the page.
        let encoded = Content { operations: out_ops }
            .encode()
            .map_err(|err| CoreError::DocumentSave {
                path: "redaction".into(),
                reason: err.to_string(),
            })?;
        let clean_stream_id = doc.add_object(Stream::new(Dictionary::new(), encoded));
        if let Ok(page_dict) = doc.get_dictionary_mut(page_id) {
            page_dict.set("Contents", Object::Reference(clean_stream_id));
        }

        // Purge intersecting annotations (text notes, links, highlights) so secret text isn't left in /Annots.
        let mut kept_annots = Vec::new();
        if let Ok(page_dict) = doc.get_dictionary(page_id)
            && let Ok(annots) = page_dict.get(b"Annots").and_then(Object::as_array)
        {
            for annot_obj in annots {
                let remove = annot_obj
                    .as_reference()
                    .ok()
                    .and_then(|aid| doc.get_dictionary(aid).ok())
                    .and_then(read_annot_rect)
                    .is_some_and(|r| mark_rects.iter().any(|m| r.intersects(*m)));
                if remove {
                    summary.annots_removed += 1;
                } else {
                    kept_annots.push(annot_obj.clone());
                }
            }
        }
        if summary.annots_removed > 0
            && let Ok(page_dict) = doc.get_dictionary_mut(page_id)
        {
            if kept_annots.is_empty() {
                page_dict.remove(b"Annots");
            } else {
                page_dict.set("Annots", Object::Array(kept_annots));
            }
        }

        // Burn permanent opaque redaction fill rectangle(s) (+ optional label).
        let mut burn_ops = String::new();
        let mut used_label_font = false;
        for m in page_marks {
            let r = m.rect_pt.normalized();
            let fr = m.fill_rgb[0] as f32 / 255.0;
            let fg = m.fill_rgb[1] as f32 / 255.0;
            let fb = m.fill_rgb[2] as f32 / 255.0;
            burn_ops.push_str(&format!(
                "q {fr:.3} {fg:.3} {fb:.3} rg {:.2} {:.2} {:.2} {:.2} re f",
                r.left,
                r.bottom,
                r.width(),
                r.height()
            ));
            if let Some(ref lbl) = m.label
                && !lbl.trim().is_empty()
                && label_font_id.is_some()
            {
                let size = (r.height() * 0.52).clamp(6.0, 14.0);
                let luma = 0.299 * fr + 0.587 * fg + 0.114 * fb;
                let (tr, tg, tb) = if luma < 0.5 { (1.0, 1.0, 1.0) } else { (0.0, 0.0, 0.0) };
                let safe: String = lbl
                    .trim()
                    .chars()
                    .filter(|c| c.is_ascii() && *c != '(' && *c != ')' && *c != '\\')
                    .collect();
                let est_w = safe.len() as f32 * size * 0.56;
                let tx = r.left + ((r.width() - est_w) * 0.5).max(2.0);
                let ty = r.bottom + (r.height() - size) * 0.5 + size * 0.15;
                burn_ops.push_str(&format!(
                    " {tr:.2} {tg:.2} {tb:.2} rg BT /F_REDACT {size:.2} Tf {tx:.2} {ty:.2} Td ({safe}) Tj ET"
                ));
                used_label_font = true;
            }
            burn_ops.push_str(" Q\n");
        }
        if used_label_font && let Some(fid) = label_font_id {
            ensure_page_font_resource(&mut doc, page_id, b"F_REDACT", fid);
        }
        let burn_id = doc.add_object(Stream::new(Dictionary::new(), burn_ops.into_bytes()));
        append_content_stream(&mut doc, page_id, burn_id);
    }

    doc.prune_objects();
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|err| CoreError::DocumentSave {
        path: "redaction".into(),
        reason: err.to_string(),
    })?;
    Ok((out, summary))
}

/// Verifies none of `forbidden_terms` remain in extracted text OR raw decoded
/// content streams for `page_index`.
pub fn verify_redacted_text_absent(
    bytes: &[u8],
    page_index: usize,
    forbidden_terms: &[&str],
) -> Result<bool, CoreError> {
    let doc = Document::load_mem(bytes).map_err(|err| CoreError::DocumentOpen {
        name: "verify redaction".to_string(),
        reason: err.to_string(),
    })?;
    let page_num = (page_index + 1) as u32;
    let extracted = doc.extract_text(&[page_num]).unwrap_or_default();
    let pages = doc.get_pages();
    let raw_stream = pages
        .get(&page_num)
        .map(|&pid| String::from_utf8_lossy(&doc.get_page_content(pid)).into_owned())
        .unwrap_or_default();

    Ok(forbidden_terms
        .iter()
        .all(|term| !extracted.contains(term) && !raw_stream.contains(term)))
}

fn num(obj: &Object) -> f32 {
    match obj {
        Object::Real(v) => *v as f32,
        Object::Integer(v) => *v as f32,
        _ => 0.0,
    }
}

fn extend_bbox(bbox: &mut Option<PdfRectPt>, pt: Point2D) {
    *bbox = Some(match *bbox {
        Some(r) => PdfRectPt::new(
            r.left.min(pt.x),
            r.bottom.min(pt.y),
            r.right.max(pt.x),
            r.top.max(pt.y),
        ),
        None => PdfRectPt::new(pt.x, pt.y, pt.x, pt.y),
    });
}

fn flush_pending_path(
    out_ops: &mut Vec<Operation>,
    pending_path: &mut Vec<Operation>,
    path_bbox: &mut Option<PdfRectPt>,
    marks: &[PdfRectPt],
    summary: &mut RedactionSummary,
) {
    if pending_path.is_empty() {
        return;
    }
    if path_bbox.is_some_and(|b| marks.iter().any(|m| b.intersects(*m))) {
        summary.paths_purged += 1;
        pending_path.clear();
    } else {
        out_ops.append(pending_path);
    }
    *path_bbox = None;
}

fn char_width_pt(byte: u8, font_size: f32, char_space: f32, word_space: f32) -> f32 {
    let factor = match byte {
        b'i' | b'l' | b'I' | b'.' | b',' | b':' | b';' | b'!' | b'\'' | b'|' => 0.30,
        b' ' => 0.28,
        b'W' | b'M' | b'm' | b'w' => 0.80,
        b'A'..=b'Z' => 0.64,
        _ => 0.52,
    };
    factor * font_size + char_space + if byte == b' ' { word_space } else { 0.0 }
}

fn filter_text_bytes(
    raw: &[u8],
    combined_m: AffineMatrix,
    font_size: f32,
    char_space: f32,
    word_space: f32,
    marks: &[PdfRectPt],
) -> (Vec<u8>, f32, bool) {
    let mut kept = Vec::with_capacity(raw.len());
    let mut x = 0.0_f32;
    let mut purged_any = false;
    for &b in raw {
        let w = char_width_pt(b, font_size, char_space, word_space);
        let glyph_rect = glyph_bbox(combined_m, x, x + w, font_size);
        if marks.iter().any(|m| glyph_rect.intersects(*m)) {
            purged_any = true;
        } else {
            kept.push(b);
        }
        x += w;
    }
    (kept, x, purged_any)
}

fn build_redacted_tj_items(
    raw: &[u8],
    combined_m: AffineMatrix,
    font_size: f32,
    char_space: f32,
    word_space: f32,
    marks: &[PdfRectPt],
    fmt: lopdf::StringFormat,
) -> Vec<Object> {
    let mut items = Vec::new();
    let mut run = Vec::new();
    let mut skipped_w = 0.0_f32;
    let mut x = 0.0_f32;

    for &b in raw {
        let w = char_width_pt(b, font_size, char_space, word_space);
        let glyph_rect = glyph_bbox(combined_m, x, x + w, font_size);
        if marks.iter().any(|m| glyph_rect.intersects(*m)) {
            if !run.is_empty() {
                items.push(Object::String(std::mem::take(&mut run), fmt));
            }
            skipped_w += w;
        } else {
            if skipped_w.abs() > 0.01 {
                let tj_units = -(skipped_w / font_size.max(1.0)) * 1000.0;
                items.push(Object::Real(tj_units.into()));
                skipped_w = 0.0;
            }
            run.push(b);
        }
        x += w;
    }
    if !run.is_empty() {
        items.push(Object::String(run, fmt));
    }
    if skipped_w.abs() > 0.01 {
        let tj_units = -(skipped_w / font_size.max(1.0)) * 1000.0;
        items.push(Object::Real(tj_units.into()));
    }
    items
}

fn glyph_bbox(combined_m: AffineMatrix, x0: f32, x1: f32, font_size: f32) -> PdfRectPt {
    let y0 = -font_size * 0.22;
    let y1 = font_size * 0.85;
    let mut r: Option<PdfRectPt> = None;
    for pt in [
        Point2D::new(x0, y0),
        Point2D::new(x1, y0),
        Point2D::new(x0, y1),
        Point2D::new(x1, y1),
    ] {
        extend_bbox(&mut r, combined_m.transform_point(pt));
    }
    r.unwrap_or(PdfRectPt::new(0.0, 0.0, 0.0, 0.0))
}

fn unit_square_bbox(ctm: AffineMatrix) -> PdfRectPt {
    let mut r: Option<PdfRectPt> = None;
    for pt in [
        Point2D::new(0.0, 0.0),
        Point2D::new(1.0, 0.0),
        Point2D::new(0.0, 1.0),
        Point2D::new(1.0, 1.0),
    ] {
        extend_bbox(&mut r, ctm.transform_point(pt));
    }
    r.unwrap_or(PdfRectPt::new(0.0, 0.0, 0.0, 0.0))
}

fn rect_covers(outer: PdfRectPt, inner: PdfRectPt) -> bool {
    let o = outer.normalized();
    let i = inner.normalized();
    o.left <= i.left + 1.0 && o.bottom <= i.bottom + 1.0 && o.right >= i.right - 1.0 && o.top >= i.top - 1.0
}

fn read_annot_rect(dict: &Dictionary) -> Option<PdfRectPt> {
    let arr = dict.get(b"Rect").ok()?.as_array().ok()?;
    if arr.len() < 4 {
        return None;
    }
    Some(
        PdfRectPt::new(num(&arr[0]), num(&arr[1]), num(&arr[2]), num(&arr[3])).normalized(),
    )
}

fn read_page_xobjects(doc: &Document, page_id: ObjectId) -> HashMap<Vec<u8>, ObjectId> {
    let mut map = HashMap::new();
    let Ok(page_dict) = doc.get_dictionary(page_id) else {
        return map;
    };
    let res_dict = match page_dict.get(b"Resources").ok() {
        Some(Object::Dictionary(d)) => d,
        Some(Object::Reference(id)) => match doc.get_dictionary(*id) {
            Ok(d) => d,
            Err(_) => return map,
        },
        _ => return map,
    };
    let xobj_dict = match res_dict.get(b"XObject").ok() {
        Some(Object::Dictionary(d)) => d,
        Some(Object::Reference(id)) => match doc.get_dictionary(*id) {
            Ok(d) => d,
            Err(_) => return map,
        },
        _ => return map,
    };
    for (k, v) in xobj_dict.iter() {
        if let Ok(id) = v.as_reference() {
            map.insert(k.clone(), id);
        }
    }
    map
}

fn scrub_image_xobject_pixels(
    doc: &mut Document,
    obj_id: ObjectId,
    img_rect: PdfRectPt,
    mark_rect: PdfRectPt,
    fill_rgb: [u8; 3],
) -> bool {
    let Ok(Object::Stream(stream)) = doc.get_object(obj_id).cloned() else {
        return false;
    };
    if !stream
        .dict
        .get(b"Subtype")
        .and_then(Object::as_name)
        .is_ok_and(|s| s == b"Image")
    {
        return false;
    }
    let iw = stream.dict.get(b"Width").and_then(Object::as_i64).unwrap_or(0) as u32;
    let ih = stream.dict.get(b"Height").and_then(Object::as_i64).unwrap_or(0) as u32;
    if iw == 0 || ih == 0 {
        return false;
    }
    let inter_l = img_rect.left.max(mark_rect.left);
    let inter_r = img_rect.right.min(mark_rect.right);
    let inter_b = img_rect.bottom.max(mark_rect.bottom);
    let inter_t = img_rect.top.min(mark_rect.top);
    if inter_r <= inter_l || inter_t <= inter_b {
        return false;
    }

    let u0 = ((inter_l - img_rect.left) / img_rect.width().max(1e-3)).clamp(0.0, 1.0);
    let u1 = ((inter_r - img_rect.left) / img_rect.width().max(1e-3)).clamp(0.0, 1.0);
    // Row 0 of PDF raster image is top edge (`y = img_rect.top`).
    let v0 = ((img_rect.top - inter_t) / img_rect.height().max(1e-3)).clamp(0.0, 1.0);
    let v1 = ((img_rect.top - inter_b) / img_rect.height().max(1e-3)).clamp(0.0, 1.0);

    let px0 = (u0 * iw as f32).floor() as u32;
    let px1 = (u1 * iw as f32).ceil().min(iw as f32) as u32;
    let py0 = (v0 * ih as f32).floor() as u32;
    let py1 = (v1 * ih as f32).ceil().min(ih as f32) as u32;

    let filter_is_dct = stream
        .dict
        .get(b"Filter")
        .and_then(Object::as_name)
        .is_ok_and(|f| f == b"DCTDecode");

    if filter_is_dct && let Ok(decoded) = image::load_from_memory(&stream.content) {
        let mut rgba = decoded.to_rgba8();
        for y in py0..py1.min(rgba.height()) {
            for x in px0..px1.min(rgba.width()) {
                rgba.put_pixel(x, y, Rgba([fill_rgb[0], fill_rgb[1], fill_rgb[2], 255]));
            }
        }
        let rgb = DynamicImage::ImageRgba8(rgba).to_rgb8().into_raw();
        let mut new_dict = stream.dict.clone();
        new_dict.remove(b"Filter");
        new_dict.remove(b"DecodeParms");
        new_dict.set("ColorSpace", Object::Name(b"DeviceRGB".to_vec()));
        new_dict.set("BitsPerComponent", Object::Integer(8));
        doc.objects
            .insert(obj_id, Object::Stream(Stream::new(new_dict, rgb)));
        return true;
    }

    let raw = stream
        .decompressed_content()
        .unwrap_or_else(|_| stream.content.clone());
    let expected_rgb = (iw as usize) * (ih as usize) * 3;
    let expected_gray = (iw as usize) * (ih as usize);
    let mut patched = raw;
    if patched.len() == expected_rgb {
        for y in py0..py1 {
            for x in px0..px1 {
                let idx = ((y as usize) * (iw as usize) + (x as usize)) * 3;
                patched[idx] = fill_rgb[0];
                patched[idx + 1] = fill_rgb[1];
                patched[idx + 2] = fill_rgb[2];
            }
        }
    } else if patched.len() == expected_gray {
        let g = ((fill_rgb[0] as u32 + fill_rgb[1] as u32 + fill_rgb[2] as u32) / 3) as u8;
        for y in py0..py1 {
            for x in px0..px1 {
                let idx = (y as usize) * (iw as usize) + (x as usize);
                patched[idx] = g;
            }
        }
    } else {
        return false;
    }
    let mut new_dict = stream.dict.clone();
    new_dict.remove(b"Filter");
    new_dict.remove(b"DecodeParms");
    doc.objects
        .insert(obj_id, Object::Stream(Stream::new(new_dict, patched)));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::generate_standard_sample_pdf;

    #[test]
    fn true_redaction_purges_underlying_text_from_content_stream() {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(Object::Dictionary(lopdf::dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        }));
        let res_id = doc.add_object(Object::Dictionary(lopdf::dictionary! {
            "Font" => lopdf::dictionary! { "F1" => font_id },
        }));
        let content_id = doc.add_object(Stream::new(
            Dictionary::new(),
            b"BT /F1 12 Tf 72 700 Td (Public TOPSECRET End) Tj ET\n".to_vec(),
        ));
        let page_id = doc.add_object(Object::Dictionary(lopdf::dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => res_id,
            "Contents" => content_id,
        }));
        doc.objects.insert(
            pages_id,
            Object::Dictionary(lopdf::dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let cat_id = doc.add_object(Object::Dictionary(lopdf::dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        }));
        doc.trailer.set("Root", cat_id);
        let mut raw = Vec::new();
        assert!(doc.save_to(&mut raw).is_ok());

        // Redact only the middle "TOPSECRET" word around x=105..180, y=695..716.
        let mark = RedactionMark {
            page_index: 0,
            rect_pt: PdfRectPt::new(108.0, 695.0, 178.0, 716.0),
            fill_rgb: [0, 0, 0],
            label: Some("REDACTED".to_string()),
        };
        let (redacted, summary) = apply_redactions(&raw, &[mark]).unwrap_or_else(|e| panic!("{e}"));
        assert!(summary.text_ops_purged >= 1);
        assert!(
            verify_redacted_text_absent(&redacted, 0, &["TOPSECRET"]).unwrap_or(false),
            "TOPSECRET must not remain anywhere in extracted text or raw stream!"
        );
        let check_doc = Document::load_mem(&redacted).unwrap_or_else(|e| panic!("{e}"));
        let extracted = check_doc.extract_text(&[1]).unwrap_or_default();
        assert!(extracted.contains("Public"), "non-redacted prefix lost: `{extracted}`");
    }

    #[test]
    fn redaction_works_on_standard_sample_fixture() {
        let raw = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let (out, summary) = apply_redactions(
            &raw,
            &[RedactionMark::black(0, PdfRectPt::new(60.0, 600.0, 300.0, 780.0))],
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(summary.marks_applied, 1);
        assert!(Document::load_mem(&out).is_ok());
    }
}
