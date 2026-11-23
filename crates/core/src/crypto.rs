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
//!
//! Above the Drive Keys sits their Workspace's [`WorkspaceKey`], which wraps each Drive Key,
//! together with the Drive's name, for the Drive's Durable Object (ADR-0009, ADR-0016).
//! Above that sits the user's [`MasterKey`], shown once as a 24-word BIP39 Recovery Phrase.
//! It wraps the Workspace Key of the user's personal Workspace, and the account's X25519
//! [`AccountKeyPair`] is derived from it (SPEC §5.1).

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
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

/// HKDF `info` for the key, derived from a Workspace Key, that wraps Drive Keys.
const INFO_DRIVE_KEY_WRAP: &[u8] = b"slashfs/v1/drive-key-wrap";

/// HKDF `info` for the account's X25519 secret, derived from the Master Key (ADR-0016).
const INFO_ACCOUNT_KEY_PAIR: &[u8] = b"slashfs/v1/account-key-pair";

/// HKDF `info` for the key, derived from the Master Key, that wraps a personal Workspace's
/// Workspace Key (ADR-0016).
const INFO_WORKSPACE_KEY_WRAP: &[u8] = b"slashfs/v1/workspace-key-wrap";

/// Which Workspace, and which of its Drive Key Generations, a wrapped key belongs to. A key
/// wrapped for one only unwraps for the same one, so the Coordinator can't pass one
/// Workspace's key off as another's, or an old generation's as the newest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyBinding<'a> {
    /// The Workspace ID: the owner's Clerk user ID for a personal Workspace.
    pub workspace_id: &'a str,
    /// The Drive Key Generation, from 1.
    pub generation: u32,
}

impl KeyBinding<'_> {
    /// The associated data that binds a wrapped key to this Workspace and generation, and to
    /// `more` (a Drive ID, for a Drive Key). `None` if the Workspace ID is too long to frame.
    fn associated_data(&self, more: &[u8]) -> Option<Vec<u8>> {
        let id = self.workspace_id.as_bytes();
        let len = u16::try_from(id.len()).ok()?;
        let mut aad = Vec::with_capacity(2 + id.len() + 4 + more.len());
        aad.extend_from_slice(&len.to_be_bytes());
        aad.extend_from_slice(id);
        aad.extend_from_slice(&self.generation.to_be_bytes());
        aad.extend_from_slice(more);
        Some(aad)
    }
}

/// A Workspace's 256-bit Workspace Key, which wraps the Drive Keys of its Drives (SPEC §5.1).
///
/// A personal Workspace keeps it wrapped under the owner's [`MasterKey`] at the Coordinator.
/// It exists unwrapped only in the RAM of a device using the Workspace. Its `Debug` output
/// leaves the key out.
pub struct WorkspaceKey([u8; 32]);

impl WorkspaceKey {
    /// Generates a fresh random Workspace Key.
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        Self(bytes)
    }

    /// Returns the raw key bytes.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0
    }

    /// Wraps a Drive Key, and the Drive's name, for the Drive's Durable Object (ADR-0009,
    /// ADR-0016).
    ///
    /// The result is bound to `at` and `drive_id`, so it only unwraps for that Drive, in that
    /// Workspace, at that generation: whoever holds it can't pass one Drive's key off as
    /// another's.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encrypt`] if the Workspace ID is longer than 65,535 bytes or the
    /// AEAD backend rejects the input.
    pub fn wrap_drive_key(
        &self,
        at: &KeyBinding<'_>,
        drive_id: &[u8; 32],
        key: &DriveKey,
        name: &str,
    ) -> Result<Vec<u8>> {
        let aad = at.associated_data(drive_id).ok_or(Error::Encrypt)?;
        let mut plain = Vec::with_capacity(32 + name.len());
        plain.extend_from_slice(&key.0);
        plain.extend_from_slice(name.as_bytes());
        seal_bound(&self.drive_wrapping_key(), &aad, &plain)
    }

    /// Unwraps what [`wrap_drive_key`](Self::wrap_drive_key) made for `at` and `drive_id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decrypt`] if `wrapped` was made under another Workspace Key, for
    /// another Drive, Workspace or generation, or has been changed.
    pub fn unwrap_drive_key(
        &self,
        at: &KeyBinding<'_>,
        drive_id: &[u8; 32],
        wrapped: &[u8],
    ) -> Result<UnwrappedDriveKey> {
        let aad = at.associated_data(drive_id).ok_or(Error::Decrypt)?;
        let plain = open_bound(&self.drive_wrapping_key(), &aad, wrapped)?;
        let (key, name) = plain.split_at_checked(32).ok_or(Error::Decrypt)?;
        Ok(UnwrappedDriveKey {
            key: DriveKey(key.try_into().expect("split at 32")),
            name: String::from_utf8(name.to_vec()).map_err(|_| Error::Decrypt)?,
        })
    }

    fn drive_wrapping_key(&self) -> Key {
        Key::clone_from_slice(&derive(&self.0, INFO_DRIVE_KEY_WRAP))
    }
}

