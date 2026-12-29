//! PDF Standard Security Handler inspection, AES-256 / AES-128 / RC4-128 encryption,
//! permission management, and password removal backed by `lopdf`.

use crate::error::CoreError;
use lopdf::encryption::crypt_filters::{Aes128CryptFilter, Aes256CryptFilter, CryptFilter};
use lopdf::{Document, EncryptionState, EncryptionVersion, Object, Permissions};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Supported PDF encryption cipher modes when protecting a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EncryptionMode {
    #[default]
    Aes256,
    Aes128,
    Rc4_128,
}

impl EncryptionMode {
    pub const ALL: [Self; 3] = [Self::Aes256, Self::Aes128, Self::Rc4_128];

    pub fn label(self) -> &'static str {
        match self {
            Self::Aes256 => "AES-256 (PDF 2.0 / V5)",
            Self::Aes128 => "AES-128 (V4)",
            Self::Rc4_128 => "RC4-128 (Legacy V2)",
        }
    }
}

/// Summary of a PDF's current encryption dictionary and permission flags.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecuritySummary {
    pub is_encrypted: bool,
    pub version: i64,
    pub revision: i64,
    pub key_length_bits: i64,
    pub cipher_label: String,
    pub can_print: bool,
    pub can_modify: bool,
    pub can_copy: bool,
    pub can_annotate: bool,
    pub can_fill_forms: bool,
    pub can_extract_accessibility: bool,
    pub can_assemble: bool,
}

/// Desired encryption and permission settings to apply to a PDF.
#[derive(Debug, Clone)]
pub struct SecuritySettings {
    pub user_password: String,
    pub owner_password: String,
    pub mode: EncryptionMode,
    pub can_print: bool,
    pub can_modify: bool,
    pub can_copy: bool,
    pub can_annotate: bool,
    pub can_fill_forms: bool,
    pub can_assemble: bool,
}

impl Default for SecuritySettings {
    fn default() -> Self {
        Self {
            user_password: String::new(),
            owner_password: String::new(),
            mode: EncryptionMode::Aes256,
            can_print: true,
            can_modify: true,
            can_copy: true,
            can_annotate: true,
            can_fill_forms: true,
            can_assemble: true,
        }
    }
}

fn build_permissions(s: &SecuritySettings) -> Permissions {
    let mut p = Permissions::empty();
    if s.can_print {
        p |= Permissions::PRINTABLE | Permissions::PRINTABLE_IN_HIGH_QUALITY;
    }
    if s.can_modify {
        p |= Permissions::MODIFIABLE;
    }
    if s.can_copy {
        p |= Permissions::COPYABLE | Permissions::COPYABLE_FOR_ACCESSIBILITY;
    }
    if s.can_annotate {
        p |= Permissions::ANNOTABLE;
    }
    if s.can_fill_forms {
        p |= Permissions::FILLABLE;
    }
    if s.can_assemble {
        p |= Permissions::ASSEMBLABLE;
    }
    p
}

/// Inspects a PDF's encryption metadata and permission bits without modifying bytes.
pub fn inspect_security(bytes: &[u8]) -> SecuritySummary {
    let Ok(doc) = Document::load_mem(bytes) else {
        return SecuritySummary {
            can_print: true,
            can_modify: true,
            can_copy: true,
            can_annotate: true,
            can_fill_forms: true,
            can_extract_accessibility: true,
            can_assemble: true,
            cipher_label: "Unreadable / Password-locked".to_string(),
            ..SecuritySummary::default()
        };
    };

    let Ok(enc_obj) = doc.trailer.get(b"Encrypt") else {
        return SecuritySummary {
            is_encrypted: false,
            cipher_label: "None (unencrypted)".to_string(),
            can_print: true,
            can_modify: true,
            can_copy: true,
            can_annotate: true,
            can_fill_forms: true,
            can_extract_accessibility: true,
            can_assemble: true,
            ..SecuritySummary::default()
        };
    };

    let enc_dict = match enc_obj {
        Object::Dictionary(d) => Some(d),
        Object::Reference(rid) => doc.get_dictionary(*rid).ok(),
        _ => None,
    };
    let Some(ed) = enc_dict else {
        return SecuritySummary {
            is_encrypted: true,
            cipher_label: "Encrypted (unknown)".to_string(),
            ..SecuritySummary::default()
        };
    };

    let version = ed.get(b"V").and_then(|o| o.as_i64()).unwrap_or(0);
    let revision = ed.get(b"R").and_then(|o| o.as_i64()).unwrap_or(0);
    let key_length_bits = ed.get(b"Length").and_then(|o| o.as_i64()).unwrap_or(match version {
        5 => 256,
        4 | 2 => 128,
        _ => 40,
    });
    let p_bits = ed.get(b"P").and_then(|o| o.as_i64()).unwrap_or(-1) as u32;
    let cipher_label = match (version, key_length_bits) {
        (5, _) => "AES-256".to_string(),
        (4, _) => "AES-128 / V4".to_string(),
        (2, len) => format!("RC4-{len}"),
        (1, _) => "RC4-40".to_string(),
        _ => format!("V{version} R{revision}"),
    };

    SecuritySummary {
        is_encrypted: true,
        version,
        revision,
        key_length_bits,
        cipher_label,
        can_print: (p_bits & (1 << 2)) != 0,
        can_modify: (p_bits & (1 << 3)) != 0,
        can_copy: (p_bits & (1 << 4)) != 0,
        can_annotate: (p_bits & (1 << 5)) != 0,
        can_fill_forms: (p_bits & (1 << 8)) != 0,
        can_extract_accessibility: (p_bits & (1 << 9)) != 0,
        can_assemble: (p_bits & (1 << 10)) != 0,
    }
}

