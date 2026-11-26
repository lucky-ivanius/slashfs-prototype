//! Workspace Keys sealed to the Members of a shared Workspace (SPEC §5.1, ADR-0016).
//!
//! A shared Workspace's Workspace Key is sealed with HPKE ([`super::hpke`]) to each Member's
//! account public key, which comes from their Master Key ([`MasterKey::account_public_key`]).
//! The HPKE `info` names the Workspace and its Drive Key Generation, so a sealed key opens
//! only for the Workspace and generation it was sealed for, and the Coordinator can't pass
//! one Workspace's key off as another's. The Member opens it with
//! [`MasterKey::open_workspace_key`].
//!
//! Removing a Member starts a new generation of the Workspace Key (ADR-0017). Each new
//! Workspace Key holds the previous one, encrypted under it, so a Member who opens the newest
//! opens every older one, and with them every Drive Key wrapped under one ([`WorkspaceKeys`]).

use std::sync::Arc;

use super::hpke::{open, seal};
use super::{Key, MasterKey, WorkspaceKey, derive, framed, open_bound, seal_bound};
use crate::error::{Error, Result};

/// What every Member's HPKE `info` starts with.
const INFO_MEMBER_WORKSPACE_KEY: &[u8] = b"slashfs/v1/member-workspace-key";

/// HKDF `info` for the key, derived from a Workspace Key, that encrypts the previous
/// generation's Workspace Key (ADR-0017).
const INFO_PREVIOUS_WORKSPACE_KEY: &[u8] = b"slashfs/v1/previous-workspace-key";

/// Every generation of one shared Workspace's Workspace Key, from the first to the newest
/// (ADR-0017).
///
/// The Coordinator keeps the newest sealed to each Member and, for each generation from the
/// second on, the previous Workspace Key encrypted under that generation's: its *previous
/// key*. [`open`](Self::open) unrolls them from the newest. Each previous key is bound to its
/// Workspace and its generation, so the Coordinator can't pass one Workspace's chain off as
/// another's or reorder it. `Debug` output leaves the keys out.
#[derive(Clone)]
pub struct WorkspaceKeys {
    /// Generation 1 first, the newest last. Never empty.
    keys: Vec<Arc<WorkspaceKey>>,
}

impl WorkspaceKeys {
    /// A Workspace's keys at its first generation, with only `key`.
    #[must_use]
    pub fn first(key: WorkspaceKey) -> Self {
        Self {
            keys: vec![Arc::new(key)],
        }
    }

    /// A Workspace's keys at `generation`, from its newest Workspace Key and every previous
    /// key, in generation order: `previous_keys[0]` is the one generation 2 holds.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decrypt`] if `generation` is 0, the chain doesn't have
    /// `generation - 1` previous keys, or one of them doesn't open with the generation that
    /// holds it, for this Workspace.
    pub fn open(
        workspace_id: &str,
        generation: u32,
        newest: WorkspaceKey,
        previous_keys: &[Vec<u8>],
    ) -> Result<Self> {
        let expected = usize::try_from(generation.checked_sub(1).ok_or(Error::Decrypt)?)
            .map_err(|_| Error::Decrypt)?;
        if previous_keys.len() != expected {
            return Err(Error::Decrypt);
        }
        let mut keys = Vec::with_capacity(previous_keys.len() + 1);
        keys.push(Arc::new(newest));
        for (held_by, sealed) in (2..=generation).rev().zip(previous_keys.iter().rev()) {
            let holder = keys.last().expect("starts with the newest");
            let aad = previous_key_binding(workspace_id, held_by).ok_or(Error::Decrypt)?;
            let plain = open_bound(&previous_key_key(holder), &aad, sealed)?;
            keys.push(Arc::new(WorkspaceKey(
                plain.try_into().map_err(|_| Error::Decrypt)?,
            )));
        }
        keys.reverse();
        Ok(Self { keys })
    }

