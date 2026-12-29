//! Two-Stage Atomic Save Pipeline combining PDFium (Stage 1) and `lopdf` (Stage 2).
//!
//! - **Stage 1:** Caller serializes visual/object mutations from PDFium into a
//!   `Vec<u8>` buffer.
//! - **Stage 2:** This module validates and passes the buffer through `lopdf`
//!   (where Phase 3 will apply `/Info` + XMP metadata mutations and sanitization),
//!   writes to `<dest>.repdf.tmp`, flushes and verifies the saved file, and
//!   atomically replaces `<dest>`.

use crate::error::CoreError;
use crate::metadata::{MetadataMutation, apply_metadata_to_doc};
use lopdf::Document;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Optional Stage 2 structural/metadata passes executed during save.
#[derive(Debug, Default, Clone)]
pub struct Stage2SaveOptions {
    /// Whether to run `lopdf` object compression during Stage 2.
    pub compress: bool,
    /// When true, prunes unreferenced objects, renumbers IDs, and compresses all streams.
    pub optimize: bool,
    /// Optional metadata update or complete metadata strip applied atomically on save.
    pub metadata_mutation: Option<MetadataMutation>,
}

/// Computes the sibling temporary file path used for atomic replacement.
pub fn atomic_temp_path(target_path: &Path) -> PathBuf {
    let mut tmp_name = target_path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "document.pdf".into());
    tmp_name.push(".repdf.tmp");
    match target_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    }
}

