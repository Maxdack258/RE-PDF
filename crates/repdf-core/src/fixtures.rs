//! Deterministic `lopdf` sample PDF generator for automated testing.
//!
//! Avoids committing binary PDF blobs to the repository while giving unit and
//! integration tests reproducible multi-page documents with text, vector
//! geometry, and `/Info` metadata.

use crate::error::CoreError;
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use std::path::Path;

/// A4 page width in PDF points (210 mm).
pub const A4_WIDTH_PT: f32 = 595.0;
/// A4 page height in PDF points (297 mm).
pub const A4_HEIGHT_PT: f32 = 842.0;

/// Options controlling deterministic test PDF generation.
#[derive(Debug, Clone)]
pub struct SampleFixtureOptions {
    /// Number of pages to emit (must be >= 1).
    pub page_count: usize,
    /// `/Info` `/Title` value.
    pub title: String,
    /// `/Info` `/Author` value.
    pub author: String,
    /// `/Info` `/Subject` value.
    pub subject: String,
    /// `/Info` `/Keywords` value.
    pub keywords: String,
    /// `/Info` `/Creator` value.
    pub creator: String,
    /// `/Info` `/Producer` value.
    pub producer: String,
    /// Fixed PDF date string (`D:YYYYMMDDHHmmSSOHH'mm'`) for deterministic bytes.
    pub creation_date: String,
    /// Fixed PDF date string (`D:YYYYMMDDHHmmSSOHH'mm'`) for deterministic bytes.
    pub mod_date: String,
    /// Whether to include sample vector rectangles on each page.
    pub include_vector_rect: bool,
    /// Whether to include sample text operators on each page.
    pub include_text: bool,
}

impl Default for SampleFixtureOptions {
    fn default() -> Self {
        Self {
            page_count: 3,
            title: "RE PDF Sample Document".to_string(),
            author: "RE PDF Test Suite".to_string(),
            subject: "Deterministic fixture with text, vectors, and metadata".to_string(),
            keywords: "re-pdf, fixture, testing, rust".to_string(),
            creator: "repdf-core::fixtures".to_string(),
            producer: "lopdf".to_string(),
            creation_date: "D:20260101120000+00'00'".to_string(),
            mod_date: "D:20260101120000+00'00'".to_string(),
            include_vector_rect: true,
            include_text: true,
        }
    }
}

/// Generates a deterministic multi-page sample PDF into memory using `lopdf`.
///
/// Each page uses A4 dimensions (`595 x 842` pt) and includes text (`Helvetica`
/// Type1) and vector rectangles styled in the RE PDF palette when enabled.
pub fn generate_sample_pdf(options: &SampleFixtureOptions) -> Result<Vec<u8>, CoreError> {
    if options.page_count == 0 {
        return Err(CoreError::FixtureGeneration(
            "page_count must be at least 1".to_string(),
        ));
    }

    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();

    let font_regular_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });

    let font_bold_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica-Bold",
        "Encoding" => "WinAnsiEncoding",
    });

    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => font_regular_id,
            "F2" => font_bold_id,
        },
    });

    let mut page_ids = Vec::with_capacity(options.page_count);
    for page_idx in 0..options.page_count {
        let page_num = page_idx + 1;
        let ops = build_page_operations(page_num, options);
        let content = Content { operations: ops };
        let encoded = content
            .encode()
            .map_err(|err| CoreError::FixtureGeneration(err.to_string()))?;

        let content_id = doc.add_object(Stream::new(Dictionary::new(), encoded));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), A4_WIDTH_PT.into(), A4_HEIGHT_PT.into()],
            "Resources" => resources_id,
            "Contents" => content_id,
        });
        page_ids.push(Object::Reference(page_id));
    }

    let pages_dict = dictionary! {
        "Type" => "Pages",
        "Kids" => page_ids,
        "Count" => options.page_count as i64,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));

    let info_id = doc.add_object(dictionary! {
        "Title" => Object::string_literal(options.title.as_bytes()),
        "Author" => Object::string_literal(options.author.as_bytes()),
        "Subject" => Object::string_literal(options.subject.as_bytes()),
        "Keywords" => Object::string_literal(options.keywords.as_bytes()),
        "Creator" => Object::string_literal(options.creator.as_bytes()),
        "Producer" => Object::string_literal(options.producer.as_bytes()),
        "CreationDate" => Object::string_literal(options.creation_date.as_bytes()),
        "ModDate" => Object::string_literal(options.mod_date.as_bytes()),
    });

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });

    doc.trailer.set("Root", catalog_id);
    doc.trailer.set("Info", info_id);

    let mut buffer = Vec::new();
    doc.save_to(&mut buffer)
        .map_err(|err| CoreError::FixtureGeneration(err.to_string()))?;
    Ok(buffer)
}

/// Generates the standard 3-page sample PDF fixture with text, vectors, and metadata.
pub fn generate_standard_sample_pdf() -> Result<Vec<u8>, CoreError> {
    generate_sample_pdf(&SampleFixtureOptions::default())
}

