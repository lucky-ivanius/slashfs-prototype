use anyhow::{Result, anyhow};
use rand::RngCore;

use crate::drives::DriveDirectory;
use crate::secrets::{SecretKind, SecretStore};
use crate::sign_in::ClerkApp;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeviceId([u8; 16]);

impl std::fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DeviceId({})", crate::hex(&self.0))
    }
}

impl std::fmt::Display for DeviceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&crate::hex(&self.0))
    }
}

impl DeviceId {
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

/// This device's random ID for `app`, made and saved in `secrets` the first time it is asked for
pub fn this_device(app: &ClerkApp, secrets: &dyn SecretStore) -> Result<DeviceId> {
    let account = app.account();
    if let Some(device) = stored_device(app, secrets)? {
        return Ok(device);
    }
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    secrets.save(SecretKind::DeviceId, &account, &bytes)?;
    Ok(DeviceId(bytes))
}

/// This device's ID for `app` if it has one yet, without making one
pub fn stored_device(app: &ClerkApp, secrets: &dyn SecretStore) -> Result<Option<DeviceId>> {
    let Some(bytes) = secrets.load(SecretKind::DeviceId, &app.account())? else {
        return Ok(None);
    };
    let bytes: [u8; 16] = bytes
        .try_into()
        .map_err(|_| anyhow!("the stored device ID is damaged"))?;
    Ok(Some(DeviceId(bytes)))
}

/// Tells the Coordinator this device opened one of the account's Drives. Telling it again
/// changes nothing
pub fn record_this_device(
    directory: &dyn DriveDirectory,
    app: &ClerkApp,
    secrets: &dyn SecretStore,
) -> Result<()> {
    directory.record_device(&this_device(app, secrets)?)
}
