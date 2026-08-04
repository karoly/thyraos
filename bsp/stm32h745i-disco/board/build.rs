//! Compile ../board.dts into the consts this crate exports. Runs on
//! the host; a malformed tree fails the build here, never the boot.

fn main() {
    let dts = "../board.dts";
    println!("cargo:rerun-if-changed={dts}");
    let src = std::fs::read_to_string(dts).expect("read board.dts");
    let tree = thyra_dtc::parse(&src).unwrap_or_else(|e| panic!("{e}"));
    let code = thyra_dtc::codegen::board_consts(&tree).unwrap_or_else(|e| panic!("{e}"));
    let out = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("board_dt.rs");
    std::fs::write(out, code).expect("write generated consts");
}
