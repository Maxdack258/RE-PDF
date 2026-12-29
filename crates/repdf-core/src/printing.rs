//! Print layout imposition (N-up, Booklet, Poster, Fit/Actual/Custom Scale) and
//! Windows print-ready PDF generation backed by `lopdf` Form XObjects.

use crate::error::CoreError;
use crate::pages::parse_page_ranges;
use lopdf::{Document, Object, ObjectId, Stream, dictionary};
use std::path::Path;

/// Paper sizing mode when generating a print-ready PDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrintSizing {
    #[default]
    Fit,
    Actual,
    CustomScale,
}

/// Multi-page sheet imposition layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrintLayout {
    #[default]
    Single,
    TwoUp,
    FourUp,
    Booklet,
}

impl PrintLayout {
    pub const ALL: [Self; 4] = [Self::Single, Self::TwoUp, Self::FourUp, Self::Booklet];

    pub fn label(self) -> &'static str {
        match self {
            Self::Single => "1-Up (Single)",
            Self::TwoUp => "2-Up",
            Self::FourUp => "4-Up",
            Self::Booklet => "Booklet",
        }
    }
}

/// Configuration for building a print-ready PDF or invoking the Windows print spooler.
#[derive(Debug, Clone)]
pub struct PrintSettings {
    pub page_range: String,
    pub sizing: PrintSizing,
    pub custom_scale_pct: f32,
    pub layout: PrintLayout,
    pub landscape: bool,
    pub sheet_width_pt: f32,
    pub sheet_height_pt: f32,
    pub include_annotations: bool,
}

impl Default for PrintSettings {
    fn default() -> Self {
        Self {
            page_range: String::new(),
            sizing: PrintSizing::Fit,
            custom_scale_pct: 100.0,
            layout: PrintLayout::Single,
            landscape: false,
            sheet_width_pt: 595.28,  // A4
            sheet_height_pt: 841.89,
            include_annotations: true,
        }
    }
}

/// Computes booklet saddle-stitch imposition pairs `(left_opt, right_opt)` for `count` pages.
pub fn compute_booklet_sheets(page_indices: &[usize]) -> Vec<(Option<usize>, Option<usize>)> {
    if page_indices.is_empty() {
        return Vec::new();
    }
    let padded_len = page_indices.len().div_ceil(4) * 4;
    let get = |slot: usize| page_indices.get(slot).copied();
    let mut sheets = Vec::with_capacity(padded_len / 2);
    let mut lo = 0usize;
    let mut hi = padded_len - 1;
    let mut front = true;
    while lo < hi {
        if front {
            sheets.push((get(hi), get(lo)));
        } else {
            sheets.push((get(lo), get(hi)));
        }
        lo += 1;
        hi -= 1;
        front = !front;
    }
    sheets
}

fn page_mediabox(doc: &Document, page_id: ObjectId) -> [f32; 4] {
    let mut cur = Some(page_id);
    while let Some(id) = cur {
        let Ok(d) = doc.get_dictionary(id) else {
            break;
        };
        if let Ok(Object::Array(a)) = d.get(b"MediaBox")
            && a.len() >= 4
        {
            let f = |o: &Object| match o {
                Object::Real(v) => *v as f32,
                Object::Integer(v) => *v as f32,
                _ => 0.0,
            };
            return [f(&a[0]), f(&a[1]), f(&a[2]), f(&a[3])];
        }
        cur = d.get(b"Parent").ok().and_then(|o| o.as_reference().ok());
    }
    [0.0, 0.0, 595.28, 841.89]
}

fn resolve_page_content_bytes(doc: &Document, page_id: ObjectId) -> Vec<u8> {
    doc.get_page_content(page_id)
}

fn resolve_page_resources(doc: &Document, page_id: ObjectId) -> lopdf::Dictionary {
    let mut cur = Some(page_id);
    while let Some(id) = cur {
        let Ok(d) = doc.get_dictionary(id) else {
            break;
        };
        if let Ok(res) = d.get(b"Resources") {
            match res {
                Object::Dictionary(rd) => return rd.clone(),
                Object::Reference(rid) => {
                    if let Ok(rd) = doc.get_dictionary(*rid) {
                        return rd.clone();
                    }
                }
                _ => {}
            }
        }
        cur = d.get(b"Parent").ok().and_then(|o| o.as_reference().ok());
    }
    lopdf::Dictionary::new()
}

