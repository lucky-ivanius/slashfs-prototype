use std::sync::Arc;

use anyhow::{Result, anyhow};
use slashfs_core::crypto::MasterKey;

use crate::secrets::{SecretKind, SecretStore};
use crate::sign_in::ClerkApp;

/// The Master Keys of one Clerk app's accounts, kept in a [`SecretStore`] under each Clerk
/// user ID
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
    #[must_use]
    pub fn for_app(app: &ClerkApp, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            app: app.account(),
            secrets,
        }
    }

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

    pub fn save(&self, user_id: &str, key: &MasterKey) -> Result<()> {
        self.secrets
            .save(SecretKind::MasterKey, &self.item(user_id), &key.to_bytes())
    }

    pub fn delete(&self, user_id: &str) -> Result<()> {
        self.secrets
            .delete(SecretKind::MasterKey, &self.item(user_id))
    }

    fn item(&self, user_id: &str) -> String {
        format!("{} {user_id}", self.app)
    }
}
