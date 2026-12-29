//! Windows system font discovery (`fontdb`), subset-font prefix detection,
//! `ttf-parser` glyph coverage checks, and explainable fallback resolution.

use fontdb::{Database, Family, Query, Source, Stretch, Style, Weight};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use ttf_parser::Face;

/// Parsed result of a PDF `/BaseFont` name such as `ABCDEF+Arial-BoldMT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPdfFontName {
    pub raw_name: String,
    pub family: String,
    pub subset_tag: Option<String>,
    pub bold: bool,
    pub italic: bool,
}

/// Detects subset prefixes (`6 uppercase ASCII letters + '+'`) and infers base family & style.
pub fn parse_subset_font_name(raw_name: &str) -> ParsedPdfFontName {
    parse_subset_font_name_with_family(raw_name, None)
}

/// Variant of [`parse_subset_font_name`] that also accepts PDFium's `FPDFFont_GetFamilyName`
/// hint (which often preserves proper spaces like `"Times New Roman"` or `"Segoe UI"`).
pub fn parse_subset_font_name_with_family(
    raw_name: &str,
    family_hint: Option<&str>,
) -> ParsedPdfFontName {
    let trimmed = raw_name.trim();
    let (subset_tag, without_tag) = if trimmed.len() > 7
        && trimmed.as_bytes()[6] == b'+'
        && trimmed.as_bytes()[..6]
            .iter()
            .all(|b| b.is_ascii_uppercase())
    {
        (Some(trimmed[..6].to_string()), &trimmed[7..])
    } else {
        (None, trimmed)
    };

    let lower = without_tag.to_ascii_lowercase();
    let bold = lower.contains("bold")
        || lower.contains("black")
        || lower.contains("heavy")
        || lower.contains("semibold")
        || lower.contains("demi")
        || lower.contains("extrabold")
        || lower.ends_with("-bd");
    let italic = lower.contains("italic")
        || lower.contains("oblique")
        || lower.ends_with("-it")
        || lower.ends_with("boldit")
        || lower.ends_with("bi");

    // Prefer PDFium's cleaned family name if non-empty and not containing a raw subset prefix.
    let clean_hint = family_hint
        .map(str::trim)
        .filter(|h| !h.is_empty() && !h.contains('+') && !h.eq_ignore_ascii_case("unknown"));

    let family = if let Some(hint) = clean_hint {
        normalize_known_font_family(hint)
    } else {
        // Strip common PostScript style suffixes to recover a clean display family name.
        let base_before_dash = without_tag.split(['-', ',']).next().unwrap_or(without_tag);
        let cleaned = base_before_dash
            .trim_end_matches("PSMT")
            .trim_end_matches("MT")
            .trim_end_matches("PS")
            .trim_end_matches("Regular")
            .trim_end_matches("BoldItalic")
            .trim_end_matches("Bold")
            .trim_end_matches("Italic")
            .trim_end_matches("Oblique")
            .trim();
        if cleaned.is_empty() {
            "Arial".to_string()
        } else {
            normalize_known_font_family(cleaned)
        }
    };

    ParsedPdfFontName {
        raw_name: trimmed.to_string(),
        family,
        subset_tag,
        bold,
        italic,
    }
}

/// Normalizes spaceless PostScript font names into Windows system family names.
pub fn normalize_known_font_family(name: &str) -> String {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase().replace(' ', "");
    match lower.as_str() {
        "timesnewroman" | "timesroman" | "times" => "Times New Roman".to_string(),
        "couriernew" => "Courier New".to_string(),
        "comicsansms" | "comicsans" => "Comic Sans MS".to_string(),
        "trebuchetms" => "Trebuchet MS".to_string(),
        "helveticaneue" => "Helvetica Neue".to_string(),
        "segoeui" => "Segoe UI".to_string(),
        "microsoftsansserif" => "Microsoft Sans Serif".to_string(),
        "dejavusans" => "DejaVu Sans".to_string(),
        "dejavuserif" => "DejaVu Serif".to_string(),
        "dejavusansmono" => "DejaVu Sans Mono".to_string(),
        "liberationsans" => "Liberation Sans".to_string(),
        "liberationserif" => "Liberation Serif".to_string(),
        "liberationmono" => "Liberation Mono".to_string(),
        "notosans" => "Noto Sans".to_string(),
        "notoserif" => "Noto Serif".to_string(),
        "opensans" => "Open Sans".to_string(),
        "sourcesanspro" | "sourcesans3" => "Source Sans Pro".to_string(),
        "lucidaconsole" => "Lucida Console".to_string(),
        "palatinolinotype" => "Palatino Linotype".to_string(),
        "myriadpro" => "Myriad Pro".to_string(),
        "minionpro" => "Minion Pro".to_string(),
        "gillsans" | "gillsansmt" => "Gill Sans MT".to_string(),
        "centurygothic" => "Century Gothic".to_string(),
        "franklingothic" | "franklingothicmedium" => "Franklin Gothic Medium".to_string(),
        "arialnarrow" => "Arial Narrow".to_string(),
        "arialblack" => "Arial Black".to_string(),
        _ => trimmed.to_string(),
    }
}

