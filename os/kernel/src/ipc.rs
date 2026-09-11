//! Cross-core IPC over shared memory.
//!
//! [`ByteRing`] is a single-producer/single-consumer byte ring living at a
//! fixed shared-SRAM address both cores can see (possibly under different
//! aliases. For example, STM32H745 SRAM3 is 0x3004_0000 to the M7 and
//! 0x1004_0000 to the M4). The consumer core calls [`ByteRing::reset`]
//! once at boot; the producer spins on [`ByteRing::ready`] before pushing,
//! which doubles as the boot handshake between the two kernels.
//!
//! **Both cores must see the memory uncached or coherent.** That is a
//! requirement on the platform, not something this module can enforce.
//! On the STM32H745 the M7 runs with its caches enabled and an MPU
//! region maps the shared SRAM normal non-cacheable (see the board's
//! `cache.rs`); the M4 has no cache. On a part with neither option,
//! the ring needs explicit clean and invalidate around each access.

use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use crate::hook::AtomicHook;

/// Base address of this platform's shared cross-core IPC region (0 = none;
/// single-kernel platforms use ordinary statics instead). Set from
/// `BootInfo::shared_ipc` at boot.
static SHARED_REGION: AtomicUsize = AtomicUsize::new(0);

pub fn set_shared_region(base: usize) {
    SHARED_REGION.store(base, Ordering::Release);
}

pub fn shared_region() -> Option<usize> {
    match SHARED_REGION.load(Ordering::Acquire) {
        0 => None,
        base => Some(base),
    }
}

// ---- Doorbell / event wait -------------------------------------------------
// Blocking channel ops park the thread until "something IPC-related
// happened": a local peer's send/recv, or the cross-core doorbell IRQ.
// The eventcount pattern closes the lost-wakeup race: waiters snapshot
// EVENTS before checking their condition, and `wait_event` refuses to
// block if the counter moved since the snapshot.

/// Bumped on every IPC event; compared against pre-check snapshots.
static EVENTS: AtomicU32 = AtomicU32::new(0);
/// Threads blocked in `wait_event`.
static WAITERS: crate::waitset::WaitSet = crate::waitset::WaitSet::new();
/// Platform hook that rings the peer core's doorbell (unset = none).
static NOTIFY_PEER: AtomicHook<fn()> = AtomicHook::new();

/// Install the platform's peer-notification hook (from `BootInfo`).
/// `None` means this board has no doorbell at all, which is what makes
/// blocking cross-core waits poll instead.
pub fn set_notify(f: Option<fn()>) {
    if let Some(f) = f {
        NOTIFY_PEER.set(f);
    }
}

fn wake_local() {
    // The increment and the waiter harvest must sit inside the same
    // critical section `wait_event` uses for its check-then-publish,
    // or an SMP waiter can check EVENTS, miss this increment, publish
    // its bit just after the swap, and sleep through its own wakeup
    // forever (review finding C2). Single-core images were safe by
    // masked IRQs alone; the lock makes it true everywhere.
    crate::sched::with_irqs_off(|cs| {
        crate::rmw::add_u32(&EVENTS, 1, Ordering::Release);
        WAITERS.wake_all(cs);
    });
}

/// Call from the platform's doorbell ISR: the peer core signaled us.
pub fn doorbell_isr() {
    wake_local();
}

/// An IPC-visible state change happened here: wake local waiters and ring
/// the peer core.
fn notify() {
    wake_local();
    if let Some(f) = NOTIFY_PEER.get() {
        f();
    }
}

fn event_snapshot() -> u32 {
    EVENTS.load(Ordering::Acquire)
}

/// Block until an IPC event newer than `seen` occurs. Callers loop
/// re-checking their own condition: an event is "something changed",
/// not "your thing changed".
/// How long an image with no doorbell sleeps before looking at shared
/// memory again. The peer is answering queries, not carrying traffic.
const POLL_TICKS: u32 = 2;

fn wait_event(seen: u32) {
    // A wait here ends on an event raised *on this core*, and a peer
    // core writing to shared memory is not one: it reaches us as the
    // doorbell interrupt the platform installs. Where there is no
    // doorbell there is nothing to arrive, so a thread waiting on a
    // cross-core channel would wait forever, and the peer's whole
    // service side is exactly such a thread. It polls instead.
    //
    // Only where a shared region exists. A single-kernel image has no
    // peer to miss, every wakeup is local, and waking it 50 times a
    // second to learn that would be pure waste.
    if NOTIFY_PEER.get().is_none() && shared_region().is_some() {
        let deadline = crate::timer::ticks().wrapping_add(POLL_TICKS);
        wait_event_until(seen, Some(deadline));
        return;
    }
    wait_event_until(seen, None);
}

/// [`wait_event`] with an optional deadline; false when it passed with
/// no newer event.
fn wait_event_until(seen: u32, deadline: Option<u32>) -> bool {
    WAITERS
        .wait(deadline, |_| (EVENTS.load(Ordering::Acquire) != seen).then_some(()))
        .is_some()
}

/// Host tests start with nobody waiting.
#[cfg(test)]
pub(crate) fn reset() {
    for i in 0..crate::sched::MAX_THREADS {
        WAITERS.remove(i);
    }
}

pub const RING_CAP: usize = 4096; // power of two
const MAGIC: u32 = 0x5459_5241; // "TYRA"

#[repr(C)]
pub struct ByteRing {
    magic: AtomicU32,
    head: AtomicU32, // producer-owned write index (free-running)
    tail: AtomicU32, // consumer-owned read index (free-running)
    buf: UnsafeCell<[u8; RING_CAP]>,
}

unsafe impl Sync for ByteRing {}

