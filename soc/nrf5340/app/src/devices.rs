//! What the chip puts in `/dev` on any board that carries it: the
//! console, which is RTT over the debug probe and needs no board. A
//! board's own parts are its `devices.rs`, reached as `board::devices`.

use thyra_kernel::dev;
use thyra_kernel::kprintln;

static CONSOLE_DEVICE: dev::Device = dev::Device {
    name: "console",
    class: dev::Class::Console,
    info: "RTT over the debug probe",
    node: Some("/rtt"),
    block: None,
    flash: None,
    reserved: 0,
    status: None,
};

/// Put the chip's devices in the registry. Called once from the app
/// core's `platform_tasks`, before the board's own.
pub fn register() {
    if !dev::register(&CONSOLE_DEVICE) {
        kprintln!("devreg: could not register {}", CONSOLE_DEVICE.name);
    }
}
