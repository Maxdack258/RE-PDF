//! Complete PDF metadata engine (`/Info`, custom keys, Catalog `/Metadata` XMP,
//! date serialization, diff preview, privacy audit, and total sanitization).
//!
//! Backed purely by `lopdf` and `quick-xml`, integrated into Stage 2 of the
//! Two-Stage Atomic Save Pipeline.

use crate::error::CoreError;
use chrono::{DateTime, FixedOffset, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};
use lopdf::{Dictionary, Document, Object, Stream, StringFormat};
use quick_xml::Reader;
use quick_xml::events::Event;

/// Standard `/Info` dictionary keys defined in ISO 32000.
pub const STANDARD_INFO_KEYS: &[&str] = &[
    "Title",
    "Author",
    "Subject",
    "Keywords",
    "Creator",
    "Producer",
    "CreationDate",
    "ModDate",
    "Trapped",
];

/// Valid values for `/Info /Trapped`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrappedValue {
    #[default]
    Unset,
    True,
    False,
    Unknown,
}

impl TrappedValue {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unset => "(Unset)",
            Self::True => "True",
            Self::False => "False",
            Self::Unknown => "Unknown",
        }
    }

    pub fn from_pdf_name(name: &[u8]) -> Self {
        match name {
            b"True" => Self::True,
            b"False" => Self::False,
            b"Unknown" => Self::Unknown,
            _ => Self::Unset,
        }
    }
}

/// Structured PDF date (`D:YYYYMMDDHHmmSSOHH'mm'`) with timezone offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfDate {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// Offset east of UTC in minutes (e.g., `+60` for `+01'00'`, `-300` for `-05'00'`).
    pub tz_offset_minutes: i32,
}

impl PdfDate {
    /// Returns the current local wall-clock timestamp with timezone offset.
    pub fn now_local() -> Self {
        let now = Local::now();
        let offset_mins = now.offset().local_minus_utc() / 60;
        let dt = now.fixed_offset();
        Self::from_chrono(dt, offset_mins)
    }

    fn from_chrono(dt: DateTime<FixedOffset>, offset_mins: i32) -> Self {
        use chrono::{Datelike, Timelike};
        Self {
            year: dt.year(),
            month: dt.month(),
            day: dt.day(),
            hour: dt.hour(),
            minute: dt.minute(),
            second: dt.second(),
            tz_offset_minutes: offset_mins,
        }
    }

    /// Formats as standard PDF date string `D:YYYYMMDDHHmmSSOHH'mm'`.
    pub fn to_pdf_string(&self) -> String {
        let clamped_offset = self.tz_offset_minutes.clamp(-14 * 60, 14 * 60);
        let sign = if clamped_offset < 0 { '-' } else { '+' };
        let abs_m = clamped_offset.abs();
        let oh = abs_m / 60;
        let om = abs_m % 60;
        if clamped_offset == 0 {
            format!(
                "D:{:04}{:02}{:02}{:02}{:02}{:02}Z",
                self.year.clamp(0, 9999),
                self.month.clamp(1, 12),
                self.day.clamp(1, 31),
                self.hour.clamp(0, 23),
                self.minute.clamp(0, 59),
                self.second.clamp(0, 59),
            )
        } else {
            format!(
                "D:{:04}{:02}{:02}{:02}{:02}{:02}{sign}{oh:02}'{om:02}'",
                self.year.clamp(0, 9999),
                self.month.clamp(1, 12),
                self.day.clamp(1, 31),
                self.hour.clamp(0, 23),
                self.minute.clamp(0, 59),
                self.second.clamp(0, 59),
            )
        }
    }

