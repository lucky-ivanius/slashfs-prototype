//! Where a Client keeps its secrets: the platform's secure storage, behind
//! [`SecretStore`].
//!
//! A store keeps bytes under a [`SecretKind`] and an account name, and knows nothing about
//! what they mean. This crate picks the account names and encodes the secrets, so every
//! platform keeps them the same way. The CLI's store is the macOS legacy Keychain, one
//! service per kind; the macOS app keeps its own in the data protection keychain
//! (ADR-0013).

use anyhow::Result;

/// What a secret is. Each kind is kept apart from the others, as its own Keychain service on
/// macOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SecretKind {
    /// A sign-in session, one per Clerk app.
    Session,
    /// A Master Key, one per account.
    MasterKey,
    /// A Writer Lease holder ID kept across restarts, one per Drive (ADR-0012). Together
    /// with the session, it lets a mount move the Drive's Head.
    LeaseHolder,
}

/// A platform's secure storage for secrets.
///
/// It is shared between threads: a mount's Commits take the session's token from it.
pub trait SecretStore: Send + Sync {
    /// The secret of `kind` kept under `account`, if there is one.
    ///
    /// # Errors
    ///
    /// Returns an error if the store can't be read.
    fn load(&self, kind: SecretKind, account: &str) -> Result<Option<Vec<u8>>>;

    /// Keeps `secret` as the secret of `kind` under `account`, replacing any earlier one.
    ///
    /// # Errors
    ///
    /// Returns an error if the store can't be written.
    fn save(&self, kind: SecretKind, account: &str, secret: &[u8]) -> Result<()>;

    /// Deletes the secret of `kind` kept under `account`. Deleting one that isn't there
    /// succeeds.
    ///
    /// # Errors
    ///
    /// Returns an error if the store can't be written.
    fn delete(&self, kind: SecretKind, account: &str) -> Result<()>;

    /// Deletes every secret of `kind`, under any account, as signing out does with the
    /// Writer Lease holder IDs. Deleting none succeeds.
    ///
    /// # Errors
    ///
    /// Returns an error if the store can't be written.
    fn delete_all(&self, kind: SecretKind) -> Result<()>;
}
