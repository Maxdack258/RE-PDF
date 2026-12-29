//! Dynamic PDFium binary discovery and initialization.
//!
//! Locates `pdfium.dll` next to the running executable, via the
//! [`PDFIUM_DLL_ENV_VAR`] environment variable, or inside configurable
//! development directories (defaulting to `vendor/pdfium`).

use crate::error::CoreError;
use pdfium_render::prelude::Pdfium;
use std::path::{Path, PathBuf};

/// Environment variable overriding where `pdfium.dll` is loaded from.
///
/// May point either directly to `pdfium.dll` or to a directory containing it.
pub const PDFIUM_DLL_ENV_VAR: &str = "REPDF_PDFIUM_PATH";

/// Platform library filename expected by PDFium (`pdfium.dll` on Windows).
pub fn platform_library_name() -> std::ffi::OsString {
    Pdfium::pdfium_platform_library_name()
}

/// Configuration controlling how [`locate_pdfium_library`] searches for PDFium.
#[derive(Debug, Clone, Default)]
pub struct PdfiumSearchConfig {
    /// Highest-priority explicit file or directory path.
    pub explicit_path: Option<PathBuf>,
    /// Optional environment override value (defaults to reading `REPDF_PDFIUM_PATH`).
    pub env_override: Option<PathBuf>,
    /// Optional directory containing the executable (defaults to `current_exe().parent()`).
    pub exe_dir: Option<PathBuf>,
    /// Additional development fallback directories or library paths.
    pub dev_paths: Vec<PathBuf>,
}

impl PdfiumSearchConfig {
    /// Builds the default search configuration for the current process.
    pub fn from_environment() -> Self {
        let env_override = std::env::var_os(PDFIUM_DLL_ENV_VAR)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);

        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));

        let mut dev_paths = Vec::new();
        if let Some(dir) = &exe_dir {
            // Typical Cargo layout: <workspace>/target/{debug,release}/repdf-ui.exe
            if let Some(workspace_root) = dir.parent().and_then(Path::parent) {
                dev_paths.push(workspace_root.join("vendor").join("pdfium"));
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            dev_paths.push(cwd.join("vendor").join("pdfium"));
        }

        Self {
            explicit_path: None,
            env_override,
            exe_dir,
            dev_paths,
        }
    }

    /// Returns a configuration with an explicit file or directory path checked first.
    pub fn with_explicit_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.explicit_path = Some(path.into());
        self
    }

    /// Appends a development fallback directory or library file path.
    pub fn with_dev_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.dev_paths.push(path.into());
        self
    }
}

/// Resolves a file or directory path into a candidate library file path.
fn resolve_candidate(path: &Path, lib_name: &std::ffi::OsStr) -> PathBuf {
    if path.is_dir() {
        return path.join(lib_name);
    }
    // If the path does not exist yet, treat paths without a matching library
    // extension (`.dll`/`.so`/`.dylib`) as directories for clearer diagnostics.
    let is_library_file = path.file_name() == Some(lib_name)
        || path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll")
                || ext.eq_ignore_ascii_case("so")
                || ext.eq_ignore_ascii_case("dylib"));
    if is_library_file {
        path.to_path_buf()
    } else {
        path.join(lib_name)
    }
}

/// Returns the deduplicated, priority-ordered list of candidate PDFium paths.
pub fn candidate_pdfium_paths(config: &PdfiumSearchConfig) -> Vec<PathBuf> {
    let lib_name = platform_library_name();
    let mut candidates = Vec::new();

    let mut push_unique = |path: PathBuf| {
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    };

    if let Some(explicit) = &config.explicit_path {
        push_unique(resolve_candidate(explicit, &lib_name));
    }

    if let Some(env_path) = &config.env_override {
        push_unique(resolve_candidate(env_path, &lib_name));
    }

    if let Some(exe_dir) = &config.exe_dir {
        push_unique(exe_dir.join(&lib_name));
        // Standard macOS `.app` bundle layout: RE PDF.app/Contents/Frameworks/libpdfium.dylib
        if let Some(contents_dir) = exe_dir.parent() {
            push_unique(contents_dir.join("Frameworks").join(&lib_name));
        }
    }

    for dev_path in &config.dev_paths {
        push_unique(resolve_candidate(dev_path, &lib_name));
    }

    candidates
}

