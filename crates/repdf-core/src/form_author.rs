//! AcroForm field authoring (add/edit/move/delete/clear) and a safe pure-Rust
//! calculated-field expression engine (`SUM`, `AVG`, `MIN`, `MAX`, `+ - * /`).

use crate::coords::PdfRectPt;
use crate::error::CoreError;
use crate::forms::FormFieldKind;
use lopdf::{Dictionary, Document, Object, ObjectId, StringFormat, dictionary};
use std::collections::HashMap;

/// Specification for adding a new interactive AcroForm widget field.
#[derive(Debug, Clone)]
pub struct NewFormFieldSpec {
    pub name: String,
    pub kind: FormFieldKind,
    pub page_index: usize,
    pub rect_pt: PdfRectPt,
    pub default_value: String,
    pub options: Vec<String>,
    pub read_only: bool,
    pub tooltip: String,
    pub calc_formula: String,
}

/// Optional field metadata returned for authoring UI (includes custom formula).
#[derive(Debug, Clone, PartialEq)]
pub struct AuthoredFieldMeta {
    pub name: String,
    pub tooltip: String,
    pub calc_formula: String,
}

fn load_doc(bytes: &[u8]) -> Result<Document, CoreError> {
    Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "form_author".to_string(),
        reason: e.to_string(),
    })
}

fn save_doc(doc: &mut Document) -> Result<Vec<u8>, CoreError> {
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "form_author".into(),
        reason: e.to_string(),
    })?;
    Ok(out)
}

fn encode_text(s: &str) -> Object {
    if s.is_ascii() {
        Object::String(s.as_bytes().to_vec(), StringFormat::Literal)
    } else {
        let mut raw = Vec::with_capacity(2 + s.len() * 2);
        raw.extend_from_slice(&[0xFE, 0xFF]);
        for cu in s.encode_utf16() {
            raw.extend_from_slice(&cu.to_be_bytes());
        }
        Object::String(raw, StringFormat::Hexadecimal)
    }
}

fn decode_text(obj: &Object) -> String {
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

fn ensure_acroform_id(doc: &mut Document) -> Option<ObjectId> {
    let root_id = doc.trailer.get(b"Root").and_then(Object::as_reference).ok()?;
    let existing = doc
        .get_dictionary(root_id)
        .ok()
        .and_then(|c| c.get(b"AcroForm").ok().cloned());
    match existing {
        Some(Object::Reference(id)) => Some(id),
        Some(Object::Dictionary(d)) => {
            let aid = doc.add_object(Object::Dictionary(d));
            if let Ok(c) = doc.get_dictionary_mut(root_id) {
                c.set("AcroForm", Object::Reference(aid));
            }
            Some(aid)
        }
        _ => {
            let aid = doc.add_object(Object::Dictionary(dictionary! {
                "Fields" => Vec::<Object>::new(),
                "NeedAppearances" => true,
            }));
            if let Ok(c) = doc.get_dictionary_mut(root_id) {
                c.set("AcroForm", Object::Reference(aid));
            }
            Some(aid)
        }
    }
}

fn field_flags(kind: &FormFieldKind, read_only: bool) -> i64 {
    let mut ff = if read_only { 1i64 } else { 0i64 };
    match kind {
        FormFieldKind::Radio => ff |= 1 << 15,
        FormFieldKind::Button => ff |= 1 << 16,
        FormFieldKind::ComboBox => ff |= 1 << 17,
        _ => {}
    }
    ff
}

fn field_type_name(kind: &FormFieldKind) -> &'static str {
    match kind {
        FormFieldKind::Text | FormFieldKind::Unknown => "Tx",
        FormFieldKind::Checkbox | FormFieldKind::Radio | FormFieldKind::Button => "Btn",
        FormFieldKind::ComboBox | FormFieldKind::ListBox => "Ch",
        FormFieldKind::Signature => "Sig",
    }
}

