//! Storage bring-up for the Thingy:53: the on-board MX25R6435F serial
//! NOR flash, reached over a bit-banged SPI bus (the nRF5340's SPIM is
//! EasyDMA-only, so a GPIO bus keeps this simple). Registered into the
//! kernel device registry so `/dev`, `mount`, `mkfs`, `cp` and
//! disk-loaded programs work here exactly as on the other boards.
//!
//! Platform bring-up, not example code: [`register`] runs from the app
//! core's `platform_tasks`. `flashid` reads the JEDEC id through the
//! registry's own handle.

use board_current as board;
use thyra_drivers::bitbang_spi::BitbangSpi;
use thyra_drivers::nrf53::gpio::{Input, Output, Pin, Pull};
use thyra_drivers::spinor::{self, BlockNor, SpiNor};
use thyra_hal::NoDevice;
use thyra_kernel::dev::{self, LazyBlock};
use thyra_kernel::kprintln;

// Four lines to the flash: SCK/MOSI/MISO bit-banged (mode 0), CS a plain
// GPIO the driver frames. WP#/HOLD# (the chip's IO2/IO3) are board-tied,
// so the part stays in single-SPI mode.
type Bus = BitbangSpi<Output, Output, Input>;
type Nor = BlockNor<Bus, Output>;

/// The rewrite scratch, a static by [`spinor::Scratch`]'s rule.
static QSCRATCH: spinor::Scratch = spinor::Scratch::new();

fn qflash_up() -> Result<Nor, NoDevice> {
    let sck = Pin::from_ref(board::FLASH_SCK).into_output();
    let mosi = Pin::from_ref(board::FLASH_MOSI).into_output();
    let miso = Pin::from_ref(board::FLASH_MISO).into_input(Pull::Up);
    let bus = BitbangSpi::new(sck, mosi, miso);
    let cs = Pin::from_ref(board::FLASH_CS).into_output();
    let (nor, _id) = SpiNor::probe(bus, cs).ok_or(NoDevice)?;
    Ok(BlockNor::new(nor, &QSCRATCH))
}

static FLASH: LazyBlock<Nor, NoDevice> = LazyBlock::new(qflash_up);

static QFLASH_DEVICE: dev::Device = dev::Device {
    name: "flash0",
    class: dev::Class::Block,
    info: "8 MiB MX25R6435F NOR, bit-banged SPI (mode 0)",
    block: Some(&FLASH),
    flash: Some(&FLASH),
    reserved: 0,
    status: None,
};

static CONSOLE_DEVICE: dev::Device = dev::Device {
    name: "console",
    class: dev::Class::Console,
    info: "RTT over the debug probe (no UART on this board)",
    block: None,
    flash: None,
    reserved: 0,
    status: None,
};

thyra_cmd::command!("flashid", "JEDEC id of the on-board NOR flash", |_| {
    let r = FLASH.with(|f| {
        let id = f.nor().jedec_id();
        kprintln!(
            "jedec {:02x} {:02x} {:02x}: {} KiB{}",
            id[0],
            id[1],
            id[2],
            (1usize << id[2]) / 1024,
            if id == [0xC2, 0x28, 0x17] { " (Macronix MX25R6435F): PASS" } else { "" },
        );
        Ok(())
    });
    if r.is_err() {
        kprintln!("flash: no response (bus floats)");
    }
});

/// Put this board's devices in the registry. Called once from the app
/// core's `platform_tasks`, in every image.
pub fn register() {
    for d in [&QFLASH_DEVICE, &CONSOLE_DEVICE] {
        if !dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
}
