use rand::RngCore;

use super::hpke::{open, seal};
use super::{DriveKey, UnwrappedDriveKey};
use crate::error::{Error, Result};

const INFO_AGENT_DRIVE_KEY: &[u8] = b"slashfs/v1/agent-drive-key";

/// An Agent's X25519 secret key. It lives only in the Agent token, and `Debug` leaves it out
pub struct AgentSecretKey([u8; 32]);

impl AgentSecretKey {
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

    #[must_use]
    pub fn public_key(&self) -> [u8; 32] {
        let secret = x25519_dalek::StaticSecret::from(self.0);
        x25519_dalek::PublicKey::from(&secret).to_bytes()
    }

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

/// Seals a Drive Key and the Drive's name to an Agent's public key with HPKE. It opens only for
/// `drive_id` at `generation`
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
