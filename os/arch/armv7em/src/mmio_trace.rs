//! Log every write into a memory-mapped window, from code that cannot
//! be read: the way a register map is recovered from a closed driver by
//! observation alone.
//!
//! The window is made read-only in the MPU. A store into it then takes
//! a precise MemManage fault with the faulting instruction's address in
//! the stacked PC and the target address in MMFAR. The fault handler
//! decodes the store, reads the value from the faulting context (the
//! hardware frame for r0-r3, r12 and lr; a copy the shim made of r4-r11
//! for the rest), records `(offset, value, pc)`, performs the store
//! itself with the window briefly writable, steps the stacked PC past
//! the instruction and returns. The traced code never notices. Reads
//! pass through untouched, which keeps the decoder to store forms and
//! costs nothing the map needs.
//!
//! ARMv8-M only, because that MPU has the read-only privileged mode and
//! the 32-byte region granularity this relies on; the v7-M build keeps
//! the stubs so callers compile. The decoder covers the store forms a C
//! compiler emits for a register struct behind a base pointer: STR,
//! STRB, STRH in their 16-bit and 32-bit immediate and register-offset
//! encodings, STRD, and STM/STMDB. Anything else is logged as unknown
//! with its opcode, and from that point the window is left writable so
//! the run completes; the log says where it stopped being complete.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// One recorded write.
#[derive(Clone, Copy)]
pub struct Entry {
    /// Byte offset of the write inside the window.
    pub offset: u32,
    /// Access width in bytes: 1, 2 or 4. 0 marks an undecodable store
    /// (then `value` holds the opcode halfwords, `pc` its address).
    pub size: u8,
    pub value: u32,
    pub pc: u32,
}

/// The log's bookkeeping. The entries themselves live in a buffer the
/// caller lends to [`arm`], so this facility costs an image that never
/// traces nothing but a few words: the first version kept a 12 KiB
/// static here and the debug suite image, which has about a kilobyte to
/// spare, stopped linking.
pub struct Log {
    entries: *mut Entry,
    capacity: usize,
    pub count: usize,
    /// Writes that did not fit.
    pub dropped: u32,
    /// The first store the decoder could not handle, if any: after it
    /// the window was left writable and the log is incomplete.
    pub gave_up_at: Option<u32>,
}

impl Log {
    /// The recorded entries.
    pub fn entries(&self) -> &[Entry] {
        if self.entries.is_null() {
            return &[];
        }
        unsafe { core::slice::from_raw_parts(self.entries, self.count) }
    }
}

static mut LOG: Log = Log { entries: core::ptr::null_mut(), capacity: 0, count: 0, dropped: 0, gave_up_at: None };

static ACTIVE: AtomicBool = AtomicBool::new(false);
static BASE: AtomicU32 = AtomicU32::new(0);
static LEN: AtomicU32 = AtomicU32::new(0);

/// r4 to r11 as they were when the last MemManage fault was taken,
/// copied there by the fault shim before it touches anything, and
/// reloaded from here when the shim returns, so an emulated store with
/// writeback into one of them lands in the real register.
#[no_mangle]
pub static mut _THYRA_FAULT_HI_REGS: [u32; 8] = [0; 8];

// ---- the MPU (ARMv8-M) ---------------------------------------------------------

const MPU_CTRL: usize = 0xE000_ED94;
const MPU_RNR: usize = 0xE000_ED98;
const MPU_RBAR: usize = 0xE000_ED9C;
const MPU_RLAR: usize = 0xE000_EDA0;
const MPU_MAIR0: usize = 0xE000_EDC0;
/// The region this facility owns. The v8-M build guards stacks with
/// MSPLIM, so the MPU is otherwise unused here.
const REGION: u32 = 0;
/// RBAR: SH=00 (device), XN=1, AP in bits 2:1.
const AP_RW_PRIV: u32 = 0b00 << 1;
const AP_RO_PRIV: u32 = 0b10 << 1;
const XN: u32 = 1;

#[cfg(feature = "v8m")]
unsafe fn program_region(base: u32, len: u32, ap: u32) {
    asm_barrier();
    write_volatile(MPU_RNR as *mut u32, REGION);
    // Attribute index 0: Device-nGnRE, so the window keeps device
    // ordering while the MPU overrides the default map for it.
    write_volatile(MPU_MAIR0 as *mut u32, 0x04);
    write_volatile(MPU_RBAR as *mut u32, (base & !31) | ap | XN);
    // RLAR: limit is the last byte, low five bits set; AttrIndx 0; EN.
    write_volatile(MPU_RLAR as *mut u32, ((base + len - 1) & !31) | 1);
    asm_barrier();
}

