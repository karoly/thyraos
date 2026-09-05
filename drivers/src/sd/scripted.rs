//! A scripted [`SdHost`] for host tests: answers commands from a
//! closure, records everything it was asked, and serves read data.

use core::cell::{Cell, RefCell};
use std::boxed::Box;
use std::vec::Vec;
use thyra_hal::{BlockError, SdDir, SdHost, SdResponse};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HostErr;

impl BlockError for HostErr {
    fn is_timeout(&self) -> bool {
        true
    }
}

/// `(index, argument, how many times this index was seen before)`.
pub type Answer = Box<dyn Fn(u8, u32, usize) -> Result<u32, HostErr>>;

pub struct ScriptedHost {
    answer: Answer,
    pub log: RefCell<Vec<(u8, u32)>>,
    pub transfers: RefCell<Vec<(u8, u32, SdDir, usize, usize)>>,
    pub long: Cell<[u32; 4]>,
    pub clock: Cell<u32>,
    pub width4: Cell<bool>,
    pub resets: Cell<u32>,
    /// Bytes a read transfer is filled with (cycled).
    pub read_data: RefCell<Vec<u8>>,
}

impl ScriptedHost {
    pub fn new(answer: impl Fn(u8, u32, usize) -> Result<u32, HostErr> + 'static) -> Self {
        Self {
            answer: Box::new(answer),
            log: RefCell::new(Vec::new()),
            transfers: RefCell::new(Vec::new()),
            long: Cell::new([0; 4]),
            clock: Cell::new(0),
            width4: Cell::new(false),
            resets: Cell::new(0),
            read_data: RefCell::new(Vec::new()),
        }
    }

    fn seen(&self, idx: u8) -> usize {
        self.log.borrow().iter().filter(|(i, _)| *i == idx).count()
    }

    pub fn indices(&self) -> Vec<u8> {
        self.log.borrow().iter().map(|(i, _)| *i).collect()
    }

    pub fn args_of(&self, idx: u8) -> Vec<u32> {
        self.log.borrow().iter().filter(|(i, _)| *i == idx).map(|(_, a)| *a).collect()
    }
}

impl SdHost for ScriptedHost {
    type Error = HostErr;

    fn reset(&self) -> Result<(), HostErr> {
        self.resets.set(self.resets.get() + 1);
        self.clock.set(400_000);
        Ok(())
    }

    fn delay_ms(&self, _ms: u32) {}

    fn command(&self, idx: u8, arg: u32, _resp: SdResponse) -> Result<u32, HostErr> {
        let n = self.seen(idx);
        self.log.borrow_mut().push((idx, arg));
        (self.answer)(idx, arg, n)
    }

    fn long_response(&self) -> [u32; 4] {
        self.long.get()
    }

    fn transfer(&self, idx: u8, arg: u32, dir: SdDir, buf: &mut [u8], block_len: usize) -> Result<u32, HostErr> {
        let n = self.seen(idx);
        self.log.borrow_mut().push((idx, arg));
        self.transfers.borrow_mut().push((idx, arg, dir, buf.len(), block_len));
        if dir == SdDir::Read {
            let data = self.read_data.borrow();
            if !data.is_empty() {
                for (i, b) in buf.iter_mut().enumerate() {
                    *b = data[i % data.len()];
                }
            }
        }
        (self.answer)(idx, arg, n)
    }

    fn set_clock(&self, hz: u32) {
        self.clock.set(hz);
    }

    fn set_bus_width(&self, four: bool) {
        self.width4.set(four);
    }
}

/// A 136-bit response in spec layout from a `u128`.
pub fn long(full: u128) -> [u32; 4] {
    [(full >> 96) as u32, (full >> 64) as u32, (full >> 32) as u32, full as u32]
}
