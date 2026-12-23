use std::io::Read;


use crate::utils;

/// Iteration count for newly created passcode records. The count is stored in the
/// record, so older records (100 000 rounds) keep verifying.
const PBKDF2_ITERATIONS: u32 = 600_000;
#[cfg(test)]
const LEGACY_PBKDF2_ITERATIONS: u32 = 100_000;

const K256: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

const SHA256_IV: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
    0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = SHA256_IV;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(((data.len() + 9 + 63) / 64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        sha256_compress(&mut h, chunk);
    }

    sha256_state_bytes(&h)
}

/// One SHA-256 compression of a 64-byte block into `h`.
fn sha256_compress(h: &mut [u32; 8], chunk: &[u8]) {
    {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K256[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
}

fn sha256_state_bytes(h: &[u32; 8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (idx, word) in h.iter().enumerate() {
        out[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// HMAC-SHA256 of a 32-byte message from the key's precomputed inner and outer states:
/// two compressions instead of four.
fn hmac_sha256_32(inner: &[u32; 8], outer: &[u32; 8], message: &[u8; 32]) -> [u8; 32] {
    // The 32 bytes follow one 64-byte pad block: 96 bytes, 768 bits.
    let mut block = [0u8; 64];
    block[..32].copy_from_slice(message);
    block[32] = 0x80;
    block[56..].copy_from_slice(&768u64.to_be_bytes());
    let mut h = *inner;
    sha256_compress(&mut h, &block);
    block[..32].copy_from_slice(&sha256_state_bytes(&h));
    let mut h = *outer;
    sha256_compress(&mut h, &block);
    sha256_state_bytes(&h)
}

/// FIPS 180-4 SHA-1 (used for SIP002 Shadowsocks HKDF-SHA1 and Telegram Layer 46+ key_hash).
pub(crate) fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(((data.len() + 9 + 63) / 64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a827999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdcu32),
                _ => (b ^ c ^ d, 0xca62c1d6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (idx, word) in h.iter().enumerate() {
        out[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub(crate) fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha1(key);
        k_block[..20].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Vec::with_capacity(64 + message.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(message);
    let inner_hash = sha1(&inner);

    let mut outer = [0u8; 84];
    outer[..64].copy_from_slice(&opad);
    outer[64..].copy_from_slice(&inner_hash);
    sha1(&outer)
}

/// RFC 5869 HKDF-SHA1 (used by Shadowsocks AEAD SIP002 `ss-subkey` derivation).
pub(crate) fn hkdf_sha1(salt: &[u8], ikm: &[u8], info: &[u8], out_len: usize) -> Vec<u8> {
    let prk = hmac_sha1(salt, ikm);
    let mut okm = Vec::with_capacity(out_len);
    let mut t = Vec::<u8>::new();
    let mut counter: u8 = 1;
    while okm.len() < out_len {
        let mut input = Vec::with_capacity(t.len() + info.len() + 1);
        input.extend_from_slice(&t);
        input.extend_from_slice(info);
        input.push(counter);
        let block = hmac_sha1(&prk, &input);
        t = block.to_vec();
        let take = (out_len - okm.len()).min(block.len());
        okm.extend_from_slice(&block[..take]);
        counter = counter.wrapping_add(1);
    }
    okm
}

/// RFC 1321 MD5 (used solely for Shadowsocks SIP002 `EVP_BytesToKey` key derivation).
pub(crate) fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20,
        5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(((data.len() + 9 + 63) / 64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_le_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

pub(crate) fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha256(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }

    let mut inner = Vec::with_capacity(64 + message.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(message);
    let inner_hash = sha256(&inner);

    let mut outer = [0u8; 96];
    outer[..64].copy_from_slice(&opad);
    outer[64..].copy_from_slice(&inner_hash);
    sha256(&outer)
}

pub(crate) fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let iters = iterations.max(1);
    let mut salt_block = Vec::with_capacity(salt.len() + 4);
    salt_block.extend_from_slice(salt);
    salt_block.extend_from_slice(&1u32.to_be_bytes());

    // The key's pad blocks are hashed once; each further iteration is two compressions.
    let mut k_block = [0u8; 64];
    if password.len() > 64 {
        k_block[..32].copy_from_slice(&sha256(password));
    } else {
        k_block[..password.len()].copy_from_slice(password);
    }
    let (mut inner, mut outer) = (SHA256_IV, SHA256_IV);
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    sha256_compress(&mut inner, &ipad);
    sha256_compress(&mut outer, &opad);

    let mut u = hmac_sha256(password, &salt_block);
    let mut t = u;
    for _ in 1..iters {
        u = hmac_sha256_32(&inner, &outer, &u);
        for j in 0..32 {
            t[j] ^= u[j];
        }
    }
    t
}

pub(crate) fn const_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().min(b.len()) {
        diff |= usize::from(a[i] ^ b[i]);
    }
    diff == 0
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

pub(crate) fn hex_decode(hex: &str) -> Option<Vec<u8>> {
    // ASCII only: the two-byte slices below must not cut a character in half.
    if hex.len() % 2 != 0 || !hex.is_ascii() {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for i in (0..hex.len()).step_by(2) {
        out.push(u8::from_str_radix(&hex[i..i + 2], 16).ok()?);
    }
    Some(out)
}

/// Fills `buf` with cryptographically secure random bytes from `/dev/urandom`.
pub(crate) fn fill_random_bytes(buf: &mut [u8]) -> Result<(), String> {
    let mut f = std::fs::File::open("/dev/urandom")
        .map_err(|e| format!("Failed opening /dev/urandom: {e}"))?;
    f.read_exact(buf)
        .map_err(|e| format!("Failed reading /dev/urandom: {e}"))
}

pub(crate) fn random_hex(num_bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; num_bytes];
    fill_random_bytes(&mut buf)?;
    Ok(hex_encode(&buf))
}

fn random_salt_16() -> Result<[u8; 16], String> {
    let mut salt = [0u8; 16];
    fill_random_bytes(&mut salt)?;
    Ok(salt)
}

/// Derives the stored record of a new passcode. Fails when no secure random salt can be
/// had: a predictable salt would weaken the record, so no record is better than that.
pub(crate) fn derive_passcode_record(passcode: &str) -> Result<String, String> {
    let salt = random_salt_16()?;
    let dk = pbkdf2_hmac_sha256(passcode.as_bytes(), &salt, PBKDF2_ITERATIONS);
    Ok(format!(
        "pbkdf2-sha256${PBKDF2_ITERATIONS}${}${}",
        hex_encode(&salt),
        hex_encode(&dk)
    ))
}

pub(crate) fn verify_passcode(passcode: &str, record: &str) -> bool {
    let parts: Vec<&str> = record.trim().split('$').collect();
    if parts.len() != 4 || parts[0] != "pbkdf2-sha256" {
        return false;
    }
    let Ok(iters) = parts[1].parse::<u32>() else {
        return false;
    };
    if !(1_000..=1_000_000).contains(&iters) {
        return false;
    }
    let Some(salt) = hex_decode(parts[2]) else {
        return false;
    };
    let Some(expected) = hex_decode(parts[3]) else {
        return false;
    };
    if expected.len() != 32 || salt.len() < 8 {
        return false;
    }
    let actual = pbkdf2_hmac_sha256(passcode.as_bytes(), &salt, iters);
    const_time_eq(&actual, &expected)
}

pub(crate) fn configured_passcode_record() -> Option<String> {
    // A missing key reads as empty: no passcode.
    let raw = utils::setting_string("app-lock-hash", "").trim().to_string();
    if raw.is_empty() {
        None
    } else {
        Some(raw)
    }
}

pub(crate) fn is_passcode_configured() -> bool {
    configured_passcode_record().is_some()
}

/// Wrong passcodes in a row, and until when (Unix seconds) unlock attempts are refused.
/// Kept on disk: quitting and starting the app again must not reset the back-off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct UnlockThrottle {
    pub(crate) failed: u32,
    pub(crate) refused_until: i64,
}

/// The longest refusal; a later stored deadline (the clock went back) is cut to it.
pub(crate) const MAX_UNLOCK_REFUSAL_SECS: i64 = 15 * 60;

impl UnlockThrottle {
    fn parse(text: &str) -> Self {
        let mut out = Self::default();
        for line in text.lines() {
            match line.split_once('=') {
                Some(("failed", v)) => out.failed = v.trim().parse().unwrap_or(0),
                Some(("refused_until", v)) => out.refused_until = v.trim().parse().unwrap_or(0),
                _ => {}
            }
        }
        out
    }

    fn format(&self) -> String {
        format!("failed={}\nrefused_until={}\n", self.failed, self.refused_until)
    }

    /// Seconds attempts are still refused for at `now` (Unix seconds).
    pub(crate) fn remaining_secs(&self, now: i64) -> i64 {
        self.refused_until.saturating_sub(now).clamp(0, MAX_UNLOCK_REFUSAL_SECS)
    }
}

fn unlock_throttle_path() -> std::path::PathBuf {
    utils::data_dir().join("unlock-attempts")
}

pub(crate) fn load_unlock_throttle() -> UnlockThrottle {
    std::fs::read_to_string(unlock_throttle_path())
        .map(|text| UnlockThrottle::parse(&text))
        .unwrap_or_default()
}

pub(crate) fn store_unlock_throttle(throttle: &UnlockThrottle) {
    if let Err(e) = utils::write_private_file_atomic(&unlock_throttle_path(), throttle.format().as_bytes()) {
        log::warn!("Could not keep the passcode back-off: {e}");
    }
}

pub(crate) fn clear_unlock_throttle() {
    let _ = std::fs::remove_file(unlock_throttle_path());
}

pub(crate) fn self_test() {
    // FIPS 180-4 SHA-256("abc")
    assert_eq!(
        hex_encode(&sha256(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    // FIPS 180-4 SHA-1("abc")
    assert_eq!(
        hex_encode(&sha1(b"abc")),
        "a9993e364706816aba3e25717850c26c9cd0d89d"
    );
    // RFC 1321 MD5("abc")
    assert_eq!(hex_encode(&md5(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
    // Round-trip PBKDF2 record check with lower test iteration count
    let test_dk = pbkdf2_hmac_sha256(b"password", b"salt", 2);
    assert_eq!(
        hex_encode(&test_dk),
        "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
    );
    let rec = format!(
        "pbkdf2-sha256$1000${}${}",
        hex_encode(b"12345678"),
        hex_encode(&pbkdf2_hmac_sha256(b"norvi-pin", b"12345678", 1000))
    );
    assert!(verify_passcode("norvi-pin", &rec));
    assert!(!verify_passcode("wrong-pin", &rec));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlock_throttle_round_trips_and_caps_its_deadline() {
        let throttle = UnlockThrottle { failed: 5, refused_until: 1_000 };
        assert_eq!(UnlockThrottle::parse(&throttle.format()), throttle);
        assert_eq!(UnlockThrottle::parse("garbage"), UnlockThrottle::default());
        assert_eq!(throttle.remaining_secs(990), 10);
        assert_eq!(throttle.remaining_secs(2_000), 0);
        // A deadline far ahead (the clock was set back) never refuses longer than the cap.
        let far = UnlockThrottle { failed: 9, refused_until: 1_000_000 };
        assert_eq!(far.remaining_secs(0), MAX_UNLOCK_REFUSAL_SECS);
    }

    #[test]
    fn fips_and_rfc_hash_vectors() {
        assert_eq!(
            hex_encode(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex_encode(&sha1(b"")),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
        assert_eq!(
            hex_encode(&sha1(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        assert_eq!(hex_encode(&md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(
            hex_encode(&md5(b"message digest")),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
    }

    #[test]
    fn rfc5869_hkdf_sha1_vector() {
        // RFC 5869 Appendix A.4 Test Case 4 (SHA-1)
        let ikm = [0x0bu8; 11];
        let salt = hex_decode("000102030405060708090a0b0c").unwrap();
        let info = hex_decode("f0f1f2f3f4f5f6f7f8f9").unwrap();
        let okm = hkdf_sha1(&salt, &ikm, &info, 42);
        assert_eq!(
            hex_encode(&okm),
            "085a01ea1b10f36933068b56efa5ad81a4f14b822f5b091568a9cdd4f155fda2c22e422478d305f3f896"
        );
    }

    #[test]
    fn csprng_produces_unique_entropy() {
        let a = random_hex(16).expect("urandom");
        let b = random_hex(16).expect("urandom");
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }

    #[test]
    fn passcode_verify_and_const_time() {
        self_test();
        assert!(const_time_eq(b"secret", b"secret"));
        assert!(!const_time_eq(b"secret", b"secreT"));
        assert!(!const_time_eq(b"secret", b"sec"));
    }

    #[test]
    fn pbkdf2_matches_rfc7914_vectors_and_the_plain_hmac_chain() {
        assert_eq!(
            hex_encode(&pbkdf2_hmac_sha256(b"passwd", b"salt", 1)),
            "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc"
        );
        assert_eq!(
            hex_encode(&pbkdf2_hmac_sha256(b"Password", b"NaCl", 80000)),
            "4ddcd8f60b98be21830cee5ef22701f9641a4418d04c0414aeff08876b34ab56"
        );
        // The precomputed-state chain equals plain HMAC iterations, short and long keys.
        for key in [&b"1234"[..], &[0x41u8; 100][..]] {
            let salt = b"0123456789abcdef";
            let mut block = salt.to_vec();
            block.extend_from_slice(&1u32.to_be_bytes());
            let mut u = hmac_sha256(key, &block);
            let mut t = u;
            for _ in 1..50 {
                u = hmac_sha256(key, &u);
                for j in 0..32 {
                    t[j] ^= u[j];
                }
            }
            assert_eq!(pbkdf2_hmac_sha256(key, salt, 50), t);
        }
    }

    #[test]
    fn new_passcode_records_use_current_iterations_and_legacy_still_verify() {
        let rec = derive_passcode_record("pin").expect("urandom salt");
        assert!(rec.starts_with("pbkdf2-sha256$600000$"));
        assert!(verify_passcode("pin", &rec));
        assert!(!verify_passcode("nope", &rec));
        let legacy = format!(
            "pbkdf2-sha256${LEGACY_PBKDF2_ITERATIONS}${}${}",
            hex_encode(b"12345678"),
            hex_encode(&pbkdf2_hmac_sha256(b"pin", b"12345678", LEGACY_PBKDF2_ITERATIONS))
        );
        assert!(verify_passcode("pin", &legacy));
    }

    #[test]
    fn sha1_matches_rfc3174_vectors() {
        assert_eq!(hex_encode(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(hex_encode(&sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            hex_encode(&sha1(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn hmac_sha1_matches_rfc2202_vector1() {
        let key = [0x0bu8; 20];
        let mac = hmac_sha1(&key, b"Hi There");
        assert_eq!(hex_encode(&mac), "b617318655057264e28bc0b6fb378c8ef146be00");
    }

    #[test]
    fn md5_matches_rfc1321_vectors() {
        assert_eq!(hex_encode(&md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex_encode(&md5(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            hex_encode(&md5(b"message digest")),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
    }

    #[test]
    fn hex_decode_rejects_odd_and_invalid_chars() {
        assert!(hex_decode("abc").is_none());
        assert!(hex_decode("zz").is_none());
        // 64 bytes, like a certificate pin, but not 64 characters.
        assert!(hex_decode(&format!("a{}a", "é".repeat(31))).is_none());
        assert_eq!(hex_decode("00ffA5"), Some(vec![0x00, 0xFF, 0xA5]));
    }

    #[test]
    fn sha256_matches_nist_empty_and_abc() {
        assert_eq!(
            hex_encode(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex_encode(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

}
