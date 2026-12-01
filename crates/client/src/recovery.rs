use anyhow::Result;
use sha2::{Digest, Sha256};
use slashfs_core::crypto::MasterKey;

use crate::drives::DriveDirectory;
use crate::keys::MasterKeys;

pub const WORDS: usize = 24;

pub const CODE_CHARACTERS: usize = 56;

const CHECKSUM_BYTES: usize = 3;

const GROUP: usize = 4;

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A Master Key written out as the Recovery Key, as 24 words and as a code. Its `Debug` output
/// leaves the key out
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RecoveryKeyError {
    #[error("it has {found} words, but a Recovery Key has {WORDS}")]
    WordCount { found: usize },
    #[error("word {position} is not a Recovery Key word")]
    UnknownWord { position: usize },
    #[error("its words do not fit together; check each one for a typo")]
    WordsDontFit,
    #[error("the code has {found} characters, but a Recovery Key's code has {CODE_CHARACTERS}")]
    CodeLength { found: usize },
    #[error("character {position} of the code can't be in a Recovery Key's code")]
    CodeCharacter { position: usize },
    #[error("the code's checksum does not match; check each character for a typo")]
    CodeChecksum,
}

impl RecoveryKey {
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

    #[must_use]
    pub fn words(&self) -> &[String] {
        &self.words
    }

    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }

    /// Reads either form. Text with a digit or a dash, or with no spaces, is read as the code,
    /// anything else as words
    pub fn parse(text: &str) -> Result<MasterKey, RecoveryKeyError> {
        let has_code_characters = text.chars().any(|c| c.is_ascii_digit() || c == '-');
        if has_code_characters || text.split_whitespace().count() <= 1 {
            parse_code(text)
        } else {
            parse_words(text)
        }
    }
}

fn parse_words(text: &str) -> Result<MasterKey, RecoveryKeyError> {
    let words: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
    if words.len() != WORDS {
        return Err(RecoveryKeyError::WordCount { found: words.len() });
    }
    let mnemonic = bip39::Mnemonic::parse_in_normalized(bip39::Language::English, &words.join(" "))
        .map_err(|e| match e {
            bip39::Error::UnknownWord(i) => RecoveryKeyError::UnknownWord { position: i + 1 },
            _ => RecoveryKeyError::WordsDontFit,
        })?;
    let (entropy, len) = mnemonic.to_entropy_array();
    let bytes: [u8; 32] = entropy[..len]
        .try_into()
        .map_err(|_| RecoveryKeyError::WordsDontFit)?;
    Ok(MasterKey::from_bytes(bytes))
}

fn checksum(key: &[u8; 32]) -> [u8; CHECKSUM_BYTES] {
    let digest = Sha256::digest(key);
    let mut sum = [0u8; CHECKSUM_BYTES];
    sum.copy_from_slice(&digest[..CHECKSUM_BYTES]);
    sum
}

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
    let (key, sum) = bytes.split_at(32);
    let key: [u8; 32] = key.try_into().expect("35 bytes hold a 32-byte key");
    if sum != checksum(&key) {
        return Err(RecoveryKeyError::CodeChecksum);
    }
    Ok(MasterKey::from_bytes(key))
}

pub fn recovery_key(
    directory: &dyn DriveDirectory,
    keys: &MasterKeys,
) -> Result<Option<RecoveryKey>> {
    let account = directory.account()?;
    Ok(keys
        .load(&account.user_id)?
        .map(|master| RecoveryKey::of(&master)))
}

/// Whether to remind the user to copy their Recovery Key: this device keeps the Master Key, the
/// account has opened Drives on at most one device, and the user hasn't copied it
pub fn reminds(directory: &dyn DriveDirectory, keys: &MasterKeys) -> Result<bool> {
    let account = directory.account()?;
    if account.recovery_key_copied || account.devices >= 2 {
        return Ok(false);
    }
    Ok(keys.load(&account.user_id)?.is_some())
}
