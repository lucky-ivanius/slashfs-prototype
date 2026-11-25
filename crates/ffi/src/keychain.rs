//! Where the macOS app keeps its secrets: the data protection keychain, under the app's own
//! access group (ADR-0013).
//!
//! Each [`SecretKind`] is its own service, named after the app's bundle ID, so the Debug
//! and Release builds keep theirs apart as well as in separate access groups. The CLI keeps
//! its secrets in the legacy keychain, which a data protection keychain query never reads,
//! so the two front ends never share a sign-in or prompt for each other's items.
//!
//! The Master Key is a synchronizable item, so iCloud Keychain carries it to every Mac on the
//! user's Apple Account (ADR-0019). The session and the device ID stay on this Mac. A Master
//! Key an earlier build kept as an item that doesn't sync is moved to a synchronizable one the
//! first time it is read, so it starts syncing too.
//!
//! A Debug build signed ad hoc, with no team, has no access group, and the data protection
//! keychain refuses it. It keeps its secrets in the login keychain instead, under the same
//! services, where nothing syncs. Those still differ from the CLI's, so neither front end
//! reads the other's items, but macOS may ask for the login password after each rebuild,
//! since the item trusts the build that made it.

use anyhow::{Result, anyhow};
use security_framework::passwords::{
    PasswordOptions, delete_generic_password_options, generic_password,
    set_generic_password_options,
};
use slashfs_client::{SecretKind, SecretStore};

/// `errSecItemNotFound`.
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

/// Which items of a kind a query matches: iCloud Keychain keeps synchronizable items apart
/// from the others, under the same service and account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Syncing {
    /// The synchronizable item.
    Synced,
    /// The item that stays on this Mac.
    Local,
    /// Either one.
    Either,
}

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

    /// Whether secrets of `kind` sync through iCloud Keychain: only the Master Key, and only
    /// in the data protection keychain.
    fn syncs(&self, kind: SecretKind) -> bool {
        kind == SecretKind::MasterKey && self.access_group.is_some()
    }

    /// The query for the items of `kind` under `account` that `syncing` picks. Secrets that
    /// don't sync ignore it.
    fn options(&self, kind: SecretKind, account: &str, syncing: Syncing) -> PasswordOptions {
        let mut options = PasswordOptions::new_generic_password(&self.service(kind), account);
        if let Some(access_group) = &self.access_group {
            options.use_protected_keychain();
            options.set_access_group(access_group);
        }
        if self.syncs(kind) {
            options.set_access_synchronized(match syncing {
                Syncing::Synced => Some(true),
                Syncing::Local => Some(false),
                Syncing::Either => None,
            });
        }
        options
    }

    /// The secret the items `syncing` picks hold, if there is one.
    fn read(&self, kind: SecretKind, account: &str, syncing: Syncing) -> Result<Option<Vec<u8>>> {
        match generic_password(self.options(kind, account, syncing)) {
            Ok(secret) => Ok(Some(secret)),
            Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
            Err(e) => Err(anyhow!(
                "reading {} from the Keychain: {e}",
                description(kind)
            )),
        }
    }

    /// Deletes the items `syncing` picks. Deleting none succeeds.
    fn remove(&self, kind: SecretKind, account: &str, syncing: Syncing) -> Result<()> {
        match delete_generic_password_options(self.options(kind, account, syncing)) {
            Err(e) if e.code() != ERR_SEC_ITEM_NOT_FOUND => Err(anyhow!(
                "deleting {} from the Keychain: {e}",
                description(kind)
            )),
            _ => Ok(()),
        }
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
        if !self.syncs(kind) {
            return self.read(kind, account, Syncing::Either);
        }
        if let Some(secret) = self.read(kind, account, Syncing::Synced)? {
            return Ok(Some(secret));
        }
        let Some(secret) = self.read(kind, account, Syncing::Local)? else {
            return Ok(None);
        };
        // An earlier build kept it on this Mac only. Moving it lets it sync; if that fails,
        // the key still opens the Drives here, and the next read tries again.
        if let Err(error) = self.save(kind, account, &secret) {
            tracing::warn!(error = %format!("{error:#}"), "moving the Master Key to iCloud Keychain");
        }
        Ok(Some(secret))
    }

    fn save(&self, kind: SecretKind, account: &str, secret: &[u8]) -> Result<()> {
        set_generic_password_options(secret, self.options(kind, account, Syncing::Synced))
            .map_err(|e| anyhow!("saving {} to the Keychain: {e}", description(kind)))?;
        if self.syncs(kind) {
            // An item an earlier build kept on this Mac only would hold the key twice.
            self.remove(kind, account, Syncing::Local)?;
        }
        Ok(())
    }

    fn delete(&self, kind: SecretKind, account: &str) -> Result<()> {
        self.remove(kind, account, Syncing::Either)
    }
}
