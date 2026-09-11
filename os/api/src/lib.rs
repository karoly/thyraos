//! The ThyraOS application ABI: the versioned function table apps call
//! the kernel through, plus safe Rust wrappers over it.
//!
//! This crate depends on NOTHING, least of all the kernel: it is the
//! header file of the OS. An application links this crate only,
//! receives a `*const ThyraApi` at its entry point, and every service
//! it uses goes through that table. That is what will let apps be
//! built, shipped and loaded separately from the kernel image.
//!
//! ABI rules, forever:
//! - every function is `extern "C"`, every type `#[repr(C)]`;
//! - table entries are only ever APPENDED (their index is their
//!   identity, and doubles as the future SVC number when apps move to
//!   unprivileged mode);
//! - `size` and `version` come first, so an app can refuse a kernel
//!   that is too old, and an old app works on any newer kernel;
//! - kernel objects cross the boundary as integer handles, never as
//!   Rust types.

#![no_std]

pub const API_VERSION: u32 = 8;

/// Everything an application may call; versioned, append-only.
#[repr(C)]
pub struct ThyraApi {
    /// `size_of::<ThyraApi>()` as built by the kernel: an app probes
    /// whether an entry exists by offset, old apps ignore the tail.
    pub size: u32,
    pub version: u32,

    // -- 0: console ----------------------------------------------------------
    pub print: extern "C" fn(ptr: *const u8, len: usize),

    // -- 1..3: time and scheduling -------------------------------------------
    pub ticks: extern "C" fn() -> u32,
    pub sleep_ms: extern "C" fn(ms: u32),
    pub yield_now: extern "C" fn(),

    // -- 4..6: counting semaphores (handle-based) ----------------------------
    /// Returns a handle, or a negative error when the fixed handle pool
    /// is exhausted.
    pub sem_create: extern "C" fn(initial: u32) -> i32,
    pub sem_acquire: extern "C" fn(handle: i32) -> i32,
    pub sem_release: extern "C" fn(handle: i32) -> i32,

    // -- 7..9: event flags ---------------------------------------------------
    pub evt_create: extern "C" fn(initial: u32) -> i32,
    pub evt_set: extern "C" fn(handle: i32, bits: u32) -> i32,
    /// Waits up to `timeout_ticks` for `mask` (any bit, or all when
    /// `all != 0`), consuming matched bits when `clear != 0`. Writes
    /// the matched bits to `out`; returns 0, or negative on timeout or
    /// bad handle.
    pub evt_wait: extern "C" fn(
        handle: i32,
        mask: u32,
        all: u32,
        clear: u32,
        timeout_ticks: u32,
        out: *mut u32,
    ) -> i32,

    // -- 10..11: handle recycling -------------------------------------------
    /// Destroy while no thread waits on the handle: that is the
    /// caller's contract, as with any RTOS delete call.
    pub sem_destroy: extern "C" fn(handle: i32) -> i32,
    pub evt_destroy: extern "C" fn(handle: i32) -> i32,

    // -- 12: board devices (v2) ----------------------------------------------
    /// Drive board LED `index` (silkscreen order); negative when the
    /// board has none or the index is unknown.
    pub led_set: extern "C" fn(index: u32, on: u32) -> i32,

    // -- 13..15: introspection and input (v3) --------------------------------
    /// Fill `out`; always succeeds (returns 0).
    pub sys_info: extern "C" fn(out: *mut AbiSysInfo) -> i32,
    /// Fill `out` for thread slot `index`: 0 = live data, 1 = slot
    /// empty, negative = index out of range.
    pub thread_info: extern "C" fn(index: u32, out: *mut AbiThreadInfo) -> i32,
    /// One console key, non-blocking: the byte, or negative when none
    /// is pending.
    pub key_read: extern "C" fn() -> i32,