/// Inserts spaces at CamelCase boundaries (e.g. `"SourceSansPro"` -> `"Source Sans Pro"`).
fn split_camel_case(name: &str) -> Option<String> {
    if name.contains(' ') || name.len() < 4 {
        return None;
    }
    let mut out = String::with_capacity(name.len() + 4);
    let chars: Vec<char> = name.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        if i > 0
            && ch.is_ascii_uppercase()
            && (chars[i - 1].is_ascii_lowercase()
                || (i + 1 < chars.len() && chars[i + 1].is_ascii_lowercase() && chars[i - 1].is_ascii_uppercase()))
        {
            out.push(' ');
        }
        out.push(ch);
    }
    (out != name).then_some(out)
}

/// Checks whether a TrueType/OpenType font program covers every non-control char in `text`.
///
/// Returns `None` when `font_bytes` cannot be parsed as a TrueType/OpenType face,
/// or `Some(missing_chars)` with the list of scalar values missing from its `cmap`.
pub fn check_font_bytes_glyph_coverage(
    font_bytes: &[u8],
    face_index: u32,
    text: &str,
) -> Option<Vec<char>> {
    let face = Face::parse(font_bytes, face_index).ok()?;
    let mut missing = Vec::new();
    for ch in text.chars() {
        if ch.is_control() {
            continue;
        }
        if face.glyph_index(ch).is_none() && !missing.contains(&ch) {
            missing.push(ch);
        }
    }
    Some(missing)
}

/// Checks whether a TrueType/OpenType font program covers every non-control char in `text`.
///
/// Returns the list of Unicode scalar values missing from the font's `cmap` table.
pub fn missing_glyphs_in_font_bytes(font_bytes: &[u8], face_index: u32, text: &str) -> Vec<char> {
    check_font_bytes_glyph_coverage(font_bytes, face_index, text).unwrap_or_default()
}

/// Standard PDF-14 built-in family fallback when no system TTF bytes are available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Std14Fallback {
    Helvetica,
    HelveticaBold,
    HelveticaOblique,
    HelveticaBoldOblique,
    TimesRoman,
    TimesBold,
    TimesItalic,
    TimesBoldItalic,
    Courier,
    CourierBold,
    CourierOblique,
    CourierBoldOblique,
}

impl Std14Fallback {
    pub fn choose(family: &str, bold: bool, italic: bool) -> Self {
        let lower = family.to_ascii_lowercase();
        let is_mono = lower.contains("courier")
            || lower.contains("consol")
            || lower.contains("mono")
            || lower.contains("menlo");
        let is_serif = lower.contains("times")
            || lower.contains("georgia")
            || lower.contains("garamond")
            || lower.contains("cambria")
            || lower.contains("serif")
            || lower.contains("roman");

        if is_mono {
            match (bold, italic) {
                (true, true) => Self::CourierBoldOblique,
                (true, false) => Self::CourierBold,
                (false, true) => Self::CourierOblique,
                (false, false) => Self::Courier,
            }
        } else if is_serif {
            match (bold, italic) {
                (true, true) => Self::TimesBoldItalic,
                (true, false) => Self::TimesBold,
                (false, true) => Self::TimesItalic,
                (false, false) => Self::TimesRoman,
            }
        } else {
            match (bold, italic) {
                (true, true) => Self::HelveticaBoldOblique,
                (true, false) => Self::HelveticaBold,
                (false, true) => Self::HelveticaOblique,
                (false, false) => Self::Helvetica,
            }
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Helvetica => "Helvetica",
            Self::HelveticaBold => "Helvetica-Bold",
            Self::HelveticaOblique => "Helvetica-Oblique",
            Self::HelveticaBoldOblique => "Helvetica-BoldOblique",
            Self::TimesRoman => "Times-Roman",
            Self::TimesBold => "Times-Bold",
            Self::TimesItalic => "Times-Italic",
            Self::TimesBoldItalic => "Times-BoldItalic",
            Self::Courier => "Courier",
            Self::CourierBold => "Courier-Bold",
            Self::CourierOblique => "Courier-Oblique",
            Self::CourierBoldOblique => "Courier-BoldOblique",
        }
    }
}

