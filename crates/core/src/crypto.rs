//! Keys, Chunk IDs and authenticated encryption (ADR-0002, SPEC §5.1).
//!
//! A Drive has one 256-bit [`DriveKey`] per Drive Key Generation. Three purpose-specific
//! subkeys are derived from it with HKDF-SHA256, one per purpose (SPEC §5.1):
//!
//! - the Chunk ID key, which keys the BLAKE3 hash that names a Chunk;
//! - the Chunk encryption key, which seals Chunk plaintext;
//! - the Manifest encryption key, which seals Manifest node plaintext.
//!
//! Removing an Agent or a Member starts a new generation (ADR-0017). [`DriveKeys`] holds a
//! Drive's generations: each Drive Key from the second on holds the previous one, encrypted
//! under it, so the newest opens all of them. New Chunks and Manifest nodes are sealed with
//! the newest generation, and each is opened with the generation that sealed it. Nothing
//! on 0G says which one that is, so a [`Cipher`] tries the newest first and then each older
//! one; the authentication tag tells a wrong key at once. The Chunk ID key comes from the
//! first generation and never changes, so deduplication works across generations.
//!
//! Chunk IDs are keyed BLAKE3 of the plaintext, so the same bytes always get the same
//! ID within a Drive and dedup within the Drive works (ADR-0002). Encryption is
//! XChaCha20-Poly1305 with a fresh random 24-byte nonce, which is authenticated: a
//! single flipped byte makes decryption fail rather than return garbage.
//!
//! Above the Drive Keys sits their Workspace's [`WorkspaceKey`], which wraps each Drive Key,
//! together with the Drive's name, for the Drive's Durable Object (ADR-0009, ADR-0016).
//! Above that sits the user's [`MasterKey`]. It wraps the Workspace Key of the user's
//! personal Workspace, and the account's X25519 key pair is derived from it (SPEC §5.1).
//! `slashfs-client` writes it out for the user as the Recovery Key.
//!
//! A shared Workspace's Workspace Key is sealed with HPKE to each Member's account key pair
//! instead ([`member`]). An Agent holds no Workspace Key: each Drive Key it uses is sealed to
//! its own X25519 key with HPKE ([`agent`], ADR-0018).

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::Sha256;

use crate::error::{Error, Result};

pub mod agent;
mod hpke;
pub mod member;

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

/// HKDF `info` for the key, derived from a Drive Key, that encrypts the previous
/// generation's Drive Key (ADR-0017).
const INFO_PREVIOUS_DRIVE_KEY: &[u8] = b"slashfs/v1/previous-drive-key";

/// HKDF `info` for the key, derived from a Workspace Key, that wraps Drive Keys.
const INFO_DRIVE_KEY_WRAP: &[u8] = b"slashfs/v1/drive-key-wrap";

/// HKDF `info` for the account's X25519 secret, derived from the Master Key (ADR-0016).
const INFO_ACCOUNT_KEY_PAIR: &[u8] = b"slashfs/v1/account-key-pair";

/// HKDF `info` for the key, derived from the Master Key, that wraps a personal Workspace's
/// Workspace Key (ADR-0016).
const INFO_WORKSPACE_KEY_WRAP: &[u8] = b"slashfs/v1/workspace-key-wrap";

/// Which Workspace, and which Drive Key Generation, a wrapped Drive Key belongs to. A key
/// wrapped for one only unwraps for the same one, so the Coordinator can't pass one
/// Workspace's key off as another's, or an old generation's as the newest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyBinding<'a> {
    /// The Workspace ID: the account's Clerk user ID for a personal Workspace.
    pub workspace_id: &'a str,
    /// The Drive Key Generation, from 1.
    pub generation: u32,
}

impl KeyBinding<'_> {
    /// The associated data that binds a wrapped Drive Key to this Workspace and generation,
    /// and to its Drive. `None` if the Workspace ID is too long to frame.
    fn associated_data(&self, drive_id: &[u8; 32]) -> Option<Vec<u8>> {
        let mut aad = framed(self.workspace_id)?;
        aad.extend_from_slice(&self.generation.to_be_bytes());
        aad.extend_from_slice(drive_id);
        Some(aad)
    }
}

/// A Workspace ID, prefixed with its length so nothing after it can be read as part of it.
/// `None` if it is longer than 65,535 bytes.
fn framed(workspace_id: &str) -> Option<Vec<u8>> {
    let id = workspace_id.as_bytes();
    let len = u16::try_from(id.len()).ok()?;
    let mut out = Vec::with_capacity(2 + id.len() + 4 + 32);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(id);
    Some(out)
}

