use anyhow::{Result, anyhow};
use security_framework::passwords::{
    PasswordOptions, delete_generic_password_options, generic_password,
    set_generic_password_options,
};
use slashfs_client::{SecretKind, SecretStore};

const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Syncing {
    Synced,
    Local,
    Either,
}

/// The data protection keychain, or the login keychain with no access group. Only the Master
/// Key syncs, and reading moves an unsynced one to iCloud Keychain
#[derive(Debug, Clone)]
pub(crate) struct AppKeychain {
    access_group: Option<String>,
    service_prefix: String,
}

impl AppKeychain {
    pub(crate) fn new(access_group: Option<String>, service_prefix: String) -> Self {
        Self {
            access_group,
            service_prefix,
        }
    }

    fn service(&self, kind: SecretKind) -> String {
        let name = match kind {
            SecretKind::Session => "session",
            SecretKind::MasterKey => "master-key",
            SecretKind::DeviceId => "device-id",
        };
        format!("{}.{name}", self.service_prefix)
    }

    fn syncs(&self, kind: SecretKind) -> bool {
        kind == SecretKind::MasterKey && self.access_group.is_some()
    }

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
        if let Err(error) = self.save(kind, account, &secret) {
            tracing::warn!(error = %format!("{error:#}"), "moving the Master Key to iCloud Keychain");
        }
        Ok(Some(secret))
    }

    fn save(&self, kind: SecretKind, account: &str, secret: &[u8]) -> Result<()> {
        set_generic_password_options(secret, self.options(kind, account, Syncing::Synced))
            .map_err(|e| anyhow!("saving {} to the Keychain: {e}", description(kind)))?;
        if self.syncs(kind) {
            self.remove(kind, account, Syncing::Local)?;
        }
        Ok(())
    }

    fn delete(&self, kind: SecretKind, account: &str) -> Result<()> {
        self.remove(kind, account, Syncing::Either)
    }
}
