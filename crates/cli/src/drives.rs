use anyhow::{Context, Result};
use slashfs_client::Network;
use slashfs_client::keys::MasterKeys;
use slashfs_core::Head;

pub use slashfs_client::drives::{
    CoordinatorDirectory, DEFAULT_DRIVE_NAME, NamedDrive, check_name, init, open_in, recover,
};

/// Signs in as the account, refusing while an Agent token is set
pub fn signed_in(network: Network) -> Result<(CoordinatorDirectory, MasterKeys)> {
    slashfs_client::drives::signed_in(network, crate::signed_in::account()?)
}

pub fn open_signed_in(network: Network, workspace: Option<&str>, name: &str) -> Result<NamedDrive> {
    check_name(name)?;
    let (directory, keys) = signed_in(network)?;
    open_in(&directory, &keys, workspace, name)
}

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
