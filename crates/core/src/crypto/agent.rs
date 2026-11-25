//! Drive Keys sealed to an Agent (SPEC §5.1, ADR-0018).
//!
//! An Agent has an X25519 key pair of its own, which the Admin's Mac makes. The Mac seals
//! each chosen Drive's Drive Key, with the Drive's name, to the Agent's public key with HPKE
//! (RFC 9180) in base mode: DHKEM(X25519, HKDF-SHA256), HKDF-SHA256 and ChaCha20-Poly1305.
//! The HPKE `info` names the Drive and its Drive Key Generation, so a sealed key opens only
//! for the Drive and generation it was sealed for, and the Coordinator can't pass one
//! Drive's key off as another's.
//!
//! A sealed key is HPKE's 32-byte encapsulated key followed by the ciphertext.

use hpke::aead::ChaCha20Poly1305;
use hpke::kdf::HkdfSha256;
use hpke::kem::X25519HkdfSha256;
use hpke::{Deserializable, OpModeR, OpModeS, Serializable};
use rand::RngCore;

use super::{DriveKey, UnwrappedDriveKey};
use crate::error::{Error, Result};

type Kem = X25519HkdfSha256;

/// The length of HPKE's encapsulated key for X25519, in bytes.
const ENC_LEN: usize = 32;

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

