use std::sync::Arc;

use super::hpke::{open, seal};
use super::{Key, MasterKey, WorkspaceKey, derive, framed, open_bound, seal_bound};
use crate::error::{Error, Result};

const INFO_MEMBER_WORKSPACE_KEY: &[u8] = b"slashfs/v1/member-workspace-key";

const INFO_PREVIOUS_WORKSPACE_KEY: &[u8] = b"slashfs/v1/previous-workspace-key";

/// Every generation of a shared Workspace's Workspace Key, the first to the newest. `Debug`
/// leaves the keys out
#[derive(Clone)]
pub struct WorkspaceKeys {
    keys: Vec<Arc<WorkspaceKey>>,
}

impl WorkspaceKeys {
    #[must_use]
    pub fn first(key: WorkspaceKey) -> Self {
        Self {
            keys: vec![Arc::new(key)],
        }
    }

    /// Opens a Workspace's keys from its newest Workspace Key and its previous keys,
    /// `previous_keys[0]` being the one generation 2 holds. Fails with [`Error::Decrypt`] if the
    /// chain is short, reordered, changed or for another Workspace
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

    /// Starts the next generation with a fresh Workspace Key that holds the newest one. Returns the
    /// new keys and the previous key for the Coordinator to keep
    pub fn next(&self, workspace_id: &str) -> Result<(Self, Vec<u8>)> {
        let generation = self.generation().checked_add(1).ok_or(Error::Encrypt)?;
        let key = WorkspaceKey::generate();
        let aad = previous_key_binding(workspace_id, generation).ok_or(Error::Encrypt)?;
        let previous_key = seal_bound(&previous_key_key(&key), &aad, &self.newest().0)?;
        let mut keys = self.keys.clone();
        keys.push(Arc::new(key));
        Ok((Self { keys }, previous_key))
    }

    #[must_use]
    pub fn generation(&self) -> u32 {
        u32::try_from(self.keys.len()).expect("a Workspace has at most u32::MAX generations")
    }

    #[must_use]
    pub fn newest(&self) -> &WorkspaceKey {
        self.keys.last().expect("never empty")
    }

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

fn previous_key_key(holder: &WorkspaceKey) -> Key {
    Key::clone_from_slice(&derive(&holder.0, INFO_PREVIOUS_WORKSPACE_KEY))
}

fn previous_key_binding(workspace_id: &str, held_by: u32) -> Option<Vec<u8>> {
    let mut aad = framed(workspace_id)?;
    aad.extend_from_slice(&held_by.to_be_bytes());
    Some(aad)
}

/// Seals a shared Workspace's Workspace Key to a Member's account public key with HPKE. It opens
/// only for `workspace_id` at `generation`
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
