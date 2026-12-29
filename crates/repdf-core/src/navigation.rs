//! Phase 6 core navigation, search, page labels, view layouts, command palette,
//! and atomic crash-recovery helpers for **RE PDF**.

use crate::coords::PdfRectPt;
use crate::error::CoreError;
use lopdf::{Dictionary, Document, Object, ObjectId};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Page viewing layout modes inspired by modern PDF workbenches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewLayout {
    #[default]
    Continuous,
    SinglePage,
    TwoUp,
}

impl ViewLayout {
    pub const ALL: [Self; 3] = [Self::Continuous, Self::SinglePage, Self::TwoUp];

    pub fn label(self) -> &'static str {
        match self {
            Self::Continuous => "Continuous",
            Self::SinglePage => "Single",
            Self::TwoUp => "Two-Up",
        }
    }
}

/// One node in a PDF document's nested bookmark (`/Outlines`) tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookmarkNode {
    pub title: String,
    pub page_index: Option<usize>,
    pub children: Vec<BookmarkNode>,
}

/// Filtered bookmark tree node indicating whether it directly matched the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilteredBookmark {
    pub title: String,
    pub page_index: Option<usize>,
    pub matched_self: bool,
    pub children: Vec<FilteredBookmark>,
}

/// Filters nested bookmarks case-insensitively while preserving ancestor context.
pub fn filter_bookmarks(nodes: &[BookmarkNode], query: &str) -> Vec<FilteredBookmark> {
    let q = query.trim().to_ascii_lowercase();
    let mut out = Vec::new();
    for node in nodes {
        let matched_self = q.is_empty() || node.title.to_ascii_lowercase().contains(&q);
        let children = filter_bookmarks(&node.children, &q);
        if matched_self || !children.is_empty() {
            out.push(FilteredBookmark {
                title: node.title.clone(),
                page_index: node.page_index,
                matched_self,
                children,
            });
        }
    }
    out
}

/// One text search match on a page with PDF-space highlight bounds.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub page_index: usize,
    pub match_text: String,
    pub snippet: String,
    pub rects_pt: Vec<PdfRectPt>,
}

/// Entry in the `Ctrl+K` Command Palette catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteCommand {
    pub id: &'static str,
    pub label: &'static str,
    pub category: &'static str,
    pub shortcut: &'static str,
}

