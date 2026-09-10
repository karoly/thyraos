//! The application loader: turn a TAP2 app stream into a running task.
//!
//! A TAP2 image (produced by `cargo xtask` from a normal ELF) is built to
//! be loaded ANYWHERE: the app is linked at address 0, and the file
//! carries the fixups that make it correct at whatever address the
//! loader picks. Layout, all little-endian, streaming-friendly
//! (relocations LAST, so one forward pass suffices, which is exactly
//! what the filesystem's streaming reads provide):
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
//! Apps share one arena, not a set of fixed equal blocks: each app is
//! given exactly its own footprint (`[blob][bss][stack]`, the stack at
//! the top), so a large app fits as long as the arena has the room, and
//! one that does not is rejected with how much it needed and how much
//! was free. The arena's size is the kernel's whole memory budget for
//! apps; boards with RAM to spare enable the `big-apps` feature to grow
//! it. After patching, `sync_code` makes the bytes executable and the
//! app spawns as a task whose argument is its entry address; the entry
//! receives the kernel's API table and calls services only through it.

use core::cell::UnsafeCell;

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

/// The whole memory budget for loaded apps. A board with RAM to spare
/// enables `big-apps` to grow it (the pico and the other DDR boards);
/// the default matches what the fixed two-block pool used to reserve.
#[cfg(feature = "big-apps")]
pub const APP_ARENA: usize = 512 * 1024;
#[cfg(not(feature = "big-apps"))]
pub const APP_ARENA: usize = 32 * 1024;

/// Most apps that can be live at once (the arena also bounds this by
/// size).
const MAX_APPS: usize = 4;

/// The app arena. 4 KiB-aligned so an app's base can be page-aligned
/// (aarch64's adrp/lo12 pairs need it) with no wasted offset.
#[repr(align(4096))]
struct Arena(UnsafeCell<[u8; APP_ARENA]>);
// SAFETY: every access is a disjoint sub-slice, either owned by a
// loading `Loader` (its reserved span) or by a running app's task; the
// SPANS table under its lock keeps those spans from overlapping.
unsafe impl Sync for Arena {}
static ARENA: Arena = Arena(UnsafeCell::new([0; APP_ARENA]));

fn arena_base() -> usize {
    ARENA.0.get() as *const u8 as usize
}

/// SAFETY: `off..off+len` must be a span reserved for the caller (in
/// SPANS), so no other reference to it exists.
unsafe fn arena_slice(off: usize, len: usize) -> &'static mut [u8] {
    let all: &'static mut [u8; APP_ARENA] = &mut *ARENA.0.get();
    &mut all[off..off + len]
}

/// tid sentinel for a span reserved by a `Loader` that has not spawned
/// its task yet.
const LOADING: usize = usize::MAX;

/// The longest argument string a program can be given.
///
/// Short on purpose: a command line, not a document. What does not fit
/// is truncated rather than refused, because a program that is handed
/// eighty characters of a hundred should say so itself.
pub const ARGS_MAX: usize = 64;

#[derive(Clone, Copy)]
struct Span {
    off: usize,
    len: usize,
    /// The owning thread once spawned, or [`LOADING`] while a `Loader`
    /// still holds the span.
    tid: usize,
    /// What the caller passed after the program's name, and how much of
    /// it. Kept beside the span rather than in a global, because up to
    /// [`MAX_APPS`] programs run at once and each has its own.
    args: [u8; ARGS_MAX],
    args_len: usize,
    /// The exit status once the program has returned, `None` while it
    /// is still running. Read after a join, before the span is reaped.
    status: Option<i32>,
}

static SPANS: Mutex<[Option<Span>; MAX_APPS]> = Mutex::new([None; MAX_APPS]);

