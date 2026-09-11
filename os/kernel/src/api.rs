//! The kernel's side of the application ABI: it builds the
//! [`thyra_api::ThyraApi`] table out of `extern "C"` shims over kernel
//! services, and owns the fixed handle pools that back them. Apps get
//! the table's address at their entry point and call through it; they
//! link `thyra-api`, never this crate.
//!
//! The entry indices are load-bearing: they are the ABI, and they
//! become SVC numbers when applications move to unprivileged mode.

use core::sync::atomic::{AtomicU32, Ordering};

use thyra_api::{
    AbiDeviceInfo, AbiDirEntry, AbiError, AbiStat, AbiSysInfo, AbiThreadInfo, ThyraApi, API_VERSION,
};

use crate::hook::AtomicHook;
use crate::sync::{EventFlags, Semaphore};
use crate::{console, sched, timer};

/// Errno-style negative for an [`AbiError`]: what every ABI call returns
/// on failure.
fn err(e: AbiError) -> i32 {
    -e.code()
}

extern "C" fn api_print(ptr: *const u8, len: usize) {
    if ptr.is_null() || len > 4096 {
        return;
    }
    // SAFETY: the app vouches for ptr/len; length is bounded above.
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len) };
    if let Ok(s) = core::str::from_utf8(bytes) {
        console::print(format_args!("{s}"));
    }
}

extern "C" fn api_ticks() -> u32 {
    timer::ticks()
}

extern "C" fn api_sleep_ms(ms: u32) {
    sched::sleep_ms(ms);
}

extern "C" fn api_yield() {
    sched::yield_now();
}

// ---- handle pools ----------------------------------------------------------

const API_SEMS: usize = 4;
static SEMS: [Semaphore; API_SEMS] =
    [Semaphore::new(0), Semaphore::new(0), Semaphore::new(0), Semaphore::new(0)];
static SEMS_USED: AtomicU32 = AtomicU32::new(0);

const API_EVTS: usize = 4;
static EVTS: [EventFlags; API_EVTS] =
    [EventFlags::new(0), EventFlags::new(0), EventFlags::new(0), EventFlags::new(0)];
static EVTS_USED: AtomicU32 = AtomicU32::new(0);

fn claim(used: &AtomicU32, count: usize) -> i32 {
    loop {
        let cur = used.load(Ordering::Acquire);
        let free = (!cur) & ((1 << count) - 1);
        if free == 0 {
            return err(AbiError::Handle);
        }
        let idx = free.trailing_zeros();
        if crate::rmw::compare_exchange_u32(
            used,
            cur,
            cur | 1 << idx,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_ok()
        {
            return idx as i32;
        }
    }
}

fn sem(handle: i32) -> Option<&'static Semaphore> {
    let idx = usize::try_from(handle).ok()?;
    (SEMS_USED.load(Ordering::Acquire) & 1u32.checked_shl(handle as u32)? != 0)
        .then(|| SEMS.get(idx))
        .flatten()
}

fn evt(handle: i32) -> Option<&'static EventFlags> {
    let idx = usize::try_from(handle).ok()?;
    (EVTS_USED.load(Ordering::Acquire) & 1u32.checked_shl(handle as u32)? != 0)
        .then(|| EVTS.get(idx))
        .flatten()
}

extern "C" fn api_sem_create(initial: u32) -> i32 {
    let h = claim(&SEMS_USED, API_SEMS);
    if h >= 0 {
        // The slot may have lived before: shed the previous life's
        // count and any waiters its owner left blocked, or this
        // semaphore is born with the wrong value.
        SEMS[h as usize].reset();
        for _ in 0..initial {
            SEMS[h as usize].release();
        }
    }
    h
}

extern "C" fn api_sem_acquire(handle: i32) -> i32 {
    match sem(handle) {
        Some(s) => {
            s.acquire();
            0
        }
        None => err(AbiError::Handle),
    }
}