/// Built-in commands exposed through the `Ctrl+K` Command Palette.
pub const PALETTE_COMMANDS: &[PaletteCommand] = &[
    PaletteCommand { id: "file.open", label: "Open PDF…", category: "File", shortcut: "Ctrl+O" },
    PaletteCommand { id: "file.save", label: "Save", category: "File", shortcut: "Ctrl+S" },
    PaletteCommand { id: "file.save_as", label: "Save As…", category: "File", shortcut: "Ctrl+Shift+S" },
    PaletteCommand { id: "file.save_optimize", label: "Save & Optimize", category: "File", shortcut: "" },
    PaletteCommand { id: "file.close_tab", label: "Close Current Tab", category: "File", shortcut: "Ctrl+W" },
    PaletteCommand { id: "file.reopen_tab", label: "Reopen Closed Tab", category: "File", shortcut: "Ctrl+Shift+T" },
    PaletteCommand {
        id: "file.reveal",
        label: if cfg!(target_os = "macos") {
            "Reveal File in Finder"
        } else {
            "Reveal File in Explorer"
        },
        category: "File",
        shortcut: "",
    },
    PaletteCommand { id: "edit.undo", label: "Undo", category: "Edit", shortcut: "Ctrl+Z" },
    PaletteCommand { id: "edit.redo", label: "Redo", category: "Edit", shortcut: "Ctrl+Y" },
    PaletteCommand { id: "edit.copy_page_text", label: "Copy Current Page Text", category: "Edit", shortcut: "Ctrl+C" },
    PaletteCommand { id: "nav.find", label: "Find in Document…", category: "Search", shortcut: "Ctrl+F" },
    PaletteCommand { id: "nav.find_next", label: "Find Next Match", category: "Search", shortcut: "F3" },
    PaletteCommand { id: "nav.find_prev", label: "Find Previous Match", category: "Search", shortcut: "Shift+F3" },
    PaletteCommand { id: "view.continuous", label: "Layout: Continuous Scroll", category: "View", shortcut: "" },
    PaletteCommand { id: "view.single", label: "Layout: Single Page", category: "View", shortcut: "" },
    PaletteCommand { id: "view.twoup", label: "Layout: Two-Up Facing", category: "View", shortcut: "" },
    PaletteCommand { id: "view.read_mode", label: "Toggle Read Mode", category: "View", shortcut: "F11" },
    PaletteCommand { id: "view.fit_width", label: "Zoom: Fit Width", category: "View", shortcut: "Ctrl+0" },
    PaletteCommand { id: "view.fit_page", label: "Zoom: Fit Page", category: "View", shortcut: "" },
    PaletteCommand { id: "view.zoom_100", label: "Zoom: 100%", category: "View", shortcut: "Ctrl+1" },
    PaletteCommand { id: "view.toggle_theme", label: "Toggle Dark / Light Theme", category: "View", shortcut: "" },
    PaletteCommand { id: "view.toggle_rail", label: "Toggle Left Rail", category: "View", shortcut: "" },
    PaletteCommand { id: "view.toggle_inspector", label: "Toggle Right Inspector", category: "View", shortcut: "" },
    PaletteCommand { id: "view.bookmarks", label: "Show Bookmarks Panel", category: "View", shortcut: "" },
    PaletteCommand { id: "view.thumbnails", label: "Show Page Thumbnails Panel", category: "View", shortcut: "" },
    PaletteCommand { id: "mode.select", label: "Mode: Select / Edit Objects", category: "Tools", shortcut: "" },
    PaletteCommand { id: "mode.text", label: "Mode: Edit & Add Text", category: "Tools", shortcut: "" },
    PaletteCommand { id: "mode.image", label: "Mode: Insert & Edit Images", category: "Tools", shortcut: "" },
    PaletteCommand { id: "mode.annotate", label: "Mode: Annotate & Markup", category: "Tools", shortcut: "" },
    PaletteCommand { id: "mode.redact", label: "Mode: True Security Redaction", category: "Tools", shortcut: "" },
    PaletteCommand { id: "mode.pages", label: "Mode: Organize Pages Grid", category: "Tools", shortcut: "" },
    PaletteCommand { id: "mode.metadata", label: "Mode: Metadata Manager", category: "Tools", shortcut: "" },
    PaletteCommand { id: "tools.forms", label: "Forms: Fill & Flatten AcroForms", category: "Tools", shortcut: "" },
    PaletteCommand { id: "tools.signatures", label: "Signatures: Open Signature Vault", category: "Tools", shortcut: "" },
    PaletteCommand { id: "tools.ocr", label: "OCR: Run Offline Windows OCR", category: "Tools", shortcut: "" },
    PaletteCommand { id: "tools.security", label: "Security: Passwords & AES-256 Encryption", category: "Protect", shortcut: "" },
    PaletteCommand { id: "tools.layers", label: "Layers: Toggle Optional Content Groups", category: "Protect", shortcut: "" },
    PaletteCommand { id: "tools.attachments", label: "Attachments: Manage Embedded Files", category: "Protect", shortcut: "" },
    PaletteCommand { id: "tools.digisigs", label: "Digital Signatures: Inspect & Verify", category: "Protect", shortcut: "" },
    PaletteCommand { id: "tools.batch_redact", label: "Redact: Pattern & Word-List Batch Scan", category: "Protect", shortcut: "" },
    PaletteCommand { id: "tools.print", label: "Print / Export Print-Ready PDF (N-Up, Booklet)", category: "Polish", shortcut: "Ctrl+P" },
    PaletteCommand { id: "tools.watermark", label: "Polish: Watermark, Background & Headers/Footers", category: "Polish", shortcut: "" },
    PaletteCommand { id: "tools.bates", label: "Polish: Bates Numbering", category: "Polish", shortcut: "" },
    PaletteCommand { id: "tools.links", label: "Links: Edit Hyperlinks", category: "Polish", shortcut: "" },
    PaletteCommand { id: "tools.compare", label: "Compare: Diff Against Another PDF", category: "Polish", shortcut: "" },
    PaletteCommand { id: "tools.stamps", label: "Review: Stamps, Comments & XFDF", category: "Polish", shortcut: "" },
    PaletteCommand { id: "tools.form_author", label: "Forms: Author Fields, Clear & Recalculate", category: "Tools", shortcut: "" },
    PaletteCommand { id: "tools.ocr_verify", label: "OCR: Pre-process, Multi-Page Scan & Verify", category: "Tools", shortcut: "" },
    PaletteCommand { id: "tools.create_export", label: "Create / Export PDF (Images, TXT, HTML, RTF, DOCX)", category: "File", shortcut: "" },
    PaletteCommand { id: "tools.space_audit", label: "Audit: Space Usage, Image Optimizer & PDF/A-2b", category: "Tools", shortcut: "" },
    PaletteCommand { id: "tools.accessibility", label: "Accessibility Checker & Basic Tagging", category: "Tools", shortcut: "" },
    PaletteCommand { id: "tools.preferences", label: "Preferences & Defaults…", category: "File", shortcut: "Ctrl+," },
];