/// Adds a new interactive AcroForm widget field to `page_index`.
pub fn add_form_field(bytes: &[u8], spec: &NewFormFieldSpec) -> Result<Vec<u8>, CoreError> {
    let trimmed_name = spec.name.trim();
    if trimmed_name.is_empty() {
        return Err(CoreError::DocumentSave {
            path: "form_author".into(),
            reason: "Field name cannot be empty.".to_string(),
        });
    }
    let mut doc = load_doc(bytes)?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let Some(&page_id) = pages.get(spec.page_index) else {
        return Err(CoreError::DocumentSave {
            path: "form_author".into(),
            reason: format!("Page {} out of range.", spec.page_index + 1),
        });
    };
    let r = spec.rect_pt.normalized();
    let mut dict = dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => field_type_name(&spec.kind),
        "Ff" => field_flags(&spec.kind, spec.read_only),
        "T" => encode_text(trimmed_name),
        "Rect" => vec![
            Object::Real(r.left as f64),
            Object::Real(r.bottom as f64),
            Object::Real(r.right as f64),
            Object::Real(r.top as f64),
        ],
        "P" => page_id,
        "F" => 4i64,
        "DA" => Object::String(b"/Helv 11 Tf 0 g".to_vec(), StringFormat::Literal),
        "MK" => dictionary! {
            "BC" => vec![Object::Real(0.45), Object::Real(0.43), Object::Real(0.40)],
            "BG" => vec![Object::Real(1.0), Object::Real(1.0), Object::Real(1.0)],
        },
    };
    match spec.kind {
        FormFieldKind::Checkbox | FormFieldKind::Radio => {
            let state = if spec.default_value.eq_ignore_ascii_case("yes")
                || spec.default_value.eq_ignore_ascii_case("on")
                || spec.default_value.eq_ignore_ascii_case("true")
            {
                b"Yes".to_vec()
            } else {
                b"Off".to_vec()
            };
            dict.set("V", Object::Name(state.clone()));
            dict.set("AS", Object::Name(state));
        }
        FormFieldKind::ComboBox | FormFieldKind::ListBox => {
            let opts: Vec<Object> = spec
                .options
                .iter()
                .map(|o| o.trim())
                .filter(|o| !o.is_empty())
                .map(encode_text)
                .collect();
            dict.set("Opt", Object::Array(opts));
            dict.set("V", encode_text(&spec.default_value));
        }
        FormFieldKind::Signature | FormFieldKind::Button => {}
        _ => {
            dict.set("V", encode_text(&spec.default_value));
        }
    }
    if !spec.tooltip.trim().is_empty() {
        dict.set("TU", encode_text(spec.tooltip.trim()));
    }
    if !spec.calc_formula.trim().is_empty() {
        dict.set("RECalc", encode_text(spec.calc_formula.trim()));
    }
    let widget_id = doc.add_object(Object::Dictionary(dict));

    let mut annots = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|pd| pd.get(b"Annots").ok())
        .and_then(|o| match o {
            Object::Array(a) => Some(a.clone()),
            Object::Reference(rid) => doc
                .get_object(*rid)
                .ok()
                .and_then(|x| x.as_array().ok())
                .cloned(),
            _ => None,
        })
        .unwrap_or_default();
    annots.push(Object::Reference(widget_id));
    if let Ok(pd) = doc.get_dictionary_mut(page_id) {
        pd.set("Annots", Object::Array(annots));
    }

    if let Some(acro_id) = ensure_acroform_id(&mut doc)
        && let Ok(acro) = doc.get_dictionary_mut(acro_id)
    {
        let mut fields = acro
            .get(b"Fields")
            .ok()
            .and_then(|o| o.as_array().ok())
            .cloned()
            .unwrap_or_default();
        fields.push(Object::Reference(widget_id));
        acro.set("Fields", Object::Array(fields));
        acro.set("NeedAppearances", Object::Boolean(true));
    }

    save_doc(&mut doc)
}

/// Reads authoring-only metadata (tooltip + `/RECalc` formula) for each widget field.
pub fn inspect_authored_field_meta(bytes: &[u8]) -> Vec<AuthoredFieldMeta> {
    let Ok(doc) = load_doc(bytes) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for page_id in doc.get_pages().into_values() {
        let Ok(pd) = doc.get_dictionary(page_id) else {
            continue;
        };
        let Ok(annots) = pd.get(b"Annots").and_then(Object::as_array) else {
            continue;
        };
        for a in annots {
            let Ok(aid) = a.as_reference() else {
                continue;
            };
            let Ok(ad) = doc.get_dictionary(aid) else {
                continue;
            };
            if ad.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Widget") {
                continue;
            }
            let name = ad.get(b"T").ok().map(decode_text).unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            out.push(AuthoredFieldMeta {
                name,
                tooltip: ad.get(b"TU").ok().map(decode_text).unwrap_or_default(),
                calc_formula: ad.get(b"RECalc").ok().map(decode_text).unwrap_or_default(),
            });
        }
    }
    out
}

