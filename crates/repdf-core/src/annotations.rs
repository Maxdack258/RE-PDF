//! Pure-Rust PDF annotation authoring backed by `lopdf` with explicit `/AP /N`
//! appearance streams so highlights, underlines, strikeouts, sticky notes,
//! rectangles, arrows, and freehand ink render consistently across all viewers.

use crate::coords::{PdfRectPt, Point2D};
use crate::error::CoreError;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat, dictionary};

/// Supported annotation primitives created in `Annotate` mode.
#[derive(Debug, Clone)]
pub enum NewAnnotation {
    Highlight {
        page_index: usize,
        rect_pt: PdfRectPt,
        color_rgb: [u8; 3],
    },
    Underline {
        page_index: usize,
        rect_pt: PdfRectPt,
        color_rgb: [u8; 3],
    },
    Strikeout {
        page_index: usize,
        rect_pt: PdfRectPt,
        color_rgb: [u8; 3],
    },
    StickyNote {
        page_index: usize,
        origin_pt: Point2D,
        contents: String,
        color_rgb: [u8; 3],
    },
    Rectangle {
        page_index: usize,
        rect_pt: PdfRectPt,
        color_rgb: [u8; 3],
        stroke_width_pt: f32,
    },
    Arrow {
        page_index: usize,
        start_pt: Point2D,
        end_pt: Point2D,
        color_rgb: [u8; 3],
        stroke_width_pt: f32,
    },
    Ink {
        page_index: usize,
        strokes_pt: Vec<Vec<Point2D>>,
        color_rgb: [u8; 3],
        stroke_width_pt: f32,
        opacity: f32,
    },
}

fn color_floats(rgb: [u8; 3]) -> (f32, f32, f32) {
    (rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0)
}

fn color_array(rgb: [u8; 3]) -> Object {
    let (r, g, b) = color_floats(rgb);
    Object::Array(vec![
        Object::Real(r.into()),
        Object::Real(g.into()),
        Object::Real(b.into()),
    ])
}

fn rect_array(r: PdfRectPt) -> Object {
    let n = r.normalized();
    Object::Array(vec![
        Object::Real(n.left.into()),
        Object::Real(n.bottom.into()),
        Object::Real(n.right.into()),
        Object::Real(n.top.into()),
    ])
}

fn quad_points(r: PdfRectPt) -> Object {
    let n = r.normalized();
    // PDF QuadPoints order: top-left, top-right, bottom-left, bottom-right.
    Object::Array(vec![
        Object::Real(n.left.into()),
        Object::Real(n.top.into()),
        Object::Real(n.right.into()),
        Object::Real(n.top.into()),
        Object::Real(n.left.into()),
        Object::Real(n.bottom.into()),
        Object::Real(n.right.into()),
        Object::Real(n.bottom.into()),
    ])
}

fn make_ap_stream(
    doc: &mut Document,
    bbox: PdfRectPt,
    content: String,
    alpha: Option<f32>,
    blend_multiply: bool,
) -> ObjectId {
    let n = bbox.normalized();
    let mut resources = Dictionary::new();
    let mut prefix = String::new();
    if let Some(ca) = alpha {
        let mut gs_dict = dictionary! {
            "Type" => "ExtGState",
            "ca" => Object::Real(ca.clamp(0.0, 1.0).into()),
            "CA" => Object::Real(ca.clamp(0.0, 1.0).into()),
        };
        if blend_multiply {
            gs_dict.set("BM", "Multiply");
        }
        let gs = doc.add_object(Object::Dictionary(gs_dict));
        resources.set("ExtGState", Object::Dictionary(dictionary! { "GS1" => gs }));
        prefix.push_str("/GS1 gs\n");
    }
    prefix.push_str(&content);
    let stream_dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Form",
        "BBox" => rect_array(n),
        "Resources" => Object::Dictionary(resources),
    };
    doc.add_object(Stream::new(stream_dict, prefix.into_bytes()))
}

fn attach_annot(doc: &mut Document, page_id: ObjectId, annot_id: ObjectId) {
    if let Ok(page_dict) = doc.get_dictionary_mut(page_id) {
        match page_dict.get_mut(b"Annots") {
            Ok(Object::Array(arr)) => arr.push(Object::Reference(annot_id)),
            _ => page_dict.set("Annots", Object::Array(vec![Object::Reference(annot_id)])),
        }
    }
}

