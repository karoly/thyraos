//! Host tests for the pure parts of the BCM43xx driver: the NVRAM
//! blob, the escan request, and the two parsers the scan path relies on.

use super::wlan::{escan_request, parse_escan_hit, Event};
use super::{build_nvram, Backplane};
use crate::sd::scripted::ScriptedHost;
use std::vec::Vec;

#[test]
fn nvram_drops_comments_terminates_pads_and_closes_with_the_length_token() {
    let text = b"# calibration\n\nboardtype=0x0653\r\nsromrev=11\n";
    let mut out = [0xAAu8; 64];
    let n = build_nvram(text, &mut out);
    let expect = b"boardtype=0x0653\0sromrev=11\0\0\0\0\0";
    assert_eq!(&out[..expect.len()], expect, "NUL after each entry, padded to a word");
    // 32 bytes = 8 words; the token is !words in the high half, words low.
    let token = u32::from_le_bytes(out[32..36].try_into().unwrap());
    assert_eq!(token, (!8u32 << 16) | 8);
    assert_eq!(n, 36);
}

#[test]
fn the_escan_request_has_the_layout_the_firmware_expects() {
    let mut req = [0u8; 80];
    let n = escan_request(0x1234, &mut req);
    assert_eq!(n, 72);
    assert_eq!(&req[0..4], &1u32.to_le_bytes(), "ESCAN_REQ_VERSION");
    assert_eq!(&req[4..6], &1u16.to_le_bytes(), "action: start");
    assert_eq!(&req[6..8], &0x1234u16.to_le_bytes());
    assert_eq!(&req[8 + 36..8 + 42], &[0xff; 6], "bssid: any");
    assert_eq!(req[8 + 42], 2, "bss_type: any");
    assert_eq!(req[8 + 43], 0, "scan_type: active");
    for field in 0..4 {
        let o = 8 + 44 + field * 4;
        assert_eq!(&req[o..o + 4], &(-1i32).to_le_bytes(), "default nprobes/times");
    }
}

/// An event-channel payload: BCDC data header (with `pad` words of
/// padding), an 802.3 header with the 0x886c ethertype, Broadcom's
/// 10-byte header with its OUI, then the 48-byte big-endian message.
fn event_frame(pad: u8, oui: [u8; 3], event_type: u32, status: u32, data: &[u8]) -> [u8; 128] {
    let mut f = [0u8; 128];
    f[3] = pad;
    let e = 4 + pad as usize * 4;
    f[e + 12] = 0x88;
    f[e + 13] = 0x6c;
    f[e + 19..e + 22].copy_from_slice(&oui);
    let m = e + 24;
    f[m + 4..m + 8].copy_from_slice(&event_type.to_be_bytes());
    f[m + 8..m + 12].copy_from_slice(&status.to_be_bytes());
    f[m + 20..m + 24].copy_from_slice(&(data.len() as u32).to_be_bytes());
    f[m + 48..m + 48 + data.len()].copy_from_slice(data);
    f
}

#[test]
fn an_event_is_parsed_past_its_bcdc_padding_and_checked_for_the_oui() {
    let f = event_frame(1, [0x00, 0x10, 0x18], 69, 8, b"hello");
    let ev = Event::parse(&f).expect("a Broadcom event");
    assert_eq!((ev.event_type, ev.status), (69, 8));
    assert_eq!(&f[ev.data_start..ev.data_start + ev.data_len], b"hello");

    let wrong_oui = event_frame(1, [0x00, 0x00, 0x00], 69, 8, b"hello");
    assert!(Event::parse(&wrong_oui).is_none());
    assert!(Event::parse(&f[..40]).is_none(), "too short for a message");
}

#[test]
fn a_scan_hit_yields_ssid_and_bssid_from_the_fixed_offsets() {
    let mut data = [0u8; 128];
    data[10..12].copy_from_slice(&1u16.to_le_bytes()); // one BSS
    let b = 12;
    data[b + 8..b + 14].copy_from_slice(&[0xde, 0xad, 0xbe, 0xef, 0x00, 0x01]);
    data[b + 18] = 9;
    data[b + 19..b + 28].copy_from_slice(b"DracoTest");
    let hit = parse_escan_hit(&data).expect("one hit");
    assert_eq!(&hit.ssid[..hit.ssid_len], b"DracoTest");
    assert_eq!(hit.bssid, [0xde, 0xad, 0xbe, 0xef, 0x00, 0x01]);

    data[10..12].copy_from_slice(&0u16.to_le_bytes());
    assert!(parse_escan_hit(&data).is_none(), "an empty result carries no BSS");
}

/// CMD52 arguments as (write, function, address, value).
fn cmd52(arg: u32) -> (bool, u32, u32, u8) {
    (arg >> 31 != 0, arg >> 28 & 0x7, arg >> 9 & 0x1_ffff, arg as u8)
}

#[test]
fn the_backplane_moves_its_window_only_when_the_base_changes() {
    let host = ScriptedHost::new(|_, _, _| Ok(0));
    let bp = Backplane::new(&host);
    bp.read32(0x1800_0000).expect("read");
    bp.read32(0x1800_0004).expect("read in the same window");
    bp.read32(0x1800_8000).expect("read in the next window");
    let window_writes: Vec<u32> = host
        .args_of(52)
        .into_iter()
        .filter(|a| matches!(cmd52(*a), (true, 1, 0x1000a..=0x1000c, _)))
        .collect();
    assert_eq!(window_writes.len(), 6, "three window registers, written twice");
    let reads = host.transfers.borrow();
    assert_eq!(reads.len(), 3);
    for (idx, arg, _, len, _) in reads.iter() {
        assert_eq!(*idx, 53);
        assert_eq!(*len, 4);
        assert!(arg >> 9 & 0x8000 != 0, "the 4-byte access flag rides in the address");
    }
}

#[test]
fn a_block_size_that_does_not_read_back_is_an_error() {
    // The card ignores the write: every FBR byte reads as zero.
    let host = ScriptedHost::new(|_, _, _| Ok(0));
    let bp = Backplane::new(&host);
    assert!(bp.set_block_size(2, 512).is_err());
    let ok_host = ScriptedHost::new(|idx, arg, _| {
        if idx == 52 {
            let (write, _, addr, _) = cmd52(arg);
            if !write {
                return Ok(if addr == 0x210 { 0x00 } else { 0x02 }); // 512 = 0x0200
            }
        }
        Ok(0)
    });
    assert!(Backplane::new(&ok_host).set_block_size(2, 512).is_ok());
}
