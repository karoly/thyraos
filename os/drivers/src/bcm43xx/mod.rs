//! Broadcom BCM43xx SDIO WiFi: the backplane access layer.
//!
//! A BCM43xx exposes its internal bus (chipcommon, the ARM core, the
//! WLAN core, SoC RAM) through SDIO function 1: three window registers
//! pick a 32 KiB-aligned backplane base, and reads or writes inside
//! function 1's low 32 KiB land in that window. Setting bit 15 of the
//! function-1 address makes the access a 4-byte one, which the
//! backplane requires for register words. Register addresses follow
//! the vendor driver lineage (bcmdhd/brcmfmac), cross-checked against
//! the values the chip actually answers on this board.
//!
//! Written over any [`SdHost`] through the SDIO function protocol in
//! `crate::sd::sdio`; the Pico-Pi runs it on the i.MX7's uSDHC.

pub mod wifi;
pub mod wlan;

#[cfg(test)]
mod tests;

use core::cell::Cell;

use thyra_hal::SdHost;

use crate::sd::sdio::{self, SdioError};

// CCCR (function 0) registers.
const CCCR_IOEX: u32 = 0x02;
const CCCR_IORX: u32 = 0x03;
const CCCR_BIC: u32 = 0x07; // bus interface control (bus width)

// Function-1 SBSDIO registers (function-1 address space).
const F1_SBADDRLOW: u32 = 0x1000a;
const F1_SBADDRMID: u32 = 0x1000b;
const F1_SBADDRHIGH: u32 = 0x1000c;
const F1_CHIPCLKCSR: u32 = 0x1000e;

// CHIPCLKCSR bits.
const ALP_AVAIL_REQ: u8 = 0x08;
const FORCE_HW_CLKREQ_OFF: u8 = 0x20;
const ALP_AVAIL: u8 = 0x40;

/// Window geometry: 32 KiB, and bit 15 marks a 4-byte access.
const WINDOW: u32 = 0x8000;
const ACCESS_4B: u32 = 0x8000;

/// Chipcommon core, the first stop on every Broadcom backplane.
pub const CHIPCOMMON: u32 = 0x1800_0000;

pub struct Backplane<'a, H: SdHost> {
    host: &'a H,
    /// The window base currently programmed, to skip redundant moves.
    window: Cell<u32>,
}

impl<'a, H: SdHost> Backplane<'a, H> {
    pub fn new(host: &'a H) -> Self {
        Self { host, window: Cell::new(u32::MAX) }
    }

