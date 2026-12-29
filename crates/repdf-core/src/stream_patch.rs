//! Surgical, lossless PDF content-stream patcher backed by `lopdf`.
//!
//! Avoids calling PDFium's `FPDFPage_GenerateContent` when saving real-world PDFs
//! (InDesign/Illustrator exports with CMYK `k`/`K`, `/OC BMC`/`EMC`, Form XObjects,
//! `W n` clips, `Tw`/`Tc`/`TJ` kerning, and `Tr` states). Instead, untouched
//! operators remain intact and only the edited text runs, removed objects, or new
//! image/text overlays are patched cleanly inside balanced `q ... Q` envelopes.

use crate::coords::{AffineMatrix, PdfRectPt, Point2D};
use crate::document::PageObjectKind;
use crate::error::CoreError;
use crate::text::{TextStyle, compute_aligned_line_x, estimate_text_width_pt};
use image::RgbaImage;
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat, dictionary};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Original snapshot of one PDF page object captured before any mutation.
#[derive(Debug, Clone)]
pub struct OriginalObjMeta {
    pub orig_index: usize,
    pub kind: PageObjectKind,
    pub matrix: AffineMatrix,
    pub bounds_pt: PdfRectPt,
    pub text: Option<String>,
    pub raw_font_name: Option<String>,
    pub font_size_pt: f32,
    pub color_rgba: [u8; 4],
    pub bold: bool,
    pub italic: bool,
    pub baseline_pt: Point2D,
    pub opacity: f32,
}

/// Text edit payload attached to an active `Added` object for lossless serialization.
#[derive(Debug, Clone)]
pub struct PatchedTextPayload {
    pub text: String,
    pub style: TextStyle,
    pub baseline_pt: Point2D,
    pub bounds_pt: PdfRectPt,
    pub line_height_pt: f32,
    pub rotation_deg: f32,
    pub aspect_x: f32,
    pub preserve_original_font: bool,
    pub orig_matrix_at_commit: AffineMatrix,
}

/// A surgical modification queued for a single page during save.
#[derive(Debug, Clone)]
pub enum PagePatchOp {
    /// Replace an existing text operator in-place (preserving exact original font/state
    /// when encoding & style match), or blank it and append an isolated overlay.
    ReplaceText {
        orig: OriginalObjMeta,
        new_text: String,
        style: TextStyle,
        baseline_pt: Point2D,
        matrix: AffineMatrix,
        rotation_deg: f32,
        aspect_x: f32,
        opacity: f32,
        preserve_original_font: bool,
        use_in_place_style: bool,
    },
    /// Remove an original text operator while keeping sibling `BT..ET` cursor moves intact.
    DeleteOriginalText { orig: OriginalObjMeta },
    /// Remove an original image `Do` operator.
    DeleteOriginalImage { orig: OriginalObjMeta },
    /// Remove an original Form XObject `Do` operator (e.g. `/Fm0`).
    DeleteOriginalForm { orig: OriginalObjMeta },
    /// Wrap an original Form XObject `Do` operator inside `q <delta> cm /Name Do Q`.
    TransformOriginalForm {
        orig: OriginalObjMeta,
        delta_matrix: AffineMatrix,
    },
    /// Append an RGBA image (with lossless RGB + optional `/SMask` alpha) in an isolated `q ... Q`.
    AppendImage {
        matrix: AffineMatrix,
        rgba: Arc<RgbaImage>,
        opacity: f32,
    },
    /// Append a text line in an isolated `q ... Q` block (using matching existing font or Std14).
    AppendText {
        text: String,
        style: TextStyle,
        matrix: AffineMatrix,
        baseline_pt: Point2D,
        bounds_pt: PdfRectPt,
        line_height_pt: f32,
        rotation_deg: f32,
        aspect_x: f32,
        opacity: f32,
    },
}

/// All surgical patches targeting a single page.
#[derive(Debug, Default, Clone)]
pub struct PageStreamPatch {
    pub page_index: usize,
    pub ops: Vec<PagePatchOp>,
}

/// Outcome of applying surgical page patches directly to raw PDF bytes.
#[derive(Debug, Clone)]
pub struct StreamPatchOutcome {
    pub bytes: Vec<u8>,
}

/// Maps single-byte font character codes (`0..=255`) to Unicode scalar values and back,
/// optionally restricted to glyphs actually present in a subset font (`/Widths` / `/CharSet`).
#[derive(Debug, Clone)]
struct FontEncodingMap {
    decode: [Option<char>; 256],
    encode: HashMap<char, u8>,
    /// When `Some`, only characters present in this set exist in the embedded font subset.
    available_chars: Option<HashSet<char>>,
}

impl FontEncodingMap {
    fn win_ansi() -> Self {
        let mut decode = [None; 256];
        let mut encode = HashMap::with_capacity(256);
        for b in 0u8..=255 {
            if let Some(ch) = decode_win_ansi_byte(b) {
                decode[b as usize] = Some(ch);
                encode.entry(ch).or_insert(b);
            }
        }
        Self {
            decode,
            encode,
            available_chars: None,
        }
    }

    fn apply_difference(&mut self, code: u8, glyph_name: &[u8]) {
        if let Some(ch) = glyph_name_to_char(glyph_name) {
            self.decode[code as usize] = Some(ch);
            self.encode.entry(ch).or_insert(code);
        }
    }

    fn decode_bytes(&self, bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len());
        for &b in bytes {
            if let Some(ch) = self.decode[b as usize] {
                out.push(ch);
            } else {
                out.push(b as char);
            }
        }
        out
    }

    fn missing_chars(&self, text: &str) -> Vec<char> {
        let mut missing = Vec::new();
        for ch in text.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            let encodable = self.encode.contains_key(&ch);
            let in_subset = self
                .available_chars
                .as_ref()
                .is_none_or(|avail| ch == ' ' || avail.contains(&ch));
            if (!encodable || !in_subset) && !missing.contains(&ch) {
                missing.push(ch);
            }
        }
        missing
    }

    fn encode_str(&self, text: &str) -> Option<Vec<u8>> {
        if !self.missing_chars(text).is_empty() {
            return None;
        }
        let mut out = Vec::with_capacity(text.len());
        for ch in text.chars() {
            let code = *self.encode.get(&ch)?;
            out.push(code);
        }
        Some(out)
    }
}

fn decode_win_ansi_byte(b: u8) -> Option<char> {
    let ch = match b {
        0x80 => '\u{20AC}', // €
        0x82 => '\u{201A}', // ‚
        0x83 => '\u{0192}', // ƒ
        0x84 => '\u{201E}', // „
        0x85 => '\u{2026}', // …
        0x86 => '\u{2020}', // †
        0x87 => '\u{2021}', // ‡
        0x88 => '\u{02C6}', // ˆ
        0x89 => '\u{2030}', // ‰
        0x8A => '\u{0160}', // Š
        0x8B => '\u{2039}', // ‹
        0x8C => '\u{0152}', // Œ
        0x8E => '\u{017D}', // Ž
        0x91 => '\u{2018}', // ‘
        0x92 => '\u{2019}', // ’
        0x93 => '\u{201C}', // “
        0x94 => '\u{201D}', // ”
        0x95 => '\u{2022}', // •
        0x96 => '\u{2013}', // –
        0x97 => '\u{2014}', // —
        0x98 => '\u{02DC}', // ˜
        0x99 => '\u{2122}', // ™
        0x9A => '\u{0161}', // š
        0x9B => '\u{203A}', // ›
        0x9C => '\u{0153}', // œ
        0x9E => '\u{017E}', // ž
        0x9F => '\u{0178}', // Ÿ
        0x81 | 0x8D | 0x8F | 0x90 | 0x9D => return None,
        other => other as char,
    };
    Some(ch)
}