impl std::fmt::Debug for WorkspaceKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WorkspaceKey(..)")
    }
}

/// How many words a Recovery Phrase has: BIP39 for 256 bits (SPEC §5.1).
pub const RECOVERY_PHRASE_WORDS: usize = 24;

/// The user's 256-bit Master Key, which wraps their personal Workspace's Workspace Key and
/// gives their account key pair (SPEC §5.1).
///
/// It never leaves the user's Macs. It is shown to the user once as a Recovery Phrase and
/// kept in the macOS Keychain. Its `Debug` output leaves the key out.
pub struct MasterKey([u8; 32]);

impl std::fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MasterKey(..)")
    }
}

/// What a wrapped Drive Key holds: the Drive Key, and the Drive's name, which is sealed
/// with it so it never reaches the Coordinator in plaintext (SPEC §10, ADR-0009).
pub struct UnwrappedDriveKey {
    /// The Drive Key.
    pub key: DriveKey,
    /// The name the user gave the Drive.
    pub name: String,
}

impl MasterKey {
    /// Generates a fresh random Master Key.
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        Self(bytes)
    }

    /// Builds a Master Key from raw bytes, as kept in the Keychain.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The raw key bytes, for the Keychain.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0
    }

    /// The key as its 24-word BIP39 Recovery Phrase, words separated by single spaces.
    #[must_use]
    pub fn recovery_phrase(&self) -> String {
        bip39::Mnemonic::from_entropy(&self.0)
            .expect("32 bytes is valid BIP39 entropy")
            .to_string()
    }

    /// The Master Key a Recovery Phrase spells. Case and spacing do not matter.
    ///
    /// # Errors
    ///
    /// Returns [`Error::RecoveryPhrase`] if the phrase is not 24 BIP39 English words, or
    /// its checksum does not match, which catches most typos.
    pub fn from_recovery_phrase(phrase: &str) -> Result<Self> {
        let words: Vec<String> = phrase.split_whitespace().map(str::to_lowercase).collect();
        if words.len() != RECOVERY_PHRASE_WORDS {
            return Err(Error::RecoveryPhrase(format!(
                "it has {} words, but a Recovery Phrase has {RECOVERY_PHRASE_WORDS}",
                words.len()
            )));
        }
        let mnemonic =
            bip39::Mnemonic::parse_in_normalized(bip39::Language::English, &words.join(" "))
                .map_err(|e| {
                    Error::RecoveryPhrase(match e {
                        bip39::Error::UnknownWord(i) => {
                            format!(
                                "word {} ({:?}) is not a Recovery Phrase word",
                                i + 1,
                                words[i]
                            )
                        }
                        bip39::Error::InvalidChecksum => {
                            "its words do not fit together; check each one for a typo".to_string()
                        }
                        other => other.to_string(),
                    })
                })?;
        let (entropy, len) = mnemonic.to_entropy_array();
        let bytes: [u8; 32] = entropy[..len]
            .try_into()
            .expect("24 words always hold 32 bytes");
        Ok(Self(bytes))
    }

    /// Wraps a personal Workspace's Workspace Key for the Coordinator (ADR-0016). The result
    /// is bound to `at`, so it only unwraps for that Workspace and Drive Key Generation.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encrypt`] if the Workspace ID is longer than 65,535 bytes or the
    /// AEAD backend rejects the input.
    pub fn wrap_workspace_key(&self, at: &KeyBinding<'_>, key: &WorkspaceKey) -> Result<Vec<u8>> {
        let aad = at.associated_data(&[]).ok_or(Error::Encrypt)?;
        seal_bound(&self.workspace_wrapping_key(), &aad, &key.0)
    }

    /// Unwraps what [`wrap_workspace_key`](Self::wrap_workspace_key) made for `at`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decrypt`] if `wrapped` was made under another Master Key, for
    /// another Workspace or generation, or has been changed.
    pub fn unwrap_workspace_key(
        &self,
        at: &KeyBinding<'_>,
        wrapped: &[u8],
    ) -> Result<WorkspaceKey> {
        let aad = at.associated_data(&[]).ok_or(Error::Decrypt)?;
        let plain = open_bound(&self.workspace_wrapping_key(), &aad, wrapped)?;
        Ok(WorkspaceKey(plain.try_into().map_err(|_| Error::Decrypt)?))
    }

    fn workspace_wrapping_key(&self) -> Key {
        Key::clone_from_slice(&derive(&self.0, INFO_WORKSPACE_KEY_WRAP))
    }

    /// The account's X25519 key pair, derived from this Master Key with HKDF (ADR-0016).
    /// Its public half is what the Coordinator keeps for the account.
    #[must_use]
    pub fn account_key_pair(&self) -> AccountKeyPair {
        let secret = x25519_dalek::StaticSecret::from(derive(&self.0, INFO_ACCOUNT_KEY_PAIR));
        AccountKeyPair {
            public: x25519_dalek::PublicKey::from(&secret),
            _secret: secret,
        }
    }
}

