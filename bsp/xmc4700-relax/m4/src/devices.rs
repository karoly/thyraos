//! Storage bring-up for the Relax Kit: the microSD slot and the
//! on-board QSPI NOR, registered into the kernel device registry so
//! the platform's `/dev` and `mount`/`cp` see them. This is platform
//! bring-up, not example code: it runs in every image (application or
//! examples), which is what lets a bare application build have a
//! usable `/dev`, `/mnt`, and disk-loaded programs.
//!
//! [`register`] is called from the platform's `platform_tasks`. The
//! storage-diagnostic commands (`sdinfo`, `sddiag`, `flashid`) live
//! here too, next to the bring-up they poke.

use board_current as board;
use thyra_drivers::spinor::{self, SpiNor};
use thyra_drivers::xmc4::usic_spi::UsicSpi;
use thyra_drivers::xmc4::{gpio, sdmmc};
use thyra_hal::OutputPin;
use thyra_kernel::kprintln;
use thyra_kernel::sync::Mutex;

// ---- microSD slot ----------------------------------------------------------

/// The registry's handle: lazily brought up, dropped on error so the
/// next operation re-runs the full identification.
static SD_DEV: Mutex<Option<sdmmc::SdCard>> = Mutex::new(None);

fn sd_up() -> Result<sdmmc::SdCard, sdmmc::Error> {
    for p in board::SD_PINS {
        gpio::Pin::from_ref(p).hardware_control();
    }
    sdmmc::SdCard::init()
}

fn sd_op<R>(
    f: impl FnOnce(&mut sdmmc::SdCard) -> Result<R, sdmmc::Error>,
) -> Result<R, thyra_hal::BusError> {
    let mut guard = SD_DEV.lock();
    if guard.is_none() {
        *guard = Some(sd_up().map_err(|_| thyra_hal::BusError::Timeout)?);
    }
    let r = f(guard.as_mut().unwrap()).map_err(|_| thyra_hal::BusError::Timeout);
    if r.is_err() {
        *guard = None;
    }
    r
}

fn sd_read(lba: u32, buf: &mut [u8; 512]) -> Result<(), thyra_hal::BusError> {
    sd_op(|c| c.read_block(lba, buf))
}

/// Write policy comes from the board tree (`thyra,read-only` on the
/// sdmmc node): this board declares the slot read-only, since the card
/// in it is the user's own. The refusal is Nack, which the shell
/// reports as "device is read-only".
fn sd_write(lba: u32, buf: &[u8; 512]) -> Result<(), thyra_hal::BusError> {
    if board::SDMMC_READ_ONLY {
        return Err(thyra_hal::BusError::Nack);
    }
    sd_op(|c| c.write_block(lba, buf))
}

fn sd_blocks() -> u32 {
    sd_op(|c| Ok(c.capacity_blocks())).unwrap_or(0)
}

static SD_OPS: thyra_kernel::dev::BlockOps =
    thyra_kernel::dev::BlockOps { read: sd_read, write: sd_write, blocks: sd_blocks };
static SD_DEVICE: thyra_kernel::dev::Device = thyra_kernel::dev::Device {
    name: "sd0",
    class: thyra_kernel::dev::Class::Block,
    info: if board::SDMMC_READ_ONLY {
        "microSD slot on SDMMC (1-bit, 24 MHz, read-only by board policy)"
    } else {
        "microSD slot on SDMMC (1-bit, 24 MHz)"
    },
    block: Some(&SD_OPS),
};
static CONSOLE_DEVICE: thyra_kernel::dev::Device = thyra_kernel::dev::Device {
    name: "console",
    class: thyra_kernel::dev::Class::Console,
    info: "USIC0_CH0 via J-Link VCP, 115200 8N1",
    block: None,
};

thyra_kernel::command!("sdinfo", "identify the card in the microSD slot", |_| {
    match sd_op(|c| {
        let (name, cap, ccs) = (c.name(), c.capacity_blocks(), c.block_addressed());
        Ok((name, cap, ccs))
    }) {
        Err(_) => kprintln!("sd: no card answered (slot empty?)"),
        Ok((name, cap, ccs)) => kprintln!(
            "sd: '{}' {} MiB ({}, 24 MHz, 1-bit)",
            core::str::from_utf8(&name).unwrap_or("?????").trim(),
            cap / 2048,
            if ccs { "SDHC/SDXC" } else { "SDSC" },
        ),
    }
});