fn glyph_name_to_char(name: &[u8]) -> Option<char> {
    if name.len() == 7 && name.starts_with(b"uni") {
        let hex = std::str::from_utf8(&name[3..]).ok()?;
        let code = u32::from_str_radix(hex, 16).ok()?;
        return char::from_u32(code);
    }
    match name {
        b"space" => Some(' '),
        b"exclam" => Some('!'),
        b"quotedbl" => Some('"'),
        b"numbersign" => Some('#'),
        b"dollar" => Some('$'),
        b"percent" => Some('%'),
        b"ampersand" => Some('&'),
        b"quotesingle" => Some('\''),
        b"parenleft" => Some('('),
        b"parenright" => Some(')'),
        b"asterisk" => Some('*'),
        b"plus" => Some('+'),
        b"comma" => Some(','),
        b"hyphen" => Some('-'),
        b"period" => Some('.'),
        b"slash" => Some('/'),
        b"zero" => Some('0'),
        b"one" => Some('1'),
        b"two" => Some('2'),
        b"three" => Some('3'),
        b"four" => Some('4'),
        b"five" => Some('5'),
        b"six" => Some('6'),
        b"seven" => Some('7'),
        b"eight" => Some('8'),
        b"nine" => Some('9'),
        b"colon" => Some(':'),
        b"semicolon" => Some(';'),
        b"less" => Some('<'),
        b"equal" => Some('='),
        b"greater" => Some('>'),
        b"question" => Some('?'),
        b"at" => Some('@'),
        b"bracketleft" => Some('['),
        b"backslash" => Some('\\'),
        b"bracketright" => Some(']'),
        b"underscore" => Some('_'),
        b"braceleft" => Some('{'),
        b"bar" => Some('|'),
        b"braceright" => Some('}'),
        b"asciitilde" => Some('~'),
        b"copyright" => Some('\u{00A9}'),
        b"registered" => Some('\u{00AE}'),
        b"trademark" => Some('\u{2122}'),
        b"bullet" => Some('\u{2022}'),
        b"endash" => Some('\u{2013}'),
        b"emdash" => Some('\u{2014}'),
        b"quotedblleft" => Some('\u{201C}'),
        b"quotedblright" => Some('\u{201D}'),
        b"quoteleft" => Some('\u{2018}'),
        b"quoteright" => Some('\u{2019}'),
        b"ellipsis" => Some('\u{2026}'),
        b"Euro" => Some('\u{20AC}'),
        b"minus" => Some('\u{2212}'),
        b"multiply" => Some('\u{00D7}'),
        b"divide" => Some('\u{00F7}'),
        b"degree" => Some('\u{00B0}'),
        b"plusminus" => Some('\u{00B1}'),
        b"fi" => Some('\u{FB01}'),
        b"fl" => Some('\u{FB02}'),
        [c] if c.is_ascii_graphic() => Some(*c as char),
        _ => None,
    }
}

fn parse_charset_chars(raw: &[u8]) -> HashSet<char> {
    let mut set = HashSet::new();
    for part in raw.split(|&b| b == b'/') {
        if part.is_empty() {
            continue;
        }
        let trimmed: Vec<u8> = part
            .iter()
            .copied()
            .take_while(|b| !b.is_ascii_whitespace())
            .collect();
        if let Some(ch) = glyph_name_to_char(&trimmed) {
            set.insert(ch);
        }
    }
    set
}

/// Checks whether a page's PDF font dictionary (matching `raw_font_name`) contains
/// glyphs for every character in `text`, inspecting `/Widths` and `/FontDescriptor /CharSet`.
///
/// Returns `Some(missing)` when subset coverage info is available (Type1/CFF/TrueType),
/// or `None` if the font could not be inspected.
pub fn check_page_font_missing_chars(
    pdf_bytes: &[u8],
    page_index: usize,
    raw_font_name: &str,
    text: &str,
) -> Option<Vec<char>> {
    let doc = Document::load_mem(pdf_bytes).ok()?;
    let page_id = *doc.get_pages().values().nth(page_index)?;
    let resources = read_inherited_resources(&doc, page_id);
    let (encodings, base_fonts) = build_font_encodings(&doc, &resources);
    let target = raw_font_name.trim().trim_start_matches('/').to_ascii_lowercase();
    for (res_name, bf) in &base_fonts {
        let bf_clean = bf.trim().trim_start_matches('/').to_ascii_lowercase();
        let matches = bf_clean == target
            || bf_clean.ends_with(&format!("+{target}"))
            || target.ends_with(&format!("+{bf_clean}"));
        if matches
            && let Some(enc) = encodings.get(res_name)
            && enc.available_chars.is_some()
        {
            return Some(enc.missing_chars(text));
        }
    }
    None
}

