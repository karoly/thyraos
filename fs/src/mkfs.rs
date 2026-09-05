//! A FAT formatter: MBR, boot sector, FATs, empty root. FAT16 on
//! media up to 2 GiB, FAT32 above it, geometry computed from the
//! device's real size. File creation is [`crate::FileWriter`]'s job.
//!
//! Every sector the reader or writer will ever trust is written
//! explicitly (both FATs and the whole root zeroed), so stale bytes
//! from the device's past cannot leak into the fresh volume. A FAT32
//! volume also gets the FSInfo sector and the backup boot sector at
//! sector 6, which the reader here never needs but other operating
//! systems' checkers expect. FSInfo starts exact and the writer keeps
//! it so.

use thyra_hal::BlockDevice;

use crate::{FatKind, FsError};

const NUM_FATS: u32 = 2;
const RESERVED16: u32 = 1;
const RESERVED32: u32 = 32;
const ROOT_ENTRIES16: u32 = 512;
const ROOT_SECTORS16: u32 = ROOT_ENTRIES16 * 32 / 512;
const VOLUME_ID: u32 = 0x7A17_05C1;

/// Format `dev` (`total_blocks` 512-byte sectors) as one FAT16 or
/// FAT32 partition, whichever the size calls for. Destroys everything
/// the device held. Returns the kind written.
pub fn mkfs<D: BlockDevice>(dev: &mut D, total_blocks: u32) -> Result<FatKind, FsError> {
    // Partition start: the customary 1 MiB alignment on media big
    // enough to shrug it off, 64 KiB on small NOR parts where a
    // megabyte is a quarter of the chip.
    let part_lba = if total_blocks >= 262_144 { 2048 } else { 128 };
    if total_blocks <= part_lba {
        return Err(FsError::Unsupported("media too small"));
    }
    let part_sectors = total_blocks - part_lba;
    // FAT16 as long as 32 KiB clusters keep the count under its roof
    // (2 GiB); past that, FAT32 rather than a capped partition.
    if part_sectors / 64 > 65_524 {
        fat32(dev, part_lba, part_sectors)
    } else {
        fat16(dev, part_lba, part_sectors)
    }
}

fn fat16<D: BlockDevice>(dev: &mut D, part_lba: u32, part_sectors: u32) -> Result<FatKind, FsError> {
    // Smallest cluster that keeps the count under FAT16's roof.
    let mut spc = 1u32;
    while part_sectors / spc > 65_524 && spc < 64 {
        spc *= 2;
    }
    let fat_sectors = fat_size(part_sectors - RESERVED16 - ROOT_SECTORS16, spc, 2);
    let clusters = (part_sectors - RESERVED16 - NUM_FATS * fat_sectors - ROOT_SECTORS16) / spc;
    if clusters < 4085 {
        return Err(FsError::Unsupported("media too small for FAT16"));
    }

    write_mbr(dev, 0x06, part_lba, part_sectors)?;

    let mut s = [0u8; 512];
    bpb_common(&mut s, spc, RESERVED16, ROOT_ENTRIES16, part_sectors);
    s[22..24].copy_from_slice(&(fat_sectors as u16).to_le_bytes());
    s[38] = 0x29; // extended boot signature: label + fstype follow
    s[39..43].copy_from_slice(&VOLUME_ID.to_le_bytes());
    s[43..54].copy_from_slice(b"THYRAOS    ");
    s[54..62].copy_from_slice(b"FAT16   ");
    s[510] = 0x55;
    s[511] = 0xAA;
    dev.write_block(part_lba, &s)?;

    // Both FATs, zeroed except the two reserved head entries.
    let fat_start = part_lba + RESERVED16;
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
    for i in 0..ROOT_SECTORS16 {
        dev.write_block(root_start + i, &s)?;
    }
    Ok(FatKind::Fat16)
}