/// Filters palette commands by case-insensitive substring match against label, category, or id.
pub fn filter_palette_commands(query: &str) -> Vec<&'static PaletteCommand> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return PALETTE_COMMANDS.iter().collect();
    }
    let terms: Vec<&str> = q.split_whitespace().collect();
    PALETTE_COMMANDS
        .iter()
        .filter(|cmd| {
            let hay = format!("{} {} {}", cmd.label, cmd.category, cmd.id).to_ascii_lowercase();
            terms.iter().all(|t| hay.contains(t))
        })
        .collect()
}

/// Decodes a PDF text string object (UTF-16BE BOM, UTF-8 BOM, or PDFDocEncoding/Latin-1).
fn decode_pdf_text(obj: &Object) -> String {
    let Ok(bytes) = obj.as_str() else {
        return String::new();
    };
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    if bytes.len() >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    bytes.iter().map(|&b| b as char).collect()
}

fn resolve_dict<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Dictionary> {
    match obj {
        Object::Dictionary(d) => Some(d),
        Object::Reference(id) => doc.get_dictionary(*id).ok(),
        _ => None,
    }
}

fn collect_named_dests(doc: &Document, catalog: &Dictionary) -> HashMap<Vec<u8>, Object> {
    let mut map = HashMap::new();
    if let Ok(dests_obj) = catalog.get(b"Dests")
        && let Some(d) = resolve_dict(doc, dests_obj)
    {
        for (k, v) in d.iter() {
            map.insert(k.clone(), v.clone());
        }
    }
    if let Ok(names_obj) = catalog.get(b"Names")
        && let Some(names_dict) = resolve_dict(doc, names_obj)
        && let Ok(dests_tree) = names_dict.get(b"Dests")
    {
        collect_name_tree(doc, dests_tree, &mut map, 0);
    }
    map
}

fn collect_name_tree(
    doc: &Document,
    node_obj: &Object,
    out: &mut HashMap<Vec<u8>, Object>,
    depth: usize,
) {
    if depth > 16 {
        return;
    }
    let Some(node) = resolve_dict(doc, node_obj) else {
        return;
    };
    if let Ok(Object::Array(names)) = node.get(b"Names") {
        let mut i = 0;
        while i + 1 < names.len() {
            if let Ok(k) = names[i].as_str() {
                out.insert(k.to_vec(), names[i + 1].clone());
            }
            i += 2;
        }
    }
    if let Ok(Object::Array(kids)) = node.get(b"Kids") {
        for kid in kids {
            collect_name_tree(doc, kid, out, depth + 1);
        }
    }
}