/// Applies AES-256, AES-128, or RC4-128 password protection and permissions to a PDF.
pub fn apply_security_settings(
    bytes: &[u8],
    current_password: Option<&str>,
    settings: &SecuritySettings,
) -> Result<Vec<u8>, CoreError> {
    if settings.user_password.is_empty() && settings.owner_password.is_empty() {
        return Err(CoreError::DocumentSave {
            path: "security".into(),
            reason: "Provide at least a user or owner password.".to_string(),
        });
    }

    let mut doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "security".to_string(),
        reason: e.to_string(),
    })?;
    if doc.is_encrypted() {
        let pw = current_password.unwrap_or("");
        doc.decrypt(pw).map_err(|e| CoreError::DocumentOpen {
            name: "security".to_string(),
            reason: format!("Could not decrypt existing PDF: {e}"),
        })?;
    }

    let permissions = build_permissions(settings);
    let owner_pw = if settings.owner_password.is_empty() {
        &settings.user_password
    } else {
        &settings.owner_password
    };
    let user_pw = &settings.user_password;
    let mut key_buf = [0u8; 32];

    let version = match settings.mode {
        EncryptionMode::Aes256 => {
            getrandom::fill(&mut key_buf).map_err(|e| CoreError::DocumentSave {
                path: "security".into(),
                reason: format!("OS CSPRNG failed: {e}"),
            })?;
            let filter: Arc<dyn CryptFilter> = Arc::new(Aes256CryptFilter);
            EncryptionVersion::V5 {
                encrypt_metadata: true,
                crypt_filters: BTreeMap::from([(b"StdCF".to_vec(), filter)]),
                file_encryption_key: &key_buf,
                stream_filter: b"StdCF".to_vec(),
                string_filter: b"StdCF".to_vec(),
                owner_password: owner_pw,
                user_password: user_pw,
                permissions,
            }
        }
        EncryptionMode::Aes128 => {
            let filter: Arc<dyn CryptFilter> = Arc::new(Aes128CryptFilter);
            EncryptionVersion::V4 {
                document: &doc,
                encrypt_metadata: true,
                crypt_filters: BTreeMap::from([(b"StdCF".to_vec(), filter)]),
                stream_filter: b"StdCF".to_vec(),
                string_filter: b"StdCF".to_vec(),
                owner_password: owner_pw,
                user_password: user_pw,
                permissions,
            }
        }
        EncryptionMode::Rc4_128 => EncryptionVersion::V2 {
            document: &doc,
            owner_password: owner_pw,
            user_password: user_pw,
            key_length: 128,
            permissions,
        },
    };

    let state = EncryptionState::try_from(version).map_err(|e| CoreError::DocumentSave {
        path: "security".into(),
        reason: format!("Failed to initialize encryption state: {e}"),
    })?;
    doc.encrypt(&state).map_err(|e| CoreError::DocumentSave {
        path: "security".into(),
        reason: format!("Encryption failed: {e}"),
    })?;

    let mut out = Vec::with_capacity(bytes.len() + 256);
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "security".into(),
        reason: e.to_string(),
    })?;
    Ok(out)
}

/// Removes password protection and `/Encrypt` metadata from a PDF using `password`.
pub fn remove_security(bytes: &[u8], password: &str) -> Result<Vec<u8>, CoreError> {
    let mut doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "security".to_string(),
        reason: e.to_string(),
    })?;
    if doc.is_encrypted() {
        doc.decrypt(password).map_err(|e| CoreError::DocumentOpen {
            name: "security".to_string(),
            reason: format!("Incorrect password or unsupported encryption: {e}"),
        })?;
    }
    doc.trailer.remove(b"Encrypt");
    let mut out = Vec::with_capacity(bytes.len());
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "security".into(),
        reason: e.to_string(),
    })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::generate_standard_sample_pdf;

    #[test]
    fn encrypts_aes256_inspects_permissions_and_removes_security() {
        let src = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        assert!(!inspect_security(&src).is_encrypted);

        let settings = SecuritySettings {
            user_password: "open-me".to_string(),
            owner_password: "admin".to_string(),
            mode: EncryptionMode::Aes256,
            can_print: true,
            can_modify: false,
            can_copy: false,
            can_annotate: true,
            can_fill_forms: true,
            can_assemble: false,
        };
        let encrypted = apply_security_settings(&src, None, &settings).unwrap_or_else(|e| panic!("{e}"));
        let info = inspect_security(&encrypted);
        assert!(info.is_encrypted);
        assert_eq!(info.version, 5);
        assert!(info.can_print);
        assert!(!info.can_copy);
        assert!(!info.can_modify);

        let decrypted = remove_security(&encrypted, "admin").unwrap_or_else(|e| panic!("{e}"));
        assert!(!inspect_security(&decrypted).is_encrypted);
    }
}