/// An account's X25519 key pair (SPEC §5.1). Its `Debug` output leaves the secret out.
pub struct AccountKeyPair {
    public: x25519_dalek::PublicKey,
    // Shared Workspaces open what is sealed to the account with it (ADR-0016).
    _secret: x25519_dalek::StaticSecret,
}

impl AccountKeyPair {
    /// The public key, which the Coordinator keeps for the account.
    #[must_use]
    pub fn public_key(&self) -> [u8; 32] {
        self.public.to_bytes()
    }
}

impl std::fmt::Debug for AccountKeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountKeyPair")
            .field("public", &hex_prefix(self.public.as_bytes()))
            .finish_non_exhaustive()
    }
}

/// HKDF-SHA256 of `secret`, expanded for one purpose.
fn derive(secret: &[u8; 32], info: &[u8]) -> [u8; 32] {
    let hkdf = Hkdf::<Sha256>::new(None, secret);
    let mut out = [0u8; 32];
    hkdf.expand(info, &mut out)
        .expect("32 bytes is a valid HKDF-SHA256 output length");
    out
}

/// A Drive's 256-bit root key. Every other key is derived from it (SPEC §5.1).
///
/// It is kept wrapped under its Workspace's [`WorkspaceKey`] in the Drive's Durable Object.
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

    /// Builds a Drive Key from raw bytes.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Returns the raw key bytes.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0
    }

    fn derive(&self, info: &[u8]) -> [u8; 32] {
        derive(&self.0, info)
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

/// The key that seals Pending data while it waits in RAM for a Commit (ADR-0005).
///
/// It is random and lives only in this process's RAM: it is never stored or sent
/// anywhere. Like Pending data itself, it is not locked in RAM, so macOS can swap it out,
/// and Apple Silicon encrypts swap with a key lost at reboot (SPEC §8). Pending data is
/// lost if the process stops before a Commit anyway, so nothing is lost with the key. Its
/// `Debug` output leaves the key out.
pub struct PendingKey(Key);

impl PendingKey {
    /// A fresh random key.
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        Self(Key::clone_from_slice(&bytes))
    }

    /// Seals Pending plaintext with XChaCha20-Poly1305 and a fresh random nonce.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encrypt`] if the AEAD backend rejects the input.
    pub fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        seal(&self.0, plaintext)
    }

    /// Opens sealed Pending data.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decrypt`] if the bytes were changed in RAM.
    pub fn open(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        open(&self.0, sealed)
    }
}

