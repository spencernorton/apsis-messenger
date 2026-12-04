//! Bit-exact `tgcalls` v2 signaling encryption (MTProto 2.0 AES-256-CTR).
//!
//! This is a line-by-line port of the raw-packet path used by
//! `tgcalls::SignalingEncryption` (`v2/SignalingEncryption.cpp`), which
//! delegates to `EncryptedConnection::encryptRawPacket` /
//! `decryptRawPacket` with `Type::Signaling`, and of
//! `PrepareAesKeyIv` from `CryptoHelper.cpp`.
//!
//! Wire format of one packet: `msg_key (16 bytes) || ciphertext`, where the
//! plaintext is `seq (u32, big-endian) || payload`. The key material `x`
//! offset differs per direction so both peers can share one 256-byte call
//! key: the call initiator ("outgoing") encrypts with `x = 128` and decrypts
//! with `x = 136`; the callee does the opposite.
//!
//! The 256-byte encryption key, `msg_key` values and plaintext payloads must
//! never be logged.

use aes::Aes256;
use base64::Engine as _;
use ctr::cipher::KeyIvInit;
use ctr::cipher::StreamCipher;
use ctr::Ctr128BE;

type Aes256Ctr = Ctr128BE<Aes256>;

/// Smallest accepted packet: 16-byte `msg_key` + 4-byte seq + 1 payload byte.
/// Mirrors `kMaxIncomingPacketSize` (128 KiB) and the `< 21` check in
/// `EncryptedConnection::decryptRawPacket`.
const MIN_PACKET_SIZE: usize = 21;
const MAX_PACKET_SIZE: usize = 128 * 1024;

/// Number of recent incoming counters kept for replay rejection; mirrors
/// `kKeepIncomingCountersCount`.
const KEEP_INCOMING_COUNTERS: u64 = 64;

/// Sequence flag bits that are masked out to obtain the packet counter;
/// mirrors `CounterFromSeq` (`kSingleMessagePacketSeqBit` and
/// `kMessageRequiresAckSeqBit`).
const SEQ_FLAG_MASK: u32 = (1 << 31) | (1 << 30);

fn sha256_concat(a: &[u8], b: &[u8]) -> [u8; 32] {
    let mut buf = Vec::with_capacity(a.len() + b.len());
    buf.extend_from_slice(a);
    buf.extend_from_slice(b);
    crate::security::sha256(&buf)
}

/// Derives the AES-256 key and CTR IV for one message, exactly as
/// `tgcalls::PrepareAesKeyIv` does.
pub(crate) fn prepare_aes_key_iv(
    key: &[u8; 256],
    msg_key: &[u8; 16],
    x: usize,
) -> ([u8; 32], [u8; 16]) {
    let sha256_a = sha256_concat(&msg_key[0..16], &key[x..x + 36]);
    let sha256_b = sha256_concat(&key[40 + x..76 + x], &msg_key[0..16]);

    let mut aes_key = [0u8; 32];
    aes_key[0..8].copy_from_slice(&sha256_a[0..8]);
    aes_key[8..24].copy_from_slice(&sha256_b[8..24]);
    aes_key[24..32].copy_from_slice(&sha256_a[24..32]);

    let mut aes_iv = [0u8; 16];
    aes_iv[0..4].copy_from_slice(&sha256_b[0..4]);
    aes_iv[4..12].copy_from_slice(&sha256_a[8..16]);
    aes_iv[12..16].copy_from_slice(&sha256_b[24..28]);

    (aes_key, aes_iv)
}

fn aes_ctr_crypt(key: &[u8; 256], msg_key: &[u8; 16], x: usize, data: &mut [u8]) {
    let (aes_key, aes_iv) = prepare_aes_key_iv(key, msg_key, x);
    // Key and IV lengths are fixed by construction, so this cannot fail;
    // fall back to leaving `data` untouched rather than panicking, which
    // makes the caller's msg_key check reject the packet.
    if let Ok(mut cipher) = Aes256Ctr::new_from_slices(&aes_key, &aes_iv) {
        cipher.apply_keystream(data);
    }
}

fn const_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().min(b.len()) {
        diff |= (a[i] ^ b[i]) as usize;
    }
    diff == 0
}

/// Stateful encryptor/decryptor for one call's signaling channel; the Rust
/// counterpart of `tgcalls::SignalingEncryption`.
pub(crate) struct SignalingEncryption {
    key: [u8; 256],
    x_outgoing: usize,
    x_incoming: usize,
    seq: u32,
    /// Sorted ascending list of recently seen incoming counters.
    incoming_counters: Vec<u32>,
}

