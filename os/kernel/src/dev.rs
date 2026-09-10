//! The device registry: which drivers actually came up, by class and
//! name. The device tree describes what hardware *exists*; this
//! records what is *running*. Subsystems ask for a class ("a block
//! device"), never a driver, which is what keeps e.g. the filesystem
//! code board-agnostic; and it is the layer bus enumeration (USB, an
//! SD card appearing) will feed into later.
//!
//! Block storage registers through one type, [`LazyBlock`]: the board
//! says how its driver comes up, and the handle owns everything the
//! boards used to copy by hand: bringing the driver up on first use,
//! the lock, dropping it on error so the next operation re-initialises,
//! the read-only policy, and the error classification. A CRC failure
//! reaches the filesystem as [`BusError::Bus`] and an absent card as
//! [`BusError::Timeout`], by the rule in [`thyra_hal::BlockError`],
//! whichever board registered the device.

use thyra_hal::{BlockDevice, BlockError, BusError};

use crate::hook::AtomicHook;
use crate::sched::{self, ThreadId};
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

/// What a registered block device can do, through a shared reference:
/// the registry hands these out as `&'static dyn Block`, so the handle
/// behind one must lock for itself. [`LazyBlock`] is the implementation
/// every board uses; the trait exists so the filesystem side never
/// names a driver type.
pub trait Block: Sync {
    fn read(&self, lba: u32, buf: &mut [u8; 512]) -> Result<(), BusError>;
    fn write(&self, lba: u32, buf: &[u8; 512]) -> Result<(), BusError>;
    /// Capacity in 512-byte blocks; 0 when the device cannot say
    /// (formatting tools refuse rather than guess).
    fn blocks(&self) -> u32;
}

/// What a registered flash device can do, through a shared reference:
/// erase-before-write storage in its native geometry, for filesystems
/// that want the erase blocks rather than a 512-byte disguise. A NOR
/// part registers as both a [`Block`] and a `Flash`; the mount picks.
pub trait Flash: Sync {
    fn block_size(&self) -> u32;
    fn block_count(&self) -> u32;
    fn read(&self, block: u32, off: u32, buf: &mut [u8]) -> Result<(), BusError>;
    fn program(&self, block: u32, off: u32, data: &[u8]) -> Result<(), BusError>;
    fn erase(&self, block: u32) -> Result<(), BusError>;
}

/// A block device brought up on first use and re-brought-up after any
/// error, behind one lock. A board declares one per storage device:
///
/// ```ignore
/// fn emmc_up() -> Result<Emmc, sdmmc::Error> { /* pins, then init */ }
/// static EMMC: LazyBlock<Emmc, sdmmc::Error> = LazyBlock::new(emmc_up);
/// ```
///
/// and points its [`Device`] at it. Diagnostics reach the same driver
/// instance through [`LazyBlock::with`], so nothing in an image ever
/// holds a second handle to a device the filesystem is using.
pub struct LazyBlock<D: BlockDevice + Send, E: BlockError> {
    up: fn() -> Result<D, E>,
    dev: Mutex<Option<D>>,
    read_only: bool,
}

impl<D: BlockDevice + Send, E: BlockError> LazyBlock<D, E> {
    /// A read-write device that `up` brings up.
    pub const fn new(up: fn() -> Result<D, E>) -> Self {
        Self::with_policy(up, false)
    }

    /// As [`new`](Self::new), with the board tree's write policy: a
    /// read-only device refuses every write with [`BusError::Nack`]
    /// without touching the hardware, and the shell reports it as
    /// "device is read-only".
    pub const fn with_policy(up: fn() -> Result<D, E>, read_only: bool) -> Self {
        Self { up, dev: Mutex::new(None), read_only }
    }

    /// Run `f` against the driver, bringing it up first if needed. A
    /// bring-up failure is classified by the driver's own error; an
    /// `Err` from `f` drops the handle, so the next call starts from a
    /// fresh bring-up (which is where a wedged host gets its reset).
    ///
    /// A handle that was up before and now times out is most likely a
    /// medium that went away and came back (a card pulled and
    /// reinserted answers nothing until it is identified again), so
    /// that case gets one fresh bring-up and one more try before the
    /// failure is reported. Seen on the LPC55S69: a reinserted card
    /// read "not answering" once and worked on the next command.
    pub fn with<R>(&self, mut f: impl FnMut(&mut D) -> Result<R, BusError>) -> Result<R, BusError> {
        let mut guard = self.dev.lock();
        let was_up = guard.is_some();
        if guard.is_none() {
            *guard = Some((self.up)().map_err(thyra_hal::to_bus_error)?);
        }
        let mut r = f(guard.as_mut().expect("just brought up"));
        if was_up && matches!(r, Err(BusError::Timeout)) {
            *guard = None;
            *guard = Some((self.up)().map_err(thyra_hal::to_bus_error)?);
            r = f(guard.as_mut().expect("just brought up"));
        }
        if r.is_err() {
            *guard = None;
        }
        r
    }

