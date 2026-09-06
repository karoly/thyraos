//! One compile-time fact the code cannot learn from `cfg` alone: both
//! `thumbv7em-none-eabi` and `armv7a-none-eabi` are `target_arch = "arm"`
//! with no target features exposed, yet they need different cycle
//! counters (DWT vs CP15 PMU) and interrupt fabrics (NVIC vs GIC).
fn main() {
    println!("cargo::rustc-check-cfg=cfg(arm_aclass)");
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.starts_with("armv7a") {
        println!("cargo::rustc-cfg=arm_aclass");
    }
    println!("cargo::rerun-if-changed=build.rs");
}