#[cfg(feature = "v8m")]
unsafe fn mpu_enable(on: bool) {
    asm_barrier();
    // PRIVDEFENA: everything outside our region keeps the default map.
    write_volatile(MPU_CTRL as *mut u32, if on { 1 | (1 << 2) } else { 0 });
    asm_barrier();
}

#[inline(always)]
fn asm_barrier() {
    unsafe { core::arch::asm!("dsb", "isb", options(nostack)) };
}

/// Start logging writes into `[base, base+len)` into `buffer`, which
/// the caller keeps alive until after [`disarm`]. Base and length must
/// be 32-byte aligned. Returns false on a core whose MPU cannot do this.
pub fn arm(base: u32, len: u32, buffer: &'static mut [Entry]) -> bool {
    #[cfg(not(feature = "v8m"))]
    {
        let _ = (base, len, buffer);
        false
    }
    #[cfg(feature = "v8m")]
    unsafe {
        let log = &mut *core::ptr::addr_of_mut!(LOG);
        log.entries = buffer.as_mut_ptr();
        log.capacity = buffer.len();
        log.count = 0;
        log.dropped = 0;
        log.gave_up_at = None;
        BASE.store(base, Ordering::Release);
        LEN.store(len, Ordering::Release);
        program_region(base, len, AP_RO_PRIV);
        mpu_enable(true);
        ACTIVE.store(true, Ordering::Release);
        true
    }
}

/// Stop logging and drop the MPU region.
pub fn disarm() {
    ACTIVE.store(false, Ordering::Release);
    #[cfg(feature = "v8m")]
    unsafe {
        mpu_enable(false);
    }
}

/// The log as it stands. Only meaningful after `disarm`.
pub fn log() -> &'static Log {
    unsafe { &*core::ptr::addr_of!(LOG) }
}

// ---- the fault-side emulator ---------------------------------------------------

/// A decoded store.
enum Store {
    /// One register, `size` bytes, plus an optional base writeback.
    Single { rt: u8, size: u8, wb: Option<(u8, u32)> },
    /// STRD: two words at addr and addr+4, optional writeback.
    Double { rt: u8, rt2: u8, wb: Option<(u8, u32)> },
    /// STM/STMDB: a register list ascending from addr, optional writeback.
    Multi { list: u16, wb: Option<(u8, u32)> },
}

/// Registers of the faulting context, read through the frame and the
/// shim's copy of r4 to r11.
struct Regs {
    frame: *mut u32,
}

impl Regs {
    unsafe fn get(&self, r: u8) -> u32 {
        match r {
            0..=3 => *self.frame.add(r as usize),
            4..=11 => (*core::ptr::addr_of!(_THYRA_FAULT_HI_REGS))[r as usize - 4],
            12 => *self.frame.add(4),
            13 => self.frame as u32 + 32, // sp before the frame was pushed
            14 => *self.frame.add(5),
            _ => *self.frame.add(6),
        }
    }
    unsafe fn set(&self, r: u8, v: u32) {
        match r {
            0..=3 => *self.frame.add(r as usize) = v,
            4..=11 => (*core::ptr::addr_of_mut!(_THYRA_FAULT_HI_REGS))[r as usize - 4] = v,
            12 => *self.frame.add(4) = v,
            14 => *self.frame.add(5) = v,
            _ => {}
        }
    }
}

