//! The CLI's side of the user's Drives: signing in to them with the Keychain, and the
//! messages that name `slashfs` commands. The Drives themselves are
//! [`slashfs_client::drives`].

use anyhow::{Context, Result};
use slashfs_client::Network;
use slashfs_client::keys::MasterKeys;
use slashfs_core::Head;

use crate::keychain::Keychain;

pub use slashfs_client::drives::{
    CoordinatorDirectory, DEFAULT_DRIVE_NAME, DriveDirectory, NamedDrive, check_name, init, open,
    open_in, recover,
};

/// The user's Drives on `network`'s Coordinator, signed in with the Keychain session, and the
/// Keychain's Master Keys for that network's accounts.
///
/// # Errors
///
/// Returns an error telling the user to run `slashfs login` if they are not signed in.
pub fn signed_in(network: Network) -> Result<(CoordinatorDirectory, MasterKeys)> {
    slashfs_client::drives::signed_in(network, Keychain::shared())
}

/// The user's Drive called `name` on `network`, in `workspace` if it is given, as
/// [`open_in`] finds it through [`signed_in`].
///
/// # Errors
///
/// Same as [`open_in`], plus an error if the user is not signed in to `network`.
pub fn open_signed_in(network: Network, workspace: Option<&str>, name: &str) -> Result<NamedDrive> {
    check_name(name)?;
    let (directory, keys) = signed_in(network)?;
    open_in(&directory, &keys, workspace, name)
}

/// The Head of a Drive that has something in it.
///
/// # Errors
///
/// Returns an error saying how to fill the Drive if it has no Commit yet.
pub fn seeded_head(drive: &NamedDrive) -> Result<Head> {
    drive.head.with_context(|| {
        let name = shell_word(&drive.name);
        format!(
            "Drive {:?} has nothing in it yet; save files into it with `slashfs mount {name}`, \
             or seed it with `slashfs seed {name} <folder>`",
            drive.name,
        )
    })
}

/// `word` as one word for the shell, quoted if it needs to be.
pub fn shell_word(word: &str) -> String {
    let plain = word
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if plain {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}