/// The task name shown for each app slot (ps, top): written only while
/// the matching slot is being set up, read via a 'static str after.
struct Names(UnsafeCell<[[u8; 16]; MAX_APPS]>);
// SAFETY: mutated only under the SPANS lock while the slot is the
// caller's.
unsafe impl Sync for Names {}
static NAMES: Names = Names(UnsafeCell::new([[0; 16]; MAX_APPS]));

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LoadError {
    BadMagic,
    WrongArch,
    /// Kernel API older than the app requires.
    ApiVersion,
    /// The app does not fit the arena: it needs `needed` bytes but only
    /// `available` contiguous bytes are free.
    TooBig { needed: u32, available: u32 },
    /// Every app slot is occupied (too many live apps).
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

/// Scan the arena for a free run of `needed` bytes whose start is
/// `align`-aligned. Returns the first-fit offset (or `None`) and the
/// largest free run found (for a helpful `TooBig`).
fn scan(spans: &[Option<Span>; MAX_APPS], needed: usize, align: usize) -> (Option<usize>, usize) {
    // Occupied ranges, sorted by offset (at most MAX_APPS of them).
    let mut occ: [(usize, usize); MAX_APPS] = [(0, 0); MAX_APPS];
    let mut n = 0;
    for s in spans.iter().flatten() {
        occ[n] = (s.off, s.off + s.len);
        n += 1;
    }
    occ[..n].sort_unstable_by_key(|r| r.0);

    let mut cursor = 0usize;
    let mut fit = None;
    let mut max_gap = 0usize;
    let mut consider = |from: usize, to: usize, fit: &mut Option<usize>, max_gap: &mut usize| {
        let start = (from + align - 1) & !(align - 1);
        if to > start {
            let free = to - start;
            if free > *max_gap {
                *max_gap = free;
            }
            if fit.is_none() && free >= needed {
                *fit = Some(start);
            }
        }
    };
    for &(start, end) in &occ[..n] {
        consider(cursor, start, &mut fit, &mut max_gap);
        cursor = end;
    }
    consider(cursor, APP_ARENA, &mut fit, &mut max_gap);
    (fit, max_gap)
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
    /// The reserved arena span (offset, length) and its SPANS slot,
    /// once the header sized the app.
    off: usize,
    len: usize,
    slot: Option<usize>,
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
            off: 0,
            len: 0,
            slot: None,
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
                    // SAFETY: this Loader owns its reserved span.
                    let block = unsafe { arena_slice(self.off, self.len) };
                    block[copied as usize..copied as usize + take].copy_from_slice(&data[..take]);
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
        if self.stack_len < 1024 {
            return Err(LoadError::TooBig { needed: 1024, available: 0 });
        }
        reap();
        // aarch64's adrp/lo12 pairs demand a page-aligned base; the
        // other arches' absolute fixups work anywhere.
        let align = if cfg!(target_arch = "aarch64") { 4096 } else { 16 };
        // Footprint: blob, bss, stack, plus up to 256 bytes so the
        // stack base can be 256-aligned inside the span (the MPU guard).
        let needed = self.blob_len as usize + self.bss_len as usize + self.stack_len as usize + 256;

        let mut spans = SPANS.lock();
        let slot = spans.iter().position(|s| s.is_none()).ok_or(LoadError::NoMemory)?;
        let (fit, max_gap) = scan(&spans, needed, align);
        let off = match fit {
            Some(off) => off,
            None => {
                return Err(LoadError::TooBig {
                    needed: needed as u32,
                    available: max_gap as u32,
                })
            }
        };
        spans[slot] = Some(Span {
            off,
            len: needed,
            tid: LOADING,
            args: [0; ARGS_MAX],
            args_len: 0,
            status: None,
        });
        drop(spans);
        self.off = off;
        self.len = needed;
        self.slot = Some(slot);

        // A recycled span may still carry the MPU stack guard the
        // previous app's thread armed inside it; zeroing would fault on
        // it, so disarm first, then zero (bss, and stale bytes must not
        // leak into a fresh app).
        let base = arena_base() + off;
        sched::unprotect_range(base, needed);
        // SAFETY: this Loader owns the span.
        unsafe { arena_slice(off, needed) }.fill(0);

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
        let base = (arena_base() + self.off) as u64;
        // SAFETY: this Loader owns its reserved span.
        let block = unsafe { arena_slice(self.off, self.len) };
        let width = if kind == R_WORD64 { 8 } else { 4 };
        if off + width > self.blob_len as usize {
            return Err(LoadError::BadReloc);
        }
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
                let hw1 = (hw1 & !0x040F) | ((imm16 >> 12) & 0xF) | (((imm16 >> 11) & 1) << 10);
                let hw2 = (hw2 & !0x70FF)
                    | (((imm16 as u32 >> 8) as u16 & 0x7) << 12)
                    | (imm16 & 0xFF);
                block[off..off + 2].copy_from_slice(&hw1.to_le_bytes());
                block[off + 2..off + 4].copy_from_slice(&hw2.to_le_bytes());
            }
            R_MOVW_A32 | R_MOVT_A32 => {
                let imm16 = if kind == R_MOVW_A32 { target as u16 } else { (target >> 16) as u16 };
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
    /// flag bit 0). Valid once the header has been fed.
    pub fn is_daemon(&self) -> bool {
        self.flags & 1 != 0
    }

    /// Validate completeness, make the code executable, spawn the app
    /// under `name` (truncated to 15 bytes; shown by ps and top).
    pub fn finish(self, name: &str, prio: u8) -> Result<sched::ThreadId, LoadError> {
        self.finish_with_args(name, prio, "")
    }

    /// As [`finish`](Self::finish), giving the program the rest of the
    /// command line. It reads this back through the ABI's `args`.
    pub fn finish_with_args(mut self, name: &str, prio: u8, args: &str) -> Result<sched::ThreadId, LoadError> {
        if !matches!(self.state, State::Complete) {
            return Err(LoadError::Truncated);
        }
        let slot = self.slot.ok_or(LoadError::Truncated)?;
        let base = arena_base() + self.off;
        crate::sync_code(base, self.blob_len as usize);

        let entry = base + self.entry_off as usize;
        // Stack at the span's top. Its BASE must be 256-aligned (an MPU
        // stack guard is a 256-byte region the architecture requires to
        // be 256-aligned), so round down; the 256 bytes of slack in the
        // footprint cover it.
        let span_end = base + self.len;
        let stack_base = (span_end - ((self.stack_len as usize) & !15)) & !255;
        let stack_len = span_end - stack_base;
        if stack_base < base + self.blob_len as usize + self.bss_len as usize {
            return Err(LoadError::TooBig {
                needed: (self.blob_len + self.bss_len + self.stack_len + 256),
                available: self.len as u32,
            });
        }
        // Stash the name in this slot's buffer; the slot is ours, so
        // nothing reads it concurrently, and the &'static str stays
        // valid until the slot is reused (after this app's TCB is gone).
        let name_str: &'static str = unsafe {
            let buf = &mut (*NAMES.0.get())[slot];
            let mut n = name.len().min(15);
            while !name.is_char_boundary(n) {
                n -= 1;
            }
            buf[..n].copy_from_slice(&name.as_bytes()[..n]);
            buf[n] = 0;
            core::str::from_utf8_unchecked(core::slice::from_raw_parts(buf.as_ptr(), n))
        };
        // The arguments go into the span BEFORE the task can run, or a
        // program that asks for them immediately beats the write. The
        // span itself was reserved by `begin`; only its contents are
        // filled here.
        //
        // This is the same race the exit status had, from the other
        // end: `hello` never saw it because it does a self-test first,
        // and `echo` saw it every time because reading its arguments is
        // the first thing it does.
        {
            let mut spans = SPANS.lock();
            if let Some(span) = spans[slot].as_mut() {
                span.args_len = args.len().min(ARGS_MAX);
                span.args[..span.args_len].copy_from_slice(&args.as_bytes()[..span.args_len]);
                span.status = None;
            }
        }
        // SAFETY: the stack region is inside the span this app owns
        // exclusively; the span is held in SPANS until the task is
        // reaped.
        let tid = unsafe {
            sched::spawn_raw(name_str, app_trampoline, entry, stack_base as *mut u8, stack_len, prio, 0)
        }
        .map_err(|_| LoadError::Spawn)?;
        // Now the thread id, which only the joining side reads and
        // which nothing can need before `finish` has returned it.
        SPANS.lock()[slot].as_mut().expect("reserved by begin").tid = tid.index();
        // The span belongs to the running task; clear `slot` so Drop
        // does not free it.
        self.slot = None;
        Ok(tid)
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        // A span reserved but never spawned (an aborted or failed load)
        // is returned to the arena.
        if let Some(slot) = self.slot {
            SPANS.lock()[slot] = None;
        }
    }
}