    /// Forget the driver so the next operation brings it up again (a
    /// card was swapped, a test wants a fresh start).
    pub fn reset(&self) {
        *self.dev.lock() = None;
    }
}

impl<D: BlockDevice + Send, E: BlockError> Block for LazyBlock<D, E> {
    fn read(&self, lba: u32, buf: &mut [u8; 512]) -> Result<(), BusError> {
        self.with(|d| d.read_block(lba, buf))
    }

    fn write(&self, lba: u32, buf: &[u8; 512]) -> Result<(), BusError> {
        if self.read_only {
            return Err(BusError::Nack);
        }
        self.with(|d| d.write_block(lba, buf))
    }

    fn blocks(&self) -> u32 {
        self.with(|d| Ok(d.blocks())).unwrap_or(0)
    }
}

impl<D: BlockDevice + thyra_hal::Flash + Send, E: BlockError> Flash for LazyBlock<D, E> {
    fn block_size(&self) -> u32 {
        self.with(|d| Ok(thyra_hal::Flash::block_size(d))).unwrap_or(0)
    }

    fn block_count(&self) -> u32 {
        self.with(|d| Ok(thyra_hal::Flash::block_count(d))).unwrap_or(0)
    }

    fn read(&self, block: u32, off: u32, buf: &mut [u8]) -> Result<(), BusError> {
        self.with(|d| thyra_hal::Flash::read(d, block, off, buf))
    }

    fn program(&self, block: u32, off: u32, data: &[u8]) -> Result<(), BusError> {
        if self.read_only {
            return Err(BusError::Nack);
        }
        self.with(|d| thyra_hal::Flash::program(d, block, off, data))
    }

    fn erase(&self, block: u32) -> Result<(), BusError> {
        if self.read_only {
            return Err(BusError::Nack);
        }
        self.with(|d| thyra_hal::Flash::erase(d, block))
    }
}

pub struct Device {
    pub name: &'static str,
    pub class: Class,
    /// One human sentence for `cat /dev/<name>` ("4 GB eMMC on SDMMC1").
    pub info: &'static str,
    /// The device-tree node this driver bound, as its path under
    /// `/sys` ("/flash@400c8000", "/leds/led-0"), so the tree view can
    /// hang the driver's files (its state, its owner) under the node's
    /// wiring facts. `None` for a driver with no node yet.
    pub node: Option<&'static str>,
    pub block: Option<&'static dyn Block>,
    /// The same device in its erase-block geometry, when it has one;
    /// `mount` prefers a flash filesystem here and `mkfs` defaults to it.
    pub flash: Option<&'static dyn Flash>,
    /// Sectors at the start of the medium that carry something else and
    /// must survive a format: a bootloader ahead of the first partition
    /// (the pico's eMMC holds U-Boot from LBA 2). `mkfs` starts the
    /// partition after them. 0 for a device that is ours entirely.
    pub reserved: u32,
    /// Live state, printed by `cat /dev/<name>` under the `info` line.
    ///
    /// `info` says what a device *is* and never changes; this says what
    /// it is *doing*, and is where a link's speed, a generator's output
    /// or a radio's association belong. Without it every device that
    /// had something to report grew a command of its own, which is how
    /// one board ended up with `phy`, `caam` and `pmic` all meaning
    /// "print the state of one device" in three different spellings.
    ///
    /// `None` for a device whose `info` is the whole story.
    pub status: Option<fn()>,
}

/// Room for what a board actually publishes. Eight was enough while
/// only storage registered; once every peripheral a board drives shows
/// up in `/dev` (ADR 0003), a mid-range part fills that on its own. The
/// cost of a spare slot is one pointer.
const SLOTS: usize = 24;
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

/// Every registered device, in registration order.
pub fn all() -> impl Iterator<Item = &'static Device> {
    let snapshot: [Option<&'static Device>; SLOTS] = *DEVICES.lock();
    snapshot.into_iter().flatten()
}

/// The device bound to the tree node at `path` (`/leds/led-0`).
pub fn by_node(path: &str) -> Option<&'static Device> {
    DEVICES.lock().iter().flatten().find(|d| d.node == Some(path)).copied()
}

// ---- ownership ------------------------------------------------------------
//
// Who holds a device that can be held: an LED, a button, a serial port
// a task has taken. One holder at a time, recorded as the thread that
// claimed it and the tick it did so; released explicitly, when the
// handle is dropped, or when the holding thread exits or is killed, so
// a device is never left taken by a thread that is gone. Kept in a
// critical section rather than behind the blocking mutex, because the
// exit paths that release run where blocking is not allowed.

/// Who holds a device, and since when (a kernel tick).
#[derive(Clone, Copy)]
pub struct Owner {
    pub thread: ThreadId,
    pub name: &'static str,
    pub since: u32,
}

struct Holding {
    dev: *const Device,
    owner: Owner,
}

static mut OWNERS: [Option<Holding>; SLOTS] = [const { None }; SLOTS];

