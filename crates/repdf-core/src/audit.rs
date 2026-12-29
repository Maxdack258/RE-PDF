//! PDF Space Audit, advanced Optimizer (image downsampling/recompression, hidden data
//! removal, stream compression), and basic PDF/A-2b conformance validation.

use crate::error::CoreError;
use image::ImageFormat;
use lopdf::{Document, Object, Stream};
use std::collections::BTreeMap;
use std::io::Cursor;

/// High-level storage bucket reported by [`audit_pdf_space`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SpaceAuditCategory {
    Images,
    Fonts,
    ContentStreams,
    Metadata,
    Annotations,
    Other,
}

impl SpaceAuditCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::Images => "Images",
            Self::Fonts => "Fonts",
            Self::ContentStreams => "Content Streams",
            Self::Metadata => "Metadata / XMP",
            Self::Annotations => "Annotations / Forms",
            Self::Other => "Structure & Other",
        }
    }
}

/// Breakdown of disk bytes by object category.
#[derive(Debug, Clone, PartialEq)]
pub struct SpaceAuditReport {
    pub total_bytes: u64,
    pub object_count: usize,
    pub page_count: usize,
    pub buckets: Vec<(SpaceAuditCategory, usize, u64)>,
    pub largest_objects: Vec<(u32, String, u64)>,
}

/// Options for advanced PDF optimization.
#[derive(Debug, Clone)]
pub struct OptimizeOptions {
    pub prune_unused: bool,
    pub renumber: bool,
    pub compress_streams: bool,
    pub discard_metadata: bool,
    pub discard_piece_info: bool,
    /// When set, downsamples oversized raster images above this pixel dimension to JPEG.
    pub max_image_dim_px: Option<u32>,
    pub jpeg_quality: u8,
}

impl Default for OptimizeOptions {
    fn default() -> Self {
        Self {
            prune_unused: true,
            renumber: true,
            compress_streams: true,
            discard_metadata: false,
            discard_piece_info: true,
            max_image_dim_px: Some(1600),
            jpeg_quality: 80,
        }
    }
}

/// One diagnostic row emitted by [`validate_pdfa_2b`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfACheckItem {
    pub id: &'static str,
    pub label: &'static str,
    pub passed: bool,
    pub detail: String,
}

fn classify_object(obj: &Object) -> (SpaceAuditCategory, u64) {
    match obj {
        Object::Stream(s) => {
            let size = s.content.len() as u64;
            let subtype = s.dict.get(b"Subtype").and_then(Object::as_name).ok();
            let typ = s.dict.get(b"Type").and_then(Object::as_name).ok();
            let cat = if subtype == Some(b"Image") {
                SpaceAuditCategory::Images
            } else if typ == Some(b"Metadata") {
                SpaceAuditCategory::Metadata
            } else if s.dict.has(b"Length1") || s.dict.has(b"FontName") {
                SpaceAuditCategory::Fonts
            } else {
                SpaceAuditCategory::ContentStreams
            };
            (cat, size)
        }
        Object::Dictionary(d) => {
            let typ = d.get(b"Type").and_then(Object::as_name).ok();
            let cat = if typ == Some(b"Font") || typ == Some(b"FontDescriptor") {
                SpaceAuditCategory::Fonts
            } else if typ == Some(b"Annot") {
                SpaceAuditCategory::Annotations
            } else {
                SpaceAuditCategory::Other
            };
            (cat, 64)
        }
        _ => (SpaceAuditCategory::Other, 16),
    }
}