    pub fn host(&self) -> &'a H {
        self.host
    }

    /// Enable function 1 (backplane access) and wait for the card to
    /// report it ready.
    pub fn enable_f1(&self) -> Result<(), SdioError> {
        let ioe = sdio::io_rw_direct(self.host, 0, CCCR_IOEX, None)?;
        sdio::io_rw_direct(self.host, 0, CCCR_IOEX, Some(ioe | 1 << 1))?;
        for _ in 0..10_000 {
            if sdio::io_rw_direct(self.host, 0, CCCR_IORX, None)? & 1 << 1 != 0 {
                return Ok(());
            }
        }
        Err(SdioError::NotReady)
    }

    /// 4-bit bus and full clock, card side (CCCR) and host together.
    pub fn full_speed(&self) -> Result<(), SdioError> {
        let bic = sdio::io_rw_direct(self.host, 0, CCCR_BIC, None)?;
        sdio::io_rw_direct(self.host, 0, CCCR_BIC, Some(bic & !0x3 | 0x2))?;
        self.host.set_bus_width(true);
        self.host.set_clock(25_000_000);
        Ok(())
    }

    /// Ask for the always-live (ALP) clock, the slow-but-steady one
    /// backplane register access needs, and wait until it is granted.
    /// The write is the vendor driver's init value: request ALP and
    /// take manual charge of the clock request line.
    pub fn request_alp(&self) -> Result<(), SdioError> {
        sdio::io_rw_direct(self.host, 1, F1_CHIPCLKCSR, Some(FORCE_HW_CLKREQ_OFF | ALP_AVAIL_REQ))?;
        for _ in 0..50_000 {
            if sdio::io_rw_direct(self.host, 1, F1_CHIPCLKCSR, None)? & ALP_AVAIL != 0 {
                return Ok(());
            }
        }
        Err(SdioError::NotReady)
    }

    /// Program a function's transfer block size in its FBR, verified
    /// by readback (a silently ignored write turns every block-mode
    /// CMD53 into an out-of-range rejection later).
    pub fn set_block_size(&self, func: u32, size: u16) -> Result<(), SdioError> {
        let fbr = 0x100 * func + 0x10;
        sdio::io_rw_direct(self.host, 0, fbr, Some(size as u8))?;
        sdio::io_rw_direct(self.host, 0, fbr + 1, Some((size >> 8) as u8))?;
        let lo = sdio::io_rw_direct(self.host, 0, fbr, None)? as u16;
        let hi = sdio::io_rw_direct(self.host, 0, fbr + 1, None)? as u16;
        if hi << 8 | lo != size {
            return Err(SdioError::Host(thyra_hal::BusError::Bus));
        }
        Ok(())
    }

    fn set_window(&self, addr: u32) -> Result<(), SdioError> {
        let base = addr & !(WINDOW - 1);
        if self.window.get() == base {
            return Ok(());
        }
        sdio::io_rw_direct(self.host, 1, F1_SBADDRLOW, Some((base >> 8) as u8))?;
        sdio::io_rw_direct(self.host, 1, F1_SBADDRMID, Some((base >> 16) as u8))?;
        sdio::io_rw_direct(self.host, 1, F1_SBADDRHIGH, Some((base >> 24) as u8))?;
        self.window.set(base);
        Ok(())
    }

    /// One 32-bit backplane register read at absolute address `addr`.
    pub fn read32(&self, addr: u32) -> Result<u32, SdioError> {
        self.set_window(addr)?;
        let mut b = [0u8; 4];
        sdio::io_rw_extended(self.host, 1, (addr & (WINDOW - 1)) | ACCESS_4B, &mut b, false)?;
        Ok(u32::from_le_bytes(b))
    }

    /// One 32-bit backplane register write.
    pub fn write32(&self, addr: u32, v: u32) -> Result<(), SdioError> {
        self.set_window(addr)?;
        let mut b = v.to_le_bytes();
        sdio::io_rw_extended(self.host, 1, (addr & (WINDOW - 1)) | ACCESS_4B, &mut b, true)
    }

    /// Bulk data into the backplane (firmware download): the window
    /// walks along with `addr`. Byte-mode CMD53 in F1-block-size
    /// chunks: this chip rejects our block-mode writes on F1 (R5
    /// out-of-range), and the vendor lineage also moves F1 data in
    /// byte mode, so match it.
    pub fn write_bulk(&self, mut addr: u32, data: &[u8], scratch: &mut [u8]) -> Result<(), SdioError> {
        let mut off = 0;
        while off < data.len() {
            let in_window = (WINDOW - (addr & (WINDOW - 1))) as usize;
            let n = (data.len() - off).min(in_window).min(64);
            let padded = (n + 3) & !3;
            self.set_window(addr)?;
            scratch[..padded].fill(0);
            scratch[..n].copy_from_slice(&data[off..off + n]);
            sdio::io_rw_extended(self.host, 
                1,
                (addr & (WINDOW - 1)) | ACCESS_4B,
                &mut scratch[..padded],
                true,
            )?;
            addr += n as u32;
            off += n;
        }
        Ok(())
    }

    /// The chipcommon identity word: (chip id, chip revision).
    pub fn chip_id(&self) -> Result<(u16, u8), SdioError> {
        let v = self.read32(CHIPCOMMON)?;
        Ok((v as u16, (v >> 16 & 0xf) as u8))
    }

    /// Bulk data OUT of the backplane (RAM readback, console dump).
    /// Same byte-mode chunking as [`Backplane::write_bulk`].
    pub fn read_bulk(&self, mut addr: u32, out: &mut [u8]) -> Result<(), SdioError> {
        let mut off = 0;
        while off < out.len() {
            let in_window = (WINDOW - (addr & (WINDOW - 1))) as usize;
            let n = (out.len() - off).min(in_window).min(64);
            let padded = (n + 3) & !3;
            self.set_window(addr)?;
            let mut tmp = [0u8; 64];
            sdio::io_rw_extended(self.host, 
                1,
                (addr & (WINDOW - 1)) | ACCESS_4B,
                &mut tmp[..padded],
                false,
            )?;
            out[off..off + n].copy_from_slice(&tmp[..n]);
            addr += n as u32;
            off += n;
        }
        Ok(())
    }

    /// Ask for the fast (HT) clock, which firmware download prefers.
    /// Bounded: at the full bus clock the poll below spans about a
    /// second, far beyond the PMU's worst case.
    pub fn request_ht(&self) -> Result<(), SdioError> {
        sdio::io_rw_direct(self.host, 1, F1_CHIPCLKCSR, Some(HT_AVAIL_REQ))?;
        for _ in 0..200_000 {
            if sdio::io_rw_direct(self.host, 1, F1_CHIPCLKCSR, None)? & HT_AVAIL != 0 {
                return Ok(());
            }
        }
        Err(SdioError::NotReady)
    }

    // ---- AI (ARM DMP) core control -------------------------------------

    fn core_disable(&self, wrap: u32, prereset: u32, reset: u32) -> Result<(), SdioError> {
        if self.read32(wrap + AI_RESETCTRL)? & AI_RESET == 0 {
            self.write32(wrap + AI_IOCTRL, prereset | AI_FGC | AI_CLK)?;
            self.read32(wrap + AI_IOCTRL)?;
            self.write32(wrap + AI_RESETCTRL, AI_RESET)?;
        }
        self.write32(wrap + AI_IOCTRL, reset | AI_FGC | AI_CLK)?;
        self.read32(wrap + AI_IOCTRL)?;
        Ok(())
    }

    /// The brcmfmac AI reset dance: disable with `prereset`, hold
    /// `reset` through the reset release, run with `postreset`.
    pub fn core_reset(&self, wrap: u32, prereset: u32, reset: u32, postreset: u32) -> Result<(), SdioError> {
        self.core_disable(wrap, prereset, reset)?;
        for _ in 0..50 {
            if self.read32(wrap + AI_RESETCTRL)? & AI_RESET == 0 {
                break;
            }
            self.write32(wrap + AI_RESETCTRL, 0)?;
        }
        self.write32(wrap + AI_IOCTRL, postreset | AI_CLK)?;
        self.read32(wrap + AI_IOCTRL)?;
        Ok(())
    }

    /// Walk the EROM (its address sits in chipcommon +0xfc) and record
    /// the register base and wrapper of the cores the WiFi bring-up
    /// touches.
    pub fn discover_cores(&self) -> Result<Cores, SdioError> {
        let mut cores = Cores::default();
        let erom = self.read32(CHIPCOMMON + 0xfc)?;
        let mut p = erom;
        let mut part: u32 = 0;
        let mut have_base = false;
        // A bounded walk: real EROMs on these chips are well under a
        // hundred descriptors.
        for _ in 0..256 {
            let desc = self.read32(p)?;
            p += 4;
            match desc & 0xf {
                0xf => break, // end of table
                0x1 => {
                    // Component: partnum in [19:8]; one more CI word.
                    part = desc >> 8 & 0xfff;
                    self.read32(p)?;
                    p += 4;
                    have_base = false;
                }
                0x5 | 0xd => {
                    // Address descriptor (bit 3 set = 64-bit, one
                    // extra word of upper address to skip).
                    let base = desc & 0xffff_f000;
                    let stype = desc >> 6 & 0x3;
                    let sztype = desc >> 4 & 0x3;
                    if desc & 0x8 != 0 {
                        p += 4;
                    }
                    if sztype == 3 {
                        // Explicit size descriptor follows (skip, plus
                        // its upper word for 64-bit sizes).
                        let sz = self.read32(p)?;
                        p += 4;
                        if sz & 0x8 != 0 {
                            p += 4;
                        }
                    }
                    let slot = match part {
                        0x800 => Some((&mut cores.chipcommon, &mut cores.chipcommon_wrap)),
                        0x829 => Some((&mut cores.sdiod, &mut cores.sdiod_wrap)),
                        0x83e => Some((&mut cores.arm, &mut cores.arm_wrap)),
                        0x812 => Some((&mut cores.d11, &mut cores.d11_wrap)),
                        _ => None,
                    };
                    if let Some((regbase, wrapbase)) = slot {
                        if stype == 0 && !have_base {
                            *regbase = base;
                            have_base = true;
                        }
                        if (stype == 3 || stype == 2) && *wrapbase == 0 {
                            *wrapbase = base;
                        }
                    }
                }
                0x3 => {} // master port descriptor: no payload
                _ => {}
            }
        }
        if cores.arm == 0 || cores.arm_wrap == 0 || cores.sdiod == 0 {
            return Err(SdioError::NoTuple);
        }
        Ok(cores)
    }

    /// Download firmware and NVRAM into chip RAM and let the CR4 run.
    /// `nvram` must already be the processed blob (see [`build_nvram`]).
    /// The caller sleeps afterwards and then reads the console.
    pub fn start_firmware(
        &self,
        cores: &Cores,
        fw: &[u8],
        nvram: &[u8],
        scratch: &mut [u8],
    ) -> Result<(), SdioError> {
        let stage = |s: &str, e: SdioError| {
            thyra_kernel::kprintln!("wifi: stage '{s}' failed: {e:?}");
            e
        };
        // First 32-bit write over CMD53 in the sequence: prove the
        // write path against chip RAM before touching core control.
        self.write32(RAMBASE, 0x5a5a_a5a5).map_err(|e| stage("ram write", e))?;
        if self.read32(RAMBASE).map_err(|e| stage("ram readback", e))? != 0x5a5a_a5a5 {
            return Err(stage("ram verify", SdioError::Host(thyra_hal::BusError::Bus)));
        }

        // Halt the CPU (comes out of reset halted), quiet the radio core.
        self.core_reset(cores.arm_wrap, CPUHALT, CPUHALT, CPUHALT)
            .map_err(|e| stage("halt CR4", e))?;
        if cores.d11_wrap != 0 {
            self.core_reset(cores.d11_wrap, D11_PHYRESET | D11_PHYCLOCKEN, D11_PHYCLOCKEN, D11_PHYCLOCKEN)
                .map_err(|e| stage("quiet D11", e))?;
        }

        self.write_bulk(RAMBASE, fw, scratch)
            .map_err(|e| stage("firmware download", e))?;
        let nv_addr = RAMBASE + RAMSIZE - nvram.len() as u32;
        self.write_bulk(nv_addr, nvram, scratch)
            .map_err(|e| stage("nvram download", e))?;

        // Read the whole image back and compare it, rather than the
        // first eight bytes. Eight bytes prove the transfer started;
        // they say nothing about half a megabyte of it, and a firmware
        // that is downloaded intact but does not run is a different
        // fault from one that arrives corrupted.
        let mut bad = 0usize;
        let mut first_bad = None;
        for (i, want) in fw.chunks(256).enumerate() {
            let off = i * 256;
            let got = &mut scratch[..want.len()];
            self.read_bulk(RAMBASE + off as u32, got)?;
            if got != want {
                bad += 1;
                if first_bad.is_none() {
                    let at = want.iter().zip(got.iter()).position(|(a, b)| a != b).unwrap_or(0);
                    first_bad = Some((off + at, want[at], got[at]));
                }
            }
        }
        if let Some((off, want, got)) = first_bad {
            thyra_kernel::kprintln!(
                "wifi: firmware read-back differs in {bad} of {} chunks, first at {off:#x}: wrote {want:#04x}, read {got:#04x}",
                fw.len().div_ceil(256),
            );
            return Err(SdioError::Host(thyra_hal::BusError::Bus));
        }
        thyra_kernel::kprintln!("wifi: firmware read-back matches all {} bytes", fw.len());

        // Clear the SDIO device core's interrupt status, park the
        // reset vector (the firmware's first word) at address 0, and
        // release the CR4.
        self.write32(cores.sdiod + SDIOD_INTSTATUS, 0xffff_ffff)?;
        let rstvec = u32::from_le_bytes([fw[0], fw[1], fw[2], fw[3]]);
        if rstvec != 0 {
            self.write32(0, rstvec)?;
        }
        self.core_reset(cores.arm_wrap, CPUHALT, 0, 0)?;
        Ok(())
    }

    /// Locate the firmware's shared area (its pointer replaces the
    /// NVRAM token at the last word of RAM once the firmware runs) and
    /// return `console_addr` out of it.
    pub fn console_addr(&self) -> Result<u32, SdioError> {
        let shared_ptr = self.read32(RAMBASE + RAMSIZE - 4)?;
        // The firmware replaces the NVRAM length token here when it
        // boots, so this word is the difference between a running
        // firmware and a silent one.
        thyra_kernel::kprintln!("wifi: shared area pointer {shared_ptr:#010x}");
        if shared_ptr == 0 || shared_ptr & 3 != 0 || shared_ptr < RAMBASE || shared_ptr >= RAMBASE + RAMSIZE {
            return Err(SdioError::NotReady);
        }
        let mut sh = [0u8; 24];
        self.read_bulk(shared_ptr, &mut sh)?;
        Ok(u32::from_le_bytes([sh[20], sh[21], sh[22], sh[23]]))
    }

    /// Dump the firmware's in-RAM console ring into `out`; returns how
    /// many bytes are valid. The layout is the vendor lineage's
    /// rte_console: two vcons words, then {buf, buf_size, idx}.
    pub fn read_console(&self, console: u32, out: &mut [u8]) -> Result<usize, SdioError> {
        let mut log = [0u8; 12];
        self.read_bulk(console + 8, &mut log)?;
        let buf = u32::from_le_bytes(log[0..4].try_into().unwrap());
        thyra_kernel::kprintln!(
            "wifi: console at {console:#010x}, ring buf {buf:#010x} size {} idx {}",
            u32::from_le_bytes(log[4..8].try_into().unwrap()),
            u32::from_le_bytes(log[8..12].try_into().unwrap()),
        );
        let size = u32::from_le_bytes(log[4..8].try_into().unwrap());
        let idx = u32::from_le_bytes(log[8..12].try_into().unwrap());
        if buf == 0 || size == 0 || size > 0x1_0000 || idx > size {
            return Err(SdioError::NotReady);
        }
        let n = (idx as usize).min(out.len());
        self.read_bulk(buf, &mut out[..n])?;
        Ok(n)
    }
}