/// Moves, resizes, or updates tooltip/formula/options on an existing widget field.
#[allow(clippy::too_many_arguments)]
pub fn update_form_field(
    bytes: &[u8],
    name: &str,
    new_rect_pt: Option<PdfRectPt>,
    tooltip: Option<&str>,
    calc_formula: Option<&str>,
    options: Option<&[String]>,
    read_only: Option<bool>,
) -> Result<Vec<u8>, CoreError> {
    let mut doc = load_doc(bytes)?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let mut targets = Vec::new();
    for pid in pages {
        let Ok(pd) = doc.get_dictionary(pid) else {
            continue;
        };
        let Ok(annots) = pd.get(b"Annots").and_then(Object::as_array) else {
            continue;
        };
        for a in annots {
            if let Ok(aid) = a.as_reference()
                && let Ok(ad) = doc.get_dictionary(aid)
                && ad.get(b"T").ok().map(decode_text).as_deref() == Some(name)
            {
                targets.push(aid);
            }
        }
    }
    for aid in targets {
        if let Ok(ad) = doc.get_dictionary_mut(aid) {
            if let Some(r) = new_rect_pt {
                let n = r.normalized();
                ad.set(
                    "Rect",
                    vec![
                        Object::Real(n.left as f64),
                        Object::Real(n.bottom as f64),
                        Object::Real(n.right as f64),
                        Object::Real(n.top as f64),
                    ],
                );
            }
            if let Some(tu) = tooltip {
                if tu.trim().is_empty() {
                    ad.remove(b"TU");
                } else {
                    ad.set("TU", encode_text(tu.trim()));
                }
            }
            if let Some(cf) = calc_formula {
                if cf.trim().is_empty() {
                    ad.remove(b"RECalc");
                } else {
                    ad.set("RECalc", encode_text(cf.trim()));
                }
            }
            if let Some(opts) = options {
                let arr: Vec<Object> = opts
                    .iter()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(encode_text)
                    .collect();
                ad.set("Opt", Object::Array(arr));
            }
            if let Some(ro) = read_only {
                let cur = ad.get(b"Ff").and_then(Object::as_i64).unwrap_or(0);
                let next = if ro { cur | 1 } else { cur & !1 };
                ad.set("Ff", Object::Integer(next));
            }
        }
    }
    save_doc(&mut doc)
}

/// Deletes an AcroForm field by name from page `/Annots` and catalog `/AcroForm /Fields`.
pub fn delete_form_field(bytes: &[u8], name: &str) -> Result<Vec<u8>, CoreError> {
    let mut doc = load_doc(bytes)?;
    let mut removed = Vec::new();
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    for pid in pages {
        let mut annots = doc
            .get_dictionary(pid)
            .ok()
            .and_then(|pd| pd.get(b"Annots").ok())
            .and_then(|o| o.as_array().ok().cloned())
            .unwrap_or_default();
        let before = annots.len();
        annots.retain(|o| {
            if let Ok(aid) = o.as_reference()
                && let Ok(ad) = doc.get_dictionary(aid)
                && ad.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Widget")
                && ad.get(b"T").ok().map(decode_text).as_deref() == Some(name)
            {
                removed.push(aid);
                return false;
            }
            true
        });
        if annots.len() != before
            && let Ok(pd) = doc.get_dictionary_mut(pid)
        {
            if annots.is_empty() {
                pd.remove(b"Annots");
            } else {
                pd.set("Annots", Object::Array(annots));
            }
        }
    }
    if let Ok(root_id) = doc.trailer.get(b"Root").and_then(Object::as_reference) {
        let acro_ref = doc
            .get_dictionary(root_id)
            .ok()
            .and_then(|c| c.get(b"AcroForm").and_then(Object::as_reference).ok());
        if let Some(acro_id) = acro_ref
            && let Ok(acro) = doc.get_dictionary_mut(acro_id)
            && let Ok(fields) = acro.get(b"Fields").and_then(Object::as_array).cloned()
        {
            let kept: Vec<Object> = fields
                .into_iter()
                .filter(|o| !o.as_reference().is_ok_and(|id| removed.contains(&id)))
                .collect();
            acro.set("Fields", Object::Array(kept));
        }
    }
    save_doc(&mut doc)
}