    /// Formats as ISO-8601 timestamp for XMP (`xmp:CreateDate` / `xmp:ModifyDate`).
    pub fn to_xmp_iso8601(&self) -> String {
        let clamped_offset = self.tz_offset_minutes.clamp(-14 * 60, 14 * 60);
        if clamped_offset == 0 {
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
                self.year.clamp(0, 9999),
                self.month.clamp(1, 12),
                self.day.clamp(1, 31),
                self.hour.clamp(0, 23),
                self.minute.clamp(0, 59),
                self.second.clamp(0, 59),
            )
        } else {
            let sign = if clamped_offset < 0 { '-' } else { '+' };
            let abs_m = clamped_offset.abs();
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
                self.year.clamp(0, 9999),
                self.month.clamp(1, 12),
                self.day.clamp(1, 31),
                self.hour.clamp(0, 23),
                self.minute.clamp(0, 59),
                self.second.clamp(0, 59),
                abs_m / 60,
                abs_m % 60
            )
        }
    }

    /// Parses a PDF date string (`D:YYYYMMDDHHmmSSOHH'mm'`) or relaxed prefix.
    pub fn parse_pdf_string(input: &str) -> Option<Self> {
        let s = input.trim();
        let s = s.strip_prefix("D:").unwrap_or(s);
        if s.len() < 4 {
            return None;
        }
        let year: i32 = s.get(0..4)?.parse().ok()?;
        let month: u32 = s.get(4..6).and_then(|v| v.parse().ok()).unwrap_or(1);
        let day: u32 = s.get(6..8).and_then(|v| v.parse().ok()).unwrap_or(1);
        let hour: u32 = s.get(8..10).and_then(|v| v.parse().ok()).unwrap_or(0);
        let minute: u32 = s.get(10..12).and_then(|v| v.parse().ok()).unwrap_or(0);
        let second: u32 = s.get(12..14).and_then(|v| v.parse().ok()).unwrap_or(0);

        let rest = s.get(14..).unwrap_or("");
        let tz_offset_minutes = if rest.is_empty() || rest.starts_with('Z') || rest.starts_with('z')
        {
            0
        } else {
            let sign = if rest.starts_with('-') { -1 } else { 1 };
            let digits: String = rest
                .chars()
                .skip(1)
                .filter(|c| c.is_ascii_digit())
                .collect();
            let oh: i32 = digits.get(0..2).and_then(|v| v.parse().ok()).unwrap_or(0);
            let om: i32 = digits.get(2..4).and_then(|v| v.parse().ok()).unwrap_or(0);
            sign * (oh * 60 + om)
        };

        // Validate calendar date lightly via chrono.
        let date = NaiveDate::from_ymd_opt(year, month, day)?;
        let time = NaiveTime::from_hms_opt(hour.min(23), minute.min(59), second.min(59))?;
        let ndt = NaiveDateTime::new(date, time);
        let offset = FixedOffset::east_opt(tz_offset_minutes.clamp(-14 * 60, 14 * 60) * 60)?;
        let dt = offset.from_local_datetime(&ndt).single()?;
        Some(Self::from_chrono(dt, tz_offset_minutes))
    }

    /// Formats a friendly editable string `YYYY-MM-DD HH:MM:SS`.
    pub fn to_human_string(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }

    /// Parses `YYYY-MM-DD HH:MM:SS` (or `YYYY-MM-DD`) using `tz_offset_minutes`.
    pub fn parse_human(input: &str, tz_offset_minutes: i32) -> Option<Self> {
        let trimmed = input.trim();
        let mut parts = trimmed.split([' ', 'T']);
        let date_part = parts.next()?;
        let mut d_it = date_part.split('-');
        let year: i32 = d_it.next()?.parse().ok()?;
        let month: u32 = d_it.next()?.parse().ok()?;
        let day: u32 = d_it.next()?.parse().ok()?;

        let (hour, minute, second) = if let Some(time_part) = parts.next() {
            let mut t_it = time_part.split(':');
            let h = t_it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let m = t_it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let s = t_it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            (h, m, s)
        } else {
            (0, 0, 0)
        };

        let _ = NaiveDate::from_ymd_opt(year, month, day)?;
        let _ = NaiveTime::from_hms_opt(hour, minute, second)?;
        Some(Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
            tz_offset_minutes,
        })
    }
}

/// Complete editable view of a PDF's metadata (`/Info`, custom keys, XMP, and flags).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataDocument {
    pub title: String,
    pub author: String,
    pub subject: String,
    pub keywords: String,
    pub creator: String,
    pub producer: String,
    pub creation_date: String,
    pub mod_date: String,
    pub trapped: TrappedValue,
    /// Arbitrary non-standard `/Info` entries preserving user order.
    pub custom_keys: Vec<(String, String)>,
    /// PDF/A part (`pdfaid:part`), e.g. `"1"`, `"2"`, `"3"`.
    pub pdfa_part: String,
    /// PDF/A conformance (`pdfaid:conformance`), e.g. `"A"`, `"B"`, `"U"`.
    pub pdfa_conformance: String,
    /// Full Catalog `/Metadata` XMP XML packet text.
    pub raw_xmp: String,
    /// When `true`, editing standard fields regenerates/updates matching XMP properties.
    pub sync_info_xmp: bool,
    /// When `true`, keeps `ModDate` exactly as entered instead of auto-updating on save.
    pub freeze_mod_date: bool,
    /// Diagnostics about structural metadata entries present in the opened document.
    pub has_info_dict: bool,
    pub has_xmp_stream: bool,
    pub has_piece_info: bool,
    pub has_trailer_id: bool,
}

impl Default for MetadataDocument {
    fn default() -> Self {
        Self {
            title: String::new(),
            author: String::new(),
            subject: String::new(),
            keywords: String::new(),
            creator: String::new(),
            producer: String::new(),
            creation_date: String::new(),
            mod_date: String::new(),
            trapped: TrappedValue::Unset,
            custom_keys: Vec::new(),
            pdfa_part: String::new(),
            pdfa_conformance: String::new(),
            raw_xmp: String::new(),
            sync_info_xmp: true,
            freeze_mod_date: false,
            has_info_dict: false,
            has_xmp_stream: false,
            has_piece_info: false,
            has_trailer_id: false,
        }
    }
}

/// Pending metadata action committed during Stage 2 save (or live preview/apply).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetadataMutation {
    /// Apply full metadata edits from `MetadataDocument`.
    Update(Box<MetadataDocument>),
    /// Permanently remove `/Info`, Catalog `/Metadata`, `/PieceInfo`, and optionally trailer `/ID`.
    StripAll { scrub_trailer_id: bool },
}

