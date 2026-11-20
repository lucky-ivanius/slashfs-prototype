//! Where the macOS app keeps its secrets: the data protection keychain, under the app's own
//! access group (ADR-0013).
//!
//! Each [`SecretKind`] is its own service, named after the app's bundle ID, so the Debug
//! and Release builds keep theirs apart as well as in separate access groups. The CLI keeps
//! its secrets in the legacy keychain, which a data protection keychain query never reads,
//! so the two front ends never share a sign-in or prompt for each other's items.
//!
//! A Debug build signed ad hoc, with no team, has no access group, and the data protection
//! keychain refuses it. It keeps its secrets in the login keychain instead, under the same
//! services. Those still differ from the CLI's, so neither front end reads the other's
//! items, but macOS may ask for the login password after each rebuild, since the item trusts
//! the build that made it.

use anyhow::{Result, anyhow};
use security_framework::item::{ItemClass, ItemSearchOptions};
use security_framework::passwords::{
    PasswordOptions, delete_generic_password_options, generic_password,
    set_generic_password_options,
};
use slashfs_client::{SecretKind, SecretStore};

/// `errSecItemNotFound`.
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

/// How many deletions [`SecretStore::delete_all`] makes at most. Each deletes at least one
/// item, and a store keeps one holder ID per Drive, at most 100 (SPEC §4.2).
const DELETE_ALL_TRIES: usize = 1000;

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
            SecretKind::LeaseHolder => "lease-holder",
        };
        format!("{}.{name}", self.service_prefix)
    }

    fn options(&self, kind: SecretKind, account: &str) -> PasswordOptions {
        let mut options = PasswordOptions::new_generic_password(&self.service(kind), account);
        if let Some(access_group) = &self.access_group {
            options.use_protected_keychain();
            options.set_access_group(access_group);
        }
        options
    }
}

/// What secrets of `kind` are, for messages.
fn description(kind: SecretKind) -> &'static str {
    match kind {
        SecretKind::Session => "the sign-in session",
        SecretKind::MasterKey => "the Master Key",
        SecretKind::LeaseHolder => "the Writer Lease holder ID",
    }
}

impl SecretStore for AppKeychain {
    fn load(&self, kind: SecretKind, account: &str) -> Result<Option<Vec<u8>>> {
        match generic_password(self.options(kind, account)) {
            Ok(secret) => Ok(Some(secret)),
            Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
            Err(e) => Err(anyhow!(
                "reading {} from the Keychain: {e}",
                description(kind)
            )),
        }
    }

    fn save(&self, kind: SecretKind, account: &str, secret: &[u8]) -> Result<()> {
        set_generic_password_options(secret, self.options(kind, account))
            .map_err(|e| anyhow!("saving {} to the Keychain: {e}", description(kind)))
    }

    fn delete(&self, kind: SecretKind, account: &str) -> Result<()> {
        match delete_generic_password_options(self.options(kind, account)) {
            Err(e) if e.code() != ERR_SEC_ITEM_NOT_FOUND => Err(anyhow!(
                "deleting {} from the Keychain: {e}",
                description(kind)
            )),
            _ => Ok(()),
        }
    }

    fn delete_all(&self, kind: SecretKind) -> Result<()> {
        let mut query = ItemSearchOptions::new();
        query
            .class(ItemClass::generic_password())
            .service(&self.service(kind));
        if let Some(access_group) = &self.access_group {
            query.ignore_legacy_keychains().access_group(access_group);
        }
        // The login keychain may delete one matching item per call, so this deletes until
        // none is left. A store never keeps this many of one kind, so the bound only stops
        // a Keychain that reports deletions it didn't make.
        for _ in 0..DELETE_ALL_TRIES {
            match query.delete() {
                Ok(()) => {}
                Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => return Ok(()),
                Err(e) => {
                    return Err(anyhow!(
                        "deleting {} from the Keychain: {e}",
                        description(kind)
                    ));
                }
            }
        }
        Err(anyhow!(
            "deleting {} from the Keychain: some are still there",
            description(kind)
        ))
    }
}
