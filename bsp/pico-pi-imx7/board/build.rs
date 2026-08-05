//! Compile ../board.dts into the consts this crate exports. Runs on
//! the host; a malformed tree fails the build here, never the boot.

fn main() {
    let dts = "../board.dts";
    println!("cargo:rerun-if-changed={dts}");
    let src = std::fs::read_to_string(dts).expect("read board.dts");
    let tree = thyra_dtc::parse(&src).unwrap_or_else(|e| panic!("{e}"));
    let code = thyra_dtc::codegen::board_consts(&tree).unwrap_or_else(|e| panic!("{e}"));
    let out_dir = std::env::var("OUT_DIR").unwrap();
    let out = std::path::Path::new(&out_dir);
    std::fs::write(out.join("board_dt.rs"), code).expect("write generated consts");
    // The same tree as a real FDT, so the runtime `/dt` view is
    // identical whether a board's tree came from firmware or the build.
    let blob = thyra_dtc::dtb::to_dtb(&tree).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(out.join("board.dtb"), blob).expect("write dtb");
}