/// A Workspace's 256-bit Workspace Key, which wraps the Drive Keys of its Drives (SPEC §5.1).
///
/// A personal Workspace keeps it wrapped under the account's [`MasterKey`] at the
/// Coordinator.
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

/// The user's 256-bit Master Key, which wraps their personal Workspace's Workspace Key and
/// gives their account key pair (SPEC §5.1).
///
/// It never leaves the user's devices. It is kept in the Keychain, and shown to the user
/// only as the Recovery Key, when they ask for it. Its `Debug` output leaves the key out.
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

    /// Wraps a personal Workspace's Workspace Key for the Coordinator (ADR-0016). The result
    /// is bound to `workspace_id`, so it only unwraps for that Workspace. It is not bound to a
    /// Drive Key Generation: removing an Agent starts one and keeps the Workspace Key
    /// (ADR-0017).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encrypt`] if the Workspace ID is longer than 65,535 bytes or the
    /// AEAD backend rejects the input.
    pub fn wrap_workspace_key(&self, workspace_id: &str, key: &WorkspaceKey) -> Result<Vec<u8>> {
        let aad = framed(workspace_id).ok_or(Error::Encrypt)?;
        seal_bound(&self.workspace_wrapping_key(), &aad, &key.0)
    }

    /// Unwraps what [`wrap_workspace_key`](Self::wrap_workspace_key) made for `workspace_id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decrypt`] if `wrapped` was made under another Master Key, for
    /// another Workspace, or has been changed.
    pub fn unwrap_workspace_key(&self, workspace_id: &str, wrapped: &[u8]) -> Result<WorkspaceKey> {
        let aad = framed(workspace_id).ok_or(Error::Decrypt)?;
        let plain = open_bound(&self.workspace_wrapping_key(), &aad, wrapped)?;
        Ok(WorkspaceKey(plain.try_into().map_err(|_| Error::Decrypt)?))
    }

    fn workspace_wrapping_key(&self) -> Key {
        Key::clone_from_slice(&derive(&self.0, INFO_WORKSPACE_KEY_WRAP))
    }

    /// The public half of the account's X25519 key pair, which is derived from this Master
    /// Key with HKDF (ADR-0016). It is what the Coordinator keeps for the account.
    #[must_use]
    pub fn account_public_key(&self) -> [u8; 32] {
        let secret = x25519_dalek::StaticSecret::from(self.account_secret_key());
        x25519_dalek::PublicKey::from(&secret).to_bytes()
    }

    /// The secret half of the account's X25519 key pair, which opens the Workspace Keys of
    /// shared Workspaces sealed to it ([`member`]).
    fn account_secret_key(&self) -> [u8; 32] {
        derive(&self.0, INFO_ACCOUNT_KEY_PAIR)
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

    /// Derives the cipher suite (Chunk IDs + encryption) of a Drive that has only this key,
    /// at its first generation.
    #[must_use]
    pub fn cipher(&self) -> Cipher {
        DriveKeys::first(self.clone()).cipher()
    }

    /// The key that encrypts the previous generation's Drive Key under this one.
    fn previous_key_key(&self) -> Key {
        Key::clone_from_slice(&self.derive(INFO_PREVIOUS_DRIVE_KEY))
    }
}

impl std::fmt::Debug for DriveKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DriveKey(..)")
    }
}

/// Every Drive Key Generation of one Drive, from the first to the newest (ADR-0017).
///
/// The Coordinator keeps the newest Drive Key wrapped or sealed for each caller, and, for
/// each generation from the second on, the previous Drive Key encrypted under that
/// generation's: its *previous key*. [`open`](Self::open) unrolls them from the newest.
/// Each previous key is bound to its Drive and its generation, so the Coordinator can't
/// pass one Drive's chain off as another's or reorder it. `Debug` output leaves the keys
/// out.
#[derive(Clone)]
pub struct DriveKeys {
    /// Generation 1 first, the newest last. Never empty.
    keys: Vec<DriveKey>,
}

impl DriveKeys {
    /// A Drive's keys at its first generation, with only `key`.
    #[must_use]
    pub fn first(key: DriveKey) -> Self {
        Self { keys: vec![key] }
    }