    // -- 16..17: core topology and peer introspection (v4) -------------------
    /// Fill `out` for core slot `index` in the board's core table:
    /// 0 = ok, negative = no such core. `is_self` marks the core the
    /// calling kernel runs on.
    pub core_info: extern "C" fn(index: u32, out: *mut AbiCoreInfo) -> i32,
    /// Like `thread_info`, but for the thread table of another core
    /// (by core `id` from [`AbiCoreInfo`]): 0 = live data, 1 = slot
    /// empty, -1 = slot out of range, -2 = that core is not answering
    /// (stopped, or no transport to it).
    pub peer_thread_info: extern "C" fn(core: u32, index: u32, out: *mut AbiThreadInfo) -> i32,

    // -- 18..19: system services (v5) ----------------------------------------
    /// Reset the SoC; never returns.
    pub reboot: extern "C" fn() -> !,
    /// Fill `out` for registered device slot `index` (registration
    /// order): 0 = ok, negative = no such slot.
    pub device_info: extern "C" fn(index: u32, out: *mut AbiDeviceInfo) -> i32,

    // -- 20..30: filesystem (v6) ---------------------------------------------
    // Paths are absolute `/mnt/<vol>/...` byte strings (ptr + len). Every
    // call returns errno-style: non-negative is the result (a handle, a
    // byte count, or 0), negative is `-(AbiError as i32)`.
    /// Open `path` with `flags` (O_* below); returns a handle.
    pub fs_open: extern "C" fn(path: *const u8, path_len: usize, flags: u32) -> i32,
    /// Read up to `len` bytes into `buf`, advancing the cursor; returns
    /// the count (0 at end of file).
    pub fs_read: extern "C" fn(handle: i32, buf: *mut u8, len: usize) -> i32,
    /// Append `len` bytes from `buf` to the open file; returns the count.
    pub fs_write: extern "C" fn(handle: i32, buf: *const u8, len: usize) -> i32,
    /// Commit (a write) and release the handle.
    pub fs_close: extern "C" fn(handle: i32) -> i32,
    /// Open a directory for reading; returns a handle.
    pub fs_opendir: extern "C" fn(path: *const u8, path_len: usize) -> i32,
    /// Next entry into `out`: 0 = ok, 1 = end of directory, negative = error.
    pub fs_readdir: extern "C" fn(handle: i32, out: *mut AbiDirEntry) -> i32,
    /// Stat `path` into `out`: 0 = ok, negative = error.
    pub fs_stat: extern "C" fn(path: *const u8, path_len: usize, out: *mut AbiStat) -> i32,
    pub fs_mkdir: extern "C" fn(path: *const u8, path_len: usize) -> i32,
    pub fs_rmdir: extern "C" fn(path: *const u8, path_len: usize) -> i32,
    pub fs_remove: extern "C" fn(path: *const u8, path_len: usize) -> i32,
    pub fs_rename: extern "C" fn(
        from: *const u8,
        from_len: usize,
        to: *const u8,
        to_len: usize,
    ) -> i32,
    /// This program's argument string, copied into `out`: the length
    /// written, or a negative [`AbiError`]. A pull rather than a second
    /// entry-point parameter, so the TAP2 header keeps its shape and an
    /// app that wants no arguments need not mention them.
    pub args: extern "C" fn(out: *mut u8, cap: usize) -> i32,

    // -- 31..32: thread placement and lifetime (v8) --------------------------
    /// The core thread slot `index` is running on right now: the core
    /// id, or negative when the slot is empty, is out of range, or the
    /// thread is not running anywhere at this instant.
    ///
    /// Not a field on [`AbiThreadInfo`], because that struct is written
    /// into a buffer the app owns and sized: growing it would overrun
    /// an app built against an older header, and "an old app works on
    /// any newer kernel" is a rule this table keeps.
    pub thread_core: extern "C" fn(index: u32) -> i32,
    /// Terminate thread slot `index` on core `core` (ids as `ps` shows
    /// them; the core from [`AbiCoreInfo`]). 0 on success, negative
    /// otherwise. The kernel refuses the idle thread and the calling
    /// thread, so a program cannot take the system down with it, and a
    /// peer is reached only where a transport to it is registered.
    pub thread_kill: extern "C" fn(core: u32, index: u32) -> i32,
}