fn fat32<D: BlockDevice>(dev: &mut D, part_lba: u32, part_sectors: u32) -> Result<FatKind, FsError> {
    // Cluster size by volume size, the specification's own table:
    // 4 KiB to 8 GiB, 8 KiB to 16 GiB, 16 KiB to 32 GiB, 32 KiB beyond.
    let spc: u32 = match part_sectors {
        s if s <= 16_777_216 => 8,
        s if s <= 33_554_432 => 16,
        s if s <= 67_108_864 => 32,
        _ => 64,
    };
    let fat_sectors = fat_size(part_sectors - RESERVED32, spc, 4);
    let clusters = (part_sectors - RESERVED32 - NUM_FATS * fat_sectors) / spc;
    if clusters < 65_525 {
        return Err(FsError::Unsupported("media too small for FAT32"));
    }

    write_mbr(dev, 0x0C, part_lba, part_sectors)?; // FAT32 LBA

    let mut s = [0u8; 512];
    bpb_common(&mut s, spc, RESERVED32, 0, part_sectors);
    s[36..40].copy_from_slice(&fat_sectors.to_le_bytes());
    s[44..48].copy_from_slice(&2u32.to_le_bytes()); // root directory cluster
    s[48..50].copy_from_slice(&1u16.to_le_bytes()); // FSInfo sector
    s[50..52].copy_from_slice(&6u16.to_le_bytes()); // backup boot sector
    s[66] = 0x29;
    s[67..71].copy_from_slice(&VOLUME_ID.to_le_bytes());
    s[71..82].copy_from_slice(b"THYRAOS    ");
    s[82..90].copy_from_slice(b"FAT32   ");
    s[510] = 0x55;
    s[511] = 0xAA;
    dev.write_block(part_lba, &s)?;
    dev.write_block(part_lba + 6, &s)?;

    // FSInfo: signatures, the exact free count (everything but the root
    // cluster) and the next-free hint just past it; the writer keeps
    // both current from here on.
    s = [0u8; 512];
    s[0..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
    s[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
    s[488..492].copy_from_slice(&(clusters - 1).to_le_bytes());
    s[492..496].copy_from_slice(&3u32.to_le_bytes());
    s[510] = 0x55;
    s[511] = 0xAA;
    dev.write_block(part_lba + 1, &s)?;
    dev.write_block(part_lba + 7, &s)?;
    // The rest of the reserved area, explicit zeros.
    s = [0u8; 512];
    for i in 2..RESERVED32 {
        if i != 6 && i != 7 {
            dev.write_block(part_lba + i, &s)?;
        }
    }

    // Both FATs: media byte, end-of-chain for entry 1, and the root
    // directory as a one-cluster chain at 2.
    let fat_start = part_lba + RESERVED32;
    for copy in 0..NUM_FATS {
        for i in 0..fat_sectors {
            s = [0u8; 512];
            if i == 0 {
                s[0..4].copy_from_slice(&0x0FFF_FFF8u32.to_le_bytes());
                s[4..8].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
                s[8..12].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
            }
            dev.write_block(fat_start + copy * fat_sectors + i, &s)?;
        }
    }
    // Empty root directory: cluster 2, zeroed.
    s = [0u8; 512];
    let data_start = fat_start + NUM_FATS * fat_sectors;
    for i in 0..spc {
        dev.write_block(data_start + i, &s)?;
    }
    Ok(FatKind::Fat32)
}

/// Sectors per FAT for `avail` sectors shared between the FATs and the
/// data area, `entry` bytes per FAT entry. The FAT's size and the
/// cluster count depend on each other; iterate to the fixed point
/// where the FAT holds an entry for every cluster the data area has
/// (plus the two reserved). Stopping one pass early leaves the last
/// clusters without an entry, which a checker flags and the writer
/// would allocate into thin air.
fn fat_size(avail: u32, spc: u32, entry: u32) -> u32 {
    let mut fat = 1u32;
    loop {
        let clusters = (avail - NUM_FATS * fat) / spc;
        let need = ((clusters + 2) * entry).div_ceil(512);
        if need <= fat {
            return fat;
        }
        fat = need;
    }
}

/// MBR: one partition entry of `kind`, unbootable.
fn write_mbr<D: BlockDevice>(dev: &mut D, kind: u8, part_lba: u32, part_sectors: u32) -> Result<(), FsError> {
    let mut s = [0u8; 512];
    s[446 + 4] = kind;
    s[446 + 8..446 + 12].copy_from_slice(&part_lba.to_le_bytes());
    s[446 + 12..446 + 16].copy_from_slice(&part_sectors.to_le_bytes());
    s[510] = 0x55;
    s[511] = 0xAA;
    dev.write_block(0, &s)?;
    Ok(())
}

/// The BPB fields FAT16 and FAT32 share.
fn bpb_common(s: &mut [u8; 512], spc: u32, reserved: u32, root_entries: u32, part_sectors: u32) {
    s[0..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
    s[3..11].copy_from_slice(b"THYRAOS ");
    s[11..13].copy_from_slice(&512u16.to_le_bytes());
    s[13] = spc as u8;
    s[14..16].copy_from_slice(&(reserved as u16).to_le_bytes());
    s[16] = NUM_FATS as u8;
    s[17..19].copy_from_slice(&(root_entries as u16).to_le_bytes());
    if part_sectors < 65_536 {
        s[19..21].copy_from_slice(&(part_sectors as u16).to_le_bytes());
    } else {
        s[32..36].copy_from_slice(&part_sectors.to_le_bytes());
    }
    s[21] = 0xF8; // media: fixed disk
}
