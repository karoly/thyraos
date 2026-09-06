//! The application loader: turn a TAP2 app stream into a running task.
//!
//! A TAP2 image (produced by `cargo xtask` from a normal ELF) is built to
//! be loaded ANYWHERE: the app is linked at address 0, and the file
//! carries the fixups that make it correct at whatever address the
//! loader picks from its pool. Layout, all little-endian, streaming-
//! friendly (relocations LAST, so one forward pass suffices, which is
//! exactly what the filesystem's streaming reads provide):
//!
//! ```text
//! header  (36 B): magic "TAP2", arch, min api version, blob_len,
//!                 bss_len, stack_len, entry_off, reloc_count, flags
//!                 (bit 0 is the daemon flag: the app runs in the background)
//! blob    (blob_len B): text + rodata + data, as linked at 0
//! relocs  (16 B each): kind, offset, value (the address the fixup
//!                      site must hold under base 0; the loader adds
//!                      the real base)
//! ```
//!
//! The loaded block is one pool allocation: `[blob][bss][stack]`, the
//! stack at the top. After patching, the arch's `sync_code` makes the
//! bytes executable, and the app spawns as a task whose argument is
//! its entry address; the entry receives the kernel's API table and
//! calls services only through it.

use crate::pool::{Block, Pool};
use crate::sync::Mutex;
use crate::{api, sched};

pub const MAGIC: u32 = u32::from_le_bytes(*b"TAP2");
pub const ARCH_ARM: u32 = 1;
pub const ARCH_AARCH64: u32 = 2;
pub const ARCH_RISCV64: u32 = 3;

/// Fixup kinds, mirrored by the xtask converter.
pub const R_WORD32: u32 = 1;
pub const R_MOVW: u32 = 2; // Thumb2 MOVW imm16 = value low half
pub const R_MOVT: u32 = 3; // Thumb2 MOVT imm16 = value high half
pub const R_WORD64: u32 = 4;
pub const R_MOVW_A32: u32 = 5; // A32 encodings of the same pair
pub const R_MOVT_A32: u32 = 6;

/// One app block: code+data+bss+stack together.
pub const APP_BLOCK: usize = 16 * 1024;
const MAX_APPS: usize = 2;
static APP_POOL: Pool<APP_BLOCK, MAX_APPS> = Pool::new();

/// Live apps, so finished ones can be reaped and their blocks reused.
static RUNNING: Mutex<[Option<(usize, Block<APP_BLOCK, MAX_APPS>)>; MAX_APPS]> =
    Mutex::new([None, None]);

/// The task name shown for each app slot (ps, top): written only while
/// the matching RUNNING slot is free, read via a 'static str after.
struct Names(core::cell::UnsafeCell<[[u8; 16]; MAX_APPS]>);
// SAFETY: mutated only under the RUNNING lock while the slot is free.
unsafe impl Sync for Names {}
static NAMES: Names = Names(core::cell::UnsafeCell::new([[0; 16]; MAX_APPS]));

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LoadError {
    BadMagic,
    WrongArch,
    /// Kernel API older than the app requires.
    ApiVersion,
    TooBig,
    /// No free app slot (run `reap` semantics first, or too many live).
    NoMemory,
    BadReloc,
    Truncated,
    Spawn,
}

const fn own_arch() -> u32 {
    #[cfg(target_arch = "arm")]
    {
        ARCH_ARM
    }
    #[cfg(target_arch = "aarch64")]
    {
        ARCH_AARCH64
    }
    #[cfg(target_arch = "riscv64")]
    {
        ARCH_RISCV64
    }
    #[cfg(not(any(target_arch = "arm", target_arch = "aarch64", target_arch = "riscv64")))]
    {
        0
    }
}

enum State {
    Header,
    Blob { copied: u32 },
    Relocs { done: u32 },
    Complete,
}

/// Incremental loader: construct, `feed` the stream in any chunking,
/// `finish` to spawn.
pub struct Loader {
    state: State,
    /// Partial header/reloc bytes across chunk boundaries.
    stash: [u8; 36],
    stash_len: usize,
    blob_len: u32,
    bss_len: u32,
    stack_len: u32,
    entry_off: u32,
    reloc_count: u32,
    flags: u32,
    /// Offset inside the block that 4 KiB-aligns the load base; the
    /// aarch64 adrp/lo12 pairs are only shift-invariant modulo a page.
    base_off: usize,
    block: Option<Block<APP_BLOCK, MAX_APPS>>,
}

fn u32le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

impl Loader {
    pub fn new() -> Loader {
        Loader {
            state: State::Header,
            stash: [0; 36],
            stash_len: 0,
            blob_len: 0,
            bss_len: 0,
            stack_len: 0,
            entry_off: 0,
            reloc_count: 0,
            flags: 0,
            base_off: 0,
            block: None,
        }
    }