fn normalize_match_text(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn compact_match_text(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn obj_num(obj: &Object) -> f32 {
    match obj {
        Object::Real(v) => *v as f32,
        Object::Integer(v) => *v as f32,
        _ => 0.0,
    }
}

fn f_obj(v: f32) -> Object {
    Object::Real(v as f64)
}

#[derive(Clone)]
struct WalkState {
    ctm: AffineMatrix,
    tf_name: Vec<u8>,
    tf_size: f32,
    leading: f32,
}

impl Default for WalkState {
    fn default() -> Self {
        Self {
            ctm: AffineMatrix::IDENTITY,
            tf_name: Vec::new(),
            tf_size: 12.0,
            leading: 12.0,
        }
    }
}

struct ScannedTextOp {
    op_index: usize,
    decoded: String,
    origin_pt: Point2D,
    font_name: Vec<u8>,
}

struct ScannedImageOp {
    op_index: usize,
    bounds_pt: PdfRectPt,
}

struct ScannedFormOp {
    op_index: usize,
    name: Vec<u8>,
    bounds_pt: PdfRectPt,
}

fn read_inherited_resources(doc: &Document, page_id: ObjectId) -> Dictionary {
    let mut cur = Some(page_id);
    while let Some(id) = cur {
        let Ok(dict) = doc.get_dictionary(id) else {
            break;
        };
        if let Ok(res_obj) = dict.get(b"Resources") {
            match res_obj {
                Object::Dictionary(d) => return d.clone(),
                Object::Reference(rid) => {
                    if let Ok(d) = doc.get_dictionary(*rid) {
                        return d.clone();
                    }
                }
                _ => {}
            }
        }
        cur = dict
            .get(b"Parent")
            .ok()
            .and_then(|p| p.as_reference().ok());
    }
    Dictionary::new()
}

fn resolve_subdict(doc: &Document, resources: &Dictionary, key: &[u8]) -> Dictionary {
    let Ok(obj) = resources.get(key) else {
        return Dictionary::new();
    };
    match obj {
        Object::Dictionary(d) => d.clone(),
        Object::Reference(rid) => doc.get_dictionary(*rid).cloned().unwrap_or_default(),
        _ => Dictionary::new(),
    }
}

fn build_font_encodings(
    doc: &Document,
    resources: &Dictionary,
) -> (HashMap<Vec<u8>, FontEncodingMap>, HashMap<Vec<u8>, String>) {
    let mut encodings = HashMap::new();
    let mut base_fonts = HashMap::new();
    let fonts = resolve_subdict(doc, resources, b"Font");
    for (name, val) in fonts.iter() {
        let font_dict = match val {
            Object::Dictionary(d) => Some(d),
            Object::Reference(rid) => doc.get_dictionary(*rid).ok(),
            _ => None,
        };
        let Some(fd) = font_dict else {
            continue;
        };
        if let Ok(bf) = fd.get(b"BaseFont").and_then(|o| o.as_name()) {
            base_fonts.insert(name.clone(), String::from_utf8_lossy(bf).into_owned());
        }
        let mut enc = FontEncodingMap::win_ansi();
        let enc_dict = match fd.get(b"Encoding") {
            Ok(Object::Dictionary(d)) => Some(d),
            Ok(Object::Reference(rid)) => doc.get_dictionary(*rid).ok(),
            _ => None,
        };
        if let Some(ed) = enc_dict
            && let Ok(Object::Array(diffs)) = ed.get(b"Differences")
        {
            let mut code: i32 = 0;
            for item in diffs {
                match item {
                    Object::Integer(n) => code = *n as i32,
                    Object::Name(nm) if (0..=255).contains(&code) => {
                        enc.apply_difference(code as u8, nm);
                        code += 1;
                    }
                    _ => {}
                }
            }
        }
        // Detect subsetted Type1/CFF/TrueType missing glyphs via `/Widths` + `/FontDescriptor /CharSet`.
        let mut avail: Option<HashSet<char>> = None;
        if let Ok(first_char) = fd.get(b"FirstChar").and_then(|o| o.as_i64())
            && let Ok(widths_obj) = fd.get(b"Widths")
        {
            let widths = match widths_obj {
                Object::Array(arr) => Some(arr),
                Object::Reference(rid) => doc.get_object(*rid).ok().and_then(|o| o.as_array().ok()),
                _ => None,
            };
            if let Some(arr) = widths {
                let mut wset = HashSet::new();
                for (i, item) in arr.iter().enumerate() {
                    let code = first_char + i as i64;
                    if (0..=255).contains(&code) && obj_num(item) > 0.0
                        && let Some(ch) = enc.decode[code as usize]
                    {
                        wset.insert(ch);
                    }
                }
                avail = Some(wset);
            }
        }
        let desc_dict = match fd.get(b"FontDescriptor") {
            Ok(Object::Dictionary(d)) => Some(d),
            Ok(Object::Reference(rid)) => doc.get_dictionary(*rid).ok(),
            _ => None,
        };
        if let Some(dd) = desc_dict
            && let Ok(charset_obj) = dd.get(b"CharSet")
        {
            let raw_cs = match charset_obj {
                Object::String(b, _) => Some(b.as_slice()),
                _ => None,
            };
            if let Some(cs_bytes) = raw_cs {
                let cs_set = parse_charset_chars(cs_bytes);
                if !cs_set.is_empty() {
                    avail = Some(match avail {
                        Some(wset) => wset.intersection(&cs_set).copied().collect(),
                        None => cs_set,
                    });
                }
            }
        }
        enc.available_chars = avail;
        encodings.insert(name.clone(), enc);
    }
    (encodings, base_fonts)
}

fn collect_xobject_kinds(
    doc: &Document,
    resources: &Dictionary,
) -> (HashSet<Vec<u8>>, HashMap<Vec<u8>, PdfRectPt>) {
    let mut images = HashSet::new();
    let mut forms = HashMap::new();
    let xobjs = resolve_subdict(doc, resources, b"XObject");
    for (name, val) in xobjs.iter() {
        let dict = match val {
            Object::Stream(s) => Some(&s.dict),
            Object::Reference(rid) => doc.get_object(*rid).ok().and_then(|o| match o {
                Object::Stream(s) => Some(&s.dict),
                _ => None,
            }),
            _ => None,
        };
        let Some(d) = dict else {
            continue;
        };
        match d.get(b"Subtype").and_then(|o| o.as_name()).ok() {
            Some(b"Image") => {
                images.insert(name.clone());
            }
            Some(b"Form") => {
                let bbox = d
                    .get(b"BBox")
                    .ok()
                    .and_then(|o| o.as_array().ok())
                    .filter(|a| a.len() >= 4)
                    .map(|a| {
                        PdfRectPt::new(
                            obj_num(&a[0]),
                            obj_num(&a[1]),
                            obj_num(&a[2]),
                            obj_num(&a[3]),
                        )
                        .normalized()
                    })
                    .unwrap_or_else(|| PdfRectPt::new(0.0, 0.0, 0.0, 0.0));
                forms.insert(name.clone(), bbox);
            }
            _ => {}
        }
    }
    (images, forms)
}

fn extract_raw_bytes_from_text_operand(obj: &Object, out: &mut Vec<u8>) {
    match obj {
        Object::String(bytes, _) => out.extend_from_slice(bytes),
        Object::Array(items) => {
            for item in items {
                match item {
                    Object::String(bytes, _) => out.extend_from_slice(bytes),
                    Object::Integer(n) if *n < -120 => out.push(b' '),
                    Object::Real(n) if *n < -120.0 => out.push(b' '),
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn scan_content_ops(
    ops: &[Operation],
    font_encodings: &HashMap<Vec<u8>, FontEncodingMap>,
    image_names: &HashSet<Vec<u8>>,
    form_bboxes: &HashMap<Vec<u8>, PdfRectPt>,
) -> (Vec<ScannedTextOp>, Vec<ScannedImageOp>, Vec<ScannedFormOp>, i32) {
    let mut stack: Vec<WalkState> = Vec::new();
    let mut state = WalkState::default();
    let mut tm = AffineMatrix::IDENTITY;
    let mut tlm = AffineMatrix::IDENTITY;
    let mut text_ops = Vec::new();
    let mut image_ops = Vec::new();
    let mut form_ops = Vec::new();
    let mut q_depth: i32 = 0;

    for (idx, op) in ops.iter().enumerate() {
        match op.operator.as_str() {
            "q" => {
                stack.push(state.clone());
                q_depth += 1;
            }
            "Q" => {
                if let Some(prev) = stack.pop() {
                    state = prev;
                }
                q_depth = (q_depth - 1).max(0);
            }
            "cm" if op.operands.len() >= 6 => {
                let m = AffineMatrix::new(
                    obj_num(&op.operands[0]),
                    obj_num(&op.operands[1]),
                    obj_num(&op.operands[2]),
                    obj_num(&op.operands[3]),
                    obj_num(&op.operands[4]),
                    obj_num(&op.operands[5]),
                );
                state.ctm = m.then(state.ctm);
            }
            "BT" => {
                tm = AffineMatrix::IDENTITY;
                tlm = AffineMatrix::IDENTITY;
            }
            "Tf" if op.operands.len() >= 2 => {
                if let Ok(nm) = op.operands[0].as_name() {
                    state.tf_name = nm.to_vec();
                }
                state.tf_size = obj_num(&op.operands[1]);
            }
            "TL" if !op.operands.is_empty() => {
                state.leading = obj_num(&op.operands[0]);
            }
            "Tm" if op.operands.len() >= 6 => {
                let m = AffineMatrix::new(
                    obj_num(&op.operands[0]),
                    obj_num(&op.operands[1]),
                    obj_num(&op.operands[2]),
                    obj_num(&op.operands[3]),
                    obj_num(&op.operands[4]),
                    obj_num(&op.operands[5]),
                );
                tm = m;
                tlm = m;
            }
            "Td" if op.operands.len() >= 2 => {
                let tx = obj_num(&op.operands[0]);
                let ty = obj_num(&op.operands[1]);
                tlm = AffineMatrix::new(1.0, 0.0, 0.0, 1.0, tx, ty).then(tlm);
                tm = tlm;
            }
            "TD" if op.operands.len() >= 2 => {
                let tx = obj_num(&op.operands[0]);
                let ty = obj_num(&op.operands[1]);
                state.leading = -ty;
                tlm = AffineMatrix::new(1.0, 0.0, 0.0, 1.0, tx, ty).then(tlm);
                tm = tlm;
            }
            "T*" => {
                tlm = AffineMatrix::new(1.0, 0.0, 0.0, 1.0, 0.0, -state.leading).then(tlm);
                tm = tlm;
            }
            "Tj" | "TJ" | "'" | "\"" => {
                let operand = match op.operator.as_str() {
                    "\"" => op.operands.get(2),
                    _ => op.operands.first(),
                };
                if op.operator == "'" || op.operator == "\"" {
                    tlm = AffineMatrix::new(1.0, 0.0, 0.0, 1.0, 0.0, -state.leading).then(tlm);
                    tm = tlm;
                }
                let mut raw = Vec::new();
                if let Some(o) = operand {
                    extract_raw_bytes_from_text_operand(o, &mut raw);
                }
                let decoded = font_encodings
                    .get(&state.tf_name)
                    .map(|enc| enc.decode_bytes(&raw))
                    .unwrap_or_else(|| {
                        let fallback = FontEncodingMap::win_ansi();
                        fallback.decode_bytes(&raw)
                    });
                let origin = tm.then(state.ctm).transform_point(Point2D::new(0.0, 0.0));
                text_ops.push(ScannedTextOp {
                    op_index: idx,
                    decoded,
                    origin_pt: origin,
                    font_name: state.tf_name.clone(),
                });
            }
            "Do" if !op.operands.is_empty() => {
                if let Ok(nm) = op.operands[0].as_name() {
                    if image_names.contains(nm) {
                        let corners = [
                            state.ctm.transform_point(Point2D::new(0.0, 0.0)),
                            state.ctm.transform_point(Point2D::new(1.0, 0.0)),
                            state.ctm.transform_point(Point2D::new(0.0, 1.0)),
                            state.ctm.transform_point(Point2D::new(1.0, 1.0)),
                        ];
                        let min_x = corners.iter().map(|p| p.x).fold(f32::INFINITY, f32::min);
                        let max_x = corners.iter().map(|p| p.x).fold(f32::NEG_INFINITY, f32::max);
                        let min_y = corners.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
                        let max_y = corners.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max);
                        image_ops.push(ScannedImageOp {
                            op_index: idx,
                            bounds_pt: PdfRectPt::new(min_x, min_y, max_x, max_y),
                        });
                    } else if let Some(bbox) = form_bboxes.get(nm) {
                        let corners = [
                            state.ctm.transform_point(Point2D::new(bbox.left, bbox.bottom)),
                            state.ctm.transform_point(Point2D::new(bbox.right, bbox.bottom)),
                            state.ctm.transform_point(Point2D::new(bbox.left, bbox.top)),
                            state.ctm.transform_point(Point2D::new(bbox.right, bbox.top)),
                        ];
                        let min_x = corners.iter().map(|p| p.x).fold(f32::INFINITY, f32::min);
                        let max_x = corners.iter().map(|p| p.x).fold(f32::NEG_INFINITY, f32::max);
                        let min_y = corners.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
                        let max_y = corners.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max);
                        form_ops.push(ScannedFormOp {
                            op_index: idx,
                            name: nm.to_vec(),
                            bounds_pt: PdfRectPt::new(min_x, min_y, max_x, max_y),
                        });
                    }
                }
            }
            _ => {}
        }
    }

    (text_ops, image_ops, form_ops, q_depth)
}

fn find_matching_form_op<'a>(
    scanned: &'a [ScannedFormOp],
    claimed: &HashSet<usize>,
    target_bounds: PdfRectPt,
) -> Option<&'a ScannedFormOp> {
    if scanned.len() == 1 && !claimed.contains(&scanned[0].op_index) {
        return Some(&scanned[0]);
    }
    let tb = target_bounds.normalized();
    let mut best: Option<(&ScannedFormOp, f32)> = None;
    for item in scanned {
        if claimed.contains(&item.op_index) {
            continue;
        }
        let sb = item.bounds_pt.normalized();
        let err = (sb.left - tb.left).abs()
            + (sb.bottom - tb.bottom).abs()
            + (sb.right - tb.right).abs()
            + (sb.top - tb.top).abs();
        if err <= 20.0 && best.is_none_or(|(_, be)| err < be) {
            best = Some((item, err));
        }
    }
    best.map(|(item, _)| item)
}

fn find_matching_text_op<'a>(
    scanned: &'a [ScannedTextOp],
    claimed: &HashSet<usize>,
    target_text: &str,
    target_baseline: Point2D,
) -> Option<&'a ScannedTextOp> {
    let want_norm = normalize_match_text(target_text);
    let want_compact = compact_match_text(target_text);
    if want_compact.is_empty() {
        return None;
    }

    // Pass 1: exact normalized (or compact) text match near baseline.
    let mut best: Option<(&ScannedTextOp, f32)> = None;
    for item in scanned {
        if claimed.contains(&item.op_index) {
            continue;
        }
        let got_norm = normalize_match_text(&item.decoded);
        let got_compact = compact_match_text(&item.decoded);
        let text_eq = got_norm == want_norm || got_compact == want_compact;
        if !text_eq {
            continue;
        }
        let dx = item.origin_pt.x - target_baseline.x;
        let dy = item.origin_pt.y - target_baseline.y;
        let dist = (dx * dx + dy * dy).sqrt();
        if dist <= 36.0 && best.is_none_or(|(_, bd)| dist < bd) {
            best = Some((item, dist));
        }
    }
    if let Some((item, _)) = best {
        return Some(item);
    }

    // Pass 2: unique text match anywhere on the page.
    let matches: Vec<&ScannedTextOp> = scanned
        .iter()
        .filter(|item| {
            !claimed.contains(&item.op_index)
                && (normalize_match_text(&item.decoded) == want_norm
                    || compact_match_text(&item.decoded) == want_compact)
        })
        .collect();
    if matches.len() == 1 {
        return Some(matches[0]);
    }
    None
}

fn find_matching_image_op<'a>(
    scanned: &'a [ScannedImageOp],
    claimed: &HashSet<usize>,
    target_bounds: PdfRectPt,
) -> Option<&'a ScannedImageOp> {
    let tb = target_bounds.normalized();
    let mut best: Option<(&ScannedImageOp, f32)> = None;
    for item in scanned {
        if claimed.contains(&item.op_index) {
            continue;
        }
        let sb = item.bounds_pt.normalized();
        let err = (sb.left - tb.left).abs()
            + (sb.bottom - tb.bottom).abs()
            + (sb.right - tb.right).abs()
            + (sb.top - tb.top).abs();
        if err <= 12.0 && best.is_none_or(|(_, be)| err < be) {
            best = Some((item, err));
        }
    }
    best.map(|(item, _)| item)
}

