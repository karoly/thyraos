//! Links this image's read-only volume in, when it has one.
//!
//! A board with no storage of its own declares `thyra,romdisk` in its
//! tree, and `cargo xtask` builds a littlefs image holding the programs
//! and names it in `THYRA_ROMDISK`. A board with storage gets its
//! programs from the host instead and carries none.
//!
//! No variable means no volume, which is what a host build (`cargo
//! test`, rust-analyzer) and every board with real storage should see.

use std::io::Write;

fn main() {
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let mut f = std::fs::File::create(out.join("romdisk.rs")).expect("create romdisk.rs");

    // A board with no storage of its own carries a read-only volume in
    // its image instead. Absent on every other board, and then the
    // constant is an empty slice and no device is registered.
    println!("cargo:rerun-if-env-changed=THYRA_ROMDISK");
    match std::env::var("THYRA_ROMDISK") {
        Ok(img) => {
            println!("cargo:rerun-if-changed={img}");
            writeln!(f, "pub static ROMDISK: &[u8] = include_bytes!({img:?});").unwrap();
        }
        Err(_) => {
            writeln!(f, "pub static ROMDISK: &[u8] = &[];").unwrap();
        }
    }
}