/// Resolution result describing the exact font chosen and why (adapted from our font audit pattern).
#[derive(Debug, Clone)]
pub enum ResolvedFont {
    SystemTrueType {
        family: String,
        bytes: Arc<[u8]>,
        face_index: u32,
        /// Non-null when substituting for a missing/subset PDF font.
        fallback_reason: Option<String>,
    },
    BuiltInStd14 {
        variant: Std14Fallback,
        fallback_reason: Option<String>,
    },
}

impl ResolvedFont {
    pub fn fallback_reason(&self) -> Option<&str> {
        match self {
            Self::SystemTrueType {
                fallback_reason, ..
            }
            | Self::BuiltInStd14 {
                fallback_reason, ..
            } => fallback_reason.as_deref(),
        }
    }
}

/// Metric-compatible family aliases mapping common PDF names to Windows system fonts.
fn candidate_family_aliases(requested: &str) -> Vec<&'static str> {
    let lower = requested.to_ascii_lowercase();
    if lower.contains("courier")
        || lower.contains("consol")
        || lower.contains("mono")
        || lower.contains("menlo")
        || lower.contains("monaco")
        || lower.contains("inconsolata")
        || lower.contains("source code")
        || lower.contains("fira code")
    {
        vec!["Courier New", "Consolas", "Liberation Mono"]
    } else if lower.contains("times")
        || lower.contains("georgia")
        || lower.contains("garamond")
        || lower.contains("palatino")
        || lower.contains("minion")
        || lower.contains("cambria")
        || lower.contains("baskerville")
        || lower.contains("caslon")
        || lower.contains("bookman")
        || lower.contains("century")
        || lower.contains("merriweather")
        || lower.contains("lora")
        || lower.contains("serif")
        || lower.contains("roman")
    {
        vec!["Times New Roman", "Georgia", "Cambria", "Liberation Serif", "Noto Serif"]
    } else if lower.contains("calibri") || lower.contains("carlito") {
        vec!["Calibri", "Segoe UI", "Arial"]
    } else if lower.contains("myriad")
        || lower.contains("frutiger")
        || lower.contains("segoe")
        || lower.contains("open sans")
        || lower.contains("source sans")
        || lower.contains("lato")
        || lower.contains("roboto")
        || lower.contains("inter")
    {
        vec!["Segoe UI", "Calibri", "Arial", "Liberation Sans", "Noto Sans"]
    } else if lower.contains("helvetica")
        || lower.contains("arial")
        || lower.contains("sans")
        || lower.contains("gothic")
    {
        vec!["Arial", "Segoe UI", "Calibri", "Liberation Sans", "Noto Sans"]
    } else {
        vec!["Arial", "Segoe UI", "Calibri", "Times New Roman"]
    }
}

/// Lazily loaded Windows system font catalog backed by `fontdb` + `ttf-parser`.
pub struct SystemFontCatalog {
    db: Database,
    families: Vec<String>,
    bytes_cache: HashMap<PathBuf, Arc<[u8]>>,
}

impl Default for SystemFontCatalog {
    fn default() -> Self {
        Self::discover_system_fonts()
    }
}

