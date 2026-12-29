//! Headless CLI automation tool, JSON batch script runner (`--root` sandboxed),
//! and **strictly opt-in** stdio JSON-RPC 2.0 MCP server (`repdf-cli mcp`) for **RE PDF**.

mod json;

use json::{JsonValue, parse_json};
use repdf_core::{
    MetadataMutation, RedactPatternKind, apply_metadata_to_doc, audit_pdf_space,
    export_pages_text, export_plain_text, extract_pages, find_sensitive_terms,
    inspect_accessibility, inspect_security, merge_pdfs, parse_page_ranges,
    read_metadata_from_bytes, validate_pdfa_2b,
};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Component, Path, PathBuf};

/// Enforces `--root` directory sandboxing by rejecting parent-traversal (`..`) escapes.
fn resolve_sandboxed(root: Option<&Path>, user_path: &str) -> Result<PathBuf, String> {
    let raw = Path::new(user_path);
    let Some(root_dir) = root else {
        return Ok(raw.to_path_buf());
    };
    let canon_root = root_dir
        .canonicalize()
        .map_err(|e| format!("Invalid --root `{}`: {e}", root_dir.display()))?;
    for comp in raw.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(format!("Path `{user_path}` blocked by --root sandbox (parent traversal)."));
        }
    }
    let joined = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        canon_root.join(raw)
    };
    let check_target = if joined.exists() {
        joined
            .canonicalize()
            .map_err(|e| format!("Path resolve failed: {e}"))?
    } else if let Some(parent) = joined.parent() {
        let cp = parent
            .canonicalize()
            .map_err(|e| format!("Parent dir `{}` unavailable: {e}", parent.display()))?;
        cp.join(
            joined
                .file_name()
                .ok_or_else(|| "Missing output file name".to_string())?,
        )
    } else {
        return Err("Invalid sandbox path".to_string());
    };
    if !check_target.starts_with(&canon_root) {
        return Err(format!(
            "Path `{user_path}` escapes --root sandbox `{}`.",
            canon_root.display()
        ));
    }
    Ok(check_target)
}

fn json_obj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    let mut map = BTreeMap::new();
    for (k, v) in entries {
        map.insert(k.to_string(), v);
    }
    JsonValue::Object(map)
}

fn tool_info(root: Option<&Path>, file: &str) -> Result<JsonValue, String> {
    let path = resolve_sandboxed(root, file)?;
    let bytes = fs::read(&path).map_err(|e| format!("Read failed: {e}"))?;
    let audit = audit_pdf_space(&bytes).map_err(|e| e.to_string())?;
    let meta = read_metadata_from_bytes(&bytes).map_err(|e| e.to_string())?;
    let sec = inspect_security(&bytes);
    Ok(json_obj(vec![
        ("file", JsonValue::Str(path.display().to_string())),
        ("bytes", JsonValue::Number(audit.total_bytes as f64)),
        ("pages", JsonValue::Number(audit.page_count as f64)),
        ("objects", JsonValue::Number(audit.object_count as f64)),
        ("title", JsonValue::Str(meta.title)),
        ("author", JsonValue::Str(meta.author)),
        ("encrypted", JsonValue::Bool(sec.is_encrypted)),
        ("cipher", JsonValue::Str(sec.cipher_label)),
    ]))
}

fn tool_text(root: Option<&Path>, file: &str, page_opt: Option<usize>) -> Result<JsonValue, String> {
    let path = resolve_sandboxed(root, file)?;
    let bytes = fs::read(&path).map_err(|e| format!("Read failed: {e}"))?;
    let text = if let Some(p1) = page_opt {
        let pages = export_pages_text(&bytes).map_err(|e| e.to_string())?;
        pages
            .get(p1.saturating_sub(1))
            .cloned()
            .ok_or_else(|| format!("Page {p1} out of range ({} pages)", pages.len()))?
    } else {
        export_plain_text(&bytes).map_err(|e| e.to_string())?
    };
    Ok(json_obj(vec![("text", JsonValue::Str(text))]))
}