impl Default for Loader {
    fn default() -> Loader {
        Loader::new()
    }
}

/// The task entry: its argument is the app's entry address; the app
/// gets the API table and nothing else.
extern "C" fn app_trampoline(entry: usize) {
    // SAFETY: `entry` is the relocated entry point of a validated app.
    let entry: thyra_api::AppEntry = unsafe { core::mem::transmute(entry) };
    let status = entry(api::table());
    // Recorded against the span, which outlives the thread until it is
    // reaped, so a caller that joined can still ask how it went. Found
    // by this stack's address rather than by thread id: see
    // `span_containing`.
    let addr = core::ptr::addr_of!(status) as usize;
    let mut spans = SPANS.lock();
    if let Some(span) = span_containing(&mut spans, addr) {
        span.status = Some(status);
    }
}

/// The span whose memory contains `addr`.
///
/// Callers running *as* a program find their span this way rather than
/// by thread id, and the difference is not cosmetic: a program can run
/// to completion before `finish` has written its id into the span. A
/// 52-byte app that only returns a status did exactly that, and its
/// status went nowhere. A stack address is inside the span from the
/// moment the span is reserved, which is before anything can run.
fn span_containing(spans: &mut [Option<Span>; MAX_APPS], addr: usize) -> Option<&mut Span> {
    let base = arena_base();
    spans.iter_mut().flatten().find(|s| {
        let start = base + s.off;
        addr >= start && addr < start + s.len
    })
}