/// Open flags for [`ThyraApi::fs_open`], combined with OR.
pub const O_READ: u32 = 1 << 0;
pub const O_WRITE: u32 = 1 << 1;
pub const O_CREATE: u32 = 1 << 2;
pub const O_TRUNC: u32 = 1 << 3;

/// A file's stat, as [`ThyraApi::fs_stat`] reports it.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct AbiStat {
    pub size: u32,
    pub is_dir: u32,
}

/// One directory entry, as [`ThyraApi::fs_readdir`] reports it.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiDirEntry {
    pub name: [u8; 64],
    pub name_len: u32,
    pub is_dir: u32,
    pub size: u32,
}

impl Default for AbiDirEntry {
    fn default() -> Self {
        AbiDirEntry { name: [0; 64], name_len: 0, is_dir: 0, size: 0 }
    }
}

impl AbiDirEntry {
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len as usize]).unwrap_or("?")
    }
}

/// One registered device, as [`ThyraApi::device_info`] reports it.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiDeviceInfo {
    pub name: [u8; 16],
    pub name_len: u32,
    pub class: [u8; 12],
    pub class_len: u32,
    pub info: [u8; 64],
    pub info_len: u32,
    /// bit 0 set: presents as a block device. bit 1: as a flash device.
    pub flags: u32,
}

impl Default for AbiDeviceInfo {
    fn default() -> Self {
        AbiDeviceInfo {
            name: [0; 16],
            name_len: 0,
            class: [0; 12],
            class_len: 0,
            info: [0; 64],
            info_len: 0,
            flags: 0,
        }
    }
}

impl AbiDeviceInfo {
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len as usize]).unwrap_or("?")
    }
    pub fn class(&self) -> &str {
        core::str::from_utf8(&self.class[..self.class_len as usize]).unwrap_or("?")
    }
    pub fn info(&self) -> &str {
        core::str::from_utf8(&self.info[..self.info_len as usize]).unwrap_or("?")
    }
    pub fn is_block(&self) -> bool {
        self.flags & 1 != 0
    }
    pub fn is_flash(&self) -> bool {
        self.flags & 2 != 0
    }
}

/// One core of the SoC, as declared by the board and annotated by the
/// kernel. `cluster` is `u32::MAX` for cores outside the cluster
/// topology.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiCoreInfo {
    pub name: [u8; 12],
    pub name_len: u32,
    pub arch: [u8; 12],
    pub arch_len: u32,
    /// Core id: the value `peer_thread_info` takes.
    pub id: u32,
    pub cluster: u32,
    /// Nominal MHz (0 on emulated targets).
    pub mhz: u32,
    pub is_self: u32,
}

impl Default for AbiCoreInfo {
    fn default() -> Self {
        AbiCoreInfo {
            name: [0; 12],
            name_len: 0,
            arch: [0; 12],
            arch_len: 0,
            id: 0,
            cluster: u32::MAX,
            mhz: 0,
            is_self: 0,
        }
    }
}

impl AbiCoreInfo {
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len.min(12) as usize]).unwrap_or("?")
    }

    pub fn arch(&self) -> &str {
        core::str::from_utf8(&self.arch[..self.arch_len.min(12) as usize]).unwrap_or("?")
    }
}

/// A [`core::fmt::Write`] sink for a program's console output, from
/// [`Api::out`].
pub struct Out(Api);

impl core::fmt::Write for Out {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.0.print(s);
        Ok(())
    }
}

/// System facts for `top`-style apps.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct AbiSysInfo {
    pub ticks: u32,
    pub tick_hz: u32,
    pub max_threads: u32,
}

/// A thread's scheduler state. The discriminant is the stable ABI code
/// stored in [`AbiThreadInfo::state`] and carried on the cross-core ps
/// wire, so the numbering is frozen; `label` is the one spelling used by
/// every `ps`. This is the single source of truth that the kernel maps
/// its internal state to, instead of each reader re-deriving codes from
/// matched strings.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum ThreadState {
    Ready = 0,
    Running = 1,
    Sleeping = 2,
    Blocked = 3,
    Exited = 4,
    Unknown = 5,
}