/// Backplane addresses of the cores the bring-up drives.
#[derive(Default)]
pub struct Cores {
    pub chipcommon: u32,
    pub chipcommon_wrap: u32,
    pub sdiod: u32,
    pub sdiod_wrap: u32,
    pub arm: u32,
    pub arm_wrap: u32,
    pub d11: u32,
    pub d11_wrap: u32,
}

// AI wrapper registers and bits.
const AI_IOCTRL: u32 = 0x408;
const AI_RESETCTRL: u32 = 0x800;
const AI_CLK: u32 = 0x0001;
const AI_FGC: u32 = 0x0002;
const AI_RESET: u32 = 0x0001;
/// ARM CR4 ioctrl flag: hold the CPU while its core runs.
const CPUHALT: u32 = 0x0020;
const D11_PHYCLOCKEN: u32 = 0x0004;
const D11_PHYRESET: u32 = 0x0008;

/// SDIO device core: interrupt status register.
const SDIOD_INTSTATUS: u32 = 0x020;

// CHIPCLKCSR bits beyond the ALP pair above.
const HT_AVAIL_REQ: u8 = 0x10;
const HT_AVAIL: u8 = 0x80;

/// BCM4335/4339 CR4 tightly-coupled RAM.
pub const RAMBASE: u32 = 0x0018_0000;
pub const RAMSIZE: u32 = 0x000c_0000;

/// Convert NVRAM text (the vendor calibration file) into the download
/// blob: comments and blank lines dropped, each `key=value` kept
/// NUL-terminated, padded to a word, and closed with the length token
/// the firmware checks. Returns the blob length in `out`.
pub fn build_nvram(text: &[u8], out: &mut [u8]) -> usize {
    let mut n = 0;
    for line in text.split(|&b| b == b'\n') {
        let line = trim(line);
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        out[n..n + line.len()].copy_from_slice(line);
        n += line.len();
        out[n] = 0;
        n += 1;
    }
    let padded = (n + 1 + 3) & !3;
    while n < padded {
        out[n] = 0;
        n += 1;
    }
    let words = (padded / 4) as u32;
    let token = (!words << 16) | (words & 0xffff);
    out[n..n + 4].copy_from_slice(&token.to_le_bytes());
    n + 4
}

fn trim(mut s: &[u8]) -> &[u8] {
    while let [b' ' | b'\t' | b'\r', rest @ ..] = s {
        s = rest;
    }
    while let [rest @ .., b' ' | b'\t' | b'\r'] = s {
        s = rest;
    }
    s
}