/// Clears values across all writable interactive AcroForm fields.
pub fn clear_form_values(bytes: &[u8]) -> Result<Vec<u8>, CoreError> {
    let mut doc = load_doc(bytes)?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let mut ids = Vec::new();
    for pid in pages {
        let Ok(pd) = doc.get_dictionary(pid) else {
            continue;
        };
        let Ok(annots) = pd.get(b"Annots").and_then(Object::as_array) else {
            continue;
        };
        for a in annots {
            if let Ok(aid) = a.as_reference()
                && let Ok(ad) = doc.get_dictionary(aid)
                && ad.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Widget")
            {
                let ff = ad.get(b"Ff").and_then(Object::as_i64).unwrap_or(0);
                if (ff & 1) == 0 {
                    let ft = ad
                        .get(b"FT")
                        .and_then(Object::as_name)
                        .ok()
                        .map(|n| n.to_vec())
                        .unwrap_or_default();
                    ids.push((aid, ft));
                }
            }
        }
    }
    for (aid, ft) in ids {
        if let Ok(ad) = doc.get_dictionary_mut(aid) {
            if ft == b"Btn" {
                ad.set("V", Object::Name(b"Off".to_vec()));
                ad.set("AS", Object::Name(b"Off".to_vec()));
            } else if ft == b"Tx" || ft == b"Ch" {
                ad.set("V", Object::String(Vec::new(), StringFormat::Literal));
            }
        }
    }
    if let Ok(root_id) = doc.trailer.get(b"Root").and_then(Object::as_reference)
        && let Some(acro_id) = doc
            .get_dictionary(root_id)
            .ok()
            .and_then(|c| c.get(b"AcroForm").and_then(Object::as_reference).ok())
        && let Ok(acro) = doc.get_dictionary_mut(acro_id)
    {
        acro.set("NeedAppearances", Object::Boolean(true));
    }
    save_doc(&mut doc)
}

/// Safe pure-Rust arithmetic expression parser for calculated PDF form fields.
/// Supports `+`, `-`, `*`, `/`, parentheses, numeric literals, field identifiers,
/// and `SUM(...)`, `AVG(...)`, `MIN(...)`, `MAX(...)`.
pub fn eval_calc_formula(formula: &str, vars: &HashMap<String, f64>) -> Result<f64, String> {
    let tokens = tokenize_expr(formula)?;
    let mut parser = ExprParser {
        tokens: &tokens,
        pos: 0,
        vars,
    };
    let val = parser.parse_add_sub()?;
    if parser.pos < parser.tokens.len() {
        return Err(format!("Unexpected token `{:?}`", parser.tokens[parser.pos]));
    }
    if !val.is_finite() {
        return Err("Calculated result is not finite".to_string());
    }
    Ok(val)
}

#[derive(Debug, Clone)]
enum ExprTok {
    Num(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    LParen,
    RParen,
    Comma,
}

fn tokenize_expr(src: &str) -> Result<Vec<ExprTok>, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() || ch == '=' {
            i += 1;
            continue;
        }
        match ch {
            '+' => { out.push(ExprTok::Plus); i += 1; }
            '-' => { out.push(ExprTok::Minus); i += 1; }
            '*' => { out.push(ExprTok::Star); i += 1; }
            '/' => { out.push(ExprTok::Slash); i += 1; }
            '(' => { out.push(ExprTok::LParen); i += 1; }
            ')' => { out.push(ExprTok::RParen); i += 1; }
            ',' => { out.push(ExprTok::Comma); i += 1; }
            c if c.is_ascii_digit() || c == '.' => {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                    i += 1;
                }
                let s: String = chars[start..i].iter().collect();
                let n = s.parse::<f64>().map_err(|e| format!("Invalid number `{s}`: {e}"))?;
                out.push(ExprTok::Num(n));
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '_' | '.'))
                {
                    i += 1;
                }
                let s: String = chars[start..i].iter().collect();
                out.push(ExprTok::Ident(s));
            }
            other => return Err(format!("Unsupported character `{other}` in formula")),
        }
    }
    Ok(out)
}

