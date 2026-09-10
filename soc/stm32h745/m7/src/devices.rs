//! What the chip puts in `/dev` on any board that carries it: the
//! console and the RNG. What a board adds (the DISCO's eMMC) is the
//! board's own `devices.rs`, reached as `board::devices`. Platform
//! bring-up, not example code: [`register`] runs from the M7's
//! `platform_tasks`.

use board_current as board;
use thyra_kernel::dev;
use thyra_kernel::kprintln;
use thyra_kernel::machine;

static CONSOLE_DEVICE: dev::Device = dev::Device {
    name: "console",
    class: dev::Class::Console,
    info: "USART3, 460800 8N1",
    node: Some(board::CONSOLE_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: None,
};
static RNG_DEVICE: dev::Device = dev::Device {
    name: "rng0",
    class: dev::Class::Rng,
    info: "TRNG",
    node: Some(board::RNG_PATH),
    block: None,
    flash: None,
    reserved: 0,
    status: None,
};

/// Put the chip's devices in the registry. Called once from the
/// M7's `platform_tasks`, before the board's own.
pub fn register() {
    // Where this board's identity comes from, and so its MAC address:
    // the die serial, which every part in the family carries and no
    // two of them share. A board with something better registers over
    // this afterwards.
    machine::set_id_source(thyra_drivers::stm32h7::id::machine_id);
    for d in [&CONSOLE_DEVICE, &RNG_DEVICE] {
        if !dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
}
