//! `slashfs init` and `slashfs recover` (issues #41 and #42): setting slashfs up on this Mac
//! and making a Drive, and putting the Master Key back from the Recovery Phrase.
//!
//! The Recovery Phrase is the Master Key in words, so it goes to exactly one place. For
//! people, `init` prints it once on stdout. Under `--json`, it is the one `recovery_phrase`
//! event, sent only when `init` made the Master Key. `recover` reads it from the terminal
//! without echoing it, or from stdin, which is how the App hands it over. No other event,
//! error or log ever carries it.

use std::io::{IsTerminal, Read, Write};

use anyhow::{Context, Result};

use crate::drives::{self, DriveDirectory, Initialized};
use crate::json::{self, Events};
use crate::keys::MasterKeyStore;
use crate::storage_backend::Network;

/// `slashfs init`: sets slashfs up on this Mac if needed, makes the Drive called `name`, and
/// shows the Recovery Phrase if this made the Master Key.
///
/// # Errors
///
/// As [`drives::init`], plus an error if the user is not signed in to `network`.
pub fn cmd_init(name: &str, network: Network) -> Result<()> {
    drives::check_name(name)?;
    let (directory, keys) = drives::signed_in(network)?;
    let made = drives::init(&directory, &keys, name)?;
    if let Some(phrase) = &made.recovery_phrase {
        show_recovery_phrase(phrase);
    }
    let name = &made.drive.name;
    eprintln!(
        "slashfs: made Drive {name:?} on {}. Mount it with `slashfs mount {}`.",
        network.label(),
        drives::shell_word(name)
    );
    Ok(())
}

/// [`cmd_init`] under `--json`: a `recovery_phrase` event if this made the Master Key, then
/// a `result` naming the Drive.
///
/// The name is checked before signing in, so a name that can't be a Drive's always ends
/// with `invalid_drive_name`.
///
/// # Errors
///
/// As [`cmd_init`]. A bad name, a name already used, and not being signed in each carry
/// their own [`json::ErrorCode`].
pub fn init_json(name: &str, network: Network, events: &mut Events<impl Write>) -> Result<()> {
    drives::check_name(name)?;
    let (directory, keys) = drives::signed_in(network)?;
    send_init(drives::init(&directory, &keys, name)?, events);
    Ok(())
}

/// Sends what `init --json` sends once `made` is made: the Recovery Phrase, if there is
/// one, then the `result`.
fn send_init(made: Initialized, events: &mut Events<impl Write>) {
    if let Some(phrase) = &made.recovery_phrase {
        events.recovery_phrase(phrase);
    }
    events.result(json::InitResult {
        name: &made.drive.name,
    });
}

/// Shows the Recovery Phrase, numbered, on stdout, and what it is for on stderr.
fn show_recovery_phrase(phrase: &str) {
    eprintln!(
        "slashfs: this is your Recovery Phrase. Write it down and keep it somewhere safe. It is \
         the only way to open your Drives on another Mac, or on this one if its Keychain loses \
         your Master Key. slashfs will not show it again.\n"
    );
    let words: Vec<&str> = phrase.split(' ').collect();
    let mut out = std::io::stdout().lock();
    for row in words.chunks(4).enumerate() {
        let (r, chunk) = row;
        let line: Vec<String> = chunk
            .iter()
            .enumerate()
            .map(|(i, word)| format!("{:>2}. {word:<10}", r * 4 + i + 1))
            .collect();
        // A closed stdout only loses the copy the user was about to see; nothing to undo.
        let _ = writeln!(out, "  {}", line.join(" ").trim_end());
    }
    let _ = writeln!(out);
}

/// `slashfs recover`: reads the Recovery Phrase, and puts the Master Key it spells on this
/// Mac once it opens one of the account's Drives.
///
/// # Errors
///
/// As [`drives::recover`], plus an error if the user is not signed in to `network` or the
/// phrase can't be read.
pub fn cmd_recover(network: Network) -> Result<()> {
    let (directory, keys) = drives::signed_in(network)?;
    let phrase = read_recovery_phrase()?;
    let names = drives::recover(&directory, &keys, &phrase)?;
    let names: Vec<String> = names.iter().map(|n| format!("{n:?}")).collect();
    eprintln!(
        "slashfs: your Master Key is on this Mac now. It opens {}.",
        names.join(", ")
    );
    Ok(())
}

/// [`cmd_recover`] under `--json`: a `result` once the Master Key is in the Keychain.
///
/// # Errors
///
/// As [`cmd_recover`]. A phrase that isn't 24 valid words, one that opens none of the
/// account's Drives, and an account with no Drives each carry their own
/// [`json::ErrorCode`].
pub fn recover_json(network: Network, events: &mut Events<impl Write>) -> Result<()> {
    let (directory, keys) = drives::signed_in(network)?;
    let phrase = read_recovery_phrase()?;
    send_recover(&directory, &keys, &phrase, events)
}