    /// A Drive's keys at `generation`, from its newest Drive Key and every previous key, in
    /// generation order: `previous_keys[0]` is the one generation 2 holds, and the last the
    /// one `generation` holds.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decrypt`] if `generation` is 0, the chain doesn't have
    /// `generation - 1` previous keys, or one of them doesn't open with the generation that
    /// holds it, for this Drive.
    pub fn open(
        drive_id: &[u8; 32],
        generation: u32,
        newest: DriveKey,
        previous_keys: &[Vec<u8>],
    ) -> Result<Self> {
        let expected = usize::try_from(generation.checked_sub(1).ok_or(Error::Decrypt)?)
            .map_err(|_| Error::Decrypt)?;
        if previous_keys.len() != expected {
            return Err(Error::Decrypt);
        }
        let mut keys = Vec::with_capacity(previous_keys.len() + 1);
        keys.push(newest);
        for (held_by, sealed) in (2..=generation).rev().zip(previous_keys.iter().rev()) {
            let holder = keys.last().expect("starts with the newest");
            let plain = open_bound(
                &holder.previous_key_key(),
                &previous_key_binding(drive_id, held_by),
                sealed,
            )?;
            keys.push(DriveKey(plain.try_into().map_err(|_| Error::Decrypt)?));
        }
        keys.reverse();
        Ok(Self { keys })
    }

    /// The next generation: a fresh random Drive Key that holds the newest one. Returns the
    /// keys at that generation and its previous key, for the Coordinator.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encrypt`] if the Drive already has `u32::MAX` generations or the
    /// AEAD backend rejects the input.
    pub fn next(&self, drive_id: &[u8; 32]) -> Result<(Self, Vec<u8>)> {
        let generation = self.generation().checked_add(1).ok_or(Error::Encrypt)?;
        let key = DriveKey::generate();
        let previous_key = seal_bound(
            &key.previous_key_key(),
            &previous_key_binding(drive_id, generation),
            &self.newest().0,
        )?;
        let mut keys = self.keys.clone();
        keys.push(key);
        Ok((Self { keys }, previous_key))
    }

    /// The newest generation, from 1.
    #[must_use]
    pub fn generation(&self) -> u32 {
        u32::try_from(self.keys.len()).expect("a Drive has at most u32::MAX generations")
    }

    /// The newest generation's Drive Key, which is what the Coordinator keeps wrapped or
    /// sealed.
    #[must_use]
    pub fn newest(&self) -> &DriveKey {
        self.keys.last().expect("never empty")
    }

    /// The Drive Key of the first generation.
    #[must_use]
    pub fn oldest(&self) -> &DriveKey {
        &self.keys[0]
    }

    /// Derives the cipher suite: Chunk IDs from the first generation, sealing with the
    /// newest, and opening with whichever generation sealed an item.
    #[must_use]
    pub fn cipher(&self) -> Cipher {
        Cipher {
            chunk_id_key: self.oldest().derive(INFO_CHUNK_ID),
            generations: (1..=self.generation())
                .zip(&self.keys)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(|(generation, key)| GenerationKeys {
                    generation,
                    chunk_key: Key::clone_from_slice(&key.derive(INFO_CHUNK_ENC)),
                    manifest_key: Key::clone_from_slice(&key.derive(INFO_MANIFEST_ENC)),
                })
                .collect(),
        }
    }
}

impl std::fmt::Debug for DriveKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DriveKeys")
            .field("generation", &self.generation())
            .finish_non_exhaustive()
    }
}

