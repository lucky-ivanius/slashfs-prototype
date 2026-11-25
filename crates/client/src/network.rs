//! The 0G network a Client reads from and commits to, and the slashfs services each network
//! uses.
//!
//! Drives live on 0G, and their state (the wrapped Drive Key and the Head) lives in the
//! network's Coordinator, so a Drive seeded in one run can be read or mounted in another.
//! Commits are paid for by the Coordinator (SPEC §4.2): they need a sign-in session for the
//! network, and no wallet. Reading 0G itself needs no sign-in.
//!
//! Each 0G network has its own Coordinator and Clerk app, built in. Galileo's are live; mainnet's
//! are placeholders until the production Coordinator and Clerk instance exist.
//! [`COORDINATOR_URL_ENV`], [`CLERK_ISSUER_ENV`] and [`CLERK_CLIENT_ID_ENV`] override them.

use anyhow::{Context, Result, bail};

use slashfs_core::coordinator::CoordinatorClient;
use slashfs_core::storage::zero_g::{ZeroGConfig, ZeroGStorage};

use std::sync::Arc;

use crate::agents::AgentToken;
use crate::secrets::SecretStore;
use crate::sign_in::{self, ClerkApp};

/// Overrides the network's Coordinator URL.
pub const COORDINATOR_URL_ENV: &str = "SLASHFS_COORDINATOR_URL";
/// Overrides the network's Clerk issuer (the instance's Frontend API URL).
pub const CLERK_ISSUER_ENV: &str = "SLASHFS_CLERK_ISSUER";
/// Overrides the network's Clerk OAuth client ID.
pub const CLERK_CLIENT_ID_ENV: &str = "SLASHFS_CLERK_CLIENT_ID";

/// Marks a built-in address that has no real value yet.
const PLACEHOLDER: &str = "REPLACE";

/// Where a Drive lives (SPEC §2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Network {
    /// 0G-Galileo testnet (development).
    Galileo,
    /// 0G mainnet (alpha).
    Mainnet,
}

impl Network {
    /// A name for messages.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Galileo => "0G Galileo",
            Self::Mainnet => "0G mainnet",
        }
    }
}

/// The slashfs services for one 0G network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Services {
    /// The Coordinator that pays for Commits and keeps each Drive's state.
    pub coordinator_url: String,
    /// The Clerk app users sign in through.
    pub clerk: ClerkApp,
}

impl Services {
    /// The services for `network`, with any environment overrides applied.
    ///
    /// # Errors
    ///
    /// Returns an error for a network whose services are still placeholders.
    pub fn for_network(network: Network) -> Result<Self> {
        let (coordinator, issuer, client_id) = match network {
            Network::Galileo => (
                "https://slashfs-coordinator-dev.luckzivanius.workers.dev",
                "https://ultimate-lacewing-7485.clerk.accounts.dev",
                "uUuvXGTAvTQrknxs",
            ),
            Network::Mainnet => (
                "https://slashfs-coordinator.REPLACE-ME.workers.dev",
                "https://clerk.REPLACE-ME.example",
                "REPLACE_ME",
            ),
        };
        let setting = |env: &str, built_in: &str| -> Result<String> {
            let value = std::env::var(env).unwrap_or_else(|_| built_in.to_string());
            if value.contains(PLACEHOLDER) {
                bail!(
                    "sign-in for {} is not set up in this build yet; set {COORDINATOR_URL_ENV}, \
                     {CLERK_ISSUER_ENV} and {CLERK_CLIENT_ID_ENV}",
                    network.label()
                );
            }
            Ok(value)
        };
        Ok(Self {
            coordinator_url: setting(COORDINATOR_URL_ENV, coordinator)?,
            clerk: ClerkApp {
                issuer: setting(CLERK_ISSUER_ENV, issuer)?,
                client_id: setting(CLERK_CLIENT_ID_ENV, client_id)?,
            },
        })
    }
}

/// Whether the connection will commit, and so needs the Coordinator to pay.
#[derive(Clone)]
pub enum Access {
    /// Reads only. No session is looked at.
    Read,
    /// Commits, paid for by the Coordinator, signed in with the session kept in this store.
    /// Each Commit takes the session's token afresh, so a mount keeps committing after its
    /// first token expires.
    Write(Arc<dyn SecretStore>),
    /// Commits as an Agent, signed in with its token's API key, which doesn't expire.
    Agent(AgentToken),
}

impl std::fmt::Debug for Access {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Read => "Read",
            Self::Write(_) => "Write",
            Self::Agent(_) => "Agent",
        })
    }
}

/// Connects to 0G.
///
/// # Errors
///
/// Returns an error if `access` is [`Access::Write`] and the user is not signed in to
/// `network`, or if the network cannot be reached.
pub fn connect(network: Network, access: Access) -> Result<ZeroGStorage> {
    let config = match network {
        Network::Galileo => ZeroGConfig::galileo(),
        Network::Mainnet => ZeroGConfig::mainnet(),
    };
    let coordinator = match access {
        Access::Read => None,
        Access::Write(secrets) => {
            let services = Services::for_network(network)?;
            // Fail now, with the message that says to log in, rather than on a Commit.
            sign_in::access_token(&services.clerk, secrets.as_ref())
                .with_context(|| format!("committing to {}", network.label()))?;
            let token = sign_in::SessionToken::new(services.clerk.clone(), secrets);
            Some(CoordinatorClient::with_token(
                &services.coordinator_url,
                Arc::new(token),
            ))
        }
        Access::Agent(token) => {
            let services = Services::for_network(network)?;
            Some(CoordinatorClient::new(
                &services.coordinator_url,
                token.api_key().to_string(),
            ))
        }
    };
    ZeroGStorage::connect(config, coordinator)
        .with_context(|| format!("connecting to {}", network.label()))
}
