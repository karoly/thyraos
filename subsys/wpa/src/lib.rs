//! A minimal WPA2-PSK (CCMP) host supplicant: enough to complete the
//! 4-way handshake for a station whose WiFi firmware associates but
//! does not run its own supplicant (e.g. the BCM4339's stock STA
//! firmware). No allocation, no floating point.
//!
//! The crypto (SHA-1, HMAC-SHA1, PBKDF2, the 802.11i PRF, AES-128 and
//! RFC 3394 key unwrap) lives in [`sha1`] and [`aes`] and is verified
//! against published test vectors. This module adds the key hierarchy
//! (PMK, PTK) and the [`Supplicant`] state machine over EAPOL-Key
//! frames.

#![no_std]

pub mod aes;
pub mod sha1;

use sha1::{hmac_sha1, pbkdf2_sha1, prf};

/// The pairwise keys derived for one association.
#[derive(Clone, Copy, Default)]
pub struct Ptk {
    /// Key Confirmation Key: MICs the handshake frames.
    pub kck: [u8; 16],
    /// Key Encryption Key: unwraps the GTK in message 3.
    pub kek: [u8; 16],
    /// Temporal Key: the CCMP data key installed into the hardware.
    pub tk: [u8; 16],
}

/// The RSN information element a WPA2-PSK/CCMP station asserts. The
/// association request and EAPOL message 2 must both carry EXACTLY
/// these bytes, or the AP rejects the handshake (reason 17). The
/// driver sets it as the assoc IE (`wpaie`) and the supplicant repeats
/// it in M2, from this single source.
pub const RSN_IE: [u8; 22] = [
    0x30, 0x14, 0x01, 0x00, // elem id, len, version
    0x00, 0x0f, 0xac, 0x04, // group cipher: CCMP
    0x01, 0x00, 0x00, 0x0f, 0xac, 0x04, // 1 pairwise: CCMP
    0x01, 0x00, 0x00, 0x0f, 0xac, 0x02, // 1 akm: PSK
    0x00, 0x00, // RSN capabilities
];

/// Passphrase + SSID to the 256-bit PMK (PBKDF2-HMAC-SHA1, 4096
/// iterations, per IEEE 802.11i).
pub fn pmk(passphrase: &[u8], ssid: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2_sha1(passphrase, ssid, 4096, &mut out);
    out
}

/// Derive the PTK: PRF-384 over the PMK with the two MACs and two
/// nonces in IEEE Min||Max order. Verified against the "Harkonen"
/// reference vector.
pub fn derive_ptk(pmk: &[u8; 32], aa: &[u8; 6], spa: &[u8; 6], anonce: &[u8; 32], snonce: &[u8; 32]) -> Ptk {
    let mut b = [0u8; 76];
    let (minm, maxm) = if spa < aa { (spa, aa) } else { (aa, spa) };
    let (minn, maxn) = if anonce < snonce { (anonce, snonce) } else { (snonce, anonce) };
    b[0..6].copy_from_slice(minm);
    b[6..12].copy_from_slice(maxm);
    b[12..44].copy_from_slice(minn);
    b[44..76].copy_from_slice(maxn);
    let mut out = [0u8; 48];
    prf(pmk, b"Pairwise key expansion", &b, &mut out);
    let mut ptk = Ptk::default();
    ptk.kck.copy_from_slice(&out[0..16]);
    ptk.kek.copy_from_slice(&out[16..32]);
    ptk.tk.copy_from_slice(&out[32..48]);
    ptk
}

/// The EAPOL-Key MIC for WPA2/CCMP (key descriptor version 2):
/// HMAC-SHA1 over the whole 802.1X frame with the MIC field zeroed,
/// truncated to 16 bytes. `frame` must already have its MIC field
/// (at [`MIC_OFF`]..[`MIC_OFF`]+16) set to zero.
pub fn eapol_mic(kck: &[u8; 16], frame: &[u8]) -> [u8; 16] {
    let full = hmac_sha1(kck, frame);
    let mut mic = [0u8; 16];
    mic.copy_from_slice(&full[..16]);
    mic
}

