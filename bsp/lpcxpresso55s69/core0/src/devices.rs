//! What this board puts in `/dev`.
//!
//! Only the console so far. Every driver the board grows registers
//! here so `ls /dev` has one source and `cat /dev/<name>` reads it
//! (ADR 0003).

use thyra_kernel::dev;
use thyra_kernel::kprintln;

static CONSOLE_DEVICE: dev::Device = dev::Device {
    name: "console",
    class: dev::Class::Console,
    info: "Flexcomm 0 USART on P0.30/P0.29 via the LPC-Link2 VCP, 115200 8N1",
    block: None,
    flash: None,
    reserved: 0,
    status: None,
};

/// Put this board's devices in the registry. Called once from
/// `platform_tasks`, in every image.
pub(crate) fn register() {
    for d in [&CONSOLE_DEVICE] {
        if !dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
}
