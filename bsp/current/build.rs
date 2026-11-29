//! Compile the SELECTED board's tree: cargo exposes enabled features
//! as CARGO_FEATURE_* env vars, each naming a board directory whose
//! board.dts becomes this crate's generated consts and DTB.

const BOARDS: &[&str] = &[
    "stm32h745i-disco",
    "qemu-virt-aarch64",
    "qemu-virt-riscv64",
    "xmc4700-relax",
    "lpcxpresso55s69",
    "frdm-mcxn947",
    "milkv-duos",
    "maix-amigo",
    "icesugar-pro",
    "pico-pi-imx7",
    "xpressreal-t3",
    "thingy53",
    "steval-fki433v2",
];

fn main() {
    let selected: Vec<&str> = BOARDS
        .iter()
        .copied()
        .filter(|b| {
            std::env::var_os(format!(
                "CARGO_FEATURE_{}",
                b.to_uppercase().replace('-', "_")
            ))
            .is_some()
        })
        .collect();
    match selected.as_slice() {
        [board] => thyra_dtc::build_board(&format!("../{board}/board.dts")),
        [] => panic!(
            "board-current: no board selected; the platform crate names one \
             (features = [\"<board>\"] on its board-current dependency)"
        ),
        many => panic!(
            "board-current: {many:?} all selected. Exactly one board per \
             image; this usually means an all-features tooling run or two \
             platform crates in one build graph"
        ),
    }
}