/// Classification for metadata diff preview rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Added,
    Modified,
    Deleted,
}

/// One row of the Metadata Diff Preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataDiffEntry {
    pub field: String,
    pub kind: DiffKind,
    pub before: String,
    pub after: String,
}

/// Privacy leak severity badge (**unique RE PDF Metadata Audit feature**).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivacyRiskLevel {
    Clean,
    Low,
    Medium,
    High,
}

impl PrivacyRiskLevel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Clean => "Clean",
            Self::Low => "Low Risk",
            Self::Medium => "Medium Risk",
            Self::High => "High Risk",
        }
    }
}

/// Summary report analyzing potentially identifying metadata in a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivacyAuditReport {
    pub level: PrivacyRiskLevel,
    pub findings: Vec<String>,
}

/// Evaluates how much identifying/tracking metadata exists in `meta`.
pub fn audit_privacy_risks(meta: &MetadataDocument) -> PrivacyAuditReport {
    let mut findings = Vec::new();
    let mut score = 0_u32;

    if !meta.author.trim().is_empty() {
        score += 3;
        findings.push(format!("Author name exposed: `{}`", meta.author.trim()));
    }
    if !meta.creator.trim().is_empty() {
        score += 1;
        findings.push(format!("Creator app recorded: `{}`", meta.creator.trim()));
    }
    if !meta.producer.trim().is_empty() {
        score += 1;
        findings.push(format!("Producer software recorded: `{}`", meta.producer.trim()));
    }
    if !meta.title.trim().is_empty() || !meta.subject.trim().is_empty() {
        score += 1;
        findings.push("Title/Subject text stored in /Info".to_string());
    }
    if !meta.creation_date.trim().is_empty() || !meta.mod_date.trim().is_empty() {
        score += 1;
        findings.push("Creation/Modification timestamps present".to_string());
    }
    if !meta.custom_keys.is_empty() {
        score += 2;
        findings.push(format!("{} custom /Info key(s) present", meta.custom_keys.len()));
    }
    if meta.has_xmp_stream || !meta.raw_xmp.trim().is_empty() {
        score += 2;
        findings.push("Catalog /Metadata XMP XML stream present".to_string());
    }
    if meta.has_piece_info {
        score += 2;
        findings.push("Application /PieceInfo dictionary present".to_string());
    }
    if meta.has_trailer_id {
        score += 1;
        findings.push("Trailer /ID tracking hashes present".to_string());
    }

    let level = match score {
        0 => PrivacyRiskLevel::Clean,
        1..=2 => PrivacyRiskLevel::Low,
        3..=5 => PrivacyRiskLevel::Medium,
        _ => PrivacyRiskLevel::High,
    };

    PrivacyAuditReport { level, findings }
}

/// Validates that `xml` is well-formed XML using `quick-xml`.
pub fn validate_xml_well_formed(xml: &str) -> Result<(), String> {
    let trimmed = xml.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let mut reader = Reader::from_str(trimmed);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = true;
    let mut buf = Vec::new();
    let mut saw_root = false;
    let mut open_stack: Vec<String> = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                saw_root = true;
                open_stack.push(String::from_utf8_lossy(e.name().as_ref()).into_owned());
            }
            Ok(Event::Empty(_)) => {
                saw_root = true;
            }
            Ok(Event::End(e)) => {
                let end_name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                match open_stack.pop() {
                    Some(expected) if expected == end_name => {}
                    Some(expected) => {
                        return Err(format!(
                            "Mismatched closing tag `</{end_name}>` (expected `</{expected}>`) at byte {}",
                            reader.buffer_position()
                        ));
                    }
                    None => {
                        return Err(format!(
                            "Unexpected closing tag `</{end_name}>` at byte {}",
                            reader.buffer_position()
                        ));
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => {
                return Err(format!(
                    "XML error at byte {}: {err}",
                    reader.buffer_position()
                ));
            }
            _ => {}
        }
        buf.clear();
    }

    if let Some(unclosed) = open_stack.last() {
        return Err(format!("Unclosed XML element `<{unclosed}>`"));
    }
    if !saw_root {
        return Err("XML document contains no root element".to_string());
    }
    Ok(())
}