/// Runs Stage 2 (`lopdf` load/verify/hook) and writes `stage1_bytes` atomically
/// to `target_path`.
///
/// On Windows, callers must close any open PDFium file handle referencing
/// `target_path` before calling `replace_destination`, or pass `None` to
/// execute the close hook right before `fs::rename`.
pub fn commit_stage2_atomic<F>(
    stage1_bytes: &[u8],
    target_path: &Path,
    options: &Stage2SaveOptions,
    before_replace: F,
) -> Result<(), CoreError>
where
    F: FnOnce(),
{
    // Stage 2: parse through `lopdf`, apply metadata/sanitization mutations, and re-serialize.
    let mut doc = Document::load_mem(stage1_bytes).map_err(|err| CoreError::DocumentSave {
        path: target_path.to_path_buf(),
        reason: format!("Stage 2 lopdf validation failed: {err}"),
    })?;

    let final_bytes = if doc.is_encrypted()
        && options.metadata_mutation.is_none()
        && !options.optimize
        && !options.compress
    {
        // Preserve already-encrypted V4/V5 streams verbatim so lopdf re-serialization
        // never corrupts active AES-256 / AES-128 crypt filters on save.
        stage1_bytes.to_vec()
    } else {
        if let Some(ref mutation) = options.metadata_mutation {
            apply_metadata_to_doc(&mut doc, mutation)?;
        }

        if options.optimize {
            doc.prune_objects();
            doc.renumber_objects();
            doc.compress();
        } else if options.compress {
            doc.compress();
        }

        let mut buf = Vec::with_capacity(stage1_bytes.len());
        doc.save_to(&mut buf)
            .map_err(|err| CoreError::DocumentSave {
                path: target_path.to_path_buf(),
                reason: format!("Stage 2 lopdf serialization failed: {err}"),
            })?;
        buf
    };

    if !final_bytes.starts_with(b"%PDF-") || final_bytes.len() < 32 {
        return Err(CoreError::DocumentSave {
            path: target_path.to_path_buf(),
            reason: "Output buffer did not contain a valid PDF header".to_string(),
        });
    }

    let tmp_path = atomic_temp_path(target_path);
    if let Some(parent) = target_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| CoreError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    {
        let mut tmp_file = File::create(&tmp_path).map_err(|source| CoreError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        tmp_file
            .write_all(&final_bytes)
            .map_err(|source| CoreError::Io {
                path: tmp_path.clone(),
                source,
            })?;
        tmp_file.sync_all().map_err(|source| CoreError::Io {
            path: tmp_path.clone(),
            source,
        })?;
    }

    // Verify temp file length on disk before touching the original document.
    let written_len = fs::metadata(&tmp_path)
        .map_err(|source| CoreError::Io {
            path: tmp_path.clone(),
            source,
        })?
        .len();
    if written_len != final_bytes.len() as u64 {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::DocumentSave {
            path: target_path.to_path_buf(),
            reason: format!(
                "Temp file verification failed: expected {} bytes, found {written_len}",
                final_bytes.len()
            ),
        });
    }

    // Release any open reader handle (Windows locks files open for reading during rename).
    before_replace();

    fs::rename(&tmp_path, target_path).map_err(|source| CoreError::DocumentSave {
        path: target_path.to_path_buf(),
        reason: format!(
            "Failed to replace destination atomically (verified copy kept at `{}`): {source}",
            tmp_path.display()
        ),
    })?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::generate_standard_sample_pdf;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn stage2_atomic_save_round_trips_and_leaves_no_temp_file() {
        let bytes = match generate_standard_sample_pdf() {
            Ok(b) => b,
            Err(e) => panic!("fixture error: {e}"),
        };

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "repdf_save_test_{}_{nanos}",
            std::process::id()
        ));
        let dest = dir.join("doc.pdf");
        let tmp = atomic_temp_path(&dest);

        let mut hook_called = false;
        let res = commit_stage2_atomic(&bytes, &dest, &Stage2SaveOptions::default(), || {
            hook_called = true;
        });
        assert!(res.is_ok(), "save failed: {res:?}");
        assert!(hook_called);
        assert!(dest.is_file());
        assert!(!tmp.exists(), "temp file should be renamed away");

        let reloaded = Document::load(&dest);
        let _ = fs::remove_dir_all(&dir);
        let reloaded = match reloaded {
            Ok(d) => d,
            Err(e) => panic!("failed to reload saved PDF: {e}"),
        };
        assert_eq!(reloaded.get_pages().len(), 3);
    }

    #[test]
    fn rejects_invalid_stage1_bytes_without_touching_destination() {
        let tmp_path = std::env::temp_dir().join("repdf_invalid_stage1_never_written.pdf");
        let res = commit_stage2_atomic(b"not a pdf", &tmp_path, &Stage2SaveOptions::default(), || {});
        assert!(res.is_err());
        assert!(!tmp_path.exists());
    }

    #[test]
    fn stage2_applies_metadata_update_and_total_strip() {
        use crate::metadata::{
            MetadataDocument, PrivacyRiskLevel, audit_privacy_risks, read_metadata_from_doc,
        };

        let bytes = match generate_standard_sample_pdf() {
            Ok(b) => b,
            Err(e) => panic!("fixture error: {e}"),
        };
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "repdf_save_meta_{}_{nanos}",
            std::process::id()
        ));
        let dest = dir.join("meta.pdf");

        let mut meta = MetadataDocument::default();
        meta.title = "Stage 2 Title".to_string();
        meta.author = "RE PDF QA".to_string();
        meta.sync_info_xmp = true;
        meta.mod_date = "D:20250501120000Z".to_string();
        meta.freeze_mod_date = true;

        let update_opts = Stage2SaveOptions {
            compress: false,
            optimize: false,
            metadata_mutation: Some(MetadataMutation::Update(Box::new(meta))),
        };
        assert!(commit_stage2_atomic(&bytes, &dest, &update_opts, || {}).is_ok());

        let reloaded = Document::load(&dest).unwrap_or_else(|e| panic!("{e}"));
        let read_back = read_metadata_from_doc(&reloaded);
        assert_eq!(read_back.title, "Stage 2 Title");
        assert_eq!(read_back.author, "RE PDF QA");
        assert_eq!(read_back.mod_date, "D:20250501120000Z");
        assert!(read_back.has_xmp_stream);

        let updated_bytes = fs::read(&dest).unwrap_or_else(|e| panic!("{e}"));
        let strip_opts = Stage2SaveOptions {
            compress: false,
            optimize: false,
            metadata_mutation: Some(MetadataMutation::StripAll {
                scrub_trailer_id: true,
            }),
        };
        assert!(commit_stage2_atomic(&updated_bytes, &dest, &strip_opts, || {}).is_ok());

        let stripped = Document::load(&dest).unwrap_or_else(|e| panic!("{e}"));
        let _ = fs::remove_dir_all(&dir);
        assert!(stripped.trailer.get(b"Info").is_err());
        assert!(stripped.trailer.get(b"ID").is_err());
        assert_eq!(
            audit_privacy_risks(&read_metadata_from_doc(&stripped)).level,
            PrivacyRiskLevel::Clean
        );
    }

    #[test]
    fn stage2_preserves_aes256_encryption_intact() {
        use crate::security::{EncryptionMode, SecuritySettings, apply_security_settings, inspect_security, remove_security};
        let src = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let settings = SecuritySettings {
            user_password: "secret".to_string(),
            owner_password: "owner".to_string(),
            mode: EncryptionMode::Aes256,
            ..SecuritySettings::default()
        };
        let locked = apply_security_settings(&src, None, &settings).unwrap_or_else(|e| panic!("{e}"));
        let dest = std::env::temp_dir().join(format!("repdf_enc_save_{}.pdf", std::process::id()));
        assert!(commit_stage2_atomic(&locked, &dest, &Stage2SaveOptions::default(), || {}).is_ok());
        let saved = fs::read(&dest).unwrap_or_else(|e| panic!("{e}"));
        let _ = fs::remove_file(&dest);
        assert!(inspect_security(&saved).is_encrypted);
        assert!(remove_security(&saved, "wrong").is_err());
        assert!(remove_security(&saved, "secret").is_ok());
    }
}
