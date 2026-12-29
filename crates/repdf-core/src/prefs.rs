//! Persistent lightweight user preferences stored in `%APPDATA%\RE-PDF\prefs.ini`.

use crate::error::CoreError;
use std::fs;
use std::path::{Path, PathBuf};

/// Persistent desktop settings loaded at startup and editable from Preferences.
#[derive(Debug, Clone, PartialEq)]
pub struct AppPreferences {
    pub dark_mode: bool,
    pub default_layout: String,
    pub default_thumb_scale: f32,
    pub recovery_interval_secs: u64,
    pub default_annot_color: [u8; 3],
    pub default_stroke_pt: f32,
    pub default_font_family: String,
    pub shortcut_save: String,
    pub shortcut_open: String,
    pub shortcut_find: String,
}

impl Default for AppPreferences {
    fn default() -> Self {
        Self {
            dark_mode: true,
            default_layout: "continuous".to_string(),
            default_thumb_scale: 1.0,
            recovery_interval_secs: 60,
            default_annot_color: [245, 204, 66],
            default_stroke_pt: 2.0,
            default_font_family: "Helvetica".to_string(),
            shortcut_save: "Ctrl+S".to_string(),
            shortcut_open: "Ctrl+O".to_string(),
            shortcut_find: "Ctrl+F".to_string(),
        }
    }
}

/// Returns the platform-appropriate per-user data directory for **RE PDF**:
/// - Windows: `%APPDATA%\RE-PDF`
/// - macOS: `~/Library/Application Support/RE-PDF`
/// - Linux/other: `$XDG_CONFIG_HOME/re-pdf` or `~/.config/re-pdf`
pub fn app_data_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            return PathBuf::from(appdata).join("RE-PDF");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("RE-PDF");
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(xdg).join("re-pdf");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home).join(".config").join("re-pdf");
        }
    }
    std::env::temp_dir().join("RE-PDF")
}

/// Returns the platform preferences file path (`<app_data_dir>/prefs.ini`).
pub fn default_prefs_path() -> PathBuf {
    app_data_dir().join("prefs.ini")
}

/// Loads preferences from disk, returning defaults if the file does not exist or has invalid keys.
pub fn load_preferences(path: &Path) -> AppPreferences {
    let mut prefs = AppPreferences::default();
    let Ok(raw) = fs::read_to_string(path) else {
        return prefs;
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "dark_mode" => prefs.dark_mode = val.eq_ignore_ascii_case("true") || val == "1",
            "default_layout" if matches!(val, "continuous" | "single" | "twoup") => {
                prefs.default_layout = val.to_string();
            }
            "default_thumb_scale" => {
                if let Ok(f) = val.parse::<f32>() {
                    prefs.default_thumb_scale = f.clamp(0.5, 1.5);
                }
            }
            "recovery_interval_secs" => {
                if let Ok(n) = val.parse::<u64>() {
                    prefs.recovery_interval_secs = n.clamp(10, 600);
                }
            }
            "default_annot_color" => {
                let parts: Vec<u8> = val.split(',').filter_map(|p| p.trim().parse().ok()).collect();
                if parts.len() == 3 {
                    prefs.default_annot_color = [parts[0], parts[1], parts[2]];
                }
            }
            "default_stroke_pt" => {
                if let Ok(f) = val.parse::<f32>() {
                    prefs.default_stroke_pt = f.clamp(0.5, 24.0);
                }
            }
            "default_font_family" if !val.is_empty() => {
                prefs.default_font_family = val.to_string();
            }
            "shortcut_save" if !val.is_empty() => prefs.shortcut_save = val.to_string(),
            "shortcut_open" if !val.is_empty() => prefs.shortcut_open = val.to_string(),
            "shortcut_find" if !val.is_empty() => prefs.shortcut_find = val.to_string(),
            _ => {}
        }
    }
    prefs
}

/// Atomically persists preferences to disk.
pub fn save_preferences(path: &Path, prefs: &AppPreferences) -> Result<(), CoreError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| CoreError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let body = format!(
        "# RE PDF Preferences\n\
         dark_mode={}\n\
         default_layout={}\n\
         default_thumb_scale={:.2}\n\
         recovery_interval_secs={}\n\
         default_annot_color={},{},{}\n\
         default_stroke_pt={:.2}\n\
         default_font_family={}\n\
         shortcut_save={}\n\
         shortcut_open={}\n\
         shortcut_find={}\n",
        prefs.dark_mode,
        prefs.default_layout,
        prefs.default_thumb_scale.clamp(0.5, 1.5),
        prefs.recovery_interval_secs.clamp(10, 600),
        prefs.default_annot_color[0],
        prefs.default_annot_color[1],
        prefs.default_annot_color[2],
        prefs.default_stroke_pt.clamp(0.5, 24.0),
        prefs.default_font_family,
        prefs.shortcut_save,
        prefs.shortcut_open,
        prefs.shortcut_find,
    );
    let tmp = path.with_extension("ini.tmp");
    fs::write(&tmp, body).map_err(|source| CoreError::Io {
        path: tmp.clone(),
        source,
    })?;
    fs::rename(&tmp, path).map_err(|source| CoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_round_trip_cleanly() {
        let path = std::env::temp_dir().join(format!("repdf_prefs_test_{}.ini", std::process::id()));
        let orig = AppPreferences {
            dark_mode: false,
            default_layout: "twoup".to_string(),
            default_thumb_scale: 1.25,
            recovery_interval_secs: 30,
            default_annot_color: [193, 95, 60],
            default_stroke_pt: 3.5,
            default_font_family: "Arial".to_string(),
            shortcut_save: "Ctrl+S".to_string(),
            shortcut_open: "Ctrl+O".to_string(),
            shortcut_find: "Ctrl+F".to_string(),
        };
        save_preferences(&path, &orig).unwrap_or_else(|e| panic!("{e}"));
        let loaded = load_preferences(&path);
        let _ = fs::remove_file(&path);
        assert_eq!(loaded, orig);
    }
}
