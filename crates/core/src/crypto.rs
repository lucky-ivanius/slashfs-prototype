use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::Sha256;

use crate::error::{Error, Result};

pub mod agent;
mod hpke;
pub mod member;

const NONCE_LEN: usize = 24;

const TAG_LEN: usize = 16;

pub const SEAL_OVERHEAD: usize = NONCE_LEN + TAG_LEN;

pub const CHUNK_ID_LEN: usize = 32;

const INFO_CHUNK_ID: &[u8] = b"slashfs/v1/chunk-id";
const INFO_CHUNK_ENC: &[u8] = b"slashfs/v1/chunk-encryption";
const INFO_MANIFEST_ENC: &[u8] = b"slashfs/v1/manifest-encryption";

const INFO_PREVIOUS_DRIVE_KEY: &[u8] = b"slashfs/v1/previous-drive-key";

const INFO_DRIVE_KEY_WRAP: &[u8] = b"slashfs/v1/drive-key-wrap";

const INFO_ACCOUNT_KEY_PAIR: &[u8] = b"slashfs/v1/account-key-pair";

const INFO_WORKSPACE_KEY_WRAP: &[u8] = b"slashfs/v1/workspace-key-wrap";

/// Which Workspace and Drive Key Generation a wrapped Drive Key belongs to. It unwraps only for
/// the same one, so the Coordinator can't pass one off as another
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyBinding<'a> {
    pub workspace_id: &'a str,
    pub generation: u32,
}

impl KeyBinding<'_> {
    fn associated_data(&self, drive_id: &[u8; 32]) -> Option<Vec<u8>> {
        let mut aad = framed(self.workspace_id)?;
        aad.extend_from_slice(&self.generation.to_be_bytes());
        aad.extend_from_slice(drive_id);
        Some(aad)
    }
}

fn framed(workspace_id: &str) -> Option<Vec<u8>> {
    let id = workspace_id.as_bytes();
    let len = u16::try_from(id.len()).ok()?;
    let mut out = Vec::with_capacity(2 + id.len() + 4 + 32);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(id);
    Some(out)
}

/// Wraps the Drive Keys of a Workspace's Drives. It exists unwrapped only in RAM, and `Debug`
/// leaves it out
pub struct WorkspaceKey([u8; 32]);

impl WorkspaceKey {
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        Self(bytes)
    }

    #[must_use]
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0
    }

    /// Wraps a Drive Key with the Drive's name, bound to `at` and `drive_id`, so it unwraps only
    /// for that Drive, Workspace and generation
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

/// The user's root key, shown to them only as the Recovery Key. It never leaves their devices,
/// and `Debug` leaves it out
pub struct MasterKey([u8; 32]);

impl std::fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MasterKey(..)")
    }
}

pub struct UnwrappedDriveKey {
    pub key: DriveKey,
    pub name: String,
}

impl MasterKey {
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        Self(bytes)
    }

    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0
    }

    /// Wraps a personal Workspace's Workspace Key, bound to `workspace_id`. It is not bound to a
    /// Drive Key Generation
    pub fn wrap_workspace_key(&self, workspace_id: &str, key: &WorkspaceKey) -> Result<Vec<u8>> {
        let aad = framed(workspace_id).ok_or(Error::Encrypt)?;
        seal_bound(&self.workspace_wrapping_key(), &aad, &key.0)
    }

    pub fn unwrap_workspace_key(&self, workspace_id: &str, wrapped: &[u8]) -> Result<WorkspaceKey> {
        let aad = framed(workspace_id).ok_or(Error::Decrypt)?;
        let plain = open_bound(&self.workspace_wrapping_key(), &aad, wrapped)?;
        Ok(WorkspaceKey(plain.try_into().map_err(|_| Error::Decrypt)?))
    }

    fn workspace_wrapping_key(&self) -> Key {
        Key::clone_from_slice(&derive(&self.0, INFO_WORKSPACE_KEY_WRAP))
    }

    #[must_use]
    pub fn account_public_key(&self) -> [u8; 32] {
        let secret = x25519_dalek::StaticSecret::from(self.account_secret_key());
        x25519_dalek::PublicKey::from(&secret).to_bytes()
    }

    fn account_secret_key(&self) -> [u8; 32] {
        derive(&self.0, INFO_ACCOUNT_KEY_PAIR)
    }
}

fn derive(secret: &[u8; 32], info: &[u8]) -> [u8; 32] {
    let hkdf = Hkdf::<Sha256>::new(None, secret);
    let mut out = [0u8; 32];
    hkdf.expand(info, &mut out)
        .expect("32 bytes is a valid HKDF-SHA256 output length");
    out
}

/// A Drive's root key at one Drive Key Generation. The Drive's other keys are derived from it
#[derive(Clone)]
pub struct DriveKey([u8; 32]);

impl DriveKey {
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        Self(bytes)
    }

    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0
    }

    fn derive(&self, info: &[u8]) -> [u8; 32] {
        derive(&self.0, info)
    }

    #[must_use]
    pub fn cipher(&self) -> Cipher {
        DriveKeys::first(self.clone()).cipher()
    }

    fn previous_key_key(&self) -> Key {
        Key::clone_from_slice(&self.derive(INFO_PREVIOUS_DRIVE_KEY))
    }
}

