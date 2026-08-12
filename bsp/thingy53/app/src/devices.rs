//! Storage bring-up for the Thingy:53: the on-board MX25R6435F serial
//! NOR flash, reached over a bit-banged SPI bus (the nRF5340's SPIM is
//! EasyDMA-only, so a GPIO bus keeps this simple). Registered into the
//! kernel device registry so `/dev`, `mount`, `mkfs`, `cp` and
//! disk-loaded programs work here exactly as on the other boards.
//!
//! Platform bring-up, not example code: [`register`] runs from the app
//! core's `platform_tasks`. `flashid` reads the JEDEC id, next to the
//! bring-up it pokes.

use board_current as board;
use thyra_drivers::bitbang_spi::BitbangSpi;
use thyra_drivers::nrf53::gpio::{Input, Output, Pin, Pull};
use thyra_drivers::spinor::{self, SpiNor};
use thyra_kernel::kprintln;
use thyra_kernel::sync::Mutex;

// Four lines to the flash: SCK/MOSI/MISO bit-banged (mode 0), CS a plain
// GPIO the driver frames. WP#/HOLD# (the chip's IO2/IO3) are board-tied,
// so the part stays in single-SPI mode.
type Bus = BitbangSpi<Output, Output, Input>;
type Nor = SpiNor<Bus, Output>;

static QFLASH: Mutex<Option<Nor>> = Mutex::new(None);
/// RMW scratch for [`spinor`]'s rewrite path. Its own static, NOT a
/// field of the flash handle: a 4 KiB value materializing on a task
/// stack was a hard fault on the XMC (see that board's devices.rs).
static QSCRATCH: Mutex<[u8; spinor::SUBSECTOR]> = Mutex::new([0; spinor::SUBSECTOR]);

/// The two halves as one [`thyra_hal::BlockDevice`] (what mkfs wants).
struct Qflash<'a> {
    nor: &'a mut Nor,
    scratch: &'a mut [u8; spinor::SUBSECTOR],
}

impl thyra_hal::BlockDevice for Qflash<'_> {
    fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), thyra_hal::BusError> {
        self.nor.read_block(lba, buf)
    }
    fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), thyra_hal::BusError> {
        self.nor.write_block(lba, buf, self.scratch)
    }
}

fn qflash_up() -> Option<(Nor, [u8; 3])> {
    let sck = Pin::from_ref(board::FLASH_SCK).into_output();
    let mosi = Pin::from_ref(board::FLASH_MOSI).into_output();
    let miso = Pin::from_ref(board::FLASH_MISO).into_input(Pull::Up);
    let bus = BitbangSpi::new(sck, mosi, miso);
    let cs = Pin::from_ref(board::FLASH_CS).into_output();
    SpiNor::probe(bus, cs)
}

fn qflash_op<R>(
    f: impl FnOnce(&mut Qflash) -> Result<R, thyra_hal::BusError>,
) -> Result<R, thyra_hal::BusError> {
    let mut guard = QFLASH.lock();
    if guard.is_none() {
        *guard = Some(qflash_up().ok_or(thyra_hal::BusError::Timeout)?.0);
    }
    let mut scratch = QSCRATCH.lock();
    let r = f(&mut Qflash { nor: guard.as_mut().unwrap(), scratch: &mut scratch });
    if r.is_err() {
        *guard = None;
    }
    r
}

fn qflash_read(lba: u32, buf: &mut [u8; 512]) -> Result<(), thyra_hal::BusError> {
    qflash_op(|q| q.nor.read_block(lba, buf))
}

fn qflash_write(lba: u32, buf: &[u8; 512]) -> Result<(), thyra_hal::BusError> {
    qflash_op(|q| {
        let Qflash { nor, scratch } = q;
        nor.write_block(lba, buf, scratch)
    })
}

fn qflash_blocks() -> u32 {
    qflash_op(|q| Ok(q.nor.blocks())).unwrap_or(0)
}

static QFLASH_OPS: thyra_kernel::dev::BlockOps = thyra_kernel::dev::BlockOps {
    read: qflash_read,
    write: qflash_write,
    blocks: qflash_blocks,
};

static QFLASH_DEVICE: thyra_kernel::dev::Device = thyra_kernel::dev::Device {
    name: "flash0",
    class: thyra_kernel::dev::Class::Block,
    info: "8 MiB MX25R6435F NOR, bit-banged SPI (mode 0)",
    block: Some(&QFLASH_OPS),
};

static CONSOLE_DEVICE: thyra_kernel::dev::Device = thyra_kernel::dev::Device {
    name: "console",
    class: thyra_kernel::dev::Class::Console,
    info: "RTT over the debug probe (no UART on this board)",
    block: None,
};

thyra_kernel::command!("flashid", "JEDEC id of the on-board NOR flash", |_| {
    let mut guard = QFLASH.lock();
    if guard.is_none() {
        match qflash_up() {
            None => return kprintln!("flash: no response (bus floats)"),
            Some((q, id)) => {
                kprintln!(
                    "jedec {:02x} {:02x} {:02x}: {} KiB{}",
                    id[0], id[1], id[2],
                    (1usize << id[2]) / 1024,
                    if id == [0xC2, 0x28, 0x17] { " (Macronix MX25R6435F): PASS" } else { "" },
                );
                *guard = Some(q);
            }
        }
    } else {
        kprintln!("flash: up (probed earlier); `ls /dev` shows flash0");
    }
});

/// Put this board's devices in the registry. Called once from the app
/// core's `platform_tasks`, in every image.
pub fn register() {
    for d in [&QFLASH_DEVICE, &CONSOLE_DEVICE] {
        if !thyra_kernel::dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
}
