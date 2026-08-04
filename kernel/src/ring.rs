//! SPSC byte stream: one producer (typically an ISR) feeding one
//! consumer, the natural shape for UART/USB receive paths.
//!
//! The consumer-facing surface is the [`ByteSource`] trait on purpose:
//! a future DMA-fed ring, whose producer position comes from the DMA
//! controller's counter register instead of software, implements the
//! same trait and every reader keeps working with zero interrupts per
//! byte. That seam is the design decision that cannot be retrofitted.

use core::cell::{Cell, UnsafeCell};

use crate::sched::{self, MAX_THREADS};

/// Something bytes can be read from as they arrive.
pub trait ByteSource {
    fn available(&self) -> usize;
    /// Read up to `buf.len()` bytes; returns how many (0 = none ready).
    fn read(&self, buf: &mut [u8]) -> usize;
}

/// The software-produced ring. `N` must be a power of two (wrapping
/// counters index by masking).
pub struct ByteRing<const N: usize> {
    buf: UnsafeCell<[u8; N]>,
    /// Wrapping totals of bytes ever written/read; `w - r` is the fill.
    w: Cell<u32>,
    r: Cell<u32>,
    waiters: Cell<u32>,
}

// SAFETY: only touched inside sched::with_irqs_off critical sections.
unsafe impl<const N: usize> Sync for ByteRing<N> {}

impl<const N: usize> ByteRing<N> {
    pub const fn new() -> Self {
        assert!(N.is_power_of_two(), "ByteRing size must be a power of two");
        Self {
            buf: UnsafeCell::new([0; N]),
            w: Cell::new(0),
            r: Cell::new(0),
            waiters: Cell::new(0),
        }
    }

    /// Append bytes; returns how many fit (the rest are dropped, and
    /// counting them is the caller's business: an RX path that loses
    /// bytes should know). ISR-safe; wakes blocked readers.
    pub fn write(&self, data: &[u8]) -> usize {
        sched::with_irqs_off(|| unsafe {
            let free = N - (self.w.get().wrapping_sub(self.r.get()) as usize);
            let n = data.len().min(free);
            let buf = &mut *self.buf.get();
            for (i, &b) in data[..n].iter().enumerate() {
                buf[(self.w.get() as usize + i) & (N - 1)] = b;
            }
            self.w.set(self.w.get().wrapping_add(n as u32));
            if n > 0 {
                let mask = self.waiters.replace(0);
                for i in 0..MAX_THREADS {
                    if mask & (1 << i) != 0 {
                        sched::unblock(i);
                    }
                }
            }
            n
        })
    }

    /// Block until at least one byte is available, then read up to
    /// `buf.len()`.
    pub fn read_blocking(&self, buf: &mut [u8]) -> usize {
        loop {
            let n = sched::with_irqs_off(|| unsafe {
                let n = self.read_locked(buf);
                if n == 0 {
                    self.waiters.set(self.waiters.get() | 1 << sched::current_idx());
                    sched::block_current();
                }
                n
            });
            if n > 0 {
                return n;
            }
        }
    }

    /// [`ByteRing::read_blocking`] with a deadline; 0 on timeout.
    pub fn read_timeout(&self, buf: &mut [u8], ticks: u32) -> usize {
        let deadline = crate::timer::ticks().wrapping_add(ticks);
        loop {
            let n = sched::with_irqs_off(|| unsafe { self.read_locked(buf) });
            if n > 0 {
                return n;
            }
            if crate::timer::ticks().wrapping_sub(deadline) as i32 >= 0 {
                return 0;
            }
            sched::sleep(1);
        }
    }

    /// Irq-off required.
    unsafe fn read_locked(&self, buf: &mut [u8]) -> usize {
        let avail = self.w.get().wrapping_sub(self.r.get()) as usize;
        let n = buf.len().min(avail);
        let ring = &*self.buf.get();
        for (i, slot) in buf[..n].iter_mut().enumerate() {
            *slot = ring[(self.r.get() as usize + i) & (N - 1)];
        }
        self.r.set(self.r.get().wrapping_add(n as u32));
        n
    }
}

impl<const N: usize> ByteSource for ByteRing<N> {
    fn available(&self) -> usize {
        sched::with_irqs_off(|| self.w.get().wrapping_sub(self.r.get()) as usize)
    }

    fn read(&self, buf: &mut [u8]) -> usize {
        sched::with_irqs_off(|| unsafe { self.read_locked(buf) })
    }
}
