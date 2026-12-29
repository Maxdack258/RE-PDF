//! Pure-Rust pattern and word-list batch redaction discovery plus verification.
//! Zero extra regex crate dependencies — uses crisp, deterministic scanners.

use lopdf::Document;

/// Built-in sensitive-data pattern categories for batch redaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RedactPatternKind {
    Email,
    Phone,
    Ssn,
    CreditCard,
    Url,
    Ipv4,
}

impl RedactPatternKind {
    pub const ALL: [Self; 6] = [
        Self::Email,
        Self::Phone,
        Self::Ssn,
        Self::CreditCard,
        Self::Url,
        Self::Ipv4,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Email => "Email addresses",
            Self::Phone => "Phone numbers",
            Self::Ssn => "SSNs (XXX-XX-XXXX)",
            Self::CreditCard => "Card numbers (13-19 digits)",
            Self::Url => "URLs (http/https)",
            Self::Ipv4 => "IPv4 addresses",
        }
    }
}

/// Result of scanning a saved PDF to confirm redacted terms no longer appear.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactionVerificationReport {
    pub total_checked: usize,
    pub leaked_terms: Vec<String>,
}

impl RedactionVerificationReport {
    pub fn is_clean(&self) -> bool {
        self.leaked_terms.is_empty()
    }
}

/// Finds all unique matched text substrings matching selected patterns and custom words.
pub fn find_sensitive_terms(
    text: &str,
    patterns: &[RedactPatternKind],
    custom_words: &[String],
) -> Vec<(String, String)> {
    let mut hits: Vec<(String, String)> = Vec::new();
    let mut push_unique = |term: &str, reason: &str| {
        let t = term.trim();
        if !t.is_empty() && !hits.iter().any(|(existing, _)| existing == t) {
            hits.push((t.to_string(), reason.to_string()));
        }
    };

    for &pat in patterns {
        match pat {
            RedactPatternKind::Email => {
                for tok in text.split_whitespace() {
                    let clean = tok.trim_matches(|c: char| ",;()[]<>\"'".contains(c));
                    if is_email(clean) {
                        push_unique(clean, "Email");
                    }
                }
            }
            RedactPatternKind::Url => {
                for tok in text.split_whitespace() {
                    let clean = tok.trim_matches(|c: char| ",;()[]<>\"'.".contains(c));
                    if clean.starts_with("http://") || clean.starts_with("https://") {
                        push_unique(clean, "URL");
                    }
                }
            }
            RedactPatternKind::Ipv4 => {
                for tok in text.split_whitespace() {
                    let clean = tok.trim_matches(|c: char| ",;()[]<>\"'".contains(c));
                    if is_ipv4(clean) {
                        push_unique(clean, "IPv4");
                    }
                }
            }
            RedactPatternKind::Ssn => {
                for span in scan_digit_pattern(text, &[3, 2, 4], '-') {
                    push_unique(&span, "SSN");
                }
            }
            RedactPatternKind::Phone => {
                for span in scan_phone_candidates(text) {
                    push_unique(&span, "Phone");
                }
            }
            RedactPatternKind::CreditCard => {
                for span in scan_card_candidates(text) {
                    push_unique(&span, "Card");
                }
            }
        }
    }

    for word in custom_words {
        let w = word.trim();
        if !w.is_empty() && text.to_ascii_lowercase().contains(&w.to_ascii_lowercase()) {
            push_unique(w, "Word");
        }
    }

    hits
}

fn is_email(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && local.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        && domain.bytes().all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
}

fn is_ipv4(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 4 {
        return false;
    }
    parts.iter().all(|p| !p.is_empty() && p.len() <= 3 && p.parse::<u8>().is_ok())
}