    pub fn feed(&mut self, mut data: &[u8]) -> Result<(), LoadError> {
        while !data.is_empty() {
            match self.state {
                State::Header => {
                    let take = (36 - self.stash_len).min(data.len());
                    self.stash[self.stash_len..self.stash_len + take]
                        .copy_from_slice(&data[..take]);
                    self.stash_len += take;
                    data = &data[take..];
                    if self.stash_len == 36 {
                        self.parse_header()?;
                    }
                }
                State::Blob { copied } => {
                    let take = ((self.blob_len - copied) as usize).min(data.len());
                    let base_off = self.base_off;
                    let block = self.block.as_mut().ok_or(LoadError::TooBig)?;
                    block[base_off + copied as usize..base_off + copied as usize + take]
                        .copy_from_slice(&data[..take]);
                    data = &data[take..];
                    let copied = copied + take as u32;
                    self.state = if copied < self.blob_len {
                        State::Blob { copied }
                    } else if self.reloc_count > 0 {
                        self.stash_len = 0;
                        State::Relocs { done: 0 }
                    } else {
                        State::Complete
                    };
                }
                State::Relocs { done } => {
                    let take = (16 - self.stash_len).min(data.len());
                    self.stash[self.stash_len..self.stash_len + take]
                        .copy_from_slice(&data[..take]);
                    self.stash_len += take;
                    data = &data[take..];
                    if self.stash_len == 16 {
                        self.apply_reloc()?;
                        self.stash_len = 0;
                        let done = done + 1;
                        self.state = if done == self.reloc_count {
                            State::Complete
                        } else {
                            State::Relocs { done }
                        };
                    }
                }
                State::Complete => return Err(LoadError::Truncated), // trailing junk
            }
        }
        Ok(())
    }

    fn parse_header(&mut self) -> Result<(), LoadError> {
        let h = &self.stash;
        if u32le(h, 0) != MAGIC {
            return Err(LoadError::BadMagic);
        }
        if u32le(h, 4) != own_arch() {
            return Err(LoadError::WrongArch);
        }
        if u32le(h, 8) > thyra_api::API_VERSION {
            return Err(LoadError::ApiVersion);
        }
        self.blob_len = u32le(h, 12);
        self.bss_len = u32le(h, 16);
        self.stack_len = u32le(h, 20);
        self.entry_off = u32le(h, 24);
        self.reloc_count = u32le(h, 28);
        self.flags = u32le(h, 32);
        reap();
        let mut block = APP_POOL.try_alloc().ok_or(LoadError::NoMemory)?;
        // aarch64's adrp/lo12 pairs demand a page-aligned base; the
        // other arches' absolute fixups work anywhere, so don't pay
        // the up-to-4-KiB alignment tax there.
        let align = if cfg!(target_arch = "aarch64") { 4096 } else { 16 };
        self.base_off = block.as_ptr().align_offset(align);
        let usable = APP_BLOCK - self.base_off;
        let total = self.blob_len as usize + self.bss_len as usize + self.stack_len as usize;
        if total + 64 > usable || self.stack_len < 1024 {
            return Err(LoadError::TooBig);
        }
        // A recycled block may still carry the MPU stack guard the
        // PREVIOUS app's thread armed inside it; zeroing would fault on
        // it (found on the XMC, whose 8 regions and pool address make
        // the collision reproducible). The block's owner clears it.
        sched::unprotect_range(block.as_ptr() as usize, APP_BLOCK);
        // Zero everything (bss, and stale pool contents must not leak
        // into a fresh app).
        block.fill(0);
        self.block = Some(block);
        self.state = match (self.blob_len, self.reloc_count) {
            (0, 0) => State::Complete,
            (0, _) => State::Relocs { done: 0 },
            _ => State::Blob { copied: 0 },
        };
        Ok(())
    }

    fn apply_reloc(&mut self) -> Result<(), LoadError> {
        let kind = u32le(&self.stash, 0);
        let off = u32le(&self.stash, 4) as usize;
        let value =
            u64::from_le_bytes(self.stash[8..16].try_into().map_err(|_| LoadError::BadReloc)?);
        let base_off = self.base_off;
        let block = self.block.as_mut().ok_or(LoadError::BadReloc)?;
        let base = block.as_ptr() as u64 + base_off as u64;
        let width = if kind == R_WORD64 { 8 } else { 4 };
        if off + width > self.blob_len as usize {
            return Err(LoadError::BadReloc);
        }
        let block = &mut block[base_off..];
        let target = value.wrapping_add(base);
        match kind {
            R_WORD32 => {
                block[off..off + 4].copy_from_slice(&(target as u32).to_le_bytes());
            }
            R_WORD64 => {
                block[off..off + 8].copy_from_slice(&target.to_le_bytes());
            }
            R_MOVW | R_MOVT => {
                let imm16 = if kind == R_MOVW { target as u16 } else { (target >> 16) as u16 };
                let hw1 = u16::from_le_bytes([block[off], block[off + 1]]);
                let hw2 = u16::from_le_bytes([block[off + 2], block[off + 3]]);
                // Thumb2 T3: imm16 = imm4:i:imm3:imm8.
                let hw1 = (hw1 & !0x040F)
                    | ((imm16 >> 12) & 0xF)
                    | (((imm16 >> 11) & 1) << 10);
                let hw2 = (hw2 & !0x70FF)
                    | (((imm16 as u32 >> 8) as u16 & 0x7) << 12)
                    | (imm16 & 0xFF);
                block[off..off + 2].copy_from_slice(&hw1.to_le_bytes());
                block[off + 2..off + 4].copy_from_slice(&hw2.to_le_bytes());
            }
            R_MOVW_A32 | R_MOVT_A32 => {
                let imm16 =
                    if kind == R_MOVW_A32 { target as u16 } else { (target >> 16) as u16 };
                let insn = u32le(&block[..], off);
                // A32: imm4 = insn[19:16], imm12 = insn[11:0].
                let insn = (insn & !0x000F_0FFF)
                    | (((imm16 as u32) >> 12) << 16)
                    | ((imm16 as u32) & 0xFFF);
                block[off..off + 4].copy_from_slice(&insn.to_le_bytes());
            }
            _ => return Err(LoadError::BadReloc),
        }
        Ok(())
    }