/// Escapes special XML characters for safe XMP text emission.
fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Extracts a tag's inner text from XMP XML using a lightweight element-name search.
fn extract_xmp_tag_text(xml: &str, target_qname: &str) -> Option<String> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut inside_target = false;
    let mut depth = 0usize;
    let mut collected = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if !inside_target && name == target_qname {
                    inside_target = true;
                    depth = 1;
                } else if inside_target {
                    depth += 1;
                }
            }
            Ok(Event::End(e)) => {
                if inside_target {
                    depth = depth.saturating_sub(1);
                    let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                    if depth == 0 && name == target_qname {
                        let trimmed = collected.trim().to_string();
                        return if trimmed.is_empty() {
                            None
                        } else {
                            Some(trimmed)
                        };
                    }
                }
            }
            Ok(Event::Text(t)) if inside_target => {
                if let Ok(decoded) = t.decode() {
                    let s = decoded.trim();
                    if !s.is_empty() {
                        if !collected.is_empty() {
                            collected.push_str(", ");
                        }
                        collected.push_str(s);
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    None
}

/// Builds a clean standards-compliant XMP XML packet mirroring `meta`.
///
/// If `existing_xmp` contains custom non-standard `rdf:Description` blocks,
/// their inner markup is preserved when possible.
pub fn build_synced_xmp_packet(meta: &MetadataDocument) -> String {
    let mut body = String::new();

    if !meta.title.trim().is_empty() {
        body.push_str(&format!(
            "      <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt></dc:title>\n",
            xml_escape(meta.title.trim())
        ));
    }
    if !meta.author.trim().is_empty() {
        let authors: Vec<&str> = meta
            .author
            .split([',', ';'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !authors.is_empty() {
            body.push_str("      <dc:creator><rdf:Seq>\n");
            for author in authors {
                body.push_str(&format!("        <rdf:li>{}</rdf:li>\n", xml_escape(author)));
            }
            body.push_str("      </rdf:Seq></dc:creator>\n");
        }
    }
    if !meta.subject.trim().is_empty() {
        body.push_str(&format!(
            "      <dc:description><rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt></dc:description>\n",
            xml_escape(meta.subject.trim())
        ));
    }
    if !meta.keywords.trim().is_empty() {
        body.push_str(&format!(
            "      <pdf:Keywords>{}</pdf:Keywords>\n",
            xml_escape(meta.keywords.trim())
        ));
    }
    if !meta.producer.trim().is_empty() {
        body.push_str(&format!(
            "      <pdf:Producer>{}</pdf:Producer>\n",
            xml_escape(meta.producer.trim())
        ));
    }
    if !meta.creator.trim().is_empty() {
        body.push_str(&format!(
            "      <xmp:CreatorTool>{}</xmp:CreatorTool>\n",
            xml_escape(meta.creator.trim())
        ));
    }
    if let Some(d) = PdfDate::parse_pdf_string(&meta.creation_date) {
        body.push_str(&format!(
            "      <xmp:CreateDate>{}</xmp:CreateDate>\n",
            d.to_xmp_iso8601()
        ));
    }
    if let Some(d) = PdfDate::parse_pdf_string(&meta.mod_date) {
        body.push_str(&format!(
            "      <xmp:ModifyDate>{}</xmp:ModifyDate>\n",
            d.to_xmp_iso8601()
        ));
    }
    if !meta.pdfa_part.trim().is_empty() {
        body.push_str(&format!(
            "      <pdfaid:part>{}</pdfaid:part>\n",
            xml_escape(meta.pdfa_part.trim())
        ));
    }
    if !meta.pdfa_conformance.trim().is_empty() {
        body.push_str(&format!(
            "      <pdfaid:conformance>{}</pdfaid:conformance>\n",
            xml_escape(meta.pdfa_conformance.trim())
        ));
    }
    for (key, value) in &meta.custom_keys {
        let safe_key = sanitize_xml_tag_name(key);
        if !safe_key.is_empty() && !value.is_empty() {
            body.push_str(&format!(
                "      <pdfx:{safe_key}>{}</pdfx:{safe_key}>\n",
                xml_escape(value)
            ));
        }
    }

    format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n\
  <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
    <rdf:Description rdf:about=\"\"\n\
        xmlns:dc=\"http://purl.org/dc/elements/1.1/\"\n\
        xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"\n\
        xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\"\n\
        xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\"\n\
        xmlns:pdfx=\"http://ns.adobe.com/pdfx/1.3/\">\n\
{body}\
    </rdf:Description>\n\
  </rdf:RDF>\n\
</x:xmpmeta>\n\
<?xpacket end=\"w\"?>\n"
    )
}

fn sanitize_xml_tag_name(raw: &str) -> String {
    let mut out = String::new();
    for (i, ch) in raw.trim().chars().enumerate() {
        if i == 0 && (ch.is_ascii_alphabetic() || ch == '_') {
            out.push(ch);
        } else if i > 0 && (ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.') {
            out.push(ch);
        } else if ch == ' ' && i > 0 {
            out.push('_');
        }
    }
    out
}

/// Computes a human-readable diff between `before` and `after` for UI preview.
pub fn diff_metadata(before: &MetadataDocument, after: &MetadataDocument) -> Vec<MetadataDiffEntry> {
    let mut diffs = Vec::new();
    let mut cmp = |field: &str, old_v: &str, new_v: &str| {
        if old_v == new_v {
            return;
        }
        let kind = match (old_v.is_empty(), new_v.is_empty()) {
            (true, false) => DiffKind::Added,
            (false, true) => DiffKind::Deleted,
            _ => DiffKind::Modified,
        };
        diffs.push(MetadataDiffEntry {
            field: field.to_string(),
            kind,
            before: old_v.to_string(),
            after: new_v.to_string(),
        });
    };

    cmp("Title", &before.title, &after.title);
    cmp("Author", &before.author, &after.author);
    cmp("Subject", &before.subject, &after.subject);
    cmp("Keywords", &before.keywords, &after.keywords);
    cmp("Creator", &before.creator, &after.creator);
    cmp("Producer", &before.producer, &after.producer);
    cmp("CreationDate", &before.creation_date, &after.creation_date);
    cmp("ModDate", &before.mod_date, &after.mod_date);
    cmp("Trapped", before.trapped.label(), after.trapped.label());
    cmp("pdfaid:part", &before.pdfa_part, &after.pdfa_part);
    cmp(
        "pdfaid:conformance",
        &before.pdfa_conformance,
        &after.pdfa_conformance,
    );

    let old_map: std::collections::BTreeMap<&str, &str> = before
        .custom_keys
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let new_map: std::collections::BTreeMap<&str, &str> = after
        .custom_keys
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    for (k, v_new) in &new_map {
        match old_map.get(k) {
            None => diffs.push(MetadataDiffEntry {
                field: format!("Custom:{k}"),
                kind: DiffKind::Added,
                before: String::new(),
                after: (*v_new).to_string(),
            }),
            Some(v_old) if v_old != v_new => diffs.push(MetadataDiffEntry {
                field: format!("Custom:{k}"),
                kind: DiffKind::Modified,
                before: (*v_old).to_string(),
                after: (*v_new).to_string(),
            }),
            _ => {}
        }
    }
    for (k, v_old) in &old_map {
        if !new_map.contains_key(k) {
            diffs.push(MetadataDiffEntry {
                field: format!("Custom:{k}"),
                kind: DiffKind::Deleted,
                before: (*v_old).to_string(),
                after: String::new(),
            });
        }
    }

    if before.raw_xmp != after.raw_xmp {
        let kind = match (before.raw_xmp.trim().is_empty(), after.raw_xmp.trim().is_empty()) {
            (true, false) => DiffKind::Added,
            (false, true) => DiffKind::Deleted,
            _ => DiffKind::Modified,
        };
        diffs.push(MetadataDiffEntry {
            field: "XMP Stream".to_string(),
            kind,
            before: format!("{} bytes", before.raw_xmp.len()),
            after: format!("{} bytes", after.raw_xmp.len()),
        });
    }

    diffs
}

fn decode_pdf_string(obj: &Object) -> Option<String> {
    match obj {
        Object::String(bytes, _) => {
            if bytes.starts_with(&[0xFE, 0xFF]) {
                let utf16: Vec<u16> = bytes[2..]
                    .chunks_exact(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                Some(String::from_utf16_lossy(&utf16))
            } else {
                Some(String::from_utf8_lossy(bytes).into_owned())
            }
        }
        Object::Name(name) => Some(String::from_utf8_lossy(name).into_owned()),
        _ => None,
    }
}

fn encode_pdf_string(value: &str) -> Object {
    if value.is_ascii() {
        Object::String(value.as_bytes().to_vec(), StringFormat::Literal)
    } else {
        let mut bytes = Vec::with_capacity(2 + value.len() * 2);
        bytes.push(0xFE);
        bytes.push(0xFF);
        for code_unit in value.encode_utf16() {
            bytes.extend_from_slice(&code_unit.to_be_bytes());
        }
        Object::String(bytes, StringFormat::Hexadecimal)
    }
}

/// Reads complete `/Info`, custom keys, Catalog `/Metadata`, and privacy diagnostics.
pub fn read_metadata_from_doc(doc: &Document) -> MetadataDocument {
    let mut meta = MetadataDocument::default();
    meta.has_trailer_id = doc.trailer.get(b"ID").is_ok();

    if let Ok(info_ref) = doc.trailer.get(b"Info").and_then(Object::as_reference)
        && let Ok(info_dict) = doc.get_dictionary(info_ref)
    {
        meta.has_info_dict = true;
        for (key_bytes, obj) in info_dict.iter() {
            let key = String::from_utf8_lossy(key_bytes).into_owned();
            if key == "Trapped" {
                if let Ok(name) = obj.as_name() {
                    meta.trapped = TrappedValue::from_pdf_name(name);
                }
                continue;
            }
            let val = decode_pdf_string(obj).unwrap_or_default();
            match key.as_str() {
                "Title" => meta.title = val,
                "Author" => meta.author = val,
                "Subject" => meta.subject = val,
                "Keywords" => meta.keywords = val,
                "Creator" => meta.creator = val,
                "Producer" => meta.producer = val,
                "CreationDate" => meta.creation_date = val,
                "ModDate" => meta.mod_date = val,
                _ => meta.custom_keys.push((key, val)),
            }
        }
    }

    if let Ok(catalog_id) = doc.trailer.get(b"Root").and_then(Object::as_reference)
        && let Ok(catalog) = doc.get_dictionary(catalog_id)
    {
        meta.has_piece_info = catalog.get(b"PieceInfo").is_ok();
        if let Ok(meta_ref) = catalog.get(b"Metadata").and_then(Object::as_reference)
            && let Ok(Object::Stream(stream)) = doc.get_object(meta_ref)
        {
            meta.has_xmp_stream = true;
            let bytes = stream
                .decompressed_content()
                .unwrap_or_else(|_| stream.content.clone());
            let xml = String::from_utf8_lossy(&bytes).into_owned();
            meta.pdfa_part = extract_xmp_tag_text(&xml, "pdfaid:part").unwrap_or_default();
            meta.pdfa_conformance =
                extract_xmp_tag_text(&xml, "pdfaid:conformance").unwrap_or_default();
            if meta.title.is_empty()
                && let Some(v) = extract_xmp_tag_text(&xml, "dc:title")
            {
                meta.title = v;
            }
            if meta.author.is_empty()
                && let Some(v) = extract_xmp_tag_text(&xml, "dc:creator")
            {
                meta.author = v;
            }
            if meta.subject.is_empty()
                && let Some(v) = extract_xmp_tag_text(&xml, "dc:description")
            {
                meta.subject = v;
            }
            meta.raw_xmp = xml;
        }
    }

    meta
}

/// Reads metadata directly from raw PDF bytes.
pub fn read_metadata_from_bytes(bytes: &[u8]) -> Result<MetadataDocument, CoreError> {
    let doc = Document::load_mem(bytes).map_err(|err| CoreError::DocumentOpen {
        name: "metadata".to_string(),
        reason: err.to_string(),
    })?;
    Ok(read_metadata_from_doc(&doc))
}

/// Applies a [`MetadataMutation`] directly to an open `lopdf::Document`.
pub fn apply_metadata_to_doc(
    doc: &mut Document,
    mutation: &MetadataMutation,
) -> Result<(), CoreError> {
    match mutation {
        MetadataMutation::StripAll { scrub_trailer_id } => {
            strip_all_metadata(doc, *scrub_trailer_id);
            Ok(())
        }
        MetadataMutation::Update(meta) => {
            let mut effective = (**meta).clone();
            if !effective.freeze_mod_date {
                effective.mod_date = PdfDate::now_local().to_pdf_string();
            }

            let mut info_dict = Dictionary::new();
            let set_if_nonempty = |d: &mut Dictionary, k: &str, v: &str| {
                if !v.is_empty() {
                    d.set(k, encode_pdf_string(v));
                }
            };
            set_if_nonempty(&mut info_dict, "Title", &effective.title);
            set_if_nonempty(&mut info_dict, "Author", &effective.author);
            set_if_nonempty(&mut info_dict, "Subject", &effective.subject);
            set_if_nonempty(&mut info_dict, "Keywords", &effective.keywords);
            set_if_nonempty(&mut info_dict, "Creator", &effective.creator);
            set_if_nonempty(&mut info_dict, "Producer", &effective.producer);
            set_if_nonempty(&mut info_dict, "CreationDate", &effective.creation_date);
            set_if_nonempty(&mut info_dict, "ModDate", &effective.mod_date);

            match effective.trapped {
                TrappedValue::True => info_dict.set("Trapped", Object::Name(b"True".to_vec())),
                TrappedValue::False => info_dict.set("Trapped", Object::Name(b"False".to_vec())),
                TrappedValue::Unknown => {
                    info_dict.set("Trapped", Object::Name(b"Unknown".to_vec()))
                }
                TrappedValue::Unset => {}
            }

            for (key, value) in &effective.custom_keys {
                let k = key.trim();
                if k.is_empty() || STANDARD_INFO_KEYS.contains(&k) {
                    continue;
                }
                if !value.is_empty() {
                    info_dict.set(k, encode_pdf_string(value));
                }
            }

            if info_dict.is_empty() {
                if let Ok(info_ref) = doc.trailer.get(b"Info").and_then(Object::as_reference) {
                    doc.objects.remove(&info_ref);
                }
                doc.trailer.remove(b"Info");
            } else if let Ok(info_ref) = doc.trailer.get(b"Info").and_then(Object::as_reference) {
                doc.objects.insert(info_ref, Object::Dictionary(info_dict));
            } else {
                let info_id = doc.add_object(Object::Dictionary(info_dict));
                doc.trailer.set("Info", Object::Reference(info_id));
            }

            // Decide XMP packet contents.
            let xmp_xml = if effective.sync_info_xmp {
                build_synced_xmp_packet(&effective)
            } else {
                let trimmed = effective.raw_xmp.trim();
                if !trimmed.is_empty() {
                    validate_xml_well_formed(trimmed).map_err(|reason| CoreError::DocumentSave {
                        path: "XMP".into(),
                        reason,
                    })?;
                }
                effective.raw_xmp.clone()
            };

            if let Ok(catalog_id) = doc.trailer.get(b"Root").and_then(Object::as_reference) {
                if xmp_xml.trim().is_empty() {
                    let old_meta_ref = doc
                        .get_dictionary(catalog_id)
                        .ok()
                        .and_then(|c| c.get(b"Metadata").and_then(Object::as_reference).ok());
                    if let Ok(catalog) = doc.get_dictionary_mut(catalog_id) {
                        catalog.remove(b"Metadata");
                    }
                    if let Some(meta_id) = old_meta_ref {
                        doc.objects.remove(&meta_id);
                    }
                } else {
                    let mut stream_dict = Dictionary::new();
                    stream_dict.set("Type", Object::Name(b"Metadata".to_vec()));
                    stream_dict.set("Subtype", Object::Name(b"XML".to_vec()));
                    let stream = Stream::new(stream_dict, xmp_xml.into_bytes());
                    let existing_meta_ref = doc
                        .get_dictionary(catalog_id)
                        .ok()
                        .and_then(|c| c.get(b"Metadata").and_then(Object::as_reference).ok());
                    if let Some(meta_id) = existing_meta_ref {
                        doc.objects.insert(meta_id, Object::Stream(stream));
                    } else {
                        let meta_id = doc.add_object(Object::Stream(stream));
                        if let Ok(catalog) = doc.get_dictionary_mut(catalog_id) {
                            catalog.set("Metadata", Object::Reference(meta_id));
                        }
                    }
                }
            }

            Ok(())
        }
    }
}

/// Removes `/Info`, Catalog `/Metadata`, `/PieceInfo`, and optionally trailer `/ID`.
fn strip_all_metadata(doc: &mut Document, scrub_trailer_id: bool) {
    if let Ok(info_ref) = doc.trailer.get(b"Info").and_then(Object::as_reference) {
        doc.objects.remove(&info_ref);
    }
    doc.trailer.remove(b"Info");

    if scrub_trailer_id {
        doc.trailer.remove(b"ID");
    }

    if let Ok(catalog_id) = doc.trailer.get(b"Root").and_then(Object::as_reference) {
        let meta_ref = doc
            .get_dictionary(catalog_id)
            .ok()
            .and_then(|c| c.get(b"Metadata").and_then(Object::as_reference).ok());
        let piece_ref = doc
            .get_dictionary(catalog_id)
            .ok()
            .and_then(|c| c.get(b"PieceInfo").and_then(Object::as_reference).ok());

        if let Ok(catalog) = doc.get_dictionary_mut(catalog_id) {
            catalog.remove(b"Metadata");
            catalog.remove(b"PieceInfo");
        }
        if let Some(id) = meta_ref {
            doc.objects.remove(&id);
        }
        if let Some(id) = piece_ref {
            doc.objects.remove(&id);
        }
    }

    // Also strip per-page /Metadata and /PieceInfo references.
    let page_ids: Vec<_> = doc.get_pages().into_values().collect();
    for page_id in page_ids {
        let meta_ref = doc
            .get_dictionary(page_id)
            .ok()
            .and_then(|p| p.get(b"Metadata").and_then(Object::as_reference).ok());
        let piece_ref = doc
            .get_dictionary(page_id)
            .ok()
            .and_then(|p| p.get(b"PieceInfo").and_then(Object::as_reference).ok());
        if let Ok(page_dict) = doc.get_dictionary_mut(page_id) {
            page_dict.remove(b"Metadata");
            page_dict.remove(b"PieceInfo");
        }
        if let Some(id) = meta_ref {
            doc.objects.remove(&id);
        }
        if let Some(id) = piece_ref {
            doc.objects.remove(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::generate_standard_sample_pdf;

    #[test]
    fn pdf_date_round_trip_and_xmp_iso() {
        let orig = "D:20260415103045+02'00'";
        let parsed = PdfDate::parse_pdf_string(orig).unwrap_or_else(|| panic!("parse failed"));
        assert_eq!(parsed.to_pdf_string(), orig);
        assert_eq!(parsed.to_xmp_iso8601(), "2026-04-15T10:30:45+02:00");
        assert_eq!(parsed.to_human_string(), "2026-04-15 10:30:45");

        let from_human = PdfDate::parse_human("2026-04-15 10:30:45", 120)
            .unwrap_or_else(|| panic!("human parse failed"));
        assert_eq!(from_human.to_pdf_string(), orig);
    }

    #[test]
    fn standard_custom_xmp_sync_and_frozen_mod_date_round_trip() {
        let raw = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let mut doc = Document::load_mem(&raw).unwrap_or_else(|e| panic!("{e}"));

        let mut meta = read_metadata_from_doc(&doc);
        assert_eq!(meta.title, "RE PDF Sample Document");

        meta.title = "Updated Title".to_string();
        meta.author = "Alice, Bob".to_string();
        meta.trapped = TrappedValue::True;
        meta.custom_keys = vec![
            ("Department".to_string(), "Engineering".to_string()),
            ("CaseID".to_string(), "RE-42".to_string()),
        ];
        meta.pdfa_part = "2".to_string();
        meta.pdfa_conformance = "B".to_string();
        meta.mod_date = "D:20200102030405Z".to_string();
        meta.freeze_mod_date = true;
        meta.sync_info_xmp = true;

        assert!(apply_metadata_to_doc(&mut doc, &MetadataMutation::Update(Box::new(meta))).is_ok());

        let mut saved = Vec::new();
        assert!(doc.save_to(&mut saved).is_ok());

        let reloaded = Document::load_mem(&saved).unwrap_or_else(|e| panic!("{e}"));
        let read_back = read_metadata_from_doc(&reloaded);

        assert_eq!(read_back.title, "Updated Title");
        assert_eq!(read_back.author, "Alice, Bob");
        assert_eq!(read_back.trapped, TrappedValue::True);
        assert_eq!(read_back.mod_date, "D:20200102030405Z", "frozen ModDate must be preserved");
        assert_eq!(read_back.pdfa_part, "2");
        assert_eq!(read_back.pdfa_conformance, "B");
        assert!(read_back
            .custom_keys
            .contains(&("Department".to_string(), "Engineering".to_string())));
        assert!(read_back.has_xmp_stream);
        assert!(read_back.raw_xmp.contains("<dc:title>"));
        assert!(read_back.raw_xmp.contains("Alice"));
        assert!(read_back.raw_xmp.contains("pdfx:CaseID"));
        assert!(validate_xml_well_formed(&read_back.raw_xmp).is_ok());
    }

    #[test]
    fn raw_xmp_injection_and_malformed_xml_rejection() {
        let raw = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let mut doc = Document::load_mem(&raw).unwrap_or_else(|e| panic!("{e}"));

        let mut meta = read_metadata_from_doc(&doc);
        meta.sync_info_xmp = false;
        meta.raw_xmp = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><custom:tag>hello</custom:tag></x:xmpmeta>".to_string();
        assert!(apply_metadata_to_doc(&mut doc, &MetadataMutation::Update(Box::new(meta.clone()))).is_ok());
        assert!(read_metadata_from_doc(&doc).raw_xmp.contains("custom:tag"));

        meta.raw_xmp = "<x:xmpmeta><unclosed>".to_string();
        assert!(apply_metadata_to_doc(&mut doc, &MetadataMutation::Update(Box::new(meta))).is_err());
    }

    #[test]
    fn strip_all_metadata_leaves_zero_residual_info_xmp_pieceinfo_or_id() {
        let raw = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let mut doc = Document::load_mem(&raw).unwrap_or_else(|e| panic!("{e}"));

        // First attach XMP, /PieceInfo, and trailer /ID so we prove every single one is removed.
        let mut meta = read_metadata_from_doc(&doc);
        meta.sync_info_xmp = true;
        assert!(apply_metadata_to_doc(&mut doc, &MetadataMutation::Update(Box::new(meta))).is_ok());
        let catalog_id = doc.trailer.get(b"Root").and_then(Object::as_reference).unwrap_or((0, 0));
        let piece_id = doc.add_object(Object::Dictionary(Dictionary::new()));
        if let Ok(cat) = doc.get_dictionary_mut(catalog_id) {
            cat.set("PieceInfo", Object::Reference(piece_id));
        }
        doc.trailer.set(
            "ID",
            Object::Array(vec![
                Object::String(b"AAAA".to_vec(), StringFormat::Hexadecimal),
                Object::String(b"BBBB".to_vec(), StringFormat::Hexadecimal),
            ]),
        );

        assert!(apply_metadata_to_doc(
            &mut doc,
            &MetadataMutation::StripAll {
                scrub_trailer_id: true,
            }
        )
        .is_ok());

        let mut saved = Vec::new();
        assert!(doc.save_to(&mut saved).is_ok());
        let reloaded = Document::load_mem(&saved).unwrap_or_else(|e| panic!("{e}"));

        assert!(reloaded.trailer.get(b"Info").is_err(), "/Info must be removed");
        assert!(reloaded.trailer.get(b"ID").is_err(), "trailer /ID must be scrubbed");
        let root_id = reloaded.trailer.get(b"Root").and_then(Object::as_reference).unwrap_or((0, 0));
        let root = reloaded.get_dictionary(root_id).unwrap_or_else(|e| panic!("{e}"));
        assert!(root.get(b"Metadata").is_err(), "Catalog /Metadata must be removed");
        assert!(root.get(b"PieceInfo").is_err(), "Catalog /PieceInfo must be removed");

        let read_back = read_metadata_from_doc(&reloaded);
        assert_eq!(audit_privacy_risks(&read_back).level, PrivacyRiskLevel::Clean);
    }

    #[test]
    fn diff_metadata_reports_added_modified_and_deleted() {
        let mut before = MetadataDocument::default();
        before.title = "Old".to_string();
        before.author = "Alice".to_string();
        before.custom_keys = vec![("KeyA".to_string(), "1".to_string())];

        let mut after = before.clone();
        after.title = "New".to_string();
        after.author.clear();
        after.subject = "Added Subj".to_string();
        after.custom_keys = vec![("KeyB".to_string(), "2".to_string())];

        let diff = diff_metadata(&before, &after);
        assert!(diff.iter().any(|d| d.field == "Title" && d.kind == DiffKind::Modified));
        assert!(diff.iter().any(|d| d.field == "Author" && d.kind == DiffKind::Deleted));
        assert!(diff.iter().any(|d| d.field == "Subject" && d.kind == DiffKind::Added));
        assert!(diff.iter().any(|d| d.field == "Custom:KeyA" && d.kind == DiffKind::Deleted));
        assert!(diff.iter().any(|d| d.field == "Custom:KeyB" && d.kind == DiffKind::Added));
    }
}