/// Decode the store at `pc`. Returns the store and the instruction
/// length in bytes, or None for an encoding this decoder does not know.
unsafe fn decode(pc: u32, regs: &Regs) -> Option<(Store, u32)> {
    let hw1 = read_volatile(pc as *const u16) as u32;
    // 16-bit encodings.
    if hw1 >> 11 < 0b11101 {
        let rt = (hw1 & 7) as u8;
        let rn = ((hw1 >> 3) & 7) as u8;
        let _ = rn;
        return match hw1 >> 11 {
            0b01100 => Some((Store::Single { rt, size: 4, wb: None }, 2)), // STR rt,[rn,#imm5*4]
            0b01110 => Some((Store::Single { rt, size: 1, wb: None }, 2)), // STRB
            0b10000 => Some((Store::Single { rt, size: 2, wb: None }, 2)), // STRH
            0b01010 => match (hw1 >> 9) & 7 {
                0b000 => Some((Store::Single { rt, size: 4, wb: None }, 2)), // STR rt,[rn,rm]
                0b001 => Some((Store::Single { rt, size: 2, wb: None }, 2)), // STRH rt,[rn,rm]
                0b010 => Some((Store::Single { rt, size: 1, wb: None }, 2)), // STRB rt,[rn,rm]
                _ => None,
            },
            0b11000 => {
                // STM rn!, {list}: 16-bit form always writes back.
                let rn = ((hw1 >> 8) & 7) as u8;
                let list = (hw1 & 0xff) as u16;
                let base = regs.get(rn);
                Some((Store::Multi { list, wb: Some((rn, base + 4 * list.count_ones())) }, 2))
            }
            _ => None,
        };
    }
    // 32-bit encodings.
    let hw2 = read_volatile((pc + 2) as *const u16) as u32;
    let rn = (hw1 & 0xf) as u8;
    let rt = ((hw2 >> 12) & 0xf) as u8;
    let top = hw1 & 0xffe0;
    // STR/STRB/STRH.W rt,[rn,#imm12]: F8C0 / F880 / F8A0.
    let size_of = |bits: u32| -> Option<u8> {
        match bits {
            0xF8C0 => Some(4),
            0xF880 => Some(1),
            0xF8A0 => Some(2),
            _ => None,
        }
    };
    if let Some(size) = size_of(top) {
        return Some((Store::Single { rt, size, wb: None }, 4));
    }
    // STR/STRB/STRH rt,[rn,#+/-imm8]{!} / post-indexed, and the register
    // form: F840 / F800 / F820 with hw2 bit 11 telling them apart.
    let size = match top {
        0xF840 => Some(4),
        0xF800 => Some(1),
        0xF820 => Some(2),
        _ => None,
    };
    if let Some(size) = size {
        if hw2 & (1 << 11) != 0 {
            let p = hw2 & (1 << 10) != 0;
            let u = hw2 & (1 << 9) != 0;
            let w = hw2 & (1 << 8) != 0;
            let imm = hw2 & 0xff;
            let base = regs.get(rn);
            let offset = if u { base.wrapping_add(imm) } else { base.wrapping_sub(imm) };
            // Writeback when W (pre-indexed with !) or !P (post-indexed).
            let wb = if w || !p { Some((rn, offset)) } else { None };
            return Some((Store::Single { rt, size, wb }, 4));
        } else if hw2 & 0xfc0 == 0 {
            return Some((Store::Single { rt, size, wb: None }, 4)); // [rn, rm, lsl #imm2]
        }
        return None;
    }
    // STRD rt,rt2,[rn,#+/-imm8*4]{!}: 1110 100P U1W0 rn.
    if hw1 & 0xfe50 == 0xe840 {
        let p = hw1 & (1 << 8) != 0;
        let u = hw1 & (1 << 7) != 0;
        let w = hw1 & (1 << 5) != 0;
        let rt2 = ((hw2 >> 8) & 0xf) as u8;
        let imm = (hw2 & 0xff) * 4;
        let base = regs.get(rn);
        let offset = if u { base.wrapping_add(imm) } else { base.wrapping_sub(imm) };
        let wb = if w || !p { Some((rn, offset)) } else { None };
        return Some((Store::Double { rt, rt2, wb }, 4));
    }
    // STM.W rn{!},{list}: E880|W; STMDB rn{!},{list}: E900|W.
    if hw1 & 0xffd0 == 0xe880 || hw1 & 0xffd0 == 0xe900 {
        let w = hw1 & (1 << 5) != 0;
        let list = (hw2 & 0xffff) as u16;
        let n = 4 * list.count_ones();
        let base = regs.get(rn);
        let wb = if w {
            Some((rn, if hw1 & 0xffd0 == 0xe880 { base + n } else { base - n }))
        } else {
            None
        };
        return Some((Store::Multi { list, wb }, 4));
    }
    None
}

unsafe fn record(offset: u32, size: u8, value: u32, pc: u32) {
    let log = &mut *core::ptr::addr_of_mut!(LOG);
    if log.count < log.capacity {
        *log.entries.add(log.count) = Entry { offset, size, value, pc };
        log.count += 1;
    } else {
        log.dropped += 1;
    }
}