/// Overwrites `bytes` with zeros in a way the optimiser may not remove.
pub(crate) fn wipe(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // SAFETY: `byte` is a valid, aligned, exclusive reference.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

impl Drop for SignalingEncryption {
    fn drop(&mut self) {
        wipe(&mut self.key);
    }
}

impl SignalingEncryption {
    /// Creates an instance for one side of a call. `is_outgoing` must be
    /// `true` for the call initiator and `false` for the callee, matching
    /// `EncryptionKey::isOutgoing` in tgcalls.
    pub(crate) fn new(key: [u8; 256], is_outgoing: bool) -> Self {
        Self {
            key,
            x_outgoing: usize::from(!is_outgoing) * 8 + 128,
            x_incoming: usize::from(is_outgoing) * 8 + 128,
            seq: 0,
            incoming_counters: Vec::new(),
        }
    }

    /// Encrypts one signaling payload, mirroring `encryptRawPacket` followed
    /// by `encryptPrepared`: prepends the next sequence counter, derives
    /// `msg_key` from the plaintext, and returns `msg_key || ciphertext`.
    pub(crate) fn encrypt_raw(&mut self, payload: &[u8]) -> Vec<u8> {
        self.seq = self.seq.wrapping_add(1);
        if self.seq == 0 {
            self.seq = 1;
        }
        let seq = self.seq;

        let mut plain = Vec::with_capacity(4 + payload.len());
        plain.extend_from_slice(&seq.to_be_bytes());
        plain.extend_from_slice(payload);

        let x = self.x_outgoing;
        let msg_key_large = sha256_concat(&self.key[88 + x..120 + x], &plain);
        let mut msg_key = [0u8; 16];
        msg_key.copy_from_slice(&msg_key_large[8..24]);

        aes_ctr_crypt(&self.key, &msg_key, x, &mut plain);

        let mut packet = Vec::with_capacity(16 + plain.len());
        packet.extend_from_slice(&msg_key);
        packet.extend_from_slice(&plain);
        packet
    }

    /// Decrypts and authenticates one packet, mirroring `decryptRawPacket`.
    /// Returns the payload with the 4-byte sequence prefix stripped. Any
    /// malformed, tampered, oversized, replayed or too-old packet is
    /// rejected with an error and never panics.
    pub(crate) fn decrypt_raw(&mut self, packet: &[u8]) -> Result<Vec<u8>, String> {
        if !(MIN_PACKET_SIZE..=MAX_PACKET_SIZE).contains(&packet.len()) {
            return Err(format!("bad signaling packet size {}", packet.len()));
        }

        let mut msg_key = [0u8; 16];
        msg_key.copy_from_slice(&packet[0..16]);
        let mut plain = packet[16..].to_vec();

        let x = self.x_incoming;
        aes_ctr_crypt(&self.key, &msg_key, x, &mut plain);

        let msg_key_large = sha256_concat(&self.key[88 + x..120 + x], &plain);
        if !const_time_eq(&msg_key_large[8..24], &msg_key) {
            return Err("signaling packet msg_key mismatch".to_string());
        }

        if plain.len() < 4 {
            return Err("signaling packet too short after decryption".to_string());
        }
        let seq = u32::from_be_bytes([plain[0], plain[1], plain[2], plain[3]]);
        let counter = seq & !SEQ_FLAG_MASK;
        if !self.register_incoming_counter(counter) {
            return Err("replayed or too-old signaling packet".to_string());
        }

        Ok(plain.split_off(4))
    }

    /// Sliding anti-replay window, mirroring `registerIncomingCounter`:
    /// keeps the largest 64-counter window of seen counters, rejecting
    /// duplicates and counters that fell off the back of the window.
    fn register_incoming_counter(&mut self, counter: u32) -> bool {
        let list = &mut self.incoming_counters;
        if list.binary_search(&counter).is_ok() {
            return false;
        }
        let largest = list.last().copied().unwrap_or(0) as u64;
        if counter as u64 + KEEP_INCOMING_COUNTERS <= largest {
            return false;
        }
        list.retain(|&seen| seen as u64 + KEEP_INCOMING_COUNTERS > counter as u64);
        match list.binary_search(&counter) {
            Ok(_) => false,
            Err(position) => {
                list.insert(position, counter);
                true
            }
        }
    }
}

/// Decodes the base64 256-byte call encryption key from
/// `tdlib::types::CallStateReady::encryption_key`.
pub(crate) fn decode_tdlib_key_base64(b64: &str) -> Result<[u8; 256], String> {
    let mut decoded = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| format!("invalid call encryption key encoding: {e}"))?;
    if decoded.len() != 256 {
        let length = decoded.len();
        wipe(&mut decoded);
        return Err(format!("call encryption key must be 256 bytes, got {length}"));
    }
    let mut key = [0u8; 256];
    key.copy_from_slice(&decoded);
    wipe(&mut decoded);
    Ok(key)
}