extern "C" fn api_sem_release(handle: i32) -> i32 {
    match sem(handle) {
        Some(s) => {
            s.release();
            0
        }
        None => err(AbiError::Handle),
    }
}

extern "C" fn api_evt_create(initial: u32) -> i32 {
    let h = claim(&EVTS_USED, API_EVTS);
    if h >= 0 {
        EVTS[h as usize].clear(u32::MAX);
        EVTS[h as usize].set(initial);
    }
    h
}

extern "C" fn api_evt_set(handle: i32, bits: u32) -> i32 {
    match evt(handle) {
        Some(e) => {
            e.set(bits);
            0
        }
        None => err(AbiError::Handle),
    }
}

extern "C" fn api_evt_wait(
    handle: i32,
    mask: u32,
    all: u32,
    clear: u32,
    timeout_ticks: u32,
    out: *mut u32,
) -> i32 {
    let Some(e) = evt(handle) else { return err(AbiError::Handle) };
    match e.wait_timeout(mask, all != 0, clear != 0, timeout_ticks) {
        Some(bits) => {
            if !out.is_null() {
                // SAFETY: the app vouches for `out`.
                unsafe { *out = bits };
            }
            0
        }
        None => err(AbiError::Timeout),
    }
}

/// Board LED control, registered by whoever owns the board devices
/// (the kernel knows no boards). Unset = the API reports no LEDs.
static LED_HOOK: AtomicHook<fn(u32, bool) -> bool> = AtomicHook::new();

pub fn set_led_hook(f: fn(u32, bool) -> bool) {
    LED_HOOK.set(f);
}

extern "C" fn api_led_set(index: u32, on: u32) -> i32 {
    match LED_HOOK.get() {
        None => err(AbiError::Unsupported),
        Some(f) => {
            if f(index, on != 0) {
                0
            } else {
                err(AbiError::Inval)
            }
        }
    }
}

fn release_handle(used: &AtomicU32, handle: i32, count: usize) -> i32 {
    match usize::try_from(handle) {
        Ok(idx)
            if idx < count
                && crate::rmw::and_u32(used, !(1 << idx), Ordering::AcqRel) & (1 << idx) != 0 =>
        {
            0
        }
        _ => err(AbiError::Handle),
    }
}

extern "C" fn api_sem_destroy(handle: i32) -> i32 {
    // Wake anything still blocked so no thread dangles in a dead
    // slot's waiter mask; create() resets again on reuse.
    if let Some(s) = sem(handle) {
        s.reset();
    }
    release_handle(&SEMS_USED, handle, API_SEMS)
}

extern "C" fn api_evt_destroy(handle: i32) -> i32 {
    release_handle(&EVTS_USED, handle, API_EVTS)
}

extern "C" fn api_sys_info(out: *mut AbiSysInfo) -> i32 {
    if out.is_null() {
        return -1;
    }
    // SAFETY: the app vouches for `out`.
    unsafe {
        *out = AbiSysInfo {
            ticks: timer::ticks(),
            tick_hz: timer::TICK_HZ as u32,
            max_threads: sched::MAX_THREADS as u32,
        };
    }
    0
}

extern "C" fn api_thread_info(index: u32, out: *mut AbiThreadInfo) -> i32 {
    if out.is_null() || index as usize >= sched::MAX_THREADS {
        return -1;
    }
    let mut info = AbiThreadInfo::default();
    let mut found = false;
    sched::threads(|id, name, state, prio, base| {
        if id.index() == index as usize {
            found = true;
            let n = name.len().min(24);
            info.name[..n].copy_from_slice(&name.as_bytes()[..n]);
            info.name_len = n as u32;
            info.state = state.code();
            info.prio = prio as u32;
            info.base_prio = base as u32;
        }
    });
    if !found {
        return 1; // empty slot
    }
    let id = sched::ThreadId::from_index(index as usize);
    if let Some((used, total)) = sched::stack_usage(id) {
        info.stack_used = used as u32;
        info.stack_len = total as u32;
    }
    info.run_ticks = sched::thread_cpu_ticks(id);
    // SAFETY: the app vouches for `out`.
    unsafe { *out = info };
    0
}