    /// The next generation: a fresh random Workspace Key that holds the newest one. Returns
    /// the keys at that generation and its previous key, for the Coordinator.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encrypt`] if the Workspace already has `u32::MAX` generations, its ID
    /// is longer than 65,535 bytes, or the AEAD backend rejects the input.
    pub fn next(&self, workspace_id: &str) -> Result<(Self, Vec<u8>)> {
        let generation = self.generation().checked_add(1).ok_or(Error::Encrypt)?;
        let key = WorkspaceKey::generate();
        let aad = previous_key_binding(workspace_id, generation).ok_or(Error::Encrypt)?;
        let previous_key = seal_bound(&previous_key_key(&key), &aad, &self.newest().0)?;
        let mut keys = self.keys.clone();
        keys.push(Arc::new(key));
        Ok((Self { keys }, previous_key))
    }

    /// The newest generation, from 1.
    #[must_use]
    pub fn generation(&self) -> u32 {
        u32::try_from(self.keys.len()).expect("a Workspace has at most u32::MAX generations")
    }

    /// The newest generation's Workspace Key, which is what the Coordinator keeps sealed.
    #[must_use]
    pub fn newest(&self) -> &WorkspaceKey {
        self.keys.last().expect("never empty")
    }

    /// The Workspace Key of `generation`, from 1, if the Workspace has it.
    #[must_use]
    pub fn at(&self, generation: u32) -> Option<&WorkspaceKey> {
        let index = usize::try_from(generation.checked_sub(1)?).ok()?;
        self.keys.get(index).map(AsRef::as_ref)
    }
}

impl std::fmt::Debug for WorkspaceKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceKeys")
            .field("generation", &self.generation())
            .finish_non_exhaustive()
    }
}

/// The key, derived from `holder`, that encrypts the Workspace Key before it.
fn previous_key_key(holder: &WorkspaceKey) -> Key {
    Key::clone_from_slice(&derive(&holder.0, INFO_PREVIOUS_WORKSPACE_KEY))
}

/// The associated data that binds a previous key to its Workspace and to the generation that
/// holds it. `None` if the Workspace ID is too long to frame.
fn previous_key_binding(workspace_id: &str, held_by: u32) -> Option<Vec<u8>> {
    let mut aad = framed(workspace_id)?;
    aad.extend_from_slice(&held_by.to_be_bytes());
    Some(aad)
}

/// Seals a shared Workspace's Workspace Key to a Member's account public key, for
/// `workspace_id` at `generation`.
///
/// # Errors
///
/// Returns [`Error::Encrypt`] if `public_key` is not a usable X25519 key or the Workspace ID
/// is longer than 65,535 bytes.
pub fn seal_workspace_key(
    public_key: &[u8; 32],
    workspace_id: &str,
    generation: u32,
    key: &WorkspaceKey,
) -> Result<Vec<u8>> {
    let info = info(workspace_id, generation).ok_or(Error::Encrypt)?;
    let mut rng = rand_core::UnwrapErr(rand_core::OsRng);
    seal(public_key, &info, &key.0, &mut rng)
}

impl MasterKey {
    /// Opens the Workspace Key of shared Workspace `workspace_id` that
    /// [`seal_workspace_key`] sealed to this account's public key at `generation`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decrypt`] if `sealed` was sealed to another account, for another
    /// Workspace or generation, or has been changed.
    pub fn open_workspace_key(
        &self,
        workspace_id: &str,
        generation: u32,
        sealed: &[u8],
    ) -> Result<WorkspaceKey> {
        let info = info(workspace_id, generation).ok_or(Error::Decrypt)?;
        let plain = open(&self.account_secret_key(), &info, sealed)?;
        Ok(WorkspaceKey(plain.try_into().map_err(|_| Error::Decrypt)?))
    }
}