    /// Whether the app declared itself a background service (header
    /// flag bit 0, from the THYRA_DAEMON marker). Valid once the
    /// header has been fed.
    pub fn is_daemon(&self) -> bool {
        self.flags & 1 != 0
    }

    /// Validate completeness, make the code executable, spawn the app
    /// under `name` (truncated to 15 bytes; shown by ps and top).
    pub fn finish(mut self, name: &str, prio: u8) -> Result<sched::ThreadId, LoadError> {
        if !matches!(self.state, State::Complete) {
            return Err(LoadError::Truncated);
        }
        let block = self.block.take().ok_or(LoadError::Truncated)?;
        let base = block.as_ptr() as usize + self.base_off;
        crate::sync_code(base, self.blob_len as usize);

        let entry = base + self.entry_off as usize;
        // Stack at the block's top. Its BASE must be 256-aligned, not
        // merely 16: an MPU stack guard is a 256-byte region and the
        // architecture requires such a region to be 256-aligned, so an
        // unaligned base makes the guard cover the 256 bytes BELOW the
        // stack, i.e. this app's own bss. (Found on the XMC, whose pool
        // lands at an address where that bites; every M-class board was
        // exposed.) Rounding down grows the stack by under 256 bytes.
        let block_end = (block.as_ptr() as usize + APP_BLOCK) & !15;
        let stack_base = (block_end - ((self.stack_len as usize) & !15)) & !255;
        let stack_len = block_end - stack_base;
        if stack_base < base + self.blob_len as usize + self.bss_len as usize {
            return Err(LoadError::TooBig);
        }
        let mut running = RUNNING.lock();
        let slot_idx = running
            .iter()
            .position(|s| s.is_none())
            .ok_or(LoadError::NoMemory)?; // cannot happen: pool == slots
        // Stash the name in this slot's buffer; the slot is free, so
        // nothing reads it concurrently, and the resulting &'static str
        // stays valid until the slot is reused (after this app's TCB
        // is gone, at which point nothing shows the name anymore).
        let name_str: &'static str = unsafe {
            let buf = &mut (*NAMES.0.get())[slot_idx];
            // Truncate on a char boundary: a byte cut through a
            // multibyte sequence would make from_utf8_unchecked UB
            // the moment ps formats the name.
            let mut n = name.len().min(15);
            while !name.is_char_boundary(n) {
                n -= 1;
            }
            buf[..n].copy_from_slice(&name.as_bytes()[..n]);
            buf[n] = 0;
            core::str::from_utf8_unchecked(core::slice::from_raw_parts(buf.as_ptr(), n))
        };
        // SAFETY: the stack region is inside the block this app owns
        // exclusively; the block outlives the task (RUNNING holds it
        // until the task's TCB is reaped).
        let tid = unsafe {
            sched::spawn_raw(
                name_str,
                app_trampoline,
                entry,
                stack_base as *mut u8,
                stack_len,
                prio,
                0, // loaded apps run anywhere the scheduler likes
            )
        }
        .map_err(|_| LoadError::Spawn)?;
        running[slot_idx] = Some((tid.index(), block));
        Ok(tid)
    }
}

/// The task entry: its argument is the app's entry address; the app
/// gets the API table and nothing else.
extern "C" fn app_trampoline(entry: usize) {
    // SAFETY: `entry` is the relocated entry point of a validated app.
    let entry: thyra_api::AppEntry = unsafe { core::mem::transmute(entry) };
    entry(api::table());
}

/// Free the blocks of apps whose tasks have exited and been reaped.
pub fn reap() -> usize {
    let mut running = RUNNING.lock();
    let mut freed = 0;
    for slot in running.iter_mut() {
        if let Some((tid, block)) = slot {
            let base = block.as_ptr() as usize;
            if sched::app_thread_gone(sched::ThreadId::from_index(*tid), base, APP_BLOCK) {
                *slot = None; // Block drops, pool block returns
                freed += 1;
            }
        }
    }
    freed
}

/// How many app slots are currently occupied.
pub fn running_count() -> usize {
    RUNNING.lock().iter().flatten().count()
}
