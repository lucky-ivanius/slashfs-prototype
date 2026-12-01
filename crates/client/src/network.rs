use anyhow::{Context, Result, bail};

use slashfs_core::coordinator::CoordinatorClient;
use slashfs_core::storage::zero_g::{ZeroGConfig, ZeroGStorage};

use std::sync::Arc;

use crate::agents::AgentToken;
use crate::secrets::SecretStore;
use crate::sign_in::{self, ClerkApp};

pub const COORDINATOR_URL_ENV: &str = "SLASHFS_COORDINATOR_URL";
pub const CLERK_ISSUER_ENV: &str = "SLASHFS_CLERK_ISSUER";
pub const CLERK_CLIENT_ID_ENV: &str = "SLASHFS_CLERK_CLIENT_ID";

const PLACEHOLDER: &str = "REPLACE";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Network {
    Galileo,
    Mainnet,
}

impl Network {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Galileo => "0G Galileo",
            Self::Mainnet => "0G mainnet",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Services {
    pub coordinator_url: String,
    pub clerk: ClerkApp,
}

impl Services {
    /// The services for `network`, with any environment overrides applied. Fails while the
    /// network's built-in services are still placeholders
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

#[derive(Clone)]
pub enum Access {
    Read,
    /// Commits signed in with the session in this store. Each Commit reads the token afresh, so a
    /// mount keeps committing after its first token expires
    Write(Arc<dyn SecretStore>),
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

/// Connects to 0G. With [`Access::Write`], fails unless the user is signed in to `network`
pub fn connect(network: Network, access: Access) -> Result<ZeroGStorage> {
    let config = match network {
        Network::Galileo => ZeroGConfig::galileo(),
        Network::Mainnet => ZeroGConfig::mainnet(),
    };
    let coordinator = match access {
        Access::Read => None,
        Access::Write(secrets) => {
            let services = Services::for_network(network)?;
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
