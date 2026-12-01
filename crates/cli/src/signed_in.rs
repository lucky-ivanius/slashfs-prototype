use std::sync::Arc;

use anyhow::Result;
use slashfs_client::SecretStore;
use slashfs_client::agents::AgentToken;
use slashfs_client::sign_in::SignedIn;

/// Who the command runs as: the Agent of `SLASHFS_AGENT_TOKEN` if it is set, otherwise the
/// account in this OS's secret store
pub fn resolve() -> Result<SignedIn> {
    Ok(SignedIn::resolve(AgentToken::from_env()?, secret_store())?)
}

/// The account's secret store, for a command only an account may run
#[cfg(target_os = "macos")]
pub fn account() -> Result<Arc<dyn SecretStore>> {
    use slashfs_client::agents::AGENT_TOKEN_ENV;
    use slashfs_client::sign_in::NeedsAccount;

    resolve()?.into_account().map_err(|NeedsAccount| {
        anyhow::anyhow!(
            "this command needs your account, but {AGENT_TOKEN_ENV} is set, which signs in as an \
             Agent; unset {AGENT_TOKEN_ENV} to use your account"
        )
    })
}

#[cfg(target_os = "macos")]
fn secret_store() -> Option<Arc<dyn SecretStore>> {
    Some(slashfs_client::macos::LegacyKeychain::shared())
}

/// Linux has no secret store yet, so only an Agent signs in
#[cfg(target_os = "linux")]
fn secret_store() -> Option<Arc<dyn SecretStore>> {
    None
}
