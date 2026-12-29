# RE PDF

**RE PDF** is a free, open-source (`MIT OR Apache-2.0`), ultra-lightweight, edit-first PDF editor for **Windows & macOS** written in pure **Rust** (`eframe`/`egui` + `pdfium-render` + `lopdf` + `Windows.Media.Ocr` on Windows). No Electron, no WebView2, no JavaScript runtimes.

## Features
- **High-DPI Async Viewer:** Non-blocking background PDFium raster worker with byte-bounded LRU page & thumbnail caching, smooth zoom (`Ctrl + Wheel`), panning (`Space + Drag` / middle click), encrypted PDF unlock prompts, drag-and-drop open, and CLI argument (`re-pdf.exe file.pdf`).
- **Object Manipulation & Image/Logo Tools:** Select, marquee multi-select, move, resize (`Shift` aspect lock), rotate, snap guides, nudge with arrow keys, z-order (`Bring Forward` / `Send Backward`), drag-and-drop PNG/JPG/BMP/WebP placement, in-place image replacement, non-destructive crop, opacity, duplicate, and delete.
- **Border-Aware In-Place Text Editing & Font Pipeline:** Groups adjacent glyph runs into editable lines/blocks without merging across table/form borders, preserves the original PDF font handle whenever glyphs are available (with round-trip verification), lazily discovers Windows system fonts (`fontdb` + `ttf-parser`), detects embedded subset prefixes (`ABCDEF+Font`), substitutes missing glyphs transparently, edits inline without leaving ghosted old text or white cover-up boxes, and adds new floating text boxes.
- **Lossless Page Organizer:** Left-rail thumbnail zoom (`50%–150%`), drag-and-drop reordering, hover rotate/delete actions, and a full **Light-Table Grid** (`Pages` mode) supporting multi-select, duplicate, blank page insert, `CropBox` margins, merge, and range extraction (`"1, 3-5, 8-end"`).
- **Full Metadata Manager:** Standard `/Info` dictionary + custom key-value pairs, `D:YYYYMMDDHHmmSSOHH'mm'` date inputs with timezone & `ModDate` freeze toggle, `/Info ↔ XMP` sync, **Raw XMP XML** validator, **Privacy Risk Audit** badge, **One-Click Strip All Metadata** (including `/PieceInfo` and trailer `/ID`), and live diff preview.
- **Forms, Signature Vault, Annotations, True Redaction & Native OCR:**
  - Inspect, fill, and flatten interactive AcroForm fields (`Text`, `Checkbox`, `Radio`, `ComboBox`, `ListBox`).
  - Local **Signature Vault** (`%APPDATA%\RE-PDF\signatures`) with freehand drawing pad and transparent PNG import.
  - Author Highlight, Underline, Strikeout, Sticky Note, Rectangle, Arrow, and Freehand Ink annotations with explicit `/AP /N` appearance streams.
  - **True stream-level security redaction** purging intersecting text glyphs, vector paths, annotations, and raster image pixels before burning the permanent fill rectangle.
  - **Zero-bloat offline Windows OCR** via `Windows.Media.Ocr` embedding an invisible searchable `3 Tr` text layer with 0 MB of bundled third-party OCR binaries.
