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

use thyra_hal::SdHost;

use super::{Backplane, Cores};
use crate::sd::sdio::{self, SdioError};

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
const WLC_SET_KEY: u32 = 45;
const WLC_GET_VAR: u32 = 262;
const WLC_SET_VAR: u32 = 263;

// Security constants for a WPA2-PSK join.
const WSEC_AES: u32 = 0x0004;
const WPA2_AUTH_PSK: u32 = 0x0080;
const CRYPTO_ALGO_AES_CCM: u32 = 4;
const BRCMF_PRIMARY_KEY: u32 = 1 << 1;

/// How long the host waits for the AP to drive the 4-way handshake.
const HANDSHAKE_TIMEOUT_TICKS: u32 = 500; // 5 s at 100 Hz

// BDC (data channel) header: 4 bytes ahead of every 802.3 frame.
const BDC_HDR: usize = 4;
// BDC protocol version, carried in the flags byte's high nibble.
const BDC_PROTO_VER: u8 = 2;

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

/// How long an ioctl waits for its response before giving up. The
/// kernel ticks at 100 Hz, so this is three seconds: far beyond any
/// control-command turnaround, short enough not to strand the shell.
const RESP_TIMEOUT_TICKS: u32 = 300;

/// Firmware events this driver understands.
pub const E_SET_SSID: u32 = 0;
pub const E_LINK: u32 = 16;
pub const E_PSK_SUP: u32 = 46;
pub const E_ESCAN_RESULT: u32 = 69;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WlanError {
    Sd(SdioError),
    /// The firmware answered a BCDC command with an error status.
    Firmware(i32),
    /// No matching response arrived in time.
    Timeout,
    /// A frame failed validation (length check, short read).
    Frame,
}

impl From<SdioError> for WlanError {
    fn from(e: SdioError) -> Self {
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

pub struct Wlan<'a, H: SdHost> {
    bp: Backplane<'a, H>,
    sdiod: u32,
    tx_seq: u8,
    /// Highest sequence the firmware allows us to send (credit).
    tx_max: u8,
    reqid: u16,
}

impl<'a, H: SdHost> Wlan<'a, H> {
    pub fn new(bp: Backplane<'a, H>, cores: &Cores) -> Self {
        Self { bp, sdiod: cores.sdiod, tx_seq: 0, tx_max: 1, reqid: 0 }
    }

    pub fn backplane(&self) -> &Backplane<'a, H> {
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
        let ioe = sdio::io_rw_direct(host, 0, 0x02, None)?;
        sdio::io_rw_direct(host, 0, 0x02, Some(ioe | 1 << 2))?;
        // Wait in wall-clock rather than in poll counts, and sleep
        // between looks. Two hundred thousand back-to-back commands is
        // an unknown amount of time that depends on the bus clock, and
        // it is spent without yielding: a firmware that never readies
        // took the console down with it, which made every failed
        // attempt cost a power cycle.
        let mut ready = false;
        for _ in 0..500 {
            if sdio::io_rw_direct(host, 0, 0x03, None)? & 1 << 2 != 0 {
                ready = true;
                break;
            }
            thyra_kernel::sched::sleep_ms(10);
        }
        if !ready {
            return Err(WlanError::Timeout);
        }
        self.bp
            .write32(self.sdiod + SD_HOSTINTMASK, I_HMB_SW_MASK | 0x20)?;
        sdio::io_rw_direct(host, 1, F1_WATERMARK, Some(8))?;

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
            sdio::io_rw_extended(self.bp.host(), 2, F2_ADDR, &mut buf[off..off + n], true)?;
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
    /// Discard whatever the firmware has queued for us: an abandoned
    /// exchange (a handshake that timed out) leaves frames pending, and
    /// the next control command would take one of them for its reply.
    /// Bounded, so a firmware that never stops talking cannot hold us.
    pub fn drain(&mut self, buf: &mut [u8]) -> usize {
        let mut n = 0;
        while n < 64 {
            match self.poll_frame(buf) {
                Ok(Some(_)) => n += 1,
                _ => break,
            }
        }
        n
    }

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