/// Encodes bytes the way TDLib expects for `sendCallSignalingData`.
pub(crate) fn encode_base64(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

/// Decodes base64 signaling data received from TDLib, tolerating missing
/// padding. Never panics on malformed network input.
pub(crate) fn decode_base64_lenient(text: &str) -> Result<Vec<u8>, String> {
    let trimmed = text.trim();
    if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(trimmed) {
        return Ok(decoded);
    }
    if let Ok(decoded) = base64::engine::general_purpose::STANDARD_NO_PAD.decode(trimmed) {
        return Ok(decoded);
    }
    let mut padded = trimmed.to_string();
    while padded.len() % 4 != 0 {
        padded.push('=');
    }
    base64::engine::general_purpose::STANDARD
        .decode(padded)
        .map_err(|e| format!("invalid base64 signaling data: {e}"))
}

fn self_test_key() -> [u8; 256] {
    let mut key = [0u8; 256];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = (i as u8).wrapping_mul(31).wrapping_add(7);
    }
    key
}

/// Runtime self-check used by the headless `--smoke-test` path: verifies the
/// shared SHA-256, bidirectional Alice <-> Bob roundtrips, tamper rejection,
/// replay rejection, and the TDLib key decoder.
pub(crate) fn self_test() -> Result<(), String> {
    // FIPS 180-4 known answer for the shared pure-Rust SHA-256.
    let abc = crate::security::sha256(b"abc");
    let expected: [u8; 32] = [
        0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae, 0x22,
        0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61, 0xf2, 0x00,
        0x15, 0xad,
    ];
    if abc != expected {
        return Err("sha256 known-answer mismatch".to_string());
    }

    let key = self_test_key();
    let mut alice = SignalingEncryption::new(key, true);
    let mut bob = SignalingEncryption::new(key, false);

    let packet = alice.encrypt_raw(b"{\"@type\":\"InitialSetup\"}");
    let plain = bob.decrypt_raw(&packet)?;
    if plain.as_slice() != b"{\"@type\":\"InitialSetup\"}".as_slice() {
        return Err("alice->bob decrypt mismatch".to_string());
    }
    // The very same packet a second time is a replay.
    if bob.decrypt_raw(&packet).is_ok() {
        return Err("replayed packet was accepted".to_string());
    }

    let reply = bob.encrypt_raw(b"{\"@type\":\"Candidates\"}");
    let plain = alice.decrypt_raw(&reply)?;
    if plain.as_slice() != b"{\"@type\":\"Candidates\"}".as_slice() {
        return Err("bob->alice decrypt mismatch".to_string());
    }

    let mut tampered = alice.encrypt_raw(b"hello");
    tampered[0] ^= 0x01;
    if bob.decrypt_raw(&tampered).is_ok() {
        return Err("tampered msg_key was accepted".to_string());
    }

    let mut tampered = alice.encrypt_raw(b"hello");
    let last = tampered.len() - 1;
    tampered[last] ^= 0x01;
    if bob.decrypt_raw(&tampered).is_ok() {
        return Err("tampered ciphertext was accepted".to_string());
    }

    // Out-of-order delivery within the window still succeeds, exactly once.
    let mut carol = SignalingEncryption::new(key, true);
    let mut dave = SignalingEncryption::new(key, false);
    let first = carol.encrypt_raw(b"one");
    let second = carol.encrypt_raw(b"two");
    dave.decrypt_raw(&second)?;
    dave.decrypt_raw(&first)?;
    if dave.decrypt_raw(&first).is_ok() {
        return Err("replayed out-of-order packet was accepted".to_string());
    }

    if bob.decrypt_raw(&[0u8; 20]).is_ok() || bob.decrypt_raw(&vec![0u8; 200_000]).is_ok() {
        return Err("oversized/undersized packet was accepted".to_string());
    }

    let encoded = encode_base64(&key);
    if decode_tdlib_key_base64(&encoded)? != key {
        return Err("tdlib key base64 roundtrip mismatch".to_string());
    }
    if decode_base64_lenient("aGVsbG8")?.as_slice() != b"hello".as_slice() {
        return Err("unpadded base64 roundtrip mismatch".to_string());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bidirectional_roundtrip() {
        let key = self_test_key();
        let mut alice = SignalingEncryption::new(key, true);
        let mut bob = SignalingEncryption::new(key, false);
        for payload in [&b"a"[..], &b"InitialSetup"[..], &[42u8; 1024][..]] {
            let packet = alice.encrypt_raw(payload);
            assert_eq!(bob.decrypt_raw(&packet).unwrap(), payload);
            let packet = bob.encrypt_raw(payload);
            assert_eq!(alice.decrypt_raw(&packet).unwrap(), payload);
        }
    }

    #[test]
    fn sequence_starts_at_one_and_increments() {
        let key = self_test_key();
        let mut alice = SignalingEncryption::new(key, true);
        let mut bob = SignalingEncryption::new(key, false);
        let p1 = alice.encrypt_raw(b"x");
        let p2 = alice.encrypt_raw(b"x");
        assert_ne!(p1, p2);
        assert_eq!(bob.decrypt_raw(&p1).unwrap(), b"x".to_vec());
        assert_eq!(bob.decrypt_raw(&p2).unwrap(), b"x".to_vec());
    }

    #[test]
    fn tampered_packets_rejected() {
        let key = self_test_key();
        let mut alice = SignalingEncryption::new(key, true);
        let mut bob = SignalingEncryption::new(key, false);
        let mut bad_key = alice.encrypt_raw(b"payload");
        bad_key[3] ^= 0x80;
        assert!(bob.decrypt_raw(&bad_key).is_err());
        let mut bad_body = alice.encrypt_raw(b"payload");
        let idx = bad_body.len() - 1;
        bad_body[idx] ^= 0x01;
        assert!(bob.decrypt_raw(&bad_body).is_err());
    }

    #[test]
    fn replay_and_old_packets_rejected() {
        let key = self_test_key();
        let mut alice = SignalingEncryption::new(key, true);
        let mut bob = SignalingEncryption::new(key, false);
        let first = alice.encrypt_raw(b"first");
        assert!(bob.decrypt_raw(&first).is_ok());
        assert!(bob.decrypt_raw(&first).is_err());
        // Push the window far past counter 1, then a fresh packet with an
        // old counter (re-encrypted by a restarted peer) is too old.
        for _ in 0..80 {
            let p = alice.encrypt_raw(b"tick");
            assert!(bob.decrypt_raw(&p).is_ok());
        }
        let mut restarted = SignalingEncryption::new(key, true);
        let old = restarted.encrypt_raw(b"first");
        assert!(bob.decrypt_raw(&old).is_err());
    }

    #[test]
    fn wrong_direction_and_wrong_key_rejected() {
        let key = self_test_key();
        let mut alice = SignalingEncryption::new(key, true);
        let mut also_outgoing = SignalingEncryption::new(key, true);
        let packet = alice.encrypt_raw(b"secret");
        assert!(also_outgoing.decrypt_raw(&packet).is_err());

        let mut other_key = key;
        other_key[200] ^= 0xff;
        let mut eve = SignalingEncryption::new(other_key, false);
        let packet = alice.encrypt_raw(b"secret");
        assert!(eve.decrypt_raw(&packet).is_err());
    }

    #[test]
    fn prepare_key_iv_layout() {
        let key = self_test_key();
        let msg_key = [9u8; 16];
        let (aes_key, aes_iv) = prepare_aes_key_iv(&key, &msg_key, 128);
        let a = sha256_concat(&msg_key, &key[128..164]);
        let b = sha256_concat(&key[168..204], &msg_key);
        assert_eq!(&aes_key[0..8], &a[0..8]);
        assert_eq!(&aes_key[8..24], &b[8..24]);
        assert_eq!(&aes_key[24..32], &a[24..32]);
        assert_eq!(&aes_iv[0..4], &b[0..4]);
        assert_eq!(&aes_iv[4..12], &a[8..16]);
        assert_eq!(&aes_iv[12..16], &b[24..28]);
    }

    #[test]
    fn self_test_passes() {
        self_test().unwrap();
    }
}
