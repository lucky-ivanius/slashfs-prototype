//! The storage backend the CLI seeds into and reads from, and the services each network
//! uses.
//!
//! `galileo` and `mainnet` use the persistent 0G backend, so a Drive seeded in one run can
//! be read with `cat` in another. Commits are paid for by the Relayer (SPEC §4.2): `seed`
//! needs a `slashfs login` session for the network, and no wallet. Reads need neither.
//!
//! `memory` is the in-RAM fake 0G. Nothing outlives the process, so it is only useful for
//! trying `seed` offline and for tests.
//!
//! Each 0G network has its own Relayer and Clerk app, built in. Galileo's are live; mainnet's
//! are placeholders until the production Relayer and Clerk instance exist.
//! [`RELAYER_URL_ENV`], [`CLERK_ISSUER_ENV`] and [`CLERK_CLIENT_ID_ENV`] override them.

use anyhow::{Context, Result, bail};

use slashfs_core::Storage;
use slashfs_core::pack::Pack;
use slashfs_core::relayer::RelayerClient;
use slashfs_core::storage::TxSeq;
use slashfs_core::storage::fake::FakeStorage;
use slashfs_core::storage::zero_g::{ZeroGConfig, ZeroGStorage};

use crate::sign_in::{self, ClerkApp, SessionStore};

/// Overrides the network's Relayer URL.
pub const RELAYER_URL_ENV: &str = "SLASHFS_RELAYER_URL";
/// Overrides the network's Clerk issuer (the instance's Frontend API URL).
pub const CLERK_ISSUER_ENV: &str = "SLASHFS_CLERK_ISSUER";
/// Overrides the network's Clerk OAuth client ID.
pub const CLERK_CLIENT_ID_ENV: &str = "SLASHFS_CLERK_CLIENT_ID";

/// Marks a built-in address that has no real value yet.
const PLACEHOLDER: &str = "REPLACE";

/// Where a Drive lives (SPEC §2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Network {
    /// 0G-Galileo testnet (development).
    Galileo,
    /// 0G mainnet (alpha).
    Mainnet,
    /// An in-RAM fake 0G that does not outlive the process.
    Memory,
}

impl Network {
    /// A name for messages.
    pub fn label(self) -> &'static str {
        match self {
            Self::Galileo => "0G Galileo",
            Self::Mainnet => "0G mainnet",
            Self::Memory => "the in-memory store",
        }
    }
}

/// The slashfs services for one 0G network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Services {
    /// The Relayer that pays for Commits.
    pub relayer_url: String,
    /// The Clerk app users sign in through.
    pub clerk: ClerkApp,
}

impl Services {
    /// The services for `network`, with any environment overrides applied.
    ///
    /// # Errors
    ///
    /// Returns an error for the in-memory store, which has none, and for a network whose
    /// services are still placeholders.
    pub fn for_network(network: Network) -> Result<Self> {
        let (relayer, issuer, client_id) = match network {
            Network::Memory => bail!("the in-memory store needs no sign-in"),
            Network::Galileo => (
                "https://slashfs-relayer-dev.luckzivanius.workers.dev",
                "https://ultimate-lacewing-7485.clerk.accounts.dev",
                "uUuvXGTAvTQrknxs",
            ),
            Network::Mainnet => (
                "https://slashfs-relayer.REPLACE-ME.workers.dev",
                "https://clerk.REPLACE-ME.example",
                "REPLACE_ME",
            ),
        };
        let setting = |env: &str, built_in: &str| -> Result<String> {
            let value = std::env::var(env).unwrap_or_else(|_| built_in.to_string());
            if value.contains(PLACEHOLDER) {
                bail!(
                    "sign-in for {} is not set up in this build yet; set {RELAYER_URL_ENV}, \
                     {CLERK_ISSUER_ENV} and {CLERK_CLIENT_ID_ENV}",
                    network.label()
                );
            }
            Ok(value)
        };
        Ok(Self {
            relayer_url: setting(RELAYER_URL_ENV, relayer)?,
            clerk: ClerkApp {
                issuer: setting(CLERK_ISSUER_ENV, issuer)?,
                client_id: setting(CLERK_CLIENT_ID_ENV, client_id)?,
            },
        })
    }
}

/// Whether the run will commit, and so needs a sign-in.
#[derive(Clone, Copy)]
pub enum Access<'a> {
    /// Reads only. No session is looked at.
    Read,
    /// Commits, paid for by the Relayer, signed in with the session kept in this store
    /// ([`Keychain`](crate::sign_in::Keychain) outside tests).
    Write(&'a dyn SessionStore),
}

/// The backend for one run.
pub enum Backend {
    /// The in-RAM fake.
    Memory(FakeStorage),
    /// A real 0G network.
    ZeroG(Box<ZeroGStorage>),
}

/// Creates the backend for a run.
///
/// # Errors
///
/// Returns an error if `access` is [`Access::Write`] on a 0G network and the user is not
/// signed in to it, or if the network cannot be reached.
pub fn connect(network: Network, access: Access<'_>) -> Result<Backend> {
    let config = match network {
        Network::Memory => return Ok(Backend::Memory(FakeStorage::new())),
        Network::Galileo => ZeroGConfig::galileo(),
        Network::Mainnet => ZeroGConfig::mainnet(),
    };
    let relayer = match access {
        Access::Read => None,
        Access::Write(sessions) => {
            let services = Services::for_network(network)?;
            let token = sign_in::access_token(&services.clerk, sessions)
                .with_context(|| format!("committing to {}", network.label()))?;
            Some(RelayerClient::new(&services.relayer_url, token))
        }
    };
    let store = ZeroGStorage::connect(config, relayer)
        .with_context(|| format!("connecting to {}", network.label()))?;
    Ok(Backend::ZeroG(Box::new(store)))
}

impl Storage for Backend {
    fn commit(&self, drive_id: &[u8; 32], packs: &[Pack]) -> slashfs_core::Result<Vec<TxSeq>> {
        match self {
            Self::Memory(s) => s.commit(drive_id, packs),
            Self::ZeroG(s) => s.commit(drive_id, packs),
        }
    }

    fn read_range(&self, tx_seq: TxSeq, offset: u64, length: u64) -> slashfs_core::Result<Vec<u8>> {
        match self {
            Self::Memory(s) => s.read_range(tx_seq, offset, length),
            Self::ZeroG(s) => s.read_range(tx_seq, offset, length),
        }
    }
}