fn tool_merge(root: Option<&Path>, out_file: &str, inputs: &[String]) -> Result<JsonValue, String> {
    if inputs.is_empty() {
        return Err("Provide at least one input PDF.".to_string());
    }
    let out_path = resolve_sandboxed(root, out_file)?;
    let first_path = resolve_sandboxed(root, &inputs[0])?;
    let mut acc = fs::read(&first_path).map_err(|e| format!("Read `{}` failed: {e}", inputs[0]))?;
    for inp in &inputs[1..] {
        let p = resolve_sandboxed(root, inp)?;
        let next = fs::read(&p).map_err(|e| format!("Read `{inp}` failed: {e}"))?;
        let acc_pages = audit_pdf_space(&acc).map_err(|e| e.to_string())?.page_count;
        acc = merge_pdfs(&acc, &next, acc_pages).map_err(|e| e.to_string())?;
    }
    fs::write(&out_path, &acc).map_err(|e| format!("Write failed: {e}"))?;
    Ok(json_obj(vec![
        ("output", JsonValue::Str(out_path.display().to_string())),
        ("bytes", JsonValue::Number(acc.len() as f64)),
    ]))
}

fn tool_extract(root: Option<&Path>, input: &str, output: &str, ranges: &str) -> Result<JsonValue, String> {
    let inp = resolve_sandboxed(root, input)?;
    let outp = resolve_sandboxed(root, output)?;
    let bytes = fs::read(&inp).map_err(|e| format!("Read failed: {e}"))?;
    let audit = audit_pdf_space(&bytes).map_err(|e| e.to_string())?;
    let idxs = parse_page_ranges(ranges, audit.page_count).map_err(|e| e.to_string())?;
    let extracted = extract_pages(&bytes, &idxs).map_err(|e| e.to_string())?;
    fs::write(&outp, &extracted).map_err(|e| format!("Write failed: {e}"))?;
    Ok(json_obj(vec![
        ("output", JsonValue::Str(outp.display().to_string())),
        ("pages_extracted", JsonValue::Number(idxs.len() as f64)),
    ]))
}

fn tool_split(root: Option<&Path>, input: &str, out_dir: &str) -> Result<JsonValue, String> {
    let inp = resolve_sandboxed(root, input)?;
    let dir = resolve_sandboxed(root, out_dir)?;
    fs::create_dir_all(&dir).map_err(|e| format!("Create dir failed: {e}"))?;
    let bytes = fs::read(&inp).map_err(|e| format!("Read failed: {e}"))?;
    let audit = audit_pdf_space(&bytes).map_err(|e| e.to_string())?;
    for i in 0..audit.page_count {
        let single = extract_pages(&bytes, &[i]).map_err(|e| e.to_string())?;
        let target = dir.join(format!("page_{:03}.pdf", i + 1));
        fs::write(&target, single).map_err(|e| format!("Write page {} failed: {e}", i + 1))?;
    }
    Ok(json_obj(vec![
        ("output_dir", JsonValue::Str(dir.display().to_string())),
        ("pages_written", JsonValue::Number(audit.page_count as f64)),
    ]))
}

fn tool_metadata(
    root: Option<&Path>,
    input: &str,
    output: &str,
    title: Option<&str>,
    author: Option<&str>,
    strip_all: bool,
) -> Result<JsonValue, String> {
    let inp = resolve_sandboxed(root, input)?;
    let outp = resolve_sandboxed(root, output)?;
    let bytes = fs::read(&inp).map_err(|e| format!("Read failed: {e}"))?;
    let mut doc = repdf_core::metadata::read_metadata_from_bytes(&bytes).map_err(|e| e.to_string())?;
    if strip_all {
        let mut ldoc = lopdf::Document::load_mem(&bytes).map_err(|e| e.to_string())?;
        apply_metadata_to_doc(&mut ldoc, &MetadataMutation::StripAll { scrub_trailer_id: true })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        ldoc.save_to(&mut out).map_err(|e| e.to_string())?;
        fs::write(&outp, &out).map_err(|e| format!("Write failed: {e}"))?;
        return Ok(json_obj(vec![
            ("output", JsonValue::Str(outp.display().to_string())),
            ("stripped", JsonValue::Bool(true)),
        ]));
    }
    if let Some(t) = title {
        doc.title = t.to_string();
    }
    if let Some(a) = author {
        doc.author = a.to_string();
    }
    let mut ldoc = lopdf::Document::load_mem(&bytes).map_err(|e| e.to_string())?;
    apply_metadata_to_doc(&mut ldoc, &MetadataMutation::Update(Box::new(doc)))
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    ldoc.save_to(&mut out).map_err(|e| e.to_string())?;
    fs::write(&outp, &out).map_err(|e| format!("Write failed: {e}"))?;
    Ok(json_obj(vec![
        ("output", JsonValue::Str(outp.display().to_string())),
        ("stripped", JsonValue::Bool(false)),
    ]))
}

