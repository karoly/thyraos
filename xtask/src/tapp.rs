//! ELF → .tapp conversion: extract the loadable blob, the bss/entry
//! facts, and the absolute-address fixups the kernel's loader applies
//! at whatever base it picks. Apps are linked at 0 with --emit-relocs;
//! PC-relative relocation kinds need no fixup and are ignored by
//! explicit whitelist; unknown kinds are an error, never a silence.

use std::collections::HashMap;

// Mirror of kernel::loader's constants.
const MAGIC: u32 = u32::from_le_bytes(*b"TAP2");
const R_WORD32: u32 = 1;
const R_MOVW: u32 = 2;
const R_MOVT: u32 = 3;
const R_WORD64: u32 = 4;
const R_MOVW_A32: u32 = 5;
const R_MOVT_A32: u32 = 6;

const EM_ARM: u16 = 40;
const EM_AARCH64: u16 = 183;
const EM_RISCV: u16 = 243;

struct Section {
    stype: u32,
    flags: u64,
    addr: u64,
    offset: u64,
    size: u64,
    link: u32,
    info: u32,
}

fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn u64le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

pub fn convert(elf: &[u8], stack_len: u32, api_version: u32) -> Result<Vec<u8>, String> {
    if elf.len() < 64 || &elf[..4] != b"\x7fELF" {
        return Err("not an ELF".into());
    }
    let is64 = elf[4] == 2;
    if elf[5] != 1 {
        return Err("big-endian ELF unsupported".into());
    }
    let machine = u16le(elf, 18);
    let (shoff, shentsize, shnum) = if is64 {
        (u64le(elf, 40) as usize, u16le(elf, 58) as usize, u16le(elf, 60) as usize)
    } else {
        (u32le(elf, 32) as usize, u16le(elf, 46) as usize, u16le(elf, 48) as usize)
    };

    let mut sections = Vec::new();
    for i in 0..shnum {
        let s = shoff + i * shentsize;
        sections.push(if is64 {
            Section {
                stype: u32le(elf, s + 4),
                flags: u64le(elf, s + 8),
                addr: u64le(elf, s + 16),
                offset: u64le(elf, s + 24),
                size: u64le(elf, s + 32),
                link: u32le(elf, s + 40),
                info: u32le(elf, s + 44),
            }
        } else {
            Section {
                stype: u32le(elf, s + 4),
                flags: u32le(elf, s + 8) as u64,
                addr: u32le(elf, s + 12) as u64,
                offset: u32le(elf, s + 16) as u64,
                size: u32le(elf, s + 20) as u64,
                link: u32le(elf, s + 24),
                info: u32le(elf, s + 28),
            }
        });
    }

    // The blob: every allocated PROGBITS byte, placed at its address.
    const SHF_ALLOC: u64 = 2;
    let mut blob_end = 0u64;
    let mut bss_end = 0u64;
    for s in &sections {
        if s.flags & SHF_ALLOC == 0 {
            continue;
        }
        match s.stype {
            1 => blob_end = blob_end.max(s.addr + s.size), // PROGBITS
            8 => bss_end = bss_end.max(s.addr + s.size),   // NOBITS
            _ => {}
        }
    }
    let mut blob = vec![0u8; blob_end as usize];
    for s in &sections {
        if s.stype == 1 && s.flags & SHF_ALLOC != 0 && s.size > 0 {
            blob[s.addr as usize..(s.addr + s.size) as usize]
                .copy_from_slice(&elf[s.offset as usize..(s.offset + s.size) as usize]);
        }
    }
    let bss_len = bss_end.saturating_sub(blob_end) as u32;

    // Symbols (for the entry point and MOVW/MOVT targets).
    let mut symbols: Vec<(u64, u32)> = Vec::new(); // (value, name offset)
    let mut strtab: &[u8] = &[];
    for s in &sections {
        if s.stype == 2 {
            let ent = if is64 { 24 } else { 16 };
            for e in (0..s.size as usize).step_by(ent) {
                let o = s.offset as usize + e;
                if is64 {
                    symbols.push((u64le(elf, o + 8), u32le(elf, o)));
                } else {
                    symbols.push((u32le(elf, o + 4) as u64, u32le(elf, o)));
                }
            }
            let st = &sections[s.link as usize];
            strtab = &elf[st.offset as usize..(st.offset + st.size) as usize];
        }
    }
    let sym_name = |off: u32| -> &str {
        let start = off as usize;
        let end = start + strtab[start..].iter().position(|&b| b == 0).unwrap_or(0);
        std::str::from_utf8(&strtab[start..end]).unwrap_or("")
    };
    let entry = symbols
        .iter()
        .find(|(_, n)| sym_name(*n) == "app_main")
        .map(|(v, _)| *v)
        .ok_or("no app_main symbol")? as u32;
    // Apps self-describe: exporting THYRA_DAEMON marks a background
    // service (the shell will not hold the console for it).
    let daemon = symbols.iter().any(|(_, n)| sym_name(*n) == "THYRA_DAEMON");
    let flags: u32 = if daemon { 1 } else { 0 };

    // Relocations against allocated sections.
    let mut fixups: Vec<(u32, u32, u64)> = Vec::new();
    let ignored: &[u32] = match machine {
        // PC-relative Thumb/ARM branches and data-relative forms.
        EM_ARM => &[0, 3, 10, 24, 25, 28, 29, 30, 42, 51],
        // adrp/lo12 pairs stay correct because the loader aligns the
        // base to 4 KiB; branches are PC-relative.
        EM_AARCH64 => &[
            0, 260, 261, 262, 274, 275, 276, 277, 278, 279, 280, 282, 283, 284, 285, 286, 299,
        ],
        // auipc pairs are fully position-independent; RELAX/ALIGN are
        // linker bookkeeping.
        EM_RISCV => &[0, 16, 17, 18, 19, 20, 23, 24, 25, 43, 51],
        _ => return Err(format!("unsupported machine {machine}")),
    };
    let mut unknown: HashMap<u32, u32> = HashMap::new();

    for s in &sections {
        if s.stype != 9 && s.stype != 4 {
            continue; // REL / RELA only
        }
        let target = &sections[s.info as usize];
        if target.flags & SHF_ALLOC == 0 {
            continue;
        }
        let (ent, rela) = match (is64, s.stype) {
            (true, 4) => (24, true),
            (true, 9) => (16, false),
            (false, 4) => (12, true),
            (false, 9) => (8, false),
            _ => unreachable!(),
        };
        let _ = rela;
        for e in (0..s.size as usize).step_by(ent) {
            let o = s.offset as usize + e;
            let (offset, rtype, sym) = if is64 {
                let info = u64le(elf, o + 8);
                (u64le(elf, o) as usize, (info & 0xffff_ffff) as u32, (info >> 32) as usize)
            } else {
                let info = u32le(elf, o + 4);
                (u32le(elf, o) as usize, info & 0xff, (info >> 8) as usize)
            };
            if ignored.contains(&rtype) {
                continue;
            }
            match (machine, rtype) {
                (EM_ARM, 2) => {
                    // ABS32: the linked-in word already holds S+A.
                    fixups.push((R_WORD32, offset as u32, u32le(&blob, offset) as u64));
                }
                (EM_ARM, 47 | 48 | 43 | 44) => {
                    // MOVW/MOVT (Thumb 47/48, A32 43/44): the immediate
                    // holds only half the address; take S from the
                    // symbol and demand a zero addend, loudly.
                    let sval = symbols.get(sym).map(|(v, _)| *v).ok_or("bad sym")?;
                    let (kind, want) = match rtype {
                        47 => (R_MOVW, (sval & 0xFFFF) as u16),
                        48 => (R_MOVT, (sval >> 16) as u16),
                        43 => (R_MOVW_A32, (sval & 0xFFFF) as u16),
                        _ => (R_MOVT_A32, (sval >> 16) as u16),
                    };
                    let have = match kind {
                        R_MOVW | R_MOVT => {
                            let hw1 = u16le(&blob, offset);
                            let hw2 = u16le(&blob, offset + 2);
                            ((hw1 & 0xF) << 12)
                                | (((hw1 >> 10) & 1) << 11)
                                | (((hw2 >> 12) & 0x7) << 8)
                                | (hw2 & 0xFF)
                        }
                        _ => {
                            let insn = u32le(&blob, offset);
                            ((((insn >> 16) & 0xF) << 12) | (insn & 0xFFF)) as u16
                        }
                    };
                    if have != want {
                        return Err(format!(
                            "MOVW/MOVT with non-zero addend at {offset:#x} (have {have:#x}, sym {sval:#x})"
                        ));
                    }
                    fixups.push((kind, offset as u32, sval));
                }
                (EM_AARCH64, 257) | (EM_RISCV, 2) => {
                    // ABS64: the linked-in doubleword already holds S+A.
                    fixups.push((R_WORD64, offset as u32, u64le(&blob, offset)));
                }
                (_, t) => {
                    *unknown.entry(t).or_default() += 1;
                }
            }
        }
    }
    if !unknown.is_empty() {
        let mut kinds: Vec<_> = unknown.into_iter().collect();
        kinds.sort();
        return Err(format!("unhandled relocation kinds {kinds:?}"));
    }

    let arch = match machine {
        EM_ARM => 1u32,
        EM_AARCH64 => 2,
        EM_RISCV => 3,
        _ => unreachable!(),
    };
    let mut out = Vec::with_capacity(36 + blob.len() + fixups.len() * 16);
    for v in [
        MAGIC,
        arch,
        api_version,
        blob.len() as u32,
        bss_len,
        stack_len,
        entry,
        fixups.len() as u32,
        flags,
    ] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&blob);
    for (kind, off, value) in fixups {
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&value.to_le_bytes());
    }
    Ok(out)
}
