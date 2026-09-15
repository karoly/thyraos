fn main() {
    thyra_dtc::image_link("core0");

    // Link NXP's Neutron runtime when the `npu-nxp` feature asks for it.
    // The archives are vendored (and gitignored) under npu-nxp/; they are
    // NXP's, not redistributed. They are passed as ordered link inputs
    // inside a group so the driver and firmware resolve each other's
    // symbols across the two archives (a circular dependency). The
    // bare-metal linker is rust-lld invoked directly, so these are raw
    // linker flags, not cc `-Wl,` forms.
    if std::env::var("CARGO_FEATURE_NPU_NXP").is_ok() {
        let dir = format!("{}/npu-nxp", env!("CARGO_MANIFEST_DIR"));
        println!("cargo:rustc-link-arg=--start-group");
        println!("cargo:rustc-link-arg={dir}/libNeutronDriver.a");
        println!("cargo:rustc-link-arg={dir}/libNeutronFirmware.a");
        println!("cargo:rustc-link-arg=--end-group");
        println!("cargo:rerun-if-changed={dir}/libNeutronDriver.a");
        println!("cargo:rerun-if-changed={dir}/libNeutronFirmware.a");
    }
}