impl ThreadState {
    /// The stable ABI/wire code (the enum discriminant).
    pub fn code(self) -> u32 {
        self as u32
    }

    /// Rebuild from an ABI/wire code; out-of-range becomes `Unknown`.
    pub fn from_code(code: u32) -> Self {
        match code {
            0 => Self::Ready,
            1 => Self::Running,
            2 => Self::Sleeping,
            3 => Self::Blocked,
            4 => Self::Exited,
            _ => Self::Unknown,
        }
    }

    /// The one display spelling shared by every `ps`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Running => "running",
            Self::Sleeping => "sleeping",
            Self::Blocked => "blocked",
            Self::Exited => "exited",
            Self::Unknown => "?",
        }
    }
}

impl core::fmt::Display for ThreadState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // `f.pad` so `{:<9}`-style width/alignment still applies.
        f.pad(self.label())
    }
}

/// One thread's snapshot. `state` is a [`ThreadState`] code.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiThreadInfo {
    pub name: [u8; 24],
    pub name_len: u32,
    pub state: u32,
    pub prio: u32,
    pub base_prio: u32,
    pub stack_used: u32,
    pub stack_len: u32,
    /// Cumulative observed run ticks; diff across refreshes for CPU %.
    pub run_ticks: u32,
}

impl Default for AbiThreadInfo {
    fn default() -> Self {
        AbiThreadInfo {
            name: [0; 24],
            name_len: 0,
            state: 5,
            prio: 0,
            base_prio: 0,
            stack_used: 0,
            stack_len: 0,
            run_ticks: 0,
        }
    }
}

impl AbiThreadInfo {
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len.min(24) as usize]).unwrap_or("?")
    }
}

/// The application entry point signature the loader calls.
///
/// The return value is the exit status, in the Unix sense: zero for
/// success, anything else a failure the caller may act on. A program
/// that cannot say whether it worked is a program a script cannot use.
pub type AppEntry = extern "C" fn(api: *const ThyraApi) -> i32;

/// Safe wrappers, so application code reads like kernel-side code.
#[derive(Clone, Copy)]
pub struct Api {
    raw: &'static ThyraApi,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(i32)]
pub enum AbiError {
    /// A bad argument (null pointer, non-UTF-8 or over-long path).
    Inval = 1,
    /// A handle pool ran dry, or a handle was invalid.
    Handle = 2,
    Timeout = 3,
    /// Not supported (no filesystem in this image, an out-of-scope format).
    Unsupported = 4,
    /// A device or bus error underneath the filesystem.
    Io = 5,
    NotFound = 6,
    NotADirectory = 7,
    IsADirectory = 8,
    /// A corrupt on-disk structure.
    Corrupt = 9,
    /// No space, or no room left in a fixed directory.
    Full = 10,
    /// A directory being removed still holds entries.
    NotEmpty = 11,
    /// No filesystem where one was expected (unformatted, or no hook).
    NoFilesystem = 12,
    /// The kernel's table is older than this application requires.
    Version = 13,
    /// The kernel refused on principle rather than failing: killing the
    /// idle thread or the caller's own, for instance. Trying again or
    /// with a different argument is the only thing that helps (v8).
    Perm = 14,
}

impl AbiError {
    /// The frozen wire value; a call returns `-(code)` on error.
    pub fn code(self) -> i32 {
        self as i32
    }

    /// Decode a positive wire value to a variant (unknown -> `Inval`).
    pub fn from_code(code: i32) -> AbiError {
        match code {
            2 => AbiError::Handle,
            3 => AbiError::Timeout,
            4 => AbiError::Unsupported,
            5 => AbiError::Io,
            6 => AbiError::NotFound,
            7 => AbiError::NotADirectory,
            8 => AbiError::IsADirectory,
            9 => AbiError::Corrupt,
            10 => AbiError::Full,
            11 => AbiError::NotEmpty,
            12 => AbiError::NoFilesystem,
            13 => AbiError::Version,
            14 => AbiError::Perm,
            _ => AbiError::Inval,
        }
    }
}

impl Api {
    /// Adopt the table the kernel handed to the entry point.
    ///
    /// # Safety
    /// `raw` must be the pointer received at [`AppEntry`], unmodified.
    pub unsafe fn from_raw(raw: *const ThyraApi) -> Result<Api, AbiError> {
        let table = &*raw;
        if table.version < API_VERSION {
            return Err(AbiError::Version);
        }
        Ok(Api { raw: table })
    }

