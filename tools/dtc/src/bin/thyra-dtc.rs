//! `thyra-dtc <board.dts>`: print the consts module a tree generates,
//! includes resolved, so a change to a tree (or to a chip fragment it
//! includes) can be reviewed as the Rust it becomes. The build script
//! does the same thing into OUT_DIR; this is the eyes on it.

fn main() {
    let path = std::env::args().nth(1).unwrap_or_else(|| {
        eprintln!("usage: thyra-dtc <board.dts>");
        std::process::exit(2);
    });
    let (tree, files) = thyra_dtc::parse_file(std::path::Path::new(&path)).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });
    for f in &files[1..] {
        println!("// includes {}", f.display());
    }
    match thyra_dtc::codegen::board_consts(&tree) {
        Ok(code) => print!("{code}"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