fn tool_audit(root: Option<&Path>, file: &str) -> Result<JsonValue, String> {
    let path = resolve_sandboxed(root, file)?;
    let bytes = fs::read(&path).map_err(|e| format!("Read failed: {e}"))?;
    let audit = audit_pdf_space(&bytes).map_err(|e| e.to_string())?;
    let pdfa = validate_pdfa_2b(&bytes);
    let a11y = inspect_accessibility(&bytes);
    let buckets = audit
        .buckets
        .into_iter()
        .map(|(cat, cnt, sz)| {
            json_obj(vec![
                ("category", JsonValue::Str(cat.label().to_string())),
                ("count", JsonValue::Number(cnt as f64)),
                ("bytes", JsonValue::Number(sz as f64)),
            ])
        })
        .collect();
    let pdfa_arr = pdfa
        .into_iter()
        .map(|c| {
            json_obj(vec![
                ("id", JsonValue::Str(c.id.to_string())),
                ("passed", JsonValue::Bool(c.passed)),
                ("detail", JsonValue::Str(c.detail)),
            ])
        })
        .collect();
    let a11y_arr = a11y
        .checks
        .into_iter()
        .map(|c| {
            json_obj(vec![
                ("id", JsonValue::Str(c.id.to_string())),
                ("severity", JsonValue::Str(format!("{:?}", c.severity))),
                ("detail", JsonValue::Str(c.detail)),
            ])
        })
        .collect();
    Ok(json_obj(vec![
        ("bytes", JsonValue::Number(audit.total_bytes as f64)),
        ("pages", JsonValue::Number(audit.page_count as f64)),
        ("buckets", JsonValue::Array(buckets)),
        ("pdfa_2b", JsonValue::Array(pdfa_arr)),
        ("accessibility", JsonValue::Array(a11y_arr)),
    ]))
}

fn tool_scan_sensitive(root: Option<&Path>, file: &str, custom_words: &[String]) -> Result<JsonValue, String> {
    let path = resolve_sandboxed(root, file)?;
    let bytes = fs::read(&path).map_err(|e| format!("Read failed: {e}"))?;
    let text = export_plain_text(&bytes).map_err(|e| e.to_string())?;
    let pats = [
        RedactPatternKind::Email,
        RedactPatternKind::Phone,
        RedactPatternKind::Ssn,
        RedactPatternKind::CreditCard,
        RedactPatternKind::Url,
        RedactPatternKind::Ipv4,
    ];
    let found = find_sensitive_terms(&text, &pats, custom_words);
    let hits = found
        .into_iter()
        .map(|(term, kind)| {
            json_obj(vec![
                ("term", JsonValue::Str(term)),
                ("kind", JsonValue::Str(kind.to_string())),
            ])
        })
        .collect();
    Ok(json_obj(vec![("matches", JsonValue::Array(hits))]))
}