/// HPKE base-mode single-shot seal, as `enc || ciphertext`, with no associated data.
fn seal<R: rand_core::CryptoRng + rand_core::RngCore>(
    public_key: &[u8; 32],
    info: &[u8],
    plaintext: &[u8],
    rng: &mut R,
) -> Result<Vec<u8>> {
    let recipient =
        <Kem as hpke::Kem>::PublicKey::from_bytes(public_key).map_err(|_| Error::Encrypt)?;
    let (enc, ciphertext) = hpke::single_shot_seal::<ChaCha20Poly1305, HkdfSha256, Kem, R>(
        &OpModeS::Base,
        &recipient,
        info,
        plaintext,
        &[],
        rng,
    )
    .map_err(|_| Error::Encrypt)?;
    let mut out = Vec::with_capacity(ENC_LEN + ciphertext.len());
    out.extend_from_slice(&enc.to_bytes());
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Opens what [`seal`] sealed to `secret_key`'s public half with the same `info`.
fn open(secret_key: &[u8; 32], info: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
    let (enc, ciphertext) = sealed.split_at_checked(ENC_LEN).ok_or(Error::Decrypt)?;
    let secret =
        <Kem as hpke::Kem>::PrivateKey::from_bytes(secret_key).map_err(|_| Error::Decrypt)?;
    let enc = <Kem as hpke::Kem>::EncappedKey::from_bytes(enc).map_err(|_| Error::Decrypt)?;
    hpke::single_shot_open::<ChaCha20Poly1305, HkdfSha256, Kem>(
        &OpModeR::Base,
        &secret,
        &enc,
        info,
        ciphertext,
        &[],
    )
    .map_err(|_| Error::Decrypt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hpke::Kem as _;

    /// RFC 9180 Appendix A.2.1: DHKEM(X25519, HKDF-SHA256), HKDF-SHA256, ChaCha20Poly1305,
    /// base mode, and its first encryption (sequence number 0), which is what a single-shot
    /// seal makes.
    mod rfc9180 {
        pub const INFO: &str = "4f6465206f6e2061204772656369616e2055726e";
        pub const IKM_E: &str = "909a9b35d3dc4713a5e72a4da274b55d3d3821a37e5d099e74a647db583a904b";
        pub const IKM_R: &str = "1ac01f181fdf9f352797655161c58b75c656a6cc2716dcb66372da835542e1df";
        pub const PK_RM: &str = "4310ee97d88cc1f088a5576c77ab0cf5c3ac797f3d95139c6c84b5429c59662a";
        pub const SK_RM: &str = "8057991eef8f1f1af18f4a9491d16a1ce333f695d4db8e38da75975c4478e0fb";
        pub const ENC: &str = "1afa08d3dec047a643885163f1180476fa7ddb54c6a8029ea33f95796bf2ac4a";
        pub const PT: &str = "4265617574792069732074727574682c20747275746820626561757479";
        pub const AAD: &str = "436f756e742d30";
        pub const CT: &str = "1c5250d8034ec2b784ba2cfd69dbdb8af406cfe3ff938e131f0def8c8b60b4db\
                              21993c62ce81883d2dd1b51a28";
    }

    fn unhex(text: &str) -> Vec<u8> {
        hex::decode(text.replace(' ', "")).expect("test vectors are hex")
    }

    fn key32(text: &str) -> [u8; 32] {
        unhex(text).try_into().expect("a 32-byte test vector")
    }

    /// A "random" source that hands out the vector's ephemeral key material, so the seal is
    /// the RFC's.
    struct Fixed(Vec<u8>);

    impl rand_core::RngCore for Fixed {
        fn next_u32(&mut self) -> u32 {
            unimplemented!("HPKE only fills bytes")
        }
        fn next_u64(&mut self) -> u64 {
            unimplemented!("HPKE only fills bytes")
        }
        fn fill_bytes(&mut self, dest: &mut [u8]) {
            let taken: Vec<u8> = self.0.drain(..dest.len()).collect();
            dest.copy_from_slice(&taken);
        }
    }

    impl rand_core::CryptoRng for Fixed {}

    #[test]
    fn the_recipient_key_pair_derives_as_rfc_9180_says() {
        let (secret, public) = Kem::derive_keypair(&unhex(rfc9180::IKM_R));

        assert_eq!(secret.to_bytes().as_slice(), unhex(rfc9180::SK_RM));
        assert_eq!(public.to_bytes().as_slice(), unhex(rfc9180::PK_RM));
        assert_eq!(
            AgentSecretKey::from_bytes(key32(rfc9180::SK_RM)).public_key(),
            key32(rfc9180::PK_RM),
            "an Agent's public key is the X25519 public key HPKE uses"
        );
    }

    #[test]
    fn sealing_with_the_rfc_9180_ephemeral_key_gives_its_encapsulated_key_and_ciphertext() {
        let plaintext = unhex(rfc9180::PT);
        let sealed = seal_with_aad(&key32(rfc9180::PK_RM), &plaintext, &unhex(rfc9180::AAD));

        let (enc, ciphertext) = sealed.split_at(ENC_LEN);
        assert_eq!(enc, unhex(rfc9180::ENC));
        assert_eq!(ciphertext, unhex(rfc9180::CT));
    }

    #[test]
    fn the_rfc_9180_ciphertext_opens_to_its_plaintext() {
        let secret = <Kem as hpke::Kem>::PrivateKey::from_bytes(&unhex(rfc9180::SK_RM)).unwrap();
        let enc = <Kem as hpke::Kem>::EncappedKey::from_bytes(&unhex(rfc9180::ENC)).unwrap();

        let opened = hpke::single_shot_open::<ChaCha20Poly1305, HkdfSha256, Kem>(
            &OpModeR::Base,
            &secret,
            &enc,
            &unhex(rfc9180::INFO),
            &unhex(rfc9180::CT),
            &unhex(rfc9180::AAD),
        )
        .expect("the vector opens");

        assert_eq!(opened, unhex(rfc9180::PT));
    }

    /// The vector seals with associated data, which slashfs's seals don't use.
    fn seal_with_aad(public_key: &[u8; 32], plaintext: &[u8], aad: &[u8]) -> Vec<u8> {
        let recipient = <Kem as hpke::Kem>::PublicKey::from_bytes(public_key).unwrap();
        let mut rng = Fixed(unhex(rfc9180::IKM_E));
        let (enc, ciphertext) = hpke::single_shot_seal::<ChaCha20Poly1305, HkdfSha256, Kem, _>(
            &OpModeS::Base,
            &recipient,
            &unhex(rfc9180::INFO),
            plaintext,
            aad,
            &mut rng,
        )
        .unwrap();
        [enc.to_bytes().as_slice(), &ciphertext].concat()
    }

    #[test]
    fn our_seal_is_hpke_base_mode_with_no_associated_data() {
        let mut rng = Fixed(unhex(rfc9180::IKM_E));
        let ours = seal(
            &key32(rfc9180::PK_RM),
            &unhex(rfc9180::INFO),
            &unhex(rfc9180::PT),
            &mut rng,
        )
        .unwrap();

        assert_eq!(
            open(&key32(rfc9180::SK_RM), &unhex(rfc9180::INFO), &ours).unwrap(),
            unhex(rfc9180::PT)
        );
        assert_eq!(&ours[..ENC_LEN], unhex(rfc9180::ENC).as_slice());
    }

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
