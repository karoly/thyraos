//! exFAT over any [`BlockDevice`]: the format SDXC cards ship with and
//! every desktop writes to them. Same discipline as the FAT code: no
//! allocation, one sector of buffer, long names, case-insensitive
//! lookup through the volume's own up-case table.
//!
//! What differs from FAT on disk: free space lives in an allocation
//! bitmap, not the FAT; a contiguous file may carry no FAT chain at
//! all (its stream entry says so); names are UTF-16 in secondary
//! entries behind a file entry, with a hash of the up-cased name for
//! fast rejection; the root directory holds the bitmap, the up-case
//! table and the label as entries of their own.
//!
//! Lookups up-case both sides. ASCII needs no table (the first 128
//! entries are mandatory and fixed). Anything else is looked up in the
//! compressed table on the volume, sequentially, with the last answer
//! cached; the `exfat-upcase-ram` feature decodes the whole table into
//! the volume at mount instead.

mod read;
#[cfg(test)]
mod tests;

use thyra_hal::BlockDevice;

use crate::{Entry, FsError, NAME_MAX};

pub(crate) const ENTRY_BITMAP: u8 = 0x81;
pub(crate) const ENTRY_UPCASE: u8 = 0x82;
pub(crate) const ENTRY_LABEL: u8 = 0x83;
pub(crate) const ENTRY_FILE: u8 = 0x85;
pub(crate) const ENTRY_STREAM: u8 = 0xC0;
pub(crate) const ENTRY_NAME: u8 = 0xC1;
pub(crate) const ATTR_DIR: u16 = 0x10;
pub(crate) const FLAG_NOFAT: u8 = 0x02;
/// Longest exFAT name, in UTF-16 units.
pub(crate) const NAME_UNITS: usize = 255;

/// Where a file's or directory's bytes live: the first cluster, the
/// byte length, and whether the clusters follow each other without a
/// FAT chain.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Extent {
    pub first: u32,
    pub len: u64,
    pub nofat: bool,
}

pub struct Volume<D: BlockDevice> {
    pub(crate) dev: D,
    /// Partition start, absolute (the writer's boot-sector edits).
    #[allow(dead_code)]
    pub(crate) lba: u32,
    /// The active FAT, absolute.
    pub(crate) fat_start: u32,
    /// The cluster heap, absolute; cluster 2 starts here.
    pub(crate) heap_start: u32,
    pub(crate) spc_shift: u8,
    pub(crate) cluster_count: u32,
    pub(crate) root: u32,
    pub(crate) bitmap: Extent,
    pub(crate) upcase: Extent,
    label: [u8; NAME_MAX],
    label_len: usize,
    /// Free clusters, once counted from the bitmap.
    pub(crate) free_hint: Option<u32>,
    /// The last non-ASCII up-case answer.
    upcase_cache: (u16, u16),
    #[cfg(feature = "exfat-upcase-ram")]
    upcase_ram: [u16; 65536],
}

/// Placeholder until the writer lands.
pub struct FileWriter;

pub(crate) fn u64le(b: &[u8], off: usize) -> u64 {
    let mut v = [0u8; 8];
    v.copy_from_slice(&b[off..off + 8]);
    u64::from_le_bytes(v)
}

impl<D: BlockDevice> Volume<D> {
    pub fn into_device(self) -> D {
        self.dev
    }

    pub fn label(&self) -> &str {
        core::str::from_utf8(&self.label[..self.label_len]).unwrap_or("")
    }

    pub fn cluster_bytes(&self) -> u32 {
        512u32 << self.spc_shift
    }

    pub fn total_data_clusters(&self) -> u32 {
        self.cluster_count
    }

    pub(crate) fn set_label(&mut self, name: &[u8; NAME_MAX], len: usize) {
        self.label = *name;
        self.label_len = len;
    }

    // ---- writes: the next commit ------------------------------------------

    pub fn create(&mut self, _path: &str) -> Result<FileWriter, FsError> {
        Err(FsError::Unsupported("exFAT write"))
    }
    pub fn remove(&mut self, _path: &str) -> Result<(), FsError> {
        Err(FsError::Unsupported("exFAT write"))
    }
    pub fn rename(&mut self, _from: &str, _to: &str) -> Result<(), FsError> {
        Err(FsError::Unsupported("exFAT write"))
    }
    pub fn mkdir(&mut self, _path: &str) -> Result<(), FsError> {
        Err(FsError::Unsupported("exFAT write"))
    }
    pub fn rmdir(&mut self, _path: &str) -> Result<(), FsError> {
        Err(FsError::Unsupported("exFAT write"))
    }
    pub fn copy(&mut self, _from: &str, _to: &str) -> Result<u32, FsError> {
        Err(FsError::Unsupported("exFAT write"))
    }
}

impl FileWriter {
    pub fn write<D: BlockDevice>(&mut self, _vol: &mut Volume<D>, _data: &[u8]) -> Result<(), FsError> {
        Err(FsError::Unsupported("exFAT write"))
    }
    pub fn finish<D: BlockDevice>(self, _vol: &mut Volume<D>) -> Result<u32, FsError> {
        Err(FsError::Unsupported("exFAT write"))
    }
}

/// Encode UTF-16 units into an [`Entry`]'s UTF-8 name, truncating at
/// [`NAME_MAX`] on a character boundary. Lone surrogates print as '?'.
pub(crate) fn units_to_entry_name(units: &[u16], out: &mut [u8; NAME_MAX]) -> usize {
    let mut len = 0;
    for ch in char::decode_utf16(units.iter().copied()) {
        let ch = ch.unwrap_or('?');
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        if len + s.len() > NAME_MAX {
            break;
        }
        out[len..len + s.len()].copy_from_slice(s.as_bytes());
        len += s.len();
    }
    len
}

/// A path component as UTF-16 units; `None` when it does not fit.
pub(crate) fn str_to_units(s: &str, out: &mut [u16; NAME_UNITS]) -> Option<usize> {
    let mut n = 0;
    for unit in s.encode_utf16() {
        if n == NAME_UNITS {
            return None;
        }
        out[n] = unit;
        n += 1;
    }
    Some(n)
}

impl<D: BlockDevice> Volume<D> {
    /// The [`Entry`] shape for an exFAT name: no 8.3 alias exists.
    pub(crate) fn entry_from(units: &[u16], attrs: u16, len: u64) -> Entry {
        let mut e = Entry {
            name: [0; NAME_MAX],
            name_len: 0,
            alias: [0; 12],
            alias_len: 0,
            is_dir: attrs & ATTR_DIR != 0,
            size: len.min(u32::MAX as u64) as u32,
        };
        e.name_len = units_to_entry_name(units, &mut e.name);
        e
    }
}
