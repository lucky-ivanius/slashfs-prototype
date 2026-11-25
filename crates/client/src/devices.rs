//! This device's random device ID (SPEC §4.2, §5.8).
//!
//! The Coordinator records the ID of each device that opens one of the account's Drives, so
//! a front end can tell when the account is on only one device and remind the user to copy
//! their Recovery Key ([`crate::recovery::reminds`]). The ID is 16 random bytes, made the
//! first time it is needed and kept in the device's [`SecretStore`] under
//! [`SecretKind::DeviceId`], one per Clerk app. It names nothing about the device, and it
//! stays on the device: the macOS app keeps it out of iCloud Keychain.

use anyhow::{Result, anyhow};
use rand::RngCore;

use crate::drives::DriveDirectory;
use crate::secrets::{SecretKind, SecretStore};
use crate::sign_in::ClerkApp;

/// A device's random ID.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeviceId([u8; 16]);

impl std::fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DeviceId({})", crate::hex(&self.0))
    }
}

impl DeviceId {
    /// The ID's bytes, as the Coordinator records them.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

/// This device's ID for `app`, made and kept in `secrets` the first time.
///
/// # Errors
///
/// Returns an error if the store fails or the ID it keeps is damaged.
pub fn this_device(app: &ClerkApp, secrets: &dyn SecretStore) -> Result<DeviceId> {
    let account = app.account();
    if let Some(bytes) = secrets.load(SecretKind::DeviceId, &account)? {
        let bytes: [u8; 16] = bytes
            .try_into()
            .map_err(|_| anyhow!("the stored device ID is damaged"))?;
        return Ok(DeviceId(bytes));
    }
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    secrets.save(SecretKind::DeviceId, &account, &bytes)?;
    Ok(DeviceId(bytes))
}

/// Tells the Coordinator that this device opened one of the account's Drives. Telling it
/// again changes nothing.
///
/// # Errors
///
/// Returns an error if the secret store or the Coordinator fails.
pub fn record_this_device(
    directory: &dyn DriveDirectory,
    app: &ClerkApp,
    secrets: &dyn SecretStore,
) -> Result<()> {
    let device = this_device(app, secrets)?;
    directory.record_device(device.as_bytes())
}
