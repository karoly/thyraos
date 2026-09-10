//! Who holds which span of memory.
//!
//! The device registry says which drivers came up and who holds a
//! device; this says the same about memory. It exists because some
//! hardware does not merely *read* a buffer, it *takes a region over*:
//! the PowerQUAD's vector engines want a workspace, an Ethernet
//! controller owns its descriptor rings, and on some parts enabling a
//! block aliases a whole SRAM bank into it, at which point whatever
//! the linker put there is gone. Every one of those is a fact the
//! system can know before the damage rather than after.
//!
//! So: anything that takes memory it was not linked with says so here
//! first. A claim that would overlap a live one is refused, and the
//! refusal names the holder, because "that region is busy" is not
//! useful and "eth0 holds 0x2404_0000 for 64 KiB" is.
//!
//! Three kinds of holder, and they differ only in how they end:
//!
//! - The **image** itself, reserved once at boot from the RAM its
//!   linker script gave it (`__ram_start` to `__stack_top`). It never
//!   ends, and it is what stops a driver claiming a span the kernel's
//!   own stacks are standing in.
//! - A **driver**, which claims at bring-up and releases if it is ever
//!   torn down.
//! - A **thread**, which claims through the API and has its claims
//!   released when it exits or is killed, exactly as its devices are.
//!
//! The table is small and searched linearly: a system with more than a
//! handful of these has a different problem.

use crate::sched::{self, ThreadId};

/// A span someone holds.
#[derive(Clone, Copy)]
pub struct Claim {
    pub base: usize,
    pub len: usize,
    /// What holds it: a driver's registry name, a thread's name, or
    /// the image's.
    pub owner: &'static str,
    /// The thread that claimed it, when a thread did. `None` for the
    /// image's own RAM and for a driver that claims at bring-up on
    /// behalf of the system rather than of a caller.
    pub thread: Option<ThreadId>,
    /// The tick the claim was made, so a listing can say since when.
    pub since: u32,
}

impl Claim {
    pub fn end(&self) -> usize {
        self.base.saturating_add(self.len)
    }
}

/// A refused claim, and what it ran into.
#[derive(Clone, Copy)]
pub struct Conflict {
    /// The claim already in force.
    pub held: Claim,
}

/// Room for the image, a few drivers, and a few threads at once.
const SLOTS: usize = 16;

/// A table slot. Stored rather than `Option<Claim>` so that an empty
/// table is all zeroes and therefore lives in `.bss`.
///
/// That is not a micro-optimisation, it is the difference between this
/// table minding its own business and not. `Option<Claim>`'s `None`
/// carries a non-zero bit pattern (`&'static str` cannot be null), so
/// the array became initialised data: a copy of itself in the image,
/// copied into RAM at boot, and, worse, 448 bytes inserted into
/// `.data` ahead of whatever the linker placed next. On this board
/// that was the scheduler's own `POOL` and `CORES`, and moving them
/// doubled the worst-case interrupt latency, from 975 cycles to 1878,
/// MEASURED. A table that is empty until something claims has no
/// business being in the image at all.
#[derive(Clone, Copy)]
struct Slot {
    base: usize,
    /// Zero when the slot is free: a claim of nothing is not a claim.
    len: usize,
    owner: Option<&'static str>,
    thread: Option<ThreadId>,
    since: u32,
}

/// All zeroes, so `CLAIMS` lands in `.bss`. Keep it that way: any
/// field whose "empty" value is not zero pulls the whole table back
/// into `.data`.
const FREE: Slot = Slot { base: 0, len: 0, owner: None, thread: None, since: 0 };

static mut CLAIMS: [Slot; SLOTS] = [FREE; SLOTS];

impl Slot {
    fn taken(&self) -> bool {
        self.len != 0
    }

    fn claim(&self) -> Claim {
        Claim {
            base: self.base,
            len: self.len,
            // A taken slot always has one; the fallback is a name, not
            // a panic, because this runs in diagnostics.
            owner: self.owner.unwrap_or("?"),
            thread: self.thread,
            since: self.since,
        }
    }