struct ExprParser<'a> {
    tokens: &'a [ExprTok],
    pos: usize,
    vars: &'a HashMap<String, f64>,
}

impl ExprParser<'_> {
    fn peek(&self) -> Option<&ExprTok> {
        self.tokens.get(self.pos)
    }

    fn parse_add_sub(&mut self) -> Result<f64, String> {
        let mut lhs = self.parse_mul_div()?;
        while let Some(tok) = self.peek() {
            match tok {
                ExprTok::Plus => { self.pos += 1; lhs += self.parse_mul_div()?; }
                ExprTok::Minus => { self.pos += 1; lhs -= self.parse_mul_div()?; }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_mul_div(&mut self) -> Result<f64, String> {
        let mut lhs = self.parse_unary()?;
        while let Some(tok) = self.peek() {
            match tok {
                ExprTok::Star => { self.pos += 1; lhs *= self.parse_unary()?; }
                ExprTok::Slash => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    if rhs.abs() < 1e-12 {
                        return Err("Division by zero".to_string());
                    }
                    lhs /= rhs;
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<f64, String> {
        match self.peek() {
            Some(ExprTok::Plus) => { self.pos += 1; self.parse_unary() }
            Some(ExprTok::Minus) => { self.pos += 1; Ok(-self.parse_unary()?) }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<f64, String> {
        let tok = self
            .tokens
            .get(self.pos)
            .cloned()
            .ok_or_else(|| "Unexpected end of formula".to_string())?;
        self.pos += 1;
        match tok {
            ExprTok::Num(n) => Ok(n),
            ExprTok::LParen => {
                let v = self.parse_add_sub()?;
                match self.tokens.get(self.pos) {
                    Some(ExprTok::RParen) => { self.pos += 1; Ok(v) }
                    _ => Err("Missing closing `)`".to_string()),
                }
            }
            ExprTok::Ident(name) => {
                if matches!(self.peek(), Some(ExprTok::LParen)) {
                    self.pos += 1;
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(ExprTok::RParen)) {
                        loop {
                            args.push(self.parse_add_sub()?);
                            match self.peek() {
                                Some(ExprTok::Comma) => self.pos += 1,
                                Some(ExprTok::RParen) => break,
                                _ => return Err("Expected `,` or `)` in function call".to_string()),
                            }
                        }
                    }
                    self.pos += 1; // consume ')'
                    let upper = name.to_ascii_uppercase();
                    if args.is_empty() {
                        return Ok(0.0);
                    }
                    match upper.as_str() {
                        "SUM" => Ok(args.iter().sum()),
                        "AVG" => Ok(args.iter().sum::<f64>() / args.len() as f64),
                        "MIN" => Ok(args.iter().copied().fold(f64::INFINITY, f64::min)),
                        "MAX" => Ok(args.iter().copied().fold(f64::NEG_INFINITY, f64::max)),
                        other => Err(format!("Unsupported function `{other}`")),
                    }
                } else {
                    let key = name.to_ascii_lowercase();
                    Ok(self.vars.get(&key).copied().unwrap_or(0.0))
                }
            }
            other => Err(format!("Unexpected token `{other:?}`")),
        }
    }
}

/// Evaluates every field carrying a `/RECalc` formula against current numeric field values.
pub fn recalculate_form_fields(bytes: &[u8]) -> Result<(Vec<u8>, usize), CoreError> {
    let mut doc = load_doc(bytes)?;
    let mut vars: HashMap<String, f64> = HashMap::new();
    let mut calc_targets: Vec<(ObjectId, String)> = Vec::new();
    for pid in doc.get_pages().into_values() {
        let Ok(pd) = doc.get_dictionary(pid) else {
            continue;
        };
        let Ok(annots) = pd.get(b"Annots").and_then(Object::as_array) else {
            continue;
        };
        for a in annots {
            let Ok(aid) = a.as_reference() else {
                continue;
            };
            let Ok(ad) = doc.get_dictionary(aid) else {
                continue;
            };
            if ad.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Widget") {
                continue;
            }
            let name = ad.get(b"T").ok().map(decode_text).unwrap_or_default();
            let val_s = ad.get(b"V").ok().map(decode_text).unwrap_or_default();
            if let Ok(num) = val_s.trim().replace(',', "").parse::<f64>() {
                vars.insert(name.to_ascii_lowercase(), num);
            }
            if let Ok(formula_obj) = ad.get(b"RECalc") {
                let formula = decode_text(formula_obj);
                if !formula.trim().is_empty() {
                    calc_targets.push((aid, formula));
                }
            }
        }
    }
    let mut updated = 0usize;
    for (aid, formula) in calc_targets {
        if let Ok(result) = eval_calc_formula(&formula, &vars) {
            let formatted = format!("{result:.2}");
            if let Ok(ad) = doc.get_dictionary_mut(aid) {
                ad.set("V", encode_text(&formatted));
                if let Ok(n) = ad.get(b"T").map(decode_text) {
                    vars.insert(n.to_ascii_lowercase(), result);
                }
                updated += 1;
            }
        }
    }
    if let Ok(root_id) = doc.trailer.get(b"Root").and_then(Object::as_reference)
        && let Some(acro_id) = doc
            .get_dictionary(root_id)
            .ok()
            .and_then(|c| c.get(b"AcroForm").and_then(Object::as_reference).ok())
        && let Ok(acro) = doc.get_dictionary_mut(acro_id)
    {
        acro.set("NeedAppearances", Object::Boolean(true));
    }
    let _ = Dictionary::new();
    Ok((save_doc(&mut doc)?, updated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::generate_standard_sample_pdf;
    use crate::forms::inspect_form_fields;

    #[test]
    fn authors_updates_recalculates_clears_and_deletes_form_fields() {
        let src = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let with_a = add_form_field(
            &src,
            &NewFormFieldSpec {
                name: "price_a".to_string(),
                kind: FormFieldKind::Text,
                page_index: 0,
                rect_pt: PdfRectPt::new(72.0, 700.0, 180.0, 720.0),
                default_value: "12.50".to_string(),
                options: Vec::new(),
                read_only: false,
                tooltip: "First item".to_string(),
                calc_formula: String::new(),
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let with_b = add_form_field(
            &with_a,
            &NewFormFieldSpec {
                name: "price_b".to_string(),
                kind: FormFieldKind::Text,
                page_index: 0,
                rect_pt: PdfRectPt::new(72.0, 670.0, 180.0, 690.0),
                default_value: "7.50".to_string(),
                options: Vec::new(),
                read_only: false,
                tooltip: "Second item".to_string(),
                calc_formula: String::new(),
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let with_total = add_form_field(
            &with_b,
            &NewFormFieldSpec {
                name: "total".to_string(),
                kind: FormFieldKind::Text,
                page_index: 0,
                rect_pt: PdfRectPt::new(72.0, 640.0, 180.0, 660.0),
                default_value: String::new(),
                options: Vec::new(),
                read_only: true,
                tooltip: "Computed sum".to_string(),
                calc_formula: "SUM(price_a, price_b) * 1.1".to_string(),
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let (calced, count) = recalculate_form_fields(&with_total).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(count, 1);
        let fields = inspect_form_fields(&calced).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(fields.len(), 3);
        let total_f = fields.iter().find(|f| f.name == "total").unwrap_or_else(|| panic!("missing total"));
        assert_eq!(total_f.value, "22.00");

        let cleared = clear_form_values(&calced).unwrap_or_else(|e| panic!("{e}"));
        let after_clear = inspect_form_fields(&cleared).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(after_clear.iter().find(|f| f.name == "price_a").map(|f| f.value.as_str()), Some(""));

        let deleted = delete_form_field(&cleared, "price_b").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(inspect_form_fields(&deleted).unwrap_or_else(|e| panic!("{e}")).len(), 2);
    }

    #[test]
    fn evaluates_safe_formulas() {
        let mut vars = HashMap::new();
        vars.insert("a".to_string(), 10.0);
        vars.insert("b".to_string(), 20.0);
        vars.insert("c".to_string(), 30.0);
        assert_eq!(eval_calc_formula("AVG(a, b, c)", &vars), Ok(20.0));
        assert_eq!(eval_calc_formula("MAX(a, c) - MIN(a, b)", &vars), Ok(20.0));
        assert!(eval_calc_formula("a / 0", &vars).is_err());
    }
}
