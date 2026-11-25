//! Where a device keeps the user's Master Key (SPEC §5.1): its [`SecretStore`].
//!
//! There is one Master Key per account, kept under [`SecretKind::MasterKey`], so two
//! accounts signed in on one device never share one. [`recover`](crate::drives::recover)
//! puts it on a device that lacks it from the Recovery Key.

use std::sync::Arc;

use anyhow::{Result, anyhow};
use slashfs_core::crypto::MasterKey;

use crate::secrets::{SecretKind, SecretStore};
use crate::sign_in::ClerkApp;

/// The Master Keys of one Clerk app's accounts, one per account (a Clerk user ID).
#[derive(Clone)]
pub struct MasterKeys {
    app: String,
    secrets: Arc<dyn SecretStore>,
}

impl std::fmt::Debug for MasterKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MasterKeys")
            .field("app", &self.app)
            .finish_non_exhaustive()
    }
}

impl MasterKeys {
    /// The Master Keys of `app`'s accounts, kept in `secrets`.
    #[must_use]
    pub fn for_app(app: &ClerkApp, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            app: app.account(),
            secrets,
        }
    }

    /// The account's Master Key, if this device has it.
    ///
    /// # Errors
    ///
    /// Returns an error if the store fails or the key it keeps is damaged.
    pub fn load(&self, user_id: &str) -> Result<Option<MasterKey>> {
        let Some(bytes) = self
            .secrets
            .load(SecretKind::MasterKey, &self.item(user_id))?
        else {
            return Ok(None);
        };
        let bytes: [u8; 32] = bytes
            .try_into()
            .map_err(|_| anyhow!("the stored Master Key is damaged"))?;
        Ok(Some(MasterKey::from_bytes(bytes)))
    }

    /// Keeps `key` as the account's Master Key, replacing any earlier one.
    ///
    /// # Errors
    ///
    /// Returns an error if the store fails.
    pub fn save(&self, user_id: &str, key: &MasterKey) -> Result<()> {
        self.secrets
            .save(SecretKind::MasterKey, &self.item(user_id), &key.to_bytes())
    }

    /// Takes the account's Master Key off the device, as when one made here lost the race to
    /// set the account up.
    ///
    /// # Errors
    ///
    /// Returns an error if the store fails.
    pub fn delete(&self, user_id: &str) -> Result<()> {
        self.secrets
            .delete(SecretKind::MasterKey, &self.item(user_id))
    }

    /// The account an account's Master Key is kept under in the store.
    fn item(&self, user_id: &str) -> String {
        format!("{} {user_id}", self.app)
    }
}
