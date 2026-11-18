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