/// Adds an annotation with an embedded `/AP /N` appearance stream onto the target page.
pub fn add_annotation_to_bytes(bytes: &[u8], annot: &NewAnnotation) -> Result<Vec<u8>, CoreError> {
    let mut doc = Document::load_mem(bytes).map_err(|err| CoreError::DocumentOpen {
        name: "annotation".to_string(),
        reason: err.to_string(),
    })?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let page_index = match annot {
        NewAnnotation::Highlight { page_index, .. }
        | NewAnnotation::Underline { page_index, .. }
        | NewAnnotation::Strikeout { page_index, .. }
        | NewAnnotation::StickyNote { page_index, .. }
        | NewAnnotation::Rectangle { page_index, .. }
        | NewAnnotation::Arrow { page_index, .. }
        | NewAnnotation::Ink { page_index, .. } => *page_index,
    };
    let Some(&page_id) = pages.get(page_index) else {
        return Err(CoreError::DocumentSave {
            path: "annotation".into(),
            reason: format!("Page index {page_index} out of range"),
        });
    };

    let annot_id = match annot {
        NewAnnotation::Highlight {
            rect_pt, color_rgb, ..
        } => {
            let n = rect_pt.normalized();
            let (r, g, b) = color_floats(*color_rgb);
            let ap = make_ap_stream(
                &mut doc,
                n,
                format!(
                    "q {r:.3} {g:.3} {b:.3} rg {:.2} {:.2} {:.2} {:.2} re f Q\n",
                    n.left,
                    n.bottom,
                    n.width(),
                    n.height()
                ),
                Some(0.35),
                true,
            );
            doc.add_object(Object::Dictionary(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Highlight",
                "Rect" => rect_array(n),
                "QuadPoints" => quad_points(n),
                "C" => color_array(*color_rgb),
                "F" => 4,
                "AP" => dictionary! { "N" => ap },
            }))
        }
        NewAnnotation::Underline {
            rect_pt, color_rgb, ..
        } => {
            let n = rect_pt.normalized();
            let (r, g, b) = color_floats(*color_rgb);
            // Place stroke cleanly below the text box bottom and blend with Multiply
            // so glyphs and descenders are never clipped or erased by the line.
            let line_y = n.bottom - 1.6;
            let bbox = PdfRectPt::new(n.left - 1.0, n.bottom - 3.0, n.right + 1.0, n.top);
            let ap = make_ap_stream(
                &mut doc,
                bbox,
                format!(
                    "q {r:.3} {g:.3} {b:.3} RG 1.15 w 1 J {:.2} {line_y:.2} m {:.2} {line_y:.2} l S Q\n",
                    n.left,
                    n.right,
                ),
                Some(0.95),
                true,
            );
            doc.add_object(Object::Dictionary(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Underline",
                "Rect" => rect_array(bbox),
                "QuadPoints" => quad_points(n),
                "C" => color_array(*color_rgb),
                "F" => 4,
                "AP" => dictionary! { "N" => ap },
            }))
        }
        NewAnnotation::Strikeout {
            rect_pt, color_rgb, ..
        } => {
            let n = rect_pt.normalized();
            let (r, g, b) = color_floats(*color_rgb);
            let mid_y = n.center().y;
            let ap = make_ap_stream(
                &mut doc,
                n,
                format!(
                    "q {r:.3} {g:.3} {b:.3} RG 1.4 w {:.2} {mid_y:.2} m {:.2} {mid_y:.2} l S Q\n",
                    n.left, n.right
                ),
                None,
                false,
            );
            doc.add_object(Object::Dictionary(dictionary! {
                "Type" => "Annot",
                "Subtype" => "StrikeOut",
                "Rect" => rect_array(n),
                "QuadPoints" => quad_points(n),
                "C" => color_array(*color_rgb),
                "F" => 4,
                "AP" => dictionary! { "N" => ap },
            }))
        }
        NewAnnotation::StickyNote {
            origin_pt,
            contents,
            color_rgb,
            ..
        } => {
            let n = PdfRectPt::new(
                origin_pt.x,
                origin_pt.y - 20.0,
                origin_pt.x + 20.0,
                origin_pt.y,
            );
            let (r, g, b) = color_floats(*color_rgb);
            let ap = make_ap_stream(
                &mut doc,
                n,
                format!(
                    "q {r:.3} {g:.3} {b:.3} rg 0.2 0.2 0.2 RG 1 w {:.2} {:.2} 18 18 re B \
                     {:.2} {:.2} m {:.2} {:.2} l S {:.2} {:.2} m {:.2} {:.2} l S Q\n",
                    n.left + 1.0,
                    n.bottom + 1.0,
                    n.left + 4.5,
                    n.bottom + 12.0,
                    n.right - 4.5,
                    n.bottom + 12.0,
                    n.left + 4.5,
                    n.bottom + 7.5,
                    n.right - 6.0,
                    n.bottom + 7.5,
                ),
                None,
                false,
            );
            doc.add_object(Object::Dictionary(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "Name" => "Comment",
                "Rect" => rect_array(n),
                "C" => color_array(*color_rgb),
                "Contents" => Object::String(contents.as_bytes().to_vec(), StringFormat::Literal),
                "F" => 4,
                "AP" => dictionary! { "N" => ap },
            }))
        }
        NewAnnotation::Rectangle {
            rect_pt,
            color_rgb,
            stroke_width_pt,
            ..
        } => {
            let n = rect_pt.normalized();
            let w = stroke_width_pt.max(0.5);
            let bbox = PdfRectPt::new(n.left - w, n.bottom - w, n.right + w, n.top + w);
            let (r, g, b) = color_floats(*color_rgb);
            let ap = make_ap_stream(
                &mut doc,
                bbox,
                format!(
                    "q {r:.3} {g:.3} {b:.3} RG {w:.2} w {:.2} {:.2} {:.2} {:.2} re S Q\n",
                    n.left,
                    n.bottom,
                    n.width(),
                    n.height()
                ),
                None,
                false,
            );
            doc.add_object(Object::Dictionary(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Square",
                "Rect" => rect_array(bbox),
                "C" => color_array(*color_rgb),
                "BS" => dictionary! { "W" => Object::Real(w.into()) },
                "F" => 4,
                "AP" => dictionary! { "N" => ap },
            }))
        }
        NewAnnotation::Arrow {
            start_pt,
            end_pt,
            color_rgb,
            stroke_width_pt,
            ..
        } => {
            let w = stroke_width_pt.max(0.5);
            let dx = end_pt.x - start_pt.x;
            let dy = end_pt.y - start_pt.y;
            let len = dx.hypot(dy).max(1.0);
            let ux = dx / len;
            let uy = dy / len;
            let head = (w * 5.0).max(8.0);
            let left_wing = Point2D::new(
                end_pt.x - ux * head - uy * head * 0.45,
                end_pt.y - uy * head + ux * head * 0.45,
            );
            let right_wing = Point2D::new(
                end_pt.x - ux * head + uy * head * 0.45,
                end_pt.y - uy * head - ux * head * 0.45,
            );
            let min_x = start_pt.x.min(end_pt.x).min(left_wing.x).min(right_wing.x) - w - 2.0;
            let max_x = start_pt.x.max(end_pt.x).max(left_wing.x).max(right_wing.x) + w + 2.0;
            let min_y = start_pt.y.min(end_pt.y).min(left_wing.y).min(right_wing.y) - w - 2.0;
            let max_y = start_pt.y.max(end_pt.y).max(left_wing.y).max(right_wing.y) + w + 2.0;
            let bbox = PdfRectPt::new(min_x, min_y, max_x, max_y);
            let (r, g, b) = color_floats(*color_rgb);
            let ap = make_ap_stream(
                &mut doc,
                bbox,
                format!(
                    "q {r:.3} {g:.3} {b:.3} RG {w:.2} w 1 J {:.2} {:.2} m {:.2} {:.2} l S \
                     {:.2} {:.2} m {:.2} {:.2} l {:.2} {:.2} l S Q\n",
                    start_pt.x,
                    start_pt.y,
                    end_pt.x,
                    end_pt.y,
                    left_wing.x,
                    left_wing.y,
                    end_pt.x,
                    end_pt.y,
                    right_wing.x,
                    right_wing.y
                ),
                None,
                false,
            );
            doc.add_object(Object::Dictionary(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Line",
                "Rect" => rect_array(bbox),
                "L" => Object::Array(vec![
                    Object::Real(start_pt.x.into()),
                    Object::Real(start_pt.y.into()),
                    Object::Real(end_pt.x.into()),
                    Object::Real(end_pt.y.into()),
                ]),
                "LE" => Object::Array(vec![Object::Name(b"None".to_vec()), Object::Name(b"OpenArrow".to_vec())]),
                "C" => color_array(*color_rgb),
                "BS" => dictionary! { "W" => Object::Real(w.into()) },
                "F" => 4,
                "AP" => dictionary! { "N" => ap },
            }))
        }
        NewAnnotation::Ink {
            strokes_pt,
            color_rgb,
            stroke_width_pt,
            opacity,
            ..
        } => {
            if strokes_pt.iter().all(Vec::is_empty) {
                return Ok(bytes.to_vec());
            }
            let w = stroke_width_pt.max(0.5);
            let op = opacity.clamp(0.05, 1.0);
            let (mut min_x, mut min_y, mut max_x, mut max_y) =
                (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
            let mut ink_list = Vec::new();
            let mut ops = String::new();
            let (r, g, b) = color_floats(*color_rgb);
            ops.push_str(&format!("q {r:.3} {g:.3} {b:.3} RG {w:.2} w 1 J 1 j\n"));
            for stroke in strokes_pt {
                if stroke.is_empty() {
                    continue;
                }
                let mut coords = Vec::with_capacity(stroke.len() * 2);
                for (i, pt) in stroke.iter().enumerate() {
                    min_x = min_x.min(pt.x);
                    min_y = min_y.min(pt.y);
                    max_x = max_x.max(pt.x);
                    max_y = max_y.max(pt.y);
                    coords.push(Object::Real(pt.x.into()));
                    coords.push(Object::Real(pt.y.into()));
                    if i == 0 {
                        ops.push_str(&format!("{:.2} {:.2} m ", pt.x, pt.y));
                    } else {
                        ops.push_str(&format!("{:.2} {:.2} l ", pt.x, pt.y));
                    }
                }
                if stroke.len() == 1 {
                    let pt = stroke[0];
                    ops.push_str(&format!("{:.2} {:.2} l ", pt.x + 0.01, pt.y));
                }
                ops.push_str("S\n");
                ink_list.push(Object::Array(coords));
            }
            ops.push_str("Q\n");
            let bbox = PdfRectPt::new(min_x - w - 1.5, min_y - w - 1.5, max_x + w + 1.5, max_y + w + 1.5);
            let alpha = (op < 0.995).then_some(op);
            let ap = make_ap_stream(&mut doc, bbox, ops, alpha, false);
            doc.add_object(Object::Dictionary(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Ink",
                "Rect" => rect_array(bbox),
                "InkList" => Object::Array(ink_list),
                "C" => color_array(*color_rgb),
                "CA" => Object::Real(op.into()),
                "BS" => dictionary! { "W" => Object::Real(w.into()) },
                "F" => 4,
                "AP" => dictionary! { "N" => ap },
            }))
        }
    };

    attach_annot(&mut doc, page_id, annot_id);
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|err| CoreError::DocumentSave {
        path: "annotation".into(),
        reason: err.to_string(),
    })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::generate_standard_sample_pdf;

    #[test]
    fn adds_all_annotation_subtypes_with_appearance_streams() {
        let mut bytes = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let annots = vec![
            NewAnnotation::Highlight {
                page_index: 0,
                rect_pt: PdfRectPt::new(72.0, 700.0, 220.0, 718.0),
                color_rgb: [255, 220, 64],
            },
            NewAnnotation::Underline {
                page_index: 0,
                rect_pt: PdfRectPt::new(72.0, 680.0, 200.0, 692.0),
                color_rgb: [193, 95, 60],
            },
            NewAnnotation::Strikeout {
                page_index: 0,
                rect_pt: PdfRectPt::new(72.0, 660.0, 180.0, 672.0),
                color_rgb: [180, 40, 40],
            },
            NewAnnotation::StickyNote {
                page_index: 0,
                origin_pt: Point2D::new(300.0, 700.0),
                contents: "Review this section".to_string(),
                color_rgb: [245, 200, 70],
            },
            NewAnnotation::Rectangle {
                page_index: 0,
                rect_pt: PdfRectPt::new(72.0, 500.0, 220.0, 560.0),
                color_rgb: [193, 95, 60],
                stroke_width_pt: 2.0,
            },
            NewAnnotation::Arrow {
                page_index: 0,
                start_pt: Point2D::new(220.0, 530.0),
                end_pt: Point2D::new(320.0, 600.0),
                color_rgb: [193, 95, 60],
                stroke_width_pt: 2.0,
            },
            NewAnnotation::Ink {
                page_index: 0,
                strokes_pt: vec![vec![
                    Point2D::new(100.0, 400.0),
                    Point2D::new(140.0, 420.0),
                    Point2D::new(180.0, 390.0),
                ]],
                color_rgb: [30, 80, 160],
                stroke_width_pt: 2.5,
                opacity: 0.8,
            },
        ];
        for a in &annots {
            bytes = add_annotation_to_bytes(&bytes, a).unwrap_or_else(|e| panic!("{e}"));
        }
        let doc = Document::load_mem(&bytes).unwrap_or_else(|e| panic!("{e}"));
        let p0 = *doc.get_pages().get(&1).unwrap_or(&(0, 0));
        let annots_arr = doc
            .get_dictionary(p0)
            .and_then(|d| d.get(b"Annots"))
            .and_then(Object::as_array)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(annots_arr.len(), 7);

        // Verify underline sits strictly below original text bottom (680.0) so glyphs aren't clipped.
        let ul_id = annots_arr[1].as_reference().unwrap_or_else(|e| panic!("{e}"));
        let ul_rect = doc
            .get_dictionary(ul_id)
            .and_then(|d| d.get(b"Rect"))
            .and_then(Object::as_array)
            .unwrap_or_else(|e| panic!("{e}"));
        let ul_bottom = match ul_rect[1] {
            Object::Real(v) => v,
            Object::Integer(v) => v as f64,
            _ => 999.0,
        };
        assert!(ul_bottom < 678.0, "underline bbox bottom ({ul_bottom}) must clear text baseline (680.0)");
    }
}