fn blank_text_op(op: &Operation) -> Operation {
    match op.operator.as_str() {
        "'" => Operation::new("T*", vec![]),
        "\"" => Operation::new("T*", vec![]),
        _ => Operation::new("Tj", vec![Object::String(vec![], StringFormat::Literal)]),
    }
}

fn sanitize_string_obj(obj: &mut Object) {
    match obj {
        Object::String(bytes, fmt) => {
            if bytes.iter().any(|&b| b < 0x20 || b == 0x7F || b > 0x7E) {
                *fmt = StringFormat::Hexadecimal;
            }
        }
        Object::Array(items) => {
            for item in items {
                sanitize_string_obj(item);
            }
        }
        _ => {}
    }
}

fn sanitize_binary_pdf_strings(ops: &mut [Operation]) {
    for op in ops {
        for operand in &mut op.operands {
            sanitize_string_obj(operand);
        }
    }
}

fn encode_rgba_xobject(doc: &mut Document, rgba: &RgbaImage, opacity: f32) -> ObjectId {
    let (w, h) = rgba.dimensions();
    let clamped_op = opacity.clamp(0.0, 1.0);
    let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
    let mut alpha = Vec::with_capacity((w as usize) * (h as usize));
    let mut has_alpha = false;
    for px in rgba.pixels() {
        rgb.push(px[0]);
        rgb.push(px[1]);
        rgb.push(px[2]);
        let a = ((px[3] as f32) * clamped_op).round().clamp(0.0, 255.0) as u8;
        if a < 255 {
            has_alpha = true;
        }
        alpha.push(a);
    }

    let smask_id = if has_alpha {
        let mut smask_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => w as i64,
                "Height" => h as i64,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8i64,
            },
            alpha,
        );
        let _ = smask_stream.compress();
        Some(doc.add_object(Object::Stream(smask_stream)))
    } else {
        None
    };

    let mut img_dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => w as i64,
        "Height" => h as i64,
        "ColorSpace" => "DeviceRGB",
        "BitsPerComponent" => 8i64,
    };
    if let Some(sid) = smask_id {
        img_dict.set("SMask", Object::Reference(sid));
    }
    let mut img_stream = Stream::new(img_dict, rgb);
    let _ = img_stream.compress();
    doc.add_object(Object::Stream(img_stream))
}

