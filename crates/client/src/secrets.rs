use anyhow::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SecretKind {
    Session,
    MasterKey,
    /// This device's random ID. It must stay on the device and never sync
    DeviceId,
}

/// A platform's secure storage. Shared between threads, since a mount's Commits read the session
/// token from it
pub trait SecretStore: Send + Sync {
    fn load(&self, kind: SecretKind, account: &str) -> Result<Option<Vec<u8>>>;

    fn save(&self, kind: SecretKind, account: &str, secret: &[u8]) -> Result<()>;

    /// Deleting a secret that isn't there succeeds
    fn delete(&self, kind: SecretKind, account: &str) -> Result<()>;
}