/// The exit status of the program that ran as `tid`, once it has
/// returned. `None` while it runs, and after its span is reaped.
///
/// By thread id, because the asker is not the program: the shell has
/// joined it and is standing on its own stack.
pub fn status_of(tid: sched::ThreadId) -> Option<i32> {
    SPANS.lock().iter().flatten().find(|s| s.tid == tid.index())?.status
}

/// The calling program's argument string, copied into `out`; how many
/// bytes were written. Zero for a caller that is not a loaded program.
pub fn args_of(out: &mut [u8]) -> usize {
    // A local, so its address is on the caller's stack: inside the
    // program's own span when a program is asking.
    let probe = 0u8;
    let addr = core::ptr::addr_of!(probe) as usize;
    let mut spans = SPANS.lock();
    let Some(span) = span_containing(&mut spans, addr) else {
        return 0;
    };
    let n = span.args_len.min(out.len());
    out[..n].copy_from_slice(&span.args[..n]);
    n
}

/// Free the arena spans of apps whose tasks have exited and been reaped.
pub fn reap() -> usize {
    let mut spans = SPANS.lock();
    let mut freed = 0;
    for slot in spans.iter_mut() {
        if let Some(span) = slot {
            if span.tid != LOADING
                && sched::app_thread_gone(
                    sched::ThreadId::from_index(span.tid),
                    arena_base() + span.off,
                    span.len,
                )
            {
                *slot = None;
                freed += 1;
            }
        }
    }
    freed
}

/// How many app slots are currently occupied.
pub fn running_count() -> usize {
    SPANS.lock().iter().flatten().count()
}
