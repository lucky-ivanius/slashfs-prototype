use std::sync::Arc;

use anyhow::{Result, anyhow};
use slashfs_client::SecretStore;
use slashfs_client::agents::{AGENT_TOKEN_ENV, AgentToken};
use slashfs_client::sign_in::{NeedsAccount, NoSecretStore, SignedIn};

/// Who the command runs as: the Agent of `SLASHFS_AGENT_TOKEN` if it is set, otherwise the
/// account in this OS's secret store
pub fn resolve() -> Result<SignedIn> {
    Ok(SignedIn::resolve(AgentToken::from_env()?, secret_store())?)
}

/// The account's secret store, for a command only an account may run
pub fn account() -> Result<Arc<dyn SecretStore>> {
    let signed_in = resolve().map_err(|err| {
        if err.downcast_ref::<NoSecretStore>().is_some() {
            return anyhow!(
                "no secret store is available on this machine to keep your account's session \
                 in, so you can't sign in to your account here yet. To use an Agent's Drives, \
                 set {AGENT_TOKEN_ENV} to its token"
            );
        }
        err
    })?;
    signed_in.into_account().map_err(|NeedsAccount| {
        anyhow!(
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