/// Writes generated fixture PDF bytes to disk.
pub fn write_fixture_to_path(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| CoreError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    std::fs::write(path, bytes).map_err(|source| CoreError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn build_page_operations(page_num: usize, options: &SampleFixtureOptions) -> Vec<Operation> {
    let mut ops = Vec::new();

    if options.include_vector_rect {
        // Warm paper background frame with muted border (#B1ADA1 -> 0.694, 0.678, 0.631)
        ops.push(Operation::new("q", vec![]));
        ops.push(Operation::new("RG", vec![0.694.into(), 0.678.into(), 0.631.into()]));
        ops.push(Operation::new("w", vec![1.0.into()]));
        ops.push(Operation::new(
            "re",
            vec![36.into(), 36.into(), 523.into(), 770.into()],
        ));
        ops.push(Operation::new("S", vec![]));
        ops.push(Operation::new("Q", vec![]));

        // Terracotta accent bar (#C15F3C -> 0.757, 0.373, 0.235)
        ops.push(Operation::new("q", vec![]));
        ops.push(Operation::new("rg", vec![0.757.into(), 0.373.into(), 0.235.into()]));
        ops.push(Operation::new("RG", vec![0.165.into(), 0.157.into(), 0.145.into()]));
        ops.push(Operation::new("w", vec![0.75.into()]));
        let box_y = 620.0 - ((page_num - 1) as f32 * 40.0).min(120.0);
        ops.push(Operation::new(
            "re",
            vec![60.into(), box_y.into(), 160.into(), 64.into()],
        ));
        ops.push(Operation::new("B", vec![]));
        ops.push(Operation::new("Q", vec![]));
    }

    if options.include_text {
        let heading = format!("{} - Page {} of {}", options.title, page_num, options.page_count);
        let body = format!(
            "Sample paragraph on page {page_num} for layout, coordinate, and editing tests."
        );
        let footer = format!("Fixture Author: {} | RE PDF", options.author);

        ops.push(Operation::new("BT", vec![]));
        ops.push(Operation::new("rg", vec![0.165.into(), 0.157.into(), 0.145.into()]));
        ops.push(Operation::new("Tf", vec!["F2".into(), 20.into()]));
        ops.push(Operation::new("Td", vec![60.into(), 750.into()]));
        ops.push(Operation::new("Tj", vec![Object::string_literal(heading.as_bytes())]));
        ops.push(Operation::new("ET", vec![]));

        ops.push(Operation::new("BT", vec![]));
        ops.push(Operation::new("rg", vec![0.165.into(), 0.157.into(), 0.145.into()]));
        ops.push(Operation::new("Tf", vec!["F1".into(), 12.into()]));
        ops.push(Operation::new("Td", vec![60.into(), 716.into()]));
        ops.push(Operation::new("Tj", vec![Object::string_literal(body.as_bytes())]));
        ops.push(Operation::new("ET", vec![]));

        ops.push(Operation::new("BT", vec![]));
        ops.push(Operation::new("rg", vec![0.42.into(), 0.40.into(), 0.37.into()]));
        ops.push(Operation::new("Tf", vec!["F1".into(), 9.into()]));
        ops.push(Operation::new("Td", vec![60.into(), 54.into()]));
        ops.push(Operation::new("Tj", vec![Object::string_literal(footer.as_bytes())]));
        ops.push(Operation::new("ET", vec![]));
    }

    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_fixture_is_deterministic_and_multipage() {
        let first = generate_standard_sample_pdf();
        let second = generate_standard_sample_pdf();
        let (first, second) = match (first, second) {
            (Ok(a), Ok(b)) => (a, b),
            (Err(e), _) | (_, Err(e)) => panic!("fixture generation failed: {e}"),
        };

        assert!(first.starts_with(b"%PDF-1.5"));
        assert_eq!(first, second, "fixture output must be deterministic byte-for-byte");

        let doc = match Document::load_mem(&first) {
            Ok(d) => d,
            Err(e) => panic!("lopdf failed to reload generated fixture: {e}"),
        };
        assert_eq!(doc.get_pages().len(), 3);
    }

    #[test]
    fn standard_fixture_contains_expected_metadata_text_and_vectors() {
        let bytes = match generate_standard_sample_pdf() {
            Ok(b) => b,
            Err(e) => panic!("fixture generation failed: {e}"),
        };
        let doc = match Document::load_mem(&bytes) {
            Ok(d) => d,
            Err(e) => panic!("lopdf failed to reload generated fixture: {e}"),
        };

        let info_ref = match doc.trailer.get(b"Info").and_then(Object::as_reference) {
            Ok(r) => r,
            Err(e) => panic!("missing trailer /Info reference: {e}"),
        };
        let info = match doc.get_dictionary(info_ref) {
            Ok(d) => d,
            Err(e) => panic!("missing /Info dictionary: {e}"),
        };

        let title = info.get(b"Title").and_then(Object::as_str).ok();
        let author = info.get(b"Author").and_then(Object::as_str).ok();
        assert_eq!(title, Some(b"RE PDF Sample Document".as_slice()));
        assert_eq!(author, Some(b"RE PDF Test Suite".as_slice()));

        let first_page_id = match doc.get_pages().get(&1).copied() {
            Some(id) => id,
            None => panic!("page 1 missing"),
        };
        let raw_content = doc.get_page_content(first_page_id);
        let decoded = match Content::decode(&raw_content) {
            Ok(c) => c,
            Err(e) => panic!("failed to decode page 1 content: {e}"),
        };

        assert!(decoded.operations.iter().any(|op| op.operator == "Tj"));
        assert!(decoded.operations.iter().any(|op| op.operator == "re"));
        assert!(decoded.operations.iter().any(|op| op.operator == "B"));
    }

    #[test]
    fn zero_page_count_is_rejected() {
        let options = SampleFixtureOptions {
            page_count: 0,
            ..SampleFixtureOptions::default()
        };
        assert!(generate_sample_pdf(&options).is_err());
    }
}