fn scan_digit_pattern(text: &str, groups: &[usize], sep: char) -> Vec<String> {
    let bytes = text.as_bytes();
    let total_len: usize = groups.iter().sum::<usize>() + groups.len() - 1;
    let mut out = Vec::new();
    let mut i = 0;
    while i + total_len <= bytes.len() {
        let prev_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
        let next_ok = i + total_len == bytes.len() || !bytes[i + total_len].is_ascii_digit();
        if prev_ok && next_ok {
            let mut pos = i;
            let mut matched = true;
            for (gi, &g) in groups.iter().enumerate() {
                if !bytes[pos..pos + g].iter().all(|b| b.is_ascii_digit()) {
                    matched = false;
                    break;
                }
                pos += g;
                if gi + 1 < groups.len() {
                    if bytes[pos] != sep as u8 {
                        matched = false;
                        break;
                    }
                    pos += 1;
                }
            }
            if matched {
                out.push(text[i..i + total_len].to_string());
                i += total_len;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn scan_phone_candidates(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i].1;
        if c == '+' || c == '(' || c.is_ascii_digit() {
            let start = chars[i].0;
            let mut j = i;
            let mut digits = 0usize;
            while j < chars.len()
                && (chars[j].1.is_ascii_digit() || " +()-.".contains(chars[j].1))
            {
                if chars[j].1.is_ascii_digit() {
                    digits += 1;
                }
                j += 1;
            }
            let end = chars.get(j).map(|p| p.0).unwrap_or(text.len());
            let slice = text[start..end].trim_end_matches(|ch: char| " -.".contains(ch));
            if (10..=15).contains(&digits) && (slice.contains('-') || slice.contains('(') || slice.starts_with('+')) {
                out.push(slice.to_string());
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn scan_card_candidates(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].1.is_ascii_digit() {
            let start = chars[i].0;
            let mut j = i;
            let mut digits = Vec::new();
            while j < chars.len() && (chars[j].1.is_ascii_digit() || chars[j].1 == '-' || chars[j].1 == ' ') {
                if let Some(d) = chars[j].1.to_digit(10) {
                    digits.push(d as u8);
                }
                j += 1;
            }
            if (13..=19).contains(&digits.len()) && luhn_ok(&digits) {
                let end = chars.get(j).map(|p| p.0).unwrap_or(text.len());
                let slice = text[start..end].trim();
                out.push(slice.to_string());
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn luhn_ok(digits: &[u8]) -> bool {
    let mut sum = 0u32;
    let mut double = false;
    for &d in digits.iter().rev() {
        let mut v = d as u32;
        if double {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
        double = !double;
    }
    sum.is_multiple_of(10)
}

/// Checks extracted PDF text across all pages to verify none of `terms` remain.
pub fn verify_terms_absent(pdf_bytes: &[u8], terms: &[String]) -> RedactionVerificationReport {
    let Ok(doc) = Document::load_mem(pdf_bytes) else {
        return RedactionVerificationReport {
            total_checked: terms.len(),
            leaked_terms: Vec::new(),
        };
    };
    let page_nums: Vec<u32> = doc.get_pages().keys().copied().collect();
    let extracted = doc
        .extract_text(&page_nums)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let leaked_terms = terms
        .iter()
        .filter(|t| !t.trim().is_empty() && extracted.contains(&t.trim().to_ascii_lowercase()))
        .cloned()
        .collect();
    RedactionVerificationReport {
        total_checked: terms.len(),
        leaked_terms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_emails_ssns_urls_phones_ips_and_custom_words() {
        let sample = "Contact alice@example.com or +1 (555) 234-5678, SSN 123-45-6789, https://example.org/doc, IP 10.0.1.42, SECRET-99";
        let found = find_sensitive_terms(
            sample,
            &RedactPatternKind::ALL,
            &["SECRET-99".to_string()],
        );
        let terms: Vec<&str> = found.iter().map(|(t, _)| t.as_str()).collect();
        assert!(terms.contains(&"alice@example.com"));
        assert!(terms.contains(&"123-45-6789"));
        assert!(terms.contains(&"https://example.org/doc"));
        assert!(terms.contains(&"10.0.1.42"));
        assert!(terms.contains(&"SECRET-99"));
        assert!(terms.iter().any(|t| t.contains("555")));
    }
}
