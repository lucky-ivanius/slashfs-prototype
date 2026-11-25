//! The Recovery Key: the user's Master Key written out for them to keep (SPEC §5.1, §5.8,
//! ADR-0019).
//!
//! It has two forms that stand for the same 256 bits, and the user may keep either:
//!
//! - **24 words**: the Master Key as its BIP39 English mnemonic. The last word carries
//!   BIP39's 8-bit checksum.
//! - **The code**: the Master Key followed by the first 3 bytes of its SHA-256, 35 bytes in
//!   all, as 56 Crockford base32 characters in groups of 4, such as `000G-40R4-…-63ED`.
//!   Reading it ignores case, dashes and spaces, and reads `O` as `0` and `I` and `L` as `1`.
//!
//! [`RecoveryKey::parse`] reads either form back. A wrong word, a wrong character or a bad
//! checksum is a [`RecoveryKeyError`] that says which, so a typo is caught before anything
//! is asked of the Coordinator.
//!
//! Onboarding never shows it. [`recovery_key`] reads it for "Show Recovery Key", and
//! [`reminds`] says whether to remind the user to copy it: while their account has opened
//! Drives on only one device and they haven't copied it, which [`mark_copied`] records.
//! [`crate::drives::recover`] puts a Master Key back on a device from it.

use anyhow::Result;
use sha2::{Digest, Sha256};
use slashfs_core::crypto::MasterKey;

use crate::drives::DriveDirectory;
use crate::keys::MasterKeys;

/// How many words the Recovery Key has: BIP39 for 256 bits.
pub const WORDS: usize = 24;

/// How many characters the code has, without its dashes.
pub const CODE_CHARACTERS: usize = 56;

/// How many bytes of SHA-256 the code carries as its checksum.
const CHECKSUM_BYTES: usize = 3;

/// How many characters each dash-separated group of the code has.
const GROUP: usize = 4;

/// Crockford's base32 alphabet: the digits and the letters but I, L, O and U.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A Master Key written out as the Recovery Key, in both forms. Its `Debug` output leaves
/// the key out.
#[derive(Clone, PartialEq, Eq)]
pub struct RecoveryKey {
    words: Vec<String>,
    code: String,
}

impl std::fmt::Debug for RecoveryKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RecoveryKey(..)")
    }
}

/// Why text is not a Recovery Key, for a front end to word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RecoveryKeyError {
    /// It reads as words, but not 24 of them.
    #[error("it has {found} words, but a Recovery Key has {WORDS}")]
    WordCount {
        /// How many words it has.
        found: usize,
    },
    /// A word is not one of BIP39's English words.
    #[error("word {position} is not a Recovery Key word")]
    UnknownWord {
        /// Which word, counted from 1.
        position: usize,
    },
    /// Every word is a Recovery Key word, but the last one's checksum does not match:
    /// one of them is mistyped.
    #[error("its words do not fit together; check each one for a typo")]
    WordsDontFit,
    /// It reads as a code, but not one of 56 characters.
    #[error("the code has {found} characters, but a Recovery Key's code has {CODE_CHARACTERS}")]
    CodeLength {
        /// How many characters it has, without dashes and spaces.
        found: usize,
    },
    /// A character can't be in a code.
    #[error("character {position} of the code can't be in a Recovery Key's code")]
    CodeCharacter {
        /// Which character, counted from 1 without dashes and spaces.
        position: usize,
    },
    /// The code's checksum does not match: a character is mistyped.
    #[error("the code's checksum does not match; check each character for a typo")]
    CodeChecksum,
}

impl RecoveryKey {
    /// `master` as the Recovery Key.
    #[must_use]
    pub fn of(master: &MasterKey) -> Self {
        let bytes = master.to_bytes();
        let words = bip39::Mnemonic::from_entropy(&bytes)
            .expect("32 bytes is valid BIP39 entropy")
            .words()
            .map(str::to_string)
            .collect();
        Self {
            words,
            code: encode_code(&bytes),
        }
    }

    /// The 24 words, in order.
    #[must_use]
    pub fn words(&self) -> &[String] {
        &self.words
    }

    /// The code, in groups of 4 characters separated by dashes.
    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }

    /// The Master Key that `text` spells, as the 24 words or as the code.
    ///
    /// Text with a digit or a dash in it, or with no spaces, is read as the code; anything
    /// else as words.
    ///
    /// # Errors
    ///
    /// Returns a [`RecoveryKeyError`] saying what is wrong if `text` is neither form, or its
    /// checksum does not match.
    pub fn parse(text: &str) -> Result<MasterKey, RecoveryKeyError> {
        let has_code_characters = text.chars().any(|c| c.is_ascii_digit() || c == '-');
        if has_code_characters || text.split_whitespace().count() <= 1 {
            parse_code(text)
        } else {
            parse_words(text)
        }
    }
}