/// Recovers with `phrase`, and sends `recover --json`'s `result`.
fn send_recover(
    directory: &dyn DriveDirectory,
    keys: &dyn MasterKeyStore,
    phrase: &str,
    events: &mut Events<impl Write>,
) -> Result<()> {
    drives::recover(directory, keys, phrase)?;
    events.result(json::RecoverResult {});
    Ok(())
}

/// Reads the Recovery Phrase without echoing it, or from stdin if it is not a terminal.
fn read_recovery_phrase() -> Result<String> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return rpassword::prompt_password("Recovery Phrase (24 words, not shown as you type): ")
            .context("reading the Recovery Phrase");
    }
    read_phrase_from(stdin.lock())
}

/// Reads a Recovery Phrase from `input` until it ends.
fn read_phrase_from(mut input: impl Read) -> Result<String> {
    let mut phrase = String::new();
    input
        .read_to_string(&mut phrase)
        .context("reading the Recovery Phrase from stdin")?;
    Ok(phrase)
}

#[cfg(test)]
mod tests {
    use slashfs_core::crypto::MasterKey;

    use super::*;
    use crate::drives::testing::{FakeDirectory, MemoryKeys};

    /// The Master Key the `init-first-drive.jsonl` recording shows the phrase of.
    const RECORDED_MASTER_KEY: [u8; 32] = [
        0x5a, 0x0f, 0x3c, 0x91, 0x27, 0xe4, 0x6b, 0xd8, 0x13, 0xa7, 0x4e, 0x02, 0xf9, 0x86, 0x31,
        0xcb, 0x70, 0x1d, 0xb5, 0x48, 0xe2, 0x9f, 0x06, 0x7a, 0xc3, 0x54, 0x2b, 0xee, 0x88, 0x17,
        0x6d, 0xa0,
    ];

    /// The stream `init --json` writes once it is signed in, ending with an `error` event as
    /// `main` sends it if the command fails.
    fn init_stream(directory: &FakeDirectory, keys: &MemoryKeys, name: &str) -> String {
        let mut out = Vec::new();
        let mut events = Events::new(&mut out);
        let made = drives::init_with(directory, keys, name, || {
            MasterKey::from_bytes(RECORDED_MASTER_KEY)
        });
        match made {
            Ok(made) => send_init(made, &mut events),
            Err(err) => events.failed(&err),
        }
        String::from_utf8(out).unwrap()
    }

    /// The stream `recover --json` writes once it is signed in and has read `phrase`.
    fn recover_stream(directory: &FakeDirectory, keys: &MemoryKeys, phrase: &str) -> String {
        let mut out = Vec::new();
        let mut events = Events::new(&mut out);
        if let Err(err) = send_recover(directory, keys, phrase, &mut events) {
            events.failed(&err);
        }
        String::from_utf8(out).unwrap()
    }

