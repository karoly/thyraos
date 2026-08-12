//! BCM43xx WLAN control: SDPCM bus framing and the BCDC command
//! protocol, spoken over SDIO function 2 once the firmware runs.
//!
//! Wire format per the vendor lineage: every F2 transfer is a frame of
//! a 4-byte hardware header (length, ~length), an 8-byte software
//! header (sequence, channel, next length, data offset, flow control,
//! credit window), then the channel payload. Channel 0 carries BCDC
//! commands (16-byte header: cmd, len, flags, status), channel 1
//! carries events as 802.3 frames with Broadcom's 0x886c ethertype,
//! channel 2 carries data frames. F2 itself is a frame FIFO: all
//! transfers address the fixed backplane offset with the 4-byte access
//! flag, and one frame may be moved in several CMD53 chunks.

use super::{Backplane, Cores};
use crate::imx7::usdhc::SdError;

// SDPCM geometry.
const HWHDR: usize = 4;
const SWHDR: usize = 8;
pub const HDR: usize = HWHDR + SWHDR;
const F2_ADDR: u32 = 0x8000; // backplane offset 0 with the 4-byte flag

// SDPCM channels.
pub const CH_CONTROL: u8 = 0;
pub const CH_EVENT: u8 = 1;
pub const CH_DATA: u8 = 2;

// BCDC command header (16 bytes on the control channel).
const BCDC_HDR: usize = 16;
const BCDC_ERROR: u32 = 0x01;
const BCDC_SET: u32 = 0x02;
const BCDC_ID_SHIFT: u32 = 16;

// WLC ioctl numbers (vendor lineage).
pub const WLC_UP: u32 = 2;
pub const WLC_SET_INFRA: u32 = 20;
pub const WLC_SET_AUTH: u32 = 22;
pub const WLC_SET_SSID: u32 = 26;
pub const WLC_SET_WSEC: u32 = 134;
pub const WLC_SET_WPA_AUTH: u32 = 165;
const WLC_GET_VAR: u32 = 262;
const WLC_SET_VAR: u32 = 263;

// SDIO device core (sdpcmd) registers, relative to the core base.
const SD_INTSTATUS: u32 = 0x020;
const SD_HOSTINTMASK: u32 = 0x024;
const SD_TOSBMAILBOX: u32 = 0x040;
const SD_TOSBMAILBOXDATA: u32 = 0x048;
const SD_TOHOSTMAILBOXDATA: u32 = 0x04c;

const I_HMB_FRAME_IND: u32 = 0x40; // SW2: frames pending (mailbox flavor)
const I_XMTDATAAVAIL: u32 = 1 << 23; // to-host frames pending (this fw's signal)
const I_HMB_HOST_INT: u32 = 0x80; // SW3: mailbox data pending
const I_HMB_SW_MASK: u32 = 0xf0;
const FRAMES_PENDING: u32 = I_HMB_FRAME_IND | I_XMTDATAAVAIL;
const SMB_INT_ACK: u32 = 0x2;
const SDPCM_PROT_VERSION: u32 = 4;
const HMB_DATA_VERSION_MASK: u32 = 0x00ff_0000;

// F1 watermark register (bytes queued before the device asserts data).
const F1_WATERMARK: u32 = 0x10008;

/// Firmware events this driver understands.
pub const E_SET_SSID: u32 = 0;
pub const E_LINK: u32 = 16;
pub const E_PSK_SUP: u32 = 46;
pub const E_ESCAN_RESULT: u32 = 69;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WlanError {
    Sd(SdError),
    /// The firmware answered a BCDC command with an error status.
    Firmware(i32),
    /// No matching response arrived in time.
    Timeout,
    /// A frame failed validation (length check, short read).
    Frame,
}

impl From<SdError> for WlanError {
    fn from(e: SdError) -> Self {
        WlanError::Sd(e)
    }
}

/// One parsed receive frame, borrowed out of the caller's buffer.
pub struct Frame {
    pub channel: u8,
    /// Payload bounds within the receive buffer.
    pub start: usize,
    pub end: usize,
}

pub struct Wlan<'a> {
    bp: Backplane<'a>,
    sdiod: u32,
    tx_seq: u8,
    /// Highest sequence the firmware allows us to send (credit).
    tx_max: u8,
    reqid: u16,
}

impl<'a> Wlan<'a> {
    pub fn new(bp: Backplane<'a>, cores: &Cores) -> Self {
        Self { bp, sdiod: cores.sdiod, tx_seq: 0, tx_max: 1, reqid: 0 }
    }