fn std14_name_for_style(style: &TextStyle) -> &'static str {
    let lower = style.font_family.to_ascii_lowercase();
    let is_mono = lower.contains("courier") || lower.contains("consolas") || lower.contains("mono");
    let is_serif = lower.contains("times")
        || lower.contains("georgia")
        || lower.contains("garamond")
        || lower.contains("serif")
        || lower.contains("cambria")
        || lower.contains("palatino");
    match (is_mono, is_serif, style.bold, style.italic) {
        (true, _, false, false) => "Courier",
        (true, _, true, false) => "Courier-Bold",
        (true, _, false, true) => "Courier-Oblique",
        (true, _, true, true) => "Courier-BoldOblique",
        (false, true, false, false) => "Times-Roman",
        (false, true, true, false) => "Times-Bold",
        (false, true, false, true) => "Times-Italic",
        (false, true, true, true) => "Times-BoldItalic",
        (false, false, false, false) => "Helvetica",
        (false, false, true, false) => "Helvetica-Bold",
        (false, false, false, true) => "Helvetica-Oblique",
        (false, false, true, true) => "Helvetica-BoldOblique",
    }
}

fn ensure_unique_key(dict: &Dictionary, prefix: &str, counter: &mut usize) -> Vec<u8> {
    loop {
        let key = format!("{prefix}{}", *counter).into_bytes();
        *counter += 1;
        if !dict.has(&key) {
            return key;
        }
    }
}

fn find_matching_existing_font_resource(
    base_fonts: &HashMap<Vec<u8>, String>,
    font_encodings: &HashMap<Vec<u8>, FontEncodingMap>,
    style: &TextStyle,
    text: &str,
) -> Option<(Vec<u8>, Vec<u8>)> {
    let target_norm = style
        .font_family
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    if target_norm.is_empty() {
        return None;
    }
    for (res_name, raw_bf) in base_fonts {
        let stripped = raw_bf
            .split_once('+')
            .filter(|(p, _)| p.len() == 6 && p.bytes().all(|b| b.is_ascii_uppercase()))
            .map(|(_, r)| r)
            .unwrap_or(raw_bf.as_str());
        let bf_lower = stripped.to_ascii_lowercase();
        let bf_alnum = bf_lower
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>();
        let family_matches = bf_alnum.starts_with(&target_norm) || bf_alnum.contains(&target_norm);
        if !family_matches {
            continue;
        }
        let bf_bold = bf_lower.contains("bold") || bf_lower.contains("black") || bf_lower.contains("heavy");
        let bf_italic = bf_lower.contains("italic") || bf_lower.contains("oblique") || bf_lower.ends_with("it");
        if bf_bold == style.bold && bf_italic == style.italic
            && let Some(enc) = font_encodings.get(res_name)
            && let Some(encoded) = enc.encode_str(text)
        {
            return Some((res_name.clone(), encoded));
        }
    }
    None
}

fn append_text_overlay_ops(
    overlay_ops: &mut Vec<Operation>,
    doc: &mut Document,
    font_dict: &mut Dictionary,
    gs_dict: &mut Dictionary,
    font_counter: &mut usize,
    gs_counter: &mut usize,
    base_fonts: &HashMap<Vec<u8>, String>,
    font_encodings: &HashMap<Vec<u8>, FontEncodingMap>,
    text: &str,
    style: &TextStyle,
    baseline_pt: Point2D,
    bounds_pt: PdfRectPt,
    line_height_pt: f32,
    rotation_deg: f32,
    aspect_x: f32,
    opacity: f32,
) -> Result<(), String> {
    let win_ansi = FontEncodingMap::win_ansi();
    let lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.trim_end_matches('\r'))
        .collect();
    let font_size = style.font_size_pt.max(1.0);
    let safe_line_h = if line_height_pt.is_finite() && line_height_pt > font_size * 0.5 {
        line_height_pt
    } else {
        font_size * 1.25
    };
    let rad = rotation_deg.to_radians();
    let (sin_r, cos_r) = rad.sin_cos();
    let ax = if aspect_x.is_finite() && aspect_x > 0.2 {
        aspect_x.clamp(0.5, 2.0)
    } else {
        1.0
    };
    let alpha = ((style.color_rgba[3] as f32 / 255.0) * opacity.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    let r = style.color_rgba[0] as f32 / 255.0;
    let g = style.color_rgba[1] as f32 / 255.0;
    let b = style.color_rgba[2] as f32 / 255.0;

    let mut cached_std14: Option<Vec<u8>> = None;

    for (line_idx, line) in lines.iter().enumerate() {
        if line.is_empty() && lines.len() > 1 {
            continue;
        }
        let (font_res, encoded) = if let Some(pair) =
            find_matching_existing_font_resource(base_fonts, font_encodings, style, line)
        {
            pair
        } else {
            let encoded = win_ansi
                .encode_str(line)
                .ok_or_else(|| "Text contains characters outside WinAnsi encoding".to_string())?;
            let res = if let Some(existing) = cached_std14.clone() {
                existing
            } else {
                let fid = doc.add_object(Object::Dictionary(dictionary! {
                    "Type" => "Font",
                    "Subtype" => "Type1",
                    "BaseFont" => std14_name_for_style(style),
                    "Encoding" => "WinAnsiEncoding",
                }));
                let key = ensure_unique_key(font_dict, "REFont", font_counter);
                font_dict.set(key.clone(), Object::Reference(fid));
                cached_std14 = Some(key.clone());
                key
            };
            (res, encoded)
        };

        let line_w = estimate_text_width_pt(line, font_size, style.bold);
        let x0 = compute_aligned_line_x(baseline_pt.x, bounds_pt.width(), line_w, style.align);
        let dx = x0 - baseline_pt.x;
        let dy = -(line_idx as f32) * safe_line_h;
        let tx = baseline_pt.x + dx * cos_r - dy * sin_r;
        let ty = baseline_pt.y + dx * sin_r + dy * cos_r;

        overlay_ops.push(Operation::new("q", vec![]));
        if alpha < 0.999 {
            let gid = doc.add_object(Object::Dictionary(dictionary! {
                "Type" => "ExtGState",
                "ca" => f_obj(alpha),
                "CA" => f_obj(alpha),
            }));
            let gs_key = ensure_unique_key(gs_dict, "REGS", gs_counter);
            gs_dict.set(gs_key.clone(), Object::Reference(gid));
            overlay_ops.push(Operation::new("gs", vec![Object::Name(gs_key)]));
        }
        overlay_ops.push(Operation::new("rg", vec![f_obj(r), f_obj(g), f_obj(b)]));
        overlay_ops.push(Operation::new("BT", vec![]));
        overlay_ops.push(Operation::new(
            "Tf",
            vec![Object::Name(font_res), f_obj(font_size)],
        ));
        overlay_ops.push(Operation::new("Tr", vec![Object::Integer(0)]));
        overlay_ops.push(Operation::new("Tw", vec![Object::Integer(0)]));
        overlay_ops.push(Operation::new("Tc", vec![Object::Integer(0)]));
        overlay_ops.push(Operation::new(
            "Tm",
            vec![
                f_obj(cos_r * ax),
                f_obj(sin_r * ax),
                f_obj(-sin_r),
                f_obj(cos_r),
                f_obj(tx),
                f_obj(ty),
            ],
        ));
        overlay_ops.push(Operation::new(
            "Tj",
            vec![Object::String(encoded, StringFormat::Literal)],
        ));
        overlay_ops.push(Operation::new("ET", vec![]));
        overlay_ops.push(Operation::new("Q", vec![]));
    }
    Ok(())
}

