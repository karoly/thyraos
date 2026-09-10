//! Turns the directory of built programs into `/rom`.
//!
//! `cargo xtask` builds every program under `apps/` into one staging
//! directory and names it in `THYRA_TAPP_DIR`. This reads whatever is
//! there, so adding a program is adding a directory and a line in
//! xtask's list, and nothing here or in the platform has to learn its
//! name.
//!
//! No directory means no programs, which is exactly right for a host
//! build (`cargo test`, rust-analyzer): `/rom` is then empty and the
//! commands that read it say so.

use std::io::Write;

fn main() {
    println!("cargo:rerun-if-env-changed=THYRA_TAPP_DIR");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let mut f = std::fs::File::create(out.join("rom_files.rs")).expect("create rom_files.rs");

    let mut entries: Vec<(String, std::path::PathBuf)> = Vec::new();
    if let Ok(dir) = std::env::var("THYRA_TAPP_DIR") {
        println!("cargo:rerun-if-changed={dir}");
        if let Ok(read) = std::fs::read_dir(&dir) {
            for e in read.flatten() {
                let path = e.path();
                if path.is_file() {
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        entries.push((name.to_string(), path));
                    }
                }
            }
        }
    }
    // Sorted, so the listing a board prints does not depend on the
    // order a directory read happened to return.
    entries.sort();

    writeln!(f, "static ROM_FILES: &[(&str, &[u8])] = &[").unwrap();
    for (name, path) in &entries {
        println!("cargo:rerun-if-changed={}", path.display());
        writeln!(f, "    ({name:?}, include_bytes!({:?})),", path.display()).unwrap();
    }
    writeln!(f, "];").unwrap();
}