    pub fn version(&self) -> u32 {
        self.raw.version
    }

    pub fn print(&self, s: &str) {
        (self.raw.print)(s.as_ptr(), s.len());
    }

    /// A sink for `write!`, so a program can format a line instead of
    /// assembling one out of `print` calls and a hand-rolled digit
    /// loop. Every app that printed a number was writing that loop
    /// again, which is how two spellings of the same output start to
    /// drift.
    ///
    /// It buffers nothing: each piece of the format goes straight to
    /// the kernel, exactly as the calls it replaces did.
    ///
    /// It is not free, and the price depends on what is formatted.
    /// Measured on thumbv8m: `uptime`, which formats three numbers,
    /// pays 533 bytes of code for it. `led`, which formats two lines
    /// with strings in them, was measured at 1,819 bytes and so still
    /// calls [`Api::print`] directly. Use this when it makes a program
    /// clearer; reach for `print` when the bytes matter more.
    pub fn out(&self) -> Out {
        Out(*self)
    }

    pub fn ticks(&self) -> u32 {
        (self.raw.ticks)()
    }

    pub fn sleep_ms(&self, ms: u32) {
        (self.raw.sleep_ms)(ms);
    }

    pub fn yield_now(&self) {
        (self.raw.yield_now)();
    }

    pub fn sem_create(&self, initial: u32) -> Result<Sem, AbiError> {
        match (self.raw.sem_create)(initial) {
            h if h >= 0 => Ok(Sem { api: *self, h }),
            n => Err(AbiError::from_code(-n)),
        }
    }

    /// Drive a board LED (silkscreen order). `Err(Handle)` when the
    /// board has none.
    pub fn led_set(&self, index: u32, on: bool) -> Result<(), AbiError> {
        match (self.raw.led_set)(index, on as u32) {
            0 => Ok(()),
            n => Err(AbiError::from_code(-n)),
        }
    }

    pub fn sys_info(&self) -> AbiSysInfo {
        let mut out = AbiSysInfo::default();
        (self.raw.sys_info)(&mut out);
        out
    }

    /// Snapshot of thread slot `index`; `None` when empty or out of
    /// range.
    pub fn thread_info(&self, index: u32) -> Option<AbiThreadInfo> {
        let mut out = AbiThreadInfo::default();
        match (self.raw.thread_info)(index, &mut out) {
            0 => Some(out),
            _ => None,
        }
    }

    /// Which core thread slot `index` is running on, or `None` when it
    /// is not running anywhere at this instant. On a single-core image
    /// every live thread belongs to core 0 whether it is running or
    /// not; on several, only a running thread is anywhere in
    /// particular, which is why this can answer `None` for a thread
    /// that plainly exists.
    pub fn thread_core(&self, index: u32) -> Option<u32> {
        match (self.raw.thread_core)(index) {
            c if c >= 0 => Some(c as u32),
            _ => None,
        }
    }

    /// Terminate thread `index` on `core`. The kernel refuses the idle
    /// thread and the caller's own, and answers `Err` for a peer it has
    /// no transport to.
    pub fn kill(&self, core: u32, index: u32) -> Result<(), AbiError> {
        match (self.raw.thread_kill)(core, index) {
            0 => Ok(()),
            n => Err(AbiError::from_code(-n)),
        }
    }

    /// Core slot `index` of the board's core table.
    pub fn core_info(&self, index: u32) -> Option<AbiCoreInfo> {
        let mut out = AbiCoreInfo::default();
        match (self.raw.core_info)(index, &mut out) {
            0 => Some(out),
            _ => None,
        }
    }