thyra_kernel::command!("sddiag", "sddiag [blocks]: bulk-read soak with progress", |args| {
    let count: u32 = args.trim().parse().unwrap_or(1024);
    let mut buf = [0u8; 512];
    let mut sum: u32 = 0x811c_9dc5;
    for lba in 0..count {
        if let Err(e) = sd_read(lba, &mut buf) {
            let (ps, norm, err, clk) = sdmmc::regs();
            kprintln!("sddiag: block {lba} failed ({e:?})");
            return kprintln!(
                "  present {ps:#010x} int {norm:#06x} err {err:#06x} clk {clk:#06x}"
            );
        }
        for &b in &buf {
            sum = (sum ^ b as u32).wrapping_mul(0x0100_0193);
        }
        if lba % 256 == 255 {
            kprintln!("  {} blocks ok", lba + 1);
        }
    }
    kprintln!("sddiag: {count} blocks, fnv1a {sum:#010x}");
});

// ---- on-board QSPI NOR flash -----------------------------------------------
// The 32-Mbit N25Q032A behind USIC2_CH1 (board manual Table 8); the one
// storage device on this board that is OURS to write, unlike the microSD
// policy above. Plain-SPI mode 3 at ~12 MHz, chip select and the
// WP#/HOLD# straps as GPIOs.

type Nor = SpiNor<UsicSpi, gpio::Output>;

static QFLASH: Mutex<Option<Nor>> = Mutex::new(None);
/// RMW scratch for [`spinor`]'s rewrite path. Its own static, NOT a
/// field of the flash handle: a 4 KiB value materializing on the shell
/// task's stack on the way into the mutex was a hard fault, found the
/// hard way (the MPU guard slots were exhausted, so the overflow
/// faulted raw instead of being caught).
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
    for p in [board::QSPI_NCS, board::QSPI_WP, board::QSPI_HOLD] {
        gpio::Pin::from_ref(p).into_output().set_high();
    }
    for p in [board::QSPI_CLK, board::QSPI_MOSI] {
        let pin = gpio::Pin::from_ref(p);
        pin.output_strength(1); // strong, medium edge
        pin.set_mode(gpio::Mode::Alt(p.af));
    }
    gpio::Pin::from_ref(board::QSPI_MISO).set_mode(gpio::Mode::InputTristate);
    thyra_drivers::xmc4::scu::enable_set1(thyra_drivers::xmc4::scu::PERIPH1_USIC2);
    // SAFETY: clock and reset handled the line above; the board tree
    // owns the base address.
    let bus = unsafe { UsicSpi::new(board::QSPI.base) };
    let hz = match thyra_kernel::measure_cpu_hz() {
        0 => 144_000_000,
        h => h,
    };
    bus.init(hz, 12_000_000, board::QSPI_DX0_SOURCE);
    let cs = gpio::Pin::from_ref(board::QSPI_NCS).into_output();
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
    info: "4 MiB N25Q032A NOR on USIC2_CH1 (SPI mode 3, 12 MHz)",
    block: Some(&QFLASH_OPS),
};

thyra_kernel::command!("flashid", "JEDEC id of the QSPI NOR flash", |_| {
    let mut guard = QFLASH.lock();
    if guard.is_none() {
        match qflash_up() {
            None => return kprintln!("qspi: no response (bus floats)"),
            Some((q, id)) => {
                kprintln!(
                    "jedec {:02x} {:02x} {:02x}: {} KiB{}",
                    id[0], id[1], id[2],
                    (1usize << id[2]) / 1024,
                    if id == [0x20, 0xBA, 0x16] { " (Micron N25Q032A): PASS" } else { "" },
                );
                *guard = Some(q);
            }
        }
    } else {
        kprintln!("qspi: up (probed earlier); `ls /dev` shows flash0");
    }
});

/// Put this board's devices in the registry. Called once from the
/// platform's `platform_tasks`, in every image.
pub fn register() {
    for d in [&SD_DEVICE, &QFLASH_DEVICE, &CONSOLE_DEVICE] {
        if !thyra_kernel::dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
}