/// Locates an existing PDFium shared library using `config`.
///
/// Does **not** call `LoadLibrary`—safe to run in unit tests without native binaries.
pub fn locate_pdfium_library(config: &PdfiumSearchConfig) -> Result<PathBuf, CoreError> {
    let candidates = candidate_pdfium_paths(config);
    for candidate in &candidates {
        if candidate.is_file() {
            return Ok(candidate.clone());
        }
    }
    Err(CoreError::PdfiumNotFound {
        searched_paths: candidates,
    })
}

/// Dynamically binds to and initializes PDFium from an exact library path.
///
/// Call this on the dedicated document/render worker thread in multi-threaded apps.
pub fn load_pdfium_from_path(library_path: &Path) -> Result<Pdfium, CoreError> {
    let bindings = Pdfium::bind_to_library(library_path).map_err(|source| CoreError::PdfiumInit {
        path: library_path.to_path_buf(),
        source,
    })?;
    Ok(Pdfium::new(bindings))
}

/// Locates `pdfium.dll` using `config` and initializes a [`Pdfium`] instance.
pub fn load_pdfium(config: &PdfiumSearchConfig) -> Result<Pdfium, CoreError> {
    let path = locate_pdfium_library(config)?;
    load_pdfium_from_path(&path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "repdf_loader_test_{label}_{}_{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn search_order_prioritizes_explicit_env_exe_then_dev() {
        let lib_name = platform_library_name();
        let config = PdfiumSearchConfig {
            explicit_path: Some(PathBuf::from("explicit_dir")),
            env_override: Some(PathBuf::from("env_dir/pdfium.dll")),
            exe_dir: Some(PathBuf::from("exe_dir")),
            dev_paths: vec![PathBuf::from("dev_dir"), PathBuf::from("exe_dir")],
        };

        let candidates = candidate_pdfium_paths(&config);
        assert_eq!(candidates.len(), 5, "duplicate exe_dir should be deduplicated (plus bundle Frameworks)");
        assert_eq!(candidates[0], PathBuf::from("explicit_dir").join(&lib_name));
        assert_eq!(candidates[1], PathBuf::from("env_dir/pdfium.dll"));
        assert_eq!(candidates[2], PathBuf::from("exe_dir").join(&lib_name));
        assert_eq!(candidates[3], PathBuf::from("Frameworks").join(&lib_name));
        assert_eq!(candidates[4], PathBuf::from("dev_dir").join(&lib_name));
    }

    #[test]
    fn missing_library_returns_actionable_error() {
        let missing = unique_temp_dir("missing");
        let config = PdfiumSearchConfig {
            explicit_path: Some(missing.clone()),
            env_override: None,
            exe_dir: None,
            dev_paths: Vec::new(),
        };

        let err = locate_pdfium_library(&config);
        let _ = fs::remove_dir_all(&missing);

        let err = match err {
            Ok(path) => panic!("expected PdfiumNotFound, got {path:?}"),
            Err(err) => err,
        };

        let message = err.to_string();
        let expected_lib = if cfg!(target_os = "macos") {
            "libpdfium.dylib"
        } else if cfg!(target_os = "windows") {
            "pdfium.dll"
        } else {
            "libpdfium.so"
        };
        let expected_script = if cfg!(target_os = "windows") {
            "fetch-pdfium.ps1"
        } else {
            "fetch-pdfium.sh"
        };
        assert!(message.contains(expected_lib), "message: {message}");
        assert!(message.contains(expected_script), "message: {message}");
        assert!(message.contains(PDFIUM_DLL_ENV_VAR), "message: {message}");
        assert!(
            message.contains(&missing.display().to_string()),
            "message should list searched path: {message}"
        );
    }

    #[test]
    fn locates_library_in_directory_and_prefers_higher_priority() {
        let first_dir = unique_temp_dir("first");
        let second_dir = unique_temp_dir("second");
        let lib_name = platform_library_name();
        let first_dll = first_dir.join(&lib_name);
        let second_dll = second_dir.join(&lib_name);

        let write_first = fs::write(&first_dll, b"stub1");
        let write_second = fs::write(&second_dll, b"stub2");
        assert!(write_first.is_ok() && write_second.is_ok());

        let config = PdfiumSearchConfig {
            explicit_path: Some(first_dir.clone()),
            env_override: None,
            exe_dir: Some(second_dir.clone()),
            dev_paths: Vec::new(),
        };

        let located = locate_pdfium_library(&config);
        let _ = fs::remove_dir_all(&first_dir);
        let _ = fs::remove_dir_all(&second_dir);

        assert_eq!(located.ok(), Some(first_dll));
    }
}
