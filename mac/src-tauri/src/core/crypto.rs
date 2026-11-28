//! Frame sealing: `nonce(12) || AES-256-GCM(plaintext) || tag(16)`.
//!
//! Uses `ring` (BoringSSL assembly: ARMv8 AES + PMULL on Apple Silicon,
//! AES-NI elsewhere). RustCrypto's `aes`/`polyval` only use those
//! instructions behind opt-in `--cfg` flags and ran ~50× slower here.
//! Sealing and opening are in place, so a chunk is copied once per hop.

use bytes::{Bytes, BytesMut};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::rand::{SecureRandom, SystemRandom};

use super::frame::Plain;

pub const KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 12;
pub const TAG_LEN: usize = 16;

pub type KeyBytes = [u8; KEY_LEN];

#[derive(Debug, thiserror::Error)]
#[error("frame failed to decrypt")]
pub struct DecryptError;

/// An expanded AES-256-GCM key. Build once per connection.
pub struct Cipher(LessSafeKey);

impl Cipher {
    pub fn new(key: &KeyBytes) -> Self {
        Self(LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).expect("32-byte key")))
    }

    /// Encode and encrypt `plain` into one buffer with a random nonce.
    pub fn seal_plain(&self, plain: &Plain) -> Vec<u8> {
        let mut buf = Vec::with_capacity(NONCE_LEN + plain.encoded_len() + TAG_LEN);
        buf.extend_from_slice(&random_nonce());
        plain.encode_into(&mut buf);
        self.seal_tail(&mut buf);
        buf
    }

    /// `buf` = nonce || plaintext → nonce || ciphertext || tag.
    fn seal_tail(&self, buf: &mut Vec<u8>) {
        let nonce: [u8; NONCE_LEN] = buf[..NONCE_LEN].try_into().unwrap();
        let tag = self
            .0
            .seal_in_place_separate_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf[NONCE_LEN..])
            .expect("in-memory AES-GCM seal");
        buf.extend_from_slice(tag.as_ref());
    }

    pub fn seal(&self, plaintext: &[u8]) -> Vec<u8> {
        self.seal_with_nonce(&random_nonce(), plaintext)
    }

    /// Caller-chosen nonce. Only for test vectors.
    pub fn seal_with_nonce(&self, nonce: &[u8; NONCE_LEN], plaintext: &[u8]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(NONCE_LEN + plaintext.len() + TAG_LEN);
        buf.extend_from_slice(nonce);
        buf.extend_from_slice(plaintext);
        self.seal_tail(&mut buf);
        buf
    }

    /// Decrypt a frame, reusing its buffer when we hold the only reference.
    pub fn open_bytes(&self, frame: Bytes) -> Result<Bytes, DecryptError> {
        if frame.len() < NONCE_LEN + TAG_LEN {
            return Err(DecryptError);
        }
        let mut buf = frame.try_into_mut().unwrap_or_else(|shared| BytesMut::from(&shared[..]));
        let nonce: [u8; NONCE_LEN] = buf[..NONCE_LEN].try_into().unwrap();
        let len = self
            .0
            .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf[NONCE_LEN..])
            .map_err(|_| DecryptError)?
            .len();
        let mut buf = buf.freeze();
        buf.truncate(NONCE_LEN + len);
        Ok(buf.slice(NONCE_LEN..))
    }

    pub fn open(&self, frame: &[u8]) -> Result<Vec<u8>, DecryptError> {
        self.open_bytes(Bytes::copy_from_slice(frame)).map(|b| b.to_vec())
    }
}

/// One-shot helpers (pairing, tests). Sessions keep a [`Cipher`].
pub fn seal(key: &KeyBytes, plaintext: &[u8]) -> Vec<u8> {
    Cipher::new(key).seal(plaintext)
}

pub fn seal_with_nonce(key: &KeyBytes, nonce: &[u8; NONCE_LEN], plaintext: &[u8]) -> Vec<u8> {
    Cipher::new(key).seal_with_nonce(nonce, plaintext)
}

pub fn open(key: &KeyBytes, frame: &[u8]) -> Result<Vec<u8>, DecryptError> {
    Cipher::new(key).open(frame)
}

fn random_nonce() -> [u8; NONCE_LEN] {
    let mut n = [0u8; NONCE_LEN];
    SystemRandom::new().fill(&mut n).expect("system RNG");
    n
}

pub fn random_key() -> KeyBytes {
    let mut k = [0u8; KEY_LEN];
    SystemRandom::new().fill(&mut k).expect("system RNG");
    k
}

pub fn b64url(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')).ok()
}

/// Incremental SHA-256 (ARMv8 SHA extensions via ring).
#[derive(Clone)]
pub struct Sha256(ring::digest::Context);

impl Default for Sha256 {
    fn default() -> Self {
        Self(ring::digest::Context::new(&ring::digest::SHA256))
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }
    pub fn finish_hex(self) -> String {
        hex::encode(self.0.finish())
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VECTOR: &str = "000102030405060708090a0b4679f472a1c7f839e070b5a793870b4fb9f4e45b821e7d501a139cf5784b3a907179c09b8ded30ec078645dcbfb71808de6950bd6ae693ea13b548767c9ad7d48b41bb0a85a6f48b1867c0e195b3a94dbfd63b";

    fn vector_inputs() -> (KeyBytes, [u8; 12], Vec<u8>) {
        let key: KeyBytes = core::array::from_fn(|i| i as u8);
        let nonce: [u8; 12] = core::array::from_fn(|i| i as u8);
        let mut pt = vec![0x01];
        pt.extend_from_slice(br#"{"id":"m1","ns":"core","type":"ping","ts":1700000000000,"body":{}}"#);
        (key, nonce, pt)
    }

    #[test]
    fn matches_shared_test_vector() {
        let (key, nonce, pt) = vector_inputs();
        let frame = seal_with_nonce(&key, &nonce, &pt);
        assert_eq!(frame.len(), 95);
        assert_eq!(hex::encode(&frame), VECTOR);
        assert_eq!(open(&key, &hex::decode(VECTOR).unwrap()).unwrap(), pt);
    }

    #[test]
    fn seal_plain_matches_encode_then_seal() {
        let (key, _, _) = vector_inputs();
        let c = Cipher::new(&key);
        let p = Plain::Chunk { stream: uuid::Uuid::new_v4(), seq: 9, data: Bytes::from_static(b"payload") };
        let frame = c.seal_plain(&p);
        assert_eq!(c.open(&frame).unwrap(), p.encode());
        let opened = c.open_bytes(Bytes::from(frame)).unwrap();
        assert_eq!(Plain::decode_bytes(opened).unwrap(), p);
    }

    #[test]
    fn rejects_tampering_and_wrong_key() {
        let (key, _, pt) = vector_inputs();
        let mut frame = seal(&key, &pt);
        assert!(open(&random_key(), &frame).is_err());
        let last = frame.len() - 1;
        frame[last] ^= 1;
        assert!(open(&key, &frame).is_err());
        assert!(open(&key, &[0u8; 10]).is_err());
    }

    #[test]
    fn b64url_roundtrip_no_padding() {
        let k = random_key();
        let s = b64url(&k);
        assert!(!s.contains('=') && !s.contains('+') && !s.contains('/'));
        assert_eq!(b64url_decode(&s).unwrap(), k);
    }

    #[test]
    fn sha256_known_answer() {
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let mut h = Sha256::new();
        h.update(b"a");
        h.update(b"bc");
        assert_eq!(h.finish_hex(), sha256_hex(b"abc"));
    }
}
