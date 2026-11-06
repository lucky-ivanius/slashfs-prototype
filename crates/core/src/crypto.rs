//! Keys, Chunk IDs and authenticated encryption (ADR-0002, SPEC §5.1).
//!
//! A Drive has one 256-bit [`DriveKey`]. Three purpose-specific subkeys are derived
//! from it with HKDF-SHA256, one per purpose (SPEC §5.1):
//!
//! - the Chunk ID key, which keys the BLAKE3 hash that names a Chunk;
//! - the Chunk encryption key, which seals Chunk plaintext;
//! - the Manifest encryption key, which seals Manifest node plaintext.
//!
//! Chunk IDs are keyed BLAKE3 of the plaintext, so the same bytes always get the same
//! ID within a Drive and dedup within the Drive works (ADR-0002). Encryption is
//! XChaCha20-Poly1305 with a fresh random 24-byte nonce, which is authenticated: a
//! single flipped byte makes decryption fail rather than return garbage.

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::Sha256;

use crate::error::{Error, Result};

/// The length of an XChaCha20-Poly1305 nonce, in bytes.
const NONCE_LEN: usize = 24;

/// The length of a Poly1305 authentication tag, in bytes.
const TAG_LEN: usize = 16;

/// How many bytes sealing adds to a plaintext: the nonce in front and the tag behind.
pub const SEAL_OVERHEAD: usize = NONCE_LEN + TAG_LEN;

/// The length of the keyed-BLAKE3 Chunk ID, in bytes.
pub const CHUNK_ID_LEN: usize = 32;

/// HKDF `info` strings that separate the three derived subkeys (SPEC §5.1).
const INFO_CHUNK_ID: &[u8] = b"slashfs/v1/chunk-id";
const INFO_CHUNK_ENC: &[u8] = b"slashfs/v1/chunk-encryption";
const INFO_MANIFEST_ENC: &[u8] = b"slashfs/v1/manifest-encryption";

/// A Drive's 256-bit root key. Every other key is derived from it (SPEC §5.1).
///
/// In the full product this is wrapped under the Master Key and stored in the Drive's
/// Durable Object; for issue #5 it lives in the dev Head alongside the root reference.
#[derive(Clone)]
pub struct DriveKey([u8; 32]);

impl DriveKey {
    /// Generates a fresh random Drive Key.
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        Self(bytes)
    }

    /// Builds a Drive Key from raw bytes (used when reloading a dev Head).
    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Returns the raw key bytes, so the dev Head can carry them.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0
    }

    fn derive(&self, info: &[u8]) -> [u8; 32] {
        let hkdf = Hkdf::<Sha256>::new(None, &self.0);
        let mut out = [0u8; 32];
        hkdf.expand(info, &mut out)
            .expect("32 bytes is a valid HKDF-SHA256 output length");
        out
    }

    /// Derives the cipher suite (Chunk IDs + encryption) for this Drive.
    #[must_use]
    pub fn cipher(&self) -> Cipher {
        Cipher {
            chunk_id_key: self.derive(INFO_CHUNK_ID),
            chunk_key: Key::clone_from_slice(&self.derive(INFO_CHUNK_ENC)),
            manifest_key: Key::clone_from_slice(&self.derive(INFO_MANIFEST_ENC)),
        }
    }
}

/// A Chunk ID: keyed BLAKE3 of the Chunk's plaintext (ADR-0002).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChunkId([u8; CHUNK_ID_LEN]);

impl ChunkId {
    /// Returns the raw 32 bytes of the ID.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; CHUNK_ID_LEN] {
        &self.0
    }

    /// Rebuilds a Chunk ID from stored bytes, so a Manifest Chunk reference can be used
    /// as a dedup map key on re-seed (ADR-0002).
    #[must_use]
    pub fn from_bytes(bytes: [u8; CHUNK_ID_LEN]) -> Self {
        Self(bytes)
    }
}

impl std::fmt::Debug for ChunkId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Short hex prefix is enough to tell Chunks apart in logs and never leaks
        // plaintext (SPEC §10: logs carry no file content).
        write!(f, "ChunkId({})", hex_prefix(&self.0))
    }
}

/// The keys and operations derived from one Drive Key.
pub struct Cipher {
    chunk_id_key: [u8; 32],
    chunk_key: Key,
    manifest_key: Key,
}

impl Cipher {
    /// Computes the Chunk ID of some plaintext: keyed BLAKE3 (ADR-0002).
    #[must_use]
    pub fn chunk_id(&self, plaintext: &[u8]) -> ChunkId {
        let hash = blake3::keyed_hash(&self.chunk_id_key, plaintext);
        ChunkId(*hash.as_bytes())
    }

    /// Seals Chunk plaintext with XChaCha20-Poly1305 and a fresh random nonce.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encrypt`] if the AEAD backend rejects the input.
    pub fn seal_chunk(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        seal(&self.chunk_key, plaintext)
    }