fn resolve_dest_page_index(
    doc: &Document,
    dest_obj: &Object,
    page_id_map: &HashMap<ObjectId, usize>,
    named_dests: &HashMap<Vec<u8>, Object>,
    depth: usize,
) -> Option<usize> {
    if depth > 6 {
        return None;
    }
    match dest_obj {
        Object::Reference(rid) => {
            if let Ok(target) = doc.get_object(*rid) {
                resolve_dest_page_index(doc, target, page_id_map, named_dests, depth + 1)
            } else {
                None
            }
        }
        Object::Array(arr) => {
            let first = arr.first()?;
            if let Ok(pid) = first.as_reference() {
                page_id_map.get(&pid).copied()
            } else if let Ok(idx) = first.as_i64() {
                usize::try_from(idx).ok()
            } else {
                None
            }
        }
        Object::Dictionary(d) => {
            let inner = d.get(b"D").ok()?;
            resolve_dest_page_index(doc, inner, page_id_map, named_dests, depth + 1)
        }
        Object::Name(nm) => {
            let target = named_dests.get(nm)?;
            resolve_dest_page_index(doc, target, page_id_map, named_dests, depth + 1)
        }
        Object::String(s, _) => {
            let target = named_dests.get(s)?;
            resolve_dest_page_index(doc, target, page_id_map, named_dests, depth + 1)
        }
        _ => None,
    }
}

fn parse_outline_siblings(
    doc: &Document,
    first_id: ObjectId,
    page_id_map: &HashMap<ObjectId, usize>,
    named_dests: &HashMap<Vec<u8>, Object>,
    visited: &mut HashSet<ObjectId>,
    depth: usize,
) -> Vec<BookmarkNode> {
    if depth > 16 {
        return Vec::new();
    }
    let mut nodes = Vec::new();
    let mut cur = Some(first_id);
    while let Some(id) = cur {
        if !visited.insert(id) {
            break;
        }
        let Ok(dict) = doc.get_dictionary(id) else {
            break;
        };
        let title = dict
            .get(b"Title")
            .ok()
            .map(decode_pdf_text)
            .unwrap_or_else(|| "Untitled".to_string());
        let page_index = dict
            .get(b"Dest")
            .ok()
            .and_then(|d| resolve_dest_page_index(doc, d, page_id_map, named_dests, 0))
            .or_else(|| {
                dict.get(b"A")
                    .ok()
                    .and_then(|a| resolve_dict(doc, a))
                    .and_then(|ad| {
                        let is_goto = ad
                            .get(b"S")
                            .and_then(|o| o.as_name())
                            .is_ok_and(|n| n == b"GoTo");
                        if is_goto {
                            ad.get(b"D")
                                .ok()
                                .and_then(|d| resolve_dest_page_index(doc, d, page_id_map, named_dests, 0))
                        } else {
                            None
                        }
                    })
            });
        let children = dict
            .get(b"First")
            .ok()
            .and_then(|o| o.as_reference().ok())
            .map(|cid| parse_outline_siblings(doc, cid, page_id_map, named_dests, visited, depth + 1))
            .unwrap_or_default();

        nodes.push(BookmarkNode {
            title,
            page_index,
            children,
        });
        cur = dict.get(b"Next").ok().and_then(|o| o.as_reference().ok());
    }
    nodes
}

/// Parses nested document bookmarks (`/Outlines`) from raw PDF bytes.
pub fn extract_bookmarks(pdf_bytes: &[u8]) -> Vec<BookmarkNode> {
    let Ok(doc) = Document::load_mem(pdf_bytes) else {
        return Vec::new();
    };
    let Ok(catalog) = doc.catalog() else {
        return Vec::new();
    };
    let Some(first_id) = catalog
        .get(b"Outlines")
        .ok()
        .and_then(|o| resolve_dict(&doc, o))
        .and_then(|d| d.get(b"First").ok())
        .and_then(|o| o.as_reference().ok())
    else {
        return Vec::new();
    };
    let page_id_map: HashMap<ObjectId, usize> = doc
        .get_pages()
        .into_values()
        .enumerate()
        .map(|(idx, id)| (id, idx))
        .collect();
    let named_dests = collect_named_dests(&doc, catalog);
    let mut visited = HashSet::new();
    parse_outline_siblings(&doc, first_id, &page_id_map, &named_dests, &mut visited, 0)
}

#[derive(Debug, Clone)]
struct PageLabelRule {
    start_page: usize,
    style: Option<u8>,
    prefix: String,
    first_num: i64,
}