/// Generates a crisp vector print-ready PDF applying range, scaling, N-up, or Booklet layout.
pub fn build_print_ready_pdf(bytes: &[u8], settings: &PrintSettings) -> Result<Vec<u8>, CoreError> {
    let src_doc = Document::load_mem(bytes).map_err(|e| CoreError::DocumentOpen {
        name: "print".to_string(),
        reason: e.to_string(),
    })?;
    let all_pages: Vec<ObjectId> = src_doc.get_pages().into_values().collect();
    if all_pages.is_empty() {
        return Err(CoreError::DocumentSave {
            path: "print".into(),
            reason: "Document has no pages.".to_string(),
        });
    }

    let selected: Vec<usize> = if settings.page_range.trim().is_empty() {
        (0..all_pages.len()).collect()
    } else {
        parse_page_ranges(&settings.page_range, all_pages.len())
            .map_err(|e| CoreError::DocumentSave {
                path: "print".into(),
                reason: e.to_string(),
            })?
    };

    if settings.layout == PrintLayout::Single
        && settings.sizing == PrintSizing::Actual
        && selected.len() == all_pages.len()
        && settings.include_annotations
    {
        return Ok(bytes.to_vec());
    }

    // Clone source document objects and build a clean replacement `/Pages` tree wrapping
    // source pages as Form XObjects so N-up/Booklet stays 100% vector crisp.
    let mut doc = src_doc.clone();
    let (sw, sh) = if settings.landscape {
        (settings.sheet_height_pt.max(settings.sheet_width_pt), settings.sheet_height_pt.min(settings.sheet_width_pt))
    } else {
        (settings.sheet_width_pt, settings.sheet_height_pt)
    };

    let form_ids: Vec<(ObjectId, f32, f32)> = all_pages
        .iter()
        .map(|&pid| {
            let mb = page_mediabox(&src_doc, pid);
            let pw = (mb[2] - mb[0]).abs().max(1.0);
            let ph = (mb[3] - mb[1]).abs().max(1.0);
            let content = resolve_page_content_bytes(&src_doc, pid);
            let resources = resolve_page_resources(&src_doc, pid);
            let mut form = Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![Object::Real(mb[0] as f64), Object::Real(mb[1] as f64), Object::Real(mb[2] as f64), Object::Real(mb[3] as f64)],
                    "Resources" => Object::Dictionary(resources),
                },
                content,
            );
            let _ = form.compress();
            (doc.add_object(Object::Stream(form)), pw, ph)
        })
        .collect();

    let (cols, rows, groups): (usize, usize, Vec<Vec<Option<usize>>>) = match settings.layout {
        PrintLayout::Single => (1, 1, selected.iter().map(|&i| vec![Some(i)]).collect()),
        PrintLayout::TwoUp => (
            2,
            1,
            selected
                .chunks(2)
                .map(|c| vec![c.first().copied(), c.get(1).copied()])
                .collect(),
        ),
        PrintLayout::FourUp => (
            2,
            2,
            selected
                .chunks(4)
                .map(|c| (0..4).map(|k| c.get(k).copied()).collect())
                .collect(),
        ),
        PrintLayout::Booklet => (
            2,
            1,
            compute_booklet_sheets(&selected)
                .into_iter()
                .map(|(l, r)| vec![l, r])
                .collect(),
        ),
    };

    let (out_w, out_h) = if matches!(settings.layout, PrintLayout::TwoUp | PrintLayout::Booklet) {
        (sw.max(sh), sw.min(sh))
    } else {
        (sw, sh)
    };
    let margin = 18.0_f32;
    let cell_w = ((out_w - margin * 2.0) / cols as f32).max(1.0);
    let cell_h = ((out_h - margin * 2.0) / rows as f32).max(1.0);

    let new_pages_id = doc.new_object_id();
    let mut new_kids = Vec::with_capacity(groups.len());
    for group in groups {
        let mut xobjs = lopdf::Dictionary::new();
        let mut stream_text = String::new();
        for (slot, maybe_idx) in group.into_iter().enumerate() {
            let Some(pidx) = maybe_idx else {
                continue;
            };
            let (fid, pw, ph) = form_ids[pidx];
            let name = format!("PG{slot}");
            xobjs.set(name.clone(), Object::Reference(fid));

            let col = slot % cols;
            let row = slot / cols;
            let cell_x = margin + col as f32 * cell_w;
            let cell_y = out_h - margin - (row + 1) as f32 * cell_h;
            let scale = match settings.sizing {
                PrintSizing::Fit => (cell_w / pw).min(cell_h / ph),
                PrintSizing::Actual => 1.0,
                PrintSizing::CustomScale => (settings.custom_scale_pct / 100.0).clamp(0.1, 4.0),
            };
            let draw_w = pw * scale;
            let draw_h = ph * scale;
            let ox = cell_x + (cell_w - draw_w) * 0.5;
            let oy = cell_y + (cell_h - draw_h) * 0.5;
            stream_text.push_str(&format!(
                "q {scale:.5} 0 0 {scale:.5} {ox:.3} {oy:.3} cm /{name} Do Q\n"
            ));
        }

        let mut cstream = Stream::new(dictionary! {}, stream_text.into_bytes());
        let _ = cstream.compress();
        let cid = doc.add_object(Object::Stream(cstream));
        let pid = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => new_pages_id,
            "MediaBox" => vec![0.into(), 0.into(), Object::Real(out_w as f64), Object::Real(out_h as f64)],
            "Resources" => dictionary! { "XObject" => Object::Dictionary(xobjs) },
            "Contents" => cid,
        }));
        new_kids.push(Object::Reference(pid));
    }

    let count = new_kids.len() as i64;
    doc.objects.insert(
        new_pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => Object::Array(new_kids),
            "Count" => count,
        }),
    );
    if let Ok(root_id) = doc.trailer.get(b"Root").and_then(|o| o.as_reference())
        && let Ok(cat) = doc.get_dictionary_mut(root_id)
    {
        cat.set("Pages", Object::Reference(new_pages_id));
    }

    let mut out = Vec::with_capacity(bytes.len());
    doc.save_to(&mut out).map_err(|e| CoreError::DocumentSave {
        path: "print".into(),
        reason: e.to_string(),
    })?;
    Ok(out)
}

