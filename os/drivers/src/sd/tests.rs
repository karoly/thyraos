//! The three identification flows against a scripted host.

use super::scripted::{long, HostErr, ScriptedHost};
use super::sdio;
use super::{bits, decode_cid, Emmc, SdCard};
use std::vec;

#[test]
fn emmc_identifies_in_the_mmc_order_and_learns_sector_mode() {
    let host = ScriptedHost::new(|idx, _arg, n| match (idx, n) {
        (1, 0) => Ok(0x00FF_8080),          // busy on the first CMD1
        (1, _) => Ok(0xC0FF_8080),          // ready, sector mode
        (2, _) => Ok(0),
        _ => Ok(0x0000_0900),               // R1: ready for data, tran state
    });
    host.long.set(long((0x13u128 << 120) | (0x5132_4A35_3441u128 << 56) | (0x0BF3_AE14u128 << 16)));
    let mmc = Emmc::identify(host).expect("identify");
    assert!(mmc.sector_mode());
    assert_eq!(mmc.rca(), 1);
    let h = mmc.host();
    assert_eq!(h.indices(), [0, 1, 1, 2, 3, 7, 16], "GO_IDLE, CMD1 until ready, CID, RCA, select, blocklen");
    assert_eq!(h.args_of(3), [1 << 16], "the host assigns RCA 1");
    assert_eq!(h.args_of(16), [512]);
    assert_eq!(h.clock.get(), 25_000_000, "data clock after identification");
    assert_eq!(h.resets.get(), 1);
    let (mid, name, psn) = decode_cid(&mmc.cid());
    assert_eq!((mid, &name[..], psn), (0x13, &b"Q2J54A"[..], 0x0BF3_AE14));
}

#[test]
fn emmc_never_ready_is_not_ready_not_a_host_timeout() {
    let host = ScriptedHost::new(|idx, _, _| if idx == 1 { Ok(0x00FF_8080) } else { Ok(0) });
    assert!(matches!(Emmc::identify(host), Err(super::CardError::NotReady)));
}

#[test]
fn sd_v2_card_takes_hcs_its_published_rca_and_a_csd_v2_capacity() {
    let host = ScriptedHost::new(|idx, arg, n| match (idx, n) {
        (8, _) => Ok(0x1AA),                            // voltage echo: a v2 card
        (41, 0) => Ok(0x00FF_8000),                     // busy once
        (41, _) => Ok(0xC0FF_8000),                     // ready, CCS
        (3, _) => Ok(0xABCD_0000),                      // R6: the card's RCA
        (7, _) if arg != 0xABCD_0000 => Err(HostErr),   // select must use it
        _ => Ok(0x0000_0900),
    });
    // The scripted long response serves both CID (CMD2) and CSD (CMD9);
    // a CSD v2 with C_SIZE 7 reads as 8 * 1024 blocks.
    host.long.set(long((1u128 << 126) | (7u128 << 48)));
    let sd = SdCard::identify(host).expect("identify");
    assert_eq!(sd.rca(), 0xABCD);
    assert!(sd.block_addressed());
    assert_eq!(sd.capacity_blocks(), 8 * 1024);
    let h = sd.host();
    assert_eq!(h.indices(), [0, 8, 55, 41, 55, 41, 2, 3, 9, 7, 16]);
    assert!(h.args_of(41).iter().all(|a| a & 1 << 30 != 0), "HCS set for a v2 card");
    assert_eq!(h.args_of(9), [0xABCD_0000], "CSD asked of the published address");
}

#[test]
fn sd_v1_card_without_cmd8_uses_the_v1_capacity_formula() {
    let host = ScriptedHost::new(|idx, _, _| match idx {
        8 => Err(HostErr), // v1 cards do not answer CMD8
        41 => Ok(0x80FF_8000),
        3 => Ok(0x0001_0000),
        _ => Ok(0x0000_0900),
    });
    // CSD v1: C_SIZE [73:62] = 1, C_SIZE_MULT [49:47] = 0, READ_BL_LEN [83:80] = 9.
    host.long.set(long((1u128 << 62) | (9u128 << 80)));
    let sd = SdCard::identify(host).expect("identify");
    assert!(!sd.block_addressed());
    assert_eq!(sd.capacity_blocks(), (1 + 1) * 4 * 1, "(C_SIZE+1) * 2^(MULT+2) * BL/512");
    assert!(sd.host().args_of(41).iter().all(|a| a & 1 << 30 == 0), "no HCS for a v1 card");
}

#[test]
fn sdio_enumeration_walks_the_cis_to_the_manufacturer_tuple() {
    let host = ScriptedHost::new(|idx, arg, n| match idx {
        5 if n < 2 => Ok(0x1080_0000),        // OCR probe, then still busy
        5 => Ok(0x9080_0000),                 // ready, one function
        3 => Ok(0x0001_0000),
        7 => Ok(0),
        52 => {
            let addr = (arg >> 9) & 0x1_ffff;
            Ok((match addr {
                0x00 => 0x43,                 // CCCR revision
                0x09 => 0x00, 0x0a => 0x10, 0x0b => 0x00, // CIS at 0x1000
                0x1000 => 0x21, 0x1001 => 0x02, 0x1002 => 0x0c, 0x1003 => 0x00, // some other tuple
                0x1004 => 0x20, 0x1005 => 0x04, // CISTPL_MANFID
                0x1006 => 0xd0, 0x1007 => 0x02, 0x1008 => 0x35, 0x1009 => 0x43,
                _ => 0xff,
            }) << 0)
        }
        _ => Ok(0),
    });
    let card = sdio::enumerate(&host).expect("enumerate");
    assert_eq!((card.vendor, card.device), (0x02d0, 0x4335));
    assert_eq!(card.functions, 1);
    assert_eq!(card.rca, 1);
    assert_eq!(card.cccr_rev, 0x43);
    assert_eq!(host.indices()[..5], [5, 5, 5, 3, 7]);
}

#[test]
fn sdio_r5_error_flags_surface_as_card_status() {
    let host = ScriptedHost::new(|idx, _, _| if idx == 52 { Ok(0x0000_4300) } else { Ok(0) });
    assert_eq!(sdio::io_rw_direct(&host, 0, 0, None), Err(sdio::SdioError::CardStatus(0x43)));
}

#[test]
fn spec_bit_fields_come_out_of_the_normalised_layout() {
    let r = long((0xABu128 << 120) | (0x5u128 << 8));
    assert_eq!(bits(&r, 127, 120), 0xAB);
    assert_eq!(bits(&r, 11, 8), 5);
    assert_eq!(bits(&r, 7, 0), 0);
    let _ = vec![0u8; 1];
}