    pub fn backplane(&self) -> &Backplane<'a> {
        &self.bp
    }

    /// Open function 2 for protocol traffic: advertise our SDPCM
    /// version, enable F2 (the firmware only readies it once it is
    /// alive), unmask its frame interrupt and consume the firmware's
    /// hello from the mailbox.
    pub fn f2_up(&mut self) -> Result<(), WlanError> {
        let host = self.bp.host();
        self.bp.set_block_size(2, 512)?;
        self.bp
            .write32(self.sdiod + SD_TOSBMAILBOXDATA, SDPCM_PROT_VERSION << 16)?;
        // IOE2, then poll IOR2: the card flips it when the firmware
        // has brought the WLAN side up.
        let ioe = host.io_rw_direct(0, 0x02, None)?;
        host.io_rw_direct(0, 0x02, Some(ioe | 1 << 2))?;
        let mut ready = false;
        for _ in 0..200_000 {
            if host.io_rw_direct(0, 0x03, None)? & 1 << 2 != 0 {
                ready = true;
                break;
            }
        }
        if !ready {
            return Err(WlanError::Timeout);
        }
        self.bp
            .write32(self.sdiod + SD_HOSTINTMASK, I_HMB_SW_MASK | 0x20)?;
        host.io_rw_direct(1, F1_WATERMARK, Some(8))?;

        // The firmware announces itself via the host mailbox; read the
        // data word, acknowledge, and sanity-check the protocol version.
        let data = self.bp.read32(self.sdiod + SD_TOHOSTMAILBOXDATA)?;
        self.bp.write32(self.sdiod + SD_TOSBMAILBOX, SMB_INT_ACK)?;
        let version = (data & HMB_DATA_VERSION_MASK) >> 16;
        if version != 0 && version != SDPCM_PROT_VERSION {
            return Err(WlanError::Frame);
        }
        Ok(())
    }

    /// Send one SDPCM frame. `buf[HDR..]` must already hold the
    /// payload; this fills the headers and pushes the whole frame.
    fn send_frame(&mut self, channel: u8, buf: &mut [u8], payload_len: usize) -> Result<(), WlanError> {
        let total = HDR + payload_len;
        let padded = (total + 3) & !3;
        buf[total..padded].fill(0);
        let len16 = total as u16;
        buf[0..2].copy_from_slice(&len16.to_le_bytes());
        buf[2..4].copy_from_slice(&(!len16).to_le_bytes());
        buf[4] = self.tx_seq;
        buf[5] = channel;
        buf[6] = 0;
        buf[7] = HDR as u8;
        buf[8..12].fill(0);
        self.tx_seq = self.tx_seq.wrapping_add(1);

        let mut off = 0;
        while off < padded {
            let n = (padded - off).min(512);
            self.bp
                .host()
                .io_rw_extended(2, F2_ADDR, &mut buf[off..off + n], true)?;
            off += n;
        }
        Ok(())
    }

    /// Fetch the next pending frame into `buf`, if any. Updates the
    /// transmit credit from every header seen.
    ///
    /// Only a frame indication triggers an F2 read: pulling the F2
    /// FIFO with nothing queued desynchronizes it. Mailbox interrupts
    /// are consumed and acknowledged here instead.
    pub fn poll_frame(&mut self, buf: &mut [u8]) -> Result<Option<Frame>, WlanError> {
        let ints = self.bp.read32(self.sdiod + SD_INTSTATUS)?;
        if ints & I_HMB_HOST_INT != 0 {
            self.bp.write32(self.sdiod + SD_INTSTATUS, I_HMB_HOST_INT)?;
            let _ = self.bp.read32(self.sdiod + SD_TOHOSTMAILBOXDATA)?;
            self.bp.write32(self.sdiod + SD_TOSBMAILBOX, SMB_INT_ACK)?;
        }
        if ints & FRAMES_PENDING == 0 {
            return Ok(None);
        }
        self.bp
            .write32(self.sdiod + SD_INTSTATUS, ints & FRAMES_PENDING)?;

        // First chunk carries the headers.
        let first = 64usize;
        self.bp
            .host()
            .io_rw_extended(2, F2_ADDR, &mut buf[..first], false)?;
        let len = u16::from_le_bytes([buf[0], buf[1]]) as usize;
        let check = u16::from_le_bytes([buf[2], buf[3]]);
        if len == 0 {
            return Ok(None); // nothing pending after all
        }
        if check != !(len as u16) || len < HDR || len > buf.len() {
            return Err(WlanError::Frame);
        }
        if len > first {
            let padded = (len - first + 3) & !3;
            let mut off = first;
            let end = first + padded;
            while off < end {
                let n = (end - off).min(512);
                self.bp
                    .host()
                    .io_rw_extended(2, F2_ADDR, &mut buf[off..off + n], false)?;
                off += n;
            }
        }
        self.tx_max = buf[9]; // credit window
        let channel = buf[5] & 0xf;
        let doff = buf[7] as usize;
        if doff < HDR || doff > len {
            return Err(WlanError::Frame);
        }
        Ok(Some(Frame { channel, start: doff, end: len }))
    }

    /// One BCDC command round trip on the control channel. `data` is
    /// the command payload going in; the response payload lands back in
    /// `buf` and its length is returned. Event frames that arrive while
    /// waiting are handed to `on_event`.
    pub fn ioctl(
        &mut self,
        set: bool,
        cmd: u32,
        data: &[u8],
        buf: &mut [u8],
        mut on_event: impl FnMut(&[u8]),
    ) -> Result<usize, WlanError> {
        self.reqid = self.reqid.wrapping_add(1);
        let id = self.reqid;
        let mut flags = (id as u32) << BCDC_ID_SHIFT;
        if set {
            flags |= BCDC_SET;
        }
        let p = HDR;
        buf[p..p + 4].copy_from_slice(&cmd.to_le_bytes());
        buf[p + 4..p + 8].copy_from_slice(&(data.len() as u32).to_le_bytes());
        buf[p + 8..p + 12].copy_from_slice(&flags.to_le_bytes());
        buf[p + 12..p + 16].copy_from_slice(&0u32.to_le_bytes());
        buf[p + 16..p + 16 + data.len()].copy_from_slice(data);
        self.send_frame(CH_CONTROL, buf, BCDC_HDR + data.len())?;

        // Wait for the matching response, pumping events meanwhile.
        for _ in 0..2_000_000 {
            let got = match self.poll_frame(buf)? {
                None => continue,
                Some(f) => f,
            };
            match got.channel {
                CH_EVENT => on_event(&buf[got.start..got.end]),
                CH_CONTROL => {
                    let b = got.start;
                    if got.end - b < BCDC_HDR {
                        return Err(WlanError::Frame);
                    }
                    let rflags = u32::from_le_bytes(buf[b + 8..b + 12].try_into().unwrap());
                    if (rflags >> BCDC_ID_SHIFT) as u16 != id {
                        continue; // stale response to an older command
                    }
                    let status =
                        i32::from_le_bytes(buf[b + 12..b + 16].try_into().unwrap());
                    if rflags & BCDC_ERROR != 0 {
                        return Err(WlanError::Firmware(status));
                    }
                    let n = got.end - b - BCDC_HDR;
                    buf.copy_within(b + BCDC_HDR..b + BCDC_HDR + n, 0);
                    return Ok(n);
                }
                _ => {}
            }
        }
        Err(WlanError::Timeout)
    }

    /// Set a firmware variable ("iovar"): NUL-terminated name, then
    /// the value bytes.
    pub fn iovar_set(
        &mut self,
        name: &str,
        value: &[u8],
        buf: &mut [u8],
        on_event: impl FnMut(&[u8]),
    ) -> Result<(), WlanError> {
        let mut data = [0u8; 256];
        let n = name.len();
        data[..n].copy_from_slice(name.as_bytes());
        data[n] = 0;
        data[n + 1..n + 1 + value.len()].copy_from_slice(value);
        self.ioctl(true, WLC_SET_VAR, &data[..n + 1 + value.len()], buf, on_event)?;
        Ok(())
    }

    /// Read a firmware variable; the value lands at the start of `buf`.
    pub fn iovar_get(
        &mut self,
        name: &str,
        result_len: usize,
        buf: &mut [u8],
        on_event: impl FnMut(&[u8]),
    ) -> Result<usize, WlanError> {
        let mut data = [0u8; 256];
        let n = name.len();
        data[..n].copy_from_slice(name.as_bytes());
        data[n] = 0;
        let want = (n + 1).max(result_len);
        self.ioctl(false, WLC_GET_VAR, &data[..want], buf, on_event)
    }

    /// Bring-up diagnostics: raw interrupt status, our sequence
    /// numbers, and a forced peek at the F2 FIFO head.
    pub fn debug_snapshot(&mut self, head: &mut [u8; 16]) -> (u32, u8, u8) {
        let ints = self.bp.read32(self.sdiod + SD_INTSTATUS).unwrap_or(0xdead_beef);
        let mut tmp = [0u8; 16];
        let _ = self.bp.host().io_rw_extended(2, F2_ADDR, &mut tmp, false);
        head.copy_from_slice(&tmp);
        (ints, self.tx_seq, self.tx_max)
    }

    /// A 32-bit ioctl set, the most common shape.
    pub fn ioctl_set_u32(
        &mut self,
        cmd: u32,
        v: u32,
        buf: &mut [u8],
        on_event: impl FnMut(&[u8]),
    ) -> Result<(), WlanError> {
        self.ioctl(true, cmd, &v.to_le_bytes(), buf, on_event)?;
        Ok(())
    }
}

