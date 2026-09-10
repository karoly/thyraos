//! The mounted volumes: `/mnt/<name>` for every storage device a
//! `mount` brought in. One table, behind one lock, with the path split
//! and the borrowing rules in one place, so a command asks for "the
//! volume this path is on" (or the two a copy spans) and never learns
//! how the table is shaped, nor which on-disk format answers: [`Vol`]
//! is the one volume type the commands see, over a FAT family volume
//! on a block device or a littlefs volume on a flash device.

use thyra_fs::{FsError, Kind};
use thyra_kernel::dev::{self, Block, Flash};
use thyra_kernel::sync::{Mutex, MutexGuard};

/// A registry block device as a `thyra-fs` disk.
#[derive(Clone, Copy)]
pub struct RegistryDisk(pub &'static dyn Block);

impl thyra_hal::BlockDevice for RegistryDisk {
    fn read_block(&mut self, lba: u32, buf: &mut [u8; 512]) -> Result<(), thyra_hal::BusError> {
        self.0.read(lba, buf)
    }
    fn write_block(&mut self, lba: u32, buf: &[u8; 512]) -> Result<(), thyra_hal::BusError> {
        self.0.write(lba, buf)
    }
    fn blocks(&mut self) -> u32 {
        self.0.blocks()
    }
}

/// A registry flash device as a `thyra-lfs` flash.
#[derive(Clone, Copy)]
pub struct RegistryFlash(pub &'static dyn Flash);

impl thyra_hal::Flash for RegistryFlash {
    fn block_size(&self) -> u32 {
        self.0.block_size()
    }
    fn block_count(&self) -> u32 {
        self.0.block_count()
    }
    fn read(&mut self, block: u32, off: u32, buf: &mut [u8]) -> Result<(), thyra_hal::BusError> {
        self.0.read(block, off, buf)
    }
    fn program(&mut self, block: u32, off: u32, data: &[u8]) -> Result<(), thyra_hal::BusError> {
        self.0.program(block, off, data)
    }
    fn erase(&mut self, block: u32) -> Result<(), thyra_hal::BusError> {
        self.0.erase(block)
    }
}

/// One mounted volume, whichever format is under it. The operations
/// are the file commands' whole vocabulary; the FAT names for the
/// allocation unit (`cluster`) stand for a littlefs block as well.
pub enum Vol {
    Block(thyra_fs::Volume<RegistryDisk>),
    Flash(thyra_lfs::Volume<RegistryFlash>),
}

/// A file being written on a [`Vol`].
pub enum Writer {
    Block(thyra_fs::FileWriter),
    Flash(thyra_lfs::FileWriter),
}

impl Writer {
    pub fn write(&mut self, vol: &mut Vol, data: &[u8]) -> Result<(), FsError> {
        match (self, vol) {
            (Writer::Block(w), Vol::Block(v)) => w.write(v, data),
            (Writer::Flash(w), Vol::Flash(v)) => w.write(v, data),
            _ => Err(FsError::Corrupt),
        }
    }

    pub fn finish(self, vol: &mut Vol) -> Result<u32, FsError> {
        match (self, vol) {
            (Writer::Block(w), Vol::Block(v)) => w.finish(v),
            (Writer::Flash(w), Vol::Flash(v)) => w.finish(v),
            _ => Err(FsError::Corrupt),
        }
    }
}

macro_rules! either {
    ($self:expr, $v:ident => $e:expr) => {
        match $self {
            Vol::Block($v) => $e,
            Vol::Flash($v) => $e,
        }
    };
}

impl Vol {
    pub fn kind(&self) -> Kind {
        match self {
            Vol::Block(v) => v.kind(),
            Vol::Flash(_) => Kind::LittleFs,
        }
    }

    /// The volume label; littlefs has none.
    pub fn label(&self) -> &str {
        match self {
            Vol::Block(v) => v.label(),
            Vol::Flash(_) => "",
        }
    }

    /// Bytes per allocation unit: a FAT cluster or a flash block.
    pub fn cluster_bytes(&self) -> u32 {
        match self {
            Vol::Block(v) => v.cluster_bytes(),
            Vol::Flash(v) => v.block_size(),
        }
    }

    pub fn total_data_clusters(&self) -> u32 {
        match self {
            Vol::Block(v) => v.total_data_clusters(),
            Vol::Flash(v) => v.block_count(),
        }
    }

    pub fn free_clusters(&mut self) -> Result<u32, FsError> {
        match self {
            Vol::Block(v) => v.free_clusters(),
            Vol::Flash(v) => Ok(v.free_blocks()),
        }
    }

    pub fn list(&mut self, path: &str, f: impl FnMut(&thyra_fs::Entry)) -> Result<(), FsError> {
        either!(self, v => v.list(path, f))
    }

    pub fn read_with(&mut self, path: &str, f: impl FnMut(&[u8]) -> bool) -> Result<u32, FsError> {
        either!(self, v => v.read_with(path, f))
    }

    pub fn create(&mut self, path: &str) -> Result<Writer, FsError> {
        match self {
            Vol::Block(v) => v.create(path).map(Writer::Block),
            Vol::Flash(v) => v.create(path).map(Writer::Flash),
        }
    }

    pub fn write_all(&mut self, path: &str, data: &[u8]) -> Result<u32, FsError> {
        either!(self, v => v.write_all(path, data))
    }

    pub fn remove(&mut self, path: &str) -> Result<(), FsError> {
        either!(self, v => v.remove(path))
    }

    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), FsError> {
        either!(self, v => v.rename(from, to))
    }

    pub fn mkdir(&mut self, path: &str) -> Result<(), FsError> {
        either!(self, v => v.mkdir(path))
    }

    pub fn rmdir(&mut self, path: &str) -> Result<(), FsError> {
        either!(self, v => v.rmdir(path))
    }

    /// Copy within this volume.
    pub fn copy(&mut self, from: &str, to: &str) -> Result<u32, FsError> {
        either!(self, v => v.copy(from, to))
    }

    /// Copy `from` on `src` to `to` here, streaming, whatever the two
    /// formats are.
    pub fn copy_from(&mut self, src: &mut Vol, from: &str, to: &str) -> Result<u32, FsError> {
        let mut w = self.create(to)?;
        let mut failed = None;
        src.read_with(from, |chunk| match w.write(self, chunk) {
            Ok(()) => true,
            Err(e) => {
                failed = Some(e);
                false
            }
        })?;
        if let Some(e) = failed {
            return Err(e);
        }
        w.finish(self)
    }
}

const SLOTS: usize = 2;
const NAME_MAX: usize = 12;

struct Entry {
    name: [u8; NAME_MAX],
    len: usize,
    vol: Vol,
    /// The device under the volume, and the tick it was mounted: the
    /// device's owner is its mount path from then on.
    dev: &'static dev::Device,
    since: u32,
}

impl Entry {
    fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.len]).unwrap_or("?")
    }
}

