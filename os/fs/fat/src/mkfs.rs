//! A formatter: MBR, boot region, FATs, empty root. FAT16 on media up
//! to 2 GiB, FAT32 to 32 GiB, exFAT above, geometry computed from the
//! device's real size; any of the three on request. File creation is
//! [`crate::FileWriter`]'s job.
//!
//! Every sector the reader or writer will ever trust is written
//! explicitly (both FATs and the whole root zeroed), so stale bytes
//! from the device's past cannot leak into the fresh volume. A FAT32
//! volume also gets the FSInfo sector and the backup boot sector at
//! sector 6, which the reader here never needs but other operating
//! systems' checkers expect. FSInfo starts exact and the writer keeps
//! it so.

use thyra_hal::BlockDevice;

use crate::{FsError, Kind};

const NUM_FATS: u32 = 2;
const RESERVED16: u32 = 1;
const RESERVED32: u32 = 32;
const ROOT_ENTRIES16: u32 = 512;
const ROOT_SECTORS16: u32 = ROOT_ENTRIES16 * 32 / 512;
const VOLUME_ID: u32 = 0x7A17_05C1;

/// Format `dev` (`total_blocks` 512-byte sectors) as one partition of
/// the kind its size calls for: FAT16 to 2 GiB, FAT32 to 32 GiB, exFAT
/// above (the SD card association's own rule for SDXC). Destroys
/// everything the device held. Returns the kind written.
pub fn mkfs<D: BlockDevice>(dev: &mut D, total_blocks: u32) -> Result<Kind, FsError> {
    mkfs_with(dev, total_blocks, None, 0)
}

/// Format as a named kind, whatever the size (within each format's
/// own limits). A user who wants FAT32 on a 64 GB card for an old
/// camera, or exFAT on a small one for files over 4 GiB, says so.
pub fn mkfs_as<D: BlockDevice>(
    dev: &mut D,
    total_blocks: u32,
    kind: Kind,
) -> Result<Kind, FsError> {
    mkfs_with(dev, total_blocks, Some(kind), 0)
}

/// The real formatter: an explicit `kind` or one chosen by size, and
/// the first `reserved` sectors left untouched. Some
/// media carry a bootloader in front of the first partition (the pico's
/// eMMC holds U-Boot from LBA 2), and formatting over it bricks the
/// board. The partition starts at whichever is later, the customary
/// alignment or the end of that reserve.
pub fn mkfs_with<D: BlockDevice>(
    dev: &mut D,
    total_blocks: u32,
    kind: Option<Kind>,
    reserved: u32,
) -> Result<Kind, FsError> {
    let (mut part_lba, _) = partition(total_blocks)?;
    if reserved > part_lba {
        part_lba = reserved;
    }
    if total_blocks <= part_lba {
        return Err(FsError::Unsupported("media too small"));
    }
    let part_sectors = total_blocks - part_lba;
    let kind = kind.unwrap_or(if part_sectors >= 67_108_864 {
        Kind::ExFat
    } else if part_sectors / 64 > 65_524 {
        // FAT16 as long as 32 KiB clusters keep the count under its
        // roof (2 GiB); past that, FAT32 rather than a capped partition.
        Kind::Fat32
    } else {
        Kind::Fat16
    });
    match kind {
        Kind::Fat16 => fat16(dev, part_lba, part_sectors),
        Kind::Fat32 => fat32(dev, part_lba, part_sectors),
        Kind::ExFat => exfat(dev, part_lba, part_sectors),
        Kind::LittleFs => Err(FsError::Unsupported(
            "littlefs is formatted through a flash device",
        )),
    }
}

/// Partition start and length: the customary 1 MiB alignment on media
/// big enough to shrug it off, 64 KiB on small NOR parts where a
/// megabyte is a quarter of the chip.
fn partition(total_blocks: u32) -> Result<(u32, u32), FsError> {
    let part_lba = if total_blocks >= 262_144 { 2048 } else { 128 };
    if total_blocks <= part_lba {
        return Err(FsError::Unsupported("media too small"));
    }
    Ok((part_lba, total_blocks - part_lba))
}

fn fat16<D: BlockDevice>(dev: &mut D, part_lba: u32, part_sectors: u32) -> Result<Kind, FsError> {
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
    Ok(Kind::Fat16)
}