/// Audits how many bytes are consumed by images, fonts, streams, metadata, and annotations.
pub fn audit_pdf_space(bytes: &[u8]) -> Result<SpaceAuditReport, CoreError> {
    let doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "audit".to_string(),
        reason: e.to_string(),
    })?;
    let mut map: BTreeMap<SpaceAuditCategory, (usize, u64)> = BTreeMap::new();
    let mut largest: Vec<(u32, String, u64)> = Vec::new();
    for (&(num, _), obj) in &doc.objects {
        let (cat, sz) = classify_object(obj);
        let entry = map.entry(cat).or_insert((0, 0));
        entry.0 += 1;
        entry.1 += sz;
        if sz >= 256 {
            largest.push((num, cat.label().to_string(), sz));
        }
    }
    largest.sort_by(|a, b| b.2.cmp(&a.2));
    largest.truncate(8);
    let buckets = map.into_iter().map(|(c, (cnt, sz))| (c, cnt, sz)).collect();
    Ok(SpaceAuditReport {
        total_bytes: bytes.len() as u64,
        object_count: doc.objects.len(),
        page_count: doc.get_pages().len(),
        buckets,
        largest_objects: largest,
    })
}

fn try_downsample_image_stream(stream: &mut Stream, max_dim: u32, quality: u8) -> bool {
    if stream.dict.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Image") {
        return false;
    }
    let filter = stream.dict.get(b"Filter").and_then(Object::as_name).ok();
    if filter != Some(b"DCTDecode") {
        return false;
    }
    let Ok(img) = image::load_from_memory_with_format(&stream.content, ImageFormat::Jpeg) else {
        return false;
    };
    let (w, h) = (img.width(), img.height());
    if w <= max_dim && h <= max_dim {
        return false;
    }
    let resized = img.resize(max_dim, max_dim, image::imageops::FilterType::Triangle);
    let mut encoded = Vec::new();
    let mut cursor = Cursor::new(&mut encoded);
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut cursor, quality.clamp(30, 95));
    if enc.encode_image(&resized.to_rgb8()).is_err() || encoded.len() >= stream.content.len() {
        return false;
    }
    stream.dict.set("Width", resized.width() as i64);
    stream.dict.set("Height", resized.height() as i64);
    stream.dict.set("ColorSpace", "DeviceRGB");
    stream.dict.set("BitsPerComponent", 8i64);
    stream.dict.set("Filter", "DCTDecode");
    stream.dict.set("Length", encoded.len() as i64);
    stream.content = encoded;
    true
}

/// Runs advanced PDF optimization returning `(optimized_bytes, before_bytes, after_bytes)`.
pub fn optimize_pdf_advanced(
    bytes: &[u8],
    opts: &OptimizeOptions,
) -> Result<(Vec<u8>, u64, u64), CoreError> {
    let mut doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "optimize".to_string(),
        reason: e.to_string(),
    })?;
    let before = bytes.len() as u64;

    if let Some(max_dim) = opts.max_image_dim_px {
        let ids: Vec<_> = doc.objects.keys().copied().collect();
        for id in ids {
            if let Ok(Object::Stream(st)) = doc.get_object_mut(id) {
                let _ = try_downsample_image_stream(st, max_dim, opts.jpeg_quality);
            }
        }
    }

    if opts.discard_metadata {
        doc.trailer.remove(b"Info");
        if let Ok(root_id) = doc.trailer.get(b"Root").and_then(Object::as_reference)
            && let Ok(cat) = doc.get_dictionary_mut(root_id)
        {
            cat.remove(b"Metadata");
        }
    }
    if opts.discard_piece_info {
        if let Ok(root_id) = doc.trailer.get(b"Root").and_then(Object::as_reference)
            && let Ok(cat) = doc.get_dictionary_mut(root_id)
        {
            cat.remove(b"PieceInfo");
        }
        let page_ids: Vec<_> = doc.get_pages().into_values().collect();
        for pid in page_ids {
            if let Ok(pd) = doc.get_dictionary_mut(pid) {
                pd.remove(b"PieceInfo");
            }
        }
    }

    if opts.prune_unused {
        doc.prune_objects();
    }
    if opts.renumber {
        doc.renumber_objects();
    }
    if opts.compress_streams {
        doc.compress();
    }

    let mut out = Vec::with_capacity(bytes.len());
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "optimize".into(),
        reason: e.to_string(),
    })?;
    let after = out.len() as u64;
    Ok((out, before, after))
}

