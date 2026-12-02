use std::ffi::OsString;

use anyhow::{Result, anyhow};
use slashfs_client::Network;

pub const NETWORK_ENV: &str = "SLASHFS_NETWORK";

/// The Network a build uses when `SLASHFS_NETWORK` is unset
pub const DEFAULT: Network = if cfg!(feature = "mainnet") {
    Network::Mainnet
} else {
    Network::Testnet
};

/// The Network from `SLASHFS_NETWORK`, or the build's default when it is unset
pub fn from_env() -> Result<Network> {
    parse(std::env::var_os(NETWORK_ENV))
}

fn parse(value: Option<OsString>) -> Result<Network> {
    let Some(value) = value else {
        return Ok(DEFAULT);
    };
    let value = value
        .into_string()
        .map_err(|value| anyhow!("{NETWORK_ENV}={value:?} is not `mainnet` or `testnet`"))?;
    value
        .parse()
        .map_err(|_| anyhow!("{NETWORK_ENV}={value:?} is not a Network; set it to `mainnet` or `testnet`, or unset it for {DEFAULT}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_means_the_build_default() {
        assert_eq!(parse(None).unwrap(), DEFAULT);
    }

    #[test]
    fn mainnet_and_testnet_are_the_only_networks() {
        assert_eq!(parse(Some("mainnet".into())).unwrap(), Network::Mainnet);
        assert_eq!(parse(Some("testnet".into())).unwrap(), Network::Testnet);
        for wrong in ["", "galileo", "Mainnet", " testnet"] {
            let err = parse(Some(wrong.into())).unwrap_err().to_string();
            assert!(err.contains("`mainnet` or `testnet`"), "{wrong:?}: {err}");
        }
    }
}
