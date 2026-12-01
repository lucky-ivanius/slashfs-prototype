use slashfs_client::Network;

#[test]
fn each_network_is_labelled_for_users_by_its_0g_name() {
    assert_eq!(Network::Testnet.label(), "0G testnet");
    assert_eq!(Network::Mainnet.label(), "0G mainnet");
}