    /// Opens a sealed Chunk, checking its authentication tag.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decrypt`] if the ciphertext was truncated or even one byte
    /// changed, because XChaCha20-Poly1305 is authenticated (ADR-0002).
    pub fn open_chunk(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        open(&self.chunk_key, sealed)
    }

    /// Seals a Manifest node with XChaCha20-Poly1305 and a fresh random nonce.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encrypt`] if the AEAD backend rejects the input.
    pub fn seal_manifest(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        seal(&self.manifest_key, plaintext)
    }

    /// Opens a sealed Manifest node, checking its authentication tag.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decrypt`] if the node was tampered with.
    pub fn open_manifest(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        open(&self.manifest_key, sealed)
    }
}

/// Seals `plaintext` as `nonce || ciphertext_with_tag`.
fn seal(key: &Key, plaintext: &[u8]) -> Result<Vec<u8>> {
    let cipher = XChaCha20Poly1305::new(key);
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rand::thread_rng().fill_bytes(&mut nonce_bytes);
    let nonce = XNonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, plaintext)
        .map_err(|_| Error::Encrypt)?;
    let mut out = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Opens a `nonce || ciphertext_with_tag` buffer.
fn open(key: &Key, sealed: &[u8]) -> Result<Vec<u8>> {
    if sealed.len() < NONCE_LEN {
        return Err(Error::Decrypt);
    }
    let (nonce_bytes, ciphertext) = sealed.split_at(NONCE_LEN);
    let cipher = XChaCha20Poly1305::new(key);
    let nonce = XNonce::from_slice(nonce_bytes);
    cipher
        .decrypt(nonce, ciphertext)
        .map_err(|_| Error::Decrypt)
}

/// Formats the first four bytes of a hash as hex, for `Debug` output.
fn hex_prefix(bytes: &[u8]) -> String {
    bytes
        .iter()
        .take(4)
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_plaintext_gets_the_same_chunk_id_within_a_drive() {
        let cipher = DriveKey::generate().cipher();
        let a = cipher.chunk_id(b"hello world");
        let b = cipher.chunk_id(b"hello world");
        assert_eq!(a, b);
    }

    #[test]
    fn different_drives_give_different_chunk_ids_for_the_same_plaintext() {
        let one = DriveKey::generate().cipher().chunk_id(b"same bytes");
        let two = DriveKey::generate().cipher().chunk_id(b"same bytes");
        assert_ne!(
            one, two,
            "Chunk IDs are keyed per Drive, so they must differ"
        );
    }

    #[test]
    fn seal_then_open_round_trips() {
        let cipher = DriveKey::generate().cipher();
        let plaintext = b"the quick brown fox";
        let sealed = cipher.seal_chunk(plaintext).expect("seal");
        let opened = cipher.open_chunk(&sealed).expect("open");
        assert_eq!(opened, plaintext);
    }

    #[test]
    fn sealing_adds_exactly_the_overhead() {
        let cipher = DriveKey::generate().cipher();
        let sealed = cipher.seal_manifest(&[0u8; 123]).expect("seal");
        assert_eq!(sealed.len(), 123 + SEAL_OVERHEAD);
    }

    #[test]
    fn a_fresh_nonce_makes_two_seals_of_the_same_plaintext_differ() {
        let cipher = DriveKey::generate().cipher();
        let one = cipher.seal_chunk(b"repeat").expect("seal");
        let two = cipher.seal_chunk(b"repeat").expect("seal");
        assert_ne!(one, two, "each seal uses a fresh random nonce");
    }

    #[test]
    fn a_single_flipped_byte_fails_to_decrypt() {
        let cipher = DriveKey::generate().cipher();
        let mut sealed = cipher.seal_chunk(b"important data").expect("seal");
        let last = sealed.len() - 1;
        sealed[last] ^= 0x01;
        assert!(matches!(cipher.open_chunk(&sealed), Err(Error::Decrypt)));
    }

    #[test]
    fn a_flipped_byte_in_the_middle_also_fails() {
        let cipher = DriveKey::generate().cipher();
        let mut sealed = cipher
            .seal_manifest(b"folder node bytes here")
            .expect("seal");
        sealed[20] ^= 0x80;
        assert!(matches!(cipher.open_manifest(&sealed), Err(Error::Decrypt)));
    }

    #[test]
    fn chunk_and_manifest_keys_are_independent() {
        let cipher = DriveKey::generate().cipher();
        let sealed = cipher.seal_chunk(b"data").expect("seal");
        // Opening a Chunk with the Manifest key must fail: the subkeys differ.
        assert!(cipher.open_manifest(&sealed).is_err());
    }

    #[test]
    fn drive_key_round_trips_through_bytes() {
        let key = DriveKey::generate();
        let restored = DriveKey::from_bytes(key.to_bytes());
        // A derived Chunk ID is the same after a bytes round-trip.
        assert_eq!(
            key.cipher().chunk_id(b"x"),
            restored.cipher().chunk_id(b"x")
        );
    }
}
