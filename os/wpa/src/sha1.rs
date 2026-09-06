//! SHA-1, HMAC-SHA1, PBKDF2-SHA1, and the IEEE 802.11i PRF: the crypto
//! a WPA2-PSK host supplicant needs to turn a passphrase into a PMK and
//! a handshake into session keys. `no_std`, no allocation.

/// SHA-1 over a message, streaming block by block. Digest is 20 bytes.
pub struct Sha1 {
    h: [u32; 5],
    len: u64,
    buf: [u8; 64],
    fill: usize,
}

impl Sha1 {
    pub fn new() -> Self {
        Self {
            h: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0],
            len: 0,
            buf: [0; 64],
            fill: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.len = self.len.wrapping_add(data.len() as u64);
        if self.fill > 0 {
            let take = (64 - self.fill).min(data.len());
            self.buf[self.fill..self.fill + take].copy_from_slice(&data[..take]);
            self.fill += take;
            data = &data[take..];
            if self.fill == 64 {
                let block = self.buf;
                self.block(&block);
                self.fill = 0;
            }
        }
        while data.len() >= 64 {
            let mut b = [0u8; 64];
            b.copy_from_slice(&data[..64]);
            self.block(&b);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.fill = data.len();
        }
    }

    pub fn finish(mut self) -> [u8; 20] {
        let bitlen = self.len.wrapping_mul(8);
        self.update(&[0x80]);
        while self.fill != 56 {
            self.update(&[0]);
        }
        // update() changed self.len; write the ORIGINAL bit length.
        let lenb = bitlen.to_be_bytes();
        // Bypass update()'s length accounting for the final 8 bytes.
        self.buf[56..64].copy_from_slice(&lenb);
        let block = self.buf;
        self.block(&block);
        let mut out = [0u8; 20];
        for (i, w) in self.h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        out
    }

    fn block(&mut self, b: &[u8; 64]) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b_, mut c, mut d, mut e] = self.h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b_ & c) | ((!b_) & d), 0x5A827999u32),
                20..=39 => (b_ ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b_ & c) | (b_ & d) | (c & d), 0x8F1BBCDC),
                _ => (b_ ^ c ^ d, 0xCA62C1D6),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b_.rotate_left(30);
            b_ = a;
            a = tmp;
        }
        self.h[0] = self.h[0].wrapping_add(a);
        self.h[1] = self.h[1].wrapping_add(b_);
        self.h[2] = self.h[2].wrapping_add(c);
        self.h[3] = self.h[3].wrapping_add(d);
        self.h[4] = self.h[4].wrapping_add(e);
    }
}

pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut s = Sha1::new();
    s.update(data);
    s.finish()
}

/// HMAC-SHA1(key, message).
pub fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    let mut k0 = [0u8; 64];
    if key.len() > 64 {
        k0[..20].copy_from_slice(&sha1(key));
    } else {
        k0[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k0[i];
        opad[i] ^= k0[i];
    }
    let mut inner = Sha1::new();
    inner.update(&ipad);
    inner.update(msg);
    let ihash = inner.finish();
    let mut outer = Sha1::new();
    outer.update(&opad);
    outer.update(&ihash);
    outer.finish()
}

/// PBKDF2-HMAC-SHA1, producing `out.len()` bytes (WPA PSK uses 32).
pub fn pbkdf2_sha1(passphrase: &[u8], salt: &[u8], iters: u32, out: &mut [u8]) {
    let mut block = 1u32;
    let mut pos = 0;
    while pos < out.len() {
        // U1 = PRF(P, salt || INT(block))
        let mut msg = [0u8; 64];
        let sl = salt.len();
        msg[..sl].copy_from_slice(salt);
        msg[sl..sl + 4].copy_from_slice(&block.to_be_bytes());
        let mut u = hmac_sha1(passphrase, &msg[..sl + 4]);
        let mut t = u;
        for _ in 1..iters {
            u = hmac_sha1(passphrase, &u);
            for i in 0..20 {
                t[i] ^= u[i];
            }
        }
        let take = (out.len() - pos).min(20);
        out[pos..pos + take].copy_from_slice(&t[..take]);
        pos += take;
        block += 1;
    }
}

/// The IEEE 802.11i PRF: expand a key + label + data into `out.len()`
/// bytes via counted HMAC-SHA1. Used for the PTK (PRF-384/512).
pub fn prf(key: &[u8], label: &[u8], data: &[u8], out: &mut [u8]) {
    let mut counter = 0u8;
    let mut pos = 0;
    while pos < out.len() {
        let mut m = [0u8; 128];
        let mut n = 0;
        m[n..n + label.len()].copy_from_slice(label);
        n += label.len();
        m[n] = 0;
        n += 1;
        m[n..n + data.len()].copy_from_slice(data);
        n += data.len();
        m[n] = counter;
        n += 1;
        let h = hmac_sha1(key, &m[..n]);
        let take = (out.len() - pos).min(20);
        out[pos..pos + take].copy_from_slice(&h[..take]);
        pos += take;
        counter += 1;
    }
}