fn with_owners<R>(f: impl FnOnce(&mut [Option<Holding>; SLOTS]) -> R) -> R {
    // SAFETY: the table is only ever touched inside the kernel's
    // critical section, one core at a time.
    sched::with_irqs_off(|_| f(unsafe { &mut *core::ptr::addr_of_mut!(OWNERS) }))
}

/// Take `dev` for the calling thread. False when someone already holds
/// it (or the table is full, which is a diagnostic, not a panic).
pub fn claim(dev: &'static Device) -> bool {
    let owner = Owner { thread: sched::current(), name: sched::current_name(), since: crate::timer::ticks() };
    with_owners(|t| {
        if t.iter().flatten().any(|h| core::ptr::eq(h.dev, dev)) {
            return false;
        }
        match t.iter_mut().find(|s| s.is_none()) {
            Some(slot) => {
                *slot = Some(Holding { dev, owner });
                true
            }
            None => false,
        }
    })
}

/// Give `dev` back, whoever holds it.
pub fn release(dev: &'static Device) {
    with_owners(|t| {
        for slot in t.iter_mut() {
            if slot.as_ref().is_some_and(|h| core::ptr::eq(h.dev, dev)) {
                *slot = None;
            }
        }
    })
}

/// Give back everything thread `id` holds: the scheduler calls this
/// when a thread exits or is killed.
pub fn release_thread(id: ThreadId) {
    with_owners(|t| {
        for slot in t.iter_mut() {
            if slot.as_ref().is_some_and(|h| h.owner.thread == id) {
                *slot = None;
            }
        }
    })
}

/// Who holds `dev`, if anyone.
pub fn owner(dev: &Device) -> Option<Owner> {
    with_owners(|t| t.iter().flatten().find(|h| core::ptr::eq(h.dev, dev)).map(|h| h.owner))
}

// ---- what has a filesystem on it -------------------------------------------
//
// A device can be busy in a second way that has nothing to do with the
// owner table: something mounted a filesystem on it. That table lives
// in the platform crate, because it is made of volumes, and the
// commands that must not run over a live filesystem are spread wider
// still: `mkfs` is the platform's, but a board's own bench command
// that erases a sector to time the erase is the board's, and a board
// crate cannot see the platform (the dependency runs the other way).
//
// So the question is asked here, where every one of them can reach:
// the platform publishes how to answer it, and anything holding a
// `&Device` can ask before it destroys something.

/// The longest mount path [`storage_on`] reports.
pub const MOUNT_PATH_MAX: usize = 24;

/// What a storage device is holding, for a command about to destroy
/// some of it.
///
/// The three cases want different answers, which is why this is not a
/// bool. `mkfs` exists to replace a filesystem, so it minds only
/// whether one is live. A bench command that erases a sector to time
/// the erase minds any filesystem at all: a volume nobody has mounted
/// still owns every block on the device, and the sector it is about to
/// destroy is one of them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Storage {
    /// Probed, and nothing a filesystem recognises is there. Safe to
    /// erase.
    Blank,
    /// A filesystem is on it, and nothing has it open.
    Formatted,
    /// A mounted filesystem. The path is in the caller's buffer, this
    /// many bytes of it.
    Mounted(usize),
}

/// Answers [`storage_on`]. Returning [`Storage::Formatted`] when the
/// question cannot be answered is the right way to fail: the cost of
/// refusing a blank device is a puzzled user, and the cost of the
/// opposite is somebody's filesystem.
pub type StorageLookup = fn(&Device, &mut [u8; MOUNT_PATH_MAX]) -> Storage;

static STORAGE_LOOKUP: AtomicHook<StorageLookup> = AtomicHook::new();

/// Publish how to answer [`storage_on`]. The platform installs this
/// once at bring-up; an image with no filesystem layer installs
/// nothing, and every device reads as blank, which is what it is.
pub fn set_storage_lookup(f: StorageLookup) {
    STORAGE_LOOKUP.set(f);
}

/// What `dev` is holding.
///
/// Ask before erasing, programming or formatting: a command that would
/// have destroyed a filesystem can then say so, instead of being found
/// out afterwards.
///
/// The lookup takes the mount table's lock and may read the device, so
/// this must not be called while holding that lock or from interrupt
/// context.
pub fn storage_on(dev: &Device, out: &mut [u8; MOUNT_PATH_MAX]) -> Storage {
    match STORAGE_LOOKUP.get() {
        Some(f) => f(dev, out),
        None => Storage::Blank,
    }
}

/// Where `dev` is mounted, when it is. A convenience over
/// [`storage_on`] for the callers that mind only about a live mount.
pub fn mounted_at<'a>(dev: &Device, out: &'a mut [u8; MOUNT_PATH_MAX]) -> Option<&'a str> {
    match storage_on(dev, out) {
        Storage::Mounted(n) => core::str::from_utf8(out.get(..n)?).ok(),
        _ => None,
    }
}
