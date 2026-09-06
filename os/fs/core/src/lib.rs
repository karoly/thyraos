//! The vocabulary every filesystem in the tree shares. The FAT family
//! ([`thyra_fs`](../thyra_fs/index.html)) and littlefs (`thyra_lfs`)
//! both re-export these, so a caller names one [`FsError`], one
//! [`Entry`] and one [`Kind`] whichever format answers, and neither
//! filesystem crate depends on the other to get them.

#![no_std]

use thyra_hal::BusError;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FsError {
    Io(BusError),
    /// No boot sector, superblock or partition where one was expected.
    NoFilesystem,
    /// Recognized but out of scope (FAT12, an exotic sector size, a
    /// littlefs major version this crate does not read).
    Unsupported(&'static str),
    NotFound,
    NotADirectory,
    IsADirectory,
    /// A structure pointed outside the volume (a corrupt FAT chain, a
    /// littlefs pair that will not parse).
    Corrupt,
    /// No free space, or no room left in a fixed-size directory.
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
    /// The flash-native log format the `thyra-lfs` crate speaks.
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

/// Longest name a filesystem here reproduces (FAT's own limit is 255
/// UTF-16 units; non-ASCII units print as '?').
pub const NAME_MAX: usize = 64;

/// One directory entry as handed to a `list` callback.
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

    /// True when `wanted` matches the display name or the 8.3 alias,
    /// case-insensitively.
    pub fn matches(&self, wanted: &str) -> bool {
        if self.name().eq_ignore_ascii_case(wanted) {
            return true;
        }
        self.alias_len > 0
            && core::str::from_utf8(&self.alias[..self.alias_len])
                .map(|a| a.eq_ignore_ascii_case(wanted))
                .unwrap_or(false)
    }
}
