fn main() {
    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        let manifest_path = "../../assets/re-pdf.manifest";
        let icon_path = "../../assets/re-pdf.ico";

        if std::path::Path::new(icon_path).is_file() {
            res.set_icon(icon_path);
        }
        if std::path::Path::new(manifest_path).is_file() {
            res.set_manifest_file(manifest_path);
        }
        res.set("ProductName", "RE PDF");
        res.set("FileDescription", "RE PDF — Lightweight Open-Source PDF Editor");
        res.set("LegalCopyright", "Dual-licensed under MIT OR Apache-2.0");

        if let Err(err) = res.compile() {
            println!("cargo:warning=Failed to embed Windows resources: {err}");
        }
    }
}