- **Protect, Layers, Attachments, Digital Signatures & Batch Redaction (Phase 7):** AES-256 / AES-128 / RC4-128 password protection & granular permissions (or remove security), Optional Content **Layers** (`OCG`) live toggle, Embedded **Attachments** (list/add/extract/delete), Digital Signature (`/FT /Sig`) ByteRange inspection, and pattern/word-list batch redaction (Emails, Phones, SSNs, Luhn-checked Card #s, URLs, IPv4, custom words) with post-redaction leak verification.
- **Polish, Print, Links, Compare & Review / XFDF (Phase 8):** Crisp vector Form XObject print-ready imposition (`1-Up`, `2-Up`, `4-Up`, saddle-stitch `Booklet`, A4/Letter/Legal/A3, fit/actual/custom scale) with safe Windows print dispatch (`Ctrl+P`), isolated `q ... Q` watermarks, page backgrounds, headers/footers (`{page}`, `{pages}`, `{date}`), Bates numbering, URI/GoTo hyperlink editor, line-level text + visual pixel PDF comparison, custom/dynamic review stamps with `/AP /N` streams, threaded comments (`/IRT`), and Adobe **XFDF** XML import/export.
- **Form Authoring, Enhanced OCR Verify, Create/Export & Space Audit / PDF/A-2b (Phase 9):** Author, edit, move, resize, clear, and delete AcroForm fields (`Text`, `Checkbox`, `Radio`, `ComboBox`, `ListBox`, `Button`, `Signature`) with a safe pure-Rust calculated-field engine (`SUM`, `AVG`, `MIN`, `MAX`, arithmetic); OCR pre-processing cleanup (90° rotation, auto-deskew, background flattening, 3×3 median despeckle, binarization) + confidence-highlighted **OCR Verify** screen; create PDFs from images (`PNG`/`JPG`/`BMP`/`WebP`) or plain text; export to `PNG`/`JPEG`/`BMP`/`WebP`, `.txt`, `.html`, `.rtf`, and `.docx`; plus **Space Audit**, JPEG image downsampling optimizer, and baseline **PDF/A-2b** checks.
- **CLI Automation, Opt-in MCP Server, Accessibility & Preferences (Phase 10):** Standalone headless `repdf-cli` (`info`, `text`, `combine`, `extract`, `split`, `metadata`, `audit`, `scan`, `run <script.json>` with `--root` sandboxing) plus strictly opt-in stdio JSON-RPC 2.0 MCP server (`repdf-cli mcp`); **Accessibility Checker & Basic Tagging** (`/Title`, `/Lang`, `/MarkInfo`, `/StructTreeRoot`, `/Tabs /S`, `Figure /Alt`); and persistent **Preferences** (`%APPDATA%\RE-PDF\prefs.ini`, `Ctrl+,`).
- **Flicker-Free Canvas & Live Drag Preview:** Stale-while-revalidating double-buffered page/thumbnail rendering plus live translucent ink and dragged-text preview overlays.
- **Multi-Document Tabs, Search & Navigation (Phase 6):** Horizontal tab strip (dirty dot, right-click *Close* / *Reopen Closed Tab* / *Reveal in File Explorer*), `Ctrl+F` / `F3` / `Shift+F3` full-text search with highlight overlays, `Ctrl+C` reading-order page copy, searchable nested Bookmarks / Outline tree, ISO `/PageLabels` (`i, ii, 1, 2…`), **Continuous / Single / Two-Up** layouts, **Read Mode** (`F11`), **`Ctrl+K` Command Palette**, unsaved-changes close prompt, and 60-second atomic crash recovery (`%APPDATA%\RE-PDF\recovery`).
- **Safe Non-Destructive Workflow:** Two-Stage Atomic Save Pipeline (`<file>.repdf.tmp` → verify → replace) with a **lossless surgical `lopdf` content-stream patcher** (preserves CMYK, `/OC BMC`, `W n` clips, `TJ` kerning, `Tr`, and subset fonts with `/Widths` + `/CharSet` missing-glyph detection), **Save & Optimize** (prune + renumber + Flate compression), and deterministic Undo/Redo (`Ctrl+Z` / `Ctrl+Y`).
- **Integrated Frameless Workspace:** Soft dark-grey default theme with Sun/Moon toggle to the warm editorial light palette (`#F4F3EE`, `#FFFFFF`, `#B1ADA1`, `#2A2825`, `#C15F3C`).

## Installation (Windows x64 & macOS)
Download the latest release from [GitHub Releases](https://github.com/Maxdack258/RE-PDF/releases):
- **Windows Installer:** `RE-PDF-Setup-1.0.0-x64.exe` (bundles `re-pdf.exe`, `repdf-cli.exe`, `pdfium.dll`, optional `.pdf` *Open With* registration)
- **Windows Portable:** `RE-PDF-1.0.0-windows-x64-portable.zip` (extract and run `re-pdf.exe` or `repdf-cli.exe`)
- **macOS (Apple Silicon & Intel):** `RE-PDF-1.0.0-macos-arm64.dmg` / `RE-PDF-1.0.0-macos-x64.dmg` (built via GitHub Actions on `macos-latest`; note: if Gatekeeper warns on an ad-hoc signed build, right-click → *Open* or run `xattr -cr "/Applications/RE PDF.app"`).

## Building Locally (macOS)
```bash
# 1. Fetch official macOS PDFium binary into vendor/pdfium and target/debug
chmod +x scripts/fetch-pdfium.sh scripts/bundle-macos.sh
./scripts/fetch-pdfium.sh --copy-to-debug --copy-to-release

# 2. Check, test, and run
cargo check --workspace --all-targets
cargo test --workspace
cargo run -p repdf-ui

# 3. Build RE PDF.app + drag-to-Applications .dmg
cargo build --release --workspace
./scripts/bundle-macos.sh 1.0.0
```
*Note on macOS parity:* Core viewing, editing, lossless save, metadata, pages, forms, annotations/Free Draw, redaction, encryption, compare, XFDF, `repdf-cli`, MCP, accessibility, and preferences work natively on macOS (data stored in `~/Library/Application Support/RE-PDF/`, Reveal in Finder, Print via Preview.app). Offline OCR currently uses `Windows.Media.Ocr` and is Windows-only.

## Building Locally (Windows)
```powershell
# 1. Fetch official Windows x64 pdfium.dll into vendor\pdfium and target\debug
.\scripts\fetch-pdfium.ps1 -CopyToDebug

# 2. Check, test, and run
cargo check --workspace --all-targets
cargo test --workspace
cargo run -p repdf-ui
```

### Compact Release Build & Installer
```powershell
cargo build --release --workspace
Copy-Item vendor\pdfium\pdfium.dll target\release\pdfium.dll
# Optional installer (requires Inno Setup ISCC):
iscc scripts\re-pdf-installer.iss
```

## Keyboard Shortcuts
| Shortcut | Action |
| :--- | :--- |
| `Ctrl+O` / `Ctrl+P` | Open PDF / Print & Export Print-Ready PDF |
| `Ctrl+S` / `Ctrl+Shift+S` | Save / Save As |
| `Ctrl+Z` / `Ctrl+Y` | Undo / Redo |
| `Ctrl+Wheel` / `Ctrl++` / `Ctrl+-` | Zoom |
| `Ctrl+0` / `Ctrl+1` | Fit Width / 100% |
| `Space + Drag` / Middle Drag | Pan |
| `Arrow Keys` (`Shift` for 10 pt) | Nudge selected objects |
| `Delete` / `Backspace` | Delete selected objects |
| `Double-click text` | Edit text inline (`Ctrl+Enter` apply, `Esc` cancel) |

## License
Dual-licensed under either **MIT** ([LICENSE-MIT](LICENSE-MIT)) or **Apache-2.0** ([LICENSE-APACHE](LICENSE-APACHE)) at your option.
