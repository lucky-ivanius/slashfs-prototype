//! Where this Mac keeps the user's Master Key: the macOS Keychain (SPEC §5.1).
//!
//! There is one Master Key per account, kept as a generic password under
//! [`KeychainMasterKey::SERVICE`], so two accounts signed in on one Mac never share one.
//! Deleting that item takes the Master Key off this Mac; `slashfs recover` puts it back from
//! the Recovery Phrase.

use anyhow::{Context, Result, anyhow};
use slashfs_core::crypto::MasterKey;

use crate::sign_in::{ClerkApp, ERR_SEC_ITEM_NOT_FOUND};

/// Where Master Keys are kept, one per account (a Clerk user ID).
pub trait MasterKeyStore {
    /// The account's Master Key, if this Mac has it.
    fn load(&self, user_id: &str) -> Result<Option<MasterKey>>;
    /// Keeps `key` as the account's Master Key, replacing any earlier one.
    fn save(&self, user_id: &str, key: &MasterKey) -> Result<()>;
}

/// The Master Keys of one Clerk app's accounts, in the macOS Keychain.
pub struct KeychainMasterKey {
    app: String,
}

impl KeychainMasterKey {
    /// The Keychain service the Master Key is kept under.
    pub const SERVICE: &str = "com.slashfs.master-key";

    /// The Master Keys of `app`'s accounts.
    pub fn for_app(app: &ClerkApp) -> Self {
        Self {
            app: app.session_key(),
        }
    }

    /// The Keychain account an account's Master Key is kept under.
    fn item(&self, user_id: &str) -> String {
        format!("{} {user_id}", self.app)
    }
}

impl MasterKeyStore for KeychainMasterKey {
    fn load(&self, user_id: &str) -> Result<Option<MasterKey>> {
        let item = self.item(user_id);
        match security_framework::passwords::get_generic_password(Self::SERVICE, &item) {
            Ok(bytes) => {
                let bytes: [u8; 32] = bytes
                    .try_into()
                    .map_err(|_| anyhow!("the Master Key in the Keychain is damaged"))?;
                Ok(Some(MasterKey::from_bytes(bytes)))
            }
            Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
            Err(e) => Err(e).context("reading the Master Key from the Keychain"),
        }
    }

    fn save(&self, user_id: &str, key: &MasterKey) -> Result<()> {
        security_framework::passwords::set_generic_password(
            Self::SERVICE,
            &self.item(user_id),
            &key.to_bytes(),
        )
        .context("saving the Master Key to the Keychain")
    }
}