pub struct Mounts {
    slots: [Option<Entry>; SLOTS],
}

static MOUNTS: Mutex<Mounts> = Mutex::new(Mounts { slots: [None, None] });

/// The littlefs buffers, one set per slot: a mount in slot `i` uses
/// `LFS_BUFFERS[i]`, and the formatter, which runs with nothing
/// mounted, uses the first.
static LFS_BUFFERS: [thyra_lfs::Buffers; SLOTS] = [thyra_lfs::Buffers::new(), thyra_lfs::Buffers::new()];

/// Buffers for a littlefs format: the set belonging to a slot nothing
/// is mounted in.
///
/// A format needs a `Buffers` of its own, and the obvious choice, the
/// first slot's, is wrong the moment formatting stops unmounting
/// everything first: a volume mounted in slot 0 is still using them.
/// `None` means every slot is taken, which is a reason to refuse
/// rather than to borrow.
pub fn format_buffers() -> Option<&'static thyra_lfs::Buffers> {
    let table = mounts();
    let i = table.slots.iter().position(|s| s.is_none())?;
    Some(&LFS_BUFFERS[i])
}

/// Answer [`thyra_kernel::dev::storage_on`]: the platform's half of the
/// seam the kernel publishes, installed once at bring-up so a board's
/// own commands can ask a question whose answer lives in a crate they
/// cannot see.
///
/// A live mount is a table lookup. "Formatted but nobody has it open"
/// is not: it means reading the device and seeing whether a superblock
/// is there.
pub fn storage_lookup(dev: &dev::Device, out: &mut [u8; dev::MOUNT_PATH_MAX]) -> dev::Storage {
    {
        let table = mounts();
        if let Some((name, _)) = table.mount_of(dev) {
            let mut n = 0;
            for part in ["/mnt/", name] {
                let room = out.len() - n;
                let take = part.len().min(room);
                out[n..n + take].copy_from_slice(&part.as_bytes()[..take]);
                n += take;
            }
            return dev::Storage::Mounted(n);
        }
    }
    // Not mounted, so ask the device itself: the same probe `mount`
    // does, minus keeping the result. It needs the buffers of a slot
    // nothing is using, and no free slot means no way to look.
    let Some(bufs) = format_buffers() else {
        return dev::Storage::Formatted;
    };
    if let Some(flash) = dev.flash {
        match thyra_lfs::Volume::mount(RegistryFlash(flash), bufs) {
            Ok(_) => return dev::Storage::Formatted,
            // Only "there is no filesystem here" clears a device. An
            // I/O error means the question went unanswered, which is
            // not the same as a no.
            Err(FsError::NoFilesystem) => {}
            Err(_) => return dev::Storage::Formatted,
        }
    }
    if let Some(block) = dev.block {
        return match thyra_fs::Volume::mount(RegistryDisk(block)) {
            Ok(_) => dev::Storage::Formatted,
            Err(FsError::NoFilesystem) => dev::Storage::Blank,
            Err(_) => dev::Storage::Formatted,
        };
    }
    dev::Storage::Blank
}