/// The Master Key that 24 BIP39 words spell. Case and spacing do not matter.
fn parse_words(text: &str) -> Result<MasterKey, RecoveryKeyError> {
    let words: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
    if words.len() != WORDS {
        return Err(RecoveryKeyError::WordCount { found: words.len() });
    }
    let mnemonic = bip39::Mnemonic::parse_in_normalized(bip39::Language::English, &words.join(" "))
        .map_err(|e| match e {
            bip39::Error::UnknownWord(i) => RecoveryKeyError::UnknownWord { position: i + 1 },
            // 24 words always hold 32 bytes, so only the checksum is left to fail.
            _ => RecoveryKeyError::WordsDontFit,
        })?;
    let (entropy, len) = mnemonic.to_entropy_array();
    let bytes: [u8; 32] = entropy[..len]
        .try_into()
        .map_err(|_| RecoveryKeyError::WordsDontFit)?;
    Ok(MasterKey::from_bytes(bytes))
}

/// The first bytes of the SHA-256 of `key`, which the code carries after it.
fn checksum(key: &[u8; 32]) -> [u8; CHECKSUM_BYTES] {
    let digest = Sha256::digest(key);
    let mut sum = [0u8; CHECKSUM_BYTES];
    sum.copy_from_slice(&digest[..CHECKSUM_BYTES]);
    sum
}

/// `key` and its checksum as the code: 280 bits, 5 at a time, most significant first.
fn encode_code(key: &[u8; 32]) -> String {
    let mut symbols = String::with_capacity(CODE_CHARACTERS + CODE_CHARACTERS / GROUP);
    let mut buffer: u16 = 0;
    let mut bits = 0;
    let mut written = 0usize;
    for &byte in key.iter().chain(checksum(key).iter()) {
        buffer = (buffer << 8) | u16::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let symbol = usize::from((buffer >> bits) & 0x1f);
            if written > 0 && written.is_multiple_of(GROUP) {
                symbols.push('-');
            }
            symbols.push(char::from(ALPHABET[symbol]));
            written += 1;
        }
        buffer &= (1 << bits) - 1;
    }
    symbols
}

/// The value of a code character, reading `O` as 0 and `I` and `L` as 1 in either case.
fn symbol_value(c: char) -> Option<u8> {
    let c = match c.to_ascii_uppercase() {
        'O' => '0',
        'I' | 'L' => '1',
        other => other,
    };
    let byte = u8::try_from(c).ok()?;
    ALPHABET
        .iter()
        .position(|&a| a == byte)
        .and_then(|i| u8::try_from(i).ok())
}

/// The Master Key the code spells, once its checksum matches.
fn parse_code(text: &str) -> Result<MasterKey, RecoveryKeyError> {
    let characters: Vec<char> = text
        .chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .collect();
    if characters.len() != CODE_CHARACTERS {
        return Err(RecoveryKeyError::CodeLength {
            found: characters.len(),
        });
    }
    let mut bytes = Vec::with_capacity(32 + CHECKSUM_BYTES);
    let mut buffer: u16 = 0;
    let mut bits = 0;
    for (i, &c) in characters.iter().enumerate() {
        let value = symbol_value(c).ok_or(RecoveryKeyError::CodeCharacter { position: i + 1 })?;
        buffer = (buffer << 5) | u16::from(value);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push(u8::try_from(buffer >> bits).expect("8 bits fit a byte"));
            buffer &= (1 << bits) - 1;
        }
    }
    // 56 characters are exactly 280 bits, so none are left over.
    let (key, sum) = bytes.split_at(32);
    let key: [u8; 32] = key.try_into().expect("35 bytes hold a 32-byte key");
    if sum != checksum(&key) {
        return Err(RecoveryKeyError::CodeChecksum);
    }
    Ok(MasterKey::from_bytes(key))
}

/// The Recovery Key of the Master Key this device keeps for the signed-in account, if it
/// keeps one, for "Show Recovery Key".
///
/// # Errors
///
/// Returns an error if the Coordinator or the secret store fails.
pub fn recovery_key(
    directory: &dyn DriveDirectory,
    keys: &MasterKeys,
) -> Result<Option<RecoveryKey>> {
    let account = directory.account()?;
    Ok(keys
        .load(&account.user_id)?
        .map(|master| RecoveryKey::of(&master)))
}

/// Records that the user copied their Recovery Key, so no device reminds them again.
///
/// # Errors
///
/// Returns an error if the Coordinator fails.
pub fn mark_copied(directory: &dyn DriveDirectory) -> Result<()> {
    directory.mark_recovery_key_copied()
}

/// Whether to remind the user to copy their Recovery Key: this device keeps the account's
/// Master Key, the account has opened Drives on at most one device, and the user hasn't
/// copied it. Once a second device opens a Drive, losing one no longer loses the Drives.
///
/// # Errors
///
/// Returns an error if the Coordinator or the secret store fails.
pub fn reminds(directory: &dyn DriveDirectory, keys: &MasterKeys) -> Result<bool> {
    let account = directory.account()?;
    if account.recovery_key_copied || account.devices >= 2 {
        return Ok(false);
    }
    Ok(keys.load(&account.user_id)?.is_some())
}