/// A parsed firmware event: the interesting head of the 0x886c frame.
pub struct Event {
    pub event_type: u32,
    pub status: u32,
    pub reason: u32,
    /// Offset of the event payload within the frame given to `parse`.
    pub data_start: usize,
    pub data_len: usize,
}

impl Event {
    /// Parse an event channel payload: the BCDC data header (4 bytes
    /// plus `data_offset` words of padding), then the 802.3 header
    /// (14), Broadcom's header (10: subtype, length, version, oui,
    /// usr_subtype), then the big-endian event message (48 bytes).
    pub fn parse(f: &[u8]) -> Option<Event> {
        if f.len() < 4 {
            return None;
        }
        let e = 4 + f[3] as usize * 4; // past the BCDC data header
        if f.len() < e + 14 + 10 + 48 {
            return None;
        }
        if f[e + 12] != 0x88 || f[e + 13] != 0x6c {
            return None;
        }
        if f[e + 19..e + 22] != [0x00, 0x10, 0x18] {
            return None; // not Broadcom's OUI
        }
        let m = e + 24; // event_msg start
        let be32 = |o: usize| u32::from_be_bytes(f[m + o..m + o + 4].try_into().unwrap());
        // version(2) flags(2) event_type(4) status(4) reason(4)
        // auth_type(4) datalen(4) addr(6) ifname(16) ifidx(1) bsscfg(1).
        let datalen = be32(20) as usize;
        let start = m + 48;
        Some(Event {
            event_type: be32(4),
            status: be32(8),
            reason: be32(12),
            data_start: start,
            data_len: datalen.min(f.len().saturating_sub(start)),
        })
    }
}