// ---- EAPOL-Key frame layout (802.1X header + key descriptor) ---------------
// 0  : 802.1X version (we send 1)
// 1  : 802.1X type (3 = EAPOL-Key)
// 2  : 802.1X body length (u16 BE)
// 4  : descriptor type (2 = RSN)
// 5  : key info (u16 BE)
// 7  : key length (u16 BE)
// 9  : replay counter (8)
// 17 : key nonce (32)
// 49 : key IV (16)
// 65 : key RSC (8)
// 73 : key ID / reserved (8)
// 81 : key MIC (16)
// 97 : key data length (u16 BE)
// 99 : key data (variable)
pub const HDR_LEN: usize = 99;
const INFO_OFF: usize = 5;
const REPLAY_OFF: usize = 9;
const NONCE_OFF: usize = 17;
pub const MIC_OFF: usize = 81;
const DATALEN_OFF: usize = 97;
const DATA_OFF: usize = 99;

// Key Information bits.
const KI_PAIRWISE: u16 = 1 << 3;
const KI_ACK: u16 = 1 << 7;
const KI_MIC: u16 = 1 << 8;
const KI_SECURE: u16 = 1 << 9;
const KI_ENCRYPTED: u16 = 1 << 12;

fn be16(b: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([b[off], b[off + 1]])
}

/// What a processed message tells the caller to do next.
pub enum Step<'a> {
    /// Send this many bytes (a reply frame written into the caller's
    /// buffer), no keys yet.
    Reply(usize),
    /// The handshake completed: send the final reply of `len` bytes,
    /// then install these keys.
    Done { reply_len: usize, ptk: Ptk, gtk: &'a [u8], gtk_id: u8 },
    /// Not an EAPOL-Key frame we handle, or a MIC/parse failure.
    Ignore,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    GotM1,
    Done,
}

/// A one-association WPA2-PSK supplicant. Feed it EAPOL-Key frames
/// received from the AP; it returns the frames to send back and, on
/// success, the keys to install.
pub struct Supplicant {
    pmk: [u8; 32],
    aa: [u8; 6],  // authenticator (AP) MAC
    spa: [u8; 6], // supplicant (our) MAC
    snonce: [u8; 32],
    ptk: Ptk,
    state: State,
    gtk: [u8; 32],
    gtk_len: usize,
    gtk_id: u8,
}

impl Supplicant {
    /// `snonce` must be a fresh random nonce for this association.
    pub fn new(pmk: [u8; 32], aa: [u8; 6], spa: [u8; 6], snonce: [u8; 32]) -> Self {
        Self {
            pmk,
            aa,
            spa,
            snonce,
            ptk: Ptk::default(),
            state: State::Idle,
            gtk: [0; 32],
            gtk_len: 0,
            gtk_id: 0,
        }
    }