extern "C" fn api_core_info(index: u32, out: *mut thyra_api::AbiCoreInfo) -> i32 {
    if out.is_null() {
        return -1;
    }
    // Platform facts are ungated now: an application enumerates its
    // cores whether or not a shell was compiled in.
    let p = crate::platform();
    let Some(c) = p.cpus.get(index as usize) else {
        return -1;
    };
    let mut info = thyra_api::AbiCoreInfo::default();
    let n = c.name.len().min(12);
    info.name[..n].copy_from_slice(&c.name.as_bytes()[..n]);
    info.name_len = n as u32;
    let a = c.arch.len().min(12);
    info.arch[..a].copy_from_slice(&c.arch.as_bytes()[..a]);
    info.arch_len = a as u32;
    info.id = c.id as u32;
    info.cluster = c.cluster.map(|cl| cl as u32).unwrap_or(u32::MAX);
    info.mhz = c.mhz;
    info.is_self = (c.id == p.core_id) as u32;
    // SAFETY: the app vouches for `out`.
    unsafe { *out = info };
    0
}

/// Peer thread tables come over board-specific transports the kernel
/// knows nothing about; whoever owns that transport (the AMP bench)
/// registers the hook. Unset = every peer reports unreachable.
static PEER_TABLE_HOOK: AtomicHook<fn(u32, u32, &mut AbiThreadInfo) -> i32> = AtomicHook::new();

pub fn set_peer_table_hook(f: fn(u32, u32, &mut AbiThreadInfo) -> i32) {
    PEER_TABLE_HOOK.set(f);
}

extern "C" fn api_peer_thread_info(core: u32, index: u32, out: *mut AbiThreadInfo) -> i32 {
    if out.is_null() {
        return -1;
    }
    match PEER_TABLE_HOOK.get() {
        None => -2,
        // SAFETY: the app vouches for `out`.
        Some(f) => f(core, index, unsafe { &mut *out }),
    }
}

/// Killing a thread on another core goes over the same board-specific
/// transport its table comes over, so the hook lives here beside
/// [`PEER_TABLE_HOOK`] and whoever owns that transport registers both.
/// Unset = a peer cannot be reached, which is reported rather than
/// silently succeeding.
static PEER_KILL_HOOK: AtomicHook<fn(u8, u32) -> bool> = AtomicHook::new();

pub fn set_peer_kill_hook(f: fn(u8, u32) -> bool) {
    PEER_KILL_HOOK.set(f);
}

/// Whether a peer transport is registered, so a caller can say "no
/// transport to that core in this image" instead of "refused".
pub fn peer_kill_possible() -> bool {
    PEER_KILL_HOOK.get().is_some()
}

/// Kill `id` on `core`, for callers that are not the app table: the
/// shell's own `kill cN <id>` goes through here too, so there is one
/// path to a peer's thread rather than two.
pub fn peer_kill(core: u8, id: u32) -> bool {
    PEER_KILL_HOOK.get().is_some_and(|f| f(core, id))
}

/// Whether this kernel schedules `core`, which decides whether a kill
/// is a local one or has to cross a transport.
///
/// The test is the cluster, not "is this the core I am running on":
/// under SMP the calling thread's core is whichever one the scheduler
/// picked this instant, so comparing against it would send `kill c1 3`
/// out over a transport on a four-core machine whose four cores are
/// all this kernel's. A cluster is the set of cores one kernel
/// schedules, which is the question actually being asked.
fn schedules(core: u32) -> bool {
    let p = crate::platform();
    if core == p.core_id as u32 {
        return true;
    }
    let cluster_of = |id: u32| p.cpus.iter().find(|c| c.id as u32 == id).and_then(|c| c.cluster);
    match (cluster_of(p.core_id as u32), cluster_of(core)) {
        // A core the board placed in no cluster shares its kernel with
        // nobody: the `core_id` test above is the whole answer for it.
        (Some(mine), Some(theirs)) => mine == theirs,
        _ => false,
    }
}

