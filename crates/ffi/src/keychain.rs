//! Where the macOS app keeps its secrets: the data protection keychain, under the app's own
//! access group (ADR-0013).
//!
//! Each [`SecretKind`] is its own service, named after the app's bundle ID, so the Debug
//! and Release builds keep theirs apart as well as in separate access groups. The CLI keeps
//! its secrets in the legacy keychain, which a data protection keychain query never reads,
//! so the two front ends never share a sign-in or prompt for each other's items.
//!
//! The Master Key is a synchronizable item, so iCloud Keychain carries it to every Mac on the
//! user's Apple Account (ADR-0019). The session and the device ID stay on this Mac. Reads and
//! deletes of the Master Key match it synced or not, so a key kept before it synced is still
//! found.
//!
//! A Debug build signed ad hoc, with no team, has no access group, and the data protection
//! keychain refuses it. It keeps its secrets in the login keychain instead, under the same
//! services, where nothing syncs. Those still differ from the CLI's, so neither front end reads the other's
//! items, but macOS may ask for the login password after each rebuild, since the item trusts
//! the build that made it.

use anyhow::{Result, anyhow};
use security_framework::passwords::{
    PasswordOptions, delete_generic_password_options, generic_password,
    set_generic_password_options,
};
use slashfs_client::{SecretKind, SecretStore};

/// `errSecItemNotFound`.
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

/// The app's keychain items.
#[derive(Debug, Clone)]
pub(crate) struct AppKeychain {
    access_group: Option<String>,
    service_prefix: String,
}

impl AppKeychain {
    /// The items whose services start with `service_prefix`, such as the app's bundle ID: in
    /// the data protection keychain under `access_group`, or with none, in the login
    /// keychain.
    pub(crate) fn new(access_group: Option<String>, service_prefix: String) -> Self {
        Self {
            access_group,
            service_prefix,
        }
    }

    /// The service secrets of `kind` are kept under.
    fn service(&self, kind: SecretKind) -> String {
        let name = match kind {
            SecretKind::Session => "session",
            SecretKind::MasterKey => "master-key",
            SecretKind::DeviceId => "device-id",
        };
        format!("{}.{name}", self.service_prefix)
    }

    /// The query for the item of `kind` under `account`. With `saving`, a Master Key is
    /// kept synchronizable; otherwise it is matched synced or not.
    fn options(&self, kind: SecretKind, account: &str, saving: bool) -> PasswordOptions {
        let mut options = PasswordOptions::new_generic_password(&self.service(kind), account);
        if let Some(access_group) = &self.access_group {
            options.use_protected_keychain();
            options.set_access_group(access_group);
            if kind == SecretKind::MasterKey {
                options.set_access_synchronized(saving.then_some(true));
            }
        }
        options
    }
}

/// What secrets of `kind` are, for messages.
fn description(kind: SecretKind) -> &'static str {
    match kind {
        SecretKind::Session => "the sign-in session",
        SecretKind::MasterKey => "the Master Key",
        SecretKind::DeviceId => "the device ID",
    }
}

impl SecretStore for AppKeychain {
    fn load(&self, kind: SecretKind, account: &str) -> Result<Option<Vec<u8>>> {
        match generic_password(self.options(kind, account, false)) {
            Ok(secret) => Ok(Some(secret)),
            Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
            Err(e) => Err(anyhow!(
                "reading {} from the Keychain: {e}",
                description(kind)
            )),
        }
    }

    fn save(&self, kind: SecretKind, account: &str, secret: &[u8]) -> Result<()> {
        set_generic_password_options(secret, self.options(kind, account, true))
            .map_err(|e| anyhow!("saving {} to the Keychain: {e}", description(kind)))
    }

    fn delete(&self, kind: SecretKind, account: &str) -> Result<()> {
        match delete_generic_password_options(self.options(kind, account, false)) {
            Err(e) if e.code() != ERR_SEC_ITEM_NOT_FOUND => Err(anyhow!(
                "deleting {} from the Keychain: {e}",
                description(kind)
            )),
            _ => Ok(()),
        }
    }
}