    /// Process one received EAPOL-Key frame (`rx`), writing any reply
    /// into `tx`. `tx` must be at least 200 bytes.
    pub fn on_frame<'a>(&'a mut self, rx: &[u8], tx: &mut [u8]) -> Step<'a> {
        if rx.len() < HDR_LEN || rx[1] != 0x03 {
            return Step::Ignore;
        }
        let info = be16(rx, INFO_OFF);
        // We only handle pairwise-key messages of the handshake.
        if info & KI_PAIRWISE == 0 {
            return Step::Ignore;
        }
        let has_mic = info & KI_MIC != 0;
        let ack = info & KI_ACK != 0;

        // Message 1: ACK set, MIC clear. Carries ANonce; we reply M2.
        if ack && !has_mic {
            let mut anonce = [0u8; 32];
            anonce.copy_from_slice(&rx[NONCE_OFF..NONCE_OFF + 32]);
            self.ptk = derive_ptk(&self.pmk, &self.aa, &self.spa, &anonce, &self.snonce);
            self.state = State::GotM1;
            let n = self.build_m2(rx, tx);
            return Step::Reply(n);
        }

        // Message 3: ACK + MIC + (usually) Install/Secure/Encrypted.
        // Verify the MIC, unwrap the GTK, reply M4, hand back keys.
        if ack && has_mic && self.state == State::GotM1 {
            if !self.verify_mic(rx) {
                return Step::Ignore;
            }
            if info & KI_ENCRYPTED != 0 && !self.extract_gtk(rx) {
                return Step::Ignore;
            }
            self.state = State::Done;
            let n = self.build_m4(rx, tx);
            return Step::Done {
                reply_len: n,
                ptk: self.ptk,
                gtk: &self.gtk[..self.gtk_len],
                gtk_id: self.gtk_id,
            };
        }

        Step::Ignore
    }

    fn build_m2(&self, m1: &[u8], tx: &mut [u8]) -> usize {
        let data_len = RSN_IE.len();
        let total = DATA_OFF + data_len;
        tx[..total].fill(0);
        tx[0] = 1; // 802.1X version
        tx[1] = 3; // EAPOL-Key
        let body = (total - 4) as u16;
        tx[2..4].copy_from_slice(&body.to_be_bytes());
        tx[4] = 2; // RSN descriptor
        let info = KI_PAIRWISE | KI_MIC | 2; // version 2 (AES/SHA1)
        tx[INFO_OFF..INFO_OFF + 2].copy_from_slice(&info.to_be_bytes());
        // Key length 0 in M2. Replay counter echoes M1.
        tx[REPLAY_OFF..REPLAY_OFF + 8].copy_from_slice(&m1[REPLAY_OFF..REPLAY_OFF + 8]);
        tx[NONCE_OFF..NONCE_OFF + 32].copy_from_slice(&self.snonce);
        tx[DATALEN_OFF..DATALEN_OFF + 2].copy_from_slice(&(data_len as u16).to_be_bytes());
        tx[DATA_OFF..total].copy_from_slice(&RSN_IE);
        // MIC over the whole frame with the MIC field zeroed.
        let mic = eapol_mic(&self.ptk.kck, &tx[..total]);
        tx[MIC_OFF..MIC_OFF + 16].copy_from_slice(&mic);
        total
    }

    fn build_m4(&self, m3: &[u8], tx: &mut [u8]) -> usize {
        let total = DATA_OFF; // no key data
        tx[..total].fill(0);
        tx[0] = 1;
        tx[1] = 3;
        let body = (total - 4) as u16;
        tx[2..4].copy_from_slice(&body.to_be_bytes());
        tx[4] = 2;
        let info = KI_PAIRWISE | KI_MIC | KI_SECURE | 2;
        tx[INFO_OFF..INFO_OFF + 2].copy_from_slice(&info.to_be_bytes());
        tx[REPLAY_OFF..REPLAY_OFF + 8].copy_from_slice(&m3[REPLAY_OFF..REPLAY_OFF + 8]);
        tx[DATALEN_OFF..DATALEN_OFF + 2].copy_from_slice(&0u16.to_be_bytes());
        let mic = eapol_mic(&self.ptk.kck, &tx[..total]);
        tx[MIC_OFF..MIC_OFF + 16].copy_from_slice(&mic);
        total
    }

    fn verify_mic(&self, frame: &[u8]) -> bool {
        let mut copy = [0u8; 256];
        if frame.len() > copy.len() {
            return false;
        }
        copy[..frame.len()].copy_from_slice(frame);
        let mut claimed = [0u8; 16];
        claimed.copy_from_slice(&frame[MIC_OFF..MIC_OFF + 16]);
        copy[MIC_OFF..MIC_OFF + 16].fill(0);
        let ours = eapol_mic(&self.ptk.kck, &copy[..frame.len()]);
        ours == claimed
    }

    /// Decrypt message 3's key data (AES key unwrap with the KEK) and
    /// pull the GTK out of its KDE.
    fn extract_gtk(&mut self, m3: &[u8]) -> bool {
        let dlen = be16(m3, DATALEN_OFF) as usize;
        if dlen < 16 || DATA_OFF + dlen > m3.len() || dlen % 8 != 0 {
            return false;
        }
        let mut plain = [0u8; 256];
        if dlen - 8 > plain.len() {
            return false;
        }
        if !aes::aes_key_unwrap(&self.ptk.kek, &m3[DATA_OFF..DATA_OFF + dlen], &mut plain) {
            return false;
        }
        let plen = dlen - 8;
        // Walk KDEs: 0xDD, len, OUI(3)=00-0F-AC, data type, data.
        let mut i = 0;
        while i + 2 <= plen {
            let id = plain[i];
            let len = plain[i + 1] as usize;
            if id == 0xdd && len >= 4 && i + 2 + len <= plen {
                let body = &plain[i + 2..i + 2 + len];
                if body[..3] == [0x00, 0x0f, 0xac] && body[3] == 0x01 {
                    // GTK KDE: keyid in low 2 bits of byte 4, GTK after 6.
                    self.gtk_id = body[4] & 0x03;
                    let gtk = &body[6..];
                    let n = gtk.len().min(self.gtk.len());
                    self.gtk[..n].copy_from_slice(&gtk[..n]);
                    self.gtk_len = n;
                    return true;
                }
            }
            if len == 0 {
                break;
            }
            i += 2 + len;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    fn unhex(s: &str) -> std::vec::Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn harkonen_pmk_and_ptk() {
        let k = pmk(b"12345678", b"Harkonen");
        assert_eq!(
            k.to_vec(),
            unhex("ee51883793a6f68e9615fe73c80a3aa6f2dd0ea537bce627b929183cc6e57925")
        );
        let aa: [u8; 6] = unhex("00146c7e4080").try_into().unwrap();
        let spa: [u8; 6] = unhex("001346fe320c").try_into().unwrap();
        let anonce: [u8; 32] =
            unhex("225854b0444de3af06d1492b852984f04cf6274c0e3218b8681756864db7a055").try_into().unwrap();
        let snonce: [u8; 32] =
            unhex("59168bc3a5df18d71efb6423f340088dab9e1ba2bbc58659e07b3764b0de8570").try_into().unwrap();
        let ptk = derive_ptk(&k, &aa, &spa, &anonce, &snonce);
        assert_eq!(ptk.kck.to_vec(), unhex("ea0e404633c802450302868ccaa749de"));
        assert_eq!(ptk.kek.to_vec(), unhex("5cba5abcb267e2de1d5e21e57accd507"));
    }

    // Build a synthetic M1 (ANonce, ACK, no MIC), run the supplicant,
    // and confirm the M2 it returns carries our SNonce and a MIC that
    // re-verifies under the derived KCK.
    #[test]
    fn m1_to_m2_roundtrip() {
        let k = pmk(b"12345678", b"Harkonen");
        let aa: [u8; 6] = unhex("00146c7e4080").try_into().unwrap();
        let spa: [u8; 6] = unhex("001346fe320c").try_into().unwrap();
        let anonce: [u8; 32] =
            unhex("225854b0444de3af06d1492b852984f04cf6274c0e3218b8681756864db7a055").try_into().unwrap();
        let snonce: [u8; 32] =
            unhex("59168bc3a5df18d71efb6423f340088dab9e1ba2bbc58659e07b3764b0de8570").try_into().unwrap();

        let mut m1 = [0u8; HDR_LEN];
        m1[1] = 3;
        let info = KI_PAIRWISE | KI_ACK | 2;
        m1[INFO_OFF..INFO_OFF + 2].copy_from_slice(&info.to_be_bytes());
        m1[NONCE_OFF..NONCE_OFF + 32].copy_from_slice(&anonce);

        let mut sup = Supplicant::new(k, aa, spa, snonce);
        let mut tx = [0u8; 200];
        let n = match sup.on_frame(&m1, &mut tx) {
            Step::Reply(n) => n,
            _ => panic!("M1 should produce an M2 reply"),
        };
        // M2 carries our SNonce.
        assert_eq!(&tx[NONCE_OFF..NONCE_OFF + 32], &snonce);
        // Its MIC re-verifies under the KCK we derive independently.
        let ptk = derive_ptk(&k, &aa, &spa, &anonce, &snonce);
        let mut check = tx[..n].to_vec();
        let mut claimed = [0u8; 16];
        claimed.copy_from_slice(&check[MIC_OFF..MIC_OFF + 16]);
        check[MIC_OFF..MIC_OFF + 16].fill(0);
        assert_eq!(eapol_mic(&ptk.kck, &check), claimed);
    }
}