/// The table, locked. Do not call anything that locks it again from
/// inside a closure handed to it.
pub fn mounts() -> MutexGuard<'static, Mounts> {
    MOUNTS.lock()
}

#[derive(Debug)]
pub enum MountError {
    NotABlockDevice,
    AlreadyMounted,
    TableFull,
    NameTooLong,
    Fs(FsError),
}

impl Mounts {
    /// Mount `dev` at `/mnt/<dev.name>`; the volume is handed back so the
    /// caller can describe what it found. A flash device is tried as
    /// littlefs first and falls back to its block view (a NOR someone
    /// formatted FAT still mounts).
    pub fn mount(&mut self, dev: &'static dev::Device) -> Result<&mut Vol, MountError> {
        if dev.block.is_none() && dev.flash.is_none() {
            return Err(MountError::NotABlockDevice);
        }
        if dev.name.len() > NAME_MAX {
            return Err(MountError::NameTooLong);
        }
        if self.slots.iter().flatten().any(|e| e.name() == dev.name) {
            return Err(MountError::AlreadyMounted);
        }
        let i = self.slots.iter().position(|s| s.is_none()).ok_or(MountError::TableFull)?;
        // A device whose bring-up failed reports no blocks at all; a
        // file system reading "zero blocks" calls that corrupt, which
        // an empty socket or slot is not. Say it never answered.
        let absent = match (dev.flash, dev.block) {
            (Some(flash), _) => flash.block_count() == 0,
            (None, Some(block)) => block.blocks() == 0,
            (None, None) => false,
        };
        if absent {
            return Err(MountError::Fs(FsError::Io(thyra_hal::BusError::Timeout)));
        }
        let vol = match (dev.flash, dev.block) {
            (Some(flash), block) => match thyra_lfs::Volume::mount(RegistryFlash(flash), &LFS_BUFFERS[i]) {
                Ok(v) => Vol::Flash(v),
                Err(FsError::NoFilesystem) if block.is_some() => {
                    Vol::Block(thyra_fs::Volume::mount(RegistryDisk(block.expect("checked"))).map_err(MountError::Fs)?)
                }
                Err(e) => return Err(MountError::Fs(e)),
            },
            (None, Some(block)) => Vol::Block(thyra_fs::Volume::mount(RegistryDisk(block)).map_err(MountError::Fs)?),
            (None, None) => return Err(MountError::NotABlockDevice),
        };
        let mut name = [0u8; NAME_MAX];
        name[..dev.name.len()].copy_from_slice(dev.name.as_bytes());
        let slot = &mut self.slots[i];
        *slot = Some(Entry { name, len: dev.name.len(), vol, dev, since: thyra_kernel::timer::ticks() });
        Ok(&mut slot.as_mut().expect("just filled").vol)
    }

