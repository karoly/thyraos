//! Formatting: the root pair with the superblock, nothing else. Other
//! blocks are erased when they are first written.

use thyra_hal::Flash;

use crate::write::{Attr, Src};
use crate::{tag, Buffers, FsError, Volume, MAX_BLOCKS};

/// Format `dev` in place. Destroys everything the device held.
pub fn mkfs<F: Flash>(dev: F, bufs: &'static Buffers) -> Result<Volume<F>, FsError> {
    let block_size = dev.block_size();
    let block_count = dev.block_count().min(MAX_BLOCKS);
    if block_count < 4 || block_size < 128 {
        return Err(FsError::Unsupported("flash too small for littlefs"));
    }
    let mut v = Volume {
        dev,
        block_size,
        block_count,
        name_max: 255,
        bufs,
        cursor: 2,
        cache_block: crate::BLOCK_NULL,
        cache_off: 0,
    };
    v.used().fill(0);
    let mut sb = [0u8; 24];
    sb[0..4].copy_from_slice(&0x0002_0000u32.to_le_bytes()); // version 2.0
    sb[4..8].copy_from_slice(&block_size.to_le_bytes());
    sb[8..12].copy_from_slice(&block_count.to_le_bytes());
    sb[12..16].copy_from_slice(&255u32.to_le_bytes()); // name_max
    sb[16..20].copy_from_slice(&0x7fff_ffffu32.to_le_bytes()); // file_max
    sb[20..24].copy_from_slice(&1022u32.to_le_bytes()); // attr_max
    v.mark(0, true);
    v.mark(1, true);
    v.dev.erase(1)?;
    let mut root = v.write_fresh_root()?;
    let attrs = [
        Attr::new(tag::mk(tag::CREATE, 0, 0), Src::Bytes(&[])),
        Attr::new(tag::mk(tag::SUPERBLOCK, 0, 8), Src::Bytes(b"littlefs")),
        Attr::new(tag::mk(tag::INLINESTRUCT, 0, 24), Src::Bytes(&sb)),
    ];
    v.commit(&mut root, &attrs)?;
    Ok(v)
}