/// Build broadcast-escan parameters into `out`, returning the length.
/// Fields per the vendor structs: version 1, action start, then scan
/// params with all-wildcard defaults.
pub fn escan_request(sync_id: u16, out: &mut [u8]) -> usize {
    out[..64].fill(0);
    out[0..4].copy_from_slice(&1u32.to_le_bytes()); // ESCAN_REQ_VERSION
    out[4..6].copy_from_slice(&1u16.to_le_bytes()); // action: start
    out[6..8].copy_from_slice(&sync_id.to_le_bytes());
    let p = 8; // scan_params
    // ssid: len 0 (broadcast); bssid: ff:..:ff (any)
    out[p + 36..p + 42].fill(0xff);
    out[p + 42] = 2; // bss_type: any
    out[p + 43] = 0; // scan_type: active
    for field in 0..4 {
        // nprobes, active_time, passive_time, home_time: -1 = default
        let o = p + 44 + field * 4;
        out[o..o + 4].copy_from_slice(&(-1i32).to_le_bytes());
    }
    // channel_num 0: all channels; no channel list follows.
    p + 64
}

/// One scan hit pulled out of an escan-result event payload.
///
/// SSID and BSSID sit at fixed offsets near the head of the struct and
/// are decoded here. Channel and RSSI live past a variable-length
/// field this firmware's bss_info_le (version 109) places before
/// chanspec, unlike the mainline struct; decoding them reliably needs
/// that layout pinned, so they are deliberately left out rather than
/// reported wrong.
pub struct ScanHit {
    pub ssid: [u8; 32],
    pub ssid_len: usize,
    pub bssid: [u8; 6],
}

/// Parse the first BSS out of an escan result (each partial event
/// carries one). BSSID at bss_info +8, SSID_len at +18, SSID at +19,
/// confirmed by dumping the struct on the board.
pub fn parse_escan_hit(data: &[u8]) -> Option<ScanHit> {
    // escan_result_le: buflen(4) version(4) sync_id(2) bss_count(2),
    // then bss_info_le.
    if data.len() < 12 + 51 {
        return None;
    }
    let count = u16::from_le_bytes(data[10..12].try_into().unwrap());
    if count == 0 {
        return None;
    }
    let b = &data[12..];
    let mut ssid = [0u8; 32];
    let ssid_len = (b[18] as usize).min(32);
    ssid[..ssid_len].copy_from_slice(&b[19..19 + ssid_len]);
    let mut bssid = [0u8; 6];
    bssid.copy_from_slice(&b[8..14]);
    Some(ScanHit { ssid, ssid_len, bssid })
}