impl std::fmt::Debug for PendingKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PendingKey(..)")
    }
}

/// Seals `plaintext` as `nonce || ciphertext_with_tag`.
fn seal(key: &Key, plaintext: &[u8]) -> Result<Vec<u8>> {
    seal_bound(key, &[], plaintext)
}

/// Opens a `nonce || ciphertext_with_tag` buffer.
fn open(key: &Key, sealed: &[u8]) -> Result<Vec<u8>> {
    open_bound(key, &[], sealed)
}

/// Seals `plaintext` like [`seal`], bound to `aad`: it only opens with the same `aad`.
fn seal_bound(key: &Key, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
    let cipher = XChaCha20Poly1305::new(key);
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rand::thread_rng().fill_bytes(&mut nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            XNonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| Error::Encrypt)?;
    let mut out = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Opens what [`seal_bound`] sealed with the same `aad`.
fn open_bound(key: &Key, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
    if sealed.len() < NONCE_LEN {
        return Err(Error::Decrypt);
    }
    let (nonce_bytes, ciphertext) = sealed.split_at(NONCE_LEN);
    XChaCha20Poly1305::new(key)
        .decrypt(
            XNonce::from_slice(nonce_bytes),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map_err(|_| Error::Decrypt)
}

/// Formats the first four bytes of a hash as hex, for `Debug` output.
pub(crate) fn hex_prefix(bytes: &[u8]) -> String {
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
    fn a_master_key_is_shown_as_its_bip39_recovery_phrase() {
        // The BIP39 reference vector for 256 bits of zeros.
        let key = MasterKey::from_bytes([0; 32]);
        let expected = format!("{}art", "abandon ".repeat(23));
        assert_eq!(key.recovery_phrase(), expected);
    }

    #[test]
    fn the_recovery_phrase_gives_back_the_same_master_key() {
        let key = MasterKey::generate();
        let phrase = key.recovery_phrase();

        assert_eq!(phrase.split(' ').count(), 24);
        let back = MasterKey::from_recovery_phrase(&phrase).expect("phrase");
        assert_eq!(back.to_bytes(), key.to_bytes());
    }

    #[test]
    fn a_recovery_phrase_may_be_typed_in_any_case_and_spacing() {
        let typed = format!("  {}ART\n", "Abandon  ".repeat(23));
        let key = MasterKey::from_recovery_phrase(&typed).expect("phrase");
        assert_eq!(key.to_bytes(), [0; 32]);
    }

    #[test]
    fn a_mistyped_recovery_phrase_is_refused() {
        // The last word carries the checksum: "abandon" there does not match.
        let typo = "abandon ".repeat(24);
        assert!(matches!(
            MasterKey::from_recovery_phrase(&typo),
            Err(Error::RecoveryPhrase(_))
        ));
        let unknown = format!("{}notaword", "abandon ".repeat(23));
        assert!(matches!(
            MasterKey::from_recovery_phrase(&unknown),
            Err(Error::RecoveryPhrase(_))
        ));
    }

    #[test]
    fn a_12_word_phrase_is_refused_because_master_keys_are_256_bits() {
        let short = format!("{}about", "abandon ".repeat(11));
        let err = MasterKey::from_recovery_phrase(&short)
            .map(|_| ())
            .unwrap_err();
        assert!(err.to_string().contains("24"), "{err}");
    }

    #[test]
    fn the_account_key_pair_comes_from_the_master_key_and_never_changes() {
        // Computed apart from this code, with Node's HKDF-SHA256 and X25519, so the public
        // key the Coordinator keeps for an account stays the same across releases.
        let pair = MasterKey::from_bytes([0; 32]).account_key_pair();

        assert_eq!(
            hex::encode(pair.public_key()),
            "c1f2be2b9ab7070343d5cb7a5ddfc3b56e8646f8efe9e9031631199d6e93630e"
        );
    }

    #[test]
    fn a_wrapped_workspace_key_opens_only_with_its_master_key_workspace_and_generation() {
        let master = MasterKey::generate();
        let key = WorkspaceKey::generate();
        let at = KeyBinding {
            workspace_id: "user_alice",
            generation: 1,
        };

        let wrapped = master.wrap_workspace_key(&at, &key).expect("wrap");

        let opened = master.unwrap_workspace_key(&at, &wrapped).expect("unwrap");
        assert_eq!(opened.to_bytes(), key.to_bytes());
        let contains = |needle: &[u8]| wrapped.windows(needle.len()).any(|w| w == needle);
        assert!(!contains(&key.to_bytes()));
        for (master, at) in [
            (&MasterKey::generate(), at),
            (
                &master,
                KeyBinding {
                    workspace_id: "user_bob",
                    ..at
                },
            ),
            (
                &master,
                KeyBinding {
                    generation: 2,
                    ..at
                },
            ),
        ] {
            assert!(matches!(
                master.unwrap_workspace_key(&at, &wrapped),
                Err(Error::Decrypt)
            ));
        }
    }

    /// Alice's personal Workspace at its first generation.
    const ALICE: KeyBinding<'static> = KeyBinding {
        workspace_id: "user_alice",
        generation: 1,
    };

    #[test]
    fn a_wrapped_drive_key_unwraps_to_the_key_and_the_drive_name() {
        let workspace = WorkspaceKey::generate();
        let key = DriveKey::generate();

        let wrapped = workspace
            .wrap_drive_key(&ALICE, &[7; 32], &key, "Photos")
            .expect("wrap");
        let unwrapped = workspace
            .unwrap_drive_key(&ALICE, &[7; 32], &wrapped)
            .expect("unwrap");

        assert_eq!(unwrapped.key.to_bytes(), key.to_bytes());
        assert_eq!(unwrapped.name, "Photos");
    }

    #[test]
    fn a_wrapped_drive_key_holds_neither_the_key_nor_the_name_in_plaintext() {
        let key = DriveKey::generate();

        let wrapped = WorkspaceKey::generate()
            .wrap_drive_key(&ALICE, &[7; 32], &key, "Tax returns")
            .expect("wrap");

        let contains = |needle: &[u8]| wrapped.windows(needle.len()).any(|w| w == needle);
        assert!(!contains(&key.to_bytes()));
        assert!(!contains(b"Tax returns"));
    }

    #[test]
    fn another_workspace_key_cannot_unwrap_a_drive_key() {
        let wrapped = WorkspaceKey::generate()
            .wrap_drive_key(&ALICE, &[7; 32], &DriveKey::generate(), "Drive")
            .expect("wrap");

        let other = WorkspaceKey::generate().unwrap_drive_key(&ALICE, &[7; 32], &wrapped);

        assert!(matches!(other, Err(Error::Decrypt)));
    }

    #[test]
    fn a_wrapped_drive_key_only_unwraps_for_its_own_drive_workspace_and_generation() {
        // So the Coordinator can't hand one Drive's key out as another's, move it to another
        // Workspace, or pass an old generation off as the newest.
        let workspace = WorkspaceKey::generate();
        let wrapped = workspace
            .wrap_drive_key(&ALICE, &[7; 32], &DriveKey::generate(), "Drive")
            .expect("wrap");
        let bobs = KeyBinding {
            workspace_id: "user_bob",
            ..ALICE
        };
        let later = KeyBinding {
            generation: 2,
            ..ALICE
        };

        for (at, drive_id) in [(ALICE, [8; 32]), (bobs, [7; 32]), (later, [7; 32])] {
            assert!(matches!(
                workspace.unwrap_drive_key(&at, &drive_id, &wrapped),
                Err(Error::Decrypt)
            ));
        }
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
