//! The kernel's side of the application ABI: it builds the
//! [`thyra_api::ThyraApi`] table out of `extern "C"` shims over kernel
//! services, and owns the fixed handle pools that back them. Apps get
//! the table's address at their entry point and call through it; they
//! link `thyra-api`, never this crate.
//!
//! The entry indices are load-bearing: they are the ABI, and they
//! become SVC numbers when applications move to unprivileged mode.

use core::sync::atomic::{AtomicU32, Ordering};

use thyra_api::{ThyraApi, API_VERSION};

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
static LED_HOOK: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

pub fn set_led_hook(f: fn(u32, bool) -> bool) {
    LED_HOOK.store(f as usize, Ordering::Release);
}

extern "C" fn api_led_set(index: u32, on: u32) -> i32 {
    match LED_HOOK.load(Ordering::Acquire) {
        0 => -1,
        raw => {
            // SAFETY: stored from a valid fn in `set_led_hook`.
            let f = unsafe { core::mem::transmute::<usize, fn(u32, bool) -> bool>(raw) };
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
    release_handle(&SEMS_USED, handle, API_SEMS)
}

extern "C" fn api_evt_destroy(handle: i32) -> i32 {
    release_handle(&EVTS_USED, handle, API_EVTS)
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
};

/// The table a loader (or a built-in proof app) hands to an
/// application's entry point.
pub fn table() -> &'static ThyraApi {
    &TABLE
}