/// The associated data that binds a previous key to its Drive and to the generation that
/// holds it.
fn previous_key_binding(drive_id: &[u8; 32], held_by: u32) -> Vec<u8> {
    let mut aad = Vec::with_capacity(32 + 4);
    aad.extend_from_slice(drive_id);
    aad.extend_from_slice(&held_by.to_be_bytes());
    aad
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

/// The keys and operations derived from a Drive's [`DriveKeys`].
pub struct Cipher {
    /// From the first generation, so a Chunk keeps its ID across generations.
    chunk_id_key: [u8; 32],
    /// Each generation's keys, the newest first. Never empty.
    generations: Vec<GenerationKeys>,
}

/// The encryption keys of one Drive Key Generation.
struct GenerationKeys {
    generation: u32,
    chunk_key: Key,
    manifest_key: Key,
}

impl Cipher {
    /// The newest generation, which everything sealed now is sealed with.
    #[must_use]
    pub fn generation(&self) -> u32 {
        self.newest().generation
    }

    fn newest(&self) -> &GenerationKeys {
        &self.generations[0]
    }

    /// Opens `sealed` with the generation that sealed it, trying the newest first, and
    /// returns the plaintext and that generation.
    fn open_any(&self, key: fn(&GenerationKeys) -> &Key, sealed: &[u8]) -> Result<(Vec<u8>, u32)> {
        self.generations
            .iter()
            .find_map(|g| open(key(g), sealed).ok().map(|plain| (plain, g.generation)))
            .ok_or(Error::Decrypt)
    }

    /// Computes the Chunk ID of some plaintext: keyed BLAKE3 (ADR-0002).
    #[must_use]
    pub fn chunk_id(&self, plaintext: &[u8]) -> ChunkId {
        let hash = blake3::keyed_hash(&self.chunk_id_key, plaintext);
        ChunkId(*hash.as_bytes())
    }

    /// Seals Chunk plaintext with the newest generation, XChaCha20-Poly1305 and a fresh
    /// random nonce.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encrypt`] if the AEAD backend rejects the input.
    pub fn seal_chunk(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        seal(&self.newest().chunk_key, plaintext)
    }

    /// Opens a sealed Chunk with the generation that sealed it, checking its
    /// authentication tag.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decrypt`] if the ciphertext was truncated or even one byte
    /// changed, because XChaCha20-Poly1305 is authenticated (ADR-0002), or no generation
    /// of these keys sealed it.
    pub fn open_chunk(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        Ok(self.open_any(|g| &g.chunk_key, sealed)?.0)
    }

    /// Seals a Manifest node with the newest generation, XChaCha20-Poly1305 and a fresh
    /// random nonce.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encrypt`] if the AEAD backend rejects the input.
    pub fn seal_manifest(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        seal(&self.newest().manifest_key, plaintext)
    }

    /// Opens a sealed Manifest node with the generation that sealed it, checking its
    /// authentication tag.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decrypt`] if the node was tampered with, or no generation of these
    /// keys sealed it.
    pub fn open_manifest(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        Ok(self.open_any(|g| &g.manifest_key, sealed)?.0)
    }

    /// Opens a sealed Manifest node only if the newest generation sealed it. A Head rebuilt
    /// from the chain is accepted only this way, so a removed Member or Agent can't plant
    /// a root sealed with the key they kept (SPEC §5.2, ADR-0017).
    ///
    /// # Errors
    ///
    /// Returns [`Error::OldGeneration`] if an older generation sealed it, or
    /// [`Error::Decrypt`] if none did.
    pub fn open_newest_manifest(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        let (plain, generation) = self.open_any(|g| &g.manifest_key, sealed)?;
        if generation != self.generation() {
            return Err(Error::OldGeneration);
        }
        Ok(plain)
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
    fn the_account_public_key_comes_from_the_master_key_and_never_changes() {
        // Computed apart from this code, with Node's HKDF-SHA256 and X25519, so the public
        // key the Coordinator keeps for an account stays the same across releases.
        let public_key = MasterKey::from_bytes([0; 32]).account_public_key();

        assert_eq!(
            hex::encode(public_key),
            "c1f2be2b9ab7070343d5cb7a5ddfc3b56e8646f8efe9e9031631199d6e93630e"
        );
    }

    #[test]
    fn a_wrapped_workspace_key_opens_only_with_its_master_key_for_its_workspace() {
        // Not bound to a generation: removing an Agent starts one and keeps the Workspace
        // Key (ADR-0017), so the same wrap must keep opening.
        let master = MasterKey::generate();
        let key = WorkspaceKey::generate();

        let wrapped = master.wrap_workspace_key("user_alice", &key).expect("wrap");

        let opened = master
            .unwrap_workspace_key("user_alice", &wrapped)
            .expect("unwrap");
        assert_eq!(opened.to_bytes(), key.to_bytes());
        let contains = |needle: &[u8]| wrapped.windows(needle.len()).any(|w| w == needle);
        assert!(!contains(&key.to_bytes()));
        for (master, workspace_id) in [
            (&MasterKey::generate(), "user_alice"),
            (&master, "user_bob"),
        ] {
            assert!(matches!(
                master.unwrap_workspace_key(workspace_id, &wrapped),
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

    const DRIVE: [u8; 32] = [7; 32];

    /// A Drive's keys after `removals` removals, and the previous keys the Coordinator
    /// keeps for it.
    fn generations(removals: u32) -> (DriveKeys, Vec<Vec<u8>>) {
        let mut keys = DriveKeys::first(DriveKey::generate());
        let mut previous = Vec::new();
        for _ in 0..removals {
            let (next, previous_key) = keys.next(&DRIVE).expect("next generation");
            keys = next;
            previous.push(previous_key);
        }
        (keys, previous)
    }

    #[test]
    fn the_newest_generation_opens_everything_every_earlier_one_sealed() {
        let first = DriveKeys::first(DriveKey::generate());
        let old_chunk = first.cipher().seal_chunk(b"before").expect("seal");
        let old_node = first.cipher().seal_manifest(b"node").expect("seal");
        let (second, link2) = first.next(&DRIVE).expect("next");
        let middle_chunk = second.cipher().seal_chunk(b"between").expect("seal");
        let (third, link3) = second.next(&DRIVE).expect("next");

        // What a Client has after fetching the Drive: the newest key and the chain.
        let opened =
            DriveKeys::open(&DRIVE, 3, third.newest().clone(), &[link2, link3]).expect("open");
        let cipher = opened.cipher();

        assert_eq!(opened.generation(), 3);
        assert_eq!(cipher.generation(), 3);
        assert_eq!(cipher.open_chunk(&old_chunk).unwrap(), b"before");
        assert_eq!(cipher.open_manifest(&old_node).unwrap(), b"node");
        assert_eq!(cipher.open_chunk(&middle_chunk).unwrap(), b"between");
        assert_eq!(opened.oldest().to_bytes(), first.newest().to_bytes());
    }

    #[test]
    fn what_a_newer_generation_seals_does_not_open_with_an_older_key() {
        // A removed Agent kept the key of the generation before its removal.
        let (before, _) = generations(1);
        let (after, _) = before.next(&DRIVE).expect("next");

        let chunk = after
            .cipher()
            .seal_chunk(b"after the removal")
            .expect("seal");
        let node = after.cipher().seal_manifest(b"new folder").expect("seal");

        assert!(matches!(
            before.cipher().open_chunk(&chunk),
            Err(Error::Decrypt)
        ));
        assert!(matches!(
            before.cipher().open_manifest(&node),
            Err(Error::Decrypt)
        ));
    }

    #[test]
    fn a_chunk_keeps_its_id_in_every_generation_so_deduplication_still_finds_it() {
        let first = DriveKeys::first(DriveKey::generate());
        let (later, _) = first.next(&DRIVE).unwrap().0.next(&DRIVE).unwrap();

        assert_eq!(
            first.cipher().chunk_id(b"same bytes"),
            later.cipher().chunk_id(b"same bytes")
        );
        // The encryption keys do change.
        let sealed = later.cipher().seal_chunk(b"x").unwrap();
        assert!(first.cipher().open_chunk(&sealed).is_err());
    }

    #[test]
    fn a_chain_opens_only_for_its_drive_and_in_its_order() {
        let (keys, previous) = generations(2);
        let newest = || keys.newest().clone();

        let mut tampered = previous.clone();
        tampered[0][30] ^= 1;
        let swapped = vec![previous[1].clone(), previous[0].clone()];
        for (drive, generation, chain) in [
            (&[8; 32], 3, previous.clone()),
            (&DRIVE, 3, swapped),
            (&DRIVE, 3, tampered),
            (&DRIVE, 2, previous.clone()),
            (&DRIVE, 3, previous[1..].to_vec()),
            (&DRIVE, 0, Vec::new()),
        ] {
            assert!(
                matches!(
                    DriveKeys::open(drive, generation, newest(), &chain),
                    Err(Error::Decrypt)
                ),
                "generation {generation}, {} previous keys",
                chain.len()
            );
        }
        assert!(DriveKeys::open(&DRIVE, 3, newest(), &previous).is_ok());
    }

    #[test]
    fn a_previous_key_does_not_hold_the_key_in_plaintext() {
        let first = DriveKeys::first(DriveKey::generate());
        let (_, previous_key) = first.next(&DRIVE).unwrap();
        let old = first.newest().to_bytes();

        assert!(!previous_key.windows(32).any(|w| w == old));
    }

    #[test]
    fn a_rebuilt_head_is_accepted_only_if_the_newest_generation_sealed_its_root() {
        let (before, _) = generations(1);
        let (after, _) = before.next(&DRIVE).unwrap();
        let planted = before.cipher().seal_manifest(b"planted root").unwrap();
        let real = after.cipher().seal_manifest(b"real root").unwrap();
        let cipher = after.cipher();

        assert_eq!(cipher.open_newest_manifest(&real).unwrap(), b"real root");
        assert!(matches!(
            cipher.open_newest_manifest(&planted),
            Err(Error::OldGeneration)
        ));
        // Read through the Coordinator's Head, the old root still opens.
        assert_eq!(cipher.open_manifest(&planted).unwrap(), b"planted root");
        assert!(matches!(
            cipher.open_newest_manifest(b"not sealed at all, just noise...."),
            Err(Error::Decrypt)
        ));
    }

    #[test]
    fn drive_keys_never_print_a_key() {
        let (keys, _) = generations(1);
        assert_eq!(format!("{keys:?}"), "DriveKeys { generation: 2, .. }");
        assert_eq!(format!("{:?}", keys.newest()), "DriveKey(..)");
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