fn collect_number_tree(
    doc: &Document,
    node_obj: &Object,
    out: &mut Vec<(i64, Dictionary)>,
    depth: usize,
) {
    if depth > 16 {
        return;
    }
    let Some(node) = resolve_dict(doc, node_obj) else {
        return;
    };
    if let Ok(Object::Array(nums)) = node.get(b"Nums") {
        let mut i = 0;
        while i + 1 < nums.len() {
            if let Ok(key) = nums[i].as_i64()
                && let Some(d) = resolve_dict(doc, &nums[i + 1])
            {
                out.push((key, d.clone()));
            }
            i += 2;
        }
    }
    if let Ok(Object::Array(kids)) = node.get(b"Kids") {
        for kid in kids {
            collect_number_tree(doc, kid, out, depth + 1);
        }
    }
}

fn to_roman(mut n: i64, upper: bool) -> String {
    if n <= 0 {
        return n.to_string();
    }
    const TABLE: &[(i64, &str)] = &[
        (1000, "M"), (900, "CM"), (500, "D"), (400, "CD"),
        (100, "C"), (90, "XC"), (50, "L"), (40, "XL"),
        (10, "X"), (9, "IX"), (5, "V"), (4, "IV"), (1, "I"),
    ];
    let mut out = String::new();
    for &(val, sym) in TABLE {
        while n >= val {
            out.push_str(sym);
            n -= val;
        }
    }
    if upper { out } else { out.to_ascii_lowercase() }
}

fn to_alpha_label(n: i64, upper: bool) -> String {
    if n <= 0 {
        return n.to_string();
    }
    let idx = (n - 1) % 26;
    let rep = ((n - 1) / 26 + 1).min(8) as usize;
    let ch = (if upper { b'A' } else { b'a' } + idx as u8) as char;
    std::iter::repeat_n(ch, rep).collect()
}

/// Resolves ISO 32000-1 §12.4.2 `/PageLabels` into one display label per page.
/// Falls back to `"1", "2", ...` when no `/PageLabels` tree exists.
pub fn resolve_page_labels(pdf_bytes: &[u8], page_count: usize) -> Vec<String> {
    let default = || (1..=page_count).map(|i| i.to_string()).collect::<Vec<_>>();
    let Ok(doc) = Document::load_mem(pdf_bytes) else {
        return default();
    };
    let Ok(catalog) = doc.catalog() else {
        return default();
    };
    let Ok(tree_obj) = catalog.get(b"PageLabels") else {
        return default();
    };
    let mut raw = Vec::new();
    collect_number_tree(&doc, tree_obj, &mut raw, 0);
    if raw.is_empty() {
        return default();
    }
    raw.sort_by_key(|(k, _)| *k);
    let rules: Vec<PageLabelRule> = raw
        .into_iter()
        .map(|(k, d)| PageLabelRule {
            start_page: k.max(0) as usize,
            style: d.get(b"S").and_then(|o| o.as_name()).ok().and_then(|n| n.first().copied()),
            prefix: d.get(b"P").ok().map(decode_pdf_text).unwrap_or_default(),
            first_num: d.get(b"St").and_then(|o| o.as_i64()).unwrap_or(1),
        })
        .collect();

    let mut labels = Vec::with_capacity(page_count);
    let mut active_idx = 0usize;
    for page in 0..page_count {
        while active_idx + 1 < rules.len() && rules[active_idx + 1].start_page <= page {
            active_idx += 1;
        }
        let rule = &rules[active_idx];
        if page < rule.start_page {
            labels.push((page + 1).to_string());
            continue;
        }
        let num = rule.first_num + (page - rule.start_page) as i64;
        let suffix = match rule.style {
            Some(b'D') => num.to_string(),
            Some(b'R') => to_roman(num, true),
            Some(b'r') => to_roman(num, false),
            Some(b'A') => to_alpha_label(num, true),
            Some(b'a') => to_alpha_label(num, false),
            _ => String::new(),
        };
        labels.push(format!("{}{}", rule.prefix, suffix));
    }
    labels
}