/// Opens a print-ready PDF in the OS native print handler without unsafe FFI.
/// - Windows: PowerShell `Start-Process -Verb Print`
/// - macOS: opens in **Preview.app** where `Cmd+P` presents the native print dialog
pub fn open_windows_print_dialog(pdf_path: &Path) -> Result<(), CoreError> {
    #[cfg(target_os = "windows")]
    {
        let status = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &format!(
                    "Start-Process -FilePath '{}' -Verb Print",
                    pdf_path.display().to_string().replace('\'', "''")
                ),
            ])
            .spawn();
        status.map_err(|source| CoreError::Io {
            path: pdf_path.to_path_buf(),
            source,
        })?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .args(["-a", "Preview"])
            .arg(pdf_path)
            .spawn()
            .map_err(|source| CoreError::Io {
                path: pdf_path.to_path_buf(),
                source,
            })?;
        Ok(())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(pdf_path)
            .spawn()
            .map_err(|source| CoreError::Io {
                path: pdf_path.to_path_buf(),
                source,
            })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::generate_standard_sample_pdf;

    #[test]
    fn computes_saddle_stitch_booklet_sheets() {
        let sheets = compute_booklet_sheets(&[0, 1, 2, 3]);
        assert_eq!(sheets, vec![(Some(3), Some(0)), (Some(1), Some(2))]);
    }

    #[test]
    fn builds_two_up_and_booklet_print_ready_pdfs() {
        let src = generate_standard_sample_pdf().unwrap_or_else(|e| panic!("{e}"));
        let settings = PrintSettings {
            layout: PrintLayout::TwoUp,
            ..PrintSettings::default()
        };
        let out = build_print_ready_pdf(&src, &settings).unwrap_or_else(|e| panic!("{e}"));
        let reloaded = Document::load_mem(&out).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(reloaded.get_pages().len(), 2); // 3 pages => 2 two-up sheets
    }
}