/// The core a thread is running on this instant. A thread that is not
/// running is not anywhere in particular on a multi-core image, and is
/// reported as such; on a single-core one every live thread belongs to
/// the only core there is.
///
/// The number is the board's core id, the same one [`AbiCoreInfo`]
/// carries, not the scheduler's own index. The two differ on an AMP
/// secondary, whose scheduler counts its single core as 0 while the
/// board calls it 1, and a program printing "c0" on the second core
/// would be quietly wrong.
extern "C" fn api_thread_core(index: u32) -> i32 {
    if index as usize >= sched::MAX_THREADS {
        return -1;
    }
    let single = sched::core_count() == 1;
    let id = sched::ThreadId::from_index(index as usize);
    match sched::thread_core(id) {
        // A kernel that schedules one core knows which one it is; one
        // that schedules several numbers them as its cluster does.
        _ if single => crate::platform().core_id as i32,
        Some(c) => c as i32,
        None => -2,
    }
}

/// Terminate a thread, on this core or a peer.
///
/// The kernel's own refusals do the protecting: the idle thread and
/// the calling thread cannot be killed, so a program that kills the
/// wrong number cannot take the system down and cannot silently take
/// itself down either.
extern "C" fn api_thread_kill(core: u32, index: u32) -> i32 {
    if !schedules(core) {
        return match PEER_KILL_HOOK.get() {
            // No transport to that core in this image, which is a
            // different thing from the peer saying no.
            None => err(AbiError::Unsupported),
            Some(f) if f(core as u8, index) => 0,
            Some(_) => err(AbiError::Io),
        };
    }
    // Bounds-check before `from_index`, which clamps: a clamped typo
    // would kill the highest live slot instead of failing.
    if index as usize >= sched::MAX_THREADS {
        return err(AbiError::Inval);
    }
    match sched::kill(sched::ThreadId::from_index(index as usize)) {
        Ok(()) => 0,
        // The idle thread, the caller's own, or an empty slot.
        Err(_) => err(AbiError::Perm),
    }
}

extern "C" fn api_key_read() -> i32 {
    match console::stdin_try_read() {
        Some(b) => b as i32,
        None => -1,
    }
}

extern "C" fn api_reboot() -> ! {
    (crate::platform().reboot)()
}

extern "C" fn api_device_info(index: u32, out: *mut AbiDeviceInfo) -> i32 {
    if out.is_null() {
        return -1;
    }
    let mut info = AbiDeviceInfo::default();
    let mut i = 0u32;
    let mut found = false;
    crate::dev::for_each(|d| {
        if i == index {
            let n = d.name.len().min(16);
            info.name[..n].copy_from_slice(&d.name.as_bytes()[..n]);
            info.name_len = n as u32;
            let c = d.class.as_str();
            let cl = c.len().min(12);
            info.class[..cl].copy_from_slice(&c.as_bytes()[..cl]);
            info.class_len = cl as u32;
            let inf = d.info.len().min(64);
            info.info[..inf].copy_from_slice(&d.info.as_bytes()[..inf]);
            info.info_len = inf as u32;
            info.flags = d.block.is_some() as u32 | ((d.flash.is_some() as u32) << 1);
            found = true;
        }
        i += 1;
    });
    if !found {
        return -1;
    }
    // SAFETY: the app vouches for `out`.
    unsafe { *out = info };
    0
}

// ---- filesystem hooks (v6) -------------------------------------------------
// The filesystem and mount table live in `thyra-platform`, which the
// kernel must not name. Platform installs these implementations at boot
// (like the shell completer and the LED hook); the shims below turn the
// C-boundary arguments into Rust and forward. An unset table means no
// filesystem in this image. See ADR 0002.

