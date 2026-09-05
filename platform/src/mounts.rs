//! The mounted volumes: `/mnt/<name>` for every block device a
//! `mount` brought in. One table, behind one lock, with the path split
//! and the borrowing rules in one place, so a command asks for "the
//! volume this path is on" (or the two a copy spans) and never learns
//! how the table is shaped.

use thyra_fs::{FsError, Volume};
use thyra_kernel::dev::{self, Block};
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

pub type Vol = Volume<RegistryDisk>;

const SLOTS: usize = 2;
const NAME_MAX: usize = 12;

struct Entry {
    name: [u8; NAME_MAX],
    len: usize,
    vol: Vol,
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
    /// caller can describe what it found.
    pub fn mount(&mut self, dev: &'static dev::Device) -> Result<&mut Vol, MountError> {
        let block = dev.block.ok_or(MountError::NotABlockDevice)?;
        if dev.name.len() > NAME_MAX {
            return Err(MountError::NameTooLong);
        }
        if self.slots.iter().flatten().any(|e| e.name() == dev.name) {
            return Err(MountError::AlreadyMounted);
        }
        let slot = self.slots.iter_mut().find(|s| s.is_none()).ok_or(MountError::TableFull)?;
        let vol = Volume::mount(RegistryDisk(block)).map_err(MountError::Fs)?;
        let mut name = [0u8; NAME_MAX];
        name[..dev.name.len()].copy_from_slice(dev.name.as_bytes());
        *slot = Some(Entry { name, len: dev.name.len(), vol });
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
