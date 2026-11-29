//! Portable device drivers. MMIO base addresses come from the platform.

#![no_std]

#[cfg(test)]
extern crate std;

pub mod bcm43xx;
pub mod bitbang_spi;
pub mod ft5336;
pub mod nrf53;
pub mod pfuze3000;
pub mod dwmac;
pub mod phy;
pub mod rtt;
pub mod s2lp;
pub mod gicv2;
pub mod ncring;
pub mod gicv3;
pub mod imx7;
pub mod litex_uart;
pub mod lpc55;
pub mod mcxn;
pub mod pl011;
// NXP's DSP accelerator, reached through ARM coprocessor instructions
// (`mcr`/`mrc` on CP0). ARMv6-M has no coprocessor space at all, so the
// assembly does not exist there and the module cannot be compiled for
// such a target. The parts that carry the block are all ARMv8-M, and
// their images turn this on.
#[cfg(feature = "powerquad")]
pub mod powerquad;
pub mod rtd16xx;
pub mod sd;
pub mod spinor;
pub mod stm32_usart;
pub mod stm32l0;
pub mod stm32h7;
pub mod thyra_blitter;
pub mod xmc4;
pub mod uart16550;
pub mod uarths;

/// The polling fallback for [`thyra_hal::WaitEdge`]: sleep a tick
/// between reads until the line has been at the opposite level and
/// then at the target one. For a vendor whose pin-interrupt block has
/// no driver yet; the trait's contract is the same either way.
pub fn poll_edge(input: &impl thyra_hal::InputPin, rising: bool) {
    while input.is_high() == rising {
        thyra_kernel::sched::sleep(1);
    }
    while input.is_high() != rising {
        thyra_kernel::sched::sleep(1);
    }
}
