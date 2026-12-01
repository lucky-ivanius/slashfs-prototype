use std::sync::Arc;

use crate::secrets::{SecretKind, SecretStore};
use anyhow::{Result, anyhow};
use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};

const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

/// The macOS legacy Keychain, which the CLI keeps its secrets in, apart from the app's data
/// protection keychain
#[derive(Debug, Clone, Copy, Default)]
pub struct LegacyKeychain;

impl LegacyKeychain {
    #[must_use]
    pub fn shared() -> Arc<dyn SecretStore> {
        Arc::new(Self)
    }

    fn service(kind: SecretKind) -> &'static str {
        match kind {
            SecretKind::Session => "com.slashfs.session",
            SecretKind::MasterKey => "com.slashfs.master-key",
            SecretKind::DeviceId => "com.slashfs.device-id",
        }
    }

    fn description(kind: SecretKind) -> &'static str {
        match kind {
            SecretKind::Session => "the sign-in session",
            SecretKind::MasterKey => "the Master Key",
            SecretKind::DeviceId => "the device ID",
        }
    }
}

impl SecretStore for LegacyKeychain {
    fn load(&self, kind: SecretKind, account: &str) -> Result<Option<Vec<u8>>> {
        match get_generic_password(Self::service(kind), account) {
            Ok(secret) => Ok(Some(secret)),
            Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
            Err(e) => Err(anyhow!(
                "reading {} from the Keychain: {e}",
                Self::description(kind)
            )),
        }
    }

    fn save(&self, kind: SecretKind, account: &str, secret: &[u8]) -> Result<()> {
        set_generic_password(Self::service(kind), account, secret)
            .map_err(|e| anyhow!("saving {} to the Keychain: {e}", Self::description(kind)))
    }

    fn delete(&self, kind: SecretKind, account: &str) -> Result<()> {
        match delete_generic_password(Self::service(kind), account) {
            Err(e) if e.code() != ERR_SEC_ITEM_NOT_FOUND => Err(anyhow!(
                "deleting {} from the Keychain: {e}",
                Self::description(kind)
            )),
            _ => Ok(()),
        }
    }
}
