//! A FAT16 formatter, nothing more: MBR, boot sector, FATs, empty
//! root. Geometry is computed from the device's real size (the old
//! version stamped a fixed 64 MiB whatever the media was, and baked
//! demo files in because nothing could write to a live volume; file
//! creation is [`crate::FileWriter`]'s job now).
//!
//! Every sector the reader or writer will ever trust is written
//! explicitly (both FATs and the whole root zeroed), so stale bytes
//! from the device's past cannot leak into the fresh volume.

use thyra_hal::BlockDevice;

use crate::FsError;

const RESERVED: u32 = 1;
const NUM_FATS: u32 = 2;
const ROOT_ENTRIES: u32 = 512;
const ROOT_SECTORS: u32 = ROOT_ENTRIES * 32 / 512;

/// Format `dev` (`total_blocks` 512-byte sectors) as one FAT16
/// partition. Destroys everything the device held.
pub fn mkfs<D: BlockDevice>(dev: &mut D, total_blocks: u32) -> Result<(), FsError> {
    // Partition start: the customary 1 MiB alignment on media big
    // enough to shrug it off, 64 KiB on small NOR parts where a
    // megabyte is a quarter of the chip.
    let part_lba = if total_blocks >= 262_144 { 2048 } else { 128 };
    if total_blocks <= part_lba {
        return Err(FsError::Unsupported("media too small"));
    }
    let mut part_sectors = total_blocks - part_lba;

    // Smallest cluster that keeps the count under FAT16's roof; media
    // beyond what 32 KiB clusters can map gets a capped partition
    // rather than a misdeclared one.
    let mut spc = 1u32;
    while part_sectors / spc > 65_524 && spc < 64 {
        spc *= 2;
    }
    part_sectors = part_sectors.min(65_524 * spc);

    // FAT size and cluster count depend on each other; two passes
    // settle it (the second can only shrink the FAT).
    let mut fat_sectors = 1u32;
    for _ in 0..2 {
        let data = part_sectors - RESERVED - NUM_FATS * fat_sectors - ROOT_SECTORS;
        let clusters = data / spc;
        fat_sectors = ((clusters + 2) * 2).div_ceil(512);
    }
    let clusters =
        (part_sectors - RESERVED - NUM_FATS * fat_sectors - ROOT_SECTORS) / spc;
    if clusters < 4085 {
        return Err(FsError::Unsupported("media too small for FAT16"));
    }

    let mut s = [0u8; 512];

    // MBR: one partition entry, type 0x06 (FAT16), unbootable.
    s[446 + 4] = 0x06;
    s[446 + 8..446 + 12].copy_from_slice(&part_lba.to_le_bytes());
    s[446 + 12..446 + 16].copy_from_slice(&part_sectors.to_le_bytes());
    s[510] = 0x55;
    s[511] = 0xAA;
    dev.write_block(0, &s)?;

    // Boot sector.
    s = [0u8; 512];
    s[0..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
    s[3..11].copy_from_slice(b"THYRAOS ");
    s[11..13].copy_from_slice(&512u16.to_le_bytes());
    s[13] = spc as u8;
    s[14..16].copy_from_slice(&(RESERVED as u16).to_le_bytes());
    s[16] = NUM_FATS as u8;
    s[17..19].copy_from_slice(&(ROOT_ENTRIES as u16).to_le_bytes());
    if part_sectors < 65_536 {
        s[19..21].copy_from_slice(&(part_sectors as u16).to_le_bytes());
    } else {
        s[32..36].copy_from_slice(&part_sectors.to_le_bytes());
    }
    s[21] = 0xF8; // media: fixed disk
    s[22..24].copy_from_slice(&(fat_sectors as u16).to_le_bytes());
    s[38] = 0x29; // extended boot signature: label + fstype follow
    s[39..43].copy_from_slice(&0x7A17_05C1u32.to_le_bytes()); // volume id
    s[43..54].copy_from_slice(b"THYRAOS    ");
    s[54..62].copy_from_slice(b"FAT16   ");
    s[510] = 0x55;
    s[511] = 0xAA;
    dev.write_block(part_lba, &s)?;

    // Both FATs, zeroed except the two reserved head entries.
    let fat_start = part_lba + RESERVED;
    for copy in 0..NUM_FATS {
        for i in 0..fat_sectors {
            s = [0u8; 512];
            if i == 0 {
                s[0..4].copy_from_slice(&[0xF8, 0xFF, 0xFF, 0xFF]);
            }
            dev.write_block(fat_start + copy * fat_sectors + i, &s)?;
        }
    }

    // Empty root directory.
    s = [0u8; 512];
    let root_start = fat_start + NUM_FATS * fat_sectors;
    for i in 0..ROOT_SECTORS {
        dev.write_block(root_start + i, &s)?;
    }
    Ok(())
}
