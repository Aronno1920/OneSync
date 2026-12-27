//! Adds the details that Windows shows in the properties of the file. Tauri does that for the
//! desktop program.

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let company = env!("CARGO_PKG_AUTHORS");
    tauri_winres::WindowsResource::new()
        .set("ProductName", "OneSync")
        .set("FileDescription", "OneSync command line")
        .set("CompanyName", company)
        .set("LegalCopyright", &format!("© 2026 {company}"))
        .compile()
        .expect("could not add the details of the file");
}
