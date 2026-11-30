//! The `--network` option. `slashfs-client` has no `clap`, so its [`Network`] gets this
//! stand-in for the command line.

use clap::ValueEnum;
use slashfs_client::Network;

/// Where a Drive lives (SPEC §2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum NetworkArg {
    /// 0G-Galileo testnet (development).
    Galileo,
    /// 0G mainnet (alpha).
    Mainnet,
}

impl NetworkArg {
    /// The network a command uses when `--network` is not given: Galileo, where development
    /// happens, or 0G mainnet in a build with the `mainnet` feature, as the published Linux
    /// CLI is.
    pub const DEFAULT: Self = if cfg!(feature = "mainnet") {
        Self::Mainnet
    } else {
        Self::Galileo
    };
}

impl From<NetworkArg> for Network {
    fn from(arg: NetworkArg) -> Self {
        match arg {
            NetworkArg::Galileo => Self::Galileo,
            NetworkArg::Mainnet => Self::Mainnet,
        }
    }
}

impl From<Network> for NetworkArg {
    fn from(network: Network) -> Self {
        match network {
            Network::Galileo => Self::Galileo,
            Network::Mainnet => Self::Mainnet,
        }
    }
}