impl SystemFontCatalog {
    /// Scans Windows / OS font directories using `fontdb` (zero external binaries).
    pub fn discover_system_fonts() -> Self {
        let mut db = Database::new();
        db.load_system_fonts();

        let mut family_set = std::collections::BTreeSet::new();
        for face in db.faces() {
            if let Some((name, _)) = face.families.first() {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    family_set.insert(trimmed.to_string());
                }
            }
        }
        Self {
            db,
            families: family_set.into_iter().collect(),
            bytes_cache: HashMap::new(),
        }
    }

    /// Alphabetically sorted list of discovered system font family names.
    pub fn family_names(&self) -> &[String] {
        &self.families
    }

    /// Loads and caches raw font bytes for a `fontdb` face ID.
    fn load_face_bytes(&mut self, id: fontdb::ID) -> Option<(Arc<[u8]>, u32, String)> {
        let face_info = self.db.face(id)?;
        let family_name = face_info
            .families
            .first()
            .map(|(n, _)| n.clone())
            .unwrap_or_else(|| "System".to_string());
        let index = face_info.index;

        match face_info.source.clone() {
            Source::File(path) => {
                if let Some(cached) = self.bytes_cache.get(&path) {
                    return Some((Arc::clone(cached), index, family_name));
                }
                let raw = fs::read(&path).ok()?;
                let arc: Arc<[u8]> = Arc::from(raw);
                self.bytes_cache.insert(path, Arc::clone(&arc));
                Some((arc, index, family_name))
            }
            Source::Binary(data) => {
                let arc: Arc<[u8]> = Arc::from(data.as_ref().as_ref().to_vec());
                Some((arc, index, family_name))
            }
            Source::SharedFile(path, data) => {
                if let Some(cached) = self.bytes_cache.get(&path) {
                    return Some((Arc::clone(cached), index, family_name));
                }
                let arc: Arc<[u8]> = Arc::from(data.as_ref().as_ref().to_vec());
                self.bytes_cache.insert(path, Arc::clone(&arc));
                Some((arc, index, family_name))
            }
        }
    }

    /// Queries the best-matching local font covering all characters in `text`.
    ///
    /// Order:
    /// 1. Exact requested family (`bold`/`italic` matched).
    /// 2. Metric-compatible aliases (e.g. `Helvetica` -> `Arial`, `Times` -> `Times New Roman`).
    /// 3. Any discovered system font covering the missing Unicode glyphs (e.g. CJK, Cyrillic, accents, symbols).
    /// 4. PDF Standard-14 built-in fallback.
    pub fn resolve_font_for_text(
        &mut self,
        requested_family: &str,
        bold: bool,
        italic: bool,
        text: &str,
        original_was_subset: bool,
    ) -> ResolvedFont {
        let weight = if bold { Weight::BOLD } else { Weight::NORMAL };
        let style = if italic { Style::Italic } else { Style::Normal };

        // 1. Exact requested family (plus normalized / CamelCase-split variants)
        let mut exact_candidates = vec![requested_family.to_string()];
        let normalized = normalize_known_font_family(requested_family);
        if !normalized.eq_ignore_ascii_case(requested_family) {
            exact_candidates.push(normalized);
        }
        if let Some(split) = split_camel_case(requested_family)
            && !exact_candidates.iter().any(|c| c.eq_ignore_ascii_case(&split))
        {
            exact_candidates.push(split);
        }

        for candidate in &exact_candidates {
            let exact_query = Query {
                families: &[Family::Name(candidate)],
                weight,
                stretch: Stretch::Normal,
                style,
            };
            if let Some(id) = self.db.query(&exact_query)
                && let Some((bytes, face_index, fam)) = self.load_face_bytes(id)
                && check_font_bytes_glyph_coverage(&bytes, face_index, text)
                    .is_some_and(|m| m.is_empty())
            {
                let reason = original_was_subset.then(|| {
                    format!("Substituted subset font `{requested_family}` with full system `{fam}` for safe editing.")
                });
                return ResolvedFont::SystemTrueType {
                    family: fam,
                    bytes,
                    face_index,
                    fallback_reason: reason,
                };
            }
        }

        // 2. Metric-compatible aliases
        for alias in candidate_family_aliases(requested_family) {
            if exact_candidates.iter().any(|c| c.eq_ignore_ascii_case(alias)) {
                continue;
            }
            let alias_query = Query {
                families: &[Family::Name(alias)],
                weight,
                stretch: Stretch::Normal,
                style,
            };
            if let Some(id) = self.db.query(&alias_query)
                && let Some((bytes, face_index, fam)) = self.load_face_bytes(id)
                && check_font_bytes_glyph_coverage(&bytes, face_index, text)
                    .is_some_and(|m| m.is_empty())
            {
                return ResolvedFont::SystemTrueType {
                    family: fam.clone(),
                    bytes,
                    face_index,
                    fallback_reason: Some(format!(
                        "`{requested_family}` unavailable or missing glyphs; matched `{fam}`."
                    )),
                };
            }
        }

        // 3. Scan discovered fonts for full Unicode glyph coverage (e.g., Greek/Math/Arabic/Symbols)
        let candidate_ids: Vec<fontdb::ID> = self
            .db
            .faces()
            .filter(|f| {
                let is_it = matches!(f.style, Style::Italic | Style::Oblique);
                let is_bd = f.weight.0 >= 600;
                is_it == italic && is_bd == bold
            })
            .map(|f| f.id)
            .chain(self.db.faces().map(|f| f.id))
            .take(64)
            .collect();

        for id in candidate_ids {
            if let Some((bytes, face_index, fam)) = self.load_face_bytes(id)
                && check_font_bytes_glyph_coverage(&bytes, face_index, text)
                    .is_some_and(|m| m.is_empty())
            {
                return ResolvedFont::SystemTrueType {
                    family: fam.clone(),
                    bytes,
                    face_index,
                    fallback_reason: Some(format!(
                        "Selected system fallback `{fam}` for full glyph coverage."
                    )),
                };
            }
        }

        // 4. Built-in PDF Standard-14 fallback
        let variant = Std14Fallback::choose(requested_family, bold, italic);
        ResolvedFont::BuiltInStd14 {
            variant,
            fallback_reason: Some(format!(
                "No matching local TTF found; using built-in PDF font `{}`.",
                variant.display_name()
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_subset_prefix_bold_and_italic_accurately() {
        let p = parse_subset_font_name("ABCDEF+Arial-BoldItalicMT");
        assert_eq!(p.subset_tag.as_deref(), Some("ABCDEF"));
        assert_eq!(p.family, "Arial");
        assert!(p.bold);
        assert!(p.italic);

        let plain = parse_subset_font_name("Helvetica");
        assert!(plain.subset_tag.is_none());
        assert_eq!(plain.family, "Helvetica");
        assert!(!plain.bold);
        assert!(!plain.italic);

        let tnr = parse_subset_font_name("XYZABC+TimesNewRomanPS-BoldMT");
        assert_eq!(tnr.family, "Times New Roman");
        assert!(tnr.bold);
        assert!(!tnr.italic);

        let orbit = parse_subset_font_name("Orbit");
        assert!(!orbit.italic, "trailing 'it' in family name must not imply italic");

        let hinted = parse_subset_font_name_with_family("ABCDEF+MyriadPro-Bold", Some("Myriad Pro"));
        assert_eq!(hinted.family, "Myriad Pro");
        assert!(hinted.bold);
    }

    #[test]
    fn std14_fallback_matches_family_class_and_style() {
        assert_eq!(
            Std14Fallback::choose("Times New Roman", true, false),
            Std14Fallback::TimesBold
        );
        assert_eq!(
            Std14Fallback::choose("Consolas", false, true),
            Std14Fallback::CourierOblique
        );
        assert_eq!(
            Std14Fallback::choose("UnknownSans", true, true),
            Std14Fallback::HelveticaBoldOblique
        );
    }

    #[test]
    fn system_font_catalog_discovers_fonts_and_checks_ascii() {
        let mut catalog = SystemFontCatalog::discover_system_fonts();
        assert!(
            !catalog.family_names().is_empty(),
            "expected at least one installed Windows/system font"
        );
        let resolved = catalog.resolve_font_for_text("Helvetica", false, false, "Hello €123", true);
        match resolved {
            ResolvedFont::SystemTrueType {
                bytes,
                face_index,
                fallback_reason,
                ..
            } => {
                assert!(missing_glyphs_in_font_bytes(&bytes, face_index, "Hello €123").is_empty());
                assert!(fallback_reason.is_some());
            }
            ResolvedFont::BuiltInStd14 { .. } => {}
        }
    }
}
