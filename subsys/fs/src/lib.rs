//! FAT16, FAT32 and exFAT over any [`BlockDevice`], written from
//! scratch like everything else here: no allocation, no dependencies,
//! 512-byte sectors, long file names. Host-testable (`cargo test -p
//! thyra-fs`), with the images it writes judged by another operating
//! system's checker.
//!
//! One [`Volume`] type fronts both on-disk formats: `mount` reads the
//! boot sector and picks. [`mkfs`] formats FAT16, FAT32 or exFAT by
//! the size of the media.

#![cfg_attr(not(test), no_std)]

pub mod exfat;
pub mod fat;
pub mod mkfs;

use thyra_hal::{BlockDevice, BusError};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FsError {
    Io(BusError),
    /// No FAT boot sector or partition found where one was expected.
    NoFilesystem,
    /// Recognized but out of scope (FAT12, exFAT, exotic sector size).
    Unsupported(&'static str),
    NotFound,
    NotADirectory,
    IsADirectory,
    /// A cluster chain pointed outside the volume (corrupt FAT).
    Corrupt,
    /// No free cluster, or no room left in a fixed-size directory.
    Full,
    /// A directory being removed still holds entries.
    NotEmpty,
}

impl From<BusError> for FsError {
    fn from(e: BusError) -> FsError {
        FsError::Io(e)
    }
}

/// Which on-disk format a volume speaks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Fat16,
    Fat32,
    ExFat,
    /// The flash-native log format the `thyra-lfs` crate speaks; named
    /// here so formatters and mount tables have one vocabulary.
    LittleFs,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Fat16 => "FAT16",
            Kind::Fat32 => "FAT32",
            Kind::ExFat => "exFAT",
            Kind::LittleFs => "littlefs",
        }
    }
}

/// Longest name this crate reproduces (FAT's own limit is 255 UTF-16
/// units; non-ASCII units print as '?').
pub const NAME_MAX: usize = 64;

/// One directory entry as handed to [`Volume::list`] callbacks.
pub struct Entry {
    pub name: [u8; NAME_MAX],
    pub name_len: usize,
    /// The 8.3 alias when the display name is a long name (so lookups
    /// by either spelling work); empty otherwise.
    pub alias: [u8; 12],
    pub alias_len: usize,
    pub is_dir: bool,
    pub size: u32,
}

impl Entry {
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("?")
    }

    pub(crate) fn matches(&self, wanted: &str) -> bool {
        if self.name().eq_ignore_ascii_case(wanted) {
            return true;
        }
        self.alias_len > 0
            && core::str::from_utf8(&self.alias[..self.alias_len])
                .map(|a| a.eq_ignore_ascii_case(wanted))
                .unwrap_or(false)
    }
}