fn dispatch_json_tool(root: Option<&Path>, name: &str, args: &JsonValue) -> Result<JsonValue, String> {
    match name {
        "pdf_info" => {
            let file = args.get("file").and_then(JsonValue::as_str).ok_or("Missing `file`")?;
            tool_info(root, file)
        }
        "pdf_extract_text" => {
            let file = args.get("file").and_then(JsonValue::as_str).ok_or("Missing `file`")?;
            let page = args.get("page").and_then(JsonValue::as_u64).map(|n| n as usize);
            tool_text(root, file, page)
        }
        "pdf_merge" => {
            let out = args.get("output").and_then(JsonValue::as_str).ok_or("Missing `output`")?;
            let inputs: Vec<String> = args
                .get("inputs")
                .and_then(JsonValue::as_array)
                .ok_or("Missing `inputs` array")?
                .iter()
                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                .collect();
            tool_merge(root, out, &inputs)
        }
        "pdf_extract_pages" => {
            let inp = args.get("input").and_then(JsonValue::as_str).ok_or("Missing `input`")?;
            let out = args.get("output").and_then(JsonValue::as_str).ok_or("Missing `output`")?;
            let ranges = args.get("ranges").and_then(JsonValue::as_str).ok_or("Missing `ranges`")?;
            tool_extract(root, inp, out, ranges)
        }
        "pdf_strip_metadata" => {
            let inp = args.get("input").and_then(JsonValue::as_str).ok_or("Missing `input`")?;
            let out = args.get("output").and_then(JsonValue::as_str).ok_or("Missing `output`")?;
            tool_metadata(root, inp, out, None, None, true)
        }
        "pdf_audit" | "pdf_accessibility" => {
            let file = args.get("file").and_then(JsonValue::as_str).ok_or("Missing `file`")?;
            tool_audit(root, file)
        }
        "pdf_scan_sensitive" => {
            let file = args.get("file").and_then(JsonValue::as_str).ok_or("Missing `file`")?;
            let words: Vec<String> = args
                .get("custom_words")
                .and_then(JsonValue::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(ToOwned::to_owned)).collect())
                .unwrap_or_default();
            tool_scan_sensitive(root, file, &words)
        }
        other => Err(format!("Unknown tool `{other}`")),
    }
}

fn mcp_tools_catalog() -> JsonValue {
    let mk = |name: &str, desc: &str, props: Vec<(&str, &str)>, req: Vec<&str>| {
        let mut p_map = BTreeMap::new();
        for (k, typ) in props {
            p_map.insert(k.to_string(), json_obj(vec![("type", JsonValue::Str(typ.to_string()))]));
        }
        json_obj(vec![
            ("name", JsonValue::Str(name.to_string())),
            ("description", JsonValue::Str(desc.to_string())),
            (
                "inputSchema",
                json_obj(vec![
                    ("type", JsonValue::Str("object".to_string())),
                    ("properties", JsonValue::Object(p_map)),
                    (
                        "required",
                        JsonValue::Array(req.into_iter().map(|s| JsonValue::Str(s.to_string())).collect()),
                    ),
                ]),
            ),
        ])
    };
    JsonValue::Array(vec![
        mk("pdf_info", "Inspect page count, metadata, encryption, and byte size.", vec![("file", "string")], vec!["file"]),
        mk("pdf_extract_text", "Extract reading-order text from a PDF or one page.", vec![("file", "string"), ("page", "integer")], vec!["file"]),
        mk("pdf_merge", "Merge multiple PDFs into one output file.", vec![("output", "string"), ("inputs", "array")], vec!["output", "inputs"]),
        mk("pdf_extract_pages", "Extract selected page ranges (e.g. `1,3-5`).", vec![("input", "string"), ("output", "string"), ("ranges", "string")], vec!["input", "output", "ranges"]),
        mk("pdf_strip_metadata", "Strip /Info, XMP /Metadata, /PieceInfo, and trailer /ID.", vec![("input", "string"), ("output", "string")], vec!["input", "output"]),
        mk("pdf_audit", "Run Space Audit, baseline PDF/A-2b checks, and Accessibility checks.", vec![("file", "string")], vec!["file"]),
        mk("pdf_scan_sensitive", "Scan a PDF for sensitive patterns (emails, SSNs, phones, cards, custom words).", vec![("file", "string"), ("custom_words", "array")], vec!["file"]),
    ])
}

