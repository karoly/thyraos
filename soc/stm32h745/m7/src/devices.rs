//! What the chip puts in `/dev` on any board that carries it: the
//! console and the RNG. What a board adds (the DISCO's eMMC) is the
//! board's own `devices.rs`, reached as `board::devices`. Platform
//! bring-up, not example code: [`register`] runs from the M7's
//! `platform_tasks`.

use board_current as board;
use thyra_kernel::dev;
use thyra_kernel::kprintln;

static CONSOLE_DEVICE: dev::Device = dev::Device {
    name: "console",
    class: dev::Class::Console,
    info: "USART3 on the board's console pins, 460800 8N1",
    node: Some(board::CONSOLE_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: None,
};
static RNG_DEVICE: dev::Device = dev::Device {
    name: "rng0",
    class: dev::Class::Rng,
    info: "true random number generator",
    node: Some(board::RNG_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: None,
};

/// Put the chip's devices in the registry. Called once from the
/// M7's `platform_tasks`, before the board's own.
pub fn register() {
    for d in [&CONSOLE_DEVICE, &RNG_DEVICE] {
        if !dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
}