    /// Drop the mount named `name`; false when there is none.
    pub fn unmount(&mut self, name: &str) -> bool {
        match self.slots.iter_mut().find(|s| s.as_ref().is_some_and(|e| e.name() == name)) {
            Some(slot) => {
                *slot = None;
                true
            }
            None => false,
        }
    }

    /// Drop every mount (a formatter calls this: a stale mount would
    /// read the old world).
    pub fn unmount_all(&mut self) {
        self.slots = [None, None];
    }

    /// Where `dev` is mounted, and since which tick, if it is.
    pub fn mount_of(&self, dev: &dev::Device) -> Option<(&str, u32)> {
        self.slots.iter().flatten().find(|e| core::ptr::eq(e.dev, dev)).map(|e| (e.name(), e.since))
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.slots.iter().flatten().map(Entry::name)
    }

    /// Every mounted volume, by name, in mount order.
    pub fn for_each(&mut self, mut f: impl FnMut(&str, &mut Vol)) {
        for e in self.slots.iter_mut().flatten() {
            let name = e.name;
            let len = e.len;
            f(core::str::from_utf8(&name[..len]).unwrap_or("?"), &mut e.vol);
        }
    }

    /// Volume name and inner path of an `/mnt/...` path.
    pub fn split(path: &str) -> Option<(&str, &str)> {
        let rest = path.strip_prefix("/mnt/")?;
        Some(match rest.split_once('/') {
            Some((n, i)) => (n, i),
            None => (rest, ""),
        })
    }

    fn index_of(&self, name: &str) -> Option<usize> {
        self.slots.iter().position(|s| s.as_ref().is_some_and(|e| e.name() == name))
    }

    /// Run `f` on the volume `path` is on, with the path inside it.
    pub fn with<R>(&mut self, path: &str, f: impl FnOnce(&mut Vol, &str) -> R) -> Result<R, &'static str> {
        let (name, inner) = Self::split(path).ok_or("not under /mnt")?;
        let i = self.index_of(name).ok_or("no such mount (try `mount`)")?;
        Ok(f(&mut self.slots[i].as_mut().expect("indexed").vol, inner))
    }

    /// Run `f` on the two distinct volumes `src` and `dst` are on, both
    /// borrowed at once (a cross-volume copy). Names the missing side.
    pub fn with_two<R>(
        &mut self,
        src: &str,
        dst: &str,
        f: impl FnOnce(&mut Vol, &str, &mut Vol, &str) -> R,
    ) -> Result<R, &'static str> {
        let (sname, sinner) = Self::split(src).ok_or("source must be under /mnt")?;
        let (dname, dinner) = Self::split(dst).ok_or("destination must be under /mnt")?;
        let si = self.index_of(sname).ok_or("source volume is not mounted (see `mount`)")?;
        let di = self.index_of(dname).ok_or("destination volume is not mounted (see `mount`)")?;
        if si == di {
            return Err("source and destination are on the same volume");
        }
        let (lo, hi) = (si.min(di), si.max(di));
        let (a, b) = self.slots.split_at_mut(hi);
        let lo_vol = &mut a[lo].as_mut().expect("indexed").vol;
        let hi_vol = &mut b[0].as_mut().expect("indexed").vol;
        let (s, d) = if si == lo { (lo_vol, hi_vol) } else { (hi_vol, lo_vol) };
        Ok(f(s, sinner, d, dinner))
    }
}

/// Split "/mnt/<name>/rest" and run `f` on that mounted volume.
pub fn with_volume<R>(path: &str, f: impl FnOnce(&mut Vol, &str) -> R) -> Result<R, &'static str> {
    mounts().with(path, f)
}