    fn overlaps(&self, base: usize, len: usize) -> bool {
        self.taken() && base < self.base.saturating_add(self.len) && self.base < base.saturating_add(len)
    }
}

/// The table is only ever touched inside the kernel's critical
/// section: the paths that release a dying thread's claims run where
/// blocking is not allowed, so a mutex would be the wrong lock.
fn with<R>(f: impl FnOnce(&mut [Slot; SLOTS]) -> R) -> R {
    sched::with_irqs_off(|_| f(unsafe { &mut *core::ptr::addr_of_mut!(CLAIMS) }))
}

fn take(base: usize, len: usize, owner: &'static str, thread: Option<ThreadId>) -> Result<(), Conflict> {
    if len == 0 {
        return Ok(());
    }
    with(|t| {
        if let Some(held) = t.iter().find(|c| c.overlaps(base, len)) {
            return Err(Conflict { held: held.claim() });
        }
        match t.iter_mut().find(|s| !s.taken()) {
            Some(slot) => {
                *slot = Slot { base, len, owner: Some(owner), thread, since: crate::timer::ticks() };
                Ok(())
            }
            // A full table is a diagnostic, not a reason to hand out
            // memory that was not checked: refuse, and say so by
            // naming the table itself.
            None => Err(Conflict {
                held: Claim { base, len, owner: "the claim table is full", thread: None, since: 0 },
            }),
        }
    })
}

/// Take `[base, len)` for as long as the system runs: the image's own
/// RAM, a region a board set aside for one subsystem. Never released.
pub fn reserve(base: usize, len: usize, owner: &'static str) -> Result<(), Conflict> {
    take(base, len, owner, None)
}

/// Take `[base, len)` for the calling thread, released when it exits.
/// This is the call behind "enable a hardware element that needs
/// memory": if anything else is already operating in the span, the
/// answer is the holder rather than silent corruption.
pub fn claim(base: usize, len: usize, owner: &'static str) -> Result<(), Conflict> {
    take(base, len, owner, Some(sched::current()))
}

/// Give back the claim starting at `base`.
pub fn release(base: usize) {
    with(|t| {
        for slot in t.iter_mut() {
            if slot.taken() && slot.base == base && slot.thread.is_some() {
                *slot = FREE;
            }
        }
    })
}

/// Give back everything thread `id` claimed. The scheduler calls this
/// when a thread exits or is killed, so a dead thread never leaves a
/// region marked busy.
pub fn release_thread(id: ThreadId) {
    with(|t| {
        for slot in t.iter_mut() {
            if slot.taken() && slot.thread == Some(id) {
                *slot = FREE;
            }
        }
    })
}

/// The claim covering `addr`, if any.
pub fn holder(addr: usize) -> Option<Claim> {
    with(|t| t.iter().find(|c| c.overlaps(addr, 1)).map(Slot::claim))
}

/// Whether `[base, len)` is free, without taking it: for a status line
/// that wants to say what would happen rather than make it happen.
pub fn conflict(base: usize, len: usize) -> Option<Claim> {
    with(|t| t.iter().find(|c| c.overlaps(base, len)).map(Slot::claim))
}

/// Every live claim, in the order they were made.
pub fn for_each(mut f: impl FnMut(Claim)) {
    let snapshot: [Slot; SLOTS] = with(|t| *t);
    for s in snapshot.iter().filter(|s| s.taken()) {
        f(s.claim());
    }
}

extern "C" {
    static __ram_start: u8;
    static __stack_top: u8;
}

/// Reserve the RAM this image was linked into: its statics, its
/// arena and its stacks, from the linker's own two symbols. Called
/// once from the kernel's start, before any driver can claim.
pub(crate) fn reserve_image() {
    let base = core::ptr::addr_of!(__ram_start) as usize;
    let top = core::ptr::addr_of!(__stack_top) as usize;
    if top > base {
        let _ = reserve(base, top - base, "kernel image");
    }
}