/// Advance the stacked xPSR's ITSTATE past one instruction, so skipping
/// a store inside an IT block leaves the block's remaining condition
/// bookkeeping right (ITAdvance in the architecture manual).
unsafe fn advance_itstate(frame: *mut u32) {
    let xpsr = *frame.add(7);
    let it = ((xpsr >> 25) & 3) | (((xpsr >> 10) & 0x3f) << 2);
    if it == 0 {
        return;
    }
    let next = if it & 7 == 0 { 0 } else { (it & 0xe0) | ((it << 1) & 0x1f) };
    let cleared = xpsr & !((3 << 25) | (0x3f << 10));
    *frame.add(7) = cleared | ((next & 3) << 25) | (((next >> 2) & 0x3f) << 10);
}

/// The hook `fault_common` calls first on every MemManage fault. When a
/// trace is armed and the fault is a data access into the window, this
/// logs the store, performs it, steps the PC and returns true, and the
/// caller then simply returns to the frame. Otherwise false.
pub unsafe fn on_fault(cfsr: u32, mmfar: u32, frame: *mut u32) -> bool {
    const DACCVIOL: u32 = 1 << 1;
    const MMARVALID: u32 = 1 << 7;
    if !ACTIVE.load(Ordering::Acquire) || cfsr & DACCVIOL == 0 || cfsr & MMARVALID == 0 {
        return false;
    }
    let base = BASE.load(Ordering::Relaxed);
    let len = LEN.load(Ordering::Relaxed);
    if mmfar < base || mmfar >= base + len {
        return false;
    }
    let pc = *frame.add(6);
    let regs = Regs { frame };

    #[cfg(feature = "v8m")]
    {
        let (store, ilen) = match decode(pc, &regs) {
            Some(d) => d,
            None => {
                // Not ours to decode: note it, open the window for good
                // so the run completes, and let the store retry.
                let hw1 = read_volatile(pc as *const u16) as u32;
                let hw2 = read_volatile((pc + 2) as *const u16) as u32;
                record(mmfar - base, 0, hw1 | (hw2 << 16), pc);
                let log = &mut *core::ptr::addr_of_mut!(LOG);
                if log.gave_up_at.is_none() {
                    log.gave_up_at = Some(pc);
                }
                program_region(base, len, AP_RW_PRIV);
                ACTIVE.store(false, Ordering::Release);
                write_volatile(0xE000_ED28 as *mut u32, cfsr); // W1C
                return true;
            }
        };

        // Perform the store with the window writable.
        program_region(base, len, AP_RW_PRIV);
        match store {
            Store::Single { rt, size, wb } => {
                let v = regs.get(rt);
                match size {
                    1 => write_volatile(mmfar as *mut u8, v as u8),
                    2 => write_volatile(mmfar as *mut u16, v as u16),
                    _ => write_volatile(mmfar as *mut u32, v),
                }
                record(mmfar - base, size, v, pc);
                if let Some((rn, nv)) = wb {
                    regs.set(rn, nv);
                }
            }
            Store::Double { rt, rt2, wb } => {
                let (a, b) = (regs.get(rt), regs.get(rt2));
                write_volatile(mmfar as *mut u32, a);
                write_volatile((mmfar + 4) as *mut u32, b);
                record(mmfar - base, 4, a, pc);
                record(mmfar + 4 - base, 4, b, pc);
                if let Some((rn, nv)) = wb {
                    regs.set(rn, nv);
                }
            }
            Store::Multi { list, wb } => {
                let mut addr = mmfar;
                for r in 0..16u8 {
                    if list & (1 << r) != 0 {
                        let v = regs.get(r);
                        write_volatile(addr as *mut u32, v);
                        record(addr - base, 4, v, pc);
                        addr += 4;
                    }
                }
                if let Some((rn, nv)) = wb {
                    regs.set(rn, nv);
                }
            }
        }
        program_region(base, len, AP_RO_PRIV);

        *frame.add(6) = pc + ilen;
        advance_itstate(frame);
        write_volatile(0xE000_ED28 as *mut u32, cfsr); // W1C
        true
    }
    #[cfg(not(feature = "v8m"))]
    {
        let _ = (pc, regs, len);
        false
    }
}