impl std::fmt::Debug for DriveKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DriveKey(..)")
    }
}

/// Every Drive Key Generation of one Drive, the first to the newest. `Debug` leaves the keys out
#[derive(Clone)]
pub struct DriveKeys {
    keys: Vec<DriveKey>,
}

impl DriveKeys {
    #[must_use]
    pub fn first(key: DriveKey) -> Self {
        Self { keys: vec![key] }
    }

    /// Opens a Drive's keys from its newest Drive Key and its previous keys, `previous_keys[0]`
    /// being the one generation 2 holds. Fails with [`Error::Decrypt`] if the chain is short,
    /// reordered, changed or for another Drive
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

    /// Starts the next generation with a fresh Drive Key that holds the newest one. Returns the
    /// new keys and the previous key for the Coordinator to keep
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

    #[must_use]
    pub fn generation(&self) -> u32 {
        u32::try_from(self.keys.len()).expect("a Drive has at most u32::MAX generations")
    }

    #[must_use]
    pub fn newest(&self) -> &DriveKey {
        self.keys.last().expect("never empty")
    }

    #[must_use]
    pub fn oldest(&self) -> &DriveKey {
        &self.keys[0]
    }

    /// Chunk IDs come from the first generation, sealing uses the newest, and opening tries each
    /// generation from the newest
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

fn previous_key_binding(drive_id: &[u8; 32], held_by: u32) -> Vec<u8> {
    let mut aad = Vec::with_capacity(32 + 4);
    aad.extend_from_slice(drive_id);
    aad.extend_from_slice(&held_by.to_be_bytes());
    aad
}

/// Keyed BLAKE3 of a Chunk's plaintext. It stays the same in every generation of a Drive
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChunkId([u8; CHUNK_ID_LEN]);

impl ChunkId {
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; CHUNK_ID_LEN] {
        &self.0
    }

    #[must_use]
    pub fn from_bytes(bytes: [u8; CHUNK_ID_LEN]) -> Self {
        Self(bytes)
    }
}

impl std::fmt::Debug for ChunkId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ChunkId({})", hex_prefix(&self.0))
    }
}

pub struct Cipher {
    chunk_id_key: [u8; 32],
    generations: Vec<GenerationKeys>,
}

struct GenerationKeys {
    generation: u32,
    chunk_key: Key,
    manifest_key: Key,
}

impl Cipher {
    #[must_use]
    pub fn generation(&self) -> u32 {
        self.newest().generation
    }

    fn newest(&self) -> &GenerationKeys {
        &self.generations[0]
    }

    fn open_any(&self, key: fn(&GenerationKeys) -> &Key, sealed: &[u8]) -> Result<(Vec<u8>, u32)> {
        self.generations
            .iter()
            .find_map(|g| open(key(g), sealed).ok().map(|plain| (plain, g.generation)))
            .ok_or(Error::Decrypt)
    }

    #[must_use]
    pub fn chunk_id(&self, plaintext: &[u8]) -> ChunkId {
        let hash = blake3::keyed_hash(&self.chunk_id_key, plaintext);
        ChunkId(*hash.as_bytes())
    }

    pub fn seal_chunk(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        seal(&self.newest().chunk_key, plaintext)
    }

    pub fn open_chunk(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        Ok(self.open_any(|g| &g.chunk_key, sealed)?.0)
    }

    pub fn seal_manifest(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        seal(&self.newest().manifest_key, plaintext)
    }

    pub fn open_manifest(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        Ok(self.open_any(|g| &g.manifest_key, sealed)?.0)
    }

    /// Opens a Manifest node only if the newest generation sealed it, so a removed Member or Agent
    /// can't plant a root. Fails with [`Error::OldGeneration`] if an older one sealed it
    pub fn open_newest_manifest(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        let (plain, generation) = self.open_any(|g| &g.manifest_key, sealed)?;
        if generation != self.generation() {
            return Err(Error::OldGeneration);
        }
        Ok(plain)
    }
}

/// Seals Pending data in RAM. It is random, never stored or sent, and lives only in this process
pub struct PendingKey(Key);

impl PendingKey {
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        Self(Key::clone_from_slice(&bytes))
    }

    pub fn seal(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        seal(&self.0, plaintext)
    }

    pub fn open(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        open(&self.0, sealed)
    }
}

impl std::fmt::Debug for PendingKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PendingKey(..)")
    }
}

fn seal(key: &Key, plaintext: &[u8]) -> Result<Vec<u8>> {
    seal_bound(key, &[], plaintext)
}

fn open(key: &Key, sealed: &[u8]) -> Result<Vec<u8>> {
    open_bound(key, &[], sealed)
}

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
        assert!(cipher.open_manifest(&sealed).is_err());
    }

    #[test]
    fn the_account_public_key_comes_from_the_master_key_and_never_changes() {
        let public_key = MasterKey::from_bytes([0; 32]).account_public_key();

        assert_eq!(
            hex::encode(public_key),
            "c1f2be2b9ab7070343d5cb7a5ddfc3b56e8646f8efe9e9031631199d6e93630e"
        );
    }

    #[test]
    fn a_wrapped_workspace_key_opens_only_with_its_master_key_for_its_workspace() {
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
        assert_eq!(
            key.cipher().chunk_id(b"x"),
            restored.cipher().chunk_id(b"x")
        );
    }
}
