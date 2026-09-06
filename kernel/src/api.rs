//! The kernel's side of the application ABI: it builds the
//! [`thyra_api::ThyraApi`] table out of `extern "C"` shims over kernel
//! services, and owns the fixed handle pools that back them. Apps get
//! the table's address at their entry point and call through it; they
//! link `thyra-api`, never this crate.
//!
//! The entry indices are load-bearing: they are the ABI, and they
//! become SVC numbers when applications move to unprivileged mode.

use core::sync::atomic::{AtomicU32, Ordering};

use thyra_api::{AbiDeviceInfo, AbiSysInfo, AbiThreadInfo, ThyraApi, API_VERSION};

use crate::hook::AtomicHook;
use crate::sync::{EventFlags, Semaphore};
use crate::{console, sched, timer};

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
            return -1;
        }
        let idx = free.trailing_zeros();
        if used
            .compare_exchange(cur, cur | 1 << idx, Ordering::AcqRel, Ordering::Acquire)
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
        None => -1,
    }
}

extern "C" fn api_sem_release(handle: i32) -> i32 {
    match sem(handle) {
        Some(s) => {
            s.release();
            0
        }
        None => -1,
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
        None => -1,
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
    let Some(e) = evt(handle) else { return -1 };
    match e.wait_timeout(mask, all != 0, clear != 0, timeout_ticks) {
        Some(bits) => {
            if !out.is_null() {
                // SAFETY: the app vouches for `out`.
                unsafe { *out = bits };
            }
            0
        }
        None => -2,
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
        None => -1,
        Some(f) => {
            if f(index, on != 0) { 0 } else { -1 }
        }
    }
}

fn release_handle(used: &AtomicU32, handle: i32, count: usize) -> i32 {
    match usize::try_from(handle) {
        Ok(idx) if idx < count && used.fetch_and(!(1 << idx), Ordering::AcqRel) & (1 << idx) != 0 => 0,
        _ => -1,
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
};

/// The table a loader (or a built-in proof app) hands to an
/// application's entry point.
pub fn table() -> &'static ThyraApi {
    &TABLE
}