    fn events(stream: &str) -> Vec<serde_json::Value> {
        stream
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn the_first_init_sends_the_recovery_phrase_once_then_the_result_as_recorded() {
        let (directory, keys) = (FakeDirectory::default(), MemoryKeys::default());

        // The App suggests the same name, and its tests check it against this recording.
        let out = init_stream(&directory, &keys, drives::DEFAULT_DRIVE_NAME);

        assert_eq!(
            out,
            include_str!("../../../fixtures/cli-json/init-first-drive.jsonl")
        );
        assert_eq!(keys.bytes(), Some(RECORDED_MASTER_KEY));
        let sent = events(&out);
        let words: Vec<&str> = sent[0]["words"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w.as_str().unwrap())
            .collect();
        assert_eq!(words.len(), 24);
        assert_eq!(
            MasterKey::from_recovery_phrase(&words.join(" "))
                .unwrap()
                .to_bytes(),
            RECORDED_MASTER_KEY
        );
    }

    #[test]
    fn a_later_init_on_a_set_up_mac_sends_no_phrase_as_recorded() {
        let (directory, keys) = (FakeDirectory::default(), MemoryKeys::default());
        init_stream(&directory, &keys, "Drive");

        let out = init_stream(&directory, &keys, "Photos");

        assert_eq!(
            out,
            include_str!("../../../fixtures/cli-json/init-another-drive.jsonl")
        );
        assert_eq!(directory.drives().len(), 2);
    }

    #[test]
    fn a_name_already_used_ends_with_drive_name_taken_as_recorded() {
        let (directory, keys) = (FakeDirectory::default(), MemoryKeys::default());
        init_stream(&directory, &keys, "Drive");
        init_stream(&directory, &keys, "Photos");

        let out = init_stream(&directory, &keys, "Photos");

        assert_eq!(
            out,
            include_str!("../../../fixtures/cli-json/init-name-taken.jsonl")
        );
        assert_eq!(directory.drives().len(), 2);
    }

    #[test]
    fn init_on_a_mac_without_the_accounts_master_key_ends_with_no_master_key_as_recorded() {
        let directory = FakeDirectory::default();
        init_stream(&directory, &MemoryKeys::default(), "Drive");

        let out = init_stream(&directory, &MemoryKeys::default(), "Photos");

        assert_eq!(
            out,
            include_str!("../../../fixtures/cli-json/init-no-master-key.jsonl")
        );
    }

    #[test]
    fn a_failed_init_never_sends_the_phrase() {
        let (directory, keys) = (FakeDirectory::default(), MemoryKeys::default());
        *directory.failing_creates.lock().unwrap() = 1;

        let out = init_stream(&directory, &keys, "Drive");

        let sent = events(&out);
        assert_eq!(sent.len(), 1, "{out}");
        assert_eq!(sent[0]["event"], "error");
        let phrase = MasterKey::from_bytes(RECORDED_MASTER_KEY).recovery_phrase();
        for word in phrase.split(' ').filter(|w| w.len() > 3) {
            assert!(!out.contains(word), "{word:?} is in {out}");
        }
    }

    #[test]
    fn recovering_with_the_phrase_ends_with_a_result_as_recorded() {
        let directory = FakeDirectory::default();
        init_stream(&directory, &MemoryKeys::default(), "Drive");
        let new_mac = MemoryKeys::default();
        let phrase = MasterKey::from_bytes(RECORDED_MASTER_KEY).recovery_phrase();

        let out = recover_stream(&directory, &new_mac, &format!("{phrase}\n"));

        assert_eq!(
            out,
            include_str!("../../../fixtures/cli-json/recover-recovered.jsonl")
        );
        assert_eq!(new_mac.bytes(), Some(RECORDED_MASTER_KEY));
    }

    #[test]
    fn a_word_that_is_not_a_recovery_phrase_word_ends_with_its_place_as_recorded() {
        let directory = FakeDirectory::default();
        init_stream(&directory, &MemoryKeys::default(), "Drive");
        let phrase = MasterKey::from_bytes(RECORDED_MASTER_KEY).recovery_phrase();
        let mut words: Vec<&str> = phrase.split(' ').collect();
        words[2] = "zzmistyped";
        let new_mac = MemoryKeys::default();

        let out = recover_stream(&directory, &new_mac, &words.join(" "));

        assert_eq!(
            out,
            include_str!("../../../fixtures/cli-json/recover-invalid-word.jsonl")
        );
        assert!(!out.contains("zzmistyped"), "{out}");
        assert_eq!(new_mac.bytes(), None);
    }

    #[test]
    fn words_that_do_not_fit_together_end_with_invalid_recovery_phrase_and_no_word() {
        let new_mac = MemoryKeys::default();

        let out = recover_stream(&FakeDirectory::default(), &new_mac, &"abandon ".repeat(24));

        let sent = events(&out);
        assert_eq!(sent.len(), 1, "{out}");
        assert_eq!(sent[0]["code"], "invalid_recovery_phrase");
        assert!(sent[0].get("word").is_none(), "{out}");
        assert!(!out.contains("abandon"), "{out}");
    }

    #[test]
    fn a_phrase_that_opens_none_of_the_drives_ends_with_wrong_recovery_phrase_as_recorded() {
        let directory = FakeDirectory::default();
        init_stream(&directory, &MemoryKeys::default(), "Drive");
        let new_mac = MemoryKeys::default();
        let someone_elses = MasterKey::generate().recovery_phrase();

        let out = recover_stream(&directory, &new_mac, &someone_elses);

        assert_eq!(
            out,
            include_str!("../../../fixtures/cli-json/recover-wrong-phrase.jsonl")
        );
        assert_eq!(new_mac.bytes(), None);
    }

    #[test]
    fn recovering_an_account_with_no_drives_ends_with_nothing_to_recover_as_recorded() {
        let phrase = MasterKey::from_bytes(RECORDED_MASTER_KEY).recovery_phrase();

        let out = recover_stream(&FakeDirectory::default(), &MemoryKeys::default(), &phrase);

        assert_eq!(
            out,
            include_str!("../../../fixtures/cli-json/recover-nothing-to-recover.jsonl")
        );
    }

    #[test]
    fn the_phrase_is_read_from_its_input_until_it_ends() {
        let phrase = MasterKey::from_bytes(RECORDED_MASTER_KEY).recovery_phrase();

        let read = read_phrase_from(format!("{phrase}\n").as_bytes()).unwrap();

        assert_eq!(read.trim_end(), phrase);
    }
}