/// The filesystem implementation an image installs, or none. Each fn
/// returns errno-style: non-negative is the result, negative is an
/// [`AbiError`] code; platform maps its `FsError` to those.
pub struct FsHooks {
    pub open: fn(path: &str, flags: u32) -> i32,
    pub read: fn(handle: i32, buf: &mut [u8]) -> i32,
    pub write: fn(handle: i32, buf: &[u8]) -> i32,
    pub close: fn(handle: i32) -> i32,
    pub opendir: fn(path: &str) -> i32,
    pub readdir: fn(handle: i32, out: &mut AbiDirEntry) -> i32,
    pub stat: fn(path: &str, out: &mut AbiStat) -> i32,
    pub mkdir: fn(path: &str) -> i32,
    pub rmdir: fn(path: &str) -> i32,
    pub remove: fn(path: &str) -> i32,
    pub rename: fn(from: &str, to: &str) -> i32,
}

static FS: AtomicHook<&'static FsHooks> = AtomicHook::new();

/// Install the image's filesystem implementation (platform calls this).
pub fn set_fs_hooks(hooks: &'static FsHooks) {
    FS.set(hooks);
}

/// Longest path the ABI accepts, and the largest single read/write.
const PATH_MAX: usize = 256;
const IO_MAX: usize = 4096;

/// Turn a C path argument into a `&str`, bounded and UTF-8-checked.
fn path_arg<'a>(ptr: *const u8, len: usize) -> Option<&'a str> {
    if ptr.is_null() || len > PATH_MAX {
        return None;
    }
    // SAFETY: the app vouches for ptr/len; length is bounded above.
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len) };
    core::str::from_utf8(bytes).ok()
}

extern "C" fn api_fs_open(path: *const u8, path_len: usize, flags: u32) -> i32 {
    let Some(p) = path_arg(path, path_len) else { return err(AbiError::Inval) };
    match FS.get() {
        Some(h) => (h.open)(p, flags),
        None => err(AbiError::NoFilesystem),
    }
}

extern "C" fn api_fs_read(handle: i32, buf: *mut u8, len: usize) -> i32 {
    if buf.is_null() {
        return err(AbiError::Inval);
    }
    let len = len.min(IO_MAX);
    // SAFETY: the app vouches for buf/len; length is bounded above.
    let b = unsafe { core::slice::from_raw_parts_mut(buf, len) };
    match FS.get() {
        Some(h) => (h.read)(handle, b),
        None => err(AbiError::NoFilesystem),
    }
}

extern "C" fn api_fs_write(handle: i32, buf: *const u8, len: usize) -> i32 {
    if buf.is_null() {
        return err(AbiError::Inval);
    }
    let len = len.min(IO_MAX);
    // SAFETY: the app vouches for buf/len; length is bounded above.
    let b = unsafe { core::slice::from_raw_parts(buf, len) };
    match FS.get() {
        Some(h) => (h.write)(handle, b),
        None => err(AbiError::NoFilesystem),
    }
}

extern "C" fn api_fs_close(handle: i32) -> i32 {
    match FS.get() {
        Some(h) => (h.close)(handle),
        None => err(AbiError::NoFilesystem),
    }
}

extern "C" fn api_fs_opendir(path: *const u8, path_len: usize) -> i32 {
    let Some(p) = path_arg(path, path_len) else { return err(AbiError::Inval) };
    match FS.get() {
        Some(h) => (h.opendir)(p),
        None => err(AbiError::NoFilesystem),
    }
}

extern "C" fn api_fs_readdir(handle: i32, out: *mut AbiDirEntry) -> i32 {
    if out.is_null() {
        return err(AbiError::Inval);
    }
    match FS.get() {
        // SAFETY: the app vouches for `out`.
        Some(h) => (h.readdir)(handle, unsafe { &mut *out }),
        None => err(AbiError::NoFilesystem),
    }
}

