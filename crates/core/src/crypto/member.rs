//! Workspace Keys sealed to the Members of a shared Workspace (SPEC §5.1, ADR-0016).
//!
//! A shared Workspace's Workspace Key is sealed with HPKE ([`super::hpke`]) to each Member's
//! account public key, which comes from their Master Key ([`MasterKey::account_public_key`]).
//! The HPKE `info` names the Workspace and its Drive Key Generation, so a sealed key opens
//! only for the Workspace and generation it was sealed for, and the Coordinator can't pass
//! one Workspace's key off as another's. The Member opens it with
//! [`MasterKey::open_workspace_key`].

use super::hpke::{open, seal};
use super::{MasterKey, WorkspaceKey, framed};
use crate::error::{Error, Result};

/// What every Member's HPKE `info` starts with.
const INFO_MEMBER_WORKSPACE_KEY: &[u8] = b"slashfs/v1/member-workspace-key";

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
