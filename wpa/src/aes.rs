//! AES-128 (enough for RFC 3394 AES Key Unwrap of the GTK in EAPOL
//! message 3). Textbook, no tables beyond the S-boxes; the WPA
//! handshake unwraps at most a few blocks once per association, so
//! speed is a non-issue.

const SBOX: [u8; 256] = build_sbox();
const INV_SBOX: [u8; 256] = build_inv_sbox();

const fn build_sbox() -> [u8; 256] {
    // Generated at compile time from the AES field inverse + affine map.
    let mut p: u8 = 1;
    let mut q: u8 = 1;
    let mut sbox = [0u8; 256];
    sbox[0] = 0x63;
    loop {
        // p = p * 3
        p = p ^ (p << 1) ^ (if p & 0x80 != 0 { 0x1b } else { 0 });
        // q = q / 3 (three xor-shifts)
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        let x = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4);
        sbox[p as usize] = x ^ 0x63;
        if p == 1 {
            break;
        }
    }
    sbox
}

const fn build_inv_sbox() -> [u8; 256] {
    let sbox = build_sbox();
    let mut inv = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        inv[sbox[i] as usize] = i as u8;
        i += 1;
    }
    inv
}

fn xtime(x: u8) -> u8 {
    (x << 1) ^ (if x & 0x80 != 0 { 0x1b } else { 0 })
}

fn mul(a: u8, b: u8) -> u8 {
    let mut a = a;
    let mut b = b;
    let mut p = 0u8;
    for _ in 0..8 {
        if b & 1 != 0 {
            p ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0x1b;
        }
        b >>= 1;
    }
    p
}

pub struct Aes128 {
    rk: [[u8; 16]; 11],
}

impl Aes128 {
    pub fn new(key: &[u8; 16]) -> Self {
        let mut rk = [[0u8; 16]; 11];
        rk[0].copy_from_slice(key);
        let rcon = [0x01u8, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];
        for r in 1..11 {
            let prev = rk[r - 1];
            let mut t = [prev[12], prev[13], prev[14], prev[15]];
            // RotWord + SubWord + Rcon
            t.rotate_left(1);
            for b in t.iter_mut() {
                *b = SBOX[*b as usize];
            }
            t[0] ^= rcon[r - 1];
            let mut cur = [0u8; 16];
            for i in 0..4 {
                cur[i] = prev[i] ^ t[i];
            }
            for i in 4..16 {
                cur[i] = prev[i] ^ cur[i - 4];
            }
            rk[r] = cur;
        }
        Self { rk }
    }

    pub fn decrypt_block(&self, blk: &mut [u8; 16]) {
        add_rk(blk, &self.rk[10]);
        for r in (1..10).rev() {
            inv_shift_rows(blk);
            inv_sub_bytes(blk);
            add_rk(blk, &self.rk[r]);
            inv_mix_columns(blk);
        }
        inv_shift_rows(blk);
        inv_sub_bytes(blk);
        add_rk(blk, &self.rk[0]);
    }
}

fn add_rk(s: &mut [u8; 16], rk: &[u8; 16]) {
    for i in 0..16 {
        s[i] ^= rk[i];
    }
}

fn inv_sub_bytes(s: &mut [u8; 16]) {
    for b in s.iter_mut() {
        *b = INV_SBOX[*b as usize];
    }
}

fn inv_shift_rows(s: &mut [u8; 16]) {
    // State is column-major: byte(row r, col c) = s[c*4 + r].
    let t = *s;
    for r in 1..4 {
        for c in 0..4 {
            s[c * 4 + r] = t[((c + 4 - r) % 4) * 4 + r];
        }
    }
}

fn inv_mix_columns(s: &mut [u8; 16]) {
    for c in 0..4 {
        let col = [s[c * 4], s[c * 4 + 1], s[c * 4 + 2], s[c * 4 + 3]];
        s[c * 4] = mul(col[0], 14) ^ mul(col[1], 11) ^ mul(col[2], 13) ^ mul(col[3], 9);
        s[c * 4 + 1] = mul(col[0], 9) ^ mul(col[1], 14) ^ mul(col[2], 11) ^ mul(col[3], 13);
        s[c * 4 + 2] = mul(col[0], 13) ^ mul(col[1], 9) ^ mul(col[2], 14) ^ mul(col[3], 11);
        s[c * 4 + 3] = mul(col[0], 11) ^ mul(col[1], 13) ^ mul(col[2], 9) ^ mul(col[3], 14);
    }
    let _ = xtime; // silence if unused
}

/// RFC 3394 AES Key Unwrap. `wrapped` is n+1 64-bit blocks; the
/// recovered key (n blocks) lands in `out`. Returns false if the
/// integrity check (default IV A6A6A6A6A6A6A6A6) fails.
pub fn aes_key_unwrap(kek: &[u8; 16], wrapped: &[u8], out: &mut [u8]) -> bool {
    let n = wrapped.len() / 8 - 1;
    if wrapped.len() % 8 != 0 || n == 0 || out.len() < n * 8 {
        return false;
    }
    let aes = Aes128::new(kek);
    let mut a = [0u8; 8];
    a.copy_from_slice(&wrapped[..8]);
    let mut r = [[0u8; 8]; 64];
    for i in 0..n {
        r[i].copy_from_slice(&wrapped[(i + 1) * 8..(i + 2) * 8]);
    }
    for j in (0..6).rev() {
        for i in (1..=n).rev() {
            let t = (n * j + i) as u64;
            let mut blk = [0u8; 16];
            let at = {
                let mut x = a;
                let tb = t.to_be_bytes();
                for k in 0..8 {
                    x[k] ^= tb[k];
                }
                x
            };
            blk[..8].copy_from_slice(&at);
            blk[8..].copy_from_slice(&r[i - 1]);
            aes.decrypt_block(&mut blk);
            a.copy_from_slice(&blk[..8]);
            r[i - 1].copy_from_slice(&blk[8..]);
        }
    }
    if a != [0xa6; 8] {
        return false;
    }
    for i in 0..n {
        out[i * 8..i * 8 + 8].copy_from_slice(&r[i]);
    }
    true
}