fn fat32<D: BlockDevice>(dev: &mut D, part_lba: u32, part_sectors: u32) -> Result<Kind, FsError> {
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
    Ok(Kind::Fat32)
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
fn write_mbr<D: BlockDevice>(
    dev: &mut D,
    kind: u8,
    part_lba: u32,
    part_sectors: u32,
) -> Result<(), FsError> {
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

/// The rotate-and-add checksum exFAT uses for its boot region and its
/// up-case table (32-bit).
fn sum32(sum: u32, byte: u8) -> u32 {
    (sum >> 1 | sum << 31).wrapping_add(byte as u32)
}

fn exfat<D: BlockDevice>(dev: &mut D, part_lba: u32, part_sectors: u32) -> Result<Kind, FsError> {
    // Cluster size: 32 KiB, 128 KiB from 32 GiB on (the SDXC shape).
    let spc_shift: u32 = if part_sectors >= 67_108_864 { 8 } else { 6 };
    let spc = 1u32 << spc_shift;
    let fat_offset = if part_sectors >= 262_144 {
        2048u32
    } else {
        128
    };
    // FAT length and cluster count depend on each other through the
    // cluster-aligned heap start; iterate to the fixed point.
    let mut fat_len = 1u32;
    let (heap, clusters) = loop {
        let heap = (fat_offset + fat_len).div_ceil(spc) * spc;
        if heap >= part_sectors {
            return Err(FsError::Unsupported("media too small for exFAT"));
        }
        let clusters = (part_sectors - heap) >> spc_shift;
        let need = ((clusters as u64 + 2) * 4).div_ceil(512) as u32;
        if need <= fat_len {
            break (heap, clusters);
        }
        fat_len = need;
    };
    if clusters < 4 {
        return Err(FsError::Unsupported("media too small for exFAT"));
    }
    // The heap's first clusters: bitmap, up-case table, root.
    let cluster_bytes = 512u64 << spc_shift;
    let bitmap_bytes = (clusters as u64).div_ceil(8);
    let bitmap_clusters = bitmap_bytes.div_ceil(cluster_bytes) as u32;
    let upcase_bytes = UPCASE_TABLE_BYTES as u64;
    let upcase_clusters = upcase_bytes.div_ceil(cluster_bytes) as u32;
    let bitmap_first = 2u32;
    let upcase_first = bitmap_first + bitmap_clusters;
    let root_first = upcase_first + upcase_clusters;
    let used = root_first + 1 - 2;
    if used >= clusters {
        return Err(FsError::Unsupported("media too small for exFAT"));
    }
    let heap_lba = |c: u32| part_lba + heap + ((c - 2) << spc_shift);

    write_mbr(dev, 0x07, part_lba, part_sectors)?;

    // Main boot sector.
    let mut s = [0u8; 512];
    s[0..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
    s[3..11].copy_from_slice(b"EXFAT   ");
    s[64..72].copy_from_slice(&(part_lba as u64).to_le_bytes());
    s[72..80].copy_from_slice(&(part_sectors as u64).to_le_bytes());
    s[80..84].copy_from_slice(&fat_offset.to_le_bytes());
    s[84..88].copy_from_slice(&fat_len.to_le_bytes());
    s[88..92].copy_from_slice(&heap.to_le_bytes());
    s[92..96].copy_from_slice(&clusters.to_le_bytes());
    s[96..100].copy_from_slice(&root_first.to_le_bytes());
    s[100..104].copy_from_slice(&VOLUME_ID.to_le_bytes());
    s[104..106].copy_from_slice(&0x0100u16.to_le_bytes()); // revision 1.00
    s[108] = 9; // 512-byte sectors
    s[109] = spc_shift as u8;
    s[110] = 1; // one FAT
    s[111] = 0x80;
    s[112] = ((used as u64 * 100) / clusters as u64) as u8;
    s[510] = 0x55;
    s[511] = 0xAA;
    let boot = s;
    // Checksum over the eleven boot sectors, skipping VolumeFlags and
    // PercentInUse, which a mounted volume changes at will.
    let mut sum = 0u32;
    for (i, b) in boot.iter().enumerate() {
        if i == 106 || i == 107 || i == 112 {
            continue;
        }
        sum = sum32(sum, *b);
    }
    let mut ext = [0u8; 512];
    ext[508..512].copy_from_slice(&[0x00, 0x00, 0x55, 0xAA]); // extended boot signature
    for _ in 1..=8 {
        for b in ext.iter() {
            sum = sum32(sum, *b);
        }
    }
    let zero = [0u8; 512];
    for _ in 9..=10 {
        for b in zero.iter() {
            sum = sum32(sum, *b);
        }
    }
    let mut ck = [0u8; 512];
    for k in 0..128 {
        ck[k * 4..k * 4 + 4].copy_from_slice(&sum.to_le_bytes());
    }
    // Main region at 0, backup at 12.
    for base in [part_lba, part_lba + 12] {
        dev.write_block(base, &boot)?;
        for i in 1..=8 {
            dev.write_block(base + i, &ext)?;
        }
        dev.write_block(base + 9, &zero)?; // OEM parameters: none
        dev.write_block(base + 10, &zero)?;
        dev.write_block(base + 11, &ck)?;
    }
    // The rest of the space before the FAT, explicit zeros.
    for i in 24..fat_offset {
        dev.write_block(part_lba + i, &zero)?;
    }

    // The FAT: media, reserved, then chains for the bitmap, the table
    // and the root (contiguous, each closed with end of chain).
    let fat_start = part_lba + fat_offset;
    let mut entries = [0u32; 128];
    let mut written_sectors = 0u32;
    let chain_end = |first: u32, count: u32, c: u32| -> u32 {
        if c + 1 < first + count {
            c + 1
        } else {
            0xFFFF_FFFF
        }
    };
    for i in 0..fat_len {
        let mut s = [0u8; 512];
        for k in 0..128u32 {
            let c = i * 128 + k;
            let v = if c == 0 {
                0xFFFF_FFF8
            } else if c == 1 {
                0xFFFF_FFFF
            } else if c < upcase_first {
                chain_end(bitmap_first, bitmap_clusters, c)
            } else if c < root_first {
                chain_end(upcase_first, upcase_clusters, c)
            } else if c == root_first {
                0xFFFF_FFFF
            } else {
                0
            };
            entries[k as usize] = v;
            s[k as usize * 4..k as usize * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        dev.write_block(fat_start + i, &s)?;
        written_sectors += 1;
    }
    let _ = (entries, written_sectors);

    // The bitmap: clusters 2..=root used, the rest free.
    let bitmap_sectors = bitmap_clusters << spc_shift;
    for i in 0..bitmap_sectors {
        let mut s = [0u8; 512];
        for (k, b) in s.iter_mut().enumerate() {
            let first_bit = (i as u64 * 512 + k as u64) * 8;
            let mut v = 0u8;
            for bit in 0..8 {
                if first_bit + bit < used as u64 {
                    v |= 1 << bit;
                }
            }
            *b = v;
        }
        dev.write_block(heap_lba(bitmap_first) + i, &s)?;
    }

    // The up-case table: the mandatory ASCII range spelled out, then
    // one identity run for everything else.
    let mut table = [0u8; UPCASE_TABLE_BYTES];
    for c in 0..128u16 {
        let up = if (b'a' as u16..=b'z' as u16).contains(&c) {
            c - 32
        } else {
            c
        };
        table[c as usize * 2..c as usize * 2 + 2].copy_from_slice(&up.to_le_bytes());
    }
    table[256..258].copy_from_slice(&0xFFFFu16.to_le_bytes());
    table[258..260].copy_from_slice(&0xFF80u16.to_le_bytes()); // 65408 identity entries
    let mut tsum = 0u32;
    for b in table.iter() {
        tsum = sum32(tsum, *b);
    }
    let upcase_sectors = upcase_clusters << spc_shift;
    for i in 0..upcase_sectors {
        let mut s = [0u8; 512];
        let off = i as usize * 512;
        if off < table.len() {
            let n = (table.len() - off).min(512);
            s[..n].copy_from_slice(&table[off..off + n]);
        }
        dev.write_block(heap_lba(upcase_first) + i, &s)?;
    }

    // The root directory: label, bitmap, up-case table, end marker.
    let mut root = [0u8; 512];
    root[0] = 0x83; // volume label
    root[1] = 7;
    for (i, ch) in b"THYRAOS".iter().enumerate() {
        root[2 + 2 * i..4 + 2 * i].copy_from_slice(&(*ch as u16).to_le_bytes());
    }
    root[32] = 0x81; // allocation bitmap
    root[32 + 20..32 + 24].copy_from_slice(&bitmap_first.to_le_bytes());
    root[32 + 24..32 + 32].copy_from_slice(&bitmap_bytes.to_le_bytes());
    root[64] = 0x82; // up-case table
    root[64 + 4..64 + 8].copy_from_slice(&tsum.to_le_bytes());
    root[64 + 20..64 + 24].copy_from_slice(&upcase_first.to_le_bytes());
    root[64 + 24..64 + 32].copy_from_slice(&upcase_bytes.to_le_bytes());
    dev.write_block(heap_lba(root_first), &root)?;
    for i in 1..spc {
        dev.write_block(heap_lba(root_first) + i, &zero)?;
    }
    Ok(Kind::ExFat)
}

/// 128 explicit entries plus one compressed identity run.
const UPCASE_TABLE_BYTES: usize = 128 * 2 + 4;
