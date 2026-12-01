use clap::ValueEnum;
use slashfs_client::Network;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum NetworkArg {
    /// 0G testnet, for development
    Testnet,
    /// 0G mainnet (alpha)
    Mainnet,
}

impl NetworkArg {
    pub const DEFAULT: Self = if cfg!(feature = "mainnet") {
        Self::Mainnet
    } else {
        Self::Testnet
    };
}

impl From<NetworkArg> for Network {
    fn from(arg: NetworkArg) -> Self {
        match arg {
            NetworkArg::Testnet => Self::Testnet,
            NetworkArg::Mainnet => Self::Mainnet,
        }
    }
}

impl From<Network> for NetworkArg {
    fn from(network: Network) -> Self {
        match network {
            Network::Testnet => Self::Testnet,
            Network::Mainnet => Self::Mainnet,
        }
    }
}
