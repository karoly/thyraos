//! Storage bring-up for the DISCO: the soldered 4 GB eMMC on SDMMC1,
//! plus the console and RNG registry entries. Registered into the
//! kernel device registry so the platform's `/dev`, `mount` and
//! disk-loaded programs work in every image (application or examples).
//! Platform bring-up, not example code: [`register`] runs from the
//! M7's `platform_tasks`. The eMMC diagnostic commands (`sdinfo`,
//! `sdread`, `sddiag`) live here too, next to the bring-up they poke.

use core::sync::atomic::{AtomicBool, Ordering};

use board_current as board;
use thyra_drivers::stm32h7::{gpio, sdmmc};
use thyra_kernel::kprintln;
use thyra_kernel::sync::Mutex;

    fn emmc_up() -> Result<(sdmmc::Emmc, [u32; 4]), sdmmc::Error> {
        static ROUTED: AtomicBool = AtomicBool::new(false);
        if !ROUTED.swap(true, Ordering::AcqRel) {
            for p in [board::EMMC_CK, board::EMMC_CMD, board::EMMC_D0] {
                let pin = gpio::Pin::from_ref(p);
                pin.very_high_speed(); // 25 MHz CK needs real slew
                pin.pull_up(); // DAT/CMD idle released; no external pulls
                pin.into_alternate(p.af);
            }
        }
        sdmmc::Emmc::init()
    }

    thyra_kernel::command!("sdinfo", "identify the on-board eMMC (SDMMC1)", |_| {
        let (mut mmc, cid) = match emmc_up() {
            Err(e) => return kprintln!("emmc: init failed ({e:?})"),
            Ok(x) => x,
        };
        let (mid, name, psn) = sdmmc::decode_cid(&cid);
        let name = core::str::from_utf8(&name).unwrap_or("?");
        kprintln!(
            "eMMC \"{name}\" (manufacturer {mid:#04x}), serial {psn:#010x}, {}",
            if mmc.sector_mode() { "sector-addressed" } else { "byte-addressed" }
        );
        let mut ext = [0u8; 512];
        match mmc.read_ext_csd(&mut ext) {
            Err(e) => kprintln!("ext_csd: read failed ({e:?})"),
            Ok(()) => {
                let sectors = u32::from_le_bytes([ext[212], ext[213], ext[214], ext[215]]);
                kprintln!(
                    "capacity {} MiB ({sectors} sectors), ext_csd rev {}, device type {:#04x}",
                    sectors / 2048,
                    ext[192],
                    ext[196]
                );
            }
        }
    });

    thyra_kernel::command!("sddiag", "sddiag [hz]: staged eMMC read diagnostics", |args| {
        let (mut mmc, _) = match emmc_up() {
            Err(e) => return kprintln!("emmc: init failed ({e:?})"),
            Ok(x) => x,
        };
        if let Ok(hz) = args.trim().parse::<u32>() {
            mmc.set_data_hz(hz);
            kprintln!("data clock set to {hz} Hz");
        }
        match mmc.card_status() {
            Err(e) => kprintln!("CMD13 failed ({e:?})"),
            Ok(s) => kprintln!(
                "card status {s:#010x}: state {}, ready_for_data {}",
                (s >> 9) & 0xF,
                (s >> 8) & 1
            ),
        }
        let (resp, snaps, dcount, words) = mmc.diag_read(0);
        kprintln!("CMD17 resp1 {resp:#010x}");
        for (i, s) in snaps.iter().enumerate() {
            kprintln!("  sta[{i}] {s:#010x}");
        }
        kprintln!("dcount {dcount}, fifo words drained {words}");
        match mmc.card_status() {
            Err(e) => kprintln!("post status: CMD13 failed ({e:?})"),
            Ok(s) => kprintln!("post status {s:#010x} (state {})", (s >> 9) & 0xF),
        }
        match mmc.stop_transmission() {
            Err(e) => kprintln!("CMD12: {e:?}"),
            Ok(s) => kprintln!("CMD12 ok, status {s:#010x}"),
        }
        mmc.host_data_reset();
        // Write direction: host drives DAT0. LBA far outside the demo
        // volume's 64 MiB partition, so nothing of value is at risk.
        let junk = [0xA5u8; 512];
        match mmc.write_block(1_000_000, &junk) {
            Err(e) => kprintln!("write test: {e:?}"),
            Ok(()) => kprintln!("write test: OK (DAT0 host->card works)"),
        }
        let mut back = [0u8; 512];
        match mmc.read_block(1_000_000, &mut back) {
            Err(e) => kprintln!("readback: {e:?}"),
            Ok(()) => kprintln!(
                "readback: OK, {}",
                if back == junk { "data matches" } else { "DATA MISMATCH" }
            ),
        }
    });

    thyra_kernel::command!("sdread", "sdread [lba]: dump a block's first 64 bytes", |args| {
        let lba: u32 = match args.trim() {
            "" => 0,
            s => match s.parse() {
                Ok(n) => n,
                _ => return kprintln!("usage: sdread [lba]"),
            },
        };
        let (mut mmc, _) = match emmc_up() {
            Err(e) => return kprintln!("emmc: init failed ({e:?})"),
            Ok(x) => x,
        };
        let mut block = [0u8; 512];
        if let Err(e) = mmc.read_block(lba, &mut block) {
            return kprintln!("emmc: read failed ({e:?})");
        }
        for row in block[..64].chunks(16) {
            let line = heapless_hex(row);
            kprintln!("  {}", line.as_str());
        }
        // An MBR/GPT-formatted device ends block 0 with the boot
        // signature; report it as a plausibility check, not a must.
        if lba == 0 {
            kprintln!(
                "boot signature: {:02x}{:02x} {}",
                block[510],
                block[511],
                if block[510] == 0x55 && block[511] == 0xAA { "(MBR present)" } else { "(no MBR, fine)" }
            );
        }
    });

    /// Hex-format 16 bytes without allocating (no heap in the kernel).
    fn heapless_hex(bytes: &[u8]) -> heapless_str::HexLine {
        heapless_str::HexLine::from(bytes)
    }

    mod heapless_str {
        pub struct HexLine {
            buf: [u8; 48],
            len: usize,
        }

        impl HexLine {
            pub fn as_str(&self) -> &str {
                core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
            }
        }

        impl From<&[u8]> for HexLine {
            fn from(bytes: &[u8]) -> HexLine {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                let mut l = HexLine { buf: [b' '; 48], len: 0 };
                for (i, b) in bytes.iter().take(16).enumerate() {
                    l.buf[i * 3] = HEX[(b >> 4) as usize];
                    l.buf[i * 3 + 1] = HEX[(b & 0xF) as usize];
                    l.len = i * 3 + 2;
                }
                l
            }
        }
    }

    // ---- device registration + mkfs ----------------------------------------

    /// The registry's handle: lazily brought up, dropped on error so
    /// the next operation re-initializes (which includes the IP reset).
    static EMMC_DEV: Mutex<Option<sdmmc::Emmc>> = Mutex::new(None);

    fn emmc_op<R>(
        f: impl FnOnce(&mut sdmmc::Emmc) -> Result<R, sdmmc::Error>,
    ) -> Result<R, thyra_hal::BusError> {
        let mut guard = EMMC_DEV.lock();
        if guard.is_none() {
            *guard = Some(emmc_up().map_err(|_| thyra_hal::BusError::Timeout)?.0);
        }
        let r = f(guard.as_mut().unwrap()).map_err(|_| thyra_hal::BusError::Timeout);
        if r.is_err() {
            *guard = None;
        }
        r
    }

    fn emmc_read(lba: u32, buf: &mut [u8; 512]) -> Result<(), thyra_hal::BusError> {
        emmc_op(|m| m.read_block(lba, buf))
    }

    fn emmc_write(lba: u32, buf: &[u8; 512]) -> Result<(), thyra_hal::BusError> {
        emmc_op(|m| m.write_block(lba, buf))
    }

    fn emmc_blocks() -> u32 {
        emmc_op(|m| m.capacity_blocks()).unwrap_or(0)
    }

    static EMMC_OPS: thyra_kernel::dev::BlockOps = thyra_kernel::dev::BlockOps {
        read: emmc_read,
        write: emmc_write,
        blocks: emmc_blocks,
    };
    static EMMC_DEVICE: thyra_kernel::dev::Device = thyra_kernel::dev::Device {
        name: "emmc0",
        class: thyra_kernel::dev::Class::Block,
        info: "4 GB eMMC on SDMMC1 (1-bit, 25 MHz)",
        block: Some(&EMMC_OPS),
    };
    static CONSOLE_DEVICE: thyra_kernel::dev::Device = thyra_kernel::dev::Device {
        name: "console",
        class: thyra_kernel::dev::Class::Console,
        info: "USART3 via ST-LINK VCP, 460800 8N1",
        block: None,
    };
    static RNG_DEVICE: thyra_kernel::dev::Device = thyra_kernel::dev::Device {
        name: "rng0",
        class: thyra_kernel::dev::Class::Rng,
        info: "true random number generator",
        block: None,
    };


/// Put this board's devices in the registry. Called once from the
/// M7's `platform_tasks`, in every image.
pub fn register() {
    for d in [&EMMC_DEVICE, &CONSOLE_DEVICE, &RNG_DEVICE] {
        if !thyra_kernel::dev::register(d) {
            kprintln!("devreg: could not register {}", d.name);
        }
    }
}