/// Builds a short single-line context snippet around a match byte range.
pub fn make_search_snippet(text: &str, byte_start: usize, byte_end: usize) -> String {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let start_pos = chars
        .iter()
        .position(|(b, _)| *b >= byte_start)
        .unwrap_or(0);
    let end_pos = chars
        .iter()
        .position(|(b, _)| *b >= byte_end)
        .unwrap_or(chars.len());
    let ctx_before = start_pos.saturating_sub(24);
    let ctx_after = (end_pos + 24).min(chars.len());
    let mut out = String::new();
    if ctx_before > 0 {
        out.push('…');
    }
    for &(_, ch) in &chars[ctx_before..ctx_after] {
        if ch == '\r' || ch == '\n' || ch == '\t' {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    if ctx_after < chars.len() {
        out.push('…');
    }
    out
}

/// Metadata for an autosaved crash-recovery document snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryEntry {
    pub id: String,
    pub display_name: String,
    pub original_path: Option<PathBuf>,
    pub saved_at_unix: u64,
    pub pdf_path: PathBuf,
}

/// Returns `<app_data_dir>/recovery` (Windows `%APPDATA%\RE-PDF\recovery`,
/// macOS `~/Library/Application Support/RE-PDF/recovery`).
pub fn default_recovery_dir() -> PathBuf {
    crate::prefs::app_data_dir().join("recovery")
}

fn meta_path_for(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.meta"))
}

fn pdf_path_for(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.pdf"))
}

/// Atomically writes a crash-recovery snapshot PDF and lightweight metadata sidecar.
pub fn save_recovery_snapshot(
    dir: &Path,
    id: &str,
    display_name: &str,
    original_path: Option<&Path>,
    pdf_bytes: &[u8],
) -> Result<RecoveryEntry, CoreError> {
    fs::create_dir_all(dir).map_err(|source| CoreError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    let safe_id: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let pdf_path = pdf_path_for(dir, &safe_id);
    let pdf_tmp = dir.join(format!("{safe_id}.pdf.tmp"));
    {
        let mut f = File::create(&pdf_tmp).map_err(|source| CoreError::Io {
            path: pdf_tmp.clone(),
            source,
        })?;
        f.write_all(pdf_bytes).map_err(|source| CoreError::Io {
            path: pdf_tmp.clone(),
            source,
        })?;
        f.sync_all().map_err(|source| CoreError::Io {
            path: pdf_tmp.clone(),
            source,
        })?;
    }
    fs::rename(&pdf_tmp, &pdf_path).map_err(|source| CoreError::Io {
        path: pdf_path.clone(),
        source,
    })?;

    let saved_at_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let meta_path = meta_path_for(dir, &safe_id);
    let orig_str = original_path
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let meta_body = format!("{display_name}\n{orig_str}\n{saved_at_unix}\n");
    fs::write(&meta_path, meta_body).map_err(|source| CoreError::Io {
        path: meta_path,
        source,
    })?;

    Ok(RecoveryEntry {
        id: safe_id,
        display_name: display_name.to_string(),
        original_path: original_path.map(Path::to_path_buf),
        saved_at_unix,
        pdf_path,
    })
}

/// Lists all valid crash-recovery snapshots currently stored in `dir`.
pub fn list_recovery_entries(dir: &Path) -> Vec<RecoveryEntry> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for item in rd.flatten() {
        let path = item.path();
        if path.extension().and_then(|e| e.to_str()) != Some("meta") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|s| s.to_str()).map(ToOwned::to_owned) else {
            continue;
        };
        let pdf_path = pdf_path_for(dir, &id);
        if !pdf_path.is_file() {
            continue;
        }
        let Ok(body) = fs::read_to_string(&path) else {
            continue;
        };
        let mut lines = body.lines();
        let display_name = lines.next().unwrap_or("Recovered.pdf").to_string();
        let orig_line = lines.next().unwrap_or("");
        let original_path = (!orig_line.is_empty()).then(|| PathBuf::from(orig_line));
        let saved_at_unix = lines.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        entries.push(RecoveryEntry {
            id,
            display_name,
            original_path,
            saved_at_unix,
            pdf_path,
        });
    }
    entries.sort_by(|a, b| b.saved_at_unix.cmp(&a.saved_at_unix));
    entries
}