/// Runs the strictly opt-in stdio JSON-RPC 2.0 MCP server.
fn run_mcp_server(root: Option<&Path>) -> Result<(), String> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for line_res in stdin.lock().lines() {
        let line = line_res.map_err(|e| format!("stdin error: {e}"))?;
        if line.trim().is_empty() {
            continue;
        }
        let req = match parse_json(&line) {
            Ok(v) => v,
            Err(err) => {
                let resp = json_obj(vec![
                    ("jsonrpc", JsonValue::Str("2.0".to_string())),
                    ("id", JsonValue::Null),
                    ("error", json_obj(vec![("code", JsonValue::Number(-32700.0)), ("message", JsonValue::Str(err))])),
                ]);
                writeln!(out, "{}", resp.to_json_string()).map_err(|e| e.to_string())?;
                out.flush().map_err(|e| e.to_string())?;
                continue;
            }
        };
        let id = req.get("id").cloned().unwrap_or(JsonValue::Null);
        let method = req.get("method").and_then(JsonValue::as_str).unwrap_or("");
        let params = req.get("params");

        let response = match method {
            "initialize" => Some(json_obj(vec![
                ("jsonrpc", JsonValue::Str("2.0".to_string())),
                ("id", id),
                (
                    "result",
                    json_obj(vec![
                        ("protocolVersion", JsonValue::Str("2024-11-05".to_string())),
                        ("serverInfo", json_obj(vec![("name", JsonValue::Str("repdf-cli".to_string())), ("version", JsonValue::Str(env!("CARGO_PKG_VERSION").to_string()))])),
                        ("capabilities", json_obj(vec![("tools", json_obj(vec![]))])),
                    ]),
                ),
            ])),
            "notifications/initialized" => None,
            "tools/list" => Some(json_obj(vec![
                ("jsonrpc", JsonValue::Str("2.0".to_string())),
                ("id", id),
                ("result", json_obj(vec![("tools", mcp_tools_catalog())])),
            ])),
            "tools/call" => {
                let tname = params.and_then(|p| p.get("name")).and_then(JsonValue::as_str).unwrap_or("");
                let empty = json_obj(vec![]);
                let targs = params.and_then(|p| p.get("arguments")).unwrap_or(&empty);
                let result = match dispatch_json_tool(root, tname, targs) {
                    Ok(val) => json_obj(vec![
                        ("content", JsonValue::Array(vec![json_obj(vec![("type", JsonValue::Str("text".to_string())), ("text", JsonValue::Str(val.to_json_string()))])])),
                        ("isError", JsonValue::Bool(false)),
                    ]),
                    Err(err) => json_obj(vec![
                        ("content", JsonValue::Array(vec![json_obj(vec![("type", JsonValue::Str("text".to_string())), ("text", JsonValue::Str(err))])])),
                        ("isError", JsonValue::Bool(true)),
                    ]),
                };
                Some(json_obj(vec![
                    ("jsonrpc", JsonValue::Str("2.0".to_string())),
                    ("id", id),
                    ("result", result),
                ]))
            }
            _ => Some(json_obj(vec![
                ("jsonrpc", JsonValue::Str("2.0".to_string())),
                ("id", id),
                ("error", json_obj(vec![("code", JsonValue::Number(-32601.0)), ("message", JsonValue::Str(format!("Method not found: {method}")))])),
            ])),
        };
        if let Some(resp) = response {
            writeln!(out, "{}", resp.to_json_string()).map_err(|e| e.to_string())?;
            out.flush().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn run_batch_script(root: Option<&Path>, script_path: &str) -> Result<JsonValue, String> {
    let sp = resolve_sandboxed(root, script_path)?;
    let raw = fs::read_to_string(&sp).map_err(|e| format!("Read script failed: {e}"))?;
    let val = parse_json(&raw)?;
    let steps = val
        .get("steps")
        .and_then(JsonValue::as_array)
        .ok_or("Script JSON must contain a `steps` array")?;
    let mut results = Vec::new();
    for step in steps {
        let name = step.get("tool").and_then(JsonValue::as_str).ok_or("Each step requires `tool`")?;
        let empty = json_obj(vec![]);
        let args = step.get("args").unwrap_or(&empty);
        results.push(dispatch_json_tool(root, name, args)?);
    }
    Ok(json_obj(vec![("results", JsonValue::Array(results))]))
}

fn print_usage() {
    println!(
        "RE PDF CLI v{}\n\
         Usage:\n\
         \x20 repdf-cli [--root <dir>] info <file.pdf>\n\
         \x20 repdf-cli [--root <dir>] text <file.pdf> [--page N]\n\
         \x20 repdf-cli [--root <dir>] combine <out.pdf> <in1.pdf> <in2.pdf> ...\n\
         \x20 repdf-cli [--root <dir>] extract <in.pdf> <out.pdf> <ranges>\n\
         \x20 repdf-cli [--root <dir>] split <in.pdf> <out_dir>\n\
         \x20 repdf-cli [--root <dir>] metadata <in.pdf> <out.pdf> [--title T] [--author A] [--strip-all]\n\
         \x20 repdf-cli [--root <dir>] audit <file.pdf>\n\
         \x20 repdf-cli [--root <dir>] scan <file.pdf> [--words w1,w2]\n\
         \x20 repdf-cli [--root <dir>] run <script.json>\n\
         \x20 repdf-cli [--root <dir>] mcp   (opt-in stdio JSON-RPC 2.0 MCP server)",
        env!("CARGO_PKG_VERSION")
    );
}

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let mut root: Option<PathBuf> = None;
    let mut args = Vec::new();
    let mut i = 0;
    while i < raw_args.len() {
        if raw_args[i] == "--root" && i + 1 < raw_args.len() {
            root = Some(PathBuf::from(&raw_args[i + 1]));
            i += 2;
        } else {
            args.push(raw_args[i].clone());
            i += 1;
        }
    }
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_usage();
        return;
    }

    let root_ref = root.as_deref();
    let res = match args[0].as_str() {
        "info" if args.len() >= 2 => tool_info(root_ref, &args[1]),
        "text" if args.len() >= 2 => {
            let page = args
                .windows(2)
                .find(|w| w[0] == "--page")
                .and_then(|w| w[1].parse::<usize>().ok());
            tool_text(root_ref, &args[1], page)
        }
        "combine" if args.len() >= 3 => tool_merge(root_ref, &args[1], &args[2..]),
        "extract" if args.len() >= 4 => tool_extract(root_ref, &args[1], &args[2], &args[3]),
        "split" if args.len() >= 3 => tool_split(root_ref, &args[1], &args[2]),
        "metadata" if args.len() >= 3 => {
            let title = args.windows(2).find(|w| w[0] == "--title").map(|w| w[1].as_str());
            let author = args.windows(2).find(|w| w[0] == "--author").map(|w| w[1].as_str());
            let strip = args.iter().any(|a| a == "--strip-all");
            tool_metadata(root_ref, &args[1], &args[2], title, author, strip)
        }
        "audit" if args.len() >= 2 => tool_audit(root_ref, &args[1]),
        "scan" if args.len() >= 2 => {
            let words: Vec<String> = args
                .windows(2)
                .find(|w| w[0] == "--words")
                .map(|w| w[1].split(',').map(|s| s.trim().to_string()).collect())
                .unwrap_or_default();
            tool_scan_sensitive(root_ref, &args[1], &words)
        }
        "run" if args.len() >= 2 => run_batch_script(root_ref, &args[1]),
        "mcp" => {
            if let Err(err) = run_mcp_server(root_ref) {
                eprintln!("MCP error: {err}");
                std::process::exit(1);
            }
            return;
        }
        _ => {
            print_usage();
            std::process::exit(2);
        }
    };

    match res {
        Ok(val) => println!("{}", val.to_json_string()),
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_rejects_parent_traversal() {
        let dir = std::env::temp_dir();
        assert!(resolve_sandboxed(Some(&dir), "../secret.pdf").is_err());
    }
}
