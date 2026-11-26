//! Drive Keys sealed to an Agent (SPEC §5.1, ADR-0018).
//!
//! An Agent has an X25519 key pair of its own, which the Admin's Mac makes. The Mac seals
//! each chosen Drive's Drive Key, with the Drive's name, to the Agent's public key with HPKE
//! (RFC 9180) in base mode: DHKEM(X25519, HKDF-SHA256), HKDF-SHA256 and ChaCha20-Poly1305.
//! The HPKE `info` names the Drive and its Drive Key Generation, so a sealed key opens only
//! for the Drive and generation it was sealed for, and the Coordinator can't pass one
//! Drive's key off as another's.
//!
//! A sealed key is HPKE's 32-byte encapsulated key followed by the ciphertext
//! ([`super::hpke`]).

use rand::RngCore;

use super::hpke::{open, seal};
use super::{DriveKey, UnwrappedDriveKey};
use crate::error::{Error, Result};

/// What every Agent's HPKE `info` starts with.
const INFO_AGENT_DRIVE_KEY: &[u8] = b"slashfs/v1/agent-drive-key";

/// An Agent's X25519 secret key, which opens the Drive Keys sealed to it. It lives in the
/// Agent token and nowhere else. Its `Debug` output leaves the key out.
pub struct AgentSecretKey([u8; 32]);

impl AgentSecretKey {
    /// Generates a fresh random key, for a new Agent.
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        Self(bytes)
    }

    /// Builds the key from raw bytes, as the Agent token holds them.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The raw key bytes, for the Agent token.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0
    }

    /// The public half, which Drive Keys are sealed to and the Coordinator keeps.
    #[must_use]
    pub fn public_key(&self) -> [u8; 32] {
        let secret = x25519_dalek::StaticSecret::from(self.0);
        x25519_dalek::PublicKey::from(&secret).to_bytes()
    }

    /// Opens what [`seal_drive_key`] sealed to this key's public half for `drive_id` at
    /// `generation`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decrypt`] if `sealed` was sealed to another key, for another Drive
    /// or generation, or has been changed.
    pub fn open_drive_key(
        &self,
        drive_id: &[u8; 32],
        generation: u32,
        sealed: &[u8],
    ) -> Result<UnwrappedDriveKey> {
        let plain = open(&self.0, &info(drive_id, generation), sealed)?;
        let (key, name) = plain.split_at_checked(32).ok_or(Error::Decrypt)?;
        Ok(UnwrappedDriveKey {
            key: DriveKey(key.try_into().map_err(|_| Error::Decrypt)?),
            name: String::from_utf8(name.to_vec()).map_err(|_| Error::Decrypt)?,
        })
    }
}

impl std::fmt::Debug for AgentSecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AgentSecretKey(..)")
    }
}

/// Seals a Drive Key, and the Drive's name, to an Agent's public key, for `drive_id` at
/// `generation`.
///
/// # Errors
///
/// Returns [`Error::Encrypt`] if `public_key` is not a usable X25519 key.
pub fn seal_drive_key(
    public_key: &[u8; 32],
    drive_id: &[u8; 32],
    generation: u32,
    key: &DriveKey,
    name: &str,
) -> Result<Vec<u8>> {
    let mut plain = Vec::with_capacity(32 + name.len());
    plain.extend_from_slice(&key.0);
    plain.extend_from_slice(name.as_bytes());
    let mut rng = rand_core::UnwrapErr(rand_core::OsRng);
    seal(public_key, &info(drive_id, generation), &plain, &mut rng)
}

/// The HPKE `info` for one Drive at one generation.
fn info(drive_id: &[u8; 32], generation: u32) -> Vec<u8> {
    let mut info = Vec::with_capacity(INFO_AGENT_DRIVE_KEY.len() + 32 + 4);
    info.extend_from_slice(INFO_AGENT_DRIVE_KEY);
    info.extend_from_slice(drive_id);
    info.extend_from_slice(&generation.to_be_bytes());
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sealed_drive_key_opens_to_the_key_and_name_with_the_agents_secret_key() {
        let agent = AgentSecretKey::generate();
        let key = DriveKey::generate();
        let drive = [7u8; 32];

        let sealed = seal_drive_key(&agent.public_key(), &drive, 1, &key, "Notes").unwrap();
        let opened = agent.open_drive_key(&drive, 1, &sealed).unwrap();

        assert_eq!(opened.key.to_bytes(), key.to_bytes());
        assert_eq!(opened.name, "Notes");
        assert!(
            !sealed.windows(32).any(|w| w == key.to_bytes()),
            "the sealed key holds no plaintext Drive Key"
        );
    }

    #[test]
    fn a_sealed_drive_key_opens_only_for_its_agent_drive_and_generation() {
        let agent = AgentSecretKey::generate();
        let drive = [7u8; 32];
        let sealed = seal_drive_key(
            &agent.public_key(),
            &drive,
            1,
            &DriveKey::generate(),
            "Notes",
        )
        .unwrap();

        let refused = [
            AgentSecretKey::generate().open_drive_key(&drive, 1, &sealed),
            agent.open_drive_key(&[8u8; 32], 1, &sealed),
            agent.open_drive_key(&drive, 2, &sealed),
        ];
        let mut tampered = sealed.clone();
        tampered[40] ^= 1;

        for result in refused {
            assert!(matches!(result, Err(Error::Decrypt)));
        }
        assert!(matches!(
            agent.open_drive_key(&drive, 1, &tampered),
            Err(Error::Decrypt)
        ));
        assert!(matches!(
            agent.open_drive_key(&drive, 1, &sealed[..10]),
            Err(Error::Decrypt)
        ));
    }

    #[test]
    fn an_agent_secret_key_round_trips_through_bytes() {
        let agent = AgentSecretKey::generate();
        let again = AgentSecretKey::from_bytes(agent.to_bytes());
        assert_eq!(again.public_key(), agent.public_key());
    }
}
