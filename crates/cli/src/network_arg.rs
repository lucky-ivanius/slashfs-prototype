use clap::ValueEnum;
use slashfs_client::Network;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum NetworkArg {
    /// 0G Galileo testnet, for development
    Galileo,
    /// 0G mainnet (alpha)
    Mainnet,
}

impl NetworkArg {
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