/// Applies all surgical [`PageStreamPatch`] entries directly onto `source_bytes`
/// using `lopdf`, never invoking PDFium's `FPDFPage_GenerateContent`.
///
/// Returns `Err(reason)` if a requested edit cannot be matched safely or needs
/// non-WinAnsi Unicode font embedding so the caller can decide whether to fall back.
pub fn apply_stream_patches(
    source_bytes: &[u8],
    patches: &[PageStreamPatch],
) -> Result<StreamPatchOutcome, String> {
    if patches.is_empty() || patches.iter().all(|p| p.ops.is_empty()) {
        return Ok(StreamPatchOutcome {
            bytes: source_bytes.to_vec(),
        });
    }

    let mut doc = Document::load_mem(source_bytes)
        .map_err(|e| format!("Failed to parse source PDF for lossless patch: {e}"))?;
    let page_ids: Vec<ObjectId> = doc.get_pages().into_values().collect();

    for patch in patches {
        if patch.ops.is_empty() {
            continue;
        }
        let Some(&page_id) = page_ids.get(patch.page_index) else {
            return Err(format!("Page {} out of range", patch.page_index + 1));
        };

        let mut resources = read_inherited_resources(&doc, page_id);
        let (font_encodings, base_fonts) = build_font_encodings(&doc, &resources);
        let (image_names, form_bboxes) = collect_xobject_kinds(&doc, &resources);
        let mut xobj_dict = resolve_subdict(&doc, &resources, b"XObject");
        let mut font_dict = resolve_subdict(&doc, &resources, b"Font");
        let mut gs_dict = resolve_subdict(&doc, &resources, b"ExtGState");
        let mut xobj_counter = 0usize;
        let mut font_counter = 0usize;
        let mut gs_counter = 0usize;
        let mut res_dirty = false;

        let raw_content = doc.get_page_content(page_id);
        let mut decoded = Content::decode(&raw_content).map_err(|e| {
            format!(
                "Failed to decode page {} content stream: {e}",
                patch.page_index + 1
            )
        })?;
        let (scanned_text, scanned_images, scanned_forms, final_q_depth) =
            scan_content_ops(&decoded.operations, &font_encodings, &image_names, &form_bboxes);

        let mut claimed_ops: HashSet<usize> = HashSet::new();
        let mut expanded_ops: HashMap<usize, Vec<Operation>> = HashMap::new();
        let mut overlay_ops: Vec<Operation> = Vec::new();
        let mut modified_original = false;

        for op in &patch.ops {
            match op {
                PagePatchOp::DeleteOriginalText { orig } => {
                    let Some(orig_text) = orig.text.as_deref() else {
                        return Err("Original text missing fingerprint".to_string());
                    };
                    let Some(matched) = find_matching_text_op(
                        &scanned_text,
                        &claimed_ops,
                        orig_text,
                        orig.baseline_pt,
                    ) else {
                        return Err(format!(
                            "Could not uniquely locate original text `{orig_text}` on page {}",
                            patch.page_index + 1
                        ));
                    };
                    claimed_ops.insert(matched.op_index);
                    decoded.operations[matched.op_index] =
                        blank_text_op(&decoded.operations[matched.op_index]);
                    modified_original = true;
                }
                PagePatchOp::ReplaceText {
                    orig,
                    new_text,
                    style,
                    baseline_pt,
                    matrix,
                    rotation_deg,
                    aspect_x,
                    opacity,
                    preserve_original_font,
                    use_in_place_style,
                } => {
                    let Some(orig_text) = orig.text.as_deref() else {
                        return Err("Original text missing fingerprint".to_string());
                    };
                    let Some(matched) = find_matching_text_op(
                        &scanned_text,
                        &claimed_ops,
                        orig_text,
                        orig.baseline_pt,
                    ) else {
                        return Err(format!(
                            "Could not uniquely locate text `{orig_text}` on page {}",
                            patch.page_index + 1
                        ));
                    };
                    claimed_ops.insert(matched.op_index);

                    let single_line = !new_text.contains('\n') && !new_text.contains('\r');
                    let in_place_encoded = if *preserve_original_font
                        && *use_in_place_style
                        && single_line
                    {
                        font_encodings
                            .get(&matched.font_name)
                            .and_then(|enc| enc.encode_str(new_text))
                    } else {
                        None
                    };

                    if let Some(encoded) = in_place_encoded
                        && matches!(
                            decoded.operations[matched.op_index].operator.as_str(),
                            "Tj" | "TJ"
                        )
                    {
                        // Surgical single-operator swap: keeps EXACT font, Tm, Tw, Tc, Tr,
                        // k/K, gs, q/Q, W n, and /OC BMC/EMC completely untouched!
                        decoded.operations[matched.op_index] = Operation::new(
                            "Tj",
                            vec![Object::String(encoded, StringFormat::Literal)],
                        );
                        modified_original = true;
                    } else {
                        // Blank the original operator (preserving sibling Td/Tm cursor moves)
                        // and render replacement cleanly inside an isolated `q ... Q` envelope.
                        decoded.operations[matched.op_index] =
                            blank_text_op(&decoded.operations[matched.op_index]);
                        modified_original = true;
                        let bounds = PdfRectPt::new(
                            baseline_pt.x,
                            baseline_pt.y - style.font_size_pt * 0.25,
                            baseline_pt.x + estimate_text_width_pt(new_text, style.font_size_pt, style.bold),
                            baseline_pt.y + style.font_size_pt,
                        );
                        let _ = matrix;
                        append_text_overlay_ops(
                            &mut overlay_ops,
                            &mut doc,
                            &mut font_dict,
                            &mut gs_dict,
                            &mut font_counter,
                            &mut gs_counter,
                            &base_fonts,
                            &font_encodings,
                            new_text,
                            style,
                            *baseline_pt,
                            bounds,
                            style.font_size_pt * 1.25,
                            *rotation_deg,
                            *aspect_x,
                            *opacity,
                        )?;
                        res_dirty = true;
                    }
                }
                PagePatchOp::DeleteOriginalImage { orig } => {
                    let Some(matched) =
                        find_matching_image_op(&scanned_images, &claimed_ops, orig.bounds_pt)
                    else {
                        return Err(format!(
                            "Could not uniquely locate original image on page {}",
                            patch.page_index + 1
                        ));
                    };
                    claimed_ops.insert(matched.op_index);
                    // Replace `Do` with a no-op comment-free empty save/restore pair (`q`/`Q`)
                    // or remove the `Do` operator directly. Keeping `q`/`Q` empty preserves indices.
                    decoded.operations[matched.op_index] = Operation::new("n", vec![]);
                    modified_original = true;
                }
                PagePatchOp::DeleteOriginalForm { orig } => {
                    let Some(matched) =
                        find_matching_form_op(&scanned_forms, &claimed_ops, orig.bounds_pt)
                    else {
                        return Err(format!(
                            "Could not uniquely locate original Form XObject on page {}",
                            patch.page_index + 1
                        ));
                    };
                    claimed_ops.insert(matched.op_index);
                    decoded.operations[matched.op_index] = Operation::new("n", vec![]);
                    modified_original = true;
                }
                PagePatchOp::TransformOriginalForm { orig, delta_matrix } => {
                    let Some(matched) =
                        find_matching_form_op(&scanned_forms, &claimed_ops, orig.bounds_pt)
                    else {
                        return Err(format!(
                            "Could not uniquely locate original Form XObject on page {}",
                            patch.page_index + 1
                        ));
                    };
                    claimed_ops.insert(matched.op_index);
                    expanded_ops.insert(
                        matched.op_index,
                        vec![
                            Operation::new("q", vec![]),
                            Operation::new(
                                "cm",
                                vec![
                                    f_obj(delta_matrix.a),
                                    f_obj(delta_matrix.b),
                                    f_obj(delta_matrix.c),
                                    f_obj(delta_matrix.d),
                                    f_obj(delta_matrix.e),
                                    f_obj(delta_matrix.f),
                                ],
                            ),
                            Operation::new("Do", vec![Object::Name(matched.name.clone())]),
                            Operation::new("Q", vec![]),
                        ],
                    );
                    modified_original = true;
                }
                PagePatchOp::AppendImage {
                    matrix,
                    rgba,
                    opacity,
                } => {
                    let img_id = encode_rgba_xobject(&mut doc, rgba, *opacity);
                    let key = ensure_unique_key(&xobj_dict, "REImg", &mut xobj_counter);
                    xobj_dict.set(key.clone(), Object::Reference(img_id));
                    res_dirty = true;
                    overlay_ops.push(Operation::new("q", vec![]));
                    overlay_ops.push(Operation::new(
                        "cm",
                        vec![
                            f_obj(matrix.a),
                            f_obj(matrix.b),
                            f_obj(matrix.c),
                            f_obj(matrix.d),
                            f_obj(matrix.e),
                            f_obj(matrix.f),
                        ],
                    ));
                    overlay_ops.push(Operation::new("Do", vec![Object::Name(key)]));
                    overlay_ops.push(Operation::new("Q", vec![]));
                }
                PagePatchOp::AppendText {
                    text,
                    style,
                    matrix,
                    baseline_pt,
                    bounds_pt,
                    line_height_pt,
                    rotation_deg,
                    aspect_x,
                    opacity,
                } => {
                    let _ = matrix;
                    append_text_overlay_ops(
                        &mut overlay_ops,
                        &mut doc,
                        &mut font_dict,
                        &mut gs_dict,
                        &mut font_counter,
                        &mut gs_counter,
                        &base_fonts,
                        &font_encodings,
                        text,
                        style,
                        *baseline_pt,
                        *bounds_pt,
                        *line_height_pt,
                        *rotation_deg,
                        *aspect_x,
                        *opacity,
                    )?;
                    res_dirty = true;
                }
            }
        }

        if !modified_original && overlay_ops.is_empty() {
            continue;
        }

        let patched_ops = if expanded_ops.is_empty() {
            decoded.operations
        } else {
            let mut out = Vec::with_capacity(decoded.operations.len() + expanded_ops.len() * 3);
            for (idx, op) in decoded.operations.into_iter().enumerate() {
                if let Some(repl) = expanded_ops.remove(&idx) {
                    out.extend(repl);
                } else {
                    out.push(op);
                }
            }
            out
        };

        let mut final_ops = if overlay_ops.is_empty() {
            patched_ops
        } else {
            let mut combined = Vec::with_capacity(patched_ops.len() + overlay_ops.len() + 4);
            combined.push(Operation::new("q", vec![]));
            combined.extend(patched_ops);
            for _ in 0..=final_q_depth.max(0) {
                combined.push(Operation::new("Q", vec![]));
            }
            combined.extend(overlay_ops);
            combined
        };
        sanitize_binary_pdf_strings(&mut final_ops);

        let encoded = Content {
            operations: final_ops,
        }
        .encode()
        .map_err(|e| format!("Failed to encode patched stream on page {}: {e}", patch.page_index + 1))?;

        let mut stream = Stream::new(dictionary! {}, encoded);
        let _ = stream.compress();
        let stream_id = doc.add_object(Object::Stream(stream));

        if res_dirty {
            if !xobj_dict.is_empty() {
                resources.set("XObject", Object::Dictionary(xobj_dict));
            }
            if !font_dict.is_empty() {
                resources.set("Font", Object::Dictionary(font_dict));
            }
            if !gs_dict.is_empty() {
                resources.set("ExtGState", Object::Dictionary(gs_dict));
            }
        }

        if let Ok(page_dict) = doc.get_dictionary_mut(page_id) {
            page_dict.set("Contents", Object::Reference(stream_id));
            if res_dirty {
                page_dict.set("Resources", Object::Dictionary(resources));
            }
        }
    }

    let mut out = Vec::with_capacity(source_bytes.len());
    doc.save_to(&mut out)
        .map_err(|e| CoreError::DocumentSave {
            path: "stream_patch".into(),
            reason: e.to_string(),
        })
        .map_err(|e| e.to_string())?;
    Ok(StreamPatchOutcome { bytes: out })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::generate_standard_sample_pdf;

    #[test]
    fn win_ansi_encodes_ascii_euro_and_copyright() {
        let enc = FontEncodingMap::win_ansi();
        assert_eq!(enc.encode_str("Friday 8 May 2028"), Some(b"Friday 8 May 2028".to_vec()));
        assert_eq!(enc.encode_str("©2028 €5"), Some(vec![0xA9, b'2', b'0', b'2', b'8', b' ', 0x80, b'5']));
        assert_eq!(enc.decode_bytes(&[0xA9, b'2', b'0', b'2', b'8']), "©2028");
    }

    #[test]
    fn patches_text_in_place_and_appends_image_with_balanced_q_depth() {
        let src = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let img = Arc::new(RgbaImage::from_pixel(4, 4, image::Rgba([193, 95, 60, 180])));
        let patch = PageStreamPatch {
            page_index: 0,
            ops: vec![
                PagePatchOp::AppendImage {
                    matrix: AffineMatrix::new(50.0, 0.0, 0.0, 50.0, 20.0, 700.0),
                    rgba: img,
                    opacity: 1.0,
                },
                PagePatchOp::AppendText {
                    text: "Patched Overlay".to_string(),
                    style: TextStyle::default(),
                    matrix: AffineMatrix::IDENTITY,
                    baseline_pt: Point2D::new(72.0, 500.0),
                    bounds_pt: PdfRectPt::new(72.0, 496.0, 200.0, 512.0),
                    line_height_pt: 15.0,
                    rotation_deg: 0.0,
                    aspect_x: 1.0,
                    opacity: 1.0,
                },
            ],
        };
        let out = apply_stream_patches(&src, &[patch]).unwrap_or_else(|e| panic!("{e}"));
        let doc = Document::load_mem(&out.bytes).unwrap_or_else(|e| panic!("{e}"));
        let p0 = *doc.get_pages().values().next().unwrap_or_else(|| panic!("no page"));
        let content = Content::decode(&doc.get_page_content(p0)).unwrap_or_else(|e| panic!("{e}"));
        let mut q = 0i32;
        for op in &content.operations {
            match op.operator.as_str() {
                "q" => q += 1,
                "Q" => q -= 1,
                _ => {}
            }
            assert!(q >= 0, "q depth dropped below zero");
        }
        assert_eq!(q, 0, "q/Q must end balanced");
        let text = doc.extract_text(&[1]).unwrap_or_default();
        assert!(text.contains("Patched Overlay"), "missing appended overlay text: {text:?}");
    }

    #[test]
    fn preserves_cmyk_oc_clip_and_kerning_on_in_place_text_replace() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica-Bold",
            "Encoding" => "WinAnsiEncoding",
        }));
        let res_id = doc.add_object(Object::Dictionary(dictionary! {
            "Font" => dictionary! { "T1_4" => font_id },
        }));
        let stream_data = b"/OC BMC\n\
            q 10 10 575 822 re W n\n\
            0 0 0 0.4 k 100 600 120 30 re f\n\
            0 0 0 0 k BT /T1_4 18 Tf 110 610 Td (WMA11/01) Tj ET\n\
            0 0 0 1 k BT /T1_4 20 Tf 1 0 0 1 110 700 Tm [(F)20 (rida)12 (y 8 M)-3 (a)12 (y 2026)]TJ ET\n\
            BT /T1_4 12 Tf 1 Tr 110 660 Td (\\037\\036\\035) Tj ET\n\
            Q\nEMC\n";
        let content_id = doc.add_object(Stream::new(dictionary! {}, stream_data.to_vec()));
        let page_id = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => res_id,
            "Contents" => content_id,
        }));
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let cat_id = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        }));
        doc.trailer.set("Root", cat_id);
        let mut src = Vec::new();
        doc.save_to(&mut src).unwrap_or_else(|e| panic!("{e}"));

        let orig = OriginalObjMeta {
            orig_index: 1,
            kind: PageObjectKind::Text,
            matrix: AffineMatrix::new(1.0, 0.0, 0.0, 1.0, 110.0, 700.0),
            bounds_pt: PdfRectPt::new(110.0, 696.0, 290.0, 718.0),
            text: Some("Friday 8 May 2026".to_string()),
            raw_font_name: Some("Helvetica-Bold".to_string()),
            font_size_pt: 20.0,
            color_rgba: [0, 0, 0, 255],
            bold: true,
            italic: false,
            baseline_pt: Point2D::new(110.0, 700.0),
            opacity: 1.0,
        };
        let img = Arc::new(RgbaImage::from_pixel(4, 4, image::Rgba([20, 40, 200, 255])));
        let patch = PageStreamPatch {
            page_index: 0,
            ops: vec![
                PagePatchOp::ReplaceText {
                    orig,
                    new_text: "Friday 8 May 2028".to_string(),
                    style: TextStyle {
                        font_family: "Helvetica".to_string(),
                        font_size_pt: 20.0,
                        color_rgba: [0, 0, 0, 255],
                        bold: true,
                        italic: false,
                        align: crate::text::TextAlign::Left,
                    },
                    baseline_pt: Point2D::new(110.0, 700.0),
                    matrix: AffineMatrix::new(1.0, 0.0, 0.0, 1.0, 110.0, 700.0),
                    rotation_deg: 0.0,
                    aspect_x: 1.0,
                    opacity: 1.0,
                    preserve_original_font: true,
                    use_in_place_style: true,
                },
                PagePatchOp::AppendImage {
                    matrix: AffineMatrix::new(80.0, 0.0, 0.0, 80.0, 25.0, 720.0),
                    rgba: img,
                    opacity: 1.0,
                },
            ],
        };

        let out = apply_stream_patches(&src, &[patch]).unwrap_or_else(|e| panic!("{e}"));
        let reloaded = Document::load_mem(&out.bytes).unwrap_or_else(|e| panic!("{e}"));
        let p0 = *reloaded.get_pages().values().next().unwrap_or_else(|| panic!("no page"));
        let decoded = Content::decode(&reloaded.get_page_content(p0)).unwrap_or_else(|e| panic!("{e}"));
        let mut q = 0i32;
        let mut has_cmyk_white = false;
        let mut has_oc_bmc = false;
        let mut has_hex_binary = false;
        for op in &decoded.operations {
            match op.operator.as_str() {
                "q" => q += 1,
                "Q" => q -= 1,
                "BMC" => has_oc_bmc = true,
                "k" if op.operands.len() == 4
                    && obj_num(&op.operands[3]) == 0.0 =>
                {
                    has_cmyk_white = true;
                }
                "Tj" => {
                    if let Some(Object::String(b, StringFormat::Hexadecimal)) = op.operands.first()
                        && b == b"\x1f\x1e\x1d"
                    {
                        has_hex_binary = true;
                    }
                }
                _ => {}
            }
            assert!(q >= 0, "q depth dropped below zero");
        }
        assert_eq!(q, 0, "q/Q must end balanced");
        assert!(has_cmyk_white, "CMYK white `0 0 0 0 k` must remain intact");
        assert!(has_oc_bmc, "`/OC BMC` must remain intact");
        assert!(has_hex_binary, "binary control glyphs must be hex-encoded for PDF parser safety");
        let extracted = reloaded.extract_text(&[1]).unwrap_or_default();
        assert!(extracted.contains("Friday 8 May 2028"), "updated text missing: {extracted:?}");
        assert!(extracted.contains("WMA11/01"), "neighboring text missing: {extracted:?}");
    }

    #[test]
    fn detects_missing_subset_glyph_via_widths_and_charset() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let desc_id = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "MGUAYV+MyriadPro-Bold",
            "CharSet" => Object::String(b"/F/M/a/d/e/i/n/r/space/u/y/zero/one/two/six/eight/nine".to_vec(), StringFormat::Literal),
        }));
        let mut widths = vec![Object::Integer(0); 90];
        for ch in [' ', '0', '1', '2', '6', '8', '9', 'F', 'M', 'a', 'd', 'e', 'i', 'n', 'r', 'u', 'y'] {
            widths[(ch as usize) - 32] = Object::Integer(520);
        }
        let font_id = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "MGUAYV+MyriadPro-Bold",
            "Encoding" => "WinAnsiEncoding",
            "FirstChar" => 32i64,
            "LastChar" => 121i64,
            "Widths" => Object::Array(widths),
            "FontDescriptor" => desc_id,
        }));
        let res_id = doc.add_object(Object::Dictionary(dictionary! {
            "Font" => dictionary! { "T1_4" => font_id },
        }));
        let content_id = doc.add_object(Stream::new(dictionary! {}, b"BT /T1_4 20 Tf 100 700 Td (Friday 8 May 2026) Tj ET\n".to_vec()));
        let page_id = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => res_id,
            "Contents" => content_id,
        }));
        doc.objects.insert(pages_id, Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }));
        let cat_id = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        }));
        doc.trailer.set("Root", cat_id);
        let mut src = Vec::new();
        doc.save_to(&mut src).unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(
            check_page_font_missing_chars(&src, 0, "MGUAYV+MyriadPro-Bold", "Friday 8 May 2028"),
            Some(vec![])
        );
        assert_eq!(
            check_page_font_missing_chars(&src, 0, "MGUAYV+MyriadPro-Bold", "Friday 10 June 2029"),
            Some(vec!['J'])
        );
    }
}