impl ByteRing {
    /// # Safety
    /// `addr` must point at `size_of::<ByteRing>()` bytes of shared memory
    /// used by at most one producer core and one consumer core.
    pub unsafe fn at(addr: usize) -> &'static ByteRing {
        &*(addr as *const ByteRing)
    }

    /// Consumer-side one-time init; also releases the producer's handshake.
    pub fn reset(&self) {
        self.head.store(0, Ordering::Relaxed);
        self.tail.store(0, Ordering::Relaxed);
        self.magic.store(MAGIC, Ordering::Release);
    }

    pub fn ready(&self) -> bool {
        self.magic.load(Ordering::Acquire) == MAGIC
    }

    /// Producer: append one byte; silently drops when full (log semantics).
    pub fn push(&self, b: u8) {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= RING_CAP as u32 {
            return;
        }
        unsafe {
            (*self.buf.get())[head as usize % RING_CAP] = b;
        }
        self.head.store(head.wrapping_add(1), Ordering::Release);
    }

    /// Consumer: take one byte if available.
    pub fn pop(&self) -> Option<u8> {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail == head {
            return None;
        }
        let b = unsafe { (*self.buf.get())[tail as usize % RING_CAP] };
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        Some(b)
    }
}

/// Typed SPSC channel: one producer core/thread, one consumer core/thread.
///
/// `T` must be `Copy` (plain data, because it crosses address spaces, so no
/// pointers, no drop) and `N` a power of two. Layout is `repr(C)` so both
/// AMP images agree on it. Place instances either in shared memory via
/// [`Channel::at`] (each core using its own alias of the same RAM) or in
/// an ordinary static for same-kernel messaging. The API is identical,
/// which is what makes examples run unchanged on QEMU and the H745.
///
/// The consumer-side owner calls [`Channel::reset`] once at boot; every
/// operation no-ops/fails until then, so the magic word doubles as the
/// cross-core handshake exactly like [`ByteRing`].
///
/// Blocking `send`/`recv` park the calling thread until woken by an IPC
/// event: a local peer's operation directly, or the platform's cross-core
/// doorbell interrupt (EXTI software lines on the STM32H745). No polling.
#[repr(C)]
pub struct Channel<T: Copy, const N: usize> {
    magic: AtomicU32,
    head: AtomicU32, // producer-owned write index (free-running)
    tail: AtomicU32, // consumer-owned read index (free-running)
    buf: UnsafeCell<[MaybeUninit<T>; N]>,
}

// SAFETY: SPSC contract + acquire/release index ordering.
unsafe impl<T: Copy + Send, const N: usize> Sync for Channel<T, N> {}

impl<T: Copy, const N: usize> Channel<T, N> {
    /// A channel in ordinary (same-kernel) memory; still needs [`reset`].
    pub const fn new() -> Self {
        Self {
            magic: AtomicU32::new(0),
            head: AtomicU32::new(0),
            tail: AtomicU32::new(0),
            buf: UnsafeCell::new([MaybeUninit::uninit(); N]),
        }
    }

    /// # Safety
    /// `addr` must point at enough shared memory for `Self`, suitably
    /// aligned, used by at most one producer and one consumer, with both
    /// images compiled from the same `T`/`N` definitions.
    pub unsafe fn at(addr: usize) -> &'static Self {
        debug_assert!(addr % core::mem::align_of::<Self>() == 0);
        &*(addr as *const Self)
    }

    /// One-time init by the owning side; releases the peer's handshake.
    pub fn reset(&self) {
        const { assert!(N.is_power_of_two()) };
        self.head.store(0, Ordering::Relaxed);
        self.tail.store(0, Ordering::Relaxed);
        self.magic.store(MAGIC, Ordering::Release);
    }

    pub fn ready(&self) -> bool {
        self.magic.load(Ordering::Acquire) == MAGIC
    }

    pub fn try_send(&self, v: T) -> Result<(), T> {
        if !self.ready() {
            return Err(v);
        }
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= N as u32 {
            return Err(v);
        }
        unsafe {
            (*self.buf.get())[head as usize % N].write(v);
        }
        self.head.store(head.wrapping_add(1), Ordering::Release);
        notify(); // data available: wake the consumer wherever it lives
        Ok(())
    }

    pub fn try_recv(&self) -> Option<T> {
        if !self.ready() {
            return None;
        }
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail == head {
            return None;
        }
        let v = unsafe { (*self.buf.get())[tail as usize % N].assume_init() };
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        notify(); // space freed: wake a blocked producer wherever it lives
        Some(v)
    }

    /// Block the calling thread until the message is queued (also waits
    /// out the boot handshake if the peer hasn't initialized yet).
    pub fn send(&self, v: T) {
        let mut v = v;
        loop {
            let seen = event_snapshot();
            match self.try_send(v) {
                Ok(()) => return,
                Err(back) => {
                    v = back;
                    wait_event(seen);
                }
            }
        }
    }

    /// Block the calling thread until a message arrives.
    pub fn recv(&self) -> T {
        loop {
            let seen = event_snapshot();
            if let Some(v) = self.try_recv() {
                return v;
            }
            wait_event(seen);
        }
    }

    /// Like [`Channel::recv`], but give up after `ticks` timer ticks:
    /// for talking to peers that might not be there (e.g. a shell probing
    /// another core). Parks like `recv`; the tick ends the wait.
    pub fn recv_timeout(&self, ticks: u32) -> Option<T> {
        let deadline = crate::timer::ticks().wrapping_add(ticks);
        loop {
            let seen = event_snapshot();
            if let Some(v) = self.try_recv() {
                return Some(v);
            }
            if !wait_event_until(seen, Some(deadline)) {
                // One last look: the message may have landed on the
                // deadline tick itself.
                return self.try_recv();
            }
        }
    }
}
