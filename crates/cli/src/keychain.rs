//! Where the CLI keeps its secrets: the macOS legacy Keychain, as generic passwords.
//!
//! Each [`SecretKind`] is its own Keychain service. The sign-in session is kept under
//! `com.slashfs.session`, one item per Clerk app, the Master Key under
//! `com.slashfs.master-key`, one item per account, and a kept Writer Lease holder ID under
//! `com.slashfs.lease-holder`, one item per Drive. The CLI's own mounts claim the lease with
//! a new holder each time, so it keeps none of those. The macOS app keeps its own secrets in
//! the data protection keychain, so the two never share a sign-in or prompt for each other
//! (ADR-0013).

use std::sync::Arc;

use anyhow::{Result, anyhow};
use security_framework::item::{ItemClass, ItemSearchOptions};
use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};
use slashfs_client::{SecretKind, SecretStore};

/// `errSecItemNotFound`.
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

/// How many deletions [`SecretStore::delete_all`] makes at most. Each deletes at least one
/// item, and the Keychain keeps one holder ID per Drive, at most 100 (SPEC §4.2).
const DELETE_ALL_TRIES: usize = 1000;

/// The macOS legacy Keychain.
#[derive(Debug, Clone, Copy, Default)]
pub struct Keychain;

impl Keychain {
    /// The Keychain, as the store the CLI hands to `slashfs-client`.
    pub fn shared() -> Arc<dyn SecretStore> {
        Arc::new(Self)
    }

    /// The Keychain service secrets of `kind` are kept under.
    fn service(kind: SecretKind) -> &'static str {
        match kind {
            SecretKind::Session => "com.slashfs.session",
            SecretKind::MasterKey => "com.slashfs.master-key",
            SecretKind::LeaseHolder => "com.slashfs.lease-holder",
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
}

impl SecretStore for Keychain {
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

    fn delete_all(&self, kind: SecretKind) -> Result<()> {
        let mut query = ItemSearchOptions::new();
        query
            .class(ItemClass::generic_password())
            .service(Self::service(kind));
        // The legacy Keychain may delete one matching item per call, so this deletes until
        // none is left. The bound only stops a Keychain that reports deletions it didn't
        // make.
        for _ in 0..DELETE_ALL_TRIES {
            match query.delete() {
                Ok(()) => {}
                Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => return Ok(()),
                Err(e) => {
                    return Err(anyhow!(
                        "deleting {} from the Keychain: {e}",
                        Self::description(kind)
                    ));
                }
            }
        }
        Err(anyhow!(
            "deleting {} from the Keychain: some are still there",
            Self::description(kind)
        ))
    }
}
