//! The Recovery Key: the Master Key written out as 24 BIP39 words and as a code with a
//! checksum (SPEC §5.1, ADR-0019).

use slashfs_client::recovery::{RecoveryKey, RecoveryKeyError};
use slashfs_core::crypto::MasterKey;

/// A Master Key of the bytes 0 to 31.
fn counting_key() -> MasterKey {
    let mut bytes = [0u8; 32];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::try_from(i).unwrap();
    }
    MasterKey::from_bytes(bytes)
}

/// Why `text` is not a Recovery Key.
fn refused(text: &str) -> RecoveryKeyError {
    RecoveryKey::parse(text).expect_err("the text was taken as a Recovery Key")
}

#[test]
fn the_words_are_the_master_key_as_its_bip39_mnemonic() {
    // The BIP39 reference vector for 256 bits of zeros.
    let key = RecoveryKey::of(&MasterKey::from_bytes([0; 32]));

    let mut expected = vec!["abandon"; 23];
    expected.push("art");
    assert_eq!(key.words(), expected);
}

#[test]
fn the_code_is_the_master_key_and_a_checksum_in_crockford_base32_groups_of_four() {
    // Worked out apart from this code: the 32 bytes and the first 3 bytes of their SHA-256,
    // as 56 Crockford base32 characters.
    assert_eq!(
        RecoveryKey::of(&MasterKey::from_bytes([0; 32])).code(),
        "0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-0006-CT3T"
    );
    assert_eq!(
        RecoveryKey::of(&counting_key()).code(),
        "000G-40R4-0M30-E209-185G-R38E-1W81-24GK-2GAH-C5RR-34D1-P70X-3RFP-63ED"
    );
}

#[test]
fn the_words_and_the_code_both_give_back_the_same_master_key() {
    let master = MasterKey::generate();
    let key = RecoveryKey::of(&master);

    let from_words = RecoveryKey::parse(&key.words().join(" ")).unwrap();
    let from_code = RecoveryKey::parse(key.code()).unwrap();

    assert_eq!(from_words.to_bytes(), master.to_bytes());
    assert_eq!(from_code.to_bytes(), master.to_bytes());
}

#[test]
fn words_may_be_typed_in_any_case_and_spacing() {
    let typed = format!("  {}ART\n", "Abandon  ".repeat(23));

    assert_eq!(RecoveryKey::parse(&typed).unwrap().to_bytes(), [0; 32]);
}

#[test]
fn the_code_may_be_typed_in_lowercase_without_dashes_and_with_letters_that_look_like_digits() {
    let code = "000g40r40m30e209185gr38e1w8124gk2gahc5rr34d1p70x3rfp63ed";
    // Crockford base32 reads O as 0, and I and L as 1.
    let confusable = "OOOG-40R4-OM30-E209-L85G-R38E-IW8I-24GK-2GAH-C5RR-34D1-P70X-3RFP-63ED";

    for typed in [code, confusable, &format!("  {code}  ")] {
        assert_eq!(
            RecoveryKey::parse(typed).unwrap().to_bytes(),
            counting_key().to_bytes(),
            "{typed}"
        );
    }
}

#[test]
fn a_code_with_a_mistyped_character_fails_its_checksum() {
    let code = RecoveryKey::of(&counting_key()).code().to_string();
    // Its fifth character, "4", typed as "5".
    let typo = code.replacen("000G-40R4", "000G-50R4", 1);

    assert_eq!(refused(&typo), RecoveryKeyError::CodeChecksum);
}

#[test]
fn a_code_of_the_wrong_length_or_with_a_character_that_cant_be_in_one_is_refused() {
    let code = RecoveryKey::of(&counting_key()).code().to_string();

    assert_eq!(
        refused(&code[..code.len() - 1]),
        RecoveryKeyError::CodeLength { found: 55 }
    );
    // "U" is not in Crockford base32. Counted without dashes, it is character 6.
    assert_eq!(
        refused(&code.replacen("000G-40R4", "000G-4UR4", 1)),
        RecoveryKeyError::CodeCharacter { position: 6 }
    );
}

#[test]
fn words_that_arent_a_recovery_key_say_what_is_wrong() {
    assert_eq!(
        refused(&"abandon ".repeat(12)),
        RecoveryKeyError::WordCount { found: 12 }
    );
    assert_eq!(
        refused(&format!("{}notaword", "abandon ".repeat(23))),
        RecoveryKeyError::UnknownWord { position: 24 }
    );
    // The last word carries the checksum: "abandon" there does not fit.
    assert_eq!(
        refused(&"abandon ".repeat(24)),
        RecoveryKeyError::WordsDontFit
    );
}

#[test]
fn its_debug_output_leaves_the_key_out() {
    let key = RecoveryKey::of(&MasterKey::from_bytes([0; 32]));

    let shown = format!("{key:?}");

    assert!(!shown.contains("abandon"), "{shown}");
    assert!(!shown.contains("0000"), "{shown}");
}