pub(crate) fn u16le(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

pub(crate) fn u32le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// A mounted volume of either format. Every method is the same call
/// whichever it is; a write on a format that cannot write yet reports
/// `Unsupported`.
pub enum Volume<D: BlockDevice> {
    Fat(fat::Volume<D>),
    ExFat(exfat::Volume<D>),
}

/// A file being written, matching the volume it was created on.
pub enum FileWriter {
    Fat(fat::FileWriter),
    ExFat(exfat::FileWriter),
}

impl<D: BlockDevice> Volume<D> {
    /// Mount the device: the MBR's first FAT or exFAT partition, else
    /// the whole device as one volume ("superfloppy", how cards ship
    /// less often than you'd hope). The boot sector decides the format.
    pub fn mount(mut dev: D) -> Result<Volume<D>, FsError> {
        let mut sector = [0u8; 512];
        dev.read_block(0, &mut sector)?;
        if sector[510] != 0x55 || sector[511] != 0xAA {
            return Err(FsError::NoFilesystem);
        }
        if &sector[3..11] == b"EXFAT   " {
            return Self::mount_at(dev, 0);
        }
        // An MBR and a boot sector share the 55AA signature; partition
        // entries with a known type and a sane start tell them apart.
        for entry in 0..4 {
            let e = 446 + entry * 16;
            let ptype = sector[e + 4];
            let lba = u32le(&sector, e + 8);
            if matches!(ptype, 0x01 | 0x04 | 0x06 | 0x07 | 0x0B | 0x0C | 0x0E) && lba != 0 {
                return Self::mount_at(dev, lba);
            }
        }
        Self::mount_at(dev, 0)
    }

    /// Mount the volume whose boot sector is at `lba`.
    pub fn mount_at(mut dev: D, lba: u32) -> Result<Volume<D>, FsError> {
        let mut bs = [0u8; 512];
        dev.read_block(lba, &mut bs)?;
        if &bs[3..11] == b"EXFAT   " {
            return exfat::Volume::mount_at(dev, lba).map(Volume::ExFat);
        }
        if &bs[3..11] == b"NTFS    " {
            return Err(FsError::Unsupported("NTFS"));
        }
        fat::Volume::mount_at(dev, lba).map(Volume::Fat)
    }

    /// Give the device back (a test remounts it).
    pub fn into_device(self) -> D {
        match self {
            Volume::Fat(v) => v.into_device(),
            Volume::ExFat(v) => v.into_device(),
        }
    }

    pub fn kind(&self) -> Kind {
        match self {
            Volume::Fat(v) => match v.kind() {
                fat::FatKind::Fat16 => Kind::Fat16,
                fat::FatKind::Fat32 => Kind::Fat32,
            },
            Volume::ExFat(_) => Kind::ExFat,
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Volume::Fat(v) => v.label(),
            Volume::ExFat(v) => v.label(),
        }
    }

    pub fn cluster_bytes(&self) -> u32 {
        match self {
            Volume::Fat(v) => v.cluster_bytes(),
            Volume::ExFat(v) => v.cluster_bytes(),
        }
    }

    pub fn list(&mut self, path: &str, f: impl FnMut(&Entry)) -> Result<(), FsError> {
        match self {
            Volume::Fat(v) => v.list(path, f),
            Volume::ExFat(v) => v.list(path, f),
        }
    }

    pub fn read_with(&mut self, path: &str, f: impl FnMut(&[u8]) -> bool) -> Result<u32, FsError> {
        match self {
            Volume::Fat(v) => v.read_with(path, f),
            Volume::ExFat(v) => v.read_with(path, f),
        }
    }

    pub fn create(&mut self, path: &str) -> Result<FileWriter, FsError> {
        match self {
            Volume::Fat(v) => v.create(path).map(FileWriter::Fat),
            Volume::ExFat(v) => v.create(path).map(FileWriter::ExFat),
        }
    }

    pub fn remove(&mut self, path: &str) -> Result<(), FsError> {
        match self {
            Volume::Fat(v) => v.remove(path),
            Volume::ExFat(v) => v.remove(path),
        }
    }

    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), FsError> {
        match self {
            Volume::Fat(v) => v.rename(from, to),
            Volume::ExFat(v) => v.rename(from, to),
        }
    }

    pub fn mkdir(&mut self, path: &str) -> Result<(), FsError> {
        match self {
            Volume::Fat(v) => v.mkdir(path),
            Volume::ExFat(v) => v.mkdir(path),
        }
    }

    pub fn rmdir(&mut self, path: &str) -> Result<(), FsError> {
        match self {
            Volume::Fat(v) => v.rmdir(path),
            Volume::ExFat(v) => v.rmdir(path),
        }
    }

    /// Copy a file within this volume.
    pub fn copy(&mut self, from: &str, to: &str) -> Result<u32, FsError> {
        match self {
            Volume::Fat(v) => v.copy(from, to),
            Volume::ExFat(v) => v.copy(from, to),
        }
    }

    /// Create `path` holding exactly `data`; returns the byte count.
    pub fn write_all(&mut self, path: &str, data: &[u8]) -> Result<u32, FsError> {
        let mut w = self.create(path)?;
        w.write(self, data)?;
        w.finish(self)
    }

    /// Copy `from` on `src` into `to` on this volume, streaming sector
    /// by sector, so two volumes on two devices never need a buffer
    /// the size of the file between them. Formats may differ.
    pub fn copy_from<S: BlockDevice>(&mut self, src: &mut Volume<S>, from: &str, to: &str) -> Result<u32, FsError> {
        let mut w = self.create(to)?;
        let mut werr = None;
        src.read_with(from, |chunk| match w.write(self, chunk) {
            Ok(()) => true,
            Err(e) => {
                werr = Some(e);
                false
            }
        })?;
        if let Some(e) = werr {
            return Err(e);
        }
        w.finish(self)
    }

    pub fn total_data_clusters(&self) -> u32 {
        match self {
            Volume::Fat(v) => v.total_data_clusters(),
            Volume::ExFat(v) => v.total_data_clusters(),
        }
    }

    pub fn free_clusters(&mut self) -> Result<u32, FsError> {
        match self {
            Volume::Fat(v) => v.free_clusters(),
            Volume::ExFat(v) => v.free_clusters(),
        }
    }

    /// Free clusters by walking the allocation structure in full.
    pub fn count_free_clusters(&mut self) -> Result<u32, FsError> {
        match self {
            Volume::Fat(v) => v.count_free_clusters(),
            Volume::ExFat(v) => v.count_free_clusters(),
        }
    }
}

impl FileWriter {
    pub fn write<D: BlockDevice>(&mut self, vol: &mut Volume<D>, data: &[u8]) -> Result<(), FsError> {
        match (self, vol) {
            (FileWriter::Fat(w), Volume::Fat(v)) => w.write(v, data),
            (FileWriter::ExFat(w), Volume::ExFat(v)) => w.write(v, data),
            _ => Err(FsError::Unsupported("writer and volume differ")),
        }
    }

    /// Flush the tail and publish the entry; returns the byte count.
    pub fn finish<D: BlockDevice>(self, vol: &mut Volume<D>) -> Result<u32, FsError> {
        match (self, vol) {
            (FileWriter::Fat(w), Volume::Fat(v)) => w.finish(v),
            (FileWriter::ExFat(w), Volume::ExFat(v)) => w.finish(v),
            _ => Err(FsError::Unsupported("writer and volume differ")),
        }
    }
}

#[cfg(test)]
mod tests;
