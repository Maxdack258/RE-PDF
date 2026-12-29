//! Domain error types for `repdf-core`.

use std::path::PathBuf;
use thiserror::Error;

/// Errors returned by `repdf-core` operations.
#[derive(Debug, Error)]
pub enum CoreError {
    /// The platform PDFium shared library could not be located in any configured search path.
    #[error(
        "Could not find `{lib_name}`.\n{hint}\nSet `{env_var}` to override its path.\n\
         Searched locations:\n{formatted_paths}",
        lib_name = platform_lib_hint().0,
        hint = platform_lib_hint().1,
        env_var = crate::pdfium_loader::PDFIUM_DLL_ENV_VAR,
        formatted_paths = format_search_paths(.searched_paths)
    )]
    PdfiumNotFound {
        /// Ordered list of paths checked while locating PDFium.
        searched_paths: Vec<PathBuf>,
    },

    /// `pdfium.dll` was found, but binding or initializing PDFium failed.
    #[error("Failed to initialize PDFium from `{path}`: {source}")]
    PdfiumInit {
        /// Path to the library that failed to bind or initialize.
        path: PathBuf,
        /// Underlying `pdfium-render` error.
        #[source]
        source: pdfium_render::prelude::PdfiumError,
    },

    /// Opening a PDF document failed.
    #[error("Failed to open `{name}`: {reason}")]
    DocumentOpen {
        /// Display name or file path of the document.
        name: String,
        /// Human-readable error message.
        reason: String,
    },

    /// Document requires a password or the provided password was rejected.
    #[error("Password required to open `{name}`")]
    PasswordRequired {
        /// Display name or file path of the document.
        name: String,
    },

    /// Rasterizing a page failed.
    #[error("Failed to render page {page_number}: {reason}")]
    RenderFailed {
        /// 1-based page number for display.
        page_number: usize,
        /// Human-readable error message.
        reason: String,
    },

    /// Background PDFium worker channel closed unexpectedly.
    #[error("PDF worker thread is unavailable")]
    WorkerDisconnected,

    /// Saving a PDF document failed.
    #[error("Failed to save `{path}`: {reason}")]
    DocumentSave {
        /// Destination file path.
        path: PathBuf,
        /// Human-readable error message.
        reason: String,
    },

    /// Failed to read or write a file on disk.
    #[error("I/O error accessing `{path}`: {source}")]
    Io {
        /// Target file path.
        path: PathBuf,
        /// Underlying operating-system I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Failed to encode or save a generated PDF fixture.
    #[error("Failed to generate PDF fixture: {0}")]
    FixtureGeneration(String),
}

fn platform_lib_hint() -> (&'static str, &'static str) {
    if cfg!(target_os = "macos") {
        (
            "libpdfium.dylib",
            "Run `./scripts/fetch-pdfium.sh --copy-to-debug` to download the macOS PDFium binary.",
        )
    } else if cfg!(target_os = "windows") {
        (
            "pdfium.dll",
            "Run `powershell -ExecutionPolicy Bypass -File scripts/fetch-pdfium.ps1` to download the Windows x64 PDFium binary.",
        )
    } else {
        (
            "libpdfium.so",
            "Run `./scripts/fetch-pdfium.sh --copy-to-debug` to download the platform PDFium binary.",
        )
    }
}

fn format_search_paths(paths: &[PathBuf]) -> String {
    if paths.is_empty() {
        return "  (none)".to_string();
    }
    let mut out = String::new();
    for (idx, path) in paths.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str("  - ");
        out.push_str(&path.display().to_string());
    }
    out
}