/// The HPKE `info` for one Workspace at one generation. `None` if the Workspace ID is too
/// long to frame.
fn info(workspace_id: &str, generation: u32) -> Option<Vec<u8>> {
    let mut info = INFO_MEMBER_WORKSPACE_KEY.to_vec();
    info.extend_from_slice(&framed(workspace_id)?);
    info.extend_from_slice(&generation.to_be_bytes());
    Some(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACME: &str = "org_acme";

    #[test]
    fn the_newest_workspace_key_opens_every_older_one() {
        let first = WorkspaceKeys::first(WorkspaceKey::generate());
        let (second, held_by_2) = first.next(ACME).unwrap();
        let (third, held_by_3) = second.next(ACME).unwrap();
        let newest = WorkspaceKey(third.newest().to_bytes());

        let opened = WorkspaceKeys::open(ACME, 3, newest, &[held_by_2.clone(), held_by_3]).unwrap();

        assert_eq!(opened.generation(), 3);
        for generation in 1..=3 {
            assert_eq!(
                opened.at(generation).unwrap().to_bytes(),
                third.at(generation).unwrap().to_bytes()
            );
        }
        assert!(opened.at(4).is_none() && opened.at(0).is_none());
        assert_ne!(
            first.newest().to_bytes(),
            third.newest().to_bytes(),
            "each generation is a fresh key"
        );
        assert!(
            !held_by_2
                .windows(32)
                .any(|w| w == first.newest().to_bytes()),
            "a previous key holds no plaintext Workspace Key"
        );
    }

    #[test]
    fn an_older_workspace_key_does_not_open_a_newer_one() {
        let first = WorkspaceKeys::first(WorkspaceKey::generate());
        let (second, held_by_2) = first.next(ACME).unwrap();
        let old = WorkspaceKey(first.newest().to_bytes());

        // The removed Member has only the first key: as the newest it opens no chain that
        // leads to the second, and the second's own previous key is no use to it.
        assert!(WorkspaceKeys::open(ACME, 2, old, std::slice::from_ref(&held_by_2)).is_err());
        let newest = || WorkspaceKey(second.newest().to_bytes());
        let refused = [
            WorkspaceKeys::open("org_other", 2, newest(), std::slice::from_ref(&held_by_2)),
            WorkspaceKeys::open(ACME, 3, newest(), std::slice::from_ref(&held_by_2)),
            WorkspaceKeys::open(ACME, 2, newest(), &[]),
            WorkspaceKeys::open(ACME, 0, newest(), &[]),
        ];
        for result in refused {
            assert!(matches!(result, Err(Error::Decrypt)));
        }
    }

    #[test]
    fn a_sealed_workspace_key_opens_with_the_members_master_key() {
        let bob = MasterKey::generate();
        let key = WorkspaceKey::generate();

        let sealed = seal_workspace_key(&bob.account_public_key(), ACME, 1, &key).unwrap();
        let opened = bob.open_workspace_key(ACME, 1, &sealed).unwrap();

        assert_eq!(opened.to_bytes(), key.to_bytes());
        assert!(
            !sealed.windows(32).any(|w| w == key.to_bytes()),
            "the sealed key holds no plaintext Workspace Key"
        );
    }

    #[test]
    fn a_sealed_workspace_key_opens_only_for_its_member_workspace_and_generation() {
        let bob = MasterKey::generate();
        let sealed = seal_workspace_key(
            &bob.account_public_key(),
            ACME,
            1,
            &WorkspaceKey::generate(),
        )
        .unwrap();
        let mut tampered = sealed.clone();
        tampered[40] ^= 1;

        let refused = [
            MasterKey::generate().open_workspace_key(ACME, 1, &sealed),
            bob.open_workspace_key("org_other", 1, &sealed),
            bob.open_workspace_key(ACME, 2, &sealed),
            bob.open_workspace_key(ACME, 1, &tampered),
            bob.open_workspace_key(ACME, 1, &sealed[..10]),
        ];

        for result in refused {
            assert!(matches!(result, Err(Error::Decrypt)));
        }
    }
}