    /// Thread slot `index` on core `core` (an [`AbiCoreInfo::id`]):
    /// `Ok(Some)` live, `Ok(None)` empty slot, `Err(())` when the core
    /// is out of reach (stopped, or no transport).
    pub fn peer_thread_info(&self, core: u32, index: u32) -> Result<Option<AbiThreadInfo>, ()> {
        let mut out = AbiThreadInfo::default();
        match (self.raw.peer_thread_info)(core, index, &mut out) {
            0 => Ok(Some(out)),
            1 => Ok(None),
            -1 => Ok(None),
            _ => Err(()),
        }
    }

    /// A pending console key, if any (non-blocking).
    pub fn key(&self) -> Option<u8> {
        match (self.raw.key_read)() {
            k if (0..=255).contains(&k) => Some(k as u8),
            _ => None,
        }
    }

    /// The rest of the command line, everything after this program's
    /// own name, trimmed. Empty when it was invoked with none.
    ///
    /// The caller lends the buffer, so an app decides for itself what
    /// it is willing to receive; a longer argument string is truncated
    /// rather than refused.
    pub fn args<'a>(&self, out: &'a mut [u8]) -> &'a str {
        let n = (self.raw.args)(out.as_mut_ptr(), out.len());
        match usize::try_from(n) {
            Ok(n) => core::str::from_utf8(&out[..n.min(out.len())]).unwrap_or(""),
            Err(_) => "",
        }
    }

    /// Reset the SoC; never returns.
    pub fn reboot(&self) -> ! {
        (self.raw.reboot)()
    }

    /// The registered device at `index` (registration order), or `None`
    /// past the end.
    pub fn device_info(&self, index: u32) -> Option<AbiDeviceInfo> {
        let mut out = AbiDeviceInfo::default();
        match (self.raw.device_info)(index, &mut out) {
            0 => Some(out),
            _ => None,
        }
    }

    pub fn evt_create(&self, initial: u32) -> Result<Evt, AbiError> {
        match (self.raw.evt_create)(initial) {
            h if h >= 0 => Ok(Evt { api: *self, h }),
            n => Err(AbiError::from_code(-n)),
        }
    }
}

/// A semaphore handle with safe operations.
#[derive(Clone, Copy)]
pub struct Sem {
    api: Api,
    h: i32,
}

impl Sem {
    /// Release the handle back to the kernel's pool. No thread may be
    /// blocked on it.
    pub fn destroy(self) -> Result<(), AbiError> {
        match (self.api.raw.sem_destroy)(self.h) {
            0 => Ok(()),
            n => Err(AbiError::from_code(-n)),
        }
    }

    pub fn acquire(&self) -> Result<(), AbiError> {
        match (self.api.raw.sem_acquire)(self.h) {
            0 => Ok(()),
            n => Err(AbiError::from_code(-n)),
        }
    }

    pub fn release(&self) -> Result<(), AbiError> {
        match (self.api.raw.sem_release)(self.h) {
            0 => Ok(()),
            n => Err(AbiError::from_code(-n)),
        }
    }
}

/// An event-flags handle with safe operations.
#[derive(Clone, Copy)]
pub struct Evt {
    api: Api,
    h: i32,
}

impl Evt {
    /// Release the handle back to the kernel's pool. No thread may be
    /// blocked on it.
    pub fn destroy(self) -> Result<(), AbiError> {
        match (self.api.raw.evt_destroy)(self.h) {
            0 => Ok(()),
            n => Err(AbiError::from_code(-n)),
        }
    }

    pub fn set(&self, bits: u32) -> Result<(), AbiError> {
        match (self.api.raw.evt_set)(self.h, bits) {
            0 => Ok(()),
            n => Err(AbiError::from_code(-n)),
        }
    }

    /// Wait for `mask` (any/all), optionally consuming; `Err(Timeout)`
    /// after `timeout_ticks`.
    pub fn wait(
        &self,
        mask: u32,
        all: bool,
        clear: bool,
        timeout_ticks: u32,
    ) -> Result<u32, AbiError> {
        let mut out = 0u32;
        match (self.api.raw.evt_wait)(self.h, mask, all as u32, clear as u32, timeout_ticks, &mut out) {
            0 => Ok(out),
            n => Err(AbiError::from_code(-n)),
        }
    }
}