/// Removes one recovery snapshot and its metadata sidecar.
pub fn clear_recovery_entry(dir: &Path, id: &str) {
    let _ = fs::remove_file(pdf_path_for(dir, id));
    let _ = fs::remove_file(meta_path_for(dir, id));
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{Stream, StringFormat, dictionary};

    fn build_nav_fixture() -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let mut page_ids = Vec::new();
        for i in 0..4 {
            let c = doc.add_object(Stream::new(
                dictionary! {},
                format!("BT /F1 12 Tf 72 700 Td (Page {}) Tj ET\n", i + 1).into_bytes(),
            ));
            let p = doc.add_object(Object::Dictionary(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                "Contents" => c,
            }));
            page_ids.push(p);
        }
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => page_ids.iter().map(|&id| Object::Reference(id)).collect::<Vec<_>>(),
                "Count" => 4i64,
            }),
        );

        let child_id = doc.new_object_id();
        let root_bm_id = doc.new_object_id();
        doc.objects.insert(
            child_id,
            Object::Dictionary(dictionary! {
                "Title" => Object::String(b"Methods".to_vec(), StringFormat::Literal),
                "Parent" => root_bm_id,
                "Dest" => vec![Object::Reference(page_ids[2]), Object::Name(b"Fit".to_vec())],
            }),
        );
        doc.objects.insert(
            root_bm_id,
            Object::Dictionary(dictionary! {
                "Title" => Object::String(b"Chapter 1".to_vec(), StringFormat::Literal),
                "Dest" => vec![Object::Reference(page_ids[1]), Object::Name(b"Fit".to_vec())],
                "First" => child_id,
                "Last" => child_id,
            }),
        );
        let outlines_id = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Outlines",
            "First" => root_bm_id,
            "Last" => root_bm_id,
        }));
        let page_labels_id = doc.add_object(Object::Dictionary(dictionary! {
            "Nums" => vec![
                Object::Integer(0),
                Object::Dictionary(dictionary! { "S" => "r" }),
                Object::Integer(2),
                Object::Dictionary(dictionary! { "S" => "D", "St" => 1i64 }),
            ],
        }));
        let cat_id = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "Outlines" => outlines_id,
            "PageLabels" => page_labels_id,
        }));
        doc.trailer.set("Root", cat_id);
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap_or_else(|e| panic!("{e}"));
        out
    }

    #[test]
    fn extracts_nested_bookmarks_and_filters_with_ancestors() {
        let bytes = build_nav_fixture();
        let bms = extract_bookmarks(&bytes);
        assert_eq!(bms.len(), 1);
        assert_eq!(bms[0].title, "Chapter 1");
        assert_eq!(bms[0].page_index, Some(1));
        assert_eq!(bms[0].children.len(), 1);
        assert_eq!(bms[0].children[0].title, "Methods");
        assert_eq!(bms[0].children[0].page_index, Some(2));

        let filtered = filter_bookmarks(&bms, "meth");
        assert_eq!(filtered.len(), 1);
        assert!(!filtered[0].matched_self);
        assert_eq!(filtered[0].children.len(), 1);
        assert!(filtered[0].children[0].matched_self);
    }

    #[test]
    fn resolves_roman_and_decimal_page_labels() {
        let bytes = build_nav_fixture();
        let labels = resolve_page_labels(&bytes, 4);
        assert_eq!(labels, vec!["i", "ii", "1", "2"]);
    }

    #[test]
    fn filters_palette_commands_by_terms() {
        let hits = filter_palette_commands("two up");
        assert!(hits.iter().any(|c| c.id == "view.twoup"));
        let ocr = filter_palette_commands("ocr");
        assert!(ocr.iter().any(|c| c.id == "tools.ocr"));
    }

    #[test]
    fn recovery_snapshot_round_trips_and_clears() {
        let dir = std::env::temp_dir().join(format!("repdf_rec_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let entry = save_recovery_snapshot(
            &dir,
            "doc_1",
            "Notes.pdf",
            Some(Path::new(r"C:\tmp\Notes.pdf")),
            b"%PDF-1.7 test",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let listed = list_recovery_entries(&dir);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].display_name, "Notes.pdf");
        assert_eq!(listed[0].id, entry.id);
        clear_recovery_entry(&dir, "doc_1");
        assert!(list_recovery_entries(&dir).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
