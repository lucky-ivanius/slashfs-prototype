use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use slashfs_client::agents::{self, AGENT_TOKEN_ENV, AgentConnection, AgentToken};
use slashfs_client::drives::{self, HeadDirectory, NamedDrive};
use slashfs_client::network::{Access, Services};
use slashfs_client::sign_in::{NeedsAccount, NoSecretStore, SignedIn};
use slashfs_client::{Network, SecretStore};

/// Who the command runs as: the Agent of `SLASHFS_AGENT_TOKEN` if it is set, otherwise the
/// account in this OS's secret store
pub fn resolve() -> Result<SignedIn> {
    SignedIn::resolve(AgentToken::from_env()?, secret_store()).map_err(|NoSecretStore| {
        anyhow!(
            "no secret store is available on this machine to keep your account's session in, \
             so you can't sign in to your account here yet. To use an Agent's Drives, set \
             {AGENT_TOKEN_ENV} to its token"
        )
    })
}

/// The account's secret store, for a command only an account may run
pub fn account() -> Result<Arc<dyn SecretStore>> {
    resolve()?.into_account().map_err(|NeedsAccount| {
        anyhow!(
            "this command needs your account, but {AGENT_TOKEN_ENV} is set, which signs in as an \
             Agent; unset {AGENT_TOKEN_ENV} to use your account"
        )
    })
}

/// Opens the Drive `drive` names, as the Agent or the account [`resolve`] picks, with where
/// its Heads live and what Commits to 0G are signed in with
pub fn open_drive(
    network: Network,
    workspace: Option<&str>,
    drive: &str,
) -> Result<(Arc<dyn HeadDirectory>, NamedDrive, Access)> {
    let signed_in = resolve()?;
    let access = signed_in.access();
    match signed_in {
        SignedIn::Agent(token) => {
            let connection = AgentConnection::connect(&Services::for_network(network)?, &token)?;
            let target = agents::open(&connection, &token, workspace, drive)
                .with_context(|| format!("signing in to {} as an Agent", network.label()))?;
            Ok((Arc::new(connection), target, access))
        }
        SignedIn::Account(secrets) => {
            let (directory, keys) = drives::signed_in(network, secrets)?;
            let target = drives::open(&directory, &keys, workspace, drive)?;
            Ok((Arc::new(directory), target, access))
        }
    }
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