// ---- filesystem (v6) -------------------------------------------------------

/// An open file behind the ABI. Sequential: reads advance a cursor,
/// writes append; there is no seek. Dropping without `close` leaves a
/// write uncommitted, so call `close`.
pub struct File {
    api: Api,
    h: i32,
}

/// An open directory behind the ABI.
pub struct Dir {
    api: Api,
    h: i32,
}

impl Api {
    /// Open `path` (an absolute `/mnt/<vol>/...` path) with `flags`
    /// (`O_READ`, `O_WRITE`, `O_CREATE`, `O_TRUNC`). Writing implies
    /// create-or-replace; there is no append.
    pub fn open(&self, path: &str, flags: u32) -> Result<File, AbiError> {
        match (self.raw.fs_open)(path.as_ptr(), path.len(), flags) {
            h if h >= 0 => Ok(File { api: *self, h }),
            n => Err(AbiError::from_code(-n)),
        }
    }

    /// Open a directory for `readdir`.
    pub fn opendir(&self, path: &str) -> Result<Dir, AbiError> {
        match (self.raw.fs_opendir)(path.as_ptr(), path.len()) {
            h if h >= 0 => Ok(Dir { api: *self, h }),
            n => Err(AbiError::from_code(-n)),
        }
    }

    /// Stat one path.
    pub fn stat(&self, path: &str) -> Result<AbiStat, AbiError> {
        let mut out = AbiStat::default();
        match (self.raw.fs_stat)(path.as_ptr(), path.len(), &mut out) {
            0 => Ok(out),
            n => Err(AbiError::from_code(-n)),
        }
    }

    pub fn mkdir(&self, path: &str) -> Result<(), AbiError> {
        chk((self.raw.fs_mkdir)(path.as_ptr(), path.len()))
    }

    pub fn rmdir(&self, path: &str) -> Result<(), AbiError> {
        chk((self.raw.fs_rmdir)(path.as_ptr(), path.len()))
    }

    pub fn remove(&self, path: &str) -> Result<(), AbiError> {
        chk((self.raw.fs_remove)(path.as_ptr(), path.len()))
    }

    pub fn rename(&self, from: &str, to: &str) -> Result<(), AbiError> {
        chk((self.raw.fs_rename)(from.as_ptr(), from.len(), to.as_ptr(), to.len()))
    }
}

impl File {
    /// Read into `buf`, advancing the cursor; returns the count, 0 at
    /// end of file.
    pub fn read(&self, buf: &mut [u8]) -> Result<usize, AbiError> {
        match (self.api.raw.fs_read)(self.h, buf.as_mut_ptr(), buf.len()) {
            n if n >= 0 => Ok(n as usize),
            n => Err(AbiError::from_code(-n)),
        }
    }

    /// Append `buf` to the file; returns the count written.
    pub fn write(&self, buf: &[u8]) -> Result<usize, AbiError> {
        match (self.api.raw.fs_write)(self.h, buf.as_ptr(), buf.len()) {
            n if n >= 0 => Ok(n as usize),
            n => Err(AbiError::from_code(-n)),
        }
    }

    /// Commit (a write) and release the handle.
    pub fn close(self) -> Result<(), AbiError> {
        chk((self.api.raw.fs_close)(self.h))
    }
}

impl Dir {
    /// The next entry, or `None` at the end of the directory.
    pub fn next(&self) -> Result<Option<AbiDirEntry>, AbiError> {
        let mut out = AbiDirEntry::default();
        match (self.api.raw.fs_readdir)(self.h, &mut out) {
            0 => Ok(Some(out)),
            1 => Ok(None),
            n => Err(AbiError::from_code(-n)),
        }
    }

    /// Release the handle.
    pub fn close(self) -> Result<(), AbiError> {
        chk((self.api.raw.fs_close)(self.h))
    }
}

fn chk(ret: i32) -> Result<(), AbiError> {
    match ret {
        0 => Ok(()),
        n => Err(AbiError::from_code(-n)),
    }
}