extern "C" fn api_fs_stat(path: *const u8, path_len: usize, out: *mut AbiStat) -> i32 {
    if out.is_null() {
        return err(AbiError::Inval);
    }
    let Some(p) = path_arg(path, path_len) else { return err(AbiError::Inval) };
    match FS.get() {
        // SAFETY: the app vouches for `out`.
        Some(h) => (h.stat)(p, unsafe { &mut *out }),
        None => err(AbiError::NoFilesystem),
    }
}

extern "C" fn api_fs_mkdir(path: *const u8, path_len: usize) -> i32 {
    let Some(p) = path_arg(path, path_len) else { return err(AbiError::Inval) };
    match FS.get() {
        Some(h) => (h.mkdir)(p),
        None => err(AbiError::NoFilesystem),
    }
}

extern "C" fn api_fs_rmdir(path: *const u8, path_len: usize) -> i32 {
    let Some(p) = path_arg(path, path_len) else { return err(AbiError::Inval) };
    match FS.get() {
        Some(h) => (h.rmdir)(p),
        None => err(AbiError::NoFilesystem),
    }
}

extern "C" fn api_fs_remove(path: *const u8, path_len: usize) -> i32 {
    let Some(p) = path_arg(path, path_len) else { return err(AbiError::Inval) };
    match FS.get() {
        Some(h) => (h.remove)(p),
        None => err(AbiError::NoFilesystem),
    }
}

extern "C" fn api_fs_rename(from: *const u8, from_len: usize, to: *const u8, to_len: usize) -> i32 {
    let (Some(f), Some(t)) = (path_arg(from, from_len), path_arg(to, to_len)) else {
        return err(AbiError::Inval);
    };
    match FS.get() {
        Some(h) => (h.rename)(f, t),
        None => err(AbiError::NoFilesystem),
    }
}

static TABLE: ThyraApi = ThyraApi {
    size: core::mem::size_of::<ThyraApi>() as u32,
    version: API_VERSION,
    print: api_print,
    ticks: api_ticks,
    sleep_ms: api_sleep_ms,
    yield_now: api_yield,
    sem_create: api_sem_create,
    sem_acquire: api_sem_acquire,
    sem_release: api_sem_release,
    evt_create: api_evt_create,
    evt_set: api_evt_set,
    evt_wait: api_evt_wait,
    sem_destroy: api_sem_destroy,
    evt_destroy: api_evt_destroy,
    led_set: api_led_set,
    sys_info: api_sys_info,
    thread_info: api_thread_info,
    key_read: api_key_read,
    core_info: api_core_info,
    peer_thread_info: api_peer_thread_info,
    reboot: api_reboot,
    device_info: api_device_info,
    fs_open: api_fs_open,
    fs_read: api_fs_read,
    fs_write: api_fs_write,
    fs_close: api_fs_close,
    fs_opendir: api_fs_opendir,
    fs_readdir: api_fs_readdir,
    fs_stat: api_fs_stat,
    fs_mkdir: api_fs_mkdir,
    fs_rmdir: api_fs_rmdir,
    fs_remove: api_fs_remove,
    fs_rename: api_fs_rename,
    args: api_args,
    thread_core: api_thread_core,
    thread_kill: api_thread_kill,
};

/// The table a loader (or a built-in proof app) hands to an
/// application's entry point.
/// The calling program's argument string. Zero for anything that is
/// not a loaded program, which is the honest answer: the kernel's own
/// tasks were not invoked with a command line.
extern "C" fn api_args(out: *mut u8, cap: usize) -> i32 {
    if out.is_null() || cap == 0 {
        return 0;
    }
    // SAFETY: the caller lends `cap` writable bytes at `out`.
    let buf = unsafe { core::slice::from_raw_parts_mut(out, cap) };
    crate::loader::args_of(buf) as i32
}

pub fn table() -> &'static ThyraApi {
    &TABLE
}