        // Read the 12-byte SDPCM header first (HW len + SW header),
        // then EXACTLY the rest of the frame. Reading a fixed larger
        // chunk over-reads short frames and misaligns the F2 FIFO,
        // which desyncs every subsequent transfer (seen after the
        // handshake's small event frames: the next ioctl fails its
        // frame check).
        let first = HDR; // 12: the whole software header
        sdio::io_rw_extended(self.bp.host(), 2, F2_ADDR, &mut buf[..first], false)?;
        let len = u16::from_le_bytes([buf[0], buf[1]]) as usize;
        let check = u16::from_le_bytes([buf[2], buf[3]]);
        if len == 0 {
            return Ok(None); // nothing pending after all
        }
        if check != !(len as u16) || len < HDR || len > buf.len() {
            return Err(WlanError::Frame);
        }
        // The on-wire frame is padded to a 4-byte boundary (byte mode).
        let padded = (len + 3) & !3;
        let mut off = first;
        while off < padded {
            let n = (padded - off).min(512);
            sdio::io_rw_extended(self.bp.host(), 2, F2_ADDR, &mut buf[off..off + n], false)?;
            off += n;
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
        // Bounded by wall clock, not iteration count: a fixed spin
        // count blocks the calling (shell) thread for minutes if a
        // response never matches. Yield between polls so the rest of
        // the system keeps running while we wait.
        let start = thyra_kernel::timer::ticks();
        while thyra_kernel::timer::ticks().wrapping_sub(start) < RESP_TIMEOUT_TICKS {
            let got = match self.poll_frame(buf)? {
                None => {
                    thyra_kernel::sched::yield_now();
                    continue;
                }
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
        let _ = sdio::io_rw_extended(self.bp.host(), 2, F2_ADDR, &mut tmp, false);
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

    /// Associate with a WPA2-PSK network. This firmware has no in-chip
    /// supplicant (both sup_wpa and the wsec_pmk passphrase ioctl are
    /// UNSUPPORTED), so we set the security policy, associate, and let
    /// the firmware relay the EAPOL frames up to the host supplicant
    /// ([`Wlan::wpa2_handshake`]). On failure the tuple names the step.
    ///
    /// The config knobs are the plain WLC ioctls, not the bsscfg-scoped
    /// iovars cfg80211 uses: this 2013 FullMAC firmware answers the
    /// iovar forms UNSUPPORTED (-23).
    pub fn join_wpa2(
        &mut self,
        ssid: &[u8],
        buf: &mut [u8],
    ) -> Result<(), (&'static str, WlanError)> {
        self.ioctl_set_u32(WLC_SET_INFRA, 1, buf, |_| {})
            .map_err(|e| ("infra", e))?;
        self.ioctl_set_u32(WLC_SET_WSEC, WSEC_AES, buf, |_| {})
            .map_err(|e| ("wsec", e))?;
        self.ioctl_set_u32(WLC_SET_WPA_AUTH, WPA2_AUTH_PSK, buf, |_| {})
            .map_err(|e| ("wpa_auth", e))?;
        self.ioctl_set_u32(WLC_SET_AUTH, 0, buf, |_| {})
            .map_err(|e| ("auth", e))?; // open system (RSN does the rest)
        self.ioctl(true, WLC_UP, &[], buf, |_| {})
            .map_err(|e| ("up", e))?;
        // Provide the RSN IE for the association request so it matches
        // the one the supplicant repeats in EAPOL message 2 byte for
        // byte (else the AP rejects with reason 17). Best effort: if
        // the firmware rejects the iovar, it falls back to its own
        // auto-generated IE and we log it.
        match self.iovar_set("wpaie", &thyra_wpa::RSN_IE, buf, |_| {}) {
            Ok(()) => {}
            Err(e) => thyra_kernel::kprintln!("wifi: wpaie set: {e:?} (using fw default)"),
        }

        // Join: brcmf_join_params { ssid_le { len, ssid[32] },
        // assoc { bssid[6] (broadcast = any), chanspec_num=0 } }.
        let mut jp = [0u8; 4 + 32 + 6 + 4];
        jp[0..4].copy_from_slice(&(ssid.len() as u32).to_le_bytes());
        let n = ssid.len().min(32);
        jp[4..4 + n].copy_from_slice(&ssid[..n]);
        jp[36..42].fill(0xff); // bssid: any
        self.ioctl(true, WLC_SET_SSID, &jp, buf, |_| {})
            .map_err(|e| ("set_ssid", e))?;
        Ok(())
    }

    /// Install a CCMP key. `index` is the key id (0 for the pairwise
    /// key), `ea` the peer MAC for a pairwise key or all-zero for the
    /// group key. Builds the 164-byte wl_wsec_key and issues SET_KEY.
    pub fn set_key(
        &mut self,
        index: u32,
        key: &[u8],
        ea: &[u8; 6],
        pairwise: bool,
        buf: &mut [u8],
    ) -> Result<(), WlanError> {
        // wl_wsec_key_le: index(0) len(4) data[32](8) pad[72] algo(112)
        // flags(116) pad[12] iv_init(132) pad[4] rxiv(140) pad[8]
        // ea(156). Total 164.
        let mut k = [0u8; 164];
        k[0..4].copy_from_slice(&index.to_le_bytes());
        k[4..8].copy_from_slice(&(key.len() as u32).to_le_bytes());
        k[8..8 + key.len()].copy_from_slice(key);
        k[112..116].copy_from_slice(&CRYPTO_ALGO_AES_CCM.to_le_bytes());
        let flags: u32 = if pairwise { BRCMF_PRIMARY_KEY } else { 0 };
        k[116..120].copy_from_slice(&flags.to_le_bytes());
        k[156..162].copy_from_slice(ea);
        self.ioctl(true, WLC_SET_KEY, &k, buf, |_| {})?;
        Ok(())
    }

    /// Read our own station MAC ("cur_etheraddr").
    pub fn mac(&mut self, buf: &mut [u8]) -> Result<[u8; 6], WlanError> {
        let n = self.iovar_get("cur_etheraddr", 6, buf, |_| {})?;
        if n < 6 {
            return Err(WlanError::Frame);
        }
        let mut m = [0u8; 6];
        m.copy_from_slice(&buf[..6]);
        Ok(m)
    }

    /// Run the WPA2-PSK 4-way handshake as the host supplicant: wait
    /// for the AP's EAPOL frames on the data path, drive the
    /// [`thyra_wpa::Supplicant`], and install the resulting PTK and GTK.
    /// `pmk` is derived from the passphrase and SSID by the caller;
    /// `snonce` must be fresh random. `frames` and `tx` are scratch.
    /// Returns Ok once keys are installed (link is then usable).
    pub fn wpa2_handshake(
        &mut self,
        pmk: [u8; 32],
        snonce: [u8; 32],
        frames: &mut [u8],
        tx: &mut [u8],
    ) -> Result<(), WlanError> {
        const ETH_EAPOL: [u8; 2] = [0x88, 0x8e];
        let start = thyra_kernel::timer::ticks();
        let mut sup: Option<thyra_wpa::Supplicant> = None;
        let mut eth = [0u8; 256]; // outgoing 802.3 EAPOL frame
        let mut key_scratch = [0u8; 200];

        while thyra_kernel::timer::ticks().wrapping_sub(start) < HANDSHAKE_TIMEOUT_TICKS {
            let n = match self.data_recv(frames, tx, |_| {})? {
                Some(n) => n,
                None => {
                    thyra_kernel::sched::yield_now();
                    continue;
                }
            };
            // frames[..n] is an 802.3 frame: dst(6) src(6) type(2) body.
            if n < 14 + thyra_wpa::HDR_LEN || frames[12..14] != ETH_EAPOL {
                continue;
            }
            let mut aa = [0u8; 6]; // AP (source)
            let mut spa = [0u8; 6]; // us (dest)
            spa.copy_from_slice(&frames[0..6]);
            aa.copy_from_slice(&frames[6..12]);
            let s = sup.get_or_insert_with(|| thyra_wpa::Supplicant::new(pmk, aa, spa, snonce));

            let mut reply = [0u8; 200];
            let payload = &frames[14..n];
            match s.on_frame(payload, &mut reply) {
                thyra_wpa::Step::Ignore => continue,
                thyra_wpa::Step::Reply(len) => {
                    let r = self.send_eapol(&aa, &spa, &reply[..len], &mut eth);
                    r?;
                }
                thyra_wpa::Step::Done { reply_len, ptk, gtk, gtk_id } => {
                    self.send_eapol(&aa, &spa, &reply[..reply_len], &mut eth)?;
                    // Pairwise key (the PTK's temporal key), then group.
                    self.set_key(0, &ptk.tk, &aa, true, &mut key_scratch)?;
                    if !gtk.is_empty() {
                        self.set_key(gtk_id as u32, gtk, &[0u8; 6], false, &mut key_scratch)?;
                    }
                    return Ok(());
                }
            }
        }
        Err(WlanError::Timeout)
    }

    /// Wrap an 802.1X payload in an ethernet header and send it on the
    /// data channel.
    fn send_eapol(&mut self, aa: &[u8; 6], spa: &[u8; 6], payload: &[u8], eth: &mut [u8]) -> Result<(), WlanError> {
        eth[0..6].copy_from_slice(aa); // dst: the AP
        eth[6..12].copy_from_slice(spa); // src: us
        eth[12..14].copy_from_slice(&[0x88, 0x8e]);
        eth[14..14 + payload.len()].copy_from_slice(payload);
        let mut frame = [0u8; 256];
        self.data_send(&eth[..14 + payload.len()], &mut frame)?;
        Ok(())
    }

    /// Send one 802.3 frame on the data channel: prepend the BDC data
    /// header, then push as an SDPCM channel-2 frame. `buf` is scratch
    /// at least HDR + BDC_HDR + frame.len() long.
    pub fn data_send(&mut self, frame: &[u8], buf: &mut [u8]) -> Result<bool, WlanError> {
        let need = HDR + BDC_HDR + frame.len();
        if need > buf.len() {
            return Ok(false);
        }
        // BDC header. The flags byte MUST carry the BDC protocol
        // version (2) in its high nibble; a zero version byte makes the
        // firmware misparse the frame and it never reaches the AP
        // (this was why our EAPOL M2 was silently lost). priority 0,
        // flags2 (interface index) 0, data_offset 0.
        buf[HDR..HDR + BDC_HDR].fill(0);
        buf[HDR] = BDC_PROTO_VER << 4;
        buf[HDR + BDC_HDR..need].copy_from_slice(frame);
        self.send_frame(CH_DATA, buf, BDC_HDR + frame.len())?;
        Ok(true)
    }

    /// Poll for one received 802.3 frame; copies it into `out` (past the
    /// BDC header) and returns its length. Non-data frames (events,
    /// control) are handed to `on_event`/dropped and produce `None`.
    pub fn data_recv(
        &mut self,
        out: &mut [u8],
        scratch: &mut [u8],
        mut on_event: impl FnMut(&[u8]),
    ) -> Result<Option<usize>, WlanError> {
        let Some(f) = self.poll_frame(scratch)? else {
            return Ok(None);
        };
        match f.channel {
            CH_EVENT => {
                on_event(&scratch[f.start..f.end]);
                Ok(None)
            }
            CH_DATA => {
                // The payload begins with a BDC header; data_offset
                // counts extra 32-bit words of padding after it.
                let p = f.start;
                if f.end - p < BDC_HDR {
                    return Err(WlanError::Frame);
                }
                let pad = scratch[p + 3] as usize * 4;
                let start = p + BDC_HDR + pad;
                if start > f.end {
                    return Err(WlanError::Frame);
                }
                let n = (f.end - start).min(out.len());
                out[..n].copy_from_slice(&scratch[start..start + n]);
                Ok(Some(n))
            }
            _ => Ok(None),
        }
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
