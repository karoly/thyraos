//! The device registry: which drivers actually came up, by class and
//! name. The device tree describes what hardware *exists*; this
//! records what is *running*. Subsystems ask for a class ("a block
//! device"), never a driver, which is what keeps e.g. the filesystem
//! code board-agnostic; and it is the layer bus enumeration (USB, an
//! SD card appearing) will feed into later.

use crate::sync::Mutex;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Block,
    Console,
    Rng,
    Other(&'static str),
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Block => "block",
            Class::Console => "console",
            Class::Rng => "rng",
            Class::Other(s) => s,
        }
    }
}

/// Block-device operations as plain fns: the registrant owns its state
/// (lazy bring-up, locking, error recovery) behind them, so the
/// registry needs no allocation and no dyn plumbing.
pub struct BlockOps {
    pub read: fn(lba: u32, buf: &mut [u8; 512]) -> Result<(), thyra_hal::BusError>,
    pub write: fn(lba: u32, buf: &[u8; 512]) -> Result<(), thyra_hal::BusError>,
    /// Capacity in 512-byte blocks; 0 when the device cannot say
    /// (formatting tools refuse rather than guess).
    pub blocks: fn() -> u32,
}

pub struct Device {
    pub name: &'static str,
    pub class: Class,
    /// One human sentence for `cat /dev/<name>` ("4 GB eMMC on SDMMC1").
    pub info: &'static str,
    pub block: Option<&'static BlockOps>,
}

const SLOTS: usize = 8;
static DEVICES: Mutex<[Option<&'static Device>; SLOTS]> = Mutex::new([None; SLOTS]);

/// Register a device. False when the table is full or the name is
/// already taken (both are diagnostics, not panics: a board that
/// registers too much deserves a message, not a halt).
pub fn register(dev: &'static Device) -> bool {
    let mut slots = DEVICES.lock();
    if slots.iter().flatten().any(|d| d.name == dev.name) {
        return false;
    }
    match slots.iter_mut().find(|s| s.is_none()) {
        Some(slot) => {
            *slot = Some(dev);
            true
        }
        None => false,
    }
}

/// Visit every registered device, in registration order.
pub fn for_each(mut f: impl FnMut(&'static Device)) {
    for dev in DEVICES.lock().iter().flatten() {
        f(dev);
    }
}

pub fn by_name(name: &str) -> Option<&'static Device> {
    DEVICES.lock().iter().flatten().find(|d| d.name == name).copied()
}

/// First registered device of a class: the "just give me storage" call.
pub fn first(class: Class) -> Option<&'static Device> {
    DEVICES.lock().iter().flatten().find(|d| d.class == class).copied()
}