/// Validates key baseline **PDF/A-2b** archival conformance requirements.
pub fn validate_pdfa_2b(bytes: &[u8]) -> Vec<PdfACheckItem> {
    let Ok(doc) = Document::load_mem(bytes) else {
        return vec![PdfACheckItem {
            id: "parse",
            label: "Valid PDF syntax",
            passed: false,
            detail: "Document could not be parsed by lopdf.".to_string(),
        }];
    };
    let catalog = doc.catalog().ok();
    let has_encrypt = doc.trailer.has(b"Encrypt");
    let has_xmp = catalog.is_some_and(|c| c.has(b"Metadata"));
    let has_output_intents = catalog.is_some_and(|c| c.has(b"OutputIntents"));
    let has_js = doc.objects.values().any(|obj| {
        obj.as_dict().is_ok_and(|d| {
            d.get(b"S").and_then(Object::as_name).ok() == Some(b"JavaScript")
                || d.has(b"JS")
        })
    });
    let mut unembedded_fonts = 0usize;
    let mut total_fonts = 0usize;
    for obj in doc.objects.values() {
        if let Ok(d) = obj.as_dict()
            && d.get(b"Type").and_then(Object::as_name).ok() == Some(b"Font")
        {
            total_fonts += 1;
            let has_fd = d.has(b"FontDescriptor");
            if !has_fd {
                unembedded_fonts += 1;
            }
        }
    }
    let version_ok = doc.version.as_str() <= "1.7";

    vec![
        PdfACheckItem {
            id: "version",
            label: "PDF header version <= 1.7",
            passed: version_ok,
            detail: format!("Detected version {}", doc.version),
        },
        PdfACheckItem {
            id: "no_encrypt",
            label: "Unencrypted document",
            passed: !has_encrypt,
            detail: if has_encrypt {
                "Encryption is forbidden in PDF/A-2b.".to_string()
            } else {
                "No /Encrypt dictionary present.".to_string()
            },
        },
        PdfACheckItem {
            id: "xmp",
            label: "Catalog XMP /Metadata stream",
            passed: has_xmp,
            detail: if has_xmp {
                "XMP metadata packet found.".to_string()
            } else {
                "Missing Catalog /Metadata stream (enable XMP in Metadata Manager).".to_string()
            },
        },
        PdfACheckItem {
            id: "output_intents",
            label: "Color OutputIntents profile",
            passed: has_output_intents,
            detail: if has_output_intents {
                "Catalog /OutputIntents present.".to_string()
            } else {
                "Missing /OutputIntents ICC profile dictionary.".to_string()
            },
        },
        PdfACheckItem {
            id: "no_js",
            label: "No embedded JavaScript",
            passed: !has_js,
            detail: if has_js {
                "JavaScript actions detected (not allowed in PDF/A).".to_string()
            } else {
                "No /JavaScript actions detected.".to_string()
            },
        },
        PdfACheckItem {
            id: "fonts",
            label: "Font descriptors / embedding",
            passed: unembedded_fonts == 0,
            detail: if total_fonts == 0 {
                "No font dictionaries found.".to_string()
            } else if unembedded_fonts == 0 {
                format!("All {total_fonts} font(s) include descriptors.")
            } else {
                format!("{unembedded_fonts} of {total_fonts} font(s) lack embedded descriptors.")
            },
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::generate_standard_sample_pdf;

    #[test]
    fn audits_space_optimizes_and_validates_pdfa() {
        let src = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let audit = audit_pdf_space(&src).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(audit.page_count, 3);
        assert!(audit.total_bytes > 0);
        assert!(!audit.buckets.is_empty());

        let (opt, before, after) = optimize_pdf_advanced(&src, &OptimizeOptions::default())
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(before, src.len() as u64);
        assert_eq!(after, opt.len() as u64);

        let checks = validate_pdfa_2b(&opt);
        assert!(checks.iter().any(|c| c.id == "no_encrypt" && c.passed));
        assert!(checks.iter().any(|c| c.id == "no_js" && c.passed));
    }
}
