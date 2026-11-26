//! HPKE (RFC 9180) in base mode, single-shot, with the suite slashfs seals to X25519 keys
//! with: DHKEM(X25519, HKDF-SHA256), HKDF-SHA256 and ChaCha20-Poly1305 (ADR-0016, ADR-0018).
//! It seals Drive Keys to Agents ([`super::agent`]) and Workspace Keys to Members
//! ([`super::member`]).
//!
//! A sealed value is HPKE's 32-byte encapsulated key followed by the ciphertext. No seal uses
//! associated data: the `info` names what was sealed, and for which Drive or Workspace.

use hpke::aead::ChaCha20Poly1305;
use hpke::kdf::HkdfSha256;
use hpke::kem::X25519HkdfSha256;
use hpke::{Deserializable, OpModeR, OpModeS, Serializable};

use crate::error::{Error, Result};

type Kem = X25519HkdfSha256;

/// The length of HPKE's encapsulated key for X25519, in bytes.
pub(super) const ENC_LEN: usize = 32;

/// HPKE base-mode single-shot seal, as `enc || ciphertext`, with no associated data.
pub(super) fn seal<R: rand_core::CryptoRng + rand_core::RngCore>(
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
pub(super) fn open(secret_key: &[u8; 32], info: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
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
    use crate::crypto::agent::AgentSecretKey;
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
}
