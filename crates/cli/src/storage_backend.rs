//! The storage backend the CLI seeds into and reads from.
//!
//! `galileo` and `mainnet` use the persistent 0G backend, so a Drive seeded in one run can
//! be read with `cat` in another. Until the Relayer pays for submissions (SPEC §4.2), a dev
//! wallet does: `seed` reads its private key from [`WALLET_KEY_ENV`]. Reads need no key.
//!
//! `memory` is the in-RAM fake 0G. Nothing outlives the process, so it is only useful for
//! trying `seed` offline and for tests.

use anyhow::{Context, Result};

use proofs_core::Storage;
use proofs_core::pack::Pack;
use proofs_core::storage::TxSeq;
use proofs_core::storage::fake::FakeStorage;
use proofs_core::storage::zero_g::{ZeroGConfig, ZeroGStorage};

/// The environment variable that holds the dev wallet's hex private key.
pub const WALLET_KEY_ENV: &str = "PROOFS_DEV_WALLET_KEY";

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

/// Whether the run will commit, and so needs the dev wallet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Reads only.
    Read,
    /// Commits, paid for by the dev wallet.
    Write,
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
/// Returns an error if `access` is [`Access::Write`] on a 0G network and
/// [`WALLET_KEY_ENV`] is not set, or if the network cannot be reached.
pub fn connect(network: Network, access: Access) -> Result<Backend> {
    let config = match network {
        Network::Memory => return Ok(Backend::Memory(FakeStorage::new())),
        Network::Galileo => ZeroGConfig::galileo(),
        Network::Mainnet => ZeroGConfig::mainnet(),
    };
    let wallet_key = match access {
        Access::Read => None,
        Access::Write => Some(std::env::var(WALLET_KEY_ENV).with_context(|| {
            format!(
                "set {WALLET_KEY_ENV} to the hex private key of a funded dev wallet on {} \
                 (Galileo test tokens: https://faucet.0g.ai)",
                network.label()
            )
        })?),
    };
    let store = ZeroGStorage::connect(config, wallet_key)
        .with_context(|| format!("connecting to {}", network.label()))?;
    Ok(Backend::ZeroG(Box::new(store)))
}

impl Storage for Backend {
    fn commit(&self, drive_id: &[u8; 32], packs: &[Pack]) -> proofs_core::Result<Vec<TxSeq>> {
        match self {
            Self::Memory(s) => s.commit(drive_id, packs),
            Self::ZeroG(s) => s.commit(drive_id, packs),
        }
    }

    fn read_range(&self, tx_seq: TxSeq, offset: u64, length: u64) -> proofs_core::Result<Vec<u8>> {
        match self {
            Self::Memory(s) => s.read_range(tx_seq, offset, length),
            Self::ZeroG(s) => s.read_range(tx_seq, offset, length),
        }
    }
}
